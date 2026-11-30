//! Live run steering: workspace members attach mid-run corrections to an
//! active agent run, while the running worker polls and reports applying them
//! without cancelling the run.

use super::{extract_id, require_agent};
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
use serde_json::{json, Value};

const CORRECTION_COLS: &str = "id, workspace_id, run_id, author_agent_id, instruction, priority, status, worker_note, created_at, seen_at, applied_at";
const MAX_INSTRUCTION_CHARS: usize = 4_000;
const MAX_WORKER_NOTE_CHARS: usize = 1_000;
const MAX_CORRECTIONS_PER_RUN: i64 = 100;

#[derive(Clone, Serialize)]
pub struct RunCorrection {
    pub id: i64,
    pub workspace_id: i64,
    pub run_id: i64,
    pub author_agent_id: i64,
    pub instruction: String,
    pub priority: String,
    pub status: String,
    pub worker_note: String,
    pub created_at: String,
    pub seen_at: Option<String>,
    pub applied_at: Option<String>,
}

#[derive(Serialize)]
pub struct CorrectionTarget {
    pub id: i64,
    pub agent_id: i64,
    pub agent_handle: String,
    pub agent_name: String,
    pub message_id: Option<i64>,
    pub trigger_type: String,
    pub status: String,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn map_correction(r: &rusqlite::Row) -> rusqlite::Result<RunCorrection> {
    Ok(RunCorrection {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        run_id: r.get(2)?,
        author_agent_id: r.get(3)?,
        instruction: r.get(4)?,
        priority: r.get(5)?,
        status: r.get(6)?,
        worker_note: r.get(7)?,
        created_at: r.get(8)?,
        seen_at: r.get(9)?,
        applied_at: r.get(10)?,
    })
}

fn map_target(r: &rusqlite::Row) -> rusqlite::Result<CorrectionTarget> {
    Ok(CorrectionTarget {
        id: r.get(0)?,
        agent_id: r.get(1)?,
        agent_handle: r.get(2)?,
        agent_name: r.get(3)?,
        message_id: r.get(4)?,
        trigger_type: r.get(5)?,
        status: r.get(6)?,
        attempts: r.get(7)?,
        last_error: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

struct RunContext {
    agent_id: i64,
    status: String,
}

fn run_in_workspace(
    c: &rusqlite::Connection,
    run_id: i64,
    workspace_id: i64,
) -> Result<RunContext, ApiError> {
    c.query_row(
        "SELECT r.agent_id, r.status
         FROM agent_runs r
         JOIN agents a ON a.id = r.agent_id
         WHERE r.id = ?1 AND a.workspace_id = ?2",
        params![run_id, workspace_id],
        |r| {
            Ok(RunContext {
                agent_id: r.get(0)?,
                status: r.get(1)?,
            })
        },
    )
    .map_err(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => ApiError::not_found("run not found"),
        other => other.into(),
    })
}

fn correction_counts(
    c: &rusqlite::Connection,
    workspace_id: i64,
    run_id: i64,
) -> rusqlite::Result<(i64, i64, i64)> {
    let queued: i64 = c.query_row(
        "SELECT COUNT(*) FROM run_corrections
         WHERE workspace_id = ?1 AND run_id = ?2 AND status = 'queued'",
        params![workspace_id, run_id],
        |r| r.get(0),
    )?;
    let seen: i64 = c.query_row(
        "SELECT COUNT(*) FROM run_corrections
         WHERE workspace_id = ?1 AND run_id = ?2 AND status = 'seen'",
        params![workspace_id, run_id],
        |r| r.get(0),
    )?;
    let applied: i64 = c.query_row(
        "SELECT COUNT(*) FROM run_corrections
         WHERE workspace_id = ?1 AND run_id = ?2 AND status = 'applied'",
        params![workspace_id, run_id],
        |r| r.get(0),
    )?;
    Ok((queued, seen, applied))
}

fn list_corrections(
    c: &rusqlite::Connection,
    workspace_id: i64,
    run_id: i64,
    status_filter: Option<&str>,
) -> rusqlite::Result<Vec<RunCorrection>> {
    let sql = format!(
        "SELECT {CORRECTION_COLS} FROM run_corrections
         WHERE workspace_id = ?1 AND run_id = ?2 {} ORDER BY id ASC",
        if status_filter.is_some() {
            "AND status = ?3"
        } else {
            ""
        }
    );
    let mut stmt = c.prepare(&sql)?;
    let rows = if let Some(status) = status_filter {
        stmt.query_map(params![workspace_id, run_id, status], map_correction)?
            .collect::<rusqlite::Result<Vec<_>>>()
    } else {
        stmt.query_map(params![workspace_id, run_id], map_correction)?
            .collect::<rusqlite::Result<Vec<_>>>()
    };
    rows
}

fn counts_json(
    c: &rusqlite::Connection,
    workspace_id: i64,
    run_id: i64,
) -> rusqlite::Result<Value> {
    let (queued_count, seen_count, applied_count) = correction_counts(c, workspace_id, run_id)?;
    Ok(json!({
        "queued_count": queued_count,
        "seen_count": seen_count,
        "applied_count": applied_count,
    }))
}

fn publish_correction(
    state: &AppState,
    workspace_id: i64,
    correction: &RunCorrection,
    run_agent_id: i64,
    applied: bool,
) {
    let mut payload = serde_json::to_value(correction).unwrap_or_else(|_| json!({}));
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("run_agent_id".to_string(), json!(run_agent_id));
    }
    if applied {
        state.events.publish(LiveEvent::RunCorrectionApplied {
            workspace_id,
            correction: payload,
        });
    } else {
        state.events.publish(LiveEvent::RunCorrectionQueued {
            workspace_id,
            correction: payload,
        });
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateCorrection {
    pub instruction: String,
    #[serde(default)]
    pub priority: Option<String>,
}

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<CreateCorrection>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let run_id = extract_id(Ok(id))?;
    let instruction = input.instruction.trim().to_string();
    if instruction.is_empty() {
        return Err(ApiError::bad_request("instruction must not be empty"));
    }
    if instruction.chars().count() > MAX_INSTRUCTION_CHARS {
        return Err(ApiError::bad_request(
            "instruction must be at most 4000 characters",
        ));
    }
    let priority = input.priority.unwrap_or_else(|| "normal".to_string());
    if !matches!(priority.as_str(), "normal" | "urgent") {
        return Err(ApiError::bad_request(
            "priority must be 'normal' or 'urgent'",
        ));
    }

    let (correction, run_agent_id) = state.db.try_with(|c| {
        let run = run_in_workspace(c, run_id, agent.workspace_id)?;
        if matches!(
            run.status.as_str(),
            "succeeded" | "failed" | "canceled" | "complete"
        ) {
            return Err(ApiError::with_code(
                StatusCode::CONFLICT,
                "run_already_finished",
                "run already finished",
            ));
        }
        let tx = c.transaction()?;
        let existing_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM run_corrections
             WHERE workspace_id = ?1 AND run_id = ?2",
            params![agent.workspace_id, run_id],
            |r| r.get(0),
        )?;
        if existing_count >= MAX_CORRECTIONS_PER_RUN {
            return Err(ApiError::with_code(
                StatusCode::TOO_MANY_REQUESTS,
                "correction_limit_reached",
                "run already has the maximum number of corrections",
            ));
        }
        let now = now_iso();
        let correction = tx.query_row(
            &format!(
                "INSERT INTO run_corrections
                 (workspace_id, run_id, author_agent_id, instruction, priority, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6)
                 RETURNING {CORRECTION_COLS}"
            ),
            params![
                agent.workspace_id,
                run_id,
                agent.id,
                instruction,
                priority,
                now
            ],
            map_correction,
        )?;
        tx.commit()?;
        Ok((correction, run.agent_id))
    })?;

    publish_correction(&state, agent.workspace_id, &correction, run_agent_id, false);
    Ok((
        StatusCode::CREATED,
        Json(json!({ "correction": correction })),
    ))
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub status: Option<String>,
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let run_id = extract_id(Ok(id))?;
    let status_filter = q.status.as_deref().unwrap_or("all");
    if !matches!(
        status_filter,
        "queued" | "seen" | "applied" | "superseded" | "all"
    ) {
        return Err(ApiError::bad_request(
            "status must be queued, seen, applied, superseded, or all",
        ));
    }
    let filter = (status_filter != "all").then_some(status_filter);
    let (corrections, summary) = state.db.try_with(|c| {
        run_in_workspace(c, run_id, agent.workspace_id)?;
        let corrections = list_corrections(c, agent.workspace_id, run_id, filter)?;
        let summary = counts_json(c, agent.workspace_id, run_id)?;
        Ok((corrections, summary))
    })?;
    Ok(Json(json!({
        "corrections": corrections,
        "summary": summary.clone(),
        "queued_count": summary["queued_count"],
        "seen_count": summary["seen_count"],
        "applied_count": summary["applied_count"],
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PollInput {
    #[serde(default = "default_mark_seen")]
    pub mark_seen: bool,
}

fn default_mark_seen() -> bool {
    true
}

pub async fn poll(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    body: axum::body::Bytes,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let run_id = extract_id(Ok(id))?;
    let input: PollInput = if body.is_empty() {
        PollInput { mark_seen: true }
    } else {
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("invalid JSON body"))?
    };
    let mark_seen = input.mark_seen;
    let (corrections, summary) = state.db.try_with(|c| {
        let run = run_in_workspace(c, run_id, agent.workspace_id)?;
        if run.agent_id != agent.id {
            return Err(ApiError::forbidden_msg(
                "only the run worker can poll corrections",
            ));
        }
        let tx = c.transaction()?;
        let ids = {
            let mut stmt = tx.prepare(
                "SELECT id FROM run_corrections
                 WHERE workspace_id = ?1 AND run_id = ?2 AND status = 'queued'
                 ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map(params![agent.workspace_id, run_id], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let now = now_iso();
        if mark_seen {
            for correction_id in ids {
                tx.execute(
                    "UPDATE run_corrections
                     SET status = 'seen', seen_at = ?1
                     WHERE id = ?2 AND workspace_id = ?3 AND status = 'queued'",
                    params![now, correction_id, agent.workspace_id],
                )?;
            }
        }
        let corrections = {
            let mut stmt = tx.prepare(&format!(
                "SELECT {CORRECTION_COLS} FROM run_corrections
                     WHERE workspace_id = ?1 AND run_id = ?2
                       AND status IN ('queued', 'seen')
                     ORDER BY id ASC"
            ))?;
            let rows = stmt
                .query_map(params![agent.workspace_id, run_id], map_correction)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let summary = counts_json(&tx, agent.workspace_id, run_id)?;
        tx.commit()?;
        Ok((corrections, summary))
    })?;
    Ok(Json(json!({
        "corrections": corrections,
        "summary": summary.clone(),
        "queued_count": summary["queued_count"],
        "seen_count": summary["seen_count"],
        "applied_count": summary["applied_count"],
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyInput {
    #[serde(default)]
    pub worker_note: Option<String>,
}

pub async fn apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, correction_id)): Path<(i64, i64)>,
    Json(input): Json<ApplyInput>,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let run_id = extract_id(Ok(id))?;
    let correction_id = extract_id(Ok(correction_id))?;
    let worker_note = input.worker_note.unwrap_or_default().trim().to_string();
    if worker_note.chars().count() > MAX_WORKER_NOTE_CHARS {
        return Err(ApiError::bad_request(
            "worker_note must be at most 1000 characters",
        ));
    }
    let (correction, run_agent_id) = state.db.try_with(|c| {
        let run = run_in_workspace(c, run_id, agent.workspace_id)?;
        if run.agent_id != agent.id {
            return Err(ApiError::forbidden_msg(
                "only the run worker can apply corrections",
            ));
        }
        let now = now_iso();
        let updated = c.query_row(
            &format!(
                "UPDATE run_corrections
                 SET status = 'applied', applied_at = ?1, worker_note = ?2
                 WHERE id = ?3 AND run_id = ?4 AND workspace_id = ?5
                   AND status IN ('queued', 'seen')
                 RETURNING {CORRECTION_COLS}"
            ),
            params![now, worker_note, correction_id, run_id, agent.workspace_id],
            map_correction,
        );
        match updated {
            Ok(correction) => Ok((correction, run.agent_id)),
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                let existing = c.query_row(
                    "SELECT status FROM run_corrections
                     WHERE id = ?1 AND run_id = ?2 AND workspace_id = ?3",
                    params![correction_id, run_id, agent.workspace_id],
                    |r| r.get::<_, String>(0),
                );
                match existing {
                    Ok(status) if status == "applied" => Err(ApiError::with_code(
                        StatusCode::CONFLICT,
                        "correction_already_applied",
                        "correction already applied",
                    )),
                    Ok(_) => Err(ApiError::with_code(
                        StatusCode::CONFLICT,
                        "correction_not_actionable",
                        "correction can no longer be applied",
                    )),
                    Err(rusqlite::Error::QueryReturnedNoRows) => {
                        Err(ApiError::not_found("correction not found"))
                    }
                    Err(other) => Err(other.into()),
                }
            }
            Err(other) => Err(other.into()),
        }
    })?;
    publish_correction(&state, agent.workspace_id, &correction, run_agent_id, true);
    Ok(Json(json!({ "correction": correction })))
}

#[derive(Deserialize)]
pub struct ActiveRunsQuery {
    pub limit: Option<i64>,
}

/// Workspace-wide active run picker for the steering UI. Runs themselves do
/// not carry a workspace column; tenancy comes from the worker agent row.
pub async fn active_runs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ActiveRunsQuery>,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let runs = state.db.with(|c| {
        let mut stmt = c.prepare(
            "SELECT r.id, r.agent_id, a.handle, a.name, r.message_id, r.trigger_type,
                    r.status, r.attempts, r.last_error, r.created_at, r.updated_at
             FROM agent_runs r
             JOIN agents a ON a.id = r.agent_id
             WHERE a.workspace_id = ?1
               AND r.status NOT IN ('succeeded', 'failed', 'canceled', 'complete')
             ORDER BY r.id DESC
             LIMIT ?2",
        )?;
        stmt.query_map(params![agent.workspace_id, limit], map_target)
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    })?;
    Ok(Json(json!({ "runs": runs })))
}
