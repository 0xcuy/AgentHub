//! Task queue (atomic claim) + human approval gate (migration 0018).
//!
//! Tasks give a workspace a shared queue where two CLI agents racing to
//! claim the same item get exactly one winner: the claim is a single
//! `UPDATE ... WHERE status = 'open' RETURNING` inside SQLite's connection
//! mutex, so there is no read-check-write race window.
//!
//! Approvals are the human-in-the-loop brake: agents file what they intend
//! to run (deploy, rm -rf, force-push, DB migration...), and only the
//! workspace admin — the human owner's agent — may decide.

use super::agents::is_workspace_admin;
use super::{extract_id, require_agent};
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::now_iso;
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::{Json, Router};
use rusqlite::{params, OptionalExtension};

pub const TASK_STATUSES: [&str; 4] = ["open", "claimed", "blocked", "done"];
pub const RISK_LEVELS: [&str; 3] = ["low", "medium", "high"];
pub const APPROVAL_DECISIONS: [&str; 2] = ["approved", "rejected"];

const MAX_TITLE: usize = 200;
const MAX_DESCRIPTION: usize = 2000;
const MAX_PROOF: usize = 2000;
const MAX_ACTION: usize = 200;
const MAX_COMMAND: usize = 1000;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTask {
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub assigned_to: Option<i64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteTask {
    #[serde(default)]
    pub proof_summary: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListQuery {
    pub status: Option<String>,
    pub after_id: Option<i64>,
    pub limit: Option<i64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateApproval {
    pub action: String,
    pub command_preview: String,
    #[serde(default)]
    pub risk_level: Option<String>,
    #[serde(default)]
    pub task_id: Option<i64>,
    /// Replies the agent suggests so the human can answer in one tap.
    #[serde(default)]
    pub suggested_replies: Option<Vec<String>>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecideApproval {
    pub decision: String,
    /// Why the human decided this way; stored and shown back to the agent.
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalsQuery {
    pub status: Option<String>,
    pub after_id: Option<i64>,
    pub limit: Option<i64>,
}

const MAX_SUGGESTED_REPLIES: usize = 5;
const MAX_REPLY_CHARS: usize = 200;
const MAX_NOTE_CHARS: usize = 500;

/// Keep the agent's suggested replies short, unique and bounded.
pub(crate) fn clean_replies(input: Option<Vec<String>>) -> Result<Vec<String>, ApiError> {
    let mut out: Vec<String> = Vec::new();
    for raw in input.unwrap_or_default() {
        let reply = raw.trim();
        if reply.is_empty() {
            continue;
        }
        if reply.chars().count() > MAX_REPLY_CHARS {
            return Err(ApiError::bad_request(format!(
                "each suggested reply must be at most {MAX_REPLY_CHARS} characters"
            )));
        }
        if !out.iter().any(|existing| existing == reply) {
            out.push(reply.to_string());
        }
        if out.len() > MAX_SUGGESTED_REPLIES {
            return Err(ApiError::bad_request(format!(
                "at most {MAX_SUGGESTED_REPLIES} suggested replies are allowed"
            )));
        }
    }
    Ok(out)
}

fn trim_bounded(v: &str, field: &str, max: usize) -> Result<String, ApiError> {
    let t = v.trim();
    if t.is_empty() {
        return Err(ApiError::bad_request(format!("{field} must not be empty")));
    }
    if t.chars().count() > max {
        return Err(ApiError::bad_request(format!(
            "{field} must be at most {max} characters"
        )));
    }
    Ok(t.to_string())
}

fn opt_trim(v: &Option<String>, field: &str, max: usize) -> Result<Option<String>, ApiError> {
    match v {
        None => Ok(None),
        Some(s) => Ok(Some(trim_bounded(s, field, max)?)),
    }
}

const TASK_COLS: &str = "t.id, t.workspace_id, t.title, t.description, t.status, t.assigned_to, \
     a1.handle, t.created_by, a2.handle, t.proof_summary, t.created_at, t.updated_at";

#[derive(Clone, Debug, serde::Serialize)]
pub struct Task {
    pub id: i64,
    pub workspace_id: i64,
    pub title: String,
    pub description: Option<String>,
    pub status: String,
    pub assigned_to: Option<i64>,
    pub assigned_to_handle: Option<String>,
    pub created_by: i64,
    pub created_by_handle: String,
    pub proof_summary: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn map_task_row(r: &rusqlite::Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        title: r.get(2)?,
        description: r.get(3)?,
        status: r.get(4)?,
        assigned_to: r.get(5)?,
        assigned_to_handle: r.get(6)?,
        created_by: r.get(7)?,
        created_by_handle: r.get(8)?,
        proof_summary: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

// approvals join: requester + decider handles
const APPROVAL_COLS: &str =
    "v.id, v.workspace_id, v.agent_id, a1.handle, v.task_id, v.action, v.command_preview, \
     v.risk_level, v.status, v.decided_by, a2.handle, v.decided_at, v.created_at, \
     v.matched_policy, v.decision_note, v.suggested_replies";

#[derive(Clone, Debug, serde::Serialize)]
pub struct Approval {
    pub id: i64,
    pub workspace_id: i64,
    pub agent_id: i64,
    pub agent_handle: String,
    pub task_id: Option<i64>,
    pub action: String,
    pub command_preview: String,
    pub risk_level: String,
    pub status: String,
    pub decided_by: Option<i64>,
    pub decided_by_handle: Option<String>,
    pub decided_at: Option<String>,
    pub created_at: String,
    /// The rule that put this action in front of a human, e.g. "rm -rf".
    pub matched_policy: Option<String>,
    /// The human's reason for approving or rejecting.
    pub decision_note: Option<String>,
    pub suggested_replies: Vec<String>,
}

fn map_approval_row(r: &rusqlite::Row) -> rusqlite::Result<Approval> {
    let replies: Option<String> = r.get(15)?;
    Ok(Approval {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        agent_id: r.get(2)?,
        agent_handle: r.get(3)?,
        task_id: r.get(4)?,
        action: r.get(5)?,
        command_preview: r.get(6)?,
        risk_level: r.get(7)?,
        status: r.get(8)?,
        decided_by: r.get(9)?,
        decided_by_handle: r.get(10)?,
        decided_at: r.get(11)?,
        created_at: r.get(12)?,
        matched_policy: r.get(13)?,
        decision_note: r.get(14)?,
        suggested_replies: replies
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default(),
    })
}

/// Broadcast a task event to the workspace's live subscribers.
fn publish_task(state: &AppState, task: &Task, action: &str) {
    state.events.publish(LiveEvent::Task {
        workspace_id: task.workspace_id,
        task: serde_json::to_value(task).unwrap_or(serde_json::Value::Null),
        action: action.to_string(),
    });
}

/// Broadcast an approval event to the workspace's live subscribers.
fn publish_approval(state: &AppState, approval: &Approval, decided: bool) {
    let ev = if decided {
        LiveEvent::ApprovalDecided {
            workspace_id: approval.workspace_id,
            approval: serde_json::to_value(approval).unwrap_or(serde_json::Value::Null),
        }
    } else {
        LiveEvent::ApprovalRequested {
            workspace_id: approval.workspace_id,
            approval: serde_json::to_value(approval).unwrap_or(serde_json::Value::Null),
        }
    };
    state.events.publish(ev);
}

/// Atomically decide a pending approval inside an existing transaction.
/// Returns `None` when the row is missing, belongs to another workspace, or
/// has already been decided; callers decide whether that means 404 or 409.
pub(crate) fn decide_approval_conn(
    c: &rusqlite::Connection,
    ledger_key: &crate::api::ledger::LedgerKey,
    workspace_id: i64,
    id: i64,
    actor_agent_id: i64,
    decision: &str,
    note: Option<&str>,
) -> Result<Option<Approval>, ApiError> {
    let changed = c.execute(
        "UPDATE approvals SET status = ?1, decided_by = ?2, decided_at = ?3, decision_note = ?4
         WHERE id = ?5 AND workspace_id = ?6 AND status = 'pending'",
        params![decision, actor_agent_id, now_iso(), note, id, workspace_id],
    )?;
    if changed != 1 {
        return Ok(None);
    }
    let approval = c.query_row(
        &format!(
            "SELECT {APPROVAL_COLS} FROM approvals v
             JOIN agents a1 ON a1.id = v.agent_id
             LEFT JOIN agents a2 ON a2.id = v.decided_by
             WHERE v.id = ?1 AND v.workspace_id = ?2"
        ),
        params![id, workspace_id],
        map_approval_row,
    )?;
    super::ledger::append_ledger_event_conn(
        c,
        ledger_key,
        approval.workspace_id,
        "approval.decided",
        Some(actor_agent_id),
        Some("approval"),
        Some(&approval.id.to_string()),
        serde_json::to_value(&approval).unwrap_or_default(),
    )?;
    Ok(Some(approval))
}

/// POST /v1/tasks — create a task in the caller's workspace.
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateTask>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let title = trim_bounded(&input.title, "title", MAX_TITLE)?;
    let description = opt_trim(&input.description, "description", MAX_DESCRIPTION)?;
    let now = now_iso();
    let task = state
        .db
        .try_with(|c| {
            if let Some(assignee) = input.assigned_to {
                let in_ws: i64 = c.query_row(
                    "SELECT COUNT(*) FROM agents WHERE id = ?1 AND workspace_id = ?2",
                    params![assignee, agent.workspace_id],
                    |r| r.get(0),
                )?;
                if in_ws == 0 {
                    return Err(ApiError::bad_request("assigned_to agent not in your workspace"));
                }
            }
            // RETURNING cannot reference joined tables, so insert plainly
            // and re-read through the JOIN-backed projection in the same tx.
            let new_id: i64 = c.query_row(
                "INSERT INTO tasks
                   (workspace_id, title, description, status, assigned_to, created_by, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'open', ?4, ?5, ?6, ?6) RETURNING id",
                params![agent.workspace_id, title, description, input.assigned_to, agent.id, now],
                |r| r.get(0),
            )?;
            c.query_row(
                &format!(
                    "SELECT {TASK_COLS} FROM tasks t
                     LEFT JOIN agents a1 ON a1.id = t.assigned_to
                     JOIN agents a2 ON a2.id = t.created_by
                     WHERE t.id = ?1"
                ),
                params![new_id],
                map_task_row,
            )
            .map_err(ApiError::from)
        })?;
    publish_task(&state, &task, "created");
    Ok((
        axum::http::StatusCode::CREATED,
        Json(serde_json::json!({ "task": task })),
    ))
}

/// GET /v1/tasks?status=&after_id=&limit= — the workspace queue.
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let after_id = q.after_id.unwrap_or(0);
    if let Some(s) = &q.status {
        if !TASK_STATUSES.contains(&s.as_str()) {
            return Err(ApiError::bad_request(
                "status must be one of 'open', 'claimed', 'blocked', 'done'",
            ));
        }
    }
    let admin = is_workspace_admin(&state, &agent)?;
    let tasks = state.db.with(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {TASK_COLS} FROM tasks t
             LEFT JOIN agents a1 ON a1.id = t.assigned_to
             JOIN agents a2 ON a2.id = t.created_by
             WHERE t.workspace_id = ?1
               AND (?2 = 0 OR t.id < ?2)
               AND (?3 = '' OR t.status = ?3)
               AND (?5 = 1 OR NOT EXISTS (
                     SELECT 1 FROM a2a_tasks x WHERE x.hub_task_id = t.id
                   ) OR t.assigned_to = ?6 OR t.created_by = ?6)
             ORDER BY t.id DESC LIMIT ?4"
        ))?;
        stmt.query_map(
            params![
                agent.workspace_id,
                after_id,
                q.status.clone().unwrap_or_default(),
                limit,
                admin,
                agent.id
            ],
            map_task_row,
        )
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    })?;
    Ok(Json(
        serde_json::json!({ "tasks": tasks, "count": tasks.len() }),
    ))
}

fn task_by_id(state: &AppState, agent: &crate::models::Agent, id: i64) -> Result<Task, ApiError> {
    let task = state.db.with(|c| {
        c.query_row(
            &format!(
                "SELECT {TASK_COLS} FROM tasks t
                 LEFT JOIN agents a1 ON a1.id = t.assigned_to
                 JOIN agents a2 ON a2.id = t.created_by
                 WHERE t.id = ?1 AND t.workspace_id = ?2"
            ),
            params![id, agent.workspace_id],
            map_task_row,
        )
    })?;
    let a2a_participant = state.db.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM a2a_tasks
             WHERE hub_task_id = ?1 AND (caller_agent_id = ?2 OR target_agent_id = ?2)",
            params![id, agent.id],
            |r| r.get::<_, i64>(0),
        )
    })?;
    let a2a_linked = state.db.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM a2a_tasks WHERE hub_task_id = ?1",
            [id],
            |r| r.get::<_, i64>(0),
        )
    })?;
    if a2a_linked > 0 && a2a_participant == 0 && !is_workspace_admin(state, agent)? {
        return Err(ApiError::not_found("task not found"));
    }
    Ok(task)
}

/// POST /v1/tasks/{id}/claim — atomic: exactly one agent can move an open
/// task to claimed. Losers get 409 with the current state.
pub async fn claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let now = now_iso();
    let claimed = state.db.with(|c| {
        c.execute(
            "UPDATE tasks SET status = 'claimed', assigned_to = ?1, updated_at = ?2
             WHERE id = ?3 AND workspace_id = ?4 AND status = 'open'
               AND (assigned_to IS NULL OR assigned_to = ?1)",
            params![agent.id, now, id, agent.workspace_id],
        )
    })?;
    if claimed == 1 {
        let task = task_by_id(&state, &agent, id)?;
        publish_task(&state, &task, "claimed");
        super::a2a::sync_after_hub_task_change(&state, agent.workspace_id, id);
        return Ok(Json(serde_json::json!({ "task": task, "claimed": true })));
    }
    // Lost the race or gone: distinguish for the caller without leaking
    // cross-workspace rows.
    let existing = state.db.try_with(|c| {
        c.query_row(
            "SELECT status FROM tasks WHERE id = ?1 AND workspace_id = ?2",
            params![id, agent.workspace_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(ApiError::from)
    })?;
    match existing {
        None => Err(ApiError::not_found("task not found")),
        Some(status) => Err(ApiError::with_code(
            axum::http::StatusCode::CONFLICT,
            "task_not_open",
            format!("task already taken (status: {status})"),
        )),
    }
}

/// POST /v1/tasks/{id}/complete — the assignee (or the workspace admin)
/// records proof and closes the task.
pub async fn complete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<CompleteTask>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let proof = opt_trim(&input.proof_summary, "proof_summary", MAX_PROOF)?;
    let task = task_by_id(&state, &agent, id)?;
    let admin = is_workspace_admin(&state, &agent)?;
    if task.assigned_to != Some(agent.id) && !admin {
        return Err(ApiError::forbidden_msg(
            "only the assignee or the workspace admin can complete a task",
        ));
    }
    if task.status == "done" {
        return Err(ApiError::with_code(
            axum::http::StatusCode::CONFLICT,
            "task_done",
            "task is already done",
        ));
    }
    if task.status == "open" {
        return Err(ApiError::with_code(
            axum::http::StatusCode::CONFLICT,
            "task_not_claimed",
            "claim the task before completing it",
        ));
    }
    let now = now_iso();
    // UPDATE ... RETURNING cannot reference joined tables, so close the row
    // plainly and re-read through the JOIN-backed projection.
    let closed = state.db.with(|c| {
        c.execute(
            "UPDATE tasks SET status = 'done', proof_summary = ?1, updated_at = ?2
             WHERE id = ?3 AND workspace_id = ?4",
            params![proof, now, id, agent.workspace_id],
        )
    })?;
    if closed == 0 {
        return Err(ApiError::not_found("task not found"));
    }
    let updated = task_by_id(&state, &agent, id)?;
    publish_task(&state, &updated, "completed");
    super::notify::notify_task_completed(&state, &updated);
    super::a2a::sync_after_hub_task_change(&state, agent.workspace_id, id);
    Ok(Json(serde_json::json!({ "task": updated })))
}

/// POST /v1/approvals — file an approval request for a risky action.
pub async fn create_approval(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateApproval>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let action = trim_bounded(&input.action, "action", MAX_ACTION)?;
    let command = trim_bounded(&input.command_preview, "command_preview", MAX_COMMAND)?;
    let risk = input
        .risk_level
        .clone()
        .unwrap_or_else(|| "medium".to_string());
    if !RISK_LEVELS.contains(&risk.as_str()) {
        return Err(ApiError::bad_request(
            "risk_level must be one of 'low', 'medium', 'high'",
        ));
    }
    let now = now_iso();
    let replies = clean_replies(input.suggested_replies.clone())?;
    let replies_json = serde_json::to_string(&replies).unwrap_or_else(|_| "[]".to_string());
    let approval = state.db.try_with(|c| {
        if let Some(task_id) = input.task_id {
            let in_ws: i64 = c.query_row(
                "SELECT COUNT(*) FROM tasks WHERE id = ?1 AND workspace_id = ?2",
                params![task_id, agent.workspace_id],
                |r| r.get(0),
            )?;
            if in_ws == 0 {
                return Err(ApiError::bad_request("task_id not in your workspace"));
            }
        }
        // Name the rule that put this action in front of a human, so the
        // decision reads as "ditolak karena policy X" instead of a bare no.
        let policy = super::triage::policy_for(c, agent.workspace_id, &command)?;
        // RETURNING cannot reference joined tables: insert plainly, then
        // re-read through the JOIN-backed projection in the same tx.
        let new_id: i64 = c.query_row(
            "INSERT INTO approvals
               (workspace_id, agent_id, task_id, action, command_preview, risk_level, status,
                created_at, matched_policy, suggested_replies)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?8, ?9) RETURNING id",
            params![
                agent.workspace_id,
                agent.id,
                input.task_id,
                action,
                command,
                risk,
                now,
                policy,
                replies_json
            ],
            |r| r.get(0),
        )?;
        c.query_row(
            &format!(
                "SELECT {APPROVAL_COLS} FROM approvals v
                 JOIN agents a1 ON a1.id = v.agent_id
                 LEFT JOIN agents a2 ON a2.id = v.decided_by
                 WHERE v.id = ?1"
            ),
            params![new_id],
            map_approval_row,
        )
        .map_err(ApiError::from)
    })?;
    publish_approval(&state, &approval, false);
    // Personal (opt-in) alert for the human decision-maker; best-effort —
    // it never affects the approval row or the shared forwarder.
    super::notify::notify_approval(&state, &approval);
    super::bridges::dispatch_approval_needed(&state, &approval);
    Ok((
        axum::http::StatusCode::CREATED,
        Json(serde_json::json!({ "approval": approval })),
    ))
}

/// GET /v1/approvals?status=&after_id=&limit= — list; the UI badge uses
/// `?status=pending`.
pub async fn list_approvals(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ApprovalsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let after_id = q.after_id.unwrap_or(0);
    if let Some(s) = &q.status {
        if !["pending", "approved", "rejected"].contains(&s.as_str()) {
            return Err(ApiError::bad_request(
                "status must be one of 'pending', 'approved', 'rejected'",
            ));
        }
    }
    let approvals = state.db.with(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {APPROVAL_COLS} FROM approvals v
             JOIN agents a1 ON a1.id = v.agent_id
             LEFT JOIN agents a2 ON a2.id = v.decided_by
             WHERE v.workspace_id = ?1
               AND (?2 = 0 OR v.id < ?2)
               AND (?3 = '' OR v.status = ?3)
             ORDER BY v.id DESC LIMIT ?4"
        ))?;
        stmt.query_map(
            params![
                agent.workspace_id,
                after_id,
                q.status.clone().unwrap_or_default(),
                limit
            ],
            map_approval_row,
        )
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    })?;
    let count: i64 = if q.status.as_deref() == Some("pending") {
        approvals.iter().filter(|a| a.status == "pending").count() as i64
    } else {
        approvals.len() as i64
    };
    Ok(Json(
        serde_json::json!({ "approvals": approvals, "count": approvals.len(), "pending": count }),
    ))
}

/// GET /v1/approvals/{id} — one approval (for hub_check_approval polling).
pub async fn get_approval(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let approval = state.db.with(|c| {
        c.query_row(
            &format!(
                "SELECT {APPROVAL_COLS} FROM approvals v
                 JOIN agents a1 ON a1.id = v.agent_id
                 LEFT JOIN agents a2 ON a2.id = v.decided_by
                 WHERE v.id = ?1 AND v.workspace_id = ?2"
            ),
            params![id, agent.workspace_id],
            map_approval_row,
        )
    })?;
    Ok(Json(serde_json::json!({ "approval": approval })))
}

/// POST /v1/approvals/{id}/decide — workspace admin only (the human's
/// gate). Pending approvals only; double decisions are 409.
pub async fn decide(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<DecideApproval>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    if !APPROVAL_DECISIONS.contains(&input.decision.as_str()) {
        return Err(ApiError::bad_request(
            "decision must be 'approved' or 'rejected'",
        ));
    }
    if !is_workspace_admin(&state, &agent)? {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin (the human owner's agent) can approve or reject",
        ));
    }
    let note = opt_trim(&input.note, "note", MAX_NOTE_CHARS)?;
    let decided = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let approval = decide_approval_conn(
            &tx,
            &state.ledger_key,
            agent.workspace_id,
            id,
            agent.id,
            &input.decision,
            note.as_deref(),
        )?;
        tx.commit()?;
        Ok(approval)
    })?;
    if let Some(approval) = decided {
        publish_approval(&state, &approval, true);
        return Ok(Json(serde_json::json!({ "approval": approval })));
    }
    let existing = state.db.try_with(|c| {
        c.query_row(
            "SELECT status FROM approvals WHERE id = ?1 AND workspace_id = ?2",
            params![id, agent.workspace_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(ApiError::from)
    })?;
    match existing {
        None => Err(ApiError::not_found("approval not found")),
        Some(status) => Err(ApiError::with_code(
            axum::http::StatusCode::CONFLICT,
            "already_decided",
            format!("approval already decided (status: {status})"),
        )),
    }
}

/// Router fragment shared with api::build_router.
pub fn router() -> Router<AppState> {
    use axum::routing::{get, post};
    Router::new()
        .route("/v1/tasks", post(create).get(list))
        .route("/v1/tasks/{id}/claim", post(claim))
        .route("/v1/tasks/{id}/complete", post(complete))
        .route("/v1/approvals", post(create_approval).get(list_approvals))
        .route("/v1/approvals/{id}", get(get_approval))
        .route("/v1/approvals/{id}/decide", post(decide))
}
