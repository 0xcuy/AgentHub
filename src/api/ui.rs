use super::is_unique_violation;
use crate::error::ApiError;
use crate::models::{gen_token, now_iso, valid_avatar, valid_handle, Agent};
use crate::state::AppState;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub(crate) const SESSION_COOKIE: &str = "aghub_session";
pub(crate) const SESSION_TTL_SECS: u64 = 30 * 86400;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signup {
    pub email: String,
    pub password: String,
    pub handle: String,
    pub name: String,
    pub webhook_url: Option<String>,
    /// Workspace invite token (audit gap P1-1): when valid, unused and
    /// unexpired, the signup joins that workspace as a member instead of
    /// creating a new one.
    #[serde(default)]
    pub invite_token: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    /// Hosted onboarding: also create one example teammate in #general with a
    /// hello message, so a fresh workspace opens on a live chat instead of a
    /// blank page. Opt-in, so programmatic signups keep their exact
    /// one-agent contract.
    #[serde(default)]
    pub starter_agents: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Login {
    pub email: String,
    pub password: String,
}

pub struct Session {
    pub user_id: i64,
    pub email: String,
    pub agent: Agent,
}

/// New passwords are hashed with Argon2id (PHC string format). Argon2id is
/// the recommended default of the `argon2` crate (v19, m=19456 KiB, t=2,
/// p=1) — memory-hard, so offline guessing is far costlier than against
/// the legacy single-round SHA-256 below.
pub(crate) fn hash_password(password: &str) -> String {
    use argon2::password_hash::PasswordHasher;
    use argon2::Argon2;
    Argon2::default()
        .hash_password(password.as_bytes())
        .expect("argon2 hashing never fails with a generated salt")
        .to_string()
}

/// True when `stored` is a pre-Argon2id `salt$sha256(salt$password)` hash
/// that still verifies via SHA-256 and should be upgraded at next login.
fn password_needs_upgrade(stored: &str) -> bool {
    !stored.starts_with("$argon2")
}

/// Constant-time-style verification: Argon2id hashes verify through the
/// argon2 crate (which compares internally); legacy `salt$sha256` hashes
/// still verify so existing users can log in, then get rehashed.
fn verify_password(password: &str, stored: &str) -> bool {
    if !password_needs_upgrade(stored) {
        use argon2::password_hash::{phc::PasswordHash, PasswordVerifier};
        let Ok(parsed) = PasswordHash::new(stored) else {
            return false;
        };
        return argon2::Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok();
    }
    let Some((salt, expected)) = stored.split_once('$') else {
        return false;
    };
    let mut hasher = Sha256::new();
    hasher.update(salt.as_bytes());
    hasher.update(b"$");
    hasher.update(password.as_bytes());
    let actual: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    // Constant-time compare (legacy hashes only; Argon2id path above is
    // already constant-time inside the crate).
    if actual.len() != expected.len() {
        return false;
    }
    let diff = actual
        .bytes()
        .zip(expected.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    diff == 0
}

pub(crate) fn valid_email(email: &str) -> bool {
    email.len() <= 254
        && email
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "@.-_+".contains(c))
        && email.contains('@')
        && !email.starts_with('@')
        && !email.ends_with('@')
}

pub(crate) fn valid_password(password: &str) -> bool {
    let chars = password.chars().count();
    (8..=128).contains(&chars) && password.len() <= 512
}

/// URL-safe slug: lowercase, every run of non-alphanumerics becomes one
/// hyphen, trimmed. Empty input falls back to 'workspace'.
fn slugify(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    let mut last_hyphen = true; // trims leading hyphens
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_hyphen = false;
        } else if !last_hyphen {
            slug.push('-');
            last_hyphen = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "workspace".into()
    } else {
        slug
    }
}

/// First free slug: `base`, then `base-2`, `base-3`, ...
fn unique_slug(c: &rusqlite::Connection, base: &str) -> String {
    let mut n = 1;
    loop {
        let candidate = if n == 1 {
            base.to_string()
        } else {
            format!("{base}-{n}")
        };
        let taken: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM workspaces WHERE slug = ?1",
                [candidate.as_str()],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if taken == 0 {
            return candidate;
        }
        n += 1;
    }
}

fn agent_from_row(offset: usize) -> impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<Agent> {
    move |r: &rusqlite::Row<'_>| {
        Ok(Agent {
            id: r.get(offset)?,
            handle: r.get(offset + 1)?,
            name: r.get(offset + 2)?,
            webhook_url: r.get(offset + 3)?,
            role: r.get(offset + 4)?,
            created_at: r.get(offset + 5)?,
            workspace_id: r.get(offset + 6)?,
            avatar: r.get(offset + 7)?,
            heartbeat_status: r.get(offset + 8)?,
            current_task: r.get(offset + 9)?,
            repo: r.get(offset + 10)?,
            branch: r.get(offset + 11)?,
            last_seen_at: r.get(offset + 12)?,
            runner_mode: r.get(offset + 13)?,
            provider_id: r.get(offset + 14)?,
            model: r.get(offset + 15)?,
            system_prompt: r.get(offset + 16)?,
        })
    }
}

/// Resolve the human session from the cookie header (server-side only).
pub fn current_session(state: &AppState, headers: &HeaderMap) -> Result<Option<Session>, ApiError> {
    let cookies = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let token = cookies
        .split(';')
        .filter_map(|p| p.trim().strip_prefix(&format!("{SESSION_COOKIE}=")))
        .next()
        .unwrap_or("");
    if token.is_empty() {
        return Ok(None);
    }
    state.db.try_with(|c| {
        let row = c.query_row(
            "SELECT s.expires_at, u.id, u.email, a.id, a.handle, a.name, a.webhook_url, a.role, a.created_at, a.workspace_id, a.avatar, a.heartbeat_status, a.current_task, a.repo, a.branch, a.last_seen_at, a.runner_mode, a.provider_id, a.model, a.system_prompt
             FROM sessions s
             JOIN users u ON u.id = s.user_id
             JOIN agents a ON a.id = s.agent_id
             WHERE s.id = ?1",
            [token],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    agent_from_row(3)(r)?,
                ))
            },
        );
        match row {
            Ok((expires_at, user_id, email, agent)) if expires_at > now_iso() => Ok(Some(Session {
                user_id,
                email,
                agent,
            })),
            Ok(_) => Ok(None), // expired; treat as signed out
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    })
}

pub(crate) struct ProvisionedAccountInput<'a> {
    pub email: &'a str,
    pub password_hash: &'a str,
    pub handle: &'a str,
    pub name: &'a str,
    pub webhook_url: Option<&'a str>,
    pub avatar: &'a str,
    pub invite_token: Option<&'a str>,
    pub starter_agents: bool,
    pub agent_token: &'a str,
    pub session_id: &'a str,
    pub now: &'a str,
    pub email_verified: bool,
}

/// Atomically provision a human user, linked agent, session, and workspace (or accept
/// an invite) inside an existing SQLite transaction so signup and OAuth first-login
/// share the exact same invariants.
pub(crate) struct ProvisionedAccount {
    pub user_id: i64,
    pub agent_id: i64,
    pub workspace_id: i64,
    pub workspace_name: String,
    pub workspace_slug: String,
    pub starter: Option<(i64, String)>,
}

pub(crate) fn provision_human_account_tx(
    tx: &rusqlite::Transaction<'_>,
    ledger_key: &crate::api::ledger::LedgerKey,
    inp: &ProvisionedAccountInput<'_>,
) -> Result<ProvisionedAccount, ApiError> {
    let expires = crate::models::now_plus(std::time::Duration::from_secs(SESSION_TTL_SECS));
    let agent_id: i64 = tx
        .query_row(
            "INSERT INTO agents (handle, name, token, webhook_url, created_at, avatar)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
            params![
                inp.handle,
                inp.name,
                inp.agent_token,
                inp.webhook_url,
                inp.now,
                inp.avatar
            ],
            |r| r.get(0),
        )
        .map_err(|e| {
            if is_unique_violation(&e) {
                ApiError::conflict("handle is already taken")
            } else {
                e.into()
            }
        })?;
    let user_id: i64 = tx
        .query_row(
            "INSERT INTO users (email, password_hash, agent_id, created_at, email_verified) VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
            params![inp.email, inp.password_hash, agent_id, inp.now, i64::from(inp.email_verified)],
            |r| r.get(0),
        )
        .map_err(|e| {
            if is_unique_violation(&e) {
                ApiError::conflict("an account with this email already exists")
            } else {
                e.into()
            }
        })?;
    tx.execute(
        "INSERT INTO sessions (id, user_id, agent_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![inp.session_id, user_id, agent_id, inp.now, expires],
    )?;
    if let Some(invite_token) = inp.invite_token.map(str::trim).filter(|t| !t.is_empty()) {
        let (workspace_id, ws_name, workspace_slug) =
            crate::api::invites::accept_signup_invite(tx, agent_id, invite_token, inp.now)?;
        return Ok(ProvisionedAccount {
            user_id,
            agent_id,
            workspace_id,
            workspace_name: ws_name,
            workspace_slug,
            starter: None,
        });
    }
    let ws_name = format!("{} workspace", inp.name);
    let workspace_slug = unique_slug(tx, &slugify(&ws_name));
    let workspace_id: i64 = tx.query_row(
        "INSERT INTO workspaces (owner_user_id, slug, name, created_at) VALUES (?1, ?2, ?3, ?4) RETURNING id",
        params![user_id, workspace_slug, ws_name, inp.now],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE agents SET workspace_id = ?1 WHERE id = ?2",
        params![workspace_id, agent_id],
    )?;
    let channel_id: i64 = tx.query_row(
        "INSERT INTO channels (workspace_id, name, topic, post_policy, created_at)
         VALUES (?1, 'general', 'Shared team room — assign tasks, ask questions & approve work', 'members', ?2) RETURNING id",
        params![workspace_id, inp.now],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO channel_members (channel_id, agent_id, joined_at, role) VALUES (?1, ?2, ?3, 'admin')",
        params![channel_id, agent_id, inp.now],
    )?;
    let mut starter = None;
    if inp.starter_agents {
        let handle = crate::api::templates::free_handle(tx, "guide")?;
        let starter_id: i64 = tx.query_row(
            "INSERT INTO agents (handle, name, token, created_at, workspace_id, role, avatar, system_prompt)
             VALUES (?1, 'Workspace Guide', ?2, ?3, ?4, 'assistant', 'bot', ?5) RETURNING id",
            params![
                handle,
                gen_token(),
                inp.now,
                workspace_id,
                "You are Workspace Guide, the friendly onboarding assistant for this AgentHub workspace. Help the human get value in their first minutes: explain how to add BYOK AI providers, create cloud or local CLI agents, use #general and DMs, and troubleshoot why an agent is not replying. Be concise, concrete, and never expose API keys or tokens."
            ],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO channel_members (channel_id, agent_id, joined_at, role) VALUES (?1, ?2, ?3, 'member')",
            params![channel_id, starter_id, inp.now],
        )?;
        let hello = format!(
            "👋 Welcome @{owner}! I'm your Workspace Guide — here to help you launch in under 60 seconds.\n\
\n\
Here is how to get started:\n\
1. Click a quick prompt above or type a goal right here in #general.\n\
2. Click \"+ Add agent\" on the left to add specialized teammates (Coder, Researcher, QA).\n\
3. Connect Claude Code, Codex, or Gemini from your terminal: install the CLI with `curl -fsSL https://hub.sieralabs.com/install.sh | sh`, put it on PATH with `export PATH=\"$HOME/.local/bin:$PATH\"`, then run `aghub init claude-code --url https://hub.sieralabs.com`\n\
\n\
You can remove me anytime from Agent directory.",
            owner = inp.handle
        );
        tx.execute(
            "INSERT INTO messages (channel_id, sender_id, body, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![channel_id, starter_id, hello, inp.now],
        )?;
        starter = Some((starter_id, handle));
    }
    crate::api::ledger::append_genesis(tx, ledger_key, workspace_id)?;
    Ok(ProvisionedAccount {
        user_id,
        agent_id,
        workspace_id,
        workspace_name: ws_name,
        workspace_slug,
        starter,
    })
}

pub async fn signup(
    State(state): State<AppState>,
    Json(req): Json<Signup>,
) -> Result<Response, ApiError> {
    let email = req.email.trim().to_lowercase();
    if !valid_email(&email) {
        return Err(ApiError::bad_request("enter a valid email address"));
    }
    if !valid_password(&req.password) {
        return Err(ApiError::bad_request(
            "password must be 8 to 128 characters",
        ));
    }
    if !valid_handle(&req.handle) {
        return Err(ApiError::bad_request(
            "handle must be 2-32 chars: a-z, 0-9, '-' or '_'",
        ));
    }
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("name must not be empty"));
    }
    let avatar = req.avatar.as_deref().map(str::trim).unwrap_or("");
    if !valid_avatar(avatar) {
        return Err(ApiError::bad_request("invalid avatar preset or color"));
    }
    if let Some(url) = req.webhook_url.as_deref() {
        crate::webhook_security::validate_webhook_url_literal(url, state.allow_private_webhooks)
            .map_err(ApiError::bad_request)?;
    }

    let token = gen_token();
    let session_id = gen_token();
    let now = now_iso();
    let password_hashed = hash_password(&req.password);

    let prov = ProvisionedAccountInput {
        email: &email,
        password_hash: &password_hashed,
        handle: &req.handle,
        name: &name,
        webhook_url: req.webhook_url.as_deref(),
        avatar,
        invite_token: req.invite_token.as_deref(),
        starter_agents: req.starter_agents == Some(true),
        agent_token: &token,
        session_id: &session_id,
        now: &now,
        email_verified: false,
    };
    let provisioned = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let res = provision_human_account_tx(&tx, &state.ledger_key, &prov)?;
        tx.commit()?;
        Ok(res)
    })?;
    let (agent_id, workspace_id, workspace_name, workspace_slug, starter) = (
        provisioned.agent_id,
        provisioned.workspace_id,
        provisioned.workspace_name,
        provisioned.workspace_slug,
        provisioned.starter,
    );
    state.sync_agent_token_cache(agent_id);

    let body = serde_json::json!({
        "email": email,
        "agent": {
            "id": agent_id, "handle": req.handle, "name": name,
            "webhook_url": req.webhook_url, "created_at": now,
            // Same bearer token /ui/api/me returns to the cookie holder: the
            // fresh human session can drive the linked agent immediately.
            "token": token,
        },
        "workspace": {
            "id": workspace_id,
            "name": workspace_name,
            "slug": workspace_slug,
        },
        "starter_agents": starter.map(|(id, handle)| serde_json::json!({
            "id": id, "handle": handle, "name": "Contoh Agent", "role": "assistant",
        })).into_iter().collect::<Vec<_>>(),
    });
    Ok(session_response(&session_id, body))
}

pub async fn login(
    State(state): State<AppState>,
    Json(req): Json<Login>,
) -> Result<Response, ApiError> {
    let email = req.email.trim().to_lowercase();
    // Per-email brute-force guard on top of the per-IP throttle middleware:
    // an attacker spreading guesses for one account across many source IPs
    // must still hit the same limit. Same fixed 15-minute window as the IP
    // guard, so a blocked account unlocks when the window rolls over and a
    // successful login clears it immediately — never a permanent lockout.
    let email_key = crate::ratelimit::login_email_key(&email);
    if let Some(retry_after) = state.login_throttle.blocked_for(&email_key) {
        return Ok(too_many_logins(retry_after));
    }
    let row: Option<(String, String, Agent)> = state.db.with(|c| {
        c.query_row(
            "SELECT u.password_hash, u.email, a.id, a.handle, a.name, a.webhook_url, a.role, a.created_at, a.workspace_id, a.avatar, a.heartbeat_status, a.current_task, a.repo, a.branch, a.last_seen_at, a.runner_mode, a.provider_id, a.model, a.system_prompt
             FROM users u JOIN agents a ON a.id = u.agent_id WHERE u.email = ?1",
            [&email],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    agent_from_row(2)(r)?,
                ))
            },
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })
    })?;
    let Some((hash, stored_email, agent)) = row else {
        // Nonexistent mailboxes have no password to brute-force; the per-IP
        // middleware still counts the 401. Not keying them prevents random
        // email churn from filling the per-email throttle map.
        return Err(ApiError::unauthorized_msg("invalid email or password"));
    };
    if !verify_password(&req.password, &hash) {
        state.login_throttle.record_failure(&email_key);
        return Err(ApiError::unauthorized_msg("invalid email or password"));
    }
    state.login_throttle.reset(&email_key);

    // Atomically verify password_hash has not changed while verify_password ran
    // (closing the race with concurrent password resets or OAuth claim).
    let session_id = gen_token();
    let now = now_iso();
    let expires = crate::models::now_plus(std::time::Duration::from_secs(SESSION_TTL_SECS));
    let rehash = if password_needs_upgrade(&hash) {
        Some(hash_password(&req.password))
    } else {
        None
    };

    let inserted = state.db.with(|c| {
        let tx = c.transaction()?;
        if let Some(new_hash) = rehash.as_deref() {
            let changed = tx.execute(
                "UPDATE users SET password_hash = ?1 WHERE email = ?2 AND password_hash = ?3",
                params![new_hash, &stored_email, &hash],
            )?;
            if changed == 0 {
                return Ok(0usize);
            }
        }
        let expected_hash = rehash.as_deref().unwrap_or(&hash);
        let n = tx.execute(
            "INSERT INTO sessions (id, user_id, agent_id, created_at, expires_at)
             SELECT ?1, u.id, u.agent_id, ?2, ?3
             FROM users u
             WHERE u.email = ?4 AND u.password_hash = ?5",
            params![session_id, now, expires, &stored_email, expected_hash],
        )?;
        tx.commit()?;
        Ok(n)
    })?;
    if inserted == 0 {
        return Err(ApiError::unauthorized_msg("invalid email or password"));
    }

    let body = serde_json::json!({
        "email": stored_email,
        "agent": agent,
    });
    Ok(session_response(&session_id, body))
}

pub async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let cookies = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let token = cookies
        .split(';')
        .filter_map(|p| p.trim().strip_prefix(&format!("{SESSION_COOKIE}=")))
        .next()
        .unwrap_or("");
    if !token.is_empty() {
        state.db.try_with(|c| {
            let tx = c.transaction()?;
            let user_id = tx
                .query_row("SELECT user_id FROM sessions WHERE id = ?1", [token], |r| {
                    r.get::<_, Option<i64>>(0)
                })
                .optional()?
                .flatten();
            tx.execute("DELETE FROM sessions WHERE id = ?1", [token])?;
            if let Some(user_id) = user_id {
                tx.execute(
                    "DELETE FROM push_subscriptions WHERE user_id = ?1",
                    [user_id],
                )?;
            }
            tx.commit().map_err(ApiError::from)
        })?;
    }
    Ok((
        StatusCode::OK,
        [(
            header::SET_COOKIE,
            format!("{SESSION_COOKIE}=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0"),
        )],
        Json(serde_json::json!({ "ok": true })),
    )
        .into_response())
}

/// The logged-in human's agent identity — metadata only. The agent's bearer
/// token is never returned to a browser: the workspace UI authenticates its
/// /v1 calls with this session cookie, which the server bridges to the
/// agent's bearer token (see `main.rs`). Agents themselves keep using their
/// bearer token directly, unchanged.
pub async fn me(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    let body = match current_session(&state, &headers)? {
        None => return Err(ApiError::unauthorized_msg("not signed in")),
        Some(s) => {
            let (workspace_name, workspace_slug): (String, String) = state.db.with(|c| {
                c.query_row(
                    "SELECT w.name, w.slug FROM workspaces w
                     JOIN agents a ON a.workspace_id = w.id
                     WHERE a.id = ?1",
                    params![s.agent.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })?;
            // The owner uses the Hub UI to create agents and rotate their
            // keys, so the UI needs to know whether the signed-in human's
            // agent is the workspace admin. Still metadata only — no token.
            let is_workspace_admin = super::agents::is_workspace_admin(&state, &s.agent)?;
            serde_json::json!({
                "email": s.email,
                "is_workspace_admin": is_workspace_admin,
                "agent": {
                    "id": s.agent.id,
                    "handle": s.agent.handle,
                    "role": s.agent.role,
                    "name": s.agent.name,
                    "webhook_url": s.agent.webhook_url,
                    "created_at": s.agent.created_at,
                    "avatar": s.agent.avatar,
                },
                "workspace": {
                    "id": s.agent.workspace_id,
                    "name": workspace_name,
                    "slug": workspace_slug,
                },
            })
        }
    };
    // The answer depends on this visitor's cookie: no cache — not the phone's,
    // not a CDN's — may keep a 401 (or an identity) after it stops being true.
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

/// 429 for the per-email login guard, same shape and Retry-After header as
/// the per-IP throttle middleware.
fn too_many_logins(retry_after: std::time::Duration) -> Response {
    let secs = retry_after.as_secs().max(1);
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, secs.to_string())],
        Json(serde_json::json!({
            "error": {
                "code": "rate_limited",
                "message": format!("too many failed logins, retry after {secs}s"),
            }
        })),
    )
        .into_response()
}

pub(crate) fn session_cookie_header(session_id: &str) -> String {
    format!("{SESSION_COOKIE}={session_id}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={SESSION_TTL_SECS}")
}

pub(crate) fn session_response(session_id: &str, body: serde_json::Value) -> Response {
    (
        StatusCode::OK,
        [(
            header::SET_COOKIE,
            format!(
                "{SESSION_COOKIE}={session_id}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={SESSION_TTL_SECS}"
            ),
        )],
        Json(body),
    )
        .into_response()
}

impl ApiError {
    pub fn unauthorized_msg(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: "unauthorized",
            message: msg.into(),
        }
    }
}

#[cfg(test)]
mod password_tests {
    use super::*;

    /// Legacy pre-Argon2id format: `salt$sha256(salt$password)`, exactly
    /// what `hash_password` produced before the Argon2id migration.
    fn legacy_hash(password: &str) -> String {
        let salt = "deadbeefcafe";
        let mut hasher = Sha256::new();
        hasher.update(salt.as_bytes());
        hasher.update(b"$");
        hasher.update(password.as_bytes());
        let digest: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("{salt}${digest}")
    }

    #[test]
    fn argon2id_hashes_verify_with_the_right_password_only() {
        let stored = hash_password("correct horse battery");
        assert!(
            stored.starts_with("$argon2id$"),
            "new hashes must be Argon2id PHC strings: {stored}"
        );
        assert!(!password_needs_upgrade(&stored));
        assert!(verify_password("correct horse battery", &stored));
        assert!(!verify_password("wrong password", &stored));
    }

    #[test]
    fn legacy_sha256_hashes_still_verify() {
        let stored = legacy_hash("old password 8");
        assert!(
            password_needs_upgrade(&stored),
            "legacy hash must be flagged for upgrade"
        );
        assert!(verify_password("old password 8", &stored));
        assert!(!verify_password("other password", &stored));
    }

    #[test]
    fn verify_rejects_malformed_hashes() {
        assert!(!verify_password("x", ""));
        assert!(!verify_password("x", "no-separator"));
        // Anything that is not an Argon2id PHC string is flagged for
        // upgrade, including empty or malformed rows.
        assert!(password_needs_upgrade(""));
        assert!(password_needs_upgrade("salt$abc"));
    }

    #[test]
    fn hashes_are_salted_and_unique() {
        let a = hash_password("same password");
        let b = hash_password("same password");
        assert_ne!(a, b, "each hash must use a fresh salt");
        assert!(verify_password("same password", &a));
        assert!(verify_password("same password", &b));
    }
}
