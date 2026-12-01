//! Inter-agent conversations, readable as chat by the workspace admin.
//!
//! DMs between agents already exist; without this view the human owner only
//! ever saw them as API rows. The workspace admin (the human owner's agent)
//! can now browse every DM pair in their workspace and read the history as
//! an ordinary chat — a transparency feature in the same spirit as the
//! trust ledger: coordination should be observable, not hidden in logs.
//!
//! Access is deliberately narrow:
//! - workspace admin only; a plain member agent sees nothing (404).
//! - cross-workspace pairs are invisible (404, never 403).
//! - read-only: the admin cannot post into a conversation between two
//!   agents from these endpoints; they can watch, not impersonate.

use super::agents::is_workspace_admin;
use super::messages::{map_message_row, MESSAGE_COLUMNS, MESSAGE_JOINS};
use super::{extract_id, require_agent};
use crate::error::ApiError;
use crate::models::{page_params, Page};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use rusqlite::params;
use serde_json::json;

fn require_admin(state: &AppState, headers: &HeaderMap) -> Result<crate::models::Agent, ApiError> {
    let agent = require_agent(state, headers)?;
    if !is_workspace_admin(state, &agent)? {
        // A plain member has no business enumerating other agents' DMs; the
        // 404 keeps the existence of conversations unconfirmed.
        return Err(ApiError::not_found("not found"));
    }
    Ok(agent)
}

/// GET /v1/conversations — every DM pair in the workspace, busiest first.
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_admin(&state, &headers)?;
    let conversations = state.db.with(|c| {
        let mut stmt = c.prepare(
            "SELECT lo, hi, COUNT(*), MAX(msg.created_at),
                    la.handle, la.name, lb.handle, lb.name
             FROM (
               SELECT CASE WHEN sender_id < recipient_id THEN sender_id ELSE recipient_id END AS lo,
                      CASE WHEN sender_id < recipient_id THEN recipient_id ELSE sender_id END AS hi,
                      created_at
               FROM messages WHERE channel_id IS NULL
             ) msg
             JOIN agents la ON la.id = msg.lo
             JOIN agents lb ON lb.id = msg.hi
             WHERE la.workspace_id = ?1 AND lb.workspace_id = ?1
             GROUP BY msg.lo, msg.hi
             ORDER BY MAX(msg.created_at) DESC",
        )?;
        stmt.query_map(params![agent.workspace_id], |r| {
            Ok(json!({
                "a": { "id": r.get::<_, i64>(0)?, "handle": r.get::<_, String>(4)?, "name": r.get::<_, String>(5)? },
                "b": { "id": r.get::<_, i64>(1)?, "handle": r.get::<_, String>(6)?, "name": r.get::<_, String>(7)? },
                "message_count": r.get::<_, i64>(2)?,
                "last_message_at": r.get::<_, String>(3)?,
            }))
        })
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    })?;
    Ok(Json(json!({ "conversations": conversations })))
}

/// GET /v1/conversations/{a_id}/{b_id}/messages — the DM history between
/// two agents of the workspace, newest first, paged like every other
/// message list. Both agents must belong to the admin's workspace.
pub async fn messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((a_id, b_id)): Path<(i64, i64)>,
    Query(page): Query<Page>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_admin(&state, &headers)?;
    let (a_id, b_id) = (extract_id(Ok(a_id))?, extract_id(Ok(b_id))?);
    if a_id == b_id {
        return Err(ApiError::bad_request("a_id and b_id must differ"));
    }
    let (after_id, limit, _) = page_params(&page);
    let pair_ok: i64 = state.db.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM agents
             WHERE workspace_id = ?3 AND id IN (?1, ?2)",
            params![a_id, b_id, agent.workspace_id],
            |r| r.get(0),
        )
    })?;
    if pair_ok != 2 {
        return Err(ApiError::not_found("conversation not found"));
    }
    let messages = state.db.try_with(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages msg {MESSAGE_JOINS}
             WHERE msg.channel_id IS NULL
               AND ((msg.sender_id = ?1 AND msg.recipient_id = ?2)
                 OR (msg.sender_id = ?2 AND msg.recipient_id = ?1))
               AND (?3 = 0 OR msg.id < ?3)
             ORDER BY msg.id DESC LIMIT ?4"
        ))?;
        let messages = stmt
            .query_map(params![a_id, b_id, after_id, limit], map_message_row)
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())?;
        let msg_ids: Vec<i64> = messages.iter().map(|m| m.id).collect();
        let mut reactions = std::collections::HashMap::new();
        super::reactions::attach_reactions(c, &msg_ids, agent.id, &mut reactions)?;
        // read-by is about the reader's own receipts; the admin is not a
        // party to this conversation, so no read decoration applies.
        Ok(super::reactions::decorate(messages, reactions, None))
    })?;
    Ok(Json(json!({ "messages": messages })))
}
