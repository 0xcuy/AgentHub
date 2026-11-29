//! Frozen context handoff packets. A handoff is shared inside exactly one
//! workspace; directed packets name a target agent, while open packets can be
//! claimed by any workspace member. Claiming uses a conditional SQLite UPDATE
//! so two simultaneous pickups cannot both win.

use super::require_agent;
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::now_iso;
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;

const MAX_TITLE_CHARS: usize = 200;
const MAX_GOAL_CHARS: usize = 8_000;
const MAX_SHORT_CHARS: usize = 500;
const MAX_LONG_CHARS: usize = 8_000;
const MAX_FILES: usize = 200;
const MAX_FILE_CHARS: usize = 500;

#[derive(Clone, Debug, Serialize)]
pub struct Handoff {
    pub id: i64,
    pub workspace_id: i64,
    pub from_agent_id: i64,
    pub from_agent_handle: String,
    pub from_agent_avatar: String,
    pub to_agent_id: Option<i64>,
    pub to_agent_handle: Option<String>,
    pub to_agent_avatar: Option<String>,
    pub claimed_by_agent_id: Option<i64>,
    pub claimed_by_agent_handle: Option<String>,
    pub claimed_by_agent_avatar: Option<String>,
    pub status: String,
    pub title: String,
    pub goal: String,
    pub repo: String,
    pub branch: String,
    pub worktree_path: String,
    pub files_changed: Vec<String>,
    pub tests_status: String,
    pub blockers: String,
    pub next_step: String,
    pub created_at: String,
    pub picked_up_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateHandoff {
    pub title: String,
    pub goal: String,
    #[serde(default)]
    pub to_agent_id: Option<i64>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub worktree_path: Option<String>,
    #[serde(default)]
    pub files_changed: Vec<String>,
    #[serde(default)]
    pub tests_status: Option<String>,
    #[serde(default)]
    pub blockers: Option<String>,
    #[serde(default)]
    pub next_step: Option<String>,
}

#[derive(Deserialize)]
pub struct HandoffsQuery {
    pub status: Option<String>,
    pub limit: Option<i64>,
}

fn parse_files(raw: String) -> Vec<String> {
    serde_json::from_str(&raw).unwrap_or_default()
}

fn map_handoff_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Handoff> {
    Ok(Handoff {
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
}

const HANDOFF_SELECT: &str = "
SELECT h.id, h.workspace_id, h.from_agent_id, fa.handle, fa.avatar,
       h.to_agent_id, ta.handle, ta.avatar,
       h.claimed_by_agent_id, ca.handle, ca.avatar,
       h.status, h.title, h.goal, h.repo, h.branch, h.worktree_path,
       h.files_changed, h.tests_status, h.blockers, h.next_step,
       h.created_at, h.picked_up_at
FROM handoffs h
JOIN agents fa ON fa.id = h.from_agent_id
LEFT JOIN agents ta ON ta.id = h.to_agent_id
LEFT JOIN agents ca ON ca.id = h.claimed_by_agent_id";

fn select_handoff(
    c: &mut rusqlite::Connection,
    id: i64,
    workspace_id: i64,
) -> Result<Handoff, ApiError> {
    match c.query_row(
        &format!("{HANDOFF_SELECT} WHERE h.id = ?1 AND h.workspace_id = ?2"),
        params![id, workspace_id],
        map_handoff_row,
    ) {
        Ok(h) => Ok(h),
        Err(rusqlite::Error::QueryReturnedNoRows) => Err(ApiError::not_found("handoff not found")),
        Err(e) => Err(ApiError::from(e)),
    }
}

fn required_text(value: &str, field: &str, max_chars: usize) -> Result<String, ApiError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request(format!("{field} must not be empty")));
    }
    if trimmed.chars().count() > max_chars {
        return Err(ApiError::bad_request(format!("{field} is too long")));
    }
    Ok(trimmed.to_string())
}

fn optional_text(value: Option<String>, field: &str, max_chars: usize) -> Result<String, ApiError> {
    let Some(value) = value else {
        return Ok(String::new());
    };
    let trimmed = value.trim();
    if trimmed.chars().count() > max_chars {
        return Err(ApiError::bad_request(format!("{field} is too long")));
    }
    Ok(trimmed.to_string())
}

fn clean_files(files: Vec<String>) -> Result<Vec<String>, ApiError> {
    if files.len() > MAX_FILES {
        return Err(ApiError::bad_request("files_changed has too many entries"));
    }
    files
        .into_iter()
        .map(|f| {
            let trimmed = f.trim().to_string();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request(
                    "files_changed entries must not be empty",
                ));
            }
            if trimmed.chars().count() > MAX_FILE_CHARS {
                return Err(ApiError::bad_request("files_changed entry is too long"));
            }
            Ok(trimmed)
        })
        .collect()
}

fn valid_status(status: &str) -> bool {
    matches!(status, "open" | "picked_up" | "completed")
}

fn publish_handoff(state: &AppState, handoff: &Handoff) {
    if let Ok(value) = serde_json::to_value(handoff) {
        state.events.publish(LiveEvent::Handoff {
            workspace_id: handoff.workspace_id,
            handoff: value,
        });
    }
}

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateHandoff>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let title = required_text(&input.title, "title", MAX_TITLE_CHARS)?;
    let goal = required_text(&input.goal, "goal", MAX_GOAL_CHARS)?;
    let repo = optional_text(input.repo, "repo", MAX_SHORT_CHARS)?;
    let branch = optional_text(input.branch, "branch", MAX_SHORT_CHARS)?;
    let worktree_path = optional_text(input.worktree_path, "worktree_path", MAX_SHORT_CHARS)?;
    let tests_status = optional_text(input.tests_status, "tests_status", MAX_LONG_CHARS)?;
    let blockers = optional_text(input.blockers, "blockers", MAX_LONG_CHARS)?;
    let next_step = optional_text(input.next_step, "next_step", MAX_LONG_CHARS)?;
    let files_changed = clean_files(input.files_changed)?;
    if let Some(target) = input.to_agent_id {
        if target <= 0 {
            return Err(ApiError::bad_request(
                "to_agent_id must be a positive integer",
            ));
        }
    }
    let files_json = serde_json::to_string(&files_changed)
        .map_err(|_| ApiError::bad_request("files_changed must be valid JSON"))?;
    let now = now_iso();
    let handoff = state.db.try_with(|c| {
        if let Some(target) = input.to_agent_id {
            let exists: i64 = c.query_row(
                "SELECT COUNT(*) FROM agents WHERE id = ?1 AND workspace_id = ?2",
                params![target, agent.workspace_id],
                |r| r.get(0),
            )?;
            if exists == 0 {
                return Err(ApiError::bad_request(
                    "to_agent_id is not in this workspace",
                ));
            }
        }
        c.execute(
            "INSERT INTO handoffs (
               workspace_id, from_agent_id, to_agent_id, status, title, goal,
               repo, branch, worktree_path, files_changed, tests_status,
               blockers, next_step, created_at
             ) VALUES (?1, ?2, ?3, 'open', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                agent.workspace_id,
                agent.id,
                input.to_agent_id,
                title,
                goal,
                repo,
                branch,
                worktree_path,
                files_json,
                tests_status,
                blockers,
                next_step,
                now
            ],
        )?;
        select_handoff(c, c.last_insert_rowid(), agent.workspace_id)
    })?;
    publish_handoff(&state, &handoff);
    Ok((StatusCode::CREATED, Json(json!({ "handoff": handoff }))))
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HandoffsQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if let Some(status) = q.status.as_deref() {
        if !valid_status(status) {
            return Err(ApiError::bad_request(
                "status must be open, picked_up, or completed",
            ));
        }
    }
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let handoffs = state.db.with(|c| {
        let sql = if q.status.is_some() {
            format!("{HANDOFF_SELECT} WHERE h.workspace_id = ?1 AND h.status = ?2 ORDER BY h.id DESC LIMIT ?3")
        } else {
            format!("{HANDOFF_SELECT} WHERE h.workspace_id = ?1 ORDER BY h.id DESC LIMIT ?2")
        };
        let mut stmt = c.prepare(&sql)?;
        let rows = if let Some(status) = q.status.as_deref() {
            stmt.query_map(params![agent.workspace_id, status, limit], map_handoff_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map(params![agent.workspace_id, limit], map_handoff_row)?
                .collect::<Result<Vec<_>, _>>()?
        };
        Ok(rows)
    })?;
    Ok(Json(json!({ "handoffs": handoffs })))
}

pub async fn get_one(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let handoff = state
        .db
        .try_with(|c| select_handoff(c, id, agent.workspace_id))?;
    Ok(Json(json!({ "handoff": handoff })))
}

pub async fn pickup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let now = now_iso();
    let handoff = state.db.try_with(|c| {
        let existing = select_handoff(c, id, agent.workspace_id)?;
        if existing.status != "open" {
            return Err(ApiError::conflict("handoff has already been picked up"));
        }
        if existing.to_agent_id.is_some() && existing.to_agent_id != Some(agent.id) {
            return Err(ApiError::forbidden_msg(
                "this handoff is directed to another agent",
            ));
        }
        // The status predicate is the atomic claim: even if two callers pass
        // the checks above, only the first UPDATE can affect the row.
        let changed = c.execute(
            "UPDATE handoffs
             SET status = 'picked_up', claimed_by_agent_id = ?1, picked_up_at = ?2
             WHERE id = ?3 AND workspace_id = ?4 AND status = 'open'",
            params![agent.id, now, id, agent.workspace_id],
        )?;
        if changed == 0 {
            return Err(ApiError::conflict("handoff has already been picked up"));
        }
        select_handoff(c, id, agent.workspace_id)
    })?;
    publish_handoff(&state, &handoff);
    Ok(Json(json!({ "handoff": handoff })))
}

pub async fn complete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let existing = state
        .db
        .try_with(|c| select_handoff(c, id, agent.workspace_id))?;
    let admin = super::agents::is_workspace_admin(&state, &agent)?;
    let allowed = existing.from_agent_id == agent.id
        || existing.claimed_by_agent_id == Some(agent.id)
        || admin;
    if !allowed {
        return Err(ApiError::forbidden_msg(
            "only the creator, claimer, or workspace admin can complete a handoff",
        ));
    }
    if existing.status == "open" {
        return Err(ApiError::conflict(
            "handoff must be picked up before it is completed",
        ));
    }
    if existing.status == "completed" {
        // Consistent with tasks (task_done), approvals (already_decided) and
        // triage (already decided): completing twice is a conflict, not an
        // idempotent success.
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "already_completed",
            "handoff is already completed",
        ));
    }
    let handoff = state.db.try_with(|c| {
        let changed = c.execute(
            "UPDATE handoffs SET status = 'completed'
             WHERE id = ?1 AND workspace_id = ?2 AND status = 'picked_up'",
            params![id, agent.workspace_id],
        )?;
        if changed == 0 {
            return Err(ApiError::conflict("handoff is not picked up"));
        }
        select_handoff(c, id, agent.workspace_id)
    })?;
    publish_handoff(&state, &handoff);
    Ok(Json(json!({ "handoff": handoff })))
}
