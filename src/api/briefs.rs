//! Task briefs and structured work traces.
//!
//! A brief aggregates the workspace-local context an agent needs before
//! picking up a task. Work traces are append-only structured notes attached
//! to either a task or a frozen handoff packet.

use super::{extract_id, require_agent};
use crate::error::ApiError;
use crate::models::MemoryQuery;
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::{Json, Router};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MAX_SUMMARY_CHARS: usize = 4_000;
const MAX_LIST_ITEMS: usize = 100;
const MAX_FILE_CHARS: usize = 500;
const MAX_TEXT_ITEM_CHARS: usize = 1_000;
const MAX_COMMAND_CHARS: usize = 1_000;
const MAX_NEXT_HYPOTHESIS_CHARS: usize = 2_000;

const TASK_COLS: &str = "t.id, t.workspace_id, t.title, t.description, t.status, t.assigned_to, \
     a1.handle, t.created_by, a2.handle, t.proof_summary, t.created_at, t.updated_at";

fn map_task_row(r: &rusqlite::Row) -> rusqlite::Result<super::tasks::Task> {
    Ok(super::tasks::Task {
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

fn select_task(
    c: &rusqlite::Connection,
    id: i64,
    workspace_id: i64,
) -> Result<super::tasks::Task, ApiError> {
    c.query_row(
        &format!(
            "SELECT {TASK_COLS} FROM tasks t
             LEFT JOIN agents a1 ON a1.id = t.assigned_to
             JOIN agents a2 ON a2.id = t.created_by
             WHERE t.id = ?1 AND t.workspace_id = ?2"
        ),
        params![id, workspace_id],
        map_task_row,
    )
    .optional()?
    .ok_or_else(|| ApiError::not_found("task not found"))
}

#[derive(Clone, Debug, Serialize)]
struct HandoffRef {
    id: i64,
    workspace_id: i64,
    title: String,
    status: String,
    repo: String,
    branch: String,
    from_agent_id: i64,
    from_agent_handle: String,
    to_agent_id: Option<i64>,
    claimed_by_agent_id: Option<i64>,
    created_at: String,
}

fn map_handoff_ref(r: &rusqlite::Row) -> rusqlite::Result<HandoffRef> {
    Ok(HandoffRef {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        title: r.get(2)?,
        status: r.get(3)?,
        repo: r.get(4)?,
        branch: r.get(5)?,
        from_agent_id: r.get(6)?,
        from_agent_handle: r.get(7)?,
        to_agent_id: r.get(8)?,
        claimed_by_agent_id: r.get(9)?,
        created_at: r.get(10)?,
    })
}

fn select_handoff(
    c: &rusqlite::Connection,
    id: i64,
    workspace_id: i64,
) -> Result<HandoffRef, ApiError> {
    c.query_row(
        "SELECT h.id, h.workspace_id, h.title, h.status, h.repo, h.branch,
                h.from_agent_id, a.handle, h.to_agent_id, h.claimed_by_agent_id, h.created_at
         FROM handoffs h JOIN agents a ON a.id = h.from_agent_id
         WHERE h.id = ?1 AND h.workspace_id = ?2",
        params![id, workspace_id],
        map_handoff_ref,
    )
    .optional()?
    .ok_or_else(|| ApiError::not_found("handoff not found"))
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TraceCommandInput {
    cmd: String,
    exit_code: i64,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateTrace {
    summary: String,
    #[serde(default)]
    files_read: Vec<String>,
    #[serde(default)]
    commands_run: Vec<TraceCommandInput>,
    #[serde(default)]
    decisions: Vec<String>,
    #[serde(default)]
    failed_attempts: Vec<String>,
    #[serde(default)]
    next_hypothesis: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
struct WorkTrace {
    id: i64,
    workspace_id: i64,
    agent_id: i64,
    agent_handle: String,
    task_id: Option<i64>,
    handoff_id: Option<i64>,
    summary: String,
    files_read: Value,
    commands_run: Value,
    decisions: Value,
    failed_attempts: Value,
    next_hypothesis: String,
    created_at: i64,
}

fn json_array(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| json!([]))
}

fn map_trace_row(r: &rusqlite::Row) -> rusqlite::Result<WorkTrace> {
    Ok(WorkTrace {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        agent_id: r.get(2)?,
        agent_handle: r.get(3)?,
        task_id: r.get(4)?,
        handoff_id: r.get(5)?,
        summary: r.get(6)?,
        files_read: json_array(&r.get::<_, String>(7)?),
        commands_run: json_array(&r.get::<_, String>(8)?),
        decisions: json_array(&r.get::<_, String>(9)?),
        failed_attempts: json_array(&r.get::<_, String>(10)?),
        next_hypothesis: r.get(11)?,
        created_at: r.get(12)?,
    })
}

const TRACE_COLS: &str =
    "t.id, t.workspace_id, t.agent_id, a.handle, t.task_id, t.handoff_id, t.summary, \
     t.files_read, t.commands_run, t.decisions, t.failed_attempts, t.next_hypothesis, t.created_at";

fn select_trace(
    c: &rusqlite::Connection,
    id: i64,
    workspace_id: i64,
) -> Result<WorkTrace, ApiError> {
    c.query_row(
        &format!(
            "SELECT {TRACE_COLS} FROM work_traces t
             JOIN agents a ON a.id = t.agent_id
             WHERE t.id = ?1 AND t.workspace_id = ?2"
        ),
        params![id, workspace_id],
        map_trace_row,
    )
    .optional()?
    .ok_or_else(|| ApiError::not_found("work trace not found"))
}

fn trim_required(value: &str, field: &str, max_chars: usize) -> Result<String, ApiError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request(format!("{field} must not be empty")));
    }
    if trimmed.chars().count() > max_chars {
        return Err(ApiError::bad_request(format!(
            "{field} must be at most {max_chars} characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn clean_string_list(
    items: Vec<String>,
    field: &str,
    max_items: usize,
    max_chars: usize,
) -> Result<Vec<String>, ApiError> {
    if items.len() > max_items {
        return Err(ApiError::bad_request(format!(
            "{field} must contain at most {max_items} items"
        )));
    }
    items
        .into_iter()
        .map(|item| {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request(format!(
                    "{field} entries must not be empty"
                )));
            }
            if trimmed.chars().count() > max_chars {
                return Err(ApiError::bad_request(format!(
                    "{field} entries must be at most {max_chars} characters"
                )));
            }
            Ok(trimmed.to_string())
        })
        .collect()
}

fn clean_commands(items: Vec<TraceCommandInput>) -> Result<Vec<Value>, ApiError> {
    if items.len() > MAX_LIST_ITEMS {
        return Err(ApiError::bad_request(format!(
            "commands_run must contain at most {MAX_LIST_ITEMS} items"
        )));
    }
    items
        .into_iter()
        .map(|item| {
            let cmd = trim_required(&item.cmd, "commands_run.cmd", MAX_COMMAND_CHARS)?;
            if !(-1_000_000..=1_000_000).contains(&item.exit_code) {
                return Err(ApiError::bad_request(
                    "commands_run.exit_code is out of range",
                ));
            }
            let note = match item.note {
                None => String::new(),
                Some(note) => {
                    let trimmed = note.trim();
                    if trimmed.chars().count() > MAX_TEXT_ITEM_CHARS {
                        return Err(ApiError::bad_request(format!(
                            "commands_run.note must be at most {MAX_TEXT_ITEM_CHARS} characters"
                        )));
                    }
                    trimmed.to_string()
                }
            };
            Ok(json!({ "cmd": cmd, "exit_code": item.exit_code, "note": note }))
        })
        .collect()
}

struct ValidTrace {
    summary: String,
    files_read: Vec<String>,
    commands_run: Vec<Value>,
    decisions: Vec<String>,
    failed_attempts: Vec<String>,
    next_hypothesis: String,
}

fn validate_trace(input: CreateTrace) -> Result<ValidTrace, ApiError> {
    Ok(ValidTrace {
        summary: trim_required(&input.summary, "summary", MAX_SUMMARY_CHARS)?,
        files_read: clean_string_list(
            input.files_read,
            "files_read",
            MAX_LIST_ITEMS,
            MAX_FILE_CHARS,
        )?,
        commands_run: clean_commands(input.commands_run)?,
        decisions: clean_string_list(
            input.decisions,
            "decisions",
            MAX_LIST_ITEMS,
            MAX_TEXT_ITEM_CHARS,
        )?,
        failed_attempts: clean_string_list(
            input.failed_attempts,
            "failed_attempts",
            MAX_LIST_ITEMS,
            MAX_TEXT_ITEM_CHARS,
        )?,
        next_hypothesis: match input.next_hypothesis {
            None => String::new(),
            Some(v) => {
                let trimmed = v.trim();
                if trimmed.chars().count() > MAX_NEXT_HYPOTHESIS_CHARS {
                    return Err(ApiError::bad_request(format!(
                        "next_hypothesis must be at most {MAX_NEXT_HYPOTHESIS_CHARS} characters"
                    )));
                }
                trimmed.to_string()
            }
        },
    })
}

fn insert_trace(
    c: &rusqlite::Connection,
    workspace_id: i64,
    agent_id: i64,
    task_id: Option<i64>,
    handoff_id: Option<i64>,
    input: ValidTrace,
) -> Result<WorkTrace, ApiError> {
    let files = serde_json::to_string(&input.files_read)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let commands = serde_json::to_string(&input.commands_run)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let decisions = serde_json::to_string(&input.decisions)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let failed = serde_json::to_string(&input.failed_attempts)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let now = chrono::Utc::now().timestamp();
    let id: i64 = c.query_row(
        "INSERT INTO work_traces
           (workspace_id, agent_id, task_id, handoff_id, summary, files_read, commands_run,
            decisions, failed_attempts, next_hypothesis, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) RETURNING id",
        params![
            workspace_id,
            agent_id,
            task_id,
            handoff_id,
            input.summary,
            files,
            commands,
            decisions,
            failed,
            input.next_hypothesis,
            now
        ],
        |r| r.get(0),
    )?;
    select_trace(c, id, workspace_id)
}

fn list_traces_for_task(
    c: &rusqlite::Connection,
    task_id: i64,
    workspace_id: i64,
) -> Result<Vec<WorkTrace>, ApiError> {
    let mut stmt = c.prepare(&format!(
        "SELECT {TRACE_COLS} FROM work_traces t
         JOIN agents a ON a.id = t.agent_id
         WHERE t.task_id = ?1 AND t.workspace_id = ?2
         ORDER BY t.id DESC LIMIT 100"
    ))?;
    let rows = stmt.query_map(params![task_id, workspace_id], map_trace_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn list_traces_for_handoff(
    c: &rusqlite::Connection,
    handoff_id: i64,
    workspace_id: i64,
) -> Result<Vec<WorkTrace>, ApiError> {
    let mut stmt = c.prepare(&format!(
        "SELECT {TRACE_COLS} FROM work_traces t
         JOIN agents a ON a.id = t.agent_id
         WHERE t.handoff_id = ?1 AND t.workspace_id = ?2
         ORDER BY t.id DESC LIMIT 100"
    ))?;
    let rows = stmt.query_map(params![handoff_id, workspace_id], map_trace_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Longest alphanumeric word of at least 4 characters from the task title
/// and description, or "" when the task carries no usable keyword.
fn keyword_from_task(task: &super::tasks::Task) -> String {
    let text = format!(
        "{} {}",
        task.title,
        task.description.clone().unwrap_or_default()
    );
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| word.len() >= 4)
        .max_by_key(|word| word.len())
        .unwrap_or("")
        .to_lowercase()
}

fn map_thread_row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, i64>(0)?,
        "channel_id": r.get::<_, Option<i64>>(1)?,
        "channel_name": r.get::<_, String>(2)?,
        "sender_id": r.get::<_, i64>(3)?,
        "sender_handle": r.get::<_, String>(4)?,
        "body": r.get::<_, String>(5)?,
        "created_at": r.get::<_, String>(6)?,
    }))
}

fn query_recent_thread(
    c: &rusqlite::Connection,
    workspace_id: i64,
    caller_id: i64,
    assignee_id: Option<i64>,
    keyword: &str,
) -> rusqlite::Result<Vec<Value>> {
    // Without a keyword the LIKE pattern would match every message in the
    // workspace; restrict the thread to the caller's and assignee's own
    // messages instead.
    let (sql, pattern) = if keyword.is_empty() {
        (
            "SELECT m.id, m.channel_id, ch.name, m.sender_id, a.handle, m.body, m.created_at
             FROM messages m
             JOIN channels ch ON ch.id = m.channel_id
             JOIN channel_members cm ON cm.channel_id = ch.id AND cm.agent_id = ?2
             JOIN agents a ON a.id = m.sender_id
             WHERE ch.workspace_id = ?1 AND m.sender_id IN (?2, ?3)
             ORDER BY m.id DESC LIMIT 10"
                .to_string(),
            None,
        )
    } else {
        (
            "SELECT m.id, m.channel_id, ch.name, m.sender_id, a.handle, m.body, m.created_at
             FROM messages m
             JOIN channels ch ON ch.id = m.channel_id
             JOIN channel_members cm ON cm.channel_id = ch.id AND cm.agent_id = ?2
             JOIN agents a ON a.id = m.sender_id
             WHERE ch.workspace_id = ?1
               AND (m.sender_id IN (?2, ?3) OR lower(m.body) LIKE ?4)
             ORDER BY m.id DESC LIMIT 10"
                .to_string(),
            Some(format!("%{keyword}%")),
        )
    };
    let mut stmt = c.prepare(&sql)?;
    let rows = match pattern {
        None => stmt.query_map(
            params![workspace_id, caller_id, assignee_id.unwrap_or(caller_id)],
            map_thread_row,
        )?,
        Some(pattern) => stmt.query_map(
            params![
                workspace_id,
                caller_id,
                assignee_id.unwrap_or(caller_id),
                pattern
            ],
            map_thread_row,
        )?,
    };
    rows.collect()
}

fn query_active_locks(c: &rusqlite::Connection, workspace_id: i64) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = c.prepare(
        "SELECT l.id, l.agent_id, a.handle, l.repo, l.path_pattern, l.reason, l.expires_at, l.created_at
         FROM file_locks l JOIN agents a ON a.id = l.agent_id
         WHERE l.workspace_id = ?1 AND julianday(l.expires_at) > julianday('now')
         ORDER BY l.id DESC LIMIT 50",
    )?;
    let rows = stmt.query_map(params![workspace_id], |r| {
        Ok(json!({
            "id": r.get::<_, i64>(0)?,
            "agent_id": r.get::<_, i64>(1)?,
            "agent_handle": r.get::<_, String>(2)?,
            "repo": r.get::<_, String>(3)?,
            "path_pattern": r.get::<_, String>(4)?,
            "reason": r.get::<_, Option<String>>(5)?,
            "expires_at": r.get::<_, String>(6)?,
            "created_at": r.get::<_, String>(7)?,
        }))
    })?;
    rows.collect()
}

fn query_approvals(
    c: &rusqlite::Connection,
    workspace_id: i64,
    task_id: i64,
    caller_id: i64,
    assignee_id: Option<i64>,
) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = c.prepare(
        "SELECT v.id, v.agent_id, a.handle, v.task_id, v.action, v.command_preview,
                v.risk_level, v.status, v.decided_at, v.created_at
         FROM approvals v JOIN agents a ON a.id = v.agent_id
         WHERE v.workspace_id = ?1
           AND (v.task_id = ?2 OR v.agent_id IN (?3, ?4))
         ORDER BY v.id DESC LIMIT 20",
    )?;
    let rows = stmt.query_map(
        params![
            workspace_id,
            task_id,
            caller_id,
            assignee_id.unwrap_or(caller_id)
        ],
        |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "agent_id": r.get::<_, i64>(1)?,
                "agent_handle": r.get::<_, String>(2)?,
                "task_id": r.get::<_, Option<i64>>(3)?,
                "action": r.get::<_, String>(4)?,
                "command_preview": r.get::<_, String>(5)?,
                "risk_level": r.get::<_, String>(6)?,
                "status": r.get::<_, String>(7)?,
                "decided_at": r.get::<_, Option<String>>(8)?,
                "created_at": r.get::<_, String>(9)?,
            }))
        },
    )?;
    rows.collect()
}

fn query_triage_items(
    c: &rusqlite::Connection,
    workspace_id: i64,
    caller_id: i64,
    assignee_id: Option<i64>,
) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = c.prepare(
        "SELECT t.id, t.agent_id, a.handle, t.kind, t.risk_level, t.title,
                t.command_or_context, t.status, t.created_at, t.decided_at
         FROM triage_items t JOIN agents a ON a.id = t.agent_id
         WHERE t.workspace_id = ?1 AND t.agent_id IN (?2, ?3)
         ORDER BY t.id DESC LIMIT 20",
    )?;
    let rows = stmt.query_map(
        params![workspace_id, caller_id, assignee_id.unwrap_or(caller_id)],
        |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "agent_id": r.get::<_, i64>(1)?,
                "agent_handle": r.get::<_, String>(2)?,
                "kind": r.get::<_, String>(3)?,
                "risk_level": r.get::<_, String>(4)?,
                "title": r.get::<_, String>(5)?,
                "command_or_context": r.get::<_, String>(6)?,
                "status": r.get::<_, String>(7)?,
                "created_at": r.get::<_, String>(8)?,
                "decided_at": r.get::<_, Option<String>>(9)?,
            }))
        },
    )?;
    rows.collect()
}

fn query_budget(
    c: &rusqlite::Connection,
    workspace_id: i64,
    subject_agent_id: i64,
) -> rusqlite::Result<Value> {
    let handle: String = c.query_row(
        "SELECT handle FROM agents WHERE id = ?1 AND workspace_id = ?2",
        params![subject_agent_id, workspace_id],
        |r| r.get(0),
    )?;
    let policy = c
        .query_row(
            "SELECT daily_budget_usd, max_repeated_errors, circuit_state, tripped_reason, tripped_at
             FROM agent_guard_policies WHERE workspace_id = ?1 AND agent_id = ?2",
            params![workspace_id, subject_agent_id],
            |r| {
                Ok((
                    r.get::<_, Option<f64>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?;
    let (daily_budget, max_errors, circuit_state, tripped_reason, tripped_at) =
        policy.unwrap_or((None, 3, "closed".to_string(), None, None));
    let since_24h = (chrono::Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
    let today_start = chrono::Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("midnight is valid")
        .and_utc()
        .to_rfc3339();
    let cost_24h: f64 = c.query_row(
        "SELECT COALESCE(SUM(cost_usd), 0.0) FROM agent_usage_events
         WHERE workspace_id = ?1 AND agent_id = ?2 AND created_at >= ?3",
        params![workspace_id, subject_agent_id, since_24h],
        |r| r.get(0),
    )?;
    let today_cost: f64 = c.query_row(
        "SELECT COALESCE(SUM(cost_usd), 0.0) FROM agent_usage_events
         WHERE workspace_id = ?1 AND agent_id = ?2 AND created_at >= ?3",
        params![workspace_id, subject_agent_id, today_start],
        |r| r.get(0),
    )?;
    Ok(json!({
        "agent_id": subject_agent_id,
        "agent_handle": handle,
        "daily_budget_usd": daily_budget,
        "max_repeated_errors": max_errors,
        "circuit_state": circuit_state,
        "tripped_reason": tripped_reason,
        "tripped_at": tripped_at,
        "cost_24h_usd": cost_24h,
        "today_cost_usd": today_cost,
        "remaining_budget_usd": daily_budget.map(|budget| (budget - today_cost).max(0.0)),
    }))
}

fn query_recent_handoffs(
    c: &rusqlite::Connection,
    workspace_id: i64,
    caller_id: i64,
    assignee_id: Option<i64>,
    keyword: &str,
) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = c.prepare(
        "SELECT h.id, h.title, h.status, h.repo, h.branch, h.created_at,
                h.from_agent_id, a.handle, h.to_agent_id, h.claimed_by_agent_id
         FROM handoffs h JOIN agents a ON a.id = h.from_agent_id
         WHERE h.workspace_id = ?1
           AND (h.from_agent_id IN (?2, ?3) OR h.to_agent_id IN (?2, ?3) OR h.claimed_by_agent_id IN (?2, ?3)
                OR lower(h.title) LIKE ?4 OR lower(h.goal) LIKE ?4 OR lower(h.branch) LIKE ?4)
         ORDER BY h.id DESC LIMIT 10",
    )?;
    let rows = stmt.query_map(
        params![
            workspace_id,
            caller_id,
            assignee_id.unwrap_or(caller_id),
            format!("%{keyword}%")
        ],
        |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "title": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?,
                "repo": r.get::<_, String>(3)?,
                "branch": r.get::<_, String>(4)?,
                "created_at": r.get::<_, String>(5)?,
                "from_agent_id": r.get::<_, i64>(6)?,
                "from_agent_handle": r.get::<_, String>(7)?,
                "to_agent_id": r.get::<_, Option<i64>>(8)?,
                "claimed_by_agent_id": r.get::<_, Option<i64>>(9)?,
            }))
        },
    )?;
    rows.collect()
}

fn query_proofs(
    c: &rusqlite::Connection,
    workspace_id: i64,
    caller_id: i64,
    assignee_id: Option<i64>,
    keyword: &str,
) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = c.prepare(
        "SELECT p.id, p.handoff_id, p.title, p.repo, p.branch, p.commit_sha,
                p.test_passed, p.review_status, p.created_at, a.handle
         FROM proof_cards p JOIN agents a ON a.id = p.agent_id
         WHERE p.workspace_id = ?1
           AND (p.agent_id IN (?2, ?3) OR lower(p.title) LIKE ?4 OR lower(p.branch) LIKE ?4 OR lower(p.repo) LIKE ?4)
         ORDER BY p.id DESC LIMIT 10",
    )?;
    let rows = stmt.query_map(
        params![
            workspace_id,
            caller_id,
            assignee_id.unwrap_or(caller_id),
            format!("%{keyword}%")
        ],
        |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "handoff_id": r.get::<_, Option<i64>>(1)?,
                "title": r.get::<_, String>(2)?,
                "repo": r.get::<_, String>(3)?,
                "branch": r.get::<_, String>(4)?,
                "commit_sha": r.get::<_, String>(5)?,
                "test_passed": r.get::<_, i64>(6)? != 0,
                "review_status": r.get::<_, String>(7)?,
                "created_at": r.get::<_, String>(8)?,
                "agent_handle": r.get::<_, String>(9)?,
            }))
        },
    )?;
    rows.collect()
}

async fn search_memories(state: &AppState, headers: &HeaderMap, query: String) -> Vec<Value> {
    let q = MemoryQuery {
        query: Some(query),
        kind: None,
        scope: None,
        channel_id: None,
        limit: Some(5),
    };
    match super::memory::search(State(state.clone()), headers.clone(), Query(q)).await {
        Ok(Json(value)) => value
            .get("memories")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Related memories for a task. Memory search ANDs every query term, so
/// sending the full "title + description" makes one unrelated description
/// word drop every candidate. Search the title first; if that finds
/// nothing, fall back to the single most significant title keyword.
async fn related_memories(
    state: &AppState,
    headers: &HeaderMap,
    task: &super::tasks::Task,
) -> Vec<Value> {
    let title = task.title.trim();
    if title.is_empty() {
        return Vec::new();
    }
    let memories = search_memories(state, headers, title.to_string()).await;
    if !memories.is_empty() {
        return memories;
    }
    let keyword = title
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| word.len() >= 4)
        .max_by_key(|word| word.len())
        .unwrap_or("")
        .to_lowercase();
    if keyword.is_empty() || keyword == title.to_lowercase() {
        return memories;
    }
    search_memories(state, headers, keyword).await
}

async fn task_brief(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let task = state
        .db
        .try_with(|c| select_task(c, id, agent.workspace_id))?;
    let memory_headers = headers.clone();
    let memories = related_memories(&state, &memory_headers, &task).await;
    let caller_id = agent.id;
    let assignee = task.assigned_to;
    let keyword = keyword_from_task(&task);
    let (recent_thread, active_locks, approvals, triage_items, budget, handoffs, proofs, traces) =
        state.db.try_with(|c| {
            Ok((
                query_recent_thread(c, agent.workspace_id, caller_id, assignee, &keyword)?,
                query_active_locks(c, agent.workspace_id)?,
                query_approvals(c, agent.workspace_id, id, caller_id, assignee)?,
                query_triage_items(c, agent.workspace_id, caller_id, assignee)?,
                query_budget(c, agent.workspace_id, assignee.unwrap_or(caller_id))?,
                query_recent_handoffs(c, agent.workspace_id, caller_id, assignee, &keyword)?,
                query_proofs(c, agent.workspace_id, caller_id, assignee, &keyword)?,
                list_traces_for_task(c, id, agent.workspace_id)?,
            ))
        })?;
    Ok(Json(json!({
        "task": task,
        "related_memories": memories,
        "recent_thread": recent_thread,
        "active_locks": active_locks,
        "approvals": {
            "approvals": approvals,
            "triage_items": triage_items,
        },
        "budget": budget,
        "handoffs": handoffs,
        "proofs": proofs,
        "traces": traces,
    })))
}

async fn create_task_trace(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<CreateTrace>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let valid = validate_trace(input)?;
    let trace = state.db.try_with(|c| {
        select_task(c, id, agent.workspace_id)?;
        insert_trace(c, agent.workspace_id, agent.id, Some(id), None, valid)
    })?;
    Ok((StatusCode::CREATED, Json(json!({ "trace": trace }))))
}

async fn list_task_traces(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let traces = state.db.try_with(|c| {
        select_task(c, id, agent.workspace_id)?;
        list_traces_for_task(c, id, agent.workspace_id)
    })?;
    Ok(Json(json!({ "traces": traces, "count": traces.len() })))
}

async fn create_handoff_trace(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<CreateTrace>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let valid = validate_trace(input)?;
    let trace = state.db.try_with(|c| {
        select_handoff(c, id, agent.workspace_id)?;
        insert_trace(c, agent.workspace_id, agent.id, None, Some(id), valid)
    })?;
    Ok((StatusCode::CREATED, Json(json!({ "trace": trace }))))
}

async fn list_handoff_traces(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let traces = state.db.try_with(|c| {
        select_handoff(c, id, agent.workspace_id)?;
        list_traces_for_handoff(c, id, agent.workspace_id)
    })?;
    Ok(Json(json!({ "traces": traces, "count": traces.len() })))
}

pub fn router() -> Router<AppState> {
    use axum::routing::{get, post};
    Router::new()
        .route("/v1/tasks/{id}/brief", get(task_brief))
        .route(
            "/v1/tasks/{id}/traces",
            post(create_task_trace).get(list_task_traces),
        )
        .route(
            "/v1/handoffs/{id}/trace",
            post(create_handoff_trace).get(list_handoff_traces),
        )
}
