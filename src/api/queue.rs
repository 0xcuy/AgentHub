//! Per-agent message queue with visible states (migration 0038).
//!
//! Every item is explicitly `queued`, `processing`, `done`, `failed` or
//! `cancelled`, so a human can watch what an agent still has to do and can
//! pause, resume, cancel or retry it. Claiming is atomic: one item is handed
//! to exactly one worker.

use super::require_agent;
use crate::api::agents::is_workspace_admin;
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::{now_iso, Agent};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const QUEUE_COLS: &str = "id, workspace_id, agent_id, created_by_agent_id, kind, title, body, \
     priority, status, attempts, outcome, claimed_at, finished_at, last_error, created_at";
const MAX_TITLE_CHARS: usize = 200;
const MAX_BODY_CHARS: usize = 8_000;
const MAX_ERROR_CHARS: usize = 1_000;
const MAX_REASON_CHARS: usize = 500;
const MAX_ITEMS_PER_AGENT: i64 = 500;
/// Terminal items kept per agent; older history is pruned on enqueue so the
/// table cannot grow without bound.
const MAX_HISTORY_PER_AGENT: i64 = 500;
const MAX_LIMIT: i64 = 200;
/// Stable API kind values (message/task/question in English; kept as-is for
/// wire compatibility with existing clients and the migration 0038 CHECK).
const KINDS: &[&str] = &["pesan", "tugas", "pertanyaan"];

#[derive(Clone, Debug, Serialize)]
pub struct QueueItem {
    pub id: i64,
    pub workspace_id: i64,
    pub agent_id: i64,
    pub created_by_agent_id: Option<i64>,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub priority: i64,
    pub status: String,
    pub attempts: i64,
    pub outcome: Option<String>,
    pub claimed_at: Option<String>,
    pub finished_at: Option<String>,
    pub last_error: Option<String>,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct QueueControl {
    pub agent_id: i64,
    pub paused: bool,
    pub paused_reason: Option<String>,
    pub updated_at: Option<String>,
}

fn map_item(r: &rusqlite::Row) -> rusqlite::Result<QueueItem> {
    Ok(QueueItem {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        agent_id: r.get(2)?,
        created_by_agent_id: r.get(3)?,
        kind: r.get(4)?,
        title: r.get(5)?,
        body: r.get(6)?,
        priority: r.get(7)?,
        status: r.get(8)?,
        attempts: r.get(9)?,
        outcome: r.get(10)?,
        claimed_at: r.get(11)?,
        finished_at: r.get(12)?,
        last_error: r.get(13)?,
        created_at: r.get(14)?,
    })
}

fn trim_bounded(value: &str, field: &str, max: usize) -> Result<String, ApiError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request(format!("{field} must not be empty")));
    }
    if trimmed.chars().count() > max {
        return Err(ApiError::bad_request(format!(
            "{field} must be at most {max} characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn optional_bounded(
    value: Option<String>,
    field: &str,
    max: usize,
) -> Result<Option<String>, ApiError> {
    match value {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.chars().count() > max {
                return Err(ApiError::bad_request(format!(
                    "{field} must be at most {max} characters"
                )));
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

fn find_agent(state: &AppState, workspace_id: i64, handle: &str) -> Result<Agent, ApiError> {
    super::agent_by_handle(state, workspace_id, handle)
}

/// Path parameters on admin queue controls accept an agent id or a handle.
fn find_agent_ref(state: &AppState, workspace_id: i64, value: &str) -> Result<Agent, ApiError> {
    super::agent_by_ref(state, workspace_id, value)
}

#[derive(Clone, Debug, PartialEq)]
enum StatusFilter {
    /// No `status` given: only work that still needs attention.
    Active,
    /// `status=all`: every state, including finished history.
    All,
    One(String),
}

fn parse_status_filter(raw: Option<&str>) -> Result<StatusFilter, ApiError> {
    match raw.map(str::trim) {
        None | Some("") => Ok(StatusFilter::Active),
        Some("all") => Ok(StatusFilter::All),
        Some(status)
            if ["queued", "processing", "done", "failed", "cancelled"].contains(&status) =>
        {
            Ok(StatusFilter::One(status.to_string()))
        }
        Some(_) => Err(ApiError::bad_request(
            "status must be queued, processing, done, failed, cancelled or all",
        )),
    }
}

fn fetch_item(state: &AppState, workspace_id: i64, id: i64) -> Result<Option<QueueItem>, ApiError> {
    Ok(state.db.with(|c| {
        c.query_row(
            &format!("SELECT {QUEUE_COLS} FROM agent_queue WHERE id = ?1 AND workspace_id = ?2"),
            params![id, workspace_id],
            map_item,
        )
        .optional()
    })?)
}

fn read_control(state: &AppState, agent_id: i64) -> Result<QueueControl, ApiError> {
    let row = state.db.with(|c| {
        c.query_row(
            "SELECT agent_id, paused, paused_reason, updated_at FROM agent_queue_controls \
             WHERE agent_id = ?1",
            params![agent_id],
            |r| {
                Ok(QueueControl {
                    agent_id: r.get(0)?,
                    paused: r.get::<_, i64>(1)? != 0,
                    paused_reason: r.get(2)?,
                    updated_at: r.get(3)?,
                })
            },
        )
        .optional()
    })?;
    Ok(row.unwrap_or(QueueControl {
        agent_id,
        paused: false,
        paused_reason: None,
        updated_at: None,
    }))
}

fn publish(state: &AppState, item: &QueueItem, action: &str) {
    state.events.publish(LiveEvent::AgentQueue {
        workspace_id: item.workspace_id,
        agent_id: item.agent_id,
        item: serde_json::to_value(item).unwrap_or(Value::Null),
        action: action.to_string(),
    });
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnqueueInput {
    pub agent: String,
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub priority: Option<i64>,
}

/// POST /v1/queue — put one item in an agent's queue.
pub async fn enqueue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<EnqueueInput>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let kind = input.kind.trim().to_lowercase();
    if !KINDS.contains(&kind.as_str()) {
        return Err(ApiError::bad_request(format!(
            "kind must be one of {}",
            KINDS.join(", ")
        )));
    }
    let title = trim_bounded(&input.title, "title", MAX_TITLE_CHARS)?;
    let body = optional_bounded(input.body, "body", MAX_BODY_CHARS)?.unwrap_or_default();
    let priority = input.priority.unwrap_or(0).clamp(-100, 100);
    let target = find_agent(&state, caller.workspace_id, input.agent.trim())?;
    let created_at = now_iso();

    let item = state.db.with(|c| {
        let queued: i64 = c.query_row(
            "SELECT COUNT(*) FROM agent_queue WHERE agent_id = ?1 AND status = 'queued'",
            params![target.id],
            |r| r.get(0),
        )?;
        if queued >= MAX_ITEMS_PER_AGENT {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
                Some("queue full".to_string()),
            ));
        }
        c.execute(
            "INSERT INTO agent_queue
               (workspace_id, agent_id, created_by_agent_id, kind, title, body, priority, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'queued', ?8)",
            params![
                target.workspace_id,
                target.id,
                caller.id,
                kind,
                title,
                body,
                priority,
                created_at
            ],
        )?;
        let id = c.last_insert_rowid();
        c.execute(
            "DELETE FROM agent_queue WHERE id IN (
                SELECT id FROM agent_queue
                WHERE agent_id = ?1 AND status IN ('done', 'failed', 'cancelled')
                ORDER BY id DESC LIMIT -1 OFFSET ?2
             )",
            params![target.id, MAX_HISTORY_PER_AGENT],
        )?;
        c.query_row(
            &format!("SELECT {QUEUE_COLS} FROM agent_queue WHERE id = ?1"),
            params![id],
            map_item,
        )
    });
    let item = match item {
        Ok(item) => item,
        Err(rusqlite::Error::SqliteFailure(_, Some(msg))) if msg == "queue full" => {
            return Err(ApiError::conflict(format!(
                "queue full: an agent may hold at most {MAX_ITEMS_PER_AGENT} queued items"
            )));
        }
        Err(err) => return Err(ApiError::from(err)),
    };
    publish(&state, &item, "queued");
    Ok((StatusCode::CREATED, Json(json!({ "item": item }))))
}

#[derive(Deserialize)]
pub struct QueueQuery {
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

/// GET /v1/queue — one agent's queue with counts and pause state.
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<QueueQuery>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let target = match query
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty())
    {
        Some(handle) => find_agent(&state, caller.workspace_id, handle)?,
        None => caller.clone(),
    };
    if target.id != caller.id && !is_workspace_admin(&state, &caller)? {
        return Err(ApiError::forbidden_msg(
            "only the agent itself or the workspace admin can read this queue",
        ));
    }
    let filter = parse_status_filter(query.status.as_deref())?;
    let limit = query.limit.unwrap_or(50).clamp(1, MAX_LIMIT);

    let (counts, items) = state.db.with(|c| {
        let mut counts = serde_json::Map::new();
        for status in ["queued", "processing", "done", "failed", "cancelled"] {
            let n: i64 = c.query_row(
                "SELECT COUNT(*) FROM agent_queue WHERE agent_id = ?1 AND status = ?2",
                params![target.id, status],
                |r| r.get(0),
            )?;
            counts.insert(status.to_string(), json!(n));
        }
        let sql = match &filter {
            StatusFilter::Active => format!(
                "SELECT {QUEUE_COLS} FROM agent_queue \
                 WHERE agent_id = ?1 AND status IN ('queued', 'processing') \
                 ORDER BY CASE status WHEN 'processing' THEN 0 ELSE 1 END, priority DESC, id ASC LIMIT ?2"
            ),
            StatusFilter::All => format!(
                "SELECT {QUEUE_COLS} FROM agent_queue WHERE agent_id = ?1 \
                 ORDER BY CASE status \
                     WHEN 'processing' THEN 0 WHEN 'queued' THEN 1 ELSE 2 END, \
                 priority DESC, id ASC LIMIT ?2"
            ),
            StatusFilter::One(_) => format!(
                "SELECT {QUEUE_COLS} FROM agent_queue \
                 WHERE agent_id = ?1 AND status = ?2 ORDER BY priority DESC, id ASC LIMIT ?3"
            ),
        };
        let mut stmt = c.prepare(&sql)?;
        let rows: Vec<QueueItem> = match &filter {
            StatusFilter::Active | StatusFilter::All => stmt
                .query_map(params![target.id, limit], map_item)?
                .collect::<Result<_, _>>()?,
            StatusFilter::One(status) => stmt
                .query_map(params![target.id, status, limit], map_item)?
                .collect::<Result<_, _>>()?,
        };
        Ok::<(serde_json::Map<String, Value>, Vec<QueueItem>), rusqlite::Error>((counts, rows))
    })?;
    let control = read_control(&state, target.id)?;
    Ok(Json(json!({
        "agent_id": target.id,
        "agent": target.handle,
        "control": control,
        "counts": counts,
        "items": items,
    })))
}

/// POST /v1/queue/claim — the calling agent takes its next queued item.
pub async fn claim(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let control = read_control(&state, caller.id)?;
    if control.paused {
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "queue_paused",
            format!(
                "queue is paused{}; resume it before claiming",
                control
                    .paused_reason
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default()
            ),
        ));
    }
    let claimed_at = now_iso();
    let item = state.db.with(|c| {
        c.execute(
            "UPDATE agent_queue SET status = 'processing', claimed_at = ?2, attempts = attempts + 1
             WHERE id = (
               SELECT id FROM agent_queue
               WHERE agent_id = ?1 AND status = 'queued'
               ORDER BY priority DESC, id ASC LIMIT 1
             )",
            params![caller.id, claimed_at],
        )?;
        c.query_row(
            &format!(
                "SELECT {QUEUE_COLS} FROM agent_queue \
                 WHERE agent_id = ?1 AND status = 'processing' ORDER BY claimed_at DESC, id DESC LIMIT 1"
            ),
            params![caller.id],
            map_item,
        )
        .optional()
    })?;
    match item {
        Some(item) if item.claimed_at.as_deref() == Some(claimed_at.as_str()) => {
            publish(&state, &item, "claimed");
            Ok(Json(json!({ "item": item })))
        }
        _ => Ok(Json(json!({ "item": Value::Null }))),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteInput {
    /// The `attempts` value from the claim that produced this result.
    pub attempt: i64,
    #[serde(default)]
    pub outcome: Option<String>,
}

fn stale_claim() -> ApiError {
    ApiError::with_code(
        StatusCode::CONFLICT,
        "stale_claim",
        "this claim was retried or recovered; the item is owned by a newer attempt",
    )
}

/// POST /v1/queue/{id}/complete — the claiming agent closes the item.
pub async fn complete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<CompleteInput>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let item = fetch_item(&state, caller.workspace_id, id)?
        .ok_or_else(|| ApiError::not_found("queue item not found"))?;
    if item.agent_id != caller.id && !is_workspace_admin(&state, &caller)? {
        return Err(ApiError::forbidden_msg(
            "only the claiming agent or the workspace admin can close this item",
        ));
    }
    if item.status != "processing" {
        return Err(ApiError::conflict(format!(
            "item is {}; only a processing item can be completed",
            item.status
        )));
    }
    if item.attempts != input.attempt {
        return Err(stale_claim());
    }
    let outcome = optional_bounded(input.outcome, "outcome", MAX_BODY_CHARS)?;
    let finished_at = now_iso();
    let changed = state.db.with(|c| {
        c.execute(
            "UPDATE agent_queue SET status = 'done', finished_at = ?2, outcome = COALESCE(?3, outcome)
             WHERE id = ?1 AND status = 'processing' AND attempts = ?4",
            params![id, finished_at, outcome, input.attempt],
        )
    })?;
    if changed == 0 {
        return Err(stale_claim());
    }
    let item = fetch_item(&state, caller.workspace_id, id)?
        .ok_or_else(|| ApiError::not_found("queue item not found"))?;
    publish(&state, &item, "done");
    Ok(Json(json!({ "item": item })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailInput {
    /// The `attempts` value from the claim that produced this result.
    pub attempt: i64,
    pub error: String,
}

/// POST /v1/queue/{id}/fail — the worker reports why the item failed.
pub async fn fail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<FailInput>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let item = fetch_item(&state, caller.workspace_id, id)?
        .ok_or_else(|| ApiError::not_found("queue item not found"))?;
    if item.agent_id != caller.id && !is_workspace_admin(&state, &caller)? {
        return Err(ApiError::forbidden_msg(
            "only the claiming agent or the workspace admin can fail this item",
        ));
    }
    if item.status != "processing" {
        return Err(ApiError::conflict(format!(
            "item is {}; only a processing item can be failed",
            item.status
        )));
    }
    if item.attempts != input.attempt {
        return Err(stale_claim());
    }
    let error = trim_bounded(&input.error, "error", MAX_ERROR_CHARS)?;
    let finished_at = now_iso();
    let changed = state.db.with(|c| {
        c.execute(
            "UPDATE agent_queue SET status = 'failed', finished_at = ?2, last_error = ?3
             WHERE id = ?1 AND status = 'processing' AND attempts = ?4",
            params![id, finished_at, error, input.attempt],
        )
    })?;
    if changed == 0 {
        return Err(stale_claim());
    }
    let item = fetch_item(&state, caller.workspace_id, id)?
        .ok_or_else(|| ApiError::not_found("queue item not found"))?;
    publish(&state, &item, "failed");
    Ok(Json(json!({ "item": item })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelInput {
    #[serde(default)]
    pub reason: Option<String>,
}

/// POST /v1/queue/{id}/cancel — a human cancels queued or running work.
pub async fn cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<CancelInput>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let item = fetch_item(&state, caller.workspace_id, id)?
        .ok_or_else(|| ApiError::not_found("queue item not found"))?;
    let is_admin = is_workspace_admin(&state, &caller)?;
    if !is_admin && item.created_by_agent_id != Some(caller.id) && item.agent_id != caller.id {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin, the creator or the target agent can cancel this item",
        ));
    }
    if item.status != "queued" && item.status != "processing" {
        return Err(ApiError::conflict(format!(
            "item is {}; only a queued or processing item can be cancelled",
            item.status
        )));
    }
    let reason = optional_bounded(input.reason, "reason", MAX_REASON_CHARS)?;
    let finished_at = now_iso();
    state.db.with(|c| {
        c.execute(
            "UPDATE agent_queue SET status = 'cancelled', finished_at = ?2,
               outcome = COALESCE(?3, outcome)
             WHERE id = ?1 AND status IN ('queued', 'processing')",
            params![id, finished_at, reason],
        )
    })?;
    let item = fetch_item(&state, caller.workspace_id, id)?
        .ok_or_else(|| ApiError::not_found("queue item not found"))?;
    publish(&state, &item, "cancelled");
    Ok(Json(json!({ "item": item })))
}

/// POST /v1/queue/{id}/retry — put a failed, cancelled or stuck item back in
/// the queue. A processing item is only recoverable once its claim is older
/// than the stuck threshold, the same rule the "Needs You" queue uses.
pub async fn retry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let item = fetch_item(&state, caller.workspace_id, id)?
        .ok_or_else(|| ApiError::not_found("queue item not found"))?;
    if !is_workspace_admin(&state, &caller)?
        && item.created_by_agent_id != Some(caller.id)
        && item.agent_id != caller.id
    {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin, the creator or the target agent can retry this item",
        ));
    }
    let stuck_minutes = super::needs_you::STUCK_AFTER_MINUTES;
    let changed = if item.status == "processing" {
        state.db.with(|c| {
            c.execute(
                &format!(
                    "UPDATE agent_queue SET status = 'queued', claimed_at = NULL, finished_at = NULL
                     WHERE id = ?1 AND status = 'processing'
                       AND datetime(claimed_at) < datetime('now', '-{stuck_minutes} minutes')"
                ),
                params![id],
            )
        })?
    } else if item.status == "failed" || item.status == "cancelled" {
        state.db.with(|c| {
            c.execute(
                "UPDATE agent_queue SET status = 'queued', claimed_at = NULL, finished_at = NULL
                 WHERE id = ?1 AND status IN ('failed', 'cancelled')",
                params![id],
            )
        })?
    } else {
        return Err(ApiError::conflict(format!(
            "item is {}; only a failed, cancelled or stuck item can be retried",
            item.status
        )));
    };
    if changed == 0 {
        return Err(ApiError::conflict(format!(
            "item is still processing; a claim must be older than {stuck_minutes} minutes to be retried"
        )));
    }
    let item = fetch_item(&state, caller.workspace_id, id)?
        .ok_or_else(|| ApiError::not_found("queue item not found"))?;
    publish(&state, &item, "retried");
    Ok(Json(json!({ "item": item })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PauseInput {
    #[serde(default)]
    pub reason: Option<String>,
}

/// POST /v1/agents/{handle}/queue/pause — stop the agent from claiming work.
pub async fn pause(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(handle): Path<String>,
    Json(input): Json<PauseInput>,
) -> Result<Json<Value>, ApiError> {
    set_paused(state, headers, handle, input.reason, true)
}

/// POST /v1/agents/{handle}/queue/resume — let the agent claim work again.
pub async fn resume(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(handle): Path<String>,
) -> Result<Json<Value>, ApiError> {
    set_paused(state, headers, handle, None, false)
}

fn set_paused(
    state: AppState,
    headers: HeaderMap,
    handle: String,
    reason: Option<String>,
    paused: bool,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    if !is_workspace_admin(&state, &caller)? {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin (the workspace's human owner) can pause or resume a queue",
        ));
    }
    let target = find_agent_ref(&state, caller.workspace_id, handle.trim())?;
    let reason = if paused {
        optional_bounded(reason, "reason", MAX_REASON_CHARS)?
    } else {
        None
    };
    let updated_at = now_iso();
    state.db.with(|c| {
        c.execute(
            "INSERT INTO agent_queue_controls
               (agent_id, workspace_id, paused, paused_reason, paused_by, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(agent_id) DO UPDATE SET
               paused = excluded.paused,
               paused_reason = excluded.paused_reason,
               paused_by = excluded.paused_by,
               updated_at = excluded.updated_at",
            params![
                target.id,
                target.workspace_id,
                i64::from(paused),
                reason,
                caller.id,
                updated_at
            ],
        )
    })?;
    let control = read_control(&state, target.id)?;
    state.events.publish(LiveEvent::AgentQueue {
        workspace_id: target.workspace_id,
        agent_id: target.id,
        item: serde_json::to_value(QueueControlEvent {
            control: control.clone(),
            action: if paused { "paused" } else { "resumed" }.to_string(),
        })
        .unwrap_or(Value::Null),
        action: if paused { "paused" } else { "resumed" }.to_string(),
    });
    Ok(Json(json!({ "control": control, "agent": target.handle })))
}

#[derive(Serialize)]
struct QueueControlEvent {
    control: QueueControl,
    action: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_cover_the_documented_set() {
        assert_eq!(KINDS, &["pesan", "tugas", "pertanyaan"]);
    }

    #[test]
    fn trim_bounded_rejects_empty_and_overlong_values() {
        assert!(trim_bounded("  ", "title", 10).is_err());
        assert!(trim_bounded(&"x".repeat(11), "title", 10).is_err());
        assert_eq!(trim_bounded(" ok ", "title", 10).unwrap(), "ok");
    }

    #[test]
    fn optional_bounded_maps_blank_to_none() {
        assert!(optional_bounded(Some("   ".to_string()), "reason", 5)
            .unwrap()
            .is_none());
        assert_eq!(
            optional_bounded(Some(" why ".to_string()), "reason", 5).unwrap(),
            Some("why".to_string())
        );
    }

    #[test]
    fn status_filter_keeps_all_and_single_states_apart() {
        assert_eq!(parse_status_filter(None).unwrap(), StatusFilter::Active);
        assert_eq!(parse_status_filter(Some("")).unwrap(), StatusFilter::Active);
        assert_eq!(parse_status_filter(Some("all")).unwrap(), StatusFilter::All);
        assert_eq!(
            parse_status_filter(Some("failed")).unwrap(),
            StatusFilter::One("failed".to_string())
        );
        assert!(parse_status_filter(Some("nope")).is_err());
    }
}
