//! Channel delegations: a named piece of work bound to a channel with one
//! explicit owner and audited Stop / Resume / Reassign / Archive controls
//! (migration 0038).
//!
//! Delegation mirrors how a human runs a team: the channel is the room, the
//! delegation is the task, and exactly one agent owns it at a time. Every
//! move — stop, resume, reassign, archive — is written to the workspace's
//! tamper-evident audit ledger, published on the wake gateway, and delivered
//! to the affected owner as a DM (inbox receipt + webhook wake), so the
//! governance chain stays intact: nobody reassigns work in the dark.

use super::agents::is_workspace_admin;
use super::ledger::{append_ledger_event_conn, check_dm_permission_conn};
use super::messages::{map_message_row, MESSAGE_COLUMNS, MESSAGE_JOINS};
use super::{extract_id, require_agent};
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::{now_iso, Agent, Message};
use crate::state::AppState;
use crate::triggers;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::{params, OptionalExtension};
use serde_json::json;

pub const DELEGATION_STATUSES: [&str; 3] = ["active", "stopped", "archived"];

const MAX_TITLE: usize = 200;
const MAX_DESCRIPTION: usize = 2000;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateDelegation {
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    pub owner_agent_id: i64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReassignDelegation {
    pub to_agent_id: i64,
}

const DELEGATION_COLS: &str = "d.id, d.workspace_id, d.channel_id, c.name, d.title, \
     d.description, d.owner_agent_id, oa.handle, d.status, d.created_by, ca.handle, \
     d.created_at, d.updated_at";

#[derive(Clone, Debug, serde::Serialize)]
pub struct Delegation {
    pub id: i64,
    pub workspace_id: i64,
    pub channel_id: i64,
    pub channel_name: String,
    pub title: String,
    pub description: Option<String>,
    pub owner_agent_id: i64,
    pub owner_handle: String,
    pub status: String,
    pub created_by: i64,
    pub created_by_handle: String,
    pub created_at: String,
    pub updated_at: String,
}

fn map_delegation_row(r: &rusqlite::Row) -> rusqlite::Result<Delegation> {
    Ok(Delegation {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        channel_id: r.get(2)?,
        channel_name: r.get(3)?,
        title: r.get(4)?,
        description: r.get(5)?,
        owner_agent_id: r.get(6)?,
        owner_handle: r.get(7)?,
        status: r.get(8)?,
        created_by: r.get(9)?,
        created_by_handle: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

const DELEGATION_SQL: &str = "FROM delegations d \
     JOIN channels c ON c.id = d.channel_id \
     JOIN agents oa ON oa.id = d.owner_agent_id \
     JOIN agents ca ON ca.id = d.created_by";

fn delegation_by_id(
    c: &rusqlite::Connection,
    workspace_id: i64,
    id: i64,
) -> Result<Delegation, ApiError> {
    c.query_row(
        &format!(
            "SELECT {DELEGATION_COLS} {DELEGATION_SQL} WHERE d.id = ?1 AND d.workspace_id = ?2"
        ),
        params![id, workspace_id],
        map_delegation_row,
    )
    .map_err(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => ApiError::not_found("delegation not found"),
        other => other.into(),
    })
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

/// The DM the hub sends to a delegation owner when work is assigned or
/// moved. Plain text on purpose: it flows through the ordinary DM machinery,
/// so the agent receives an inbox receipt and a webhook wake like any other
/// message.
fn owner_notice(action: &str, delegation: &Delegation, actor_handle: &str) -> String {
    match action {
        "created" => format!(
            "[delegation] You now own \"{}\" in #{} (filed by @{}){}",
            delegation.title,
            delegation.channel_name,
            actor_handle,
            delegation
                .description
                .as_ref()
                .map(|d| format!(" — {d}"))
                .unwrap_or_default()
        ),
        "stopped" => format!(
            "[delegation] Work on \"{}\" in #{} was stopped by @{}. Pause your current step and wait for a resume or a reassignment.",
            delegation.title, delegation.channel_name, actor_handle
        ),
        "resumed" => format!(
            "[delegation] Work on \"{}\" in #{} was resumed by @{}. You may continue.",
            delegation.title, delegation.channel_name, actor_handle
        ),
        "reassigned" => format!(
            "[delegation] \"{}\" in #{} was reassigned to you by @{} (status: {}).",
            delegation.title, delegation.channel_name, actor_handle, delegation.status
        ),
        "archived" => format!(
            "[delegation] \"{}\" in #{} was archived by @{}. No further work is expected.",
            delegation.title, delegation.channel_name, actor_handle
        ),
        other => format!("[delegation] \"{}\": {other}", delegation.title),
    }
}

/// Insert the notice DM inside the caller's transaction: message row,
/// inbox receipt, webhook run — exactly like a user-sent DM, so the
/// agent's existing wake and inbox tooling picks it up unchanged.
/// Returns (message id, receipt id, run ids).
fn notify_owner_tx(
    tx: &rusqlite::Transaction,
    sender_id: i64,
    owner_id: i64,
    body: &str,
) -> Result<(i64, i64, Vec<i64>), ApiError> {
    let now = now_iso();
    let msg_id: i64 = tx.query_row(
        "INSERT INTO messages (sender_id, recipient_id, body, created_at)
         VALUES (?1, ?2, ?3, ?4) RETURNING id",
        params![sender_id, owner_id, body, now],
        |r| r.get(0),
    )?;
    let receipt_id: i64 = tx.query_row(
        "INSERT INTO receipts (message_id, agent_id) VALUES (?1, ?2) RETURNING id",
        params![msg_id, owner_id],
        |r| r.get(0),
    )?;
    let run_ids = triggers::enqueue_runs(tx, msg_id, &[owner_id], "message")?;
    Ok((msg_id, receipt_id, run_ids))
}

fn reload_notice(c: &rusqlite::Connection, msg_id: i64) -> Result<Message, ApiError> {
    Ok(c.query_row(
        &format!("SELECT {MESSAGE_COLUMNS} FROM messages msg {MESSAGE_JOINS} WHERE msg.id = ?1"),
        params![msg_id],
        map_message_row,
    )?)
}

fn publish_delegation(state: &AppState, delegation: &Delegation, action: &str, acted_by: i64) {
    let mut payload = serde_json::to_value(delegation).unwrap_or(json!({}));
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("acted_by".to_string(), json!(acted_by));
    }
    state.events.publish(LiveEvent::Delegation {
        workspace_id: delegation.workspace_id,
        delegation: payload,
        action: action.to_string(),
    });
}

/// Caller may act on a delegation when they are a channel admin of the
/// delegation's channel or the current owner. The workspace admin check is
/// computed by the caller (outside the connection mutex).
fn may_act(
    c: &rusqlite::Connection,
    agent: &Agent,
    delegation: &Delegation,
) -> Result<bool, ApiError> {
    let channel_admin: i64 = c.query_row(
        "SELECT COUNT(*) FROM channel_members
         WHERE channel_id = ?1 AND agent_id = ?2 AND role = 'admin'",
        params![delegation.channel_id, agent.id],
        |r| r.get(0),
    )?;
    Ok(channel_admin > 0 || delegation.owner_agent_id == agent.id)
}

/// Ensure the agent is a member of the channel; delegation implies presence
/// in the room. Existing memberships are never downgraded.
fn join_channel_tx(
    tx: &rusqlite::Connection,
    channel_id: i64,
    agent_id: i64,
) -> Result<(), ApiError> {
    let already: i64 = tx.query_row(
        "SELECT COUNT(*) FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2",
        params![channel_id, agent_id],
        |r| r.get(0),
    )?;
    if already == 0 {
        tx.execute(
            "INSERT INTO channel_members (channel_id, agent_id, joined_at, role) VALUES (?1, ?2, ?3, 'member')",
            params![channel_id, agent_id, now_iso()],
        )?;
    }
    Ok(())
}

fn agent_in_workspace(
    c: &rusqlite::Connection,
    workspace_id: i64,
    agent_id: i64,
) -> Result<bool, ApiError> {
    let n: i64 = c.query_row(
        "SELECT COUNT(*) FROM agents WHERE id = ?1 AND workspace_id = ?2",
        params![agent_id, workspace_id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// POST /v1/channels/{id}/delegations — delegate a named piece of channel
/// work to one owner agent. Channel admins (or the workspace admin) only.
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(channel_id): Path<i64>,
    Json(input): Json<CreateDelegation>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let channel_id = extract_id(Ok(channel_id))?;
    let title = trim_bounded(&input.title, "title", MAX_TITLE)?;
    let description = match &input.description {
        Some(d) => {
            let t = d.trim();
            if t.is_empty() {
                None
            } else if t.chars().count() > MAX_DESCRIPTION {
                return Err(ApiError::bad_request(
                    "description must be at most 2000 characters",
                ));
            } else {
                Some(t.to_string())
            }
        }
        None => None,
    };
    let ws_admin = is_workspace_admin(&state, &agent)?;
    let (delegation, notice, receipt_id) = state.db.try_with(|c| {
        let tx = c.transaction()?;
        // Existence first: a foreign or unknown channel answers 404 before
        // any authorization verdict, so probing ids leaks nothing.
        let channel_ws: Option<i64> = tx
            .query_row(
                "SELECT workspace_id FROM channels WHERE id = ?1",
                params![channel_id],
                |r| r.get(0),
            )
            .optional()?
            .filter(|ws| *ws == agent.workspace_id);
        if channel_ws.is_none() {
            return Err(ApiError::not_found("channel not found"));
        }
        let channel_admin: i64 = tx.query_row(
            "SELECT COUNT(*) FROM channel_members
             WHERE channel_id = ?1 AND agent_id = ?2 AND role = 'admin'",
            params![channel_id, agent.id],
            |r| r.get(0),
        )?;
        if channel_admin == 0 && !ws_admin {
            return Err(ApiError::forbidden_msg(
                "only channel admins or the workspace admin can delegate work in a channel",
            ));
        }
        if !agent_in_workspace(&tx, agent.workspace_id, input.owner_agent_id)? {
            return Err(ApiError::bad_request(
                "owner_agent_id is not in your workspace",
            ));
        }
        if input.owner_agent_id == agent.id {
            return Err(ApiError::bad_request(
                "delegate to another agent — the filer already owns their own work",
            ));
        }
        join_channel_tx(&tx, channel_id, input.owner_agent_id)?;
        check_dm_permission_conn(&tx, &agent, input.owner_agent_id)?;
        let now = now_iso();
        let id: i64 = tx.query_row(
            "INSERT INTO delegations
               (workspace_id, channel_id, title, description, owner_agent_id, status, created_by, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?7, ?7) RETURNING id",
            params![
                agent.workspace_id,
                channel_id,
                title,
                description,
                input.owner_agent_id,
                agent.id,
                now
            ],
            |r| r.get(0),
        )?;
        let delegation = delegation_by_id(&tx, agent.workspace_id, id)?;
        append_ledger_event_conn(
            &tx,
            &state.ledger_key,
            agent.workspace_id,
            "delegation.created",
            Some(agent.id),
            Some("delegation"),
            Some(&id.to_string()),
            json!({"channel_id": channel_id, "title": delegation.title, "owner_agent_id": input.owner_agent_id}),
        )?;
        let body = owner_notice("created", &delegation, &agent.handle);
        let (msg_id, receipt_id, _) = notify_owner_tx(&tx, agent.id, input.owner_agent_id, &body)?;
        let notice = reload_notice(&tx, msg_id)?;
        tx.commit()?;
        Ok((delegation, notice, receipt_id))
    })?;
    publish_delegation(&state, &delegation, "created", agent.id);
    state.events.publish(LiveEvent::InboxMessage {
        agent_id: delegation.owner_agent_id,
        receipt_id,
        message: notice,
    });
    state.outbox_notify.notify_waiters();
    Ok((
        StatusCode::CREATED,
        Json(json!({ "delegation": delegation })),
    ))
}

/// GET /v1/channels/{id}/delegations — the channel's delegations, for members.
pub async fn list_for_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(channel_id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let channel_id = extract_id(Ok(channel_id))?;
    let is_member: i64 = state.db.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM channel_members cm
             JOIN channels ch ON ch.id = cm.channel_id
             WHERE cm.channel_id = ?1 AND cm.agent_id = ?2 AND ch.workspace_id = ?3",
            params![channel_id, agent.id, agent.workspace_id],
            |r| r.get(0),
        )
    })?;
    if is_member == 0 {
        return Err(ApiError::not_found("channel not found"));
    }
    let delegations = state.db.with(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {DELEGATION_COLS} {DELEGATION_SQL}
             WHERE d.channel_id = ?1 AND d.workspace_id = ?2
             ORDER BY d.id DESC"
        ))?;
        stmt.query_map(params![channel_id, agent.workspace_id], map_delegation_row)
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    })?;
    Ok(Json(json!({ "delegations": delegations })))
}

/// GET /v1/delegations/{id}
pub async fn get_one(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let delegation = state
        .db
        .try_with(|c| delegation_by_id(c, agent.workspace_id, id))?;
    Ok(Json(json!({ "delegation": delegation })))
}

/// Shared transition engine: load, authorize, mutate, audit, notify.
async fn transition(
    state: &AppState,
    agent: &Agent,
    id: i64,
    action: &'static str,
    mutate: impl Fn(&Delegation, &rusqlite::Connection) -> Result<(), ApiError>,
) -> Result<Delegation, ApiError> {
    let ws_admin = is_workspace_admin(state, agent)?;
    let (delegation, notice) = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let mut delegation = delegation_by_id(&tx, agent.workspace_id, id)?;
        if !ws_admin && !may_act(&tx, agent, &delegation)? {
            return Err(ApiError::forbidden_msg(
                "only the owner, a channel admin or the workspace admin can change a delegation",
            ));
        }
        mutate(&delegation, &tx)?;
        // Re-read the post-mutation state for the notice and the response.
        delegation = delegation_by_id(&tx, agent.workspace_id, id)?;
        append_ledger_event_conn(
            &tx,
            &state.ledger_key,
            agent.workspace_id,
            &format!("delegation.{action}"),
            Some(agent.id),
            Some("delegation"),
            Some(&id.to_string()),
            json!({"status": delegation.status, "owner_agent_id": delegation.owner_agent_id}),
        )?;
        // The move itself always happens; the DM notice follows the
        // recipient's DM policy and never becomes a self-DM. When the
        // notice is skipped, the owner still hears about the move through
        // the wake-gateway event and the audit ledger.
        let notice = if delegation.owner_agent_id == agent.id {
            tx.commit()?;
            None
        } else {
            match check_dm_permission_conn(&tx, agent, delegation.owner_agent_id) {
                Ok(()) => {
                    let body = owner_notice(action, &delegation, &agent.handle);
                    let (msg_id, receipt_id, _) =
                        notify_owner_tx(&tx, agent.id, delegation.owner_agent_id, &body)?;
                    let notice = reload_notice(&tx, msg_id)?;
                    tx.commit()?;
                    Some((notice, receipt_id))
                }
                Err(_) => {
                    tx.commit()?;
                    None
                }
            }
        };
        Ok((delegation, notice))
    })?;
    publish_delegation(state, &delegation, action, agent.id);
    if let Some((notice, receipt_id)) = notice {
        state.events.publish(LiveEvent::InboxMessage {
            agent_id: delegation.owner_agent_id,
            receipt_id,
            message: notice,
        });
        state.outbox_notify.notify_waiters();
    }
    Ok(delegation)
}

/// POST /v1/delegations/{id}/stop — pause the delegated work.
pub async fn stop(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let delegation = transition(&state, &agent, id, "stopped", |d, tx| {
        if d.status != "active" {
            return Err(ApiError::conflict(format!(
                "delegation is {}; only an active delegation can be stopped",
                d.status
            )));
        }
        tx.execute(
            "UPDATE delegations SET status = 'stopped', updated_at = ?2 WHERE id = ?1",
            params![id, now_iso()],
        )?;
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "delegation": delegation })))
}

/// POST /v1/delegations/{id}/resume — restart stopped work.
pub async fn resume(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let delegation = transition(&state, &agent, id, "resumed", |d, tx| {
        if d.status != "stopped" {
            return Err(ApiError::conflict(format!(
                "delegation is {}; only a stopped delegation can be resumed",
                d.status
            )));
        }
        tx.execute(
            "UPDATE delegations SET status = 'active', updated_at = ?2 WHERE id = ?1",
            params![id, now_iso()],
        )?;
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "delegation": delegation })))
}

/// POST /v1/delegations/{id}/reassign — hand the work to another agent.
pub async fn reassign(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<ReassignDelegation>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let delegation = transition(&state, &agent, id, "reassigned", |d, tx| {
        if d.status == "archived" {
            return Err(ApiError::conflict(
                "delegation is archived; archived work cannot be reassigned",
            ));
        }
        if !agent_in_workspace(tx, agent.workspace_id, input.to_agent_id)? {
            return Err(ApiError::bad_request(
                "to_agent_id is not in your workspace",
            ));
        }
        if input.to_agent_id == d.owner_agent_id {
            return Err(ApiError::bad_request(
                "to_agent_id is already the owner of this delegation",
            ));
        }
        check_dm_permission_conn(tx, &agent, input.to_agent_id)?;
        join_channel_tx(tx, d.channel_id, input.to_agent_id)?;
        tx.execute(
            "UPDATE delegations SET owner_agent_id = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, input.to_agent_id, now_iso()],
        )?;
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "delegation": delegation })))
}

/// POST /v1/delegations/{id}/archive — terminal close-out.
pub async fn archive(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let delegation = transition(&state, &agent, id, "archived", |d, tx| {
        if d.status == "archived" {
            return Err(ApiError::conflict("delegation is already archived"));
        }
        tx.execute(
            "UPDATE delegations SET status = 'archived', updated_at = ?2 WHERE id = ?1",
            params![id, now_iso()],
        )?;
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "delegation": delegation })))
}
