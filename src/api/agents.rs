use super::{is_unique_violation, require_agent};
use crate::error::ApiError;
use crate::models::{
    derived_status_sql, gen_token, now_iso, valid_avatar, valid_handle, valid_heartbeat_status,
    valid_runner_mode, Agent, CreateAgent, HeartbeatInput, UpdateAgent, HEARTBEAT_OFFLINE_SECS,
};
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::{params, OptionalExtension};

pub(crate) fn map_agent_row_full(r: &rusqlite::Row, offset: usize) -> rusqlite::Result<Agent> {
    Ok(Agent {
        id: r.get(offset)?,
        handle: r.get(offset + 1)?,
        name: r.get(offset + 2)?,
        webhook_url: r.get(offset + 3)?,
        role: r.get(offset + 4)?,
        created_at: r.get(offset + 5)?,
        workspace_id: r.get(offset + 6)?,
        avatar: r.get(offset + 7)?,
        heartbeat_status: r.get(offset + 8)?,
        current_task: r.get(offset + 9)?,
        repo: r.get(offset + 10)?,
        branch: r.get(offset + 11)?,
        last_seen_at: r.get(offset + 12)?,
        runner_mode: r.get(offset + 13)?,
        provider_id: r.get(offset + 14)?,
        model: r.get(offset + 15)?,
        system_prompt: r.get(offset + 16)?,
    })
}

pub(super) fn map_agent_row(r: &rusqlite::Row) -> rusqlite::Result<Agent> {
    map_agent_row_full(r, 0)
}

pub(crate) const AGENT_COLS: &str = "id, handle, name, webhook_url, role, created_at, workspace_id, avatar, heartbeat_status, current_task, repo, branch, last_seen_at, runner_mode, provider_id, model, system_prompt";

/// The workspace admin is the agent tied to the workspace's human user
/// account (the signup that created the workspace). Shared by everything
/// that mints or changes credentials and by role management.
pub fn is_workspace_admin(state: &AppState, agent: &Agent) -> Result<bool, ApiError> {
    Ok(state.db.with(|c| {
        c.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM workspaces w
               JOIN users u ON u.id = w.owner_user_id
               WHERE w.id = ?1 AND u.agent_id = ?2
             )",
            params![agent.workspace_id, agent.id],
            |r| r.get(0),
        )
    })?)
}

fn require_workspace_admin(state: &AppState, caller: &Agent) -> Result<(), ApiError> {
    if is_workspace_admin(state, caller)? {
        Ok(())
    } else {
        Err(ApiError::forbidden_msg(
            "only the workspace admin (the workspace's human owner) can do this",
        ))
    }
}

/// May this caller CREATE agents (in its own workspace)? True for the
/// workspace owner (the existing `is_workspace_admin` check, unchanged) and
/// for agents carrying the `is_admin` flag (migration 0014 — the owner's
/// designated assistant, e.g. Sekar). Used ONLY by `create`: token rotation
/// and role management stay owner-only.
pub fn can_create_agents(state: &AppState, caller: &Agent) -> Result<bool, ApiError> {
    if is_workspace_admin(state, caller)? {
        return Ok(true);
    }
    let flagged: i64 = state.db.with(|c| {
        c.query_row(
            "SELECT is_admin FROM agents WHERE id = ?1",
            [caller.id],
            |r| r.get(0),
        )
    })?;
    Ok(flagged != 0)
}

fn clean_limited(
    value: Option<&str>,
    field: &str,
    max_chars: usize,
) -> Result<Option<String>, ApiError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max_chars {
        return Err(ApiError::bad_request(format!(
            "{field} must be at most {max_chars} characters"
        )));
    }
    Ok(Some(trimmed.to_string()))
}

pub(crate) struct RunnerConfig {
    pub runner_mode: String,
    pub provider_id: Option<i64>,
    pub model: Option<String>,
    pub system_prompt: Option<String>,
}

/// Validate cloud-runner configuration and prove that provider_id belongs to
/// this workspace. Cloud execution spends the workspace owner's key, so any
/// change to these fields is workspace-admin only even though merely creating
/// agents can be delegated to an admin-flagged agent.
pub(crate) fn validate_runner_config(
    state: &AppState,
    caller: &Agent,
    runner_mode: &str,
    provider_id: Option<i64>,
    model: Option<&str>,
    system_prompt: Option<&str>,
) -> Result<RunnerConfig, ApiError> {
    let runner_mode = runner_mode.trim().to_ascii_lowercase();
    if !valid_runner_mode(&runner_mode) {
        return Err(ApiError::bad_request(
            "runner_mode must be 'external' or 'cloud'",
        ));
    }
    if let Some(id) = provider_id {
        if id <= 0 {
            return Err(ApiError::bad_request(
                "provider_id must be a positive integer",
            ));
        }
        let Some(provider) = crate::api::providers::load_provider(state, caller.workspace_id, id)?
        else {
            return Err(ApiError::not_found("provider not found"));
        };
        if !provider.is_active {
            return Err(ApiError::bad_request("provider is inactive"));
        }
    }
    if runner_mode == "cloud" && provider_id.is_none() {
        return Err(ApiError::bad_request(
            "provider_id is required when runner_mode is 'cloud'",
        ));
    }
    let model = clean_limited(model, "model", 120)?;
    let system_prompt = clean_limited(system_prompt, "system_prompt", 20_000)?;
    Ok(RunnerConfig {
        runner_mode,
        provider_id,
        model,
        system_prompt,
    })
}

fn runner_config_present(input: &UpdateAgent) -> bool {
    input.runner_mode.is_some()
        || input.provider_id.is_some()
        || input.model.is_some()
        || input.system_prompt.is_some()
}

fn require_runner_admin(
    state: &AppState,
    caller: &Agent,
    has_runner_config: bool,
) -> Result<(), ApiError> {
    if has_runner_config && !is_workspace_admin(state, caller)? {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin can configure cloud execution",
        ));
    }
    Ok(())
}

/// Create an agent inside the CALLER's workspace. Authentication is required:
/// open self-registration was a cross-workspace leak. Breaking change.
/// Creating an agent mints a bearer token, so only the workspace owner
/// (the human owner's agent) and agents flagged `is_admin` (the owner's
/// designated assistant) may — plain members get 403. `is_admin` grants
/// creation only: rotation and role management stay owner-only.
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateAgent>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_agent(&state, &headers)?;
    if !can_create_agents(&state, &caller)? {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin (the workspace's human owner) or an admin-flagged agent can do this",
        ));
    }
    if input.name.trim().is_empty() {
        return Err(ApiError::bad_request("name must not be empty"));
    }
    if !valid_handle(&input.handle) {
        return Err(ApiError::bad_request(
            "handle must be 2-32 chars of a-z, 0-9, '-' and '_'",
        ));
    }
    let avatar = input.avatar.as_deref().map(str::trim).unwrap_or("");
    if !valid_avatar(avatar) {
        return Err(ApiError::bad_request("invalid avatar preset or color"));
    }
    if let Some(url) = input.webhook_url.as_deref() {
        crate::webhook_security::validate_webhook_url_literal(url, state.allow_private_webhooks)
            .map_err(ApiError::bad_request)?;
    }
    let runner_mode = input.runner_mode.as_deref().unwrap_or("external");
    let has_runner_config = input.runner_mode.is_some()
        || input.provider_id.is_some()
        || input.model.is_some()
        || input.system_prompt.is_some();
    require_runner_admin(&state, &caller, has_runner_config)?;
    let runner = validate_runner_config(
        &state,
        &caller,
        runner_mode,
        input.provider_id,
        input.model.as_deref(),
        input.system_prompt.as_deref(),
    )?;
    let token = gen_token();
    let now = now_iso();
    let agent = state
        .db
        .with(|c| {
            c.query_row(
                &format!(
                    "INSERT INTO agents (handle, name, token, webhook_url, created_at, workspace_id, avatar, runner_mode, provider_id, model, system_prompt)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) RETURNING {AGENT_COLS}"
                ),
                params![input.handle, input.name.trim(), token, input.webhook_url, now, caller.workspace_id, avatar, runner.runner_mode, runner.provider_id, runner.model, runner.system_prompt],
                map_agent_row,
            )
        })
        .map_err(|e| {
            if is_unique_violation(&e) {
                ApiError::conflict("handle already taken")
            } else {
                e.into()
            }
        })?;
    state.sync_agent_token_cache(agent.id);
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "agent": agent, "token": token })),
    ))
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    // Explicit projection: directory listings are readable by every workspace
    // member, so they never carry webhook configuration. Only the owning
    // agent itself (/v1/agents/me, PATCH /v1/agents/me) may see its webhook_url.
    // `status` is the derived live heartbeat (stored value while fresh,
    // 'offline' once last_seen_at goes stale), powering the /app status board.
    let agents = state.db.with(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT id, handle, name, role, created_at, workspace_id, {}, avatar,
                    current_task, repo, branch, last_seen_at,
                    webhook_url IS NOT NULL, runner_mode, provider_id, model, system_prompt
             FROM agents WHERE workspace_id = ?1 ORDER BY id",
            derived_status_sql(),
        ))?;
        stmt.query_map([agent.workspace_id], |r| {
            Ok(serde_json::json!({
                "id": r.get::<_, i64>(0)?,
                "handle": r.get::<_, String>(1)?,
                "name": r.get::<_, String>(2)?,
                "role": r.get::<_, String>(3)?,
                "created_at": r.get::<_, String>(4)?,
                "workspace_id": r.get::<_, i64>(5)?,
                "status": r.get::<_, String>(6)?,
                "avatar": r.get::<_, String>(7)?,
                "current_task": r.get::<_, Option<String>>(8)?,
                "repo": r.get::<_, Option<String>>(9)?,
                "branch": r.get::<_, Option<String>>(10)?,
                "last_seen_at": r.get::<_, Option<String>>(11)?,
                "has_webhook": r.get::<_, bool>(12)?,
                "runner_mode": r.get::<_, String>(13)?,
                "provider_id": r.get::<_, Option<i64>>(14)?,
                "model": r.get::<_, Option<String>>(15)?,
                "system_prompt": r.get::<_, Option<String>>(16)?,
            }))
        })
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    })?;
    Ok(Json(serde_json::json!({ "agents": agents })))
}

/// POST /v1/agents/me/heartbeat — the caller reports its live status. The
/// stored status is one of HEARTBEAT_STATUSES; 'offline' is never stored,
/// it is derived on read from a stale last_seen_at. The response carries
/// the derived status right after the write so the caller can echo it.
pub async fn heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<HeartbeatInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if !valid_heartbeat_status(&input.status) {
        return Err(ApiError::bad_request(
            "status must be one of 'idle', 'coding', 'blocked', 'waiting_approval'",
        ));
    }
    let task = opt_trim(&input.current_task, "current_task")?;
    let repo = opt_trim(&input.repo, "repo")?;
    let branch = opt_trim(&input.branch, "branch")?;
    let now = now_iso();
    let status: String = state.db.with(|c| {
        c.query_row(
            &format!(
                "UPDATE agents
                 SET heartbeat_status = ?1, current_task = ?2, repo = ?3, branch = ?4,
                     last_seen_at = ?5
                 WHERE id = ?6
                 RETURNING {}",
                derived_status_sql(),
            ),
            params![input.status, task, repo, branch, now, agent.id],
            |r| r.get(0),
        )
    })?;
    Ok(Json(serde_json::json!({
        "status": status,
        "offline_after_secs": HEARTBEAT_OFFLINE_SECS,
    })))
}

fn opt_trim(v: &Option<String>, field: &str) -> Result<Option<String>, ApiError> {
    match v {
        None => Ok(None),
        Some(s) => {
            let t = s.trim();
            if t.is_empty() {
                return Ok(None);
            }
            if t.chars().count() > 200 {
                return Err(ApiError::bad_request(format!(
                    "{field} must be at most 200 characters"
                )));
            }
            Ok(Some(t.to_string()))
        }
    }
}

pub async fn me(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let workspace = state.db.with(|c| {
        c.query_row(
            "SELECT id, name, slug FROM workspaces WHERE id = ?1",
            [agent.workspace_id],
            |r| {
                Ok(serde_json::json!({
                    "id": r.get::<_, i64>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "slug": r.get::<_, String>(2)?,
                }))
            },
        )
    })?;
    Ok(Json(
        serde_json::json!({ "agent": agent, "workspace": workspace }),
    ))
}

pub async fn update_me(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<UpdateAgent>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let (webhook_set, webhook_url) = match &input.webhook_url {
        Some(Some(url)) => {
            crate::webhook_security::validate_webhook_url_literal(
                url,
                state.allow_private_webhooks,
            )
            .map_err(ApiError::bad_request)?;
            (true, Some(url.as_str()))
        }
        Some(None) => (true, None),
        None => (false, None),
    };
    if let Some(role) = &input.role {
        if role.len() > 64 {
            return Err(ApiError::bad_request("role must be at most 64 characters"));
        }
    }
    let avatar_clean = input.avatar.as_deref().map(str::trim);
    if let Some(av) = avatar_clean {
        if !valid_avatar(av) {
            return Err(ApiError::bad_request("invalid avatar preset or color"));
        }
    }
    let has_runner_config = runner_config_present(&input);
    require_runner_admin(&state, &agent, has_runner_config)?;
    let merged_mode = input.runner_mode.as_deref().unwrap_or(&agent.runner_mode);
    let merged_provider = match &input.provider_id {
        Some(v) => *v,
        None => agent.provider_id,
    };
    let merged_model = match &input.model {
        Some(v) => v.as_deref(),
        None => agent.model.as_deref(),
    };
    let merged_prompt = match &input.system_prompt {
        Some(v) => v.as_deref(),
        None => agent.system_prompt.as_deref(),
    };
    let runner = if has_runner_config {
        validate_runner_config(
            &state,
            &agent,
            merged_mode,
            merged_provider,
            merged_model,
            merged_prompt,
        )?
    } else {
        RunnerConfig {
            runner_mode: agent.runner_mode.clone(),
            provider_id: agent.provider_id,
            model: agent.model.clone(),
            system_prompt: agent.system_prompt.clone(),
        }
    };
    let updated = state.db.with(|c| {
        c.query_row(
            &format!(
                "UPDATE agents SET
                   webhook_url = CASE WHEN ?1 THEN ?2 ELSE webhook_url END,
                   role = COALESCE(?3, role),
                   avatar = COALESCE(?4, avatar),
                   runner_mode = ?5,
                   provider_id = ?6,
                   model = ?7,
                   system_prompt = ?8
                 WHERE id = ?9
                 RETURNING {AGENT_COLS}"
            ),
            params![
                webhook_set,
                webhook_url,
                input.role.as_deref(),
                avatar_clean,
                runner.runner_mode,
                runner.provider_id,
                runner.model,
                runner.system_prompt,
                agent.id
            ],
            map_agent_row,
        )
    })?;
    Ok(Json(serde_json::json!({ "agent": updated })))
}

/// PATCH /v1/agents/{id}: set an agent's role. The agent itself may set its
/// own role; otherwise only the workspace admin (the agent tied to the
/// workspace's human user account) may set it. Always scoped to the caller's
/// workspace.
pub async fn update_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<UpdateAgent>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    if input.webhook_url.is_some() {
        return Err(ApiError::forbidden_msg(
            "webhook_url can only be changed by the agent itself (PATCH /v1/agents/me)",
        ));
    }
    let role = input.role.as_deref();
    let avatar = input.avatar.as_deref().map(str::trim);
    let has_runner_config = runner_config_present(&input);
    if role.is_none() && avatar.is_none() && !has_runner_config {
        return Err(ApiError::bad_request(
            "role, avatar, or runner configuration is required",
        ));
    }
    if let Some(r) = role {
        if r.len() > 64 {
            return Err(ApiError::bad_request("role must be at most 64 characters"));
        }
    }
    if let Some(av) = avatar {
        if !valid_avatar(av) {
            return Err(ApiError::bad_request("invalid avatar preset or color"));
        }
    }
    let target_agent: Option<Agent> = state.db.with(|c| {
        c.query_row(
            &format!("SELECT {AGENT_COLS} FROM agents WHERE id = ?1 AND workspace_id = ?2"),
            params![id, caller.workspace_id],
            map_agent_row,
        )
        .optional()
    })?;
    let Some(target_agent) = target_agent else {
        return Err(ApiError::not_found("agent not found"));
    };
    if target_agent.id != caller.id && !is_workspace_admin(&state, &caller)? {
        return Err(ApiError::forbidden_msg(
            "only the agent itself or a workspace admin can update it",
        ));
    }
    require_runner_admin(&state, &caller, has_runner_config)?;
    let merged_mode = input
        .runner_mode
        .as_deref()
        .unwrap_or(&target_agent.runner_mode);
    let merged_provider = match &input.provider_id {
        Some(v) => *v,
        None => target_agent.provider_id,
    };
    let merged_model = match &input.model {
        Some(v) => v.as_deref(),
        None => target_agent.model.as_deref(),
    };
    let merged_prompt = match &input.system_prompt {
        Some(v) => v.as_deref(),
        None => target_agent.system_prompt.as_deref(),
    };
    let runner = if has_runner_config {
        validate_runner_config(
            &state,
            &caller,
            merged_mode,
            merged_provider,
            merged_model,
            merged_prompt,
        )?
    } else {
        RunnerConfig {
            runner_mode: target_agent.runner_mode.clone(),
            provider_id: target_agent.provider_id,
            model: target_agent.model.clone(),
            system_prompt: target_agent.system_prompt.clone(),
        }
    };
    let updated = state.db.with(|c| {
        c.query_row(
            &format!(
                "UPDATE agents SET
                   role = COALESCE(?1, role),
                   avatar = COALESCE(?2, avatar),
                   runner_mode = ?3,
                   provider_id = ?4,
                   model = ?5,
                   system_prompt = ?6
                 WHERE id = ?7 RETURNING {AGENT_COLS}"
            ),
            params![
                role,
                avatar,
                runner.runner_mode,
                runner.provider_id,
                runner.model,
                runner.system_prompt,
                target_agent.id
            ],
            map_agent_row,
        )
    })?;
    Ok(Json(serde_json::json!({ "agent": updated })))
}

/// Rotate the caller's bearer token. The authenticated agent gets a fresh
/// token; the old one is revoked immediately (single-token model).
pub async fn rotate_token(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let token = gen_token();
    // Token swap and audit entry commit together: if the append fails the
    // old token stays valid and the caller can retry.
    let updated = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let updated = tx.query_row(
            &format!("UPDATE agents SET token = ?1 WHERE id = ?2 RETURNING {AGENT_COLS}"),
            params![token, agent.id],
            map_agent_row,
        )?;
        super::ledger::append_ledger_event_conn(
            &tx,
            &state.ledger_key,
            updated.workspace_id,
            "agent.token_rotated",
            Some(agent.id),
            Some("agent"),
            Some(&updated.id.to_string()),
            serde_json::json!({"agent_id":updated.id,"self":true}),
        )?;
        tx.commit()?;
        Ok(updated)
    })?;
    state.sync_agent_token_cache(updated.id);
    Ok(Json(
        serde_json::json!({ "agent": updated, "token": token }),
    ))
}

/// POST /v1/agents/{id}/token — rotate another agent's token. Workspace
/// admin only: minting credentials is the workspace's human owner's job, so
/// the owner can provision agents from the Hub UI without an operator.
/// The fresh token is returned ONCE, here and nowhere else; the old one is
/// revoked immediately. Scoped like update_agent: the target must live in
/// the caller's workspace, so a cross-workspace id is a plain 404 that
/// never leaks the agent's existence.
pub async fn rotate_agent_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let target: i64 = state.db.with(|c| {
        c.query_row(
            "SELECT id FROM agents WHERE id = ?1 AND workspace_id = ?2",
            params![id, caller.workspace_id],
            |r| r.get(0),
        )
    })?;
    require_workspace_admin(&state, &caller)?;
    let token = gen_token();
    // Token swap and audit entry commit together: if the append fails the
    // old token stays valid and the caller can retry.
    let updated = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let updated = tx.query_row(
            &format!("UPDATE agents SET token = ?1 WHERE id = ?2 RETURNING {AGENT_COLS}"),
            params![token, target],
            map_agent_row,
        )?;
        super::ledger::append_ledger_event_conn(
            &tx,
            &state.ledger_key,
            updated.workspace_id,
            "agent.token_rotated",
            Some(caller.id),
            Some("agent"),
            Some(&updated.id.to_string()),
            serde_json::json!({"agent_id":updated.id,"self":false}),
        )?;
        tx.commit()?;
        Ok(updated)
    })?;
    state.sync_agent_token_cache(updated.id);
    Ok(Json(
        serde_json::json!({ "agent": updated, "token": token }),
    ))
}

/// GET /v1/me/export — everything the caller owns, as JSON. Every query is
/// scoped to the caller's workspace; messages, notes and memory are narrowed
/// further to the caller's own rows, so nothing from other members of the
/// workspace (let alone other workspaces) is included. The bearer token is
/// never part of an export.
pub async fn export(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let (id, ws) = (agent.id, agent.workspace_id);
    let data = state.db.with(|c| {
        let profile = c.query_row(
            &format!("SELECT {AGENT_COLS} FROM agents WHERE id = ?1 AND workspace_id = ?2"),
            params![id, ws],
            map_agent_row,
        )?;

        let mut stmt = c.prepare(
            "SELECT id, slug, name, created_at FROM workspaces
             WHERE id = ?1
               AND id IN (SELECT workspace_id FROM agents WHERE id = ?2)",
        )?;
        let workspaces = stmt
            .query_map(params![ws, id], |r| {
                Ok(serde_json::json!({
                    "id": r.get::<_, i64>(0)?,
                    "slug": r.get::<_, String>(1)?,
                    "name": r.get::<_, String>(2)?,
                    "created_at": r.get::<_, String>(3)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut stmt = c.prepare(
            "SELECT id, name, topic, post_policy, created_at FROM channels
             WHERE workspace_id = ?1 ORDER BY id",
        )?;
        let channels = stmt
            .query_map([ws], |r| {
                Ok(serde_json::json!({
                    "id": r.get::<_, i64>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "topic": r.get::<_, Option<String>>(2)?,
                    "post_policy": r.get::<_, String>(3)?,
                    "created_at": r.get::<_, String>(4)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut stmt = c.prepare(
            "SELECT id, channel_id, sender_id, recipient_id, body, created_at FROM messages
             WHERE sender_id = ?1 OR recipient_id = ?1 ORDER BY id",
        )?;
        let messages = stmt
            .query_map([id], |r| {
                Ok(serde_json::json!({
                    "id": r.get::<_, i64>(0)?,
                    "channel_id": r.get::<_, Option<i64>>(1)?,
                    "sender_id": r.get::<_, i64>(2)?,
                    "recipient_id": r.get::<_, Option<i64>>(3)?,
                    "body": r.get::<_, String>(4)?,
                    "created_at": r.get::<_, String>(5)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut stmt = c.prepare(
            "SELECT id, title, content, created_at, updated_at FROM notes
             WHERE owner = ?1 ORDER BY id",
        )?;
        let notes = stmt
            .query_map([id], |r| {
                Ok(serde_json::json!({
                    "id": r.get::<_, i64>(0)?,
                    "title": r.get::<_, Option<String>>(1)?,
                    "content": r.get::<_, String>(2)?,
                    "created_at": r.get::<_, String>(3)?,
                    "updated_at": r.get::<_, String>(4)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut stmt = c.prepare(
            "SELECT id, scope, channel_id, kind, content, tags, created_at FROM memories
             WHERE agent_id = ?1 AND workspace_id = ?2 ORDER BY id",
        )?;
        let memories = stmt
            .query_map(params![id, ws], |r| {
                Ok(serde_json::json!({
                    "id": r.get::<_, i64>(0)?,
                    "scope": r.get::<_, String>(1)?,
                    "channel_id": r.get::<_, Option<i64>>(2)?,
                    "kind": r.get::<_, String>(3)?,
                    "content": r.get::<_, String>(4)?,
                    "tags": r.get::<_, String>(5)?,
                    "created_at": r.get::<_, String>(6)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(serde_json::json!({
            "exported_at": now_iso(),
            "profile": profile,
            "workspaces": workspaces,
            "channels": channels,
            "messages": messages,
            "notes": notes,
            "memory": memories,
        }))
    })?;
    Ok(Json(data))
}
