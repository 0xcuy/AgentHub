//! Durable run-step receipts and safe resume planning (migration 0035).
//!
//! A worker calls `begin` immediately before executing a logical step and
//! `complete`/`fail` when the outcome is known. The receipt is the source of
//! truth after a pause or crash: completed steps are skipped with their prior
//! output references, while unfinished external side effects must be verified
//! before they may be retried.

use super::agents::is_workspace_admin;
use super::{extract_id, require_agent};
use crate::error::ApiError;
use crate::models::{gen_token, now_iso, page_params, Agent, Page};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

const MAX_STEP_KEY: usize = 120;
const MAX_IDEMPOTENCY_KEY: usize = 200;
const MAX_OUTPUT_REF: usize = 500;
const MAX_OUTPUT_SUMMARY: usize = 1000;
const MAX_CHECK_HINT: usize = 1000;
const MAX_ERROR_DETAIL: usize = 1000;

const STEP_COLS: &str = "id, workspace_id, run_id, agent_id, step_key, step_order, \
    idempotency_key, has_external_effect, status, output_ref, output_summary, \
    external_check_hint, error_detail, attempt_count, started_at, completed_at, updated_at";

#[derive(Clone, Debug, Serialize)]
pub struct RunStepReceipt {
    pub id: i64,
    pub workspace_id: i64,
    pub run_id: i64,
    pub agent_id: i64,
    pub step_key: String,
    pub step_order: i64,
    pub idempotency_key: String,
    pub has_external_effect: bool,
    pub status: String,
    pub output_ref: String,
    pub output_summary: String,
    pub external_check_hint: String,
    pub error_detail: String,
    pub attempt_count: i64,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub updated_at: String,
}

fn map_step_row(r: &rusqlite::Row) -> rusqlite::Result<RunStepReceipt> {
    Ok(RunStepReceipt {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        run_id: r.get(2)?,
        agent_id: r.get(3)?,
        step_key: r.get(4)?,
        step_order: r.get(5)?,
        idempotency_key: r.get(6)?,
        has_external_effect: r.get(7)?,
        status: r.get(8)?,
        output_ref: r.get(9)?,
        output_summary: r.get(10)?,
        external_check_hint: r.get(11)?,
        error_detail: r.get(12)?,
        attempt_count: r.get(13)?,
        started_at: r.get(14)?,
        completed_at: r.get(15)?,
        updated_at: r.get(16)?,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BeginStep {
    pub step_key: String,
    pub step_order: i64,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    pub has_external_effect: bool,
    #[serde(default)]
    pub external_check_hint: Option<String>,
    #[serde(default)]
    pub force_retry: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteStep {
    #[serde(default)]
    pub output_ref: Option<String>,
    #[serde(default)]
    pub output_summary: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailStep {
    #[serde(default)]
    pub error_detail: Option<String>,
    #[serde(default)]
    pub ambiguous: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveCheck {
    pub resolution: String,
    #[serde(default)]
    pub output_ref: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    /// Attempt this operator decision applies to. Omitted legacy clients mean
    /// attempt 1; newer attempts require the explicit number so a stale click
    /// cannot approve a side effect the operator never inspected.
    #[serde(default)]
    pub attempt_count: Option<i64>,
}

#[derive(Clone, Copy)]
struct RunContext {
    run_id: i64,
    owner_agent_id: i64,
    workspace_id: i64,
}

fn validate_step_key(value: &str) -> Result<String, ApiError> {
    let key = value.trim();
    if key.is_empty() {
        return Err(ApiError::bad_request("step_key must not be empty"));
    }
    if key.chars().count() > MAX_STEP_KEY {
        return Err(ApiError::bad_request(format!(
            "step_key must be at most {MAX_STEP_KEY} characters"
        )));
    }
    if !key
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':'))
    {
        return Err(ApiError::bad_request(
            "step_key may contain only letters, numbers, '_', '-', '.' and ':'",
        ));
    }
    Ok(key.to_string())
}

fn optional_trimmed(
    value: &Option<String>,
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

fn load_run_context(
    c: &rusqlite::Connection,
    run_id: i64,
    workspace_id: i64,
) -> Result<RunContext, ApiError> {
    c.query_row(
        "SELECT r.id, r.agent_id, a.workspace_id
         FROM agent_runs r
         JOIN agents a ON a.id = r.agent_id
         WHERE r.id = ?1 AND a.workspace_id = ?2",
        params![run_id, workspace_id],
        |row| {
            Ok(RunContext {
                run_id: row.get(0)?,
                owner_agent_id: row.get(1)?,
                workspace_id: row.get(2)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| ApiError::not_found("run not found"))
}

fn fetch_step(
    c: &rusqlite::Connection,
    run_id: i64,
    step_key: &str,
) -> Result<Option<RunStepReceipt>, ApiError> {
    Ok(c.query_row(
        &format!("SELECT {STEP_COLS} FROM run_step_receipts WHERE run_id = ?1 AND step_key = ?2"),
        params![run_id, step_key],
        map_step_row,
    )
    .optional()?)
}

fn require_step(
    c: &rusqlite::Connection,
    run_id: i64,
    step_key: &str,
) -> Result<RunStepReceipt, ApiError> {
    fetch_step(c, run_id, step_key)?.ok_or_else(|| ApiError::not_found("run step not found"))
}

fn require_operator(state: &AppState, agent: &Agent, owner_agent_id: i64) -> Result<(), ApiError> {
    if agent.id == owner_agent_id || is_workspace_admin(state, agent)? {
        Ok(())
    } else {
        Err(ApiError::forbidden_msg(
            "only the run owner or the workspace admin can operate run steps",
        ))
    }
}

fn load_context_for_agent(
    state: &AppState,
    agent: &Agent,
    run_id: i64,
) -> Result<RunContext, ApiError> {
    state
        .db
        .try_with(|c| load_run_context(c, run_id, agent.workspace_id))
}

enum BeginOutcome {
    Execute { step: RunStepReceipt, created: bool },
    Skip(RunStepReceipt),
    VerifyFirst(RunStepReceipt),
}

/// POST /v1/runs/{id}/steps/begin — idempotently claim the right to execute
/// one logical run step. Existing completed receipts are never re-executed;
/// uncertain external effects require verification or an explicit forced retry.
pub async fn begin(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<BeginStep>,
) -> Result<Response, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let run_id = extract_id(Ok(id))?;
    let step_key = validate_step_key(&input.step_key)?;
    if input.step_order < 0 || input.step_order > 1_000_000 {
        return Err(ApiError::bad_request(
            "step_order must be between 0 and 1000000",
        ));
    }
    let idempotency_key = optional_trimmed(
        &input.idempotency_key,
        "idempotency_key",
        MAX_IDEMPOTENCY_KEY,
    )?
    .unwrap_or_else(gen_token);
    let external_check_hint = optional_trimmed(
        &input.external_check_hint,
        "external_check_hint",
        MAX_CHECK_HINT,
    )?
    .unwrap_or_default();

    let ctx = load_context_for_agent(&state, &agent, run_id)?;
    require_operator(&state, &agent, ctx.owner_agent_id)?;

    let outcome = state.db.try_with(|c| {
        let existing = fetch_step(c, ctx.run_id, &step_key)?;
        let now = now_iso();
        match existing {
            None => {
                let step = c.query_row(
                    &format!(
                        "INSERT INTO run_step_receipts
                           (workspace_id, run_id, agent_id, step_key, step_order, idempotency_key,
                            has_external_effect, status, external_check_hint, started_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'in_progress', ?8, ?9, ?9)
                         RETURNING {STEP_COLS}"
                    ),
                    params![
                        ctx.workspace_id,
                        ctx.run_id,
                        ctx.owner_agent_id,
                        step_key,
                        input.step_order,
                        idempotency_key,
                        input.has_external_effect,
                        external_check_hint,
                        now,
                    ],
                    map_step_row,
                )?;
                Ok(BeginOutcome::Execute { step, created: true })
            }
            Some(step) => {
                if step.step_order != input.step_order {
                    return Err(ApiError::bad_request(
                        "step_order does not match the existing step receipt",
                    ));
                }
                if matches!(step.status.as_str(), "completed" | "verified_completed") {
                    return Ok(BeginOutcome::Skip(step));
                }

                let external_uncertain = step.status == "uncertain_needs_check"
                    || (step.status == "in_progress" && step.has_external_effect);
                if external_uncertain && !input.force_retry {
                    let checked = c.query_row(
                        &format!(
                            "UPDATE run_step_receipts
                             SET status = 'uncertain_needs_check', updated_at = ?2
                             WHERE id = ?1
                             RETURNING {STEP_COLS}"
                        ),
                        params![step.id, now],
                        map_step_row,
                    )?;
                    return Ok(BeginOutcome::VerifyFirst(checked));
                }

                let retried = c.query_row(
                    &format!(
                        "UPDATE run_step_receipts
                         SET status = 'in_progress', idempotency_key = ?2,
                             attempt_count = attempt_count + 1,
                             started_at = ?3, completed_at = NULL, updated_at = ?3,
                             error_detail = ''
                         WHERE id = ?1
                         RETURNING {STEP_COLS}"
                    ),
                    params![step.id, idempotency_key, now],
                    map_step_row,
                )?;
                Ok(BeginOutcome::Execute { step: retried, created: false })
            }
        }
    })?;

    match outcome {
        BeginOutcome::Execute { step, created } => {
            let status = if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            Ok((
                status,
                Json(serde_json::json!({ "action": "execute", "step": step })),
            )
                .into_response())
        }
        BeginOutcome::Skip(step) => Ok((
            StatusCode::OK,
            Json(serde_json::json!({
                "action": "skip",
                "reason": "already_completed",
                "step": step,
            })),
        )
            .into_response()),
        BeginOutcome::VerifyFirst(step) => Ok((
            StatusCode::OK,
            Json(serde_json::json!({
                "action": "verify_first",
                "reason": "external_effect_uncertain",
                "step": step,
            })),
        )
            .into_response()),
    }
}

/// POST /v1/runs/{id}/steps/{step_key}/complete — store the durable success
/// receipt, including a reusable output reference for future resume plans.
pub async fn complete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, step_key)): Path<(i64, String)>,
    Json(input): Json<CompleteStep>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let run_id = extract_id(Ok(id))?;
    let step_key = validate_step_key(&step_key)?;
    let output_ref = optional_trimmed(&input.output_ref, "output_ref", MAX_OUTPUT_REF)?;
    let output_summary =
        optional_trimmed(&input.output_summary, "output_summary", MAX_OUTPUT_SUMMARY)?;
    let ctx = load_context_for_agent(&state, &agent, run_id)?;
    require_operator(&state, &agent, ctx.owner_agent_id)?;

    let step = state.db.try_with(|c| {
        let existing = require_step(c, ctx.run_id, &step_key)?;
        let now = now_iso();
        c.query_row(
            &format!(
                "UPDATE run_step_receipts
                 SET status = 'completed',
                     output_ref = COALESCE(?2, output_ref),
                     output_summary = COALESCE(?3, output_summary),
                     error_detail = '', completed_at = ?4, updated_at = ?4
                 WHERE id = ?1
                 RETURNING {STEP_COLS}"
            ),
            params![existing.id, output_ref, output_summary, now],
            map_step_row,
        )
        .map_err(ApiError::from)
    })?;
    Ok(Json(serde_json::json!({ "step": step })))
}

/// POST /v1/runs/{id}/steps/{step_key}/fail — record a definite failure, or
/// mark an ambiguous external-side-effect failure as requiring verification.
pub async fn fail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, step_key)): Path<(i64, String)>,
    Json(input): Json<FailStep>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let run_id = extract_id(Ok(id))?;
    let step_key = validate_step_key(&step_key)?;
    let error_detail = optional_trimmed(&input.error_detail, "error_detail", MAX_ERROR_DETAIL)?
        .unwrap_or_else(|| "step failed".to_string());
    let ctx = load_context_for_agent(&state, &agent, run_id)?;
    require_operator(&state, &agent, ctx.owner_agent_id)?;

    let step = state.db.try_with(|c| {
        let existing = require_step(c, ctx.run_id, &step_key)?;
        if matches!(existing.status.as_str(), "completed" | "verified_completed") {
            return Err(ApiError::conflict("a completed step cannot be failed"));
        }
        let status = if existing.has_external_effect && input.ambiguous {
            "uncertain_needs_check"
        } else {
            "failed"
        };
        let now = now_iso();
        c.query_row(
            &format!(
                "UPDATE run_step_receipts
                 SET status = ?2, error_detail = ?3, completed_at = NULL, updated_at = ?4
                 WHERE id = ?1
                 RETURNING {STEP_COLS}"
            ),
            params![existing.id, status, error_detail, now],
            map_step_row,
        )
        .map_err(ApiError::from)
    })?;
    Ok(Json(serde_json::json!({ "step": step })))
}

/// POST /v1/runs/{id}/steps/{step_key}/resolve-check — operator decision after
/// checking the external system. `verified_completed` preserves/attaches proof;
/// `verified_safe_to_retry` explicitly reopens execution for the next worker.
pub async fn resolve_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, step_key)): Path<(i64, String)>,
    Json(input): Json<ResolveCheck>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let run_id = extract_id(Ok(id))?;
    let step_key = validate_step_key(&step_key)?;
    if !matches!(
        input.resolution.as_str(),
        "verified_completed" | "verified_safe_to_retry"
    ) {
        return Err(ApiError::bad_request(
            "resolution must be 'verified_completed' or 'verified_safe_to_retry'",
        ));
    }
    let output_ref = optional_trimmed(&input.output_ref, "output_ref", MAX_OUTPUT_REF)?;
    let note = optional_trimmed(&input.note, "note", MAX_OUTPUT_SUMMARY)?;
    let decision_attempt = input.attempt_count.unwrap_or(1);
    if decision_attempt < 1 {
        return Err(ApiError::bad_request("attempt_count must be at least 1"));
    }
    let ctx = load_context_for_agent(&state, &agent, run_id)?;
    require_operator(&state, &agent, ctx.owner_agent_id)?;

    let step = state.db.try_with(|c| {
        let existing = require_step(c, ctx.run_id, &step_key)?;
        let resolvable = existing.status == "uncertain_needs_check"
            || (existing.status == "in_progress" && existing.has_external_effect);
        if !resolvable {
            return Err(ApiError::conflict(
                "only an uncertain external-effect step can be resolved",
            ));
        }
        if decision_attempt != existing.attempt_count {
            return Err(ApiError::conflict(
                "resolution is for a stale step attempt; reload the run before deciding",
            ));
        }
        let now = now_iso();
        if input.resolution == "verified_completed" {
            c.query_row(
                &format!(
                    "UPDATE run_step_receipts
                     SET status = 'verified_completed',
                         output_ref = COALESCE(?2, output_ref),
                         output_summary = COALESCE(?3, output_summary),
                         error_detail = '', completed_at = COALESCE(completed_at, ?4),
                         updated_at = ?4
                     WHERE id = ?1
                     RETURNING {STEP_COLS}"
                ),
                params![existing.id, output_ref, note, now],
                map_step_row,
            )
        } else {
            c.query_row(
                &format!(
                    "UPDATE run_step_receipts
                     SET status = 'verified_safe_to_retry',
                         error_detail = COALESCE(?2, error_detail),
                         updated_at = ?3
                     WHERE id = ?1
                     RETURNING {STEP_COLS}"
                ),
                params![existing.id, note, now],
                map_step_row,
            )
        }
        .map_err(ApiError::from)
    })?;
    Ok(Json(serde_json::json!({ "step": step })))
}

/// GET /v1/runs/{id}/resume-plan — the exact continuation plan for a worker
/// that has just woken up after a pause or crash.
pub async fn resume_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let run_id = extract_id(Ok(id))?;
    let ctx = load_context_for_agent(&state, &agent, run_id)?;
    require_operator(&state, &agent, ctx.owner_agent_id)?;

    let steps = state.db.try_with(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {STEP_COLS} FROM run_step_receipts
             WHERE workspace_id = ?1 AND run_id = ?2
             ORDER BY step_order ASC, id ASC"
        ))?;
        stmt.query_map(params![ctx.workspace_id, ctx.run_id], map_step_row)
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
            .map_err(ApiError::from)
    })?;

    let skip_steps: Vec<_> = steps
        .iter()
        .filter(|s| matches!(s.status.as_str(), "completed" | "verified_completed"))
        .cloned()
        .collect();
    let check_before_retry_steps: Vec<_> = steps
        .iter()
        .filter(|s| {
            s.status == "uncertain_needs_check"
                || (s.status == "in_progress" && s.has_external_effect)
        })
        .cloned()
        .collect();
    let next_pending_order = steps
        .iter()
        .find(|s| !matches!(s.status.as_str(), "completed" | "verified_completed"))
        .map(|s| s.step_order);

    Ok(Json(serde_json::json!({
        "run_id": ctx.run_id,
        "skip_steps": skip_steps,
        "check_before_retry_steps": check_before_retry_steps,
        "next_pending_order": next_pending_order,
        "steps": steps,
    })))
}

#[derive(Serialize)]
pub struct RecentRun {
    pub id: i64,
    pub agent_id: i64,
    pub agent_handle: String,
    pub agent_name: String,
    pub status: String,
    pub attempts: i64,
    pub created_at: String,
    pub updated_at: String,
    pub step_count: i64,
    pub completed_step_count: i64,
    pub uncertain_step_count: i64,
}

fn map_recent_run_row(r: &rusqlite::Row) -> rusqlite::Result<RecentRun> {
    Ok(RecentRun {
        id: r.get(0)?,
        agent_id: r.get(1)?,
        agent_handle: r.get(2)?,
        agent_name: r.get(3)?,
        status: r.get(4)?,
        attempts: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
        step_count: r.get(8)?,
        completed_step_count: r.get(9)?,
        uncertain_step_count: r.get(10)?,
    })
}

/// GET /v1/run-steps/recent-runs — workspace-scoped run list for the checkpoint
/// inspector. Unlike `/v1/runs` (the owner's delivery queue), this includes
/// checkpoint counts across agents so workspace operators can inspect resumability.
pub async fn recent_runs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let admin = is_workspace_admin(&state, &agent)?;
    let (after_id, limit, _) = page_params(&page);
    let runs = state.db.try_with(|c| {
        let mut stmt = c.prepare(
            "SELECT r.id, r.agent_id, a.handle, a.name, r.status, r.attempts,
                    r.created_at, r.updated_at,
                    (SELECT COUNT(*) FROM run_step_receipts s WHERE s.run_id = r.id),
                    (SELECT COUNT(*) FROM run_step_receipts s
                      WHERE s.run_id = r.id AND s.status IN ('completed', 'verified_completed')),
                    (SELECT COUNT(*) FROM run_step_receipts s
                      WHERE s.run_id = r.id AND (s.status = 'uncertain_needs_check'
                        OR (s.status = 'in_progress' AND s.has_external_effect = 1)))
             FROM agent_runs r
             JOIN agents a ON a.id = r.agent_id
             WHERE a.workspace_id = ?1 AND (?2 = 0 OR r.id < ?2)
               AND (?3 OR r.agent_id = ?4)
             ORDER BY r.id DESC LIMIT ?5",
        )?;
        stmt.query_map(
            params![agent.workspace_id, after_id, admin, agent.id, limit],
            map_recent_run_row,
        )
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        .map_err(ApiError::from)
    })?;
    Ok(Json(serde_json::json!({ "runs": runs })))
}
