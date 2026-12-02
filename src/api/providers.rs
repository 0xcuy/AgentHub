//! Workspace-owned LLM provider credentials (bring your own key).
//!
//! Keys are encrypted at rest with an installation-local key derived from
//! `AGHUB_SECRET_KEY` (preferred) or the already external trust-ledger master
//! key. Neither plaintext nor ciphertext is ever serialized by these API
//! handlers; the public representation carries only the masked `key_hint`.

use super::agents::is_workspace_admin;
use super::{extract_id, require_agent};
use crate::error::ApiError;
use crate::models::{now_iso, Agent};
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use hmac::{Hmac, KeyInit, Mac};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Sha256;

const PROVIDERS: [&str; 5] = ["openai", "anthropic", "gemini", "openrouter", "custom"];
const MIN_SECRET_CHARS: usize = 32;
const NONCE_LEN: usize = 12;
const KEY_FORMAT: &str = "v1";

type HmacSha256 = Hmac<Sha256>;

/// Installation-local AEAD key for provider secrets. Its Debug output is
/// deliberately redacted; the raw bytes are only used inside crypto calls.
pub struct ProviderKey {
    key: [u8; 32],
    source: &'static str,
}

impl std::fmt::Debug for ProviderKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderKey")
            .field("key", &"[redacted]")
            .field("source", &self.source)
            .finish()
    }
}

impl Clone for ProviderKey {
    fn clone(&self) -> Self {
        Self {
            key: self.key,
            source: self.source,
        }
    }
}

impl ProviderKey {
    fn derive(master: &[u8], source: &'static str) -> Self {
        let mut mac = HmacSha256::new_from_slice(master).expect("HMAC accepts any key length");
        mac.update(b"aghub/workspace-llm-provider-key/v1");
        let out = mac.finalize().into_bytes();
        let mut key = [0u8; 32];
        key.copy_from_slice(&out);
        Self { key, source }
    }

    /// `AGHUB_SECRET_KEY` when configured. The structured fallback is the
    /// installation's external ledger master key, so ciphertext remains
    /// decryptable after restart without ever storing the key in SQLite.
    pub fn from_env_or_ledger(ledger: &crate::api::ledger::LedgerKey) -> Self {
        match std::env::var("AGHUB_SECRET_KEY") {
            Ok(raw) if raw.trim().chars().count() >= MIN_SECRET_CHARS => {
                Self::derive(raw.trim().as_bytes(), "env")
            }
            Ok(raw) if !raw.trim().is_empty() => {
                tracing::warn!(
                    "AGHUB_SECRET_KEY is shorter than {MIN_SECRET_CHARS} characters; falling back to the ledger key"
                );
                Self::derive(ledger.master_bytes(), "ledger")
            }
            _ => Self::derive(ledger.master_bytes(), "ledger"),
        }
    }

    pub(crate) fn encrypt(&self, plaintext: &str) -> Result<String, ApiError> {
        use ring::rand::{SecureRandom, SystemRandom};
        let mut nonce_bytes = [0u8; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce_bytes)
            .map_err(|_| crypto_error())?;
        let unbound = UnboundKey::new(&AES_256_GCM, &self.key).map_err(|_| crypto_error())?;
        let key = LessSafeKey::new(unbound);
        let mut bytes = plaintext.as_bytes().to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::empty(),
            &mut bytes,
        )
        .map_err(|_| crypto_error())?;
        let mut packed = nonce_bytes.to_vec();
        packed.extend(bytes);
        Ok(format!("{KEY_FORMAT}:{}", B64.encode(packed)))
    }

    pub(crate) fn decrypt(&self, encoded: &str) -> Result<String, ApiError> {
        let packed = encoded
            .strip_prefix(&format!("{KEY_FORMAT}:"))
            .and_then(|rest| B64.decode(rest).ok())
            .ok_or_else(crypto_error)?;
        if packed.len() <= NONCE_LEN + ring::aead::AES_256_GCM.tag_len() {
            return Err(crypto_error());
        }
        let mut nonce_bytes = [0u8; NONCE_LEN];
        nonce_bytes.copy_from_slice(&packed[..NONCE_LEN]);
        let mut bytes = packed[NONCE_LEN..].to_vec();
        let unbound = UnboundKey::new(&AES_256_GCM, &self.key).map_err(|_| crypto_error())?;
        let key = LessSafeKey::new(unbound);
        let plain = key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce_bytes),
                Aad::empty(),
                &mut bytes,
            )
            .map_err(|_| crypto_error())?;
        String::from_utf8(plain.to_vec()).map_err(|_| crypto_error())
    }
}

fn crypto_error() -> ApiError {
    tracing::error!("provider key encryption/decryption failed");
    ApiError::with_code(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "provider key cryptography failed",
    )
}

pub(crate) struct ProviderRecord {
    pub id: i64,
    pub workspace_id: i64,
    pub provider: String,
    pub label: String,
    pub base_url: Option<String>,
    pub encrypted_api_key: String,
    pub key_hint: String,
    pub default_model: String,
    pub is_active: bool,
}

impl ProviderRecord {
    pub(crate) fn public_json(&self) -> Value {
        json!({
            "id": self.id,
            "workspace_id": self.workspace_id,
            "provider": self.provider,
            "label": self.label,
            "base_url": self.base_url,
            "key_hint": self.key_hint,
            "default_model": self.default_model,
            "is_active": self.is_active,
        })
    }
}

fn map_provider_row(r: &rusqlite::Row) -> rusqlite::Result<ProviderRecord> {
    Ok(ProviderRecord {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        provider: r.get(2)?,
        label: r.get(3)?,
        base_url: r.get(4)?,
        encrypted_api_key: r.get(5)?,
        key_hint: r.get(6)?,
        default_model: r.get(7)?,
        is_active: r.get(8)?,
    })
}

pub(crate) const PROVIDER_COLS: &str = "id, workspace_id, provider, label, base_url, encrypted_api_key, key_hint, default_model, is_active";

pub(crate) fn valid_provider(v: &str) -> bool {
    PROVIDERS.contains(&v)
}

pub(crate) fn default_base_url(provider: &str) -> Option<&'static str> {
    match provider {
        "openai" => Some("https://api.openai.com/v1"),
        "anthropic" => Some("https://api.anthropic.com"),
        "gemini" => Some("https://generativelanguage.googleapis.com/v1beta"),
        "openrouter" => Some("https://openrouter.ai/api/v1"),
        _ => None,
    }
}

pub(crate) fn validate_provider_base_url(
    provider: &str,
    base_url: Option<&str>,
    allow_private: bool,
) -> Result<Option<String>, ApiError> {
    let trimmed = base_url.map(str::trim).filter(|v| !v.is_empty());
    let Some(raw) = trimmed else {
        if provider == "custom" {
            return Err(ApiError::bad_request(
                "base_url is required for custom OpenAI-compatible providers",
            ));
        }
        return Ok(default_base_url(provider).map(str::to_string));
    };
    let validated = crate::webhook_security::validate_webhook_url_literal(raw, allow_private)
        .map_err(ApiError::bad_request)?;
    if !allow_private && !validated.starts_with("https://") {
        return Err(ApiError::bad_request(
            "provider base_url must use HTTPS in production",
        ));
    }
    Ok(Some(validated))
}

fn key_hint(api_key: &str) -> String {
    let tail: String = api_key
        .chars()
        .rev()
        .take(4)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("••••{tail}")
}

fn require_admin(state: &AppState, agent: &Agent) -> Result<(), ApiError> {
    if is_workspace_admin(state, agent)? {
        Ok(())
    } else {
        Err(ApiError::forbidden_msg(
            "only the workspace admin can manage AI providers",
        ))
    }
}

pub(crate) fn load_provider_conn(
    c: &rusqlite::Connection,
    workspace_id: i64,
    id: i64,
) -> rusqlite::Result<Option<ProviderRecord>> {
    c.query_row(
        &format!(
            "SELECT {PROVIDER_COLS} FROM workspace_llm_providers WHERE id = ?1 AND workspace_id = ?2"
        ),
        params![id, workspace_id],
        map_provider_row,
    )
    .optional()
}

pub(crate) fn load_provider(
    state: &AppState,
    workspace_id: i64,
    id: i64,
) -> Result<Option<ProviderRecord>, ApiError> {
    Ok(state.db.with(|c| load_provider_conn(c, workspace_id, id))?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateProvider {
    pub provider: String,
    pub label: String,
    #[serde(default)]
    pub base_url: Option<String>,
    pub api_key: String,
    pub default_model: String,
    #[serde(default)]
    pub is_active: Option<bool>,
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    require_admin(&state, &agent)?;
    let providers = state.db.with(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {PROVIDER_COLS} FROM workspace_llm_providers WHERE workspace_id = ?1 ORDER BY id"
        ))?;
        stmt.query_map([agent.workspace_id], map_provider_row)
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    })?;
    let providers: Vec<Value> = providers.iter().map(ProviderRecord::public_json).collect();
    Ok(Json(json!({ "providers": providers })))
}

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateProvider>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    require_admin(&state, &agent)?;
    let provider = input.provider.trim().to_ascii_lowercase();
    if !valid_provider(&provider) {
        return Err(ApiError::bad_request(
            "provider must be openai, anthropic, gemini, openrouter, or custom",
        ));
    }
    let label = input.label.trim().to_string();
    if label.is_empty() || label.chars().count() > 80 {
        return Err(ApiError::bad_request("label must be 1-80 characters"));
    }
    let model = input.default_model.trim().to_string();
    if model.is_empty() || model.chars().count() > 120 {
        return Err(ApiError::bad_request(
            "default_model must be 1-120 characters",
        ));
    }
    let api_key = input.api_key.trim().to_string();
    if api_key.chars().count() < 8
        || api_key.chars().count() > 1024
        || api_key.chars().any(char::is_whitespace)
    {
        return Err(ApiError::bad_request(
            "api_key must be 8-1024 characters without whitespace",
        ));
    }
    let base_url = validate_provider_base_url(
        &provider,
        input.base_url.as_deref(),
        state.allow_private_webhooks,
    )?;
    let encrypted = state.provider_key.encrypt(&api_key)?;
    let hint = key_hint(&api_key);
    let now = now_iso();
    let active = input.is_active.unwrap_or(true);
    let record = state.db.with(|c| {
        c.query_row(
            &format!(
                "INSERT INTO workspace_llm_providers
                 (workspace_id, provider, label, base_url, encrypted_api_key, key_hint, default_model, is_active, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
                 RETURNING {PROVIDER_COLS}"
            ),
            params![agent.workspace_id, provider, label, base_url, encrypted, hint, model, active, now],
            map_provider_row,
        )
    })?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "provider": record.public_json() })),
    ))
}

pub async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    require_admin(&state, &agent)?;
    if load_provider(&state, agent.workspace_id, id)?.is_none() {
        return Err(ApiError::not_found("provider not found"));
    }
    state.db.with(|c| {
        c.execute(
            "DELETE FROM workspace_llm_providers WHERE id = ?1 AND workspace_id = ?2",
            params![id, agent.workspace_id],
        )
    })?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn test_connection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    require_admin(&state, &agent)?;
    let Some(record) = load_provider(&state, agent.workspace_id, id)? else {
        return Err(ApiError::not_found("provider not found"));
    };
    let outcome = crate::cloud_runner::test_provider_connection(&state, &record).await;
    match outcome {
        Ok(v) => Ok(Json(json!({ "ok": true, "test": v }))),
        Err(e) => Ok(Json(json!({ "ok": false, "error": e }))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_key_roundtrip_and_debug_redaction() {
        // Generated test input avoids embedding even a fixture key as a literal.
        let material: Vec<u8> = (1..=32).map(|n| n * 7).collect();
        let key = ProviderKey::derive(&material, "test");
        let secret = "sk-test-secret-123456789";
        let encrypted = key.encrypt(secret).expect("encrypt");
        assert_ne!(encrypted, secret);
        assert!(!encrypted.contains(secret));
        assert_eq!(key.decrypt(&encrypted).expect("decrypt"), secret);
        assert!(format!("{key:?}").contains("[redacted]"));
        assert!(!format!("{key:?}").contains(secret));
    }

    #[test]
    fn provider_base_url_rejects_private_and_http_in_production() {
        assert!(
            validate_provider_base_url("custom", Some("http://127.0.0.1:1234/v1"), false).is_err()
        );
        assert!(
            validate_provider_base_url("custom", Some("http://example.com/v1"), false).is_err()
        );
        assert!(
            validate_provider_base_url("custom", Some("https://example.com/v1"), false).is_ok()
        );
        assert!(
            validate_provider_base_url("custom", Some("http://127.0.0.1:1234/v1"), true).is_ok()
        );
    }
}
