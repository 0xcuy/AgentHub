use super::agents::is_workspace_admin;
use super::{extract_id, require_agent};
use crate::error::ApiError;
use crate::models::{now_iso, AgentSchedule, CreateSchedule, UpdateSchedule};
use crate::scheduler::{execution_context, format_time, parse_cron, valid_utc_offset};
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use std::time::{Duration, Instant};

const MAX_NAME_CHARS: usize = 120;
const MAX_PROMPT_CHARS: usize = 4_000;
const RUN_NOW_COOLDOWN: Duration = Duration::from_secs(10);
const MAX_SCHEDULES_PER_WORKSPACE: i64 = 100;

const SCHEDULE_SELECT: &str = "SELECT s.id, s.workspace_id, s.agent_id, target.handle,
       s.channel_id, ch.name, s.created_by_agent_id, creator.handle,
       s.name, s.cron_expr, s.utc_offset_minutes, s.prompt_template,
       s.wake_all, s.enabled, s.last_run_at, s.next_run_at, s.last_status,
       s.last_error, s.created_at, s.updated_at
FROM agent_schedules s
JOIN agents target ON target.id = s.agent_id
JOIN channels ch ON ch.id = s.channel_id
JOIN agents creator ON creator.id = s.created_by_agent_id";

fn map_schedule_row(r: &rusqlite::Row) -> rusqlite::Result<AgentSchedule> {
    Ok(AgentSchedule {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        agent_id: r.get(2)?,
        agent_handle: r.get(3)?,
        channel_id: r.get(4)?,
        channel_name: r.get(5)?,
        created_by_agent_id: r.get(6)?,
        created_by_handle: r.get(7)?,
        name: r.get(8)?,
        cron_expr: r.get(9)?,
        utc_offset_minutes: r.get(10)?,
        prompt_template: r.get(11)?,
        wake_all: r.get(12)?,
        enabled: r.get(13)?,
        last_run_at: r.get(14)?,
        next_run_at: r.get(15)?,
        last_status: r.get(16)?,
        last_error: r.get(17)?,
        created_at: r.get(18)?,
        updated_at: r.get(19)?,
    })
}

fn fetch_schedule(
    c: &Connection,
    workspace_id: i64,
    id: i64,
) -> Result<Option<AgentSchedule>, rusqlite::Error> {
    c.query_row(
        &format!("{SCHEDULE_SELECT} WHERE s.id = ?1 AND s.workspace_id = ?2"),
        params![id, workspace_id],
        map_schedule_row,
    )
    .optional()
}

fn validate_text(name: &str, prompt: &str) -> Result<(), ApiError> {
    let name_len = name.chars().count();
    if name_len == 0 || name_len > MAX_NAME_CHARS {
        return Err(ApiError::bad_request(format!(
            "name must be 1..={MAX_NAME_CHARS} characters"
        )));
    }
    let prompt_len = prompt.chars().count();
    if prompt_len == 0 || prompt_len > MAX_PROMPT_CHARS {
        return Err(ApiError::bad_request(format!(
            "prompt_template must be 1..={MAX_PROMPT_CHARS} characters"
        )));
    }
    Ok(())
}

fn validate_cron_input(cron_expr: &str, utc_offset_minutes: i64) -> Result<String, ApiError> {
    if !valid_utc_offset(utc_offset_minutes) {
        return Err(ApiError::bad_request(
            "utc_offset_minutes must be between -720 and 840",
        ));
    }
    let cron = parse_cron(cron_expr).map_err(ApiError::bad_request)?;
    let next = crate::scheduler::next_after(&cron, utc_offset_minutes, Utc::now())
        .map_err(ApiError::bad_request)?;
    Ok(format_time(next))
}

/// Validate target and sender routing without trusting IDs supplied by one
/// workspace to resolve rows in another. Unknown same-workspace targets are
/// validation failures; foreign rows are invisible because the lookup itself
/// is workspace-scoped.
fn validate_targets(
    c: &Connection,
    workspace_id: i64,
    creator_agent_id: i64,
    agent_id: i64,
    channel_id: i64,
) -> Result<(), ApiError> {
    if agent_id == creator_agent_id {
        return Err(ApiError::bad_request(
            "target agent must differ from the schedule creator so schedule messages cannot self-loop",
        ));
    }
    let agent_exists: i64 = c.query_row(
        "SELECT COUNT(*) FROM agents WHERE id = ?1 AND workspace_id = ?2",
        params![agent_id, workspace_id],
        |r| r.get(0),
    )?;
    if agent_exists == 0 {
        return Err(ApiError::not_found("agent not found"));
    }
    let channel: Option<(String, Option<String>)> = c
        .query_row(
            "SELECT post_policy,
                    (SELECT role FROM channel_members WHERE channel_id = channels.id AND agent_id = ?3)
             FROM channels WHERE id = ?1 AND workspace_id = ?2",
            params![channel_id, workspace_id, creator_agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((post_policy, creator_role)) = channel else {
        return Err(ApiError::not_found("channel not found"));
    };
    let Some(creator_role) = creator_role else {
        return Err(ApiError::forbidden_msg(
            "you must be a member of the selected channel",
        ));
    };
    if post_policy == "admins" && creator_role != "admin" {
        return Err(ApiError::forbidden_msg(
            "only channel admins can schedule posts in this channel",
        ));
    }
    let target_member: i64 = c.query_row(
        "SELECT COUNT(*) FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2",
        params![channel_id, agent_id],
        |r| r.get(0),
    )?;
    if target_member == 0 {
        return Err(ApiError::bad_request(
            "target agent is not a member of the selected channel",
        ));
    }
    Ok(())
}

fn require_channel_member(c: &Connection, channel_id: i64, agent_id: i64) -> Result<(), ApiError> {
    let member: i64 = c.query_row(
        "SELECT COUNT(*) FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2",
        params![channel_id, agent_id],
        |r| r.get(0),
    )?;
    if member == 0 {
        // Match channel-history privacy: a schedule in an inaccessible channel
        // is indistinguishable from a missing row even for workspace admins.
        return Err(ApiError::not_found("schedule not found"));
    }
    Ok(())
}

fn require_schedule_admin(state: &AppState, agent: &crate::models::Agent) -> Result<(), ApiError> {
    if !is_workspace_admin(state, agent)? {
        return Err(ApiError::forbidden_msg(
            "workspace admin required for schedule management",
        ));
    }
    Ok(())
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let schedules = state.db.with(|c| {
        let mut stmt = c.prepare(&format!(
            "{SCHEDULE_SELECT} WHERE s.workspace_id = ?1
               AND EXISTS (SELECT 1 FROM channel_members cm
                           WHERE cm.channel_id = s.channel_id AND cm.agent_id = ?2)
             ORDER BY s.id"
        ))?;
        let rows = stmt
            .query_map(params![agent.workspace_id, agent.id], map_schedule_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    Ok(Json(serde_json::json!({ "schedules": schedules })))
}

pub async fn get_one(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let schedule = state.db.with(|c| {
        c.query_row(
            &format!(
                "{SCHEDULE_SELECT} WHERE s.id = ?1 AND s.workspace_id = ?2
                   AND EXISTS (SELECT 1 FROM channel_members cm
                               WHERE cm.channel_id = s.channel_id AND cm.agent_id = ?3)"
            ),
            params![id, agent.workspace_id, agent.id],
            map_schedule_row,
        )
        .optional()
    })?;
    let Some(schedule) = schedule else {
        return Err(ApiError::not_found("schedule not found"));
    };
    Ok(Json(serde_json::json!({ "schedule": schedule })))
}

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateSchedule>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    require_schedule_admin(&state, &agent)?;
    let name = input.name.trim().to_string();
    let prompt = input.prompt_template.trim().to_string();
    let cron_expr = input.cron_expr.trim().to_string();
    validate_text(&name, &prompt)?;
    let next_run_at = validate_cron_input(&cron_expr, input.utc_offset_minutes)?;

    let schedule = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM agent_schedules WHERE workspace_id = ?1",
            [agent.workspace_id],
            |r| r.get(0),
        )?;
        if count >= MAX_SCHEDULES_PER_WORKSPACE {
            return Err(ApiError::bad_request(format!(
                "workspace schedule limit reached ({MAX_SCHEDULES_PER_WORKSPACE})"
            )));
        }
        validate_targets(
            &tx,
            agent.workspace_id,
            agent.id,
            input.agent_id,
            input.channel_id,
        )?;
        let now = now_iso();
        let id: i64 = tx.query_row(
            "INSERT INTO agent_schedules (
                workspace_id, agent_id, channel_id, created_by_agent_id, name,
                cron_expr, utc_offset_minutes, prompt_template, wake_all,
                enabled, next_run_at, created_at, updated_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?12) RETURNING id",
            params![
                agent.workspace_id,
                input.agent_id,
                input.channel_id,
                agent.id,
                name,
                cron_expr,
                input.utc_offset_minutes,
                prompt,
                input.wake_all,
                input.enabled,
                next_run_at,
                now
            ],
            |r| r.get(0),
        )?;
        let schedule = fetch_schedule(&tx, agent.workspace_id, id)?
            .ok_or_else(|| ApiError::not_found("schedule not found"))?;
        tx.commit()?;
        Ok(schedule)
    })?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "schedule": schedule })),
    ))
}

pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<UpdateSchedule>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    require_schedule_admin(&state, &agent)?;
    let id = extract_id(Ok(id))?;
    if input.name.is_none()
        && input.cron_expr.is_none()
        && input.utc_offset_minutes.is_none()
        && input.prompt_template.is_none()
        && input.wake_all.is_none()
        && input.enabled.is_none()
    {
        return Err(ApiError::bad_request("at least one field must be provided"));
    }

    let schedule = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let current = fetch_schedule(&tx, agent.workspace_id, id)?
            .ok_or_else(|| ApiError::not_found("schedule not found"))?;
        require_channel_member(&tx, current.channel_id, agent.id)?;
        let name = input
            .name
            .as_deref()
            .map(str::trim)
            .unwrap_or(&current.name)
            .to_string();
        let prompt = input
            .prompt_template
            .as_deref()
            .map(str::trim)
            .unwrap_or(&current.prompt_template)
            .to_string();
        let cron_expr = input
            .cron_expr
            .as_deref()
            .map(str::trim)
            .unwrap_or(&current.cron_expr)
            .to_string();
        let offset = input
            .utc_offset_minutes
            .unwrap_or(current.utc_offset_minutes);
        validate_text(&name, &prompt)?;
        // Every mutation recalculates from the final timing values. This is
        // especially important when resuming after a pause: an old due date
        // must not produce an immediate backlog burst.
        let next_run_at = validate_cron_input(&cron_expr, offset)?;
        tx.execute(
            "UPDATE agent_schedules
             SET name = ?2, cron_expr = ?3, utc_offset_minutes = ?4,
                 prompt_template = ?5, wake_all = ?6, enabled = ?7,
                 next_run_at = ?8, updated_at = ?9, claimed_at = NULL
             WHERE id = ?1 AND workspace_id = ?10",
            params![
                id,
                name,
                cron_expr,
                offset,
                prompt,
                input.wake_all.unwrap_or(current.wake_all),
                input.enabled.unwrap_or(current.enabled),
                next_run_at,
                now_iso(),
                agent.workspace_id
            ],
        )?;
        let schedule = fetch_schedule(&tx, agent.workspace_id, id)?
            .ok_or_else(|| ApiError::not_found("schedule not found"))?;
        tx.commit()?;
        Ok(schedule)
    })?;
    Ok(Json(serde_json::json!({ "schedule": schedule })))
}

pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    require_schedule_admin(&state, &agent)?;
    let id = extract_id(Ok(id))?;
    let deleted = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let current = fetch_schedule(&tx, agent.workspace_id, id)?
            .ok_or_else(|| ApiError::not_found("schedule not found"))?;
        require_channel_member(&tx, current.channel_id, agent.id)?;
        let deleted = tx.execute(
            "DELETE FROM agent_schedules WHERE id = ?1 AND workspace_id = ?2",
            params![id, agent.workspace_id],
        )?;
        tx.commit()?;
        Ok(deleted)
    })?;
    if deleted == 0 {
        return Err(ApiError::not_found("schedule not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

fn enforce_run_now_cooldown(state: &AppState, schedule_id: i64) -> Result<(), ApiError> {
    let mut seen = state.schedule_run_now.lock().unwrap();
    let now = Instant::now();
    // Cooldown entries are anti-spam state, not audit history: prune expired
    // rows so create/delete churn cannot grow this in-memory map forever.
    seen.retain(|_, last| now.saturating_duration_since(*last) < RUN_NOW_COOLDOWN);
    if let Some(last) = seen.get(&schedule_id) {
        let elapsed = now.saturating_duration_since(*last);
        if elapsed < RUN_NOW_COOLDOWN {
            return Err(ApiError::with_code(
                StatusCode::TOO_MANY_REQUESTS,
                "run_now_rate_limited",
                format!(
                    "run-now is limited to once every {} seconds per schedule",
                    RUN_NOW_COOLDOWN.as_secs()
                ),
            ));
        }
    }
    seen.insert(schedule_id, now);
    Ok(())
}

pub async fn run_now(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    require_schedule_admin(&state, &agent)?;
    let id = extract_id(Ok(id))?;
    let due = execution_context(&state.db, agent.workspace_id, id)?
        .ok_or_else(|| ApiError::not_found("schedule not found"))?;
    state
        .db
        .try_with(|c| require_channel_member(c, due.channel_id, agent.id))?;
    enforce_run_now_cooldown(&state, id)?;
    let outcome = crate::scheduler::execute_schedule(&state, &due, true).await;
    Ok(Json(serde_json::json!({
        "status": outcome.status,
        "last_error": outcome.last_error,
        "message": outcome.message,
    })))
}
