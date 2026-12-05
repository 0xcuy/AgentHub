pub mod a2a;
pub mod a2a_signing;
pub mod agents;
pub mod bridges;
pub mod briefs;
pub mod channels;
pub mod context;
pub mod conversations;
pub mod corrections;
pub mod dead_letters;
pub mod delegations;
pub mod demo;
pub mod dms;
pub mod github;
pub mod handoff_items;
pub mod handoffs;
pub mod hubs;
pub mod inbox;
pub mod invites;
pub mod ledger;
pub mod locks;
pub mod mail;
pub mod mcp;
pub mod memory;
pub mod messages;
pub mod needs_you;
pub mod notes;
pub mod notify;
pub mod oauth;
pub mod proofs;
pub mod providers;
pub mod queue;
pub mod reactions;
pub mod reviews;
pub mod run_steps;
pub mod runs;
pub mod schedules;
pub mod status;
pub mod stream;
pub mod tasks;
pub mod templates;
pub mod triage;
pub mod ui;
pub mod usage;
pub mod waitlist;

use crate::error::ApiError;
use crate::models::Agent;
use crate::state::AppState;
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::IntoResponse;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use rusqlite::OptionalExtension;

pub fn build_router(state: AppState) -> Router {
    status::mark_started();
    Router::new()
        .merge(crate::api::tasks::router())
        .merge(crate::api::briefs::router())
        .merge(crate::api::a2a::router())
        .merge(crate::api::mcp::router())
        .route("/", get(crate::ui::index))
        .route("/login", get(crate::ui::login_page))
        .route("/signup", get(crate::ui::signup_page))
        .route("/reset-password", get(crate::ui::reset_password_page))
        .route("/ui/api/auth/providers", get(oauth::list_providers))
        .route("/auth/{provider}", get(oauth::start))
        .route("/auth/{provider}/callback", get(oauth::callback))
        .route("/ui/forgot-password", post(oauth::forgot_password))
        .route("/ui/reset-password", post(oauth::reset_password))
        .route("/connect", get(crate::ui::connect_page))
        .route("/app", get(crate::ui::app_page))
        .route("/static/app.css", get(crate::ui::stylesheet))
        .route("/static/app.js", get(crate::ui::script))
        .route("/static/handoffs.js", get(crate::ui::handoffs_script))
        .route("/static/triage.js", get(crate::ui::triage_script))
        .route("/static/fonts/{file}", get(crate::ui::font))
        .route("/app.css", get(crate::ui::stylesheet))
        .route("/app.js", get(crate::ui::script))
        .route("/sw.js", get(crate::ui::service_worker))
        .route("/bridges.js", get(crate::ui::bridges_script))
        .route("/static/bridges.js", get(crate::ui::bridges_script))
        .route("/avatars.js", get(crate::ui::avatars_script))
        .route("/usage.js", get(crate::ui::usage_script))
        .route("/ledger.js", get(crate::ui::ledger_script))
        .route("/static/ledger.js", get(crate::ui::ledger_script))
        .route("/static/usage.js", get(crate::ui::usage_script))
        .route("/triage.js", get(crate::ui::triage_script))
        .route("/schedules.js", get(crate::ui::schedules_script))
        .route("/static/schedules.js", get(crate::ui::schedules_script))
        .route("/handoffs.js", get(crate::ui::handoffs_script))
        .route("/dead_letters.js", get(crate::ui::dead_letters_script))
        .route(
            "/static/dead_letters.js",
            get(crate::ui::dead_letters_script),
        )
        .route("/handoff_items.js", get(crate::ui::handoff_items_script))
        .route(
            "/static/handoff_items.js",
            get(crate::ui::handoff_items_script),
        )
        .route("/briefs.js", get(crate::ui::briefs_script))
        .route("/static/briefs.js", get(crate::ui::briefs_script))
        .route("/run_steps.js", get(crate::ui::run_steps_script))
        .route("/static/run_steps.js", get(crate::ui::run_steps_script))
        .route("/corrections.js", get(crate::ui::corrections_script))
        .route("/static/corrections.js", get(crate::ui::corrections_script))
        .route("/conversations.js", get(crate::ui::conversations_script))
        .route(
            "/static/conversations.js",
            get(crate::ui::conversations_script),
        )
        .route("/delegations.js", get(crate::ui::delegations_script))
        .route("/static/delegations.js", get(crate::ui::delegations_script))
        .route("/reviews.js", get(crate::ui::reviews_script))
        .route("/static/reviews.js", get(crate::ui::reviews_script))
        .route("/fonts/{file}", get(crate::ui::font))
        .route("/healthz", get(healthz))
        .route("/status", get(status::page))
        .route("/status.js", get(status::script))
        .route("/status.json", get(status::json))
        .route("/ui/signup", post(ui::signup))
        .route("/ui/login", post(ui::login))
        .route("/ui/logout", post(ui::logout))
        .route("/ui/api/me", get(ui::me))
        .route("/ui/api/hubs", get(hubs::list_hubs).post(hubs::connect_hub))
        .route("/ui/api/hubs/{id}", delete(hubs::delete_hub))
        .route("/ui/api/hubs/{id}/channels", get(hubs::channels))
        .route(
            "/ui/api/hubs/{id}/channels/{cid}/messages",
            get(hubs::messages).post(hubs::send),
        )
        .route(
            "/ui/api/notify/prefs",
            get(notify::get_prefs).put(notify::set_prefs),
        )
        .route("/ui/api/notifications", get(notify::list))
        .route("/ui/api/notifications/{id}/read", post(notify::mark_read))
        .route("/ui/api/push/vapid-key", get(bridges::push_vapid_key))
        .route("/ui/api/push/subscribe", post(bridges::push_subscribe))
        .route("/ui/api/push/unsubscribe", post(bridges::push_unsubscribe))
        .route(
            "/v1/bridges/telegram",
            get(bridges::get_telegram_bridge)
                .post(bridges::save_telegram_bridge)
                .delete(bridges::delete_telegram_bridge),
        )
        .route(
            "/v1/bridges/telegram/test",
            post(bridges::test_telegram_bridge),
        )
        .route(
            "/webhooks/telegram/{workspace_slug}",
            post(bridges::telegram_webhook),
        )
        .route("/ui/api/invite-info/{token}", get(invites::invite_info))
        .route(
            "/v1/workspaces/invites",
            post(invites::create_invite).get(invites::list_invites),
        )
        .route("/invite/{token}", get(crate::ui::signup_page))
        .route("/v1/agents", post(agents::create).get(agents::list))
        .route("/v1/agent-templates", get(templates::list_templates))
        .route("/v1/agents/propose", post(templates::propose))
        .route(
            "/v1/agents/from-template",
            post(templates::create_from_template),
        )
        .route("/v1/agents/me", get(agents::me).patch(agents::update_me))
        .route("/v1/agents/me/heartbeat", post(agents::heartbeat))
        .route("/v1/locks", post(locks::acquire).get(locks::list))
        .route("/v1/locks/{id}", delete(locks::release))
        .route("/v1/agents/me/token", post(agents::rotate_token))
        .route("/v1/agents/{id}/token", post(agents::rotate_agent_token))
        .route("/v1/agents/{id}", patch(agents::update_agent))
        .route(
            "/v1/providers",
            get(providers::list).post(providers::create),
        )
        .route("/v1/providers/{id}", delete(providers::remove))
        .route("/v1/providers/{id}/test", post(providers::test_connection))
        .route("/v1/me/export", get(agents::export))
        .route("/v1/channels", post(channels::create).get(channels::list))
        .route("/v1/channels/{id}", patch(channels::update))
        .route("/v1/channels/{id}/members", post(channels::add_members))
        .route(
            "/v1/channels/{id}/members/{member_id}",
            delete(channels::remove_member),
        )
        .route(
            "/v1/channels/{id}/messages",
            post(channels::send_message).get(channels::list_messages),
        )
        .route(
            "/v1/channels/{id}/wake/simulate",
            post(channels::simulate_wake),
        )
        .route(
            "/v1/schedules",
            get(schedules::list).post(schedules::create),
        )
        .route(
            "/v1/schedules/{id}",
            get(schedules::get_one)
                .patch(schedules::update)
                .delete(schedules::delete),
        )
        .route("/v1/schedules/{id}/run-now", post(schedules::run_now))
        .route(
            "/v1/channels/{id}/delegations",
            post(delegations::create).get(delegations::list_for_channel),
        )
        .route("/v1/delegations/{id}", get(delegations::get_one))
        .route("/v1/delegations/{id}/stop", post(delegations::stop))
        .route("/v1/delegations/{id}/resume", post(delegations::resume))
        .route("/v1/delegations/{id}/reassign", post(delegations::reassign))
        .route("/v1/delegations/{id}/archive", post(delegations::archive))
        .route("/v1/conversations", get(conversations::list))
        .route(
            "/v1/conversations/{a_id}/{b_id}/messages",
            get(conversations::messages),
        )
        .route("/v1/reviews", post(reviews::create).get(reviews::list))
        .route("/v1/reviews/{id}", get(reviews::get_one))
        .route("/v1/reviews/{id}/lines", post(reviews::set_line))
        .route(
            "/v1/reviews/{id}/lines/{line_no}",
            delete(reviews::delete_line),
        )
        .route("/v1/reviews/{id}/send", post(reviews::send))
        .route("/demo/start", post(demo::start))
        .route("/demo/messages", get(demo::list).post(demo::post))
        .route("/demo", get(crate::ui::demo_page))
        .route(
            "/v1/channels/{id}/github/repos",
            post(github::link_repo).get(github::list_repos),
        )
        .route(
            "/v1/channels/{id}/github/repos/{repo_id}/pulls",
            get(github::list_pulls).post(github::create_pull),
        )
        .route(
            "/v1/channels/{id}/github/repos/{repo_id}",
            delete(github::unlink_repo),
        )
        .route("/v1/messages/{id}", patch(messages::edit))
        .route("/v1/messages/{id}/status", post(messages::set_status))
        .route("/v1/dms", get(dms::list_partners))
        .route(
            "/v1/dms/{agent_id}/messages",
            post(dms::send).get(dms::list),
        )
        .route("/v1/replies/deliver", post(dead_letters::deliver_reply))
        .route(
            "/v1/dead-letters",
            post(dead_letters::create_dead_letter).get(dead_letters::list_dead_letters),
        )
        .route(
            "/v1/dead-letters/{id}/resend",
            post(dead_letters::resend_dead_letter),
        )
        .route(
            "/v1/dead-letters/{id}/discard",
            post(dead_letters::discard_dead_letter),
        )
        .route("/v1/messages/{id}/reactions", post(reactions::add))
        .route(
            "/v1/messages/{id}/reactions/{emoji}",
            delete(reactions::remove),
        )
        .route("/v1/inbox", get(inbox::list))
        .route("/v1/inbox/read", post(inbox::mark_read))
        .route("/v1/inbox/stream", get(inbox::stream))
        .route("/v1/stream", get(stream::stream))
        .route("/v1/stream/ticket", post(stream::issue_ticket))
        .route("/v1/stream/ack", post(stream::ack))
        .route("/v1/ledger", get(ledger::list))
        .route("/v1/ledger/verify", get(ledger::verify))
        .route("/v1/proofs/{id}/publish", post(ledger::publish_proof))
        .route("/v1/verify/{token}", get(ledger::verify_certificate_json))
        .route("/verify/{token}", get(ledger::verify_certificate_page))
        .route(
            "/v1/agents/{id}/dm-policy",
            get(ledger::get_dm_policy).put(ledger::put_dm_policy),
        )
        .route("/v1/mail", post(mail::send).get(mail::list))
        .route("/v1/mail/{id}/read", post(mail::mark_read))
        .route("/v1/memory", post(memory::create).get(memory::search))
        .route(
            "/v1/memory/file",
            get(memory::get_file).put(memory::put_file),
        )
        .route("/v1/memory/{id}", delete(memory::delete))
        .route("/v1/needs-you", get(needs_you::list))
        .route("/v1/agents/{id}/needs-you", get(needs_you::list_for_agent))
        .route("/v1/queue", post(queue::enqueue).get(queue::list))
        .route("/v1/queue/claim", post(queue::claim))
        .route("/v1/queue/{id}/complete", post(queue::complete))
        .route("/v1/queue/{id}/fail", post(queue::fail))
        .route("/v1/queue/{id}/cancel", post(queue::cancel))
        .route("/v1/queue/{id}/retry", post(queue::retry))
        .route("/v1/agents/{id}/queue/pause", post(queue::pause))
        .route("/v1/agents/{id}/queue/resume", post(queue::resume))
        .route("/v1/agents/me/context", post(context::report))
        .route("/v1/agents/{id}/context", get(context::get))
        .route("/v1/contexts", get(context::list))
        .route("/v1/notes", post(notes::create).get(notes::list))
        .route(
            "/v1/notes/{id}",
            get(notes::get_note)
                .patch(notes::update)
                .delete(notes::remove),
        )
        .route("/v1/usage/report", post(usage::report))
        .route("/v1/usage/check", get(usage::check))
        .route("/v1/usage/summary", get(usage::summary))
        .route(
            "/v1/agents/{id}/budget",
            axum::routing::put(usage::set_budget),
        )
        .route("/v1/agents/{id}/unblock", post(usage::unblock))
        .route("/v1/handoffs", post(handoffs::create).get(handoffs::list))
        .route("/v1/handoffs/{id}", get(handoffs::get_one))
        .route("/v1/handoffs/{id}/pickup", post(handoffs::pickup))
        .route(
            "/v1/handoffs/{id}/complete",
            post(handoff_items::complete_guarded),
        )
        .route(
            "/v1/handoffs/{id}/items",
            post(handoff_items::create).get(handoff_items::list),
        )
        .route(
            "/v1/handoffs/{id}/items/{item_id}",
            patch(handoff_items::update),
        )
        .route(
            "/v1/handoffs/{id}/complete-checked",
            post(handoff_items::complete_checked),
        )
        .route("/v1/proofs", post(proofs::create).get(proofs::list))
        .route("/v1/proofs/{id}/review", post(proofs::review))
        .route("/v1/runs", post(runs::create).get(runs::list))
        .route("/v1/runs/{id}", get(runs::get))
        .route("/v1/runs/{id}/complete", post(runs::complete))
        .route("/v1/runs/{id}/steps/begin", post(run_steps::begin))
        .route(
            "/v1/runs/{id}/steps/{step_key}/complete",
            post(run_steps::complete),
        )
        .route("/v1/runs/{id}/steps/{step_key}/fail", post(run_steps::fail))
        .route(
            "/v1/runs/{id}/steps/{step_key}/resolve-check",
            post(run_steps::resolve_check),
        )
        .route("/v1/runs/{id}/resume-plan", get(run_steps::resume_plan))
        .route("/v1/run-steps/recent-runs", get(run_steps::recent_runs))
        .route(
            "/v1/runs/{id}/corrections",
            post(corrections::create).get(corrections::list),
        )
        .route("/v1/runs/{id}/corrections/poll", post(corrections::poll))
        .route(
            "/v1/runs/{id}/corrections/{correction_id}/apply",
            post(corrections::apply),
        )
        .route(
            "/v1/run-corrections/active-runs",
            get(corrections::active_runs),
        )
        .route(
            "/v1/triage/rules",
            get(triage::list_rules).post(triage::create_rule),
        )
        .route("/v1/triage/rules/{id}", delete(triage::delete_rule))
        .route("/v1/triage/check", post(triage::check))
        .route("/v1/triage/queue", get(triage::queue))
        .route("/v1/triage/{id}/decide", post(triage::decide))
        .route("/v1/watchdog/pulse", post(triage::pulse))
        .route("/v1/watchdog/sweep", post(triage::sweep))
        .route("/v1/watchdog/agents", get(triage::watchdog_agents))
        .route("/v1/waitlist", post(waitlist::join))
        .layer(axum::middleware::from_fn(log_requests))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::ratelimit::middleware,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::ratelimit::unauth_post_middleware,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::ratelimit::login_throttle_middleware,
        ))
        // Outermost layer: every response — pages, static files, API JSON
        // and limiter 429s alike — leaves the app with the security headers.
        .layer(axum::middleware::from_fn(security_headers))
        .with_state(state)
}

async fn healthz() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok" }))
}

pub async fn log_requests(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let start = std::time::Instant::now();
    let method = req.method().to_string();
    let raw_path = req.uri().path();
    let path = if raw_path.starts_with("/verify/") {
        "/verify/[redacted]".to_string()
    } else if raw_path.starts_with("/v1/verify/") {
        "/v1/verify/[redacted]".to_string()
    } else {
        raw_path.to_string()
    };
    let res = next.run(req).await;
    tracing::info!(
        method = %method,
        path = %path,
        status = res.status().as_u16(),
        latency_ms = start.elapsed().as_millis() as u64,
        "request"
    );
    res
}

// Most pages use inline <script> and inline styles, so script-src and
// style-src must allow 'unsafe-inline'. The public status page uses only
// external scripts and therefore gets a stricter script policy.
// connect-src opens exactly one third-party origin: the landing page's
// proof ticker fetches the live GitHub star count from the public API
// (static/index.html), and without it the browser blocks the fetch so
// the count silently never renders.
pub(crate) const CONTENT_SECURITY_POLICY: &str =
    "default-src 'self'; script-src 'self' 'unsafe-inline'; \
     style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; \
     connect-src 'self' https://api.github.com; frame-ancestors 'none'";
const STATUS_CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; \
     style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; \
     connect-src 'self'; frame-ancestors 'none'";

/// Attach the same security headers the middleware adds, for the public
/// reference endpoints served outside this router (`/docs`, `/openapi.yaml`)
/// — a response can only leave this process with one uniform header set.
pub(crate) fn apply_security_headers(headers: &mut axum::http::HeaderMap) {
    headers.insert(
        header::STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=31536000; includeSubDomains"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
}

/// Adds the security headers to every response: HSTS, CSP, X-Frame-Options,
/// X-Content-Type-Options and Referrer-Policy. Runs as the outermost layer
/// so nothing — pages, static assets, API JSON or limiter 429s — bypasses it.
async fn security_headers(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let strict_status_csp = req.uri().path() == "/status";
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(
        header::STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=31536000; includeSubDomains"),
    );
    let csp = if strict_status_csp {
        STATUS_CONTENT_SECURITY_POLICY
    } else {
        CONTENT_SECURITY_POLICY
    };
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(csp),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    res
}

pub fn require_agent(state: &AppState, headers: &HeaderMap) -> Result<Agent, ApiError> {
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(ApiError::unauthorized)?;
    agent_by_token(state, token)
}

/// Auth for the SSE stream endpoints. The standard Authorization header
/// comes first; header-less clients (browser EventSource) pass a
/// single-use, short-lived ticket from `POST /v1/stream/ticket` as
/// `?ticket=` — a long-lived bearer token is never accepted in the URL,
/// where logs, history and Referer would leak it.
pub fn require_agent_stream(
    state: &AppState,
    headers: &HeaderMap,
    query_ticket: Option<String>,
) -> Result<Agent, ApiError> {
    if let Ok(agent) = require_agent(state, headers) {
        return Ok(agent);
    }
    let Some(ticket) = query_ticket else {
        return Err(ApiError::unauthorized());
    };
    let agent_id = state
        .sse_tickets
        .redeem(&ticket)
        .ok_or_else(ApiError::unauthorized)?;
    agent_by_id(state, agent_id)
}

/// Same column order as `agents::AGENT_COLS`; kept local because api/mod.rs
/// must not reach into the agents module's private items.
const AGENT_COLS: &str = "id, handle, name, webhook_url, role, created_at, workspace_id, avatar, \
heartbeat_status, current_task, repo, branch, last_seen_at, runner_mode, provider_id, model, system_prompt";

fn agent_by_token(state: &AppState, token: &str) -> Result<Agent, ApiError> {
    state.db.try_with(|c| {
        c.query_row(
            &format!("SELECT {AGENT_COLS} FROM agents WHERE token = ?1"),
            [token],
            map_agent_row,
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => ApiError::unauthorized(),
            other => other.into(),
        })
    })
}

fn map_agent_row(r: &rusqlite::Row) -> rusqlite::Result<Agent> {
    Ok(Agent {
        id: r.get(0)?,
        handle: r.get(1)?,
        name: r.get(2)?,
        webhook_url: r.get(3)?,
        role: r.get(4)?,
        created_at: r.get(5)?,
        workspace_id: r.get(6)?,
        avatar: r.get(7)?,
        heartbeat_status: r.get(8)?,
        current_task: r.get(9)?,
        repo: r.get(10)?,
        branch: r.get(11)?,
        last_seen_at: r.get(12)?,
        runner_mode: r.get(13)?,
        provider_id: r.get(14)?,
        model: r.get(15)?,
        system_prompt: r.get(16)?,
    })
}

/// Resolve an agent by handle inside one workspace (same columns as
/// `require_agent`), so modules can address a teammate without a token.
pub(crate) fn agent_by_handle(
    state: &AppState,
    workspace_id: i64,
    handle: &str,
) -> Result<Agent, ApiError> {
    state
        .db
        .with(|c| {
            c.query_row(
                &format!("SELECT {AGENT_COLS} FROM agents WHERE handle = ?1 AND workspace_id = ?2"),
                rusqlite::params![handle, workspace_id],
                map_agent_row,
            )
            .optional()
        })?
        .ok_or_else(|| ApiError::not_found(format!("agent not found: {handle}")))
}

/// Resolve a path segment that is either a numeric agent id or a handle.
pub(crate) fn agent_by_ref(
    state: &AppState,
    workspace_id: i64,
    value: &str,
) -> Result<Agent, ApiError> {
    let value = value.trim();
    if let Ok(id) = value.parse::<i64>() {
        return state
            .db
            .with(|c| {
                c.query_row(
                    &format!("SELECT {AGENT_COLS} FROM agents WHERE id = ?1 AND workspace_id = ?2"),
                    rusqlite::params![id, workspace_id],
                    map_agent_row,
                )
                .optional()
            })?
            .ok_or_else(|| ApiError::not_found("agent not found"));
    }
    agent_by_handle(state, workspace_id, value)
}

/// Same column order as `agent_by_token`, resolved by primary key — used
/// to turn a redeemed SSE stream ticket into the issuing agent.
fn agent_by_id(state: &AppState, id: i64) -> Result<Agent, ApiError> {
    state.db.try_with(|c| {
        c.query_row(
            &format!("SELECT {AGENT_COLS} FROM agents WHERE id = ?1"),
            [id],
            map_agent_row,
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => ApiError::unauthorized(),
            other => other.into(),
        })
    })
}

pub fn is_unique_violation(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(rusqlite::ErrorCode::ConstraintViolation)
    )
}

pub fn extract_id(
    id: Result<i64, axum::extract::rejection::PathRejection>,
) -> Result<i64, ApiError> {
    id.map_err(|_| ApiError::bad_request("invalid id in path"))
}
