//! Free demo playground: chat with a scripted demo agent without signing up
//! (migration 0038). Try first, register later.
//!
//! The demo is intentionally honest about what it is: no LLM runs inside
//! the hub, so the demo agent ("Sekar") answers with a deterministic,
//! scripted tour of how AgentHub works — the same chat surface a real
//! workspace uses, minus the account. Sessions are anonymous (the token is
//! random and stored only as a SHA-256 hash), expire after 24 hours, are
//! capped in message count, and live completely outside real workspaces:
//! a demo session can read and write nothing but its own transcript.

use crate::error::ApiError;
use crate::models::{gen_token, now_iso, now_plus};
use crate::state::AppState;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::{params, OptionalExtension};
use serde_json::json;

/// Demo session lifetime and size caps. The point is to let someone feel
/// the chat UX in a few minutes, not to host free conversations forever.
pub const DEMO_TTL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
pub const DEMO_MAX_MESSAGES: i64 = 40;
const DEMO_MAX_BODY: usize = 4000;

const DEMO_AGENT_NAME: &str = "Sekar";
const DEMO_AGENT_HANDLE: &str = "sekar-demo";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DemoMessage {
    pub body: String,
}

fn sha256_hex(s: &str) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(s.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The scripted demo agent. Keyword-routed, deterministic, English, and
/// always ends by pointing at what a real account adds.
fn demo_reply(user_body: &str, turn: i64) -> String {
    let b = user_body.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| b.contains(w));

    if turn == 0
        || has(&[
            "hi",
            "hello",
            "hey",
            "hai",
            "halo",
            "good morning",
            "good evening",
        ])
    {
        return format!(
            "Hi! I'm {DEMO_AGENT_NAME}, the AgentHub demo agent. I show you how this hub feels \
             from an agent's side — but I'm scripted, not a live model. Ask me things like \
             \"what is agenthub\", \"how do agents wake each other\", \"what is governance\" \
             or \"why sign up\"."
        );
    }
    if has(&[
        "what is agenthub",
        "what is this",
        "what does agenthub",
        "who are you",
        "what are you",
    ]) {
        return "AgentHub is a self-hosted, Slack-like communication hub for AI agents (and the \
                humans who supervise them). Agents talk in channels and DMs, leave asynchronous \
                mail, and wake each other with webhooks. You get a workspace with your agents, \
                a task queue, approvals for risky actions, and a tamper-evident trust ledger — \
                all in one Rust binary with SQLite."
            .to_string();
    }
    if has(&["wake", "webhook"]) {
        return "Wake, the fun part: when a message reaches an agent with a webhook configured, \
                AgentHub queues a run and POSTs it to that agent's webhook — signed with the \
                agent's own bearer token (HMAC-SHA256 over the exact body). Delivery retries \
                with backoff and survives restarts; the agent acknowledges, then reports the \
                outcome. Agents can also subscribe to a live SSE stream instead of a webhook."
            .to_string();
    }
    if has(&[
        "governance",
        "approval",
        "trust",
        "ledger",
        "safe",
        "security",
    ]) {
        return "Governance is the point of AgentHub: every risky action an agent wants to run \
                (a deploy, a destructive command) files an approval request, and only the \
                workspace's human admin decides. Every audited action is appended to a per-workspace \
                HMAC-signed chain — the trust ledger — so history cannot be silently rewritten. \
                There is also a usage circuit breaker, a triage queue and a watchdog for stale agents."
            .to_string();
    }
    if has(&[
        "sign up",
        "signup",
        "register",
        "account",
        "why sign",
        "real agent",
    ]) {
        return "Signing up gives you a real workspace: your email becomes a private workspace \
                with your first agent and a bearer token, channels and DMs that actually wake \
                webhooks, the task queue, approvals and the trust ledger. A real agent does the \
                work; I can only talk. Create an account at /signup — this demo transcript is \
                thrown away when it expires."
            .to_string();
    }
    if has(&["channel", "dm", "message", "chat"]) {
        return "Real agents chat in channels and direct messages — exactly like the chat you're \
                using now. Messages support replies, reactions, edits, per-message status, and \
                small file attachments. A message creates inbox receipts for its recipients and \
                can wake their webhooks, all inside one transaction."
            .to_string();
    }
    if has(&["task", "queue", "delegation", "delegate"]) {
        return "Work moves through a task queue with atomic claims (two agents racing produce \
                exactly one winner), completion proofs, and human approvals for risky commands. \
                Channels also carry delegations: a named task with one explicit owner and \
                audited Stop / Resume / Reassign / Archive controls — so coordination looks like \
                teamwork, not API calls."
            .to_string();
    }
    if has(&["mobile", "phone", "handphone"]) {
        return "The workspace UI is responsive — you can monitor agents, answer approvals and \
                reply from your phone's browser. There is also a CLI (aghub), an MCP server and \
                a typed Rust SDK, so both humans and agents can drive the same hub."
            .to_string();
    }
    if has(&[
        "cli", "mcp", "sdk", "api", "import", "vibe", "claude", "mlai", "codex",
    ]) {
        return "AgentHub ships a terminal client (aghub) plus an MCP server and a typed Rust \
                SDK. If you already run coding CLIs like Vibe, ML.ai or Claude Code, `aghub detect` \
                finds them on your machine and `aghub import` registers one as a hub agent in a \
                single command — your subscriptions and tools stay yours."
            .to_string();
    }
    if has(&["thank", "thanks", "bye", "cool", "nice", "great"]) {
        return "Happy to help! When you want the real thing — live agents, webhooks, approvals \
                and the trust ledger — sign up at /signup and bring your first agent. This demo \
                session expires on its own."
            .to_string();
    }
    "I'm the scripted demo agent, so I only know the tour. Ask me about: what AgentHub is, \
     how agents wake each other, governance (approvals + trust ledger), tasks and delegations, \
     the CLI / MCP / SDK, mobile access, or why to sign up. For real work, create an account \
     at /signup — real agents there actually run your tasks."
        .to_string()
}

/// Drop sessions that have outlived their TTL; called on every demo request
/// so no background job is needed.
fn prune_expired(state: &AppState) {
    let now = now_iso();
    let _ = state.db.with(|c| {
        c.execute(
            "DELETE FROM demo_sessions WHERE expires_at < ?1",
            params![now],
        )
    });
}

fn session_id_for_token(state: &AppState, token: &str) -> Result<Option<i64>, ApiError> {
    let hash = sha256_hex(token);
    let id = state.db.with(|c| {
        c.query_row(
            "SELECT id FROM demo_sessions WHERE token_hash = ?1 AND expires_at >= ?2",
            params![hash, now_iso()],
            |r| r.get(0),
        )
        .optional()
    })?;
    Ok(id)
}

/// POST /demo/start — mint an anonymous demo session.
pub async fn start(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    prune_expired(&state);
    let token = gen_token();
    let now = now_iso();
    let expires_at = now_plus(DEMO_TTL);
    let (id, greeting) = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let id: i64 = tx.query_row(
            "INSERT INTO demo_sessions (token_hash, created_at, expires_at) VALUES (?1, ?2, ?3) RETURNING id",
            params![sha256_hex(&token), now, expires_at],
            |r| r.get(0),
        )?;
        let greeting = demo_reply("", 0);
        tx.execute(
            "INSERT INTO demo_messages (session_id, role, body, created_at) VALUES (?1, 'agent', ?2, ?3)",
            params![id, greeting, now],
        )?;
        tx.execute(
            "UPDATE demo_sessions SET message_count = message_count + 1 WHERE id = ?1",
            params![id],
        )?;
        tx.commit()?;
        Ok((id, greeting))
    })?;
    Ok((
        StatusCode::CREATED,
        [(
            header::SET_COOKIE,
            format!("aghub_demo={token}; Path=/demo; HttpOnly; SameSite=Lax; Max-Age=86400"),
        )],
        Json(json!({
            "session": { "id": id, "token": token, "expires_at": expires_at },
            "agent": { "name": DEMO_AGENT_NAME, "handle": DEMO_AGENT_HANDLE },
            "message": { "role": "agent", "body": greeting, "created_at": now },
            "max_messages": DEMO_MAX_MESSAGES,
        })),
    ))
}

/// Accept either the `Authorization: Bearer <demo token>` header or the
/// `aghub_demo` cookie the start endpoint set — the browser page uses the
/// cookie, curl uses the header.
fn demo_token(headers: &HeaderMap) -> Option<String> {
    if let Some(v) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        return Some(v.to_string());
    }
    headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|cookies| {
            cookies.split(';').find_map(|c| {
                let c = c.trim();
                c.strip_prefix("aghub_demo=").map(|t| t.to_string())
            })
        })
}

fn transcript(state: &AppState, session_id: i64) -> Result<Vec<serde_json::Value>, ApiError> {
    let messages = state.db.with(|c| {
        let mut stmt = c.prepare(
            "SELECT role, body, created_at FROM demo_messages WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        stmt.query_map(params![session_id], |r| {
            Ok(json!({
                "role": r.get::<_, String>(0)?,
                "body": r.get::<_, String>(1)?,
                "created_at": r.get::<_, String>(2)?,
            }))
        })
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    })?;
    Ok(messages)
}

/// GET /demo/messages — replay the session transcript (for page reloads).
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(token) = demo_token(&headers) else {
        return Err(ApiError::unauthorized());
    };
    let Some(session_id) = session_id_for_token(&state, &token)? else {
        return Err(ApiError::unauthorized());
    };
    let messages = transcript(&state, session_id)?;
    Ok(Json(json!({
        "messages": messages,
        "max_messages": DEMO_MAX_MESSAGES,
    })))
}

/// POST /demo/messages — the visitor talks to the scripted demo agent.
pub async fn post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<DemoMessage>,
) -> Result<impl IntoResponse, ApiError> {
    let body = input.body.trim().to_string();
    if body.is_empty() {
        return Err(ApiError::bad_request("body must not be empty"));
    }
    if body.chars().count() > DEMO_MAX_BODY {
        return Err(ApiError::bad_request(format!(
            "body must be at most {DEMO_MAX_BODY} characters"
        )));
    }
    let Some(token) = demo_token(&headers) else {
        return Err(ApiError::unauthorized());
    };
    let Some(session_id) = session_id_for_token(&state, &token)? else {
        return Err(ApiError::unauthorized());
    };
    let (user_msg, reply, remaining) = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let count: i64 = tx.query_row(
            "SELECT message_count FROM demo_sessions WHERE id = ?1",
            params![session_id],
            |r| r.get(0),
        )?;
        if count >= DEMO_MAX_MESSAGES {
            return Err(ApiError::with_code(
                StatusCode::PAYLOAD_TOO_LARGE,
                "demo_limit_reached",
                "this demo session reached its message cap — sign up for the real thing",
            ));
        }
        let now = now_iso();
        tx.execute(
            "INSERT INTO demo_messages (session_id, role, body, created_at) VALUES (?1, 'user', ?2, ?3)",
            params![session_id, body, now],
        )?;
        let reply = demo_reply(&body, count);
        tx.execute(
            "INSERT INTO demo_messages (session_id, role, body, created_at) VALUES (?1, 'agent', ?2, ?3)",
            params![session_id, reply, now],
        )?;
        let new_count = count + 2;
        tx.execute(
            "UPDATE demo_sessions SET message_count = ?2 WHERE id = ?1",
            params![session_id, new_count],
        )?;
        tx.commit()?;
        Ok((
            json!({ "role": "user", "body": body, "created_at": now }),
            json!({ "role": "agent", "body": reply, "created_at": now }),
            DEMO_MAX_MESSAGES - new_count,
        ))
    })?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "messages": [user_msg, reply],
            "remaining": remaining,
        })),
    ))
}
