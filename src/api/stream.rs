//! Wake Gateway: `GET /v1/stream` — one agent-scoped stream combining DM /
//! channel-mention wakeups, task queue events, and approval/triage decisions.
//!
//! The same path serves SSE (default, or `?mode=sse`) and bounded long-poll
//! (`?mode=poll` / legacy `?transport=poll`). Events newer than `?since=` are
//! replayed first from the hub's bounded in-process event buffer; live events
//! then continue on the same connection. `POST /v1/stream/ack` persists the
//! caller's cursor without ever widening cross-workspace visibility.

use super::agents::is_workspace_admin;
use super::require_agent_stream;
use crate::error::ApiError;
use crate::events::{Envelope, LiveEvent};
use crate::models::Agent;
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::Stream;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::StreamExt;

/// Wake kinds accepted by `?events=` / `?types=`. `approval` deliberately
/// covers both human approvals and triage decisions so the CLI default
/// `dm,task,approval` wakes on every decision an agent is waiting for.
pub const EVENT_TYPES: [&str; 9] = [
    "dm",
    "mention",
    "channel_message",
    "task",
    "approval",
    "reply.delivery_failed",
    "run.correction_queued",
    "run.correction_applied",
    "delegation",
];

pub const DEFAULT_POLL_WAIT_SECS: u64 = 20;
pub const MAX_POLL_WAIT_SECS: u64 = 30;
const KEEPALIVE_SECS: u64 = 15;

#[derive(serde::Deserialize)]
pub struct StreamQuery {
    pub ticket: Option<String>,
    pub events: Option<String>,
    pub types: Option<String>,
    pub mode: Option<String>,
    pub transport: Option<String>,
    pub wait: Option<u64>,
    pub wait_secs: Option<u64>,
    pub since: Option<i64>,
    pub resume: Option<String>,
}

/// How long a stream ticket stays redeemable.
pub const TICKET_TTL_SECS: u64 = 60;

/// Short-lived, single-use tickets for the SSE routes. Header-less
/// clients (browser EventSource) mint one via `POST /v1/stream/ticket`
/// and pass it as `?ticket=`; a long-lived bearer token never ends up in
/// a URL, where it would leak via logs, history and Referer. A ticket
/// works for exactly one stream open and expires quickly, so a leaked
/// ticket is worthless within a minute and cannot be reused even then.
pub struct Tickets {
    inner: std::sync::Mutex<std::collections::HashMap<String, (i64, std::time::Instant)>>,
}

impl Default for Tickets {
    fn default() -> Self {
        Self::new()
    }
}

impl Tickets {
    pub fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    fn issue_with_ttl(&self, agent_id: i64, ttl: Duration) -> String {
        let mut map = self.inner.lock().expect("sse ticket lock");
        let now = std::time::Instant::now();
        map.retain(|_, (_, expires_at)| *expires_at > now);
        let ticket = crate::models::gen_token();
        map.insert(ticket.clone(), (agent_id, now + ttl));
        ticket
    }

    /// Mint a ticket for `agent_id`, valid once within the TTL.
    pub fn issue(&self, agent_id: i64) -> String {
        self.issue_with_ttl(agent_id, Duration::from_secs(TICKET_TTL_SECS))
    }

    /// Test hook: mint a ticket with a custom TTL, to observe expiry.
    #[doc(hidden)]
    pub fn issue_with_custom_ttl(&self, agent_id: i64, ttl: Duration) -> String {
        self.issue_with_ttl(agent_id, ttl)
    }

    /// Consume a ticket: returns the agent id exactly once, rejecting
    /// expired tickets and every second use.
    pub fn redeem(&self, ticket: &str) -> Option<i64> {
        let mut map = self.inner.lock().expect("sse ticket lock");
        let now = std::time::Instant::now();
        map.retain(|_, (_, expires_at)| *expires_at > now);
        map.remove(ticket)
            .filter(|(_, expires_at)| *expires_at > now)
            .map(|(agent_id, _)| agent_id)
    }
}

/// POST /v1/stream/ticket — exchange a bearer token for a one-use,
/// short-lived stream ticket (for SSE clients that cannot set headers).
pub async fn issue_ticket(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let agent = super::require_agent(&state, &headers)?;
    let ticket = state.sse_tickets.issue(agent.id);
    Ok(Json(json!({
        "ticket": ticket,
        "expires_in": TICKET_TTL_SECS,
        "url": format!("/v1/stream?ticket={ticket}"),
    })))
}

#[derive(serde::Deserialize)]
pub struct AckBody {
    pub last_event_id: Option<i64>,
    pub cursor: Option<i64>,
}

fn parse_events(raw: &Option<String>) -> Result<Option<HashSet<String>>, ApiError> {
    let Some(s) = raw else { return Ok(None) };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let mut set = HashSet::new();
    for t in trimmed.split(',') {
        let t = t.trim();
        if !EVENT_TYPES.contains(&t) {
            return Err(ApiError::bad_request(format!(
                "unknown event type {t:?}; valid types: {}",
                EVENT_TYPES.join(", ")
            )));
        }
        set.insert(t.to_string());
    }
    Ok(Some(set))
}

fn type_allowed(types: &Option<HashSet<String>>, ev: &Value) -> bool {
    match types {
        None => true,
        Some(set) => ev["type"]
            .as_str()
            .map(|t| set.contains(t))
            .unwrap_or(false),
    }
}

/// `@handle` counts as a mention only when the handle ends at a word
/// boundary: `@qa1botx` must not mention `@qa1bot`. Delegates to
/// `wake::mention_matches` and lowercases with full Unicode semantics
/// (like `wake_verdict`) so the stream relevance gate and the channel
/// wake routing classify mentions identically: ASCII-only lowercasing
/// leaves non-ASCII characters such as `İ` intact, turning them into
/// spurious word boundaries.
fn mentions_handle(body: &str, handle: &str) -> bool {
    crate::wake::mention_matches(&body.to_lowercase(), &handle.to_lowercase())
}

/// Project one bus event onto the wake wire format for this agent. This is
/// the single relevance gate for both replay and live delivery.
fn wire(envelope: &Envelope, agent: &Agent, admin: bool) -> Option<Value> {
    let id = envelope.id;
    let workspace_id = agent.workspace_id;
    let out = match &envelope.event {
        LiveEvent::InboxMessage {
            agent_id: to,
            receipt_id,
            message,
        } if *to == agent.id => {
            // Anti-loop: a message authored by the listening agent must never
            // wake that same agent, even if it mentions itself.
            if message.sender_id == agent.id {
                return None;
            }
            let kind = if message.recipient_id.is_some() {
                "dm"
            } else if mentions_handle(&message.body, &agent.handle) {
                "mention"
            } else {
                "channel_message"
            };
            json!({
                "id": id,
                "type": kind,
                "kind": kind,
                "workspace_id": workspace_id,
                "sender_id": message.sender_id,
                "sender_handle": message.sender_handle,
                "receipt_id": receipt_id,
                "message": message,
            })
        }
        LiveEvent::Task {
            workspace_id: ws,
            task,
            action,
        } if *ws == workspace_id => {
            // Wake the assignee and creator for lifecycle changes, and wake
            // the workspace for a newly-created unassigned task so a worker
            // can claim it. All remain workspace-scoped.
            let assigned = task["assigned_to"].as_i64();
            let created_by = task["created_by"].as_i64();
            let relevant = assigned == Some(agent.id)
                || created_by == Some(agent.id)
                || (action == "created" && assigned.is_none());
            if !relevant {
                return None;
            }
            json!({
                "id": id,
                "type": "task",
                "kind": "task",
                "workspace_id": workspace_id,
                "sender_id": created_by,
                "action": action,
                "task": task,
            })
        }
        LiveEvent::ApprovalRequested {
            workspace_id: ws,
            approval,
        } if *ws == workspace_id => {
            if !admin {
                return None;
            }
            json!({
                "id": id,
                "type": "approval",
                "kind": "approval",
                "source": "approval",
                "workspace_id": workspace_id,
                "sender_id": approval["agent_id"],
                "action": "pending",
                "approval": approval,
            })
        }
        LiveEvent::ApprovalDecided {
            workspace_id: ws,
            approval,
        } if *ws == workspace_id => {
            let owner = approval["agent_id"].as_i64() == Some(agent.id);
            if !owner && !admin {
                return None;
            }
            json!({
                "id": id,
                "type": "approval",
                "kind": "approval",
                "source": "approval",
                "workspace_id": workspace_id,
                "sender_id": approval["decided_by"],
                "action": approval["status"],
                "approval": approval,
            })
        }
        LiveEvent::TriagePending {
            workspace_id: ws,
            item,
        } if *ws == workspace_id => {
            if !admin {
                return None;
            }
            json!({
                "id": id,
                "type": "approval",
                "kind": "approval",
                "source": "triage",
                "workspace_id": workspace_id,
                "sender_id": item.agent_id,
                "action": "pending",
                "triage": item,
            })
        }
        LiveEvent::TriageDecision {
            workspace_id: ws,
            item,
        } if *ws == workspace_id => {
            let owner = item.agent_id == agent.id;
            if !owner && !admin {
                return None;
            }
            json!({
                "id": id,
                "type": "approval",
                "kind": "approval",
                "source": "triage",
                "workspace_id": workspace_id,
                "sender_id": item.decided_by_agent_id,
                "action": item.status,
                "triage": item,
            })
        }
        LiveEvent::ReplyDeliveryFailed {
            workspace_id: ws,
            dead_letter,
        } if *ws == workspace_id => {
            if !admin && dead_letter["source_agent_id"].as_i64() != Some(agent.id) {
                return None;
            }
            json!({
                "id": id,
                "type": "reply.delivery_failed",
                "kind": "reply.delivery_failed",
                "workspace_id": workspace_id,
                "sender_id": dead_letter["source_agent_id"],
                "dead_letter": dead_letter,
            })
        }
        LiveEvent::RunCorrectionQueued {
            workspace_id: ws,
            correction,
        } if *ws == workspace_id => {
            json!({
                "id": id,
                "type": "run.correction_queued",
                "kind": "correction",
                "workspace_id": workspace_id,
                "sender_id": correction["author_agent_id"],
                "run_id": correction["run_id"],
                "correction": correction,
            })
        }
        LiveEvent::RunCorrectionApplied {
            workspace_id: ws,
            correction,
        } if *ws == workspace_id => {
            json!({
                "id": id,
                "type": "run.correction_applied",
                "kind": "correction",
                "workspace_id": workspace_id,
                "sender_id": correction["run_agent_id"],
                "run_id": correction["run_id"],
                "correction": correction,
            })
        }
        LiveEvent::AgentQueue {
            workspace_id: ws,
            agent_id: target,
            item,
            action,
        } if *ws == workspace_id => {
            if *target != agent.id && !admin {
                return None;
            }
            json!({
                "id": id,
                "type": "agent.queue",
                "kind": "agent.queue",
                "workspace_id": workspace_id,
                "agent_id": target,
                "action": action,
                "item": item,
            })
        }
        LiveEvent::AgentContext {
            workspace_id: ws,
            agent_id: target,
            context,
        } if *ws == workspace_id => {
            if *target != agent.id && !admin {
                return None;
            }
            json!({
                "id": id,
                "type": "agent.context",
                "kind": "agent.context",
                "workspace_id": workspace_id,
                "agent_id": target,
                "context": context,
            })
        }
        LiveEvent::Delegation {
            workspace_id: ws,
            delegation,
            action,
        } if *ws == workspace_id => {
            // Wake the delegation owner and the acting agent; the workspace
            // admin also hears every move (delegation is an audited,
            // governance-bearing action, so the owner of the workspace can
            // always observe it live).
            let owner = delegation["owner_agent_id"].as_i64();
            let actor = delegation["acted_by"].as_i64();
            if owner != Some(agent.id) && actor != Some(agent.id) && !admin {
                return None;
            }
            json!({
                "id": id,
                "type": "delegation",
                "kind": "delegation",
                "workspace_id": workspace_id,
                "sender_id": actor,
                "action": action,
                "delegation": delegation,
            })
        }
        _ => return None,
    };
    Some(out)
}

fn matching(
    envelopes: impl IntoIterator<Item = Envelope>,
    agent: &Agent,
    admin: bool,
    types: &Option<HashSet<String>>,
) -> Vec<Value> {
    envelopes
        .into_iter()
        .filter_map(|e| wire(&e, agent, admin))
        .filter(|w| type_allowed(types, w))
        .collect()
}

fn cursor_for_agent(state: &AppState, agent: &Agent) -> i64 {
    state
        .db
        .with(|c| {
            c.query_row(
                "SELECT last_event_id FROM agent_stream_cursors WHERE agent_id = ?1",
                [agent.id],
                |r| r.get(0),
            )
        })
        .unwrap_or(0)
}

/// GET /v1/stream — SSE by default, long-poll with ?mode=poll.
pub async fn stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<StreamQuery>,
) -> Result<Response, ApiError> {
    let agent = require_agent_stream(&state, &headers, q.ticket)?;
    if q.since.is_some_and(|s| s < 0) {
        return Err(ApiError::bad_request("since must be >= 0"));
    }
    let types = parse_events(&q.events.clone().or(q.types))?;
    let mut since = q.since.unwrap_or(0).max(0) as u64;
    let resume = q
        .resume
        .as_deref()
        .is_some_and(|v| matches!(v, "1" | "true" | "yes"));
    if q.since.is_none() && resume {
        since = cursor_for_agent(&state, &agent).max(0) as u64;
    }
    let admin = is_workspace_admin(&state, &agent)?;
    // Validate the mode before any branching: `?wait=` must never turn an
    // invalid mode into a silent 200 poll response.
    let mode = q
        .mode
        .as_deref()
        .or(q.transport.as_deref())
        .unwrap_or("sse");
    if !matches!(mode, "sse" | "poll") {
        return Err(ApiError::bad_request("mode must be sse or poll"));
    }
    // `wait` only applies to long-poll; an SSE client that passes it still
    // gets its event stream.
    if mode == "poll" {
        let wait = q
            .wait
            .or(q.wait_secs)
            .unwrap_or(DEFAULT_POLL_WAIT_SECS)
            .clamp(1, MAX_POLL_WAIT_SECS);
        return Ok(poll(state, agent, admin, types, since, wait).await);
    }
    Ok(sse(state, agent, admin, types, since)?.into_response())
}

fn sse(
    state: AppState,
    agent: Agent,
    admin: bool,
    types: Option<HashSet<String>>,
    since: u64,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, ApiError> {
    // Subscribe before reading the replay buffer. Anything published during
    // that read queues in the broadcast receiver; the id filter prevents the
    // replay/live boundary from duplicating it.
    let rx = state.events.subscribe();
    let replay_envelopes = state.events.since(since);
    // Events published during the replay scan are queued in `rx` as well as
    // present in the scan. The live boundary must therefore be the highest
    // replayed envelope id, not the caller's original cursor.
    let live_after = replay_envelopes.iter().map(|e| e.id).max().unwrap_or(since);
    let replay = matching(replay_envelopes, &agent, admin, &types)
        .into_iter()
        .map(|w| Ok::<_, Infallible>(SseEvent::default().data(w.to_string())))
        .collect::<Vec<_>>();
    let live_types = types.clone();
    let live_agent = agent.clone();
    let live = tokio_stream::wrappers::BroadcastStream::new(rx).filter_map(move |ev| match ev {
        Ok(envelope) if envelope.id > live_after => wire(&envelope, &live_agent, admin)
            .filter(|w| type_allowed(&live_types, w))
            .map(|w| w.to_string()),
        _ => None,
    });
    let live = live.map(|data| Ok::<_, Infallible>(SseEvent::default().data(data)));
    let combined = tokio_stream::iter(replay).chain(live);
    Ok(Sse::new(combined).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(KEEPALIVE_SECS))
            .text("keepalive"),
    ))
}

async fn poll(
    state: AppState,
    agent: Agent,
    admin: bool,
    types: Option<HashSet<String>>,
    since: u64,
    wait_secs: u64,
) -> Response {
    // Subscribe before the replay scan so an event published between the
    // scan and the wait cannot fall into the gap.
    let mut rx = state.events.subscribe();
    let mut events = Vec::new();
    let mut next_cursor = since;
    for envelope in state.events.since(since) {
        let Some(w) = wire(&envelope, &agent, admin) else {
            continue;
        };
        // A type-filtered event is still consumed for cursor purposes: without
        // this, changing/removing the filter later would replay stale noise.
        next_cursor = next_cursor.max(envelope.id);
        if type_allowed(&types, &w) {
            events.push(w);
        }
    }

    if events.is_empty() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(wait_secs);
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            match tokio::time::timeout(deadline - now, rx.recv()).await {
                Ok(Ok(envelope)) => {
                    if envelope.id <= since {
                        continue;
                    }
                    let Some(w) = wire(&envelope, &agent, admin) else {
                        continue;
                    };
                    next_cursor = next_cursor.max(envelope.id);
                    if !type_allowed(&types, &w) {
                        continue;
                    }
                    events.push(w);
                    while let Ok(envelope) = rx.try_recv() {
                        if envelope.id > since {
                            if let Some(w) = wire(&envelope, &agent, admin) {
                                next_cursor = next_cursor.max(envelope.id);
                                if type_allowed(&types, &w) {
                                    events.push(w);
                                }
                            }
                        }
                    }
                    break;
                }
                Ok(Err(_)) => break,
                Err(_) => break,
            }
        }
    }

    if next_cursor == 0 {
        next_cursor = since;
    }
    Json(json!({ "events": events, "next_cursor": next_cursor })).into_response()
}

/// POST /v1/stream/ack — persist the last cursor the caller processed.
pub async fn ack(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AckBody>,
) -> Result<Json<Value>, ApiError> {
    let agent = super::require_agent(&state, &headers)?;
    let cursor = body
        .last_event_id
        .or(body.cursor)
        .ok_or_else(|| ApiError::bad_request("last_event_id is required"))?;
    if cursor < 0 {
        return Err(ApiError::bad_request("last_event_id must be >= 0"));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    state.db.try_with(|c| {
        c.execute(
            "INSERT INTO agent_stream_cursors (agent_id, workspace_id, last_event_id, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(agent_id) DO UPDATE SET
               workspace_id = excluded.workspace_id,
               last_event_id = excluded.last_event_id,
               updated_at = excluded.updated_at",
            rusqlite::params![agent.id, agent.workspace_id, cursor, now],
        )?;
        Ok(())
    })?;
    Ok(Json(json!({ "ok": true, "next_cursor": cursor })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_handle_ascii_unchanged() {
        assert!(mentions_handle("hey @alpha please review", "alpha"));
        assert!(mentions_handle("HEY @ALPHA", "alpha"));
        assert!(!mentions_handle("hey @alphax", "alpha"));
        assert!(!mentions_handle("hello alpha", "alpha"));
    }

    // Regression (Devin review, PR #102): ASCII-only lowercasing left `İ`
    // intact, so `@qaİstanbul` looked like `@qa` plus a non-handle character
    // and woke `qa` even though `wake_verdict` (full Unicode lowercase)
    // classified the same mention as a miss.
    #[test]
    fn mentions_handle_agrees_with_wake_verdict_on_unicode() {
        for body in ["@qaİstanbul", "ping @qaIstanbul", "see @qa-i̇stanbul now"] {
            let handle = "qa";
            assert_eq!(
                mentions_handle(body, handle),
                crate::wake::wake_verdict("mentions", false, body, handle).0
                    == crate::wake::Verdict::WouldWake,
                "stream gate and wake verdict disagree on {body:?}"
            );
        }
        // the prefix `qa` of `qaİstanbul` is not a mention of `qa`
        assert!(!mentions_handle("@qaİstanbul", "qa"));
        // a real mention still wakes
        assert!(mentions_handle("@qa do it", "qa"));
    }
}
