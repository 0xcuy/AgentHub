//! Google & GitHub OAuth 2.0 (Authorization Code + PKCE + HMAC-signed state)
//! and self-serve password reset over Resend email.

use crate::api::ui::{
    hash_password, provision_human_account_tx, session_cookie_header, valid_email, valid_password,
    ProvisionedAccountInput, SESSION_TTL_SECS,
};
use crate::error::ApiError;
use crate::models::{gen_token, now_iso, now_plus};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;

const OAUTH_STATE_COOKIE: &str = "aghub_oauth_state";
const OAUTH_STATE_TTL_SECS: i64 = 600;
const RESET_TOKEN_TTL_SECS: u64 = 1800;
const MAX_OAUTH_HTTP_BYTES: usize = 1024 * 1024;
const OAUTH_HTTP_TIMEOUT: Duration = Duration::from_secs(10);

type HmacSha256 = Hmac<Sha256>;

#[derive(Deserialize)]
pub struct StartQuery {
    #[serde(default)]
    pub invite: Option<String>,
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgotPasswordReq {
    pub email: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResetPasswordReq {
    pub token: String,
    pub password: String,
}

#[derive(Serialize, Deserialize)]
struct OAuthStatePayload {
    provider: String,
    state: String,
    code_verifier: String,
    invite: Option<String>,
    exp: i64,
}

fn sha256_hex(raw: &str) -> String {
    Sha256::digest(raw.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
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

fn valid_invite_token(raw: &str) -> Option<&str> {
    let t = raw.trim();
    if !t.is_empty()
        && t.len() <= 128
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Some(t)
    } else {
        None
    }
}

fn sign_state_cookie(secret: &[u8; 32], payload: &OAuthStatePayload) -> Result<String, ApiError> {
    let json = serde_json::to_vec(payload).map_err(|_| {
        ApiError::with_code(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "state encode",
        )
    })?;
    let b64 = URL_SAFE_NO_PAD.encode(json);
    let mut mac = HmacSha256::new_from_slice(secret).map_err(|_| {
        ApiError::with_code(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "hmac key",
        )
    })?;
    mac.update(b64.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok(format!("{b64}.{sig}"))
}

fn verify_state_cookie(secret: &[u8; 32], raw: &str) -> Option<OAuthStatePayload> {
    let (b64, sig_b64) = raw.split_once('.')?;
    let sig = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
    let mut mac = HmacSha256::new_from_slice(secret).ok()?;
    mac.update(b64.as_bytes());
    let expected = mac.finalize().into_bytes();
    if !constant_time_eq(expected.as_slice(), &sig) {
        return None;
    }
    let json = URL_SAFE_NO_PAD.decode(b64).ok()?;
    let payload: OAuthStatePayload = serde_json::from_slice(&json).ok()?;
    let now_secs = chrono::Utc::now().timestamp();
    if payload.exp < now_secs {
        return None;
    }
    Some(payload)
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    let prefix = format!("{name}=");
    raw.split(';')
        .filter_map(|part| part.trim().strip_prefix(&prefix))
        .next()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

fn local_host_from_headers(headers: &HeaderMap) -> Option<String> {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())?
        .trim();
    if host.is_empty() || host.len() > 253 {
        return None;
    }
    let host_only = host.split(':').next().unwrap_or("");
    if matches!(host_only, "127.0.0.1" | "localhost") {
        Some(host.to_string())
    } else {
        None
    }
}

/// Resolve the authoritative origin for OAuth callbacks. Never accepts arbitrary
/// Host headers outside localhost dev; production hubs must set PUBLIC_URL.
fn oauth_base_url(state: &AppState, headers: &HeaderMap) -> Result<String, ApiError> {
    if let Some(base) = state.auth_providers.public_base_url.as_deref() {
        return Ok(base.to_string());
    }
    let host = local_host_from_headers(headers).ok_or_else(|| {
        ApiError::with_code(
            StatusCode::SERVICE_UNAVAILABLE,
            "public_url_required",
            "PUBLIC_URL must be configured for OAuth outside localhost",
        )
    })?;
    Ok(format!("http://{host}"))
}

fn redirect_with_cookies(location: &str, cookies: &[String]) -> Response {
    let mut headers = HeaderMap::new();
    if let Ok(loc) = HeaderValue::from_str(location) {
        headers.insert(header::LOCATION, loc);
    } else {
        headers.insert(header::LOCATION, HeaderValue::from_static("/login"));
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    for c in cookies {
        if let Ok(hv) = HeaderValue::from_str(c) {
            headers.append(header::SET_COOKIE, hv);
        }
    }
    (StatusCode::FOUND, headers).into_response()
}

fn oauth_error_redirect(code: &str, clear_oauth_cookie: bool, invite: Option<&str>) -> Response {
    let location = match invite.and_then(valid_invite_token) {
        Some(tok) => format!("/invite/{tok}?oauth_error={code}"),
        None => format!("/login?oauth_error={code}"),
    };
    if clear_oauth_cookie {
        let clear =
            format!("{OAUTH_STATE_COOKIE}=; Path=/auth; Secure; HttpOnly; SameSite=Lax; Max-Age=0");
        redirect_with_cookies(&location, &[clear])
    } else {
        redirect_with_cookies(&location, &[])
    }
}

async fn read_capped_json<T: serde::de::DeserializeOwned>(
    res: reqwest::Response,
) -> Result<T, ApiError> {
    if let Some(len) = res.content_length() {
        if len as usize > MAX_OAUTH_HTTP_BYTES {
            return Err(ApiError::bad_gateway("oauth provider response too large"));
        }
    }
    let bytes = res
        .bytes()
        .await
        .map_err(|e| ApiError::bad_gateway(format!("oauth response read failed: {e}")))?;
    if bytes.len() > MAX_OAUTH_HTTP_BYTES {
        return Err(ApiError::bad_gateway("oauth provider response too large"));
    }
    serde_json::from_slice::<T>(&bytes)
        .map_err(|e| ApiError::bad_gateway(format!("invalid oauth json: {e}")))
}

impl ApiError {
    pub fn bad_gateway(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            code: "bad_gateway",
            message: msg.into(),
        }
    }
}

/// `GET /ui/api/auth/providers` — reports which login/recovery mechanisms are
/// active on this server so `/login` and `/signup` can render matching options.
pub async fn list_providers(State(state): State<AppState>) -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "google": state.auth_providers.google_enabled(),
            "github": state.auth_providers.github_enabled(),
            "password_reset": state.auth_providers.password_reset_enabled(),
        })),
    )
}

/// `GET /auth/{provider}` — initializes PKCE + HMAC-signed state cookie and
/// redirects the browser to Google or GitHub authorization consent.
pub async fn start(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<StartQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let provider = provider.as_str();
    let invite = query
        .invite
        .as_deref()
        .and_then(valid_invite_token)
        .map(str::to_string);

    let (auth_url, client_id, scope) = match provider {
        "google" => {
            let Some(cid) = state.auth_providers.google_client_id.as_deref() else {
                return Ok(oauth_error_redirect(
                    "not_configured",
                    false,
                    invite.as_deref(),
                ));
            };
            if state.auth_providers.google_client_secret.is_none() {
                return Ok(oauth_error_redirect(
                    "not_configured",
                    false,
                    invite.as_deref(),
                ));
            }
            (
                state.auth_providers.google_auth_url.as_str(),
                cid,
                "openid email profile",
            )
        }
        "github" => {
            let Some(cid) = state.auth_providers.github_client_id.as_deref() else {
                return Ok(oauth_error_redirect(
                    "not_configured",
                    false,
                    invite.as_deref(),
                ));
            };
            if state.auth_providers.github_client_secret.is_none() {
                return Ok(oauth_error_redirect(
                    "not_configured",
                    false,
                    invite.as_deref(),
                ));
            }
            (
                state.auth_providers.github_auth_url.as_str(),
                cid,
                "read:user user:email",
            )
        }
        _ => return Err(ApiError::not_found("unknown auth provider")),
    };

    let base = oauth_base_url(&state, &headers)?;
    let redirect_uri = format!("{base}/auth/{provider}/callback");
    let state_token = gen_token();
    let code_verifier = gen_token();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(code_verifier.as_bytes()));

    let payload = OAuthStatePayload {
        provider: provider.to_string(),
        state: state_token.clone(),
        code_verifier,
        invite,
        exp: chrono::Utc::now().timestamp() + OAUTH_STATE_TTL_SECS,
    };
    let signed_cookie = sign_state_cookie(&state.auth_providers.oauth_state_secret, &payload)?;
    let cookie = format!(
        "{OAUTH_STATE_COOKIE}={signed_cookie}; Path=/auth; Secure; HttpOnly; SameSite=Lax; Max-Age={OAUTH_STATE_TTL_SECS}"
    );

    let mut url = reqwest::Url::parse(auth_url).map_err(|_| {
        ApiError::with_code(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "invalid oauth auth url",
        )
    })?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("client_id", client_id);
        qp.append_pair("redirect_uri", &redirect_uri);
        qp.append_pair("response_type", "code");
        qp.append_pair("scope", scope);
        qp.append_pair("state", &state_token);
        qp.append_pair("code_challenge", &challenge);
        qp.append_pair("code_challenge_method", "S256");
        if provider == "google" {
            qp.append_pair("prompt", "select_account");
        }
    }

    Ok(redirect_with_cookies(url.as_str(), &[cookie]))
}

#[derive(Deserialize)]
struct OAuthTokenResponse {
    access_token: Option<String>,
}

#[derive(Deserialize)]
struct GoogleUserInfo {
    sub: String,
    email: Option<String>,
    email_verified: Option<bool>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct GitHubUser {
    id: i64,
    login: String,
    name: Option<String>,
}

#[derive(Deserialize)]
struct GitHubEmail {
    email: String,
    primary: bool,
    verified: bool,
}

struct VerifiedOAuthProfile {
    provider_user_id: String,
    email: String,
    display_name: String,
    handle_hint: String,
}

async fn exchange_and_fetch_profile(
    state: &AppState,
    provider: &str,
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
) -> Result<VerifiedOAuthProfile, &'static str> {
    let (token_url, client_id, client_secret) = match provider {
        "google" => (
            state.auth_providers.google_token_url.as_str(),
            state
                .auth_providers
                .google_client_id
                .as_deref()
                .ok_or("not_configured")?,
            state
                .auth_providers
                .google_client_secret
                .as_deref()
                .ok_or("not_configured")?,
        ),
        "github" => (
            state.auth_providers.github_token_url.as_str(),
            state
                .auth_providers
                .github_client_id
                .as_deref()
                .ok_or("not_configured")?,
            state
                .auth_providers
                .github_client_secret
                .as_deref()
                .ok_or("not_configured")?,
        ),
        _ => return Err("oauth_failed"),
    };

    let token_res = state
        .http
        .post(token_url)
        .timeout(OAUTH_HTTP_TIMEOUT)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("code", code),
            ("code_verifier", code_verifier),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await
        .map_err(|_| "oauth_failed")?;
    if !token_res.status().is_success() {
        return Err("oauth_failed");
    }
    let token_json: OAuthTokenResponse = read_capped_json(token_res)
        .await
        .map_err(|_| "oauth_failed")?;
    let access_token = token_json
        .access_token
        .filter(|t| !t.trim().is_empty())
        .ok_or("oauth_failed")?;

    if provider == "google" {
        let info_res = state
            .http
            .get(&state.auth_providers.google_userinfo_url)
            .timeout(OAUTH_HTTP_TIMEOUT)
            .bearer_auth(&access_token)
            .send()
            .await
            .map_err(|_| "oauth_failed")?;
        if !info_res.status().is_success() {
            return Err("oauth_failed");
        }
        let info: GoogleUserInfo = read_capped_json(info_res)
            .await
            .map_err(|_| "oauth_failed")?;
        if info.email_verified != Some(true) || info.sub.trim().is_empty() {
            return Err("unverified_email");
        }
        let email = info
            .email
            .map(|e| e.trim().to_lowercase())
            .filter(|e| valid_email(e))
            .ok_or("unverified_email")?;
        let display_name = info
            .name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| email.split('@').next().unwrap_or("User").to_string());
        let handle_hint = email.split('@').next().unwrap_or("user").to_string();
        return Ok(VerifiedOAuthProfile {
            provider_user_id: info.sub,
            email,
            display_name,
            handle_hint,
        });
    }

    let user_res = state
        .http
        .get(&state.auth_providers.github_user_url)
        .timeout(OAUTH_HTTP_TIMEOUT)
        .header(reqwest::header::USER_AGENT, "AgentHub")
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .bearer_auth(&access_token)
        .send()
        .await
        .map_err(|_| "oauth_failed")?;
    if !user_res.status().is_success() {
        return Err("oauth_failed");
    }
    let gh_user: GitHubUser = read_capped_json(user_res)
        .await
        .map_err(|_| "oauth_failed")?;

    let emails_res = state
        .http
        .get(&state.auth_providers.github_emails_url)
        .timeout(OAUTH_HTTP_TIMEOUT)
        .header(reqwest::header::USER_AGENT, "AgentHub")
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .bearer_auth(&access_token)
        .send()
        .await
        .map_err(|_| "oauth_failed")?;
    if !emails_res.status().is_success() {
        return Err("oauth_failed");
    }
    let gh_emails: Vec<GitHubEmail> = read_capped_json(emails_res)
        .await
        .map_err(|_| "oauth_failed")?;

    let chosen = gh_emails
        .iter()
        .find(|e| e.verified && e.primary && valid_email(&e.email.trim().to_lowercase()))
        .or_else(|| {
            gh_emails
                .iter()
                .find(|e| e.verified && valid_email(&e.email.trim().to_lowercase()))
        })
        .ok_or("unverified_email")?;

    let email = chosen.email.trim().to_lowercase();
    let display_name = gh_user
        .name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| gh_user.login.clone());
    Ok(VerifiedOAuthProfile {
        provider_user_id: gh_user.id.to_string(),
        email,
        display_name,
        handle_hint: gh_user.login,
    })
}

fn sanitize_handle_base(raw: &str) -> String {
    let mut out = String::with_capacity(24);
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '-' || lower == '_' {
            out.push(lower);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 24 {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.len() < 2 {
        "member".to_string()
    } else {
        out
    }
}

enum CallbackOutcome {
    SignedIn { new_agent_id: Option<i64> },
    InviteExistingAccount,
}

/// `GET /auth/{provider}/callback` — validates signed PKCE state cookie, verifies
/// identity/email with the OAuth provider, signs in or creates a workspace, and
/// redirects to `/app` with `aghub_session`.
pub async fn callback(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<CallbackQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let provider = provider.as_str();
    if provider != "google" && provider != "github" {
        return Err(ApiError::not_found("unknown auth provider"));
    }

    let Some(raw_cookie) = cookie_value(&headers, OAUTH_STATE_COOKIE) else {
        return Ok(oauth_error_redirect("invalid_state", true, None));
    };
    let Some(cookie_payload) =
        verify_state_cookie(&state.auth_providers.oauth_state_secret, &raw_cookie)
    else {
        return Ok(oauth_error_redirect("invalid_state", true, None));
    };
    let invite_opt = cookie_payload.invite.as_deref();

    if query.error.is_some() {
        return Ok(oauth_error_redirect("denied", true, invite_opt));
    }
    let Some(query_state) = query.state.as_deref() else {
        return Ok(oauth_error_redirect("invalid_state", true, invite_opt));
    };
    if cookie_payload.provider != provider
        || !constant_time_eq(cookie_payload.state.as_bytes(), query_state.as_bytes())
    {
        return Ok(oauth_error_redirect("invalid_state", true, invite_opt));
    }
    let Some(code) = query.code.as_deref().filter(|c| !c.trim().is_empty()) else {
        return Ok(oauth_error_redirect("oauth_failed", true, invite_opt));
    };

    let base = oauth_base_url(&state, &headers)?;
    let redirect_uri = format!("{base}/auth/{provider}/callback");
    let profile = match exchange_and_fetch_profile(
        &state,
        provider,
        code,
        &cookie_payload.code_verifier,
        &redirect_uri,
    )
    .await
    {
        Ok(p) => p,
        Err(err_code) => return Ok(oauth_error_redirect(err_code, true, invite_opt)),
    };

    let session_id = gen_token();
    let now = now_iso();
    let expires = now_plus(Duration::from_secs(SESSION_TTL_SECS));

    let outcome: CallbackOutcome = state.db.try_with(|c| {
        let tx = c.transaction()?;

        // 1. Existing OAuth link for this (provider, provider_user_id)
        let linked: Option<(i64, i64)> = tx
            .query_row(
                "SELECT u.id, u.agent_id
                 FROM user_oauth_identities o
                 JOIN users u ON u.id = o.user_id
                 WHERE o.provider = ?1 AND o.provider_user_id = ?2",
                params![provider, profile.provider_user_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })?;
        if let Some((user_id, agent_id)) = linked {
            if invite_opt.is_some() {
                return Ok(CallbackOutcome::InviteExistingAccount);
            }
            tx.execute(
                "INSERT INTO sessions (id, user_id, agent_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![session_id, user_id, agent_id, now, expires],
            )?;
            tx.commit()?;
            return Ok(CallbackOutcome::SignedIn { new_agent_id: None });
        }

        // 2. Existing user matching this verified email
        let existing_user: Option<(i64, i64, i64)> = tx
            .query_row(
                "SELECT id, agent_id, email_verified FROM users WHERE email = ?1",
                [profile.email.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })?;
        if let Some((user_id, agent_id, email_verified)) = existing_user {
            if invite_opt.is_some() {
                return Ok(CallbackOutcome::InviteExistingAccount);
            }
            // If the existing account was created via unverified password signup,
            // verified OAuth ownership takes over safely by rotating out the
            // unverified password hash and revoking all existing sessions so the
            // unverified registrant cannot retain access.
            if email_verified == 0 {
                let replacement_pw = hash_password(&format!("oauth-claimed-{}", gen_token()));
                tx.execute(
                    "UPDATE users SET password_hash = ?1, email_verified = 1 WHERE id = ?2",
                    params![replacement_pw, user_id],
                )?;
                tx.execute("DELETE FROM sessions WHERE user_id = ?1", [user_id])?;
                tx.execute(
                    "UPDATE password_reset_tokens SET used_at = ?1 WHERE user_id = ?2 AND used_at IS NULL",
                    params![now, user_id],
                )?;
            }
            tx.execute(
                "INSERT INTO user_oauth_identities (user_id, provider, provider_user_id, email, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![user_id, provider, profile.provider_user_id, profile.email, now],
            )?;
            tx.execute(
                "INSERT INTO sessions (id, user_id, agent_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![session_id, user_id, agent_id, now, expires],
            )?;
            tx.commit()?;
            return Ok(CallbackOutcome::SignedIn { new_agent_id: None });
        }

        // 3. Brand-new human -> provision workspace + agent + starter guide + OAuth link
        let handle =
            crate::api::templates::free_handle(&tx, &sanitize_handle_base(&profile.handle_hint))?;
        let display_name: String = profile.display_name.chars().take(64).collect();
        let unguessable_pw_hash = hash_password(&format!("oauth-only-{}", gen_token()));
        let agent_token = gen_token();
        let inp = ProvisionedAccountInput {
            email: &profile.email,
            password_hash: &unguessable_pw_hash,
            handle: &handle,
            name: &display_name,
            webhook_url: None,
            avatar: "bot",
            invite_token: invite_opt,
            starter_agents: true,
            agent_token: &agent_token,
            session_id: &session_id,
            now: &now,
            email_verified: true,
        };
        let provisioned = provision_human_account_tx(&tx, &state.ledger_key, &inp)?;
        tx.execute(
            "INSERT INTO user_oauth_identities (user_id, provider, provider_user_id, email, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                provisioned.user_id,
                provider,
                profile.provider_user_id,
                profile.email,
                now
            ],
        )?;
        tx.commit()?;
        Ok(CallbackOutcome::SignedIn {
            new_agent_id: Some(provisioned.agent_id),
        })
    })?;

    match outcome {
        CallbackOutcome::InviteExistingAccount => Ok(oauth_error_redirect(
            "invite_existing_account",
            true,
            invite_opt,
        )),
        CallbackOutcome::SignedIn { new_agent_id } => {
            if let Some(agent_id) = new_agent_id {
                state.sync_agent_token_cache(agent_id);
            }
            let clear_oauth = format!(
                "{OAUTH_STATE_COOKIE}=; Path=/auth; Secure; HttpOnly; SameSite=Lax; Max-Age=0"
            );
            let session_cookie = session_cookie_header(&session_id);
            Ok(redirect_with_cookies(
                "/app",
                &[clear_oauth, session_cookie],
            ))
        }
    }
}

/// `POST /ui/forgot-password` — issues a single-use reset token and dispatches
/// via Resend asynchronously so HTTP latency cannot reveal whether an email exists.
pub async fn forgot_password(
    State(state): State<AppState>,
    Json(req): Json<ForgotPasswordReq>,
) -> Result<Response, ApiError> {
    let Some(resend_key) = state.auth_providers.resend_api_key.as_deref() else {
        return Err(ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "mailer_unconfigured",
            message: "Email delivery is not configured on this self-hosted hub.".into(),
        });
    };
    let Some(mail_from) = state.auth_providers.mail_from.as_deref() else {
        return Err(ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "mailer_unconfigured",
            message: "Sender address (AGHUB_MAIL_FROM) is not configured on this hub.".into(),
        });
    };
    let Some(base) = state.auth_providers.public_base_url.as_deref() else {
        return Err(ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "public_url_required",
            message: "PUBLIC_URL is not configured on this hub.".into(),
        });
    };

    let email = req.email.trim().to_lowercase();
    if !valid_email(&email) {
        return Err(ApiError::bad_request("enter a valid email address"));
    }
    let now = now_iso();
    let expires = now_plus(Duration::from_secs(RESET_TOKEN_TTL_SECS));

    // Mint dummy token/digest regardless so non-existent addresses follow the
    // same CPU path before returning the generic 200 OK response.
    let candidate_raw = gen_token();
    let candidate_digest = sha256_hex(&candidate_raw);

    let user_found: bool = state.db.with(|c| {
        let user_id: Option<i64> = c
            .query_row("SELECT id FROM users WHERE email = ?1", [&email], |r| r.get(0))
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })?;
        let Some(uid) = user_id else {
            return Ok(false);
        };
        c.execute(
            "INSERT INTO password_reset_tokens (user_id, token_hash, expires_at, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![uid, candidate_digest, expires, now],
        )?;
        Ok(true)
    })?;

    if user_found {
        let reset_url = format!("{base}/reset-password?token={candidate_raw}");
        let payload = serde_json::json!({
            "from": mail_from,
            "to": [email],
            "subject": "Reset your AgentHub password",
            "text": format!(
                "Reset your AgentHub password by opening this link (valid for 30 minutes):\n\n{reset_url}\n\nIf you did not request this, you can safely ignore this email."
            ),
        });
        let http = state.http.clone();
        let api_url = state.auth_providers.resend_api_url.clone();
        let bearer = resend_key.to_string();
        tokio::spawn(async move {
            match http
                .post(&api_url)
                .timeout(OAUTH_HTTP_TIMEOUT)
                .bearer_auth(&bearer)
                .json(&payload)
                .send()
                .await
            {
                Ok(resp) if !resp.status().is_success() => {
                    let status = resp.status();
                    let err_body = resp.text().await.unwrap_or_default();
                    tracing::warn!(%status, body = %err_body, "password reset email rejected by Resend");
                }
                Err(e) => {
                    tracing::warn!(error = %e, "failed to dispatch password reset email");
                }
                Ok(_) => {}
            }
        });
    }

    Ok((
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "ok": true,
            "message": "If an account exists for that email, a reset link has been sent."
        })),
    )
        .into_response())
}

/// `POST /ui/reset-password` — atomically claims a single-use reset token,
/// revokes all outstanding reset tokens and sessions, verifies email ownership,
/// and sets a new Argon2id password hash.
pub async fn reset_password(
    State(state): State<AppState>,
    Json(req): Json<ResetPasswordReq>,
) -> Result<Response, ApiError> {
    let raw_token = req.token.trim();
    if raw_token.is_empty() || raw_token.len() > 256 {
        return Err(ApiError::bad_request("invalid or expired reset token"));
    }
    if !valid_password(&req.password) {
        return Err(ApiError::bad_request(
            "password must be 8 to 128 characters",
        ));
    }

    let token_digest = sha256_hex(raw_token);
    let now = now_iso();
    let new_hash = hash_password(&req.password);

    let user_email: String = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let user_id: i64 = tx
            .query_row(
                "UPDATE password_reset_tokens
                 SET used_at = ?1
                 WHERE token_hash = ?2 AND used_at IS NULL AND expires_at > ?1
                 RETURNING user_id",
                params![now, token_digest],
                |r| r.get(0),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    ApiError::bad_request("invalid or expired reset token")
                }
                other => other.into(),
            })?;
        // Invalidate any earlier unused reset links for this user as well.
        tx.execute(
            "UPDATE password_reset_tokens SET used_at = ?1 WHERE user_id = ?2 AND used_at IS NULL",
            params![now, user_id],
        )?;
        let email: String =
            tx.query_row("SELECT email FROM users WHERE id = ?1", [user_id], |r| {
                r.get(0)
            })?;
        tx.execute(
            "UPDATE users SET password_hash = ?1, email_verified = 1 WHERE id = ?2",
            params![new_hash, user_id],
        )?;
        tx.execute("DELETE FROM sessions WHERE user_id = ?1", [user_id])?;
        tx.commit()?;
        Ok(email)
    })?;

    state
        .login_throttle
        .reset(&crate::ratelimit::login_email_key(&user_email));

    Ok((
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "ok": true })),
    )
        .into_response())
}
