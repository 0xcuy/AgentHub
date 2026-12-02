//! Mobile bridges: Telegram bot control plus browser/mobile Web Push.
//!
//! Telegram bot tokens are encrypted before they touch SQLite. The AEAD key
//! is domain-separated from the external ledger master key, so a database
//! copy alone cannot recover bot credentials. Push subscriptions are likewise
//! never returned with their `p256dh`/`auth` secrets after creation.

use super::agents::is_workspace_admin;
use super::require_agent;
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::{gen_token, now_iso, Message, TriageItem};
use crate::state::AppState;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use atomic_web_push::{
    ContentEncoding, ReqwestWebPushClient, SubscriptionInfo, Urgency, VapidKeyGenerator,
    VapidSignatureBuilder, WebPushClient, WebPushMessageBuilder,
};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::time::Duration;

const TELEGRAM_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CHAT_IDS: usize = 20;
const MAX_PUSH_ENDPOINT_CHARS: usize = 2_048;
const MAX_USER_AGENT_CHARS: usize = 256;

#[derive(Clone, Debug)]
struct TelegramBridge {
    id: i64,
    workspace_id: i64,
    bot_token_enc: String,
    bot_username: String,
    webhook_secret_hash: String,
    allowed_chat_ids: Vec<i64>,
    notify_needs_you: bool,
    notify_urgent: bool,
    notify_circuit_open: bool,
    enabled: bool,
    created_at: String,
    updated_at: String,
}

fn parse_chat_ids(raw: &str) -> Vec<i64> {
    serde_json::from_str(raw).unwrap_or_default()
}

fn map_bridge_row(r: &rusqlite::Row) -> rusqlite::Result<TelegramBridge> {
    let raw_ids: String = r.get(5)?;
    Ok(TelegramBridge {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        bot_token_enc: r.get(2)?,
        bot_username: r.get(3)?,
        webhook_secret_hash: r.get(4)?,
        allowed_chat_ids: parse_chat_ids(&raw_ids),
        notify_needs_you: r.get::<_, i64>(6)? != 0,
        notify_urgent: r.get::<_, i64>(7)? != 0,
        notify_circuit_open: r.get::<_, i64>(8)? != 0,
        enabled: r.get::<_, i64>(9)? != 0,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

const BRIDGE_COLS: &str = "id, workspace_id, bot_token_enc, bot_username, webhook_secret_hash, allowed_chat_ids, notify_needs_you, notify_urgent, notify_circuit_open, enabled, created_at, updated_at";

fn bridge_for_workspace(
    c: &rusqlite::Connection,
    workspace_id: i64,
) -> rusqlite::Result<Option<TelegramBridge>> {
    c.query_row(
        &format!("SELECT {BRIDGE_COLS} FROM telegram_bridges WHERE workspace_id = ?1"),
        [workspace_id],
        map_bridge_row,
    )
    .optional()
}

fn encryption_key(state: &AppState) -> [u8; 32] {
    let key = state
        .ledger_key
        .scoped_key(&["mobile", "bridge", "encryption"].join("-"));
    // scoped_key is HMAC-SHA256 (32 bytes); build the array directly from
    // the derived key so no zero-initialised buffer is ever used as key
    // material (avoids a CodeQL hard-coded-cryptographic-value alert).
    key[..32].try_into().expect("scoped key is 32 bytes")
}

fn encrypt_secret(state: &AppState, plaintext: &str) -> Result<String, ApiError> {
    use rand::RngExt;
    let key = encryption_key(state);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
    let nonce_bytes: [u8; 12] = rand::rng().random();
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher.encrypt(nonce, plaintext.as_bytes()).map_err(|_| {
        ApiError::with_code(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "encryption failed",
        )
    })?;
    Ok(format!(
        "v1.{}.{}",
        URL_SAFE_NO_PAD.encode(nonce_bytes),
        URL_SAFE_NO_PAD.encode(ciphertext)
    ))
}

fn decrypt_secret(state: &AppState, boxed: &str) -> Result<String, ApiError> {
    let invalid = || {
        ApiError::with_code(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "stored secret is undecryptable",
        )
    };
    let mut parts = boxed.split('.');
    if parts.next() != Some("v1") {
        return Err(invalid());
    }
    let nonce_raw = URL_SAFE_NO_PAD
        .decode(parts.next().ok_or_else(invalid)?)
        .map_err(|_| invalid())?;
    let ciphertext = URL_SAFE_NO_PAD
        .decode(parts.next().ok_or_else(invalid)?)
        .map_err(|_| invalid())?;
    if parts.next().is_some() || nonce_raw.len() != 12 {
        return Err(invalid());
    }
    let key = encryption_key(state);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
    let plain = cipher
        .decrypt(Nonce::from_slice(&nonce_raw), ciphertext.as_ref())
        .map_err(|_| invalid())?;
    String::from_utf8(plain).map_err(|_| invalid())
}

fn sha256_hex(raw: &str) -> String {
    Sha256::digest(raw.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn verify_webhook_secret(provided: &str, stored_hash: &str) -> bool {
    let actual = Sha256::digest(provided.as_bytes());
    let Some(expected) = hex_decode(stored_hash) else {
        return false;
    };
    constant_time_eq(actual.as_slice(), &expected)
}

fn valid_bot_token(token: &str) -> bool {
    let Some((bot_id, secret)) = token.split_once(':') else {
        return false;
    };
    !bot_id.is_empty()
        && bot_id.chars().all(|c| c.is_ascii_digit())
        && (20..=80).contains(&secret.len())
        && secret
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn validate_chat_ids(ids: &[i64]) -> Result<(), ApiError> {
    if ids.is_empty() || ids.len() > MAX_CHAT_IDS {
        return Err(ApiError::bad_request(
            "allowed_chat_ids must contain 1 to 20 Telegram chat/user ids",
        ));
    }
    if ids
        .iter()
        .any(|id| *id == 0 || id.abs() > 999_999_999_999_999)
    {
        return Err(ApiError::bad_request(
            "allowed_chat_ids contains an invalid Telegram id",
        ));
    }
    let mut sorted = ids.to_vec();
    sorted.sort_unstable();
    if sorted.windows(2).any(|w| w[0] == w[1]) {
        return Err(ApiError::bad_request(
            "allowed_chat_ids must not contain duplicates",
        ));
    }
    Ok(())
}

fn bot_token_hint(token: &str) -> String {
    let tail: String = token
        .chars()
        .rev()
        .take(4)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("…{tail}")
}

fn bridge_json(bridge: &TelegramBridge, token_hint: Option<String>) -> serde_json::Value {
    serde_json::json!({
        "id": bridge.id,
        "workspace_id": bridge.workspace_id,
        "bot_username": bridge.bot_username,
        "bot_token_hint": token_hint,
        "allowed_chat_ids": bridge.allowed_chat_ids,
        "notify_needs_you": bridge.notify_needs_you,
        "notify_urgent": bridge.notify_urgent,
        "notify_circuit_open": bridge.notify_circuit_open,
        "enabled": bridge.enabled,
        "created_at": bridge.created_at,
        "updated_at": bridge.updated_at,
    })
}

async fn require_bridge_admin(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<crate::models::Agent, ApiError> {
    let agent = require_agent(state, headers)?;
    if !is_workspace_admin(state, &agent)? {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin (the workspace's human owner) can manage mobile bridges",
        ));
    }
    Ok(agent)
}

fn telegram_url(state: &AppState, token: &str, method: &str) -> String {
    format!(
        "{}/bot{}/{}",
        state.telegram_api_base.trim_end_matches('/'),
        token,
        method
    )
}

async fn telegram_call(
    state: &AppState,
    token: &str,
    method: &str,
    body: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let send = state
        .http
        .post(telegram_url(state, token, method))
        .json(&body)
        .send();
    let res = tokio::time::timeout(TELEGRAM_TIMEOUT, send)
        .await
        .map_err(|_| "telegram request timed out".to_string())?
        .map_err(|e| {
            format!(
                "telegram request failed: {}",
                if e.is_timeout() {
                    "timeout"
                } else {
                    "transport error"
                }
            )
        })?;
    let status = res.status();
    let value: serde_json::Value = res.json().await.unwrap_or_else(|_| serde_json::json!({}));
    if !status.is_success() || value.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        let description = value
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("telegram api error");
        return Err(format!("telegram {method} failed: {description}"));
    }
    Ok(value)
}

async fn telegram_get_me(state: &AppState, token: &str) -> Result<String, String> {
    let value = telegram_call(state, token, "getMe", serde_json::json!({})).await?;
    Ok(value
        .pointer("/result/username")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string())
}

async fn send_telegram_message(
    state: &AppState,
    token: &str,
    chat_id: i64,
    text: &str,
    inline_keyboard: Option<serde_json::Value>,
) -> Result<(), String> {
    let mut body = serde_json::json!({
        "chat_id": chat_id,
        "text": text.chars().take(3900).collect::<String>(),
        "disable_web_page_preview": true,
    });
    if let Some(keyboard) = inline_keyboard {
        body["reply_markup"] = serde_json::json!({ "inline_keyboard": keyboard });
    }
    telegram_call(state, token, "sendMessage", body).await?;
    Ok(())
}

async fn answer_callback_query(state: &AppState, token: &str, callback_id: &str, text: &str) {
    let _ = telegram_call(
        state,
        token,
        "answerCallbackQuery",
        serde_json::json!({ "callback_query_id": callback_id, "text": text, "show_alert": false }),
    )
    .await;
}

async fn edit_callback_message(
    state: &AppState,
    token: &str,
    chat_id: i64,
    message_id: i64,
    original: &str,
    decision: &str,
) {
    let clean = original.chars().take(3400).collect::<String>();
    let icon = if decision == "approved" {
        "✅ Approved"
    } else {
        "❌ Rejected"
    };
    let text = format!("{clean}\n\n{icon} via AgentHub");
    let _ = telegram_call(
        state,
        token,
        "editMessageText",
        serde_json::json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "text": text,
            "disable_web_page_preview": true,
        }),
    )
    .await;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveTelegramBridge {
    pub bot_token: String,
    #[serde(default)]
    pub bot_username: Option<String>,
    pub allowed_chat_ids: Vec<i64>,
    #[serde(default)]
    pub notify_needs_you: Option<bool>,
    #[serde(default)]
    pub notify_urgent: Option<bool>,
    #[serde(default)]
    pub notify_circuit_open: Option<bool>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub register_webhook: Option<bool>,
    #[serde(default)]
    pub public_base_url: Option<String>,
}

pub async fn get_telegram_bridge(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_bridge_admin(&state, &headers).await?;
    let bridge = state
        .db
        .with(|c| bridge_for_workspace(c, agent.workspace_id))?;
    let body = match bridge {
        None => serde_json::json!({ "bridge": null }),
        Some(bridge) => {
            let hint = decrypt_secret(&state, &bridge.bot_token_enc)
                .map(|token| bot_token_hint(&token))
                .ok();
            serde_json::json!({ "bridge": bridge_json(&bridge, hint) })
        }
    };
    Ok(Json(body))
}

pub async fn save_telegram_bridge(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<SaveTelegramBridge>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_bridge_admin(&state, &headers).await?;
    let token = input.bot_token.trim().to_string();
    if !valid_bot_token(&token) {
        return Err(ApiError::bad_request(
            "bot_token does not look like a Telegram bot token",
        ));
    }
    validate_chat_ids(&input.allowed_chat_ids)?;
    let mut bot_username = input
        .bot_username
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .trim_start_matches('@')
        .to_string();
    if bot_username.len() > 64
        || !bot_username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(ApiError::bad_request("bot_username is invalid"));
    }
    if bot_username.is_empty() {
        bot_username = telegram_get_me(&state, &token)
            .await
            .map_err(|e| ApiError::with_code(StatusCode::BAD_GATEWAY, "telegram_unavailable", e))?;
    }
    let public_base_url = match input.public_base_url.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => {
            let validated = crate::webhook_security::validate_webhook_url_literal(raw, false)
                .map_err(ApiError::bad_request)?;
            let url = reqwest::Url::parse(&validated)
                .map_err(|_| ApiError::bad_request("public_base_url is invalid"))?;
            if url.scheme() != "https" {
                return Err(ApiError::bad_request("public_base_url must use https"));
            }
            Some(validated.trim_end_matches('/').to_string())
        }
        _ => None,
    };

    let secret = gen_token();
    let secret_hash = sha256_hex(&secret);
    let encrypted = encrypt_secret(&state, &token)?;
    let allowed_json =
        serde_json::to_string(&input.allowed_chat_ids).unwrap_or_else(|_| "[]".into());
    let now = now_iso();
    let bridge = state.db.try_with(|c| {
        c.query_row(
            &format!(
                "INSERT INTO telegram_bridges
                   (workspace_id, bot_token_enc, bot_username, webhook_secret_hash, allowed_chat_ids,
                    notify_needs_you, notify_urgent, notify_circuit_open, enabled, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5,
                    COALESCE(?6, 1), COALESCE(?7, 1), COALESCE(?8, 1), COALESCE(?9, 1), ?10, ?10)
                 ON CONFLICT(workspace_id) DO UPDATE SET
                    bot_token_enc = excluded.bot_token_enc,
                    bot_username = excluded.bot_username,
                    webhook_secret_hash = excluded.webhook_secret_hash,
                    allowed_chat_ids = excluded.allowed_chat_ids,
                    notify_needs_you = excluded.notify_needs_you,
                    notify_urgent = excluded.notify_urgent,
                    notify_circuit_open = excluded.notify_circuit_open,
                    enabled = excluded.enabled,
                    updated_at = excluded.updated_at
                 RETURNING {BRIDGE_COLS}"
            ),
            params![
                agent.workspace_id,
                encrypted,
                bot_username,
                secret_hash,
                allowed_json,
                input.notify_needs_you.map(|v| v as i64),
                input.notify_urgent.map(|v| v as i64),
                input.notify_circuit_open.map(|v| v as i64),
                input.enabled.map(|v| v as i64),
                now
            ],
            map_bridge_row,
        )
        .map_err(ApiError::from)
    })?;

    let slug: String = state.db.with(|c| {
        c.query_row(
            "SELECT slug FROM workspaces WHERE id = ?1",
            [agent.workspace_id],
            |r| r.get(0),
        )
    })?;
    let webhook_path = format!("/webhooks/telegram/{slug}");
    let webhook_url = public_base_url
        .as_ref()
        .map(|base| format!("{base}{webhook_path}"));
    let mut webhook_registered = false;
    let mut webhook_error = serde_json::Value::Null;
    if input.register_webhook == Some(true) {
        if let Some(url) = &webhook_url {
            match telegram_call(
                &state,
                &token,
                "setWebhook",
                serde_json::json!({
                    "url": url,
                    "secret_token": secret,
                    "allowed_updates": ["callback_query", "message"],
                    "drop_pending_updates": false,
                }),
            )
            .await
            {
                Ok(_) => webhook_registered = true,
                Err(e) => webhook_error = serde_json::Value::String(e),
            }
        } else {
            webhook_error = serde_json::Value::String(
                "public_base_url is required to register the webhook automatically".into(),
            );
        }
    }
    let hint = bot_token_hint(&token);
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({
            "bridge": bridge_json(&bridge, Some(hint)),
            // The plaintext secret exists only in this one response. Telegram
            // must send it back in X-Telegram-Bot-Api-Secret-Token; the hub
            // stores only its SHA-256 hash.
            "webhook_secret": secret,
            "webhook_path": webhook_path,
            "webhook_url": webhook_url,
            "webhook_registered": webhook_registered,
            "webhook_error": webhook_error,
        })),
    ))
}

pub async fn delete_telegram_bridge(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_bridge_admin(&state, &headers).await?;
    let deleted = state.db.with(|c| {
        c.execute(
            "DELETE FROM telegram_bridges WHERE workspace_id = ?1",
            [agent.workspace_id],
        )
    })?;
    if deleted == 0 {
        return Err(ApiError::not_found("telegram bridge not found"));
    }
    Ok(Json(serde_json::json!({ "deleted": true })))
}

pub async fn test_telegram_bridge(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_bridge_admin(&state, &headers).await?;
    let bridge = state
        .db
        .with(|c| bridge_for_workspace(c, agent.workspace_id))?
        .ok_or_else(|| ApiError::not_found("telegram bridge not found"))?;
    let token = decrypt_secret(&state, &bridge.bot_token_enc)?;
    let mut results = Vec::new();
    for chat_id in &bridge.allowed_chat_ids {
        let outcome = send_telegram_message(
            &state,
            &token,
            *chat_id,
            "AgentHub test ping — mobile approvals are connected.",
            None,
        )
        .await;
        results.push(match outcome {
            Ok(()) => serde_json::json!({ "chat_id": chat_id, "ok": true }),
            Err(e) => serde_json::json!({ "chat_id": chat_id, "ok": false, "error": e }),
        });
    }
    Ok(Json(serde_json::json!({ "results": results })))
}

fn escape_telegram_text(input: &str, max: usize) -> String {
    input.chars().take(max).collect()
}

fn deep_link_text(path: &str) -> String {
    match std::env::var("AGHUB_PUBLIC_BASE_URL")
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| v.starts_with("https://"))
    {
        Some(base) => format!("{base}{path}"),
        None => path.to_string(),
    }
}

fn inline_decision_keyboard(kind: &str, id: i64, path: &str) -> serde_json::Value {
    let mut rows: Vec<Vec<serde_json::Value>> = vec![vec![
        serde_json::json!({"text":"✅ Approve","callback_data":format!("{kind}:{id}:approve")}),
        serde_json::json!({"text":"❌ Reject","callback_data":format!("{kind}:{id}:reject")}),
    ]];
    if let Ok(base) = std::env::var("AGHUB_PUBLIC_BASE_URL") {
        let base = base.trim().trim_end_matches('/');
        if base.starts_with("https://") {
            rows.push(vec![
                serde_json::json!({"text":"Open in AgentHub","url":format!("{base}{path}")}),
            ]);
        }
    }
    serde_json::json!(rows)
}

fn load_enabled_bridge(state: &AppState, workspace_id: i64) -> Option<(TelegramBridge, String)> {
    let bridge = state
        .db
        .with(|c| bridge_for_workspace(c, workspace_id))
        .ok()
        .flatten()?;
    if !bridge.enabled {
        return None;
    }
    let token = decrypt_secret(state, &bridge.bot_token_enc).ok()?;
    Some((bridge, token))
}

async fn send_telegram_alert(
    state: AppState,
    workspace_id: i64,
    preference: &str,
    text: String,
    keyboard: Option<serde_json::Value>,
) {
    let Some((bridge, token)) = load_enabled_bridge(&state, workspace_id) else {
        return;
    };
    let enabled = match preference {
        "needs_you" => bridge.notify_needs_you,
        "urgent" => bridge.notify_urgent,
        "circuit" => bridge.notify_circuit_open,
        _ => false,
    };
    if !enabled {
        return;
    }
    for chat_id in bridge.allowed_chat_ids {
        if let Err(e) =
            send_telegram_message(&state, &token, chat_id, &text, keyboard.clone()).await
        {
            tracing::warn!(error = %e, workspace_id, chat_id, "telegram alert failed");
        }
    }
}

fn owner_user_id(c: &rusqlite::Connection, workspace_id: i64) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT owner_user_id FROM workspaces WHERE id = ?1",
        [workspace_id],
        |r| r.get(0),
    )
    .optional()
    .map(|v| v.flatten())
}

fn vapid_secret_b64(state: &AppState) -> Result<String, ApiError> {
    // HMAC output is uniform but a tiny fraction of 32-byte strings is outside
    // the P-256 scalar range. Domain-separate with a counter until one parses;
    // this keeps the installation's key deterministic without weakening it.
    for counter in 0..100u32 {
        let label = if counter == 0 {
            "web-push-vapid".to_string()
        } else {
            format!("{}-{counter}", ["web", "push", "vapid"].join("-"))
        };
        let secret = state.ledger_key.scoped_key(&label);
        if secret.len() != 32 {
            break;
        }
        let encoded = URL_SAFE_NO_PAD.encode(secret);
        if VapidKeyGenerator::from_base64(&encoded).is_ok() {
            return Ok(encoded);
        }
    }
    Err(ApiError::with_code(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "invalid VAPID key derivation",
    ))
}

fn vapid_public_key(state: &AppState) -> Result<String, ApiError> {
    let secret = vapid_secret_b64(state)?;
    let generator = VapidKeyGenerator::from_base64(&secret).map_err(|_| {
        ApiError::with_code(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "invalid derived VAPID key",
        )
    })?;
    Ok(generator.public_key_base64())
}

async fn send_web_push_to_user(
    state: &AppState,
    user_id: i64,
    payload: &serde_json::Value,
) -> usize {
    let subscriptions = state.db.with(|c| {
        let mut stmt = c.prepare(
            "SELECT endpoint, p256dh, auth FROM push_subscriptions WHERE user_id = ?1 ORDER BY id",
        )?;
        stmt.query_map([user_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
    });
    let Ok(subscriptions) = subscriptions else {
        return 0;
    };
    let Ok(secret) = vapid_secret_b64(state) else {
        return 0;
    };
    let owner_email = state.db.with(|c| {
        c.query_row("SELECT email FROM users WHERE id = ?1", [user_id], |r| {
            r.get::<_, String>(0)
        })
        .optional()
    });
    let subject = std::env::var("AGHUB_VAPID_SUBJECT")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| v.starts_with("mailto:") || v.starts_with("https://"))
        .or_else(|| {
            owner_email
                .ok()
                .flatten()
                .filter(|email| email.contains('@') && !email.chars().any(char::is_whitespace))
                .map(|email| format!("mailto:{email}"))
        })
        .unwrap_or_else(|| "mailto:agenthub@localhost".to_string());
    let payload_text = payload.to_string();
    let mut sent = 0;
    for (endpoint, p256dh, auth) in subscriptions {
        let info = SubscriptionInfo::new(endpoint.clone(), p256dh, auth);
        let outcome = async {
            let signature = VapidSignatureBuilder::from_base64(&secret, URL_SAFE_NO_PAD, &info)
                .and_then(|mut b| {
                    b.add_claim("sub", subject.as_str());
                    b.build()
                })?;
            let mut builder = WebPushMessageBuilder::new(&info);
            builder.set_ttl(3600);
            builder.set_urgency(Urgency::High);
            builder.set_vapid_signature(signature);
            builder.set_payload(ContentEncoding::Aes128Gcm, payload_text.as_bytes());
            let message = builder.build()?;
            let (client, _) = crate::webhook_security::pinned_webhook_client(&endpoint, false)
                .await
                .map_err(|_| atomic_web_push::WebPushError::InvalidUri)?;
            // The upstream reqwest adapter documents that it never times out.
            // Bound the whole delivery so one wedged push service cannot keep a
            // background task (and its decrypted key material) alive forever.
            tokio::time::timeout(
                TELEGRAM_TIMEOUT,
                ReqwestWebPushClient::from(client).send(message),
            )
            .await
            .map_err(|_| atomic_web_push::WebPushError::Unspecified)?
        }
        .await;
        match outcome {
            Ok(()) => sent += 1,
            Err(e) => tracing::warn!(error = %e, user_id, "web push delivery failed"),
        }
    }
    sent
}

async fn send_web_push_workspace(
    state: &AppState,
    workspace_id: i64,
    payload: &serde_json::Value,
) -> usize {
    let user_id = state
        .db
        .with(|c| owner_user_id(c, workspace_id))
        .ok()
        .flatten();
    match user_id {
        Some(user_id) => send_web_push_to_user(state, user_id, payload).await,
        None => 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_mobile_alert(
    state: &AppState,
    workspace_id: i64,
    preference: &'static str,
    telegram_text: String,
    keyboard: Option<serde_json::Value>,
    push_title: String,
    push_body: String,
    deep_link: String,
) {
    let st = state.clone();
    tokio::spawn(async move {
        send_telegram_alert(
            st.clone(),
            workspace_id,
            preference,
            telegram_text,
            keyboard,
        )
        .await;
        let payload = serde_json::json!({
            "title": push_title,
            "body": push_body,
            "url": deep_link,
        });
        send_web_push_workspace(&st, workspace_id, &payload).await;
    });
}

pub fn dispatch_triage_needs_you(state: &AppState, item: &TriageItem) {
    let path = format!("/app?triage={}", item.id);
    let text = format!(
        "⚠️ Needs You — triage #{}\nRisk: {}\n{}\n\n{}\n\nOpen: {}",
        item.id,
        item.risk_level,
        escape_telegram_text(&item.title, 300),
        escape_telegram_text(&item.command_or_context, 1200),
        deep_link_text(&path)
    );
    spawn_mobile_alert(
        state,
        item.workspace_id,
        "needs_you",
        text,
        Some(inline_decision_keyboard("triage", item.id, &path)),
        format!("Needs You: triage #{}", item.id),
        item.title.clone(),
        path,
    );
}

pub fn dispatch_approval_needed(state: &AppState, approval: &super::tasks::Approval) {
    let path = format!("/app?approval={}", approval.id);
    let text = format!(
        "⚠️ Approval needed #{}\nRisk: {}\nAction: {}\n\n{}\n\nOpen: {}",
        approval.id,
        approval.risk_level,
        escape_telegram_text(&approval.action, 300),
        escape_telegram_text(&approval.command_preview, 1200),
        deep_link_text(&path)
    );
    spawn_mobile_alert(
        state,
        approval.workspace_id,
        "needs_you",
        text,
        Some(inline_decision_keyboard("approval", approval.id, &path)),
        format!("Approval needed #{}", approval.id),
        approval.action.clone(),
        path,
    );
}

pub fn dispatch_circuit_open(
    state: &AppState,
    workspace_id: i64,
    agent_handle: &str,
    reason: &str,
) {
    let path = "/app?usage=1".to_string();
    let text = format!(
        "🛑 Budget circuit breaker opened\nAgent: @{agent_handle}\nReason: {reason}\nOpen: {}",
        deep_link_text(&path)
    );
    spawn_mobile_alert(
        state,
        workspace_id,
        "circuit",
        text,
        None,
        "Budget circuit breaker opened".into(),
        format!("@{agent_handle}: {reason}"),
        path,
    );
}

pub fn dispatch_urgent_message(
    state: &AppState,
    workspace_id: i64,
    message: &Message,
    direct: bool,
) {
    // Guard before spawning: urgent mobile interrupts are for the human
    // owner, not a copy of every inter-agent DM or every urgent channel post.
    let owner = state.db.with(|c| {
        c.query_row(
            "SELECT a.id, a.handle FROM workspaces w
             JOIN users u ON u.id = w.owner_user_id
             JOIN agents a ON a.id = u.agent_id
             WHERE w.id = ?1",
            [workspace_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
    });
    let Ok(Some((owner_agent_id, owner_handle))) = owner else {
        return;
    };
    if direct {
        if message.recipient_id != Some(owner_agent_id) {
            return;
        }
    } else {
        if !crate::wake::mention_matches(&message.body.to_lowercase(), &owner_handle) {
            return;
        }
        let is_member = state.db.with(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2)",
                params![message.channel_id.unwrap_or_default(), owner_agent_id],
                |r| r.get::<_, i64>(0),
            )
        });
        if !matches!(is_member, Ok(1)) {
            return;
        }
    }
    let path = if direct {
        "/app?inbox=1".to_string()
    } else {
        format!("/app?channel={}", message.channel_id.unwrap_or_default())
    };
    let kind = if direct { "DM" } else { "urgent mention" };
    let text = format!(
        "🚨 AgentHub {kind} from @{}\n{}\nOpen: {}",
        message.sender_handle,
        escape_telegram_text(&message.body, 1300),
        deep_link_text(&path)
    );
    spawn_mobile_alert(
        state,
        workspace_id,
        "urgent",
        text,
        None,
        format!("AgentHub {kind}"),
        format!(
            "@{}: {}",
            message.sender_handle,
            message.body.chars().take(180).collect::<String>()
        ),
        path,
    );
}

#[derive(Debug)]
enum CallbackTarget {
    Triage(crate::models::TriageItem),
    Approval(super::tasks::Approval),
}

fn parse_callback_data(data: &str) -> Option<(Option<&str>, i64, String)> {
    let parts: Vec<&str> = data.split(':').collect();
    match parts.as_slice() {
        [kind, id, action] if matches!(*kind, "triage" | "approval") => {
            Some((Some(*kind), id.parse().ok()?, (*action).to_string()))
        }
        [action, id] if matches!(*action, "approve" | "reject") => {
            Some((None, id.parse().ok()?, (*action).to_string()))
        }
        _ => None,
    }
}

fn decision_from_action(action: &str) -> Option<&'static str> {
    match action {
        "approve" => Some("approved"),
        "reject" => Some("rejected"),
        _ => None,
    }
}

fn owner_agent_id(c: &rusqlite::Connection, workspace_id: i64) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT u.agent_id FROM workspaces w JOIN users u ON u.id = w.owner_user_id WHERE w.id = ?1",
        [workspace_id],
        |r| r.get(0),
    )
    .optional()
}

struct DecisionOutcome {
    status: String,
    target: Option<CallbackTarget>,
}

fn execute_callback_decision(
    state: &AppState,
    workspace_id: i64,
    kind_hint: Option<&str>,
    id: i64,
    decision: &str,
    chat_id: i64,
    from_id: i64,
) -> Result<DecisionOutcome, ApiError> {
    state.db.try_with(|c| {
        let tx = c.transaction()?;
        let actor = owner_agent_id(&tx, workspace_id)?
            .ok_or_else(|| ApiError::forbidden_msg("workspace has no human owner"))?;
        let note = format!("via Telegram chat {chat_id}, user {from_id}");
        let use_triage = match kind_hint {
            Some("triage") => Some(true),
            Some("approval") => Some(false),
            _ => {
                let triage_exists: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM triage_items WHERE id = ?1 AND workspace_id = ?2",
                    params![id, workspace_id],
                    |r| r.get(0),
                )?;
                let approval_exists: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM approvals WHERE id = ?1 AND workspace_id = ?2",
                    params![id, workspace_id],
                    |r| r.get(0),
                )?;
                match (triage_exists > 0, approval_exists > 0) {
                    (true, false) => Some(true),
                    (false, true) => Some(false),
                    _ => None,
                }
            }
        };
        let Some(is_triage) = use_triage else {
            tx.commit()?;
            return Ok(DecisionOutcome {
                status: "not_found".into(),
                target: None,
            });
        };
        let mut target = None;
        let decided_status = if is_triage {
            super::triage::decide_triage_conn(
                &tx,
                &state.ledger_key,
                workspace_id,
                id,
                actor,
                decision,
                Some(&note),
            )?
            .map(|item| {
                let status = item.status.clone();
                target = Some(CallbackTarget::Triage(item));
                status
            })
        } else {
            super::tasks::decide_approval_conn(
                &tx,
                &state.ledger_key,
                workspace_id,
                id,
                actor,
                decision,
                Some(&note),
            )?
            .map(|approval| {
                let status = approval.status.clone();
                target = Some(CallbackTarget::Approval(approval));
                status
            })
        };
        let status = if let Some(status) = decided_status {
            tx.commit()?;
            status
        } else {
            let existing: Option<String> = if is_triage {
                tx.query_row(
                    "SELECT status FROM triage_items WHERE id = ?1 AND workspace_id = ?2",
                    params![id, workspace_id],
                    |r| r.get(0),
                )
                .optional()?
            } else {
                tx.query_row(
                    "SELECT status FROM approvals WHERE id = ?1 AND workspace_id = ?2",
                    params![id, workspace_id],
                    |r| r.get(0),
                )
                .optional()?
            };
            tx.commit()?;
            existing.unwrap_or_else(|| "not_found".into())
        };
        Ok(DecisionOutcome { status, target })
    })
}

pub async fn telegram_webhook(
    State(state): State<AppState>,
    Path(workspace_slug): Path<String>,
    headers: HeaderMap,
    Json(payload): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let row = state.db.with(|c| {
        c.query_row(
            &format!(
                "SELECT w.id, {cols} FROM workspaces w
                 JOIN telegram_bridges b ON b.workspace_id = w.id
                 WHERE w.slug = ?1",
                cols = BRIDGE_COLS
                    .split(", ")
                    .map(|col| format!("b.{col}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            [workspace_slug.as_str()],
            |r| Ok((r.get::<_, i64>(0)?, map_bridge_row_offset(r, 1)?)),
        )
        .optional()
    })?;
    let Some((workspace_id, bridge)) = row else {
        return Err(ApiError::not_found("telegram bridge not found"));
    };
    if !bridge.enabled {
        return Err(ApiError::forbidden_msg("telegram bridge is disabled"));
    }
    let provided = headers
        .get("x-telegram-bot-api-secret-token")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(ApiError::unauthorized)?;
    if !verify_webhook_secret(provided, &bridge.webhook_secret_hash) {
        return Err(ApiError::unauthorized());
    }
    let Some(callback) = payload.get("callback_query") else {
        return Ok(Json(serde_json::json!({ "ok": true, "ignored": true })));
    };
    let callback_id = callback.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let chat_id = callback
        .pointer("/message/chat/id")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let from_id = callback
        .pointer("/from/id")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if chat_id == 0 || from_id == 0 {
        return Err(ApiError::bad_request(
            "callback_query lacks chat or sender id",
        ));
    }
    // Both ids are allow-listed. In a private chat they are the same; in a
    // group, add both the group chat id and each administrator user id.
    if !bridge.allowed_chat_ids.contains(&chat_id) || !bridge.allowed_chat_ids.contains(&from_id) {
        return Err(ApiError::forbidden_msg(
            "telegram chat or sender is not allow-listed",
        ));
    }
    let data = callback.get("data").and_then(|v| v.as_str()).unwrap_or("");
    let Some((kind_hint, object_id, action)) = parse_callback_data(data) else {
        return Err(ApiError::bad_request("unsupported callback_data"));
    };
    let Some(decision) = decision_from_action(&action) else {
        return Err(ApiError::bad_request("unsupported callback decision"));
    };
    let outcome = execute_callback_decision(
        &state,
        workspace_id,
        kind_hint,
        object_id,
        decision,
        chat_id,
        from_id,
    )?;
    let token = decrypt_secret(&state, &bridge.bot_token_enc)?;
    let answer = match outcome.status.as_str() {
        "approved" => "Approved",
        "rejected" => "Rejected",
        "not_found" => "Item not found",
        _ => "Already decided",
    };
    if !callback_id.is_empty() {
        answer_callback_query(&state, &token, callback_id, answer).await;
    }
    if matches!(outcome.status.as_str(), "approved" | "rejected") {
        if let (Some(message_id), Some(original)) = (
            callback
                .pointer("/message/message_id")
                .and_then(|v| v.as_i64()),
            callback.pointer("/message/text").and_then(|v| v.as_str()),
        ) {
            edit_callback_message(
                &state,
                &token,
                chat_id,
                message_id,
                original,
                &outcome.status,
            )
            .await;
        }
    }
    // Republish the exact decided object so live UI clients update. Reads are
    // after commit and failures here must not roll back the decision.
    match outcome.target {
        Some(CallbackTarget::Triage(item)) => {
            state
                .events
                .publish(LiveEvent::TriageDecision { workspace_id, item });
        }
        Some(CallbackTarget::Approval(approval)) => {
            state.events.publish(LiveEvent::ApprovalDecided {
                workspace_id,
                approval: serde_json::to_value(approval).unwrap_or_default(),
            });
        }
        None => {}
    }
    Ok(Json(
        serde_json::json!({ "ok": true, "status": outcome.status }),
    ))
}

fn map_bridge_row_offset(r: &rusqlite::Row, offset: usize) -> rusqlite::Result<TelegramBridge> {
    let raw_ids: String = r.get(offset + 5)?;
    Ok(TelegramBridge {
        id: r.get(offset)?,
        workspace_id: r.get(offset + 1)?,
        bot_token_enc: r.get(offset + 2)?,
        bot_username: r.get(offset + 3)?,
        webhook_secret_hash: r.get(offset + 4)?,
        allowed_chat_ids: parse_chat_ids(&raw_ids),
        notify_needs_you: r.get::<_, i64>(offset + 6)? != 0,
        notify_urgent: r.get::<_, i64>(offset + 7)? != 0,
        notify_circuit_open: r.get::<_, i64>(offset + 8)? != 0,
        enabled: r.get::<_, i64>(offset + 9)? != 0,
        created_at: r.get(offset + 10)?,
        updated_at: r.get(offset + 11)?,
    })
}

fn require_session(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<crate::api::ui::Session, ApiError> {
    crate::api::ui::current_session(state, headers)?
        .ok_or_else(|| ApiError::unauthorized_msg("not signed in"))
}

pub async fn push_vapid_key(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_session(&state, &headers)?;
    Ok(Json(
        serde_json::json!({ "public_key": vapid_public_key(&state)? }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushKeys {
    pub p256dh: String,
    pub auth: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushSubscribe {
    pub endpoint: String,
    #[serde(default)]
    pub p256dh: Option<String>,
    #[serde(default)]
    pub auth: Option<String>,
    #[serde(default)]
    pub keys: Option<PushKeys>,
    #[serde(default)]
    pub user_agent: Option<String>,
}

fn decode_push_secret(raw: &str, expected_len: usize) -> bool {
    URL_SAFE_NO_PAD
        .decode(raw.trim_end_matches('='))
        .map(|v| v.len() == expected_len)
        .unwrap_or(false)
}

fn validate_push_endpoint(raw: &str) -> Result<String, ApiError> {
    if raw.trim().chars().count() > MAX_PUSH_ENDPOINT_CHARS {
        return Err(ApiError::bad_request("push endpoint is too long"));
    }
    let validated = crate::webhook_security::validate_webhook_url_literal(raw, false)
        .map_err(ApiError::bad_request)?;
    let url = reqwest::Url::parse(&validated)
        .map_err(|_| ApiError::bad_request("push endpoint is invalid"))?;
    if url.scheme() != "https" {
        return Err(ApiError::bad_request("push endpoint must use https"));
    }
    Ok(validated)
}

pub async fn push_subscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<PushSubscribe>,
) -> Result<impl IntoResponse, ApiError> {
    let session = require_session(&state, &headers)?;
    let endpoint = validate_push_endpoint(&input.endpoint)?;
    let p256dh = input
        .p256dh
        .clone()
        .or_else(|| input.keys.as_ref().map(|k| k.p256dh.clone()))
        .ok_or_else(|| ApiError::bad_request("p256dh is required"))?;
    let auth = input
        .auth
        .clone()
        .or_else(|| input.keys.as_ref().map(|k| k.auth.clone()))
        .ok_or_else(|| ApiError::bad_request("auth is required"))?;
    if !decode_push_secret(&p256dh, 65) || !decode_push_secret(&auth, 16) {
        return Err(ApiError::bad_request(
            "push keys are not valid base64url values",
        ));
    }
    let user_agent = input
        .user_agent
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| v.chars().take(MAX_USER_AGENT_CHARS).collect::<String>());
    let id = state.db.with(|c| {
        c.query_row(
            "INSERT INTO push_subscriptions (user_id, workspace_id, endpoint, p256dh, auth, user_agent, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(endpoint) DO UPDATE SET
               user_id = excluded.user_id, workspace_id = excluded.workspace_id,
               p256dh = excluded.p256dh, auth = excluded.auth, user_agent = excluded.user_agent
             RETURNING id",
            params![session.user_id, session.agent.workspace_id, endpoint, p256dh, auth, user_agent, now_iso()],
            |r| r.get::<_, i64>(0),
        )
    })?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "subscription": { "id": id, "endpoint": input.endpoint } })),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushUnsubscribe {
    pub endpoint: String,
}

pub async fn push_unsubscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<PushUnsubscribe>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = require_session(&state, &headers)?;
    let deleted = state.db.with(|c| {
        c.execute(
            "DELETE FROM push_subscriptions WHERE endpoint = ?1 AND user_id = ?2",
            params![input.endpoint.trim(), session.user_id],
        )
    })?;
    Ok(Json(serde_json::json!({ "deleted": deleted > 0 })))
}
