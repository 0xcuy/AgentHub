//! Per-item completion checklists for frozen context handoffs. These routes
//! live separately from handoffs.rs so the packet lifecycle stays small while
//! checklist validation can be strict: done needs a result, skipped/failed
//! needs a reason, and checked completion refuses unresolved work.

use super::require_agent;
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::{now_iso, Agent};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;

const MAX_ITEMS_PER_REQUEST: usize = 200;
const MAX_KEY_CHARS: usize = 200;
const MAX_TITLE_CHARS: usize = 500;
const MAX_INPUT_REF_CHARS: usize = 2_000;
const MAX_RESULT_CHARS: usize = 8_000;
const MAX_REASON_CHARS: usize = 2_000;
const ITEM_STATUSES: [&str; 5] = ["pending", "in_progress", "done", "skipped", "failed"];

#[derive(Clone, Debug, Serialize)]
pub struct HandoffItem {
    pub id: i64,
    pub workspace_id: i64,
    pub handoff_id: i64,
    pub item_key: String,
    pub position: i64,
    pub title: String,
    pub input_ref: String,
    pub status: String,
    pub result_summary: String,
    pub skip_reason: String,
    pub updated_by_agent_id: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct HandoffItemsProgress {
    pub total: i64,
    pub done: i64,
    pub skipped: i64,
    pub failed: i64,
    pub in_progress: i64,
    pub pending: i64,
    pub resolved: i64,
    pub completion_pct: i64,
    pub is_complete: bool,
    pub label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateHandoffItems {
    pub items: Vec<CreateHandoffItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateHandoffItem {
    pub item_key: String,
    pub title: String,
    #[serde(default)]
    pub input_ref: Option<String>,
}

#[derive(Deserialize)]
pub struct ItemsQuery {
    pub status: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateHandoffItem {
    pub status: String,
    #[serde(default)]
    pub result_summary: Option<String>,
    #[serde(default)]
    pub skip_reason: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteCheckedInput {
    #[serde(default)]
    pub allow_incomplete: bool,
}

#[derive(Clone)]
struct HandoffAccess {
    workspace_id: i64,
    from_agent_id: i64,
    to_agent_id: Option<i64>,
    claimed_by_agent_id: Option<i64>,
    status: String,
}

struct CompletionDecision {
    completed: bool,
    items: Vec<HandoffItem>,
    progress: HandoffItemsProgress,
    missing: Vec<serde_json::Value>,
    handoff: Option<super::handoffs::Handoff>,
}

fn valid_item_status(status: &str) -> bool {
    ITEM_STATUSES.contains(&status)
}

fn trim_required(value: &str, field: &str, max_chars: usize) -> Result<String, ApiError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request(format!("{field} must not be empty")));
    }
    if trimmed.chars().count() > max_chars {
        return Err(ApiError::bad_request(format!("{field} is too long")));
    }
    Ok(trimmed.to_string())
}

fn trim_optional(value: Option<String>, field: &str, max_chars: usize) -> Result<String, ApiError> {
    let Some(value) = value else {
        return Ok(String::new());
    };
    let trimmed = value.trim();
    if trimmed.chars().count() > max_chars {
        return Err(ApiError::bad_request(format!("{field} is too long")));
    }
    Ok(trimmed.to_string())
}

fn map_item_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<HandoffItem> {
    Ok(HandoffItem {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        handoff_id: r.get(2)?,
        item_key: r.get(3)?,
        position: r.get(4)?,
        title: r.get(5)?,
        input_ref: r.get(6)?,
        status: r.get(7)?,
        result_summary: r.get(8)?,
        skip_reason: r.get(9)?,
        updated_by_agent_id: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

const ITEM_SELECT: &str = "
SELECT id, workspace_id, handoff_id, item_key, position, title, input_ref,
       status, result_summary, skip_reason, updated_by_agent_id, created_at, updated_at
FROM handoff_items";

fn handoff_access(
    c: &mut rusqlite::Connection,
    handoff_id: i64,
    workspace_id: i64,
) -> Result<HandoffAccess, ApiError> {
    match c.query_row(
        "SELECT workspace_id, from_agent_id, to_agent_id, claimed_by_agent_id, status
         FROM handoffs WHERE id = ?1 AND workspace_id = ?2",
        params![handoff_id, workspace_id],
        |r| {
            Ok(HandoffAccess {
                workspace_id: r.get(0)?,
                from_agent_id: r.get(1)?,
                to_agent_id: r.get(2)?,
                claimed_by_agent_id: r.get(3)?,
                status: r.get(4)?,
            })
        },
    ) {
        Ok(h) => Ok(h),
        Err(rusqlite::Error::QueryReturnedNoRows) => Err(ApiError::not_found("handoff not found")),
        Err(e) => Err(ApiError::from(e)),
    }
}

fn select_item(
    c: &mut rusqlite::Connection,
    handoff_id: i64,
    item_id: i64,
    workspace_id: i64,
) -> Result<HandoffItem, ApiError> {
    match c.query_row(
        &format!("{ITEM_SELECT} WHERE id = ?1 AND handoff_id = ?2 AND workspace_id = ?3"),
        params![item_id, handoff_id, workspace_id],
        map_item_row,
    ) {
        Ok(item) => Ok(item),
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            Err(ApiError::not_found("handoff item not found"))
        }
        Err(e) => Err(ApiError::from(e)),
    }
}

fn select_items(
    c: &mut rusqlite::Connection,
    handoff_id: i64,
    workspace_id: i64,
    status: Option<&str>,
) -> rusqlite::Result<Vec<HandoffItem>> {
    let sql = if status.is_some() {
        format!(
            "{ITEM_SELECT} WHERE handoff_id = ?1 AND workspace_id = ?2 AND status = ?3 ORDER BY position ASC, id ASC"
        )
    } else {
        format!(
            "{ITEM_SELECT} WHERE handoff_id = ?1 AND workspace_id = ?2 ORDER BY position ASC, id ASC"
        )
    };
    let mut stmt = c.prepare(&sql)?;
    let rows = if let Some(status) = status {
        stmt.query_map(params![handoff_id, workspace_id, status], map_item_row)?
    } else {
        stmt.query_map(params![handoff_id, workspace_id], map_item_row)?
    };
    rows.collect()
}

fn progress_for(items: &[HandoffItem]) -> HandoffItemsProgress {
    let total = items.len() as i64;
    let done = items.iter().filter(|i| i.status == "done").count() as i64;
    let skipped = items.iter().filter(|i| i.status == "skipped").count() as i64;
    let failed = items.iter().filter(|i| i.status == "failed").count() as i64;
    let in_progress = items.iter().filter(|i| i.status == "in_progress").count() as i64;
    let pending = items.iter().filter(|i| i.status == "pending").count() as i64;
    let resolved = done + skipped + failed;
    let remaining = pending + in_progress;
    let completion_pct = if total == 0 {
        0
    } else {
        (resolved * 100) / total
    };
    let is_complete = remaining == 0;
    let label = if is_complete {
        format!("{resolved} / {total} resolved")
    } else {
        format!("{done} / {total} done ({remaining} remaining)")
    };
    HandoffItemsProgress {
        total,
        done,
        skipped,
        failed,
        in_progress,
        pending,
        resolved,
        completion_pct,
        is_complete,
        label,
    }
}

fn missing_items(items: &[HandoffItem]) -> Vec<serde_json::Value> {
    items
        .iter()
        .filter(|i| matches!(i.status.as_str(), "pending" | "in_progress"))
        .map(|i| {
            json!({
                "id": i.id,
                "item_key": i.item_key,
                "title": i.title,
                "status": i.status,
                "position": i.position,
            })
        })
        .collect()
}

fn can_add_items(agent: &Agent, handoff: &HandoffAccess, admin: bool) -> bool {
    admin || handoff.from_agent_id == agent.id
}

fn can_update_items(agent: &Agent, handoff: &HandoffAccess, admin: bool) -> bool {
    admin || handoff.claimed_by_agent_id == Some(agent.id) || handoff.to_agent_id == Some(agent.id)
}

fn can_complete(agent: &Agent, handoff: &HandoffAccess, admin: bool) -> bool {
    admin || handoff.from_agent_id == agent.id || handoff.claimed_by_agent_id == Some(agent.id)
}

fn decide_completion(
    c: &mut rusqlite::Connection,
    agent: &Agent,
    handoff_id: i64,
    admin: bool,
    allow_incomplete: bool,
) -> Result<CompletionDecision, ApiError> {
    let handoff = handoff_access(c, handoff_id, agent.workspace_id)?;
    if !can_complete(agent, &handoff, admin) {
        return Err(ApiError::forbidden_msg(
            "only the creator, claimer, or workspace admin can complete a handoff",
        ));
    }
    if handoff.status == "open" {
        return Err(ApiError::conflict(
            "handoff must be picked up before it is completed",
        ));
    }
    if handoff.status == "completed" {
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "already_completed",
            "handoff is already completed",
        ));
    }
    let items = select_items(c, handoff_id, agent.workspace_id, None)?;
    let progress = progress_for(&items);
    let missing = missing_items(&items);
    let unresolved = progress.pending + progress.in_progress;
    if unresolved > 0 && !allow_incomplete {
        return Ok(CompletionDecision {
            completed: false,
            items,
            progress,
            missing,
            handoff: None,
        });
    }
    let changed = c.execute(
        "UPDATE handoffs SET status = 'completed'
         WHERE id = ?1 AND workspace_id = ?2 AND status = 'picked_up'",
        params![handoff_id, agent.workspace_id],
    )?;
    if changed == 0 {
        return Err(ApiError::conflict("handoff is not picked up"));
    }
    let handoff = select_full_handoff(c, handoff_id, agent.workspace_id)?;
    Ok(CompletionDecision {
        completed: true,
        items,
        progress,
        missing,
        handoff: Some(handoff),
    })
}

fn incomplete_handoff_response(
    progress: &HandoffItemsProgress,
    missing: &[serde_json::Value],
) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": {
                "code": "incomplete_handoff",
                "message": "handoff still has unresolved required items",
            },
            "pending_count": progress.pending + progress.in_progress,
            "missing_items": missing,
            "progress": progress,
        })),
    )
        .into_response()
}

fn publish_handoff_completion(state: &AppState, handoff: &super::handoffs::Handoff) {
    if let Ok(value) = serde_json::to_value(handoff) {
        state.events.publish(LiveEvent::Handoff {
            workspace_id: handoff.workspace_id,
            handoff: value,
        });
    }
}

fn publish_item_updated(
    state: &AppState,
    workspace_id: i64,
    handoff_id: i64,
    item: &HandoffItem,
    progress: &HandoffItemsProgress,
) {
    let Ok(item) = serde_json::to_value(item) else {
        return;
    };
    let Ok(progress) = serde_json::to_value(progress) else {
        return;
    };
    state.events.publish(LiveEvent::HandoffItemUpdated {
        workspace_id,
        handoff_id,
        item,
        progress,
    });
}

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(handoff_id): Path<i64>,
    Json(input): Json<CreateHandoffItems>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if input.items.is_empty() {
        return Err(ApiError::bad_request("items must not be empty"));
    }
    if input.items.len() > MAX_ITEMS_PER_REQUEST {
        return Err(ApiError::bad_request("items has too many entries"));
    }
    let mut seen = HashSet::new();
    let mut cleaned = Vec::with_capacity(input.items.len());
    for item in input.items {
        let item_key = trim_required(&item.item_key, "item_key", MAX_KEY_CHARS)?;
        if !seen.insert(item_key.clone()) {
            return Err(ApiError::bad_request("duplicate item_key in items"));
        }
        let title = trim_required(&item.title, "title", MAX_TITLE_CHARS)?;
        let input_ref = trim_optional(item.input_ref, "input_ref", MAX_INPUT_REF_CHARS)?;
        cleaned.push((item_key, title, input_ref));
    }
    let admin = super::agents::is_workspace_admin(&state, &agent)?;
    let now = now_iso();
    let (items, progress) = state.db.try_with(|c| {
        let handoff = handoff_access(c, handoff_id, agent.workspace_id)?;
        if !can_add_items(&agent, &handoff, admin) {
            return Err(ApiError::forbidden_msg(
                "only the handoff creator or workspace admin can add required items",
            ));
        }
        if handoff.status == "completed" {
            return Err(ApiError::conflict("handoff is already completed"));
        }
        {
            let tx = c.transaction()?;
            let next_position: i64 = tx.query_row(
                "SELECT COALESCE(MAX(position), 0) + 1 FROM handoff_items WHERE handoff_id = ?1",
                [handoff_id],
                |r| r.get(0),
            )?;
            for (offset, (item_key, title, input_ref)) in cleaned.iter().enumerate() {
                let position = next_position + offset as i64;
                if let Err(e) = tx.execute(
                    "INSERT INTO handoff_items (
                       workspace_id, handoff_id, item_key, position, title, input_ref,
                       status, result_summary, skip_reason, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', '', '', ?7, ?7)",
                    params![
                        handoff.workspace_id,
                        handoff_id,
                        item_key,
                        position,
                        title,
                        input_ref,
                        now
                    ],
                ) {
                    return Err(if super::is_unique_violation(&e) {
                        ApiError::with_code(
                            StatusCode::CONFLICT,
                            "duplicate_item_key",
                            format!("item_key {item_key:?} already exists in this handoff"),
                        )
                    } else {
                        ApiError::from(e)
                    });
                }
            }
            tx.commit()?;
        }
        let items = select_items(c, handoff_id, agent.workspace_id, None)?;
        let progress = progress_for(&items);
        Ok((items, progress))
    })?;
    let missing = missing_items(&items);
    if let Some(last) = items.last() {
        publish_item_updated(&state, agent.workspace_id, handoff_id, last, &progress);
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "handoff_id": handoff_id,
            "items": items,
            "progress": progress,
            "missing_items": missing,
        })),
    ))
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(handoff_id): Path<i64>,
    Query(q): Query<ItemsQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if let Some(status) = q.status.as_deref() {
        if !valid_item_status(status) {
            return Err(ApiError::bad_request(
                "status must be pending, in_progress, done, skipped, or failed",
            ));
        }
    }
    let (handoff_status, items, progress, missing) = state.db.try_with(|c| {
        let handoff = handoff_access(c, handoff_id, agent.workspace_id)?;
        let all_items = select_items(c, handoff_id, agent.workspace_id, None)?;
        let progress = progress_for(&all_items);
        let missing = missing_items(&all_items);
        let items = if let Some(status) = q.status.as_deref() {
            all_items
                .into_iter()
                .filter(|i| i.status == status)
                .collect()
        } else {
            all_items
        };
        Ok((handoff.status, items, progress, missing))
    })?;
    Ok(Json(json!({
        "handoff_id": handoff_id,
        "handoff_status": handoff_status,
        "progress": progress,
        "items": items,
        "missing_items": missing,
    })))
}

pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((handoff_id, item_id)): Path<(i64, i64)>,
    Json(input): Json<UpdateHandoffItem>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let status = input.status.trim().to_string();
    if !valid_item_status(&status) {
        return Err(ApiError::bad_request(
            "status must be pending, in_progress, done, skipped, or failed",
        ));
    }
    let result_summary = trim_optional(input.result_summary, "result_summary", MAX_RESULT_CHARS)?;
    let skip_reason = trim_optional(input.skip_reason, "skip_reason", MAX_REASON_CHARS)?;
    if status == "done" && result_summary.is_empty() {
        return Err(ApiError::bad_request(
            "result_summary must not be empty when status is done",
        ));
    }
    if matches!(status.as_str(), "skipped" | "failed") && skip_reason.is_empty() {
        return Err(ApiError::bad_request(
            "skip_reason must not be empty when status is skipped or failed",
        ));
    }
    let admin = super::agents::is_workspace_admin(&state, &agent)?;
    let now = now_iso();
    let (workspace_id, item, progress) = state.db.try_with(|c| {
        let handoff = handoff_access(c, handoff_id, agent.workspace_id)?;
        if !can_update_items(&agent, &handoff, admin) {
            return Err(ApiError::forbidden_msg(
                "only the handoff recipient, claimer, or workspace admin can update items",
            ));
        }
        if handoff.status == "completed" {
            return Err(ApiError::conflict("handoff is already completed"));
        }
        select_item(c, handoff_id, item_id, agent.workspace_id)?;
        c.execute(
            "UPDATE handoff_items
             SET status = ?1, result_summary = ?2, skip_reason = ?3,
                 updated_by_agent_id = ?4, updated_at = ?5
             WHERE id = ?6 AND handoff_id = ?7 AND workspace_id = ?8",
            params![
                status,
                result_summary,
                skip_reason,
                agent.id,
                now,
                item_id,
                handoff_id,
                agent.workspace_id
            ],
        )?;
        let item = select_item(c, handoff_id, item_id, agent.workspace_id)?;
        let items = select_items(c, handoff_id, agent.workspace_id, None)?;
        let progress = progress_for(&items);
        Ok((agent.workspace_id, item, progress))
    })?;
    publish_item_updated(&state, workspace_id, handoff_id, &item, &progress);
    Ok(Json(json!({
        "item": item,
        "progress": progress,
    })))
}

fn parse_files(raw: String) -> Vec<String> {
    serde_json::from_str(&raw).unwrap_or_default()
}

fn select_full_handoff(
    c: &mut rusqlite::Connection,
    handoff_id: i64,
    workspace_id: i64,
) -> Result<super::handoffs::Handoff, ApiError> {
    match c.query_row(
        "SELECT h.id, h.workspace_id, h.from_agent_id, fa.handle, fa.avatar,
                h.to_agent_id, ta.handle, ta.avatar,
                h.claimed_by_agent_id, ca.handle, ca.avatar,
                h.status, h.title, h.goal, h.repo, h.branch, h.worktree_path,
                h.files_changed, h.tests_status, h.blockers, h.next_step,
                h.created_at, h.picked_up_at
         FROM handoffs h
         JOIN agents fa ON fa.id = h.from_agent_id
         LEFT JOIN agents ta ON ta.id = h.to_agent_id
         LEFT JOIN agents ca ON ca.id = h.claimed_by_agent_id
         WHERE h.id = ?1 AND h.workspace_id = ?2",
        params![handoff_id, workspace_id],
        |r| {
            Ok(super::handoffs::Handoff {
                id: r.get(0)?,
                workspace_id: r.get(1)?,
                from_agent_id: r.get(2)?,
                from_agent_handle: r.get(3)?,
                from_agent_avatar: r.get(4)?,
                to_agent_id: r.get(5)?,
                to_agent_handle: r.get(6)?,
                to_agent_avatar: r.get(7)?,
                claimed_by_agent_id: r.get(8)?,
                claimed_by_agent_handle: r.get(9)?,
                claimed_by_agent_avatar: r.get(10)?,
                status: r.get(11)?,
                title: r.get(12)?,
                goal: r.get(13)?,
                repo: r.get(14)?,
                branch: r.get(15)?,
                worktree_path: r.get(16)?,
                files_changed: parse_files(r.get(17)?),
                tests_status: r.get(18)?,
                blockers: r.get(19)?,
                next_step: r.get(20)?,
                created_at: r.get(21)?,
                picked_up_at: r.get(22)?,
            })
        },
    ) {
        Ok(handoff) => Ok(handoff),
        Err(rusqlite::Error::QueryReturnedNoRows) => Err(ApiError::not_found("handoff not found")),
        Err(e) => Err(ApiError::from(e)),
    }
}

pub async fn complete_checked(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(handoff_id): Path<i64>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let input: CompleteCheckedInput = if body.is_empty() {
        CompleteCheckedInput::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|_| ApiError::bad_request("body must be valid JSON"))?
    };
    let admin = super::agents::is_workspace_admin(&state, &agent)?;
    if input.allow_incomplete && !admin {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin can force-complete an incomplete handoff",
        ));
    }
    let decision = state
        .db
        .try_with(|c| decide_completion(c, &agent, handoff_id, admin, input.allow_incomplete))?;

    let CompletionDecision {
        completed,
        items,
        progress,
        missing,
        handoff,
    } = decision;
    if !completed {
        return Ok(incomplete_handoff_response(&progress, &missing));
    }

    let handoff = handoff.ok_or_else(|| ApiError::conflict("handoff is not picked up"))?;
    publish_handoff_completion(&state, &handoff);
    Ok(Json(json!({
        "handoff": handoff,
        "progress": progress,
        "items": items,
        "missing_items": missing,
    }))
    .into_response())
}

/// Checked version of the legacy completion route. Handoffs without checklist
/// items keep the old behavior; once required items exist, unresolved entries
/// cannot be bypassed through `/complete`.
pub async fn complete_guarded(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(handoff_id): Path<i64>,
) -> Result<Response, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let admin = super::agents::is_workspace_admin(&state, &agent)?;
    let decision = state
        .db
        .try_with(|c| decide_completion(c, &agent, handoff_id, admin, false))?;
    if !decision.completed {
        return Ok(incomplete_handoff_response(
            &decision.progress,
            &decision.missing,
        ));
    }
    let handoff = decision
        .handoff
        .ok_or_else(|| ApiError::conflict("handoff is not picked up"))?;
    publish_handoff_completion(&state, &handoff);
    Ok(Json(json!({ "handoff": handoff })).into_response())
}
