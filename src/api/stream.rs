//! Wake Gateway: `GET /v1/stream` — a single live-only event stream that
//! fans the hub's broadcast bus out to the calling agent, filtered to what
//! is relevant to them: their own inbox/mail receipts, and the workspace's
//! task, approval, handoff, proof, triage and system-alert events.
//!
//! Two transports share the path:
//! - default: Server-Sent Events, with a periodic keepalive comment so
//!   idle connections do not die silently;
//! - `?transport=poll&wait_secs=N`: a bounded long-poll that returns
//!   `{"events": [...]}` once at least one event arrives or the wait ends.
//!
//! Unlike `/v1/inbox/stream` this endpoint is live-only: nothing is
//! replayed on connect. Each event carries a globally unique `id` so
//! consumers (e.g. `aghub listen`) can dedup for their process lifetime.
//! Rate limiting is the shared per-token limiter every authenticated
//! endpoint already goes through — no separate limiter.

use super::require_agent_stream;
use crate::error::ApiError;
use crate::events::{Envelope, LiveEvent};
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::Json;
use futures_util::Stream;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::StreamExt;

/// Every event type this endpoint can emit; the `?types=` filter only
/// accepts values from this list.
pub const EVENT_TYPES: [&str; 10] = [
    "inbox_message",
    "mail",
    "system_alert",
    "handoff",
    "proof_card",
    "triage.pending",
    "triage.decision",
    "task",
    "approval_requested",
    "approval_decided",
];

pub const DEFAULT_POLL_WAIT_SECS: u64 = 25;
pub const MAX_POLL_WAIT_SECS: u64 = 60;
const KEEPALIVE_SECS: u64 = 25;

#[derive(serde::Deserialize)]
pub struct StreamQuery {
    pub token: Option<String>,
    pub types: Option<String>,
    pub transport: Option<String>,
    pub wait_secs: Option<u64>,
}

/// Parse the comma-separated `?types=` filter into a set, rejecting
/// unknown values with a clear message so typos fail fast instead of
/// silently filtering everything out.
fn parse_types(raw: &Option<String>) -> Result<Option<HashSet<String>>, ApiError> {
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
        Some(set) => ev["type"].as_str().map(|t| set.contains(t)).unwrap_or(false),
    }
}

/// Project a bus event onto the wire JSON for one agent: `None` when the
/// event is not relevant to them, otherwise the event payload with its
/// bus-wide unique `id` and its `type` name prepended.
fn wire(envelope: &Envelope, agent_id: i64, workspace_id: i64) -> Option<Value> {
    let id = envelope.id;
    let ev = &envelope.event;
    let out = match ev {
        LiveEvent::InboxMessage { agent_id: to, receipt_id, message } if *to == agent_id => {
            json!({ "id": id, "type": "inbox_message", "receipt_id": receipt_id, "message": message })
        }
        LiveEvent::Mail { agent_id: to, mail } if *to == agent_id => {
            json!({ "id": id, "type": "mail", "mail": mail })
        }
        LiveEvent::SystemAlert { workspace_id: ws, agent_id: subject, kind, message }
            if *ws == workspace_id =>
        {
            json!({ "id": id, "type": "system_alert", "agent_id": subject, "kind": kind, "message": message })
        }
        LiveEvent::Handoff { workspace_id: ws, handoff } if *ws == workspace_id => {
            json!({ "id": id, "type": "handoff", "handoff": handoff })
        }
        LiveEvent::ProofCard { workspace_id: ws, proof } if *ws == workspace_id => {
            json!({ "id": id, "type": "proof_card", "proof": proof })
        }
        LiveEvent::TriagePending { workspace_id: ws, item } if *ws == workspace_id => {
            json!({ "id": id, "type": "triage.pending", "item": item })
        }
        LiveEvent::TriageDecision { workspace_id: ws, item } if *ws == workspace_id => {
            json!({ "id": id, "type": "triage.decision", "item": item })
        }
        LiveEvent::Task { workspace_id: ws, task, action } if *ws == workspace_id => {
            json!({ "id": id, "type": "task", "action": action, "task": task })
        }
        LiveEvent::ApprovalRequested { workspace_id: ws, approval } if *ws == workspace_id => {
            json!({ "id": id, "type": "approval_requested", "approval": approval })
        }
        LiveEvent::ApprovalDecided { workspace_id: ws, approval } if *ws == workspace_id => {
            json!({ "id": id, "type": "approval_decided", "approval": approval })
        }
        _ => return None, // another agent's receipt or another workspace
    };
    Some(out)
}

/// GET /v1/stream — SSE by default, long-poll with ?transport=poll.
pub async fn stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<StreamQuery>,
) -> Result<Response, ApiError> {
    let agent = require_agent_stream(&state, &headers, q.token)?;
    let types = parse_types(&q.types)?;
    if q.transport.as_deref() == Some("poll") {
        let wait = q
            .wait_secs
            .unwrap_or(DEFAULT_POLL_WAIT_SECS)
            .clamp(1, MAX_POLL_WAIT_SECS);
        return Ok(poll(state, agent.id, agent.workspace_id, &types, wait).await);
    }
    Ok(sse(state, agent.id, agent.workspace_id, types)?.into_response())
}

/// Live-only SSE: subscribe to the bus and stream matching events as they
/// are published, with a keepalive comment every 25 s so proxies do not
/// close an idle connection without the client noticing.
fn sse(
    state: AppState,
    agent_id: i64,
    workspace_id: i64,
    types: Option<HashSet<String>>,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, ApiError> {
    let rx = state.events.subscribe();
    let live = tokio_stream::wrappers::BroadcastStream::new(rx).filter_map(move |ev| {
        match ev {
            Ok(envelope) => wire(&envelope, agent_id, workspace_id)
                .filter(|w| type_allowed(&types, w))
                .map(|w| w.to_string()),
            Err(_) => None, // sender lagged; live-only means the gap is gone
        }
    });
    let stream = live.map(|data| Ok::<_, Infallible>(SseEvent::default().data(data)));
    Ok(Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(KEEPALIVE_SECS))
            .text("keepalive"),
    ))
}

/// Bounded long-poll: subscribe, then wait until the first matching event
/// arrives (draining any that queued behind it) or the wait expires —
/// whichever comes first. Never holds the connection longer than `wait_secs`.
async fn poll(
    state: AppState,
    agent_id: i64,
    workspace_id: i64,
    types: &Option<HashSet<String>>,
    wait_secs: u64,
) -> Response {
    let mut rx = state.events.subscribe();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(wait_secs);
    let mut events: Vec<Value> = Vec::new();
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout(deadline - now, rx.recv()).await {
            Ok(Ok(envelope)) => {
                let Some(w) = wire(&envelope, agent_id, workspace_id) else {
                    continue;
                };
                if !type_allowed(types, &w) {
                    continue;
                }
                events.push(w);
                // Answer promptly: also deliver whatever already queued
                // behind the first event, then return.
                while let Ok(envelope) = rx.try_recv() {
                    if let Some(w) = wire(&envelope, agent_id, workspace_id)
                        .filter(|w| type_allowed(types, w))
                    {
                        events.push(w);
                    }
                }
                break;
            }
            Ok(Err(_)) => break, // lagged or bus gone; return what we have
            Err(_) => break,     // waited the full window with nothing
        }
    }
    Json(json!({ "events": events })).into_response()
}
