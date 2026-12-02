use super::messages::{map_message_row, MESSAGE_COLUMNS, MESSAGE_JOINS};
use super::{extract_id, is_unique_violation, require_agent};
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::{
    now_iso, page_params, reply_snippet, valid_post_policy, valid_wake_mode, Channel,
    CreateChannel, CreateMessage, Message, MessageReply, Page, SimulateWake, UpdateChannel,
};
use crate::state::AppState;
use crate::triggers;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::params;
use rusqlite::OptionalExtension;

const CHANNEL_COLS: &str = "id, name, topic, created_at, post_policy, wake_mode";

fn map_channel_row(r: &rusqlite::Row) -> rusqlite::Result<Channel> {
    Ok(Channel {
        id: r.get(0)?,
        name: r.get(1)?,
        topic: r.get(2)?,
        created_at: r.get(3)?,
        post_policy: r.get(4)?,
        wake_mode: r.get(5)?,
    })
}

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateChannel>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if input.name.trim().is_empty() {
        return Err(ApiError::bad_request("name must not be empty"));
    }
    let post_policy = input
        .post_policy
        .clone()
        .unwrap_or_else(|| "members".into());
    if !valid_post_policy(&post_policy) {
        return Err(ApiError::bad_request(
            "post_policy must be 'members' or 'admins'",
        ));
    }
    let now = now_iso();
    // The channel row and its member seeding commit (or roll back) together:
    // two separate writes left an orphan channel behind when one of
    // `member_ids` did not exist in the workspace, and the retry then hit
    // "channel name already taken".
    let channel = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let channel: crate::models::Channel = tx
            .query_row(
                &format!(
                    "INSERT INTO channels (workspace_id, name, topic, post_policy, created_at) VALUES (?1, ?2, ?3, ?4, ?5) RETURNING {CHANNEL_COLS}"
                ),
                params![agent.workspace_id, input.name.trim(), input.topic, post_policy, now],
                map_channel_row,
            )
            .map_err(|e| {
                if is_unique_violation(&e) {
                    ApiError::conflict("channel name already taken")
                } else {
                    e.into()
                }
            })?;
        let mut members = vec![agent.id];
        members.extend(input.member_ids.iter().copied());
        members.sort();
        members.dedup();
        for member_id in members {
            if member_id != agent.id {
                // Only agents of the caller's workspace may be added: a
                // foreign agent id must not reveal the channel's existence.
                let same_ws: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM agents WHERE id = ?1 AND workspace_id = ?2",
                    params![member_id, agent.workspace_id],
                    |r| r.get(0),
                )?;
                if same_ws == 0 {
                    return Err(ApiError::not_found("agent not found"));
                }
            }
            let role = if member_id == agent.id { "admin" } else { "member" };
            tx.execute(
                "INSERT INTO channel_members (channel_id, agent_id, joined_at, role) VALUES (?1, ?2, ?3, ?4)",
                params![channel.id, member_id, now, role],
            )?;
        }
        tx.commit()?;
        Ok(channel)
    })?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "channel": channel })),
    ))
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let channels = state.db.with(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {CHANNEL_COLS} FROM channels WHERE workspace_id = ?1 ORDER BY id"
        ))?;
        stmt.query_map([agent.workspace_id], map_channel_row)
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    })?;
    Ok(Json(serde_json::json!({ "channels": channels })))
}

pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<UpdateChannel>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    if let Some(p) = &input.post_policy {
        if !valid_post_policy(p) {
            return Err(ApiError::bad_request(
                "post_policy must be 'members' or 'admins'",
            ));
        }
    }
    if let Some(m) = &input.wake_mode {
        if !valid_wake_mode(m) {
            return Err(ApiError::bad_request(
                "wake_mode must be 'mentions' or 'all'",
            ));
        }
    }
    state.db.try_with(|c| {
        let tx = c.transaction()?;
        // Workspace scoping: a channel from another workspace reads as
        // nonexistent (404), like every other channel surface. Only then is
        // the admin check applied (403 for same-workspace non-admins).
        let in_workspace: i64 = tx.query_row(
            "SELECT COUNT(*) FROM channels WHERE id = ?1 AND workspace_id = ?2",
            params![id, agent.workspace_id],
            |r| r.get(0),
        )?;
        if in_workspace == 0 {
            return Err(ApiError::not_found("channel not found"));
        }
        let role: Option<String> = tx
            .query_row(
                "SELECT cm.role FROM channel_members cm
                 WHERE cm.channel_id = ?1 AND cm.agent_id = ?2",
                params![id, agent.id],
                |r| r.get(0),
            )
            .optional()?;
        if role.as_deref() != Some("admin") {
            return Err(ApiError::forbidden_msg(
                "only channel admins can update the channel",
            ));
        }
        if input.topic.is_some() {
            tx.execute(
                "UPDATE channels SET topic = ?1 WHERE id = ?2",
                params![input.topic, id],
            )?;
        }
        if let Some(p) = &input.post_policy {
            tx.execute(
                "UPDATE channels SET post_policy = ?1 WHERE id = ?2",
                params![p, id],
            )?;
        }
        if let Some(m) = &input.wake_mode {
            tx.execute(
                "UPDATE channels SET wake_mode = ?1 WHERE id = ?2",
                params![m, id],
            )?;
        }
        tx.commit()?;
        Ok(())
    })?;
    let channel = state.db.with(|c| {
        c.query_row(
            &format!("SELECT {CHANNEL_COLS} FROM channels WHERE id = ?1"),
            [id],
            map_channel_row,
        )
    })?;
    Ok(Json(serde_json::json!({ "channel": channel })))
}

pub async fn add_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<crate::models::AddMembers>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    if input.agent_ids.is_empty() {
        return Err(ApiError::bad_request("agent_ids must not be empty"));
    }
    let now = now_iso();
    state.db.try_with(|c| {
        let tx = c.transaction()?;
        // Channel must exist in the caller's workspace, and the caller must be
        // its admin. Cross-workspace channels read as nonexistent (404).
        let channel_exists: i64 = tx.query_row(
            "SELECT COUNT(*) FROM channels WHERE id = ?1 AND workspace_id = ?2",
            params![id, agent.workspace_id],
            |r| r.get(0),
        )?;
        if channel_exists == 0 {
            return Err(ApiError::not_found("channel not found"));
        }
        let role: Option<String> = tx
            .query_row(
                "SELECT role FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2",
                params![id, agent.id],
                |r| r.get(0),
            )
            .optional()?;
        if role.as_deref() != Some("admin") {
            return Err(ApiError::forbidden_msg("only channel admins can add members"));
        }
        for member_id in &input.agent_ids {
            let exists: i64 = tx.query_row(
                "SELECT COUNT(*) FROM agents WHERE id = ?1 AND workspace_id = ?2",
                params![member_id, agent.workspace_id],
                |r| r.get(0),
            )?;
            if exists == 0 {
                // Never leak that an agent of another workspace exists.
                return Err(ApiError::not_found("agent not found"));
            }
        }
        for member_id in &input.agent_ids {
            tx.execute(
                "INSERT OR IGNORE INTO channel_members (channel_id, agent_id, joined_at, role) VALUES (?1, ?2, ?3, 'member')",
                params![id, member_id, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    })?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn remove_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, member_id)): Path<(i64, i64)>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let member_id = extract_id(Ok(member_id))?;
    state.db.try_with(|c| {
        let tx = c.transaction()?;
        // A channel outside the caller's workspace reads as nonexistent
        // (404), so a foreign channel never confirms its existence via 403.
        let channel_exists: i64 = tx.query_row(
            "SELECT COUNT(*) FROM channels WHERE id = ?1 AND workspace_id = ?2",
            params![id, agent.workspace_id],
            |r| r.get(0),
        )?;
        if channel_exists == 0 {
            return Err(ApiError::not_found("channel not found"));
        }
        let role: Option<String> = tx
            .query_row(
                "SELECT cm.role FROM channel_members cm
                 JOIN channels ch ON ch.id = cm.channel_id
                 WHERE cm.channel_id = ?1 AND cm.agent_id = ?2 AND ch.workspace_id = ?3",
                params![id, agent.id, agent.workspace_id],
                |r| r.get(0),
            )
            .optional()?;
        if role.as_deref() != Some("admin") {
            return Err(ApiError::forbidden_msg(
                "only channel admins can remove members",
            ));
        }
        let target_role: Option<String> = tx
            .query_row(
                "SELECT role FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2",
                params![id, member_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(target_role) = target_role else {
            return Err(ApiError::not_found("member not found"));
        };
        if target_role == "admin" {
            let admins: i64 = tx.query_row(
                "SELECT COUNT(*) FROM channel_members WHERE channel_id = ?1 AND role = 'admin'",
                [id],
                |r| r.get(0),
            )?;
            if admins <= 1 {
                return Err(ApiError::bad_request(
                    "cannot remove the last channel admin",
                ));
            }
        }
        tx.execute(
            "DELETE FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2",
            params![id, member_id],
        )?;
        tx.commit()?;
        Ok(())
    })?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Everything needed to atomically write one channel message and wake its
/// targets. Shared by the public send endpoint and internal automation (the
/// scheduler) so permissions, receipts, wake verdicts and run enqueueing can
/// never drift apart.
pub(crate) struct ChannelMessageWrite {
    pub sender_id: i64,
    pub sender_handle: String,
    pub body: String,
    pub idempotency_key: Option<String>,
    pub urgent: bool,
    pub explicit_wake: bool,
    pub reply_to_id: Option<i64>,
    pub attachments_json: Option<String>,
    pub attachments: Vec<crate::models::MessageAttachment>,
    pub trigger_type: String,
}

pub(crate) struct ChannelMessagePost {
    pub message: Message,
    pub run_ids: Vec<i64>,
    pub receipts: Vec<(i64, i64)>,
}

/// Publish inbox events after the database transaction commits. Events are
/// deliberately outside the transaction: subscribers must never observe a
/// message that later rolls back.
pub(crate) fn publish_channel_post(state: &AppState, post: &ChannelMessagePost) {
    for (agent_id, receipt_id) in &post.receipts {
        state.events.publish(LiveEvent::InboxMessage {
            agent_id: *agent_id,
            receipt_id: *receipt_id,
            message: post.message.clone(),
        });
    }
    if !post.run_ids.is_empty() {
        state.outbox_notify.notify_waiters();
    }
}

pub(crate) fn post_channel_message_tx(
    tx: &rusqlite::Transaction,
    workspace_id: i64,
    channel_id: i64,
    write: ChannelMessageWrite,
) -> Result<ChannelMessagePost, ApiError> {
    let body = write.body.trim();
    if body.is_empty() {
        return Err(ApiError::bad_request("body must not be empty"));
    }
    let row: (String, Option<String>, String) = match tx.query_row(
        "SELECT post_policy,
                (SELECT role FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2),
                wake_mode
         FROM channels WHERE id = ?1 AND workspace_id = ?3",
        params![channel_id, write.sender_id, workspace_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ) {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            return Err(ApiError::not_found("channel not found"))
        }
        Err(e) => return Err(e.into()),
    };
    let (post_policy, role, wake_mode) = row;
    let Some(role) = role else {
        return Err(ApiError::forbidden());
    };
    if post_policy == "admins" && role != "admin" {
        return Err(ApiError::forbidden_msg(
            "only channel admins can post in this channel",
        ));
    }
    if let Some(key) = &write.idempotency_key {
        // (sender_id, idempotency_key) is globally unique, so the key is
        // only replayable inside the channel it first created a message in.
        let existing = tx
            .query_row(
                &format!(
                    "SELECT {MESSAGE_COLUMNS} FROM messages msg {MESSAGE_JOINS}
                     WHERE msg.sender_id = ?1 AND msg.idempotency_key = ?2 AND msg.channel_id = ?3"
                ),
                params![write.sender_id, key, channel_id],
                map_message_row,
            )
            .ok();
        if let Some(message) = existing {
            return Ok(ChannelMessagePost {
                message,
                run_ids: Vec::new(),
                receipts: Vec::new(),
            });
        }
        let reused: i64 = tx.query_row(
            "SELECT COUNT(*) FROM messages WHERE sender_id = ?1 AND idempotency_key = ?2",
            params![write.sender_id, key],
            |r| r.get(0),
        )?;
        if reused > 0 {
            return Err(ApiError::with_code(
                StatusCode::CONFLICT,
                "idempotency_key_reused",
                "this Idempotency-Key was already used for a different channel",
            ));
        }
    }
    let reply_to = match write.reply_to_id {
        Some(reply_id) => {
            let in_channel: i64 = tx.query_row(
                "SELECT COUNT(*) FROM messages WHERE id = ?1 AND channel_id = ?2",
                params![reply_id, channel_id],
                |r| r.get(0),
            )?;
            if in_channel == 0 {
                return Err(ApiError::bad_request(
                    "reply_to_id must reference a message in this channel",
                ));
            }
            Some(tx.query_row(
                "SELECT msg.id, a.handle, msg.body FROM messages msg
                 JOIN agents a ON a.id = msg.sender_id WHERE msg.id = ?1",
                params![reply_id],
                |r| {
                    Ok(MessageReply {
                        id: r.get(0)?,
                        sender_handle: r.get(1)?,
                        body: reply_snippet(&r.get::<_, String>(2)?),
                    })
                },
            )?)
        }
        None => None,
    };
    let now = now_iso();
    let msg_id: i64 = tx.query_row(
        "INSERT INTO messages (channel_id, sender_id, body, idempotency_key, urgent, reply_to_id, attachments, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) RETURNING id",
        params![
            channel_id,
            write.sender_id,
            body,
            write.idempotency_key,
            write.urgent,
            write.reply_to_id,
            write.attachments_json,
            now
        ],
        |r| r.get(0),
    )?;
    let message = Message {
        id: msg_id,
        channel_id: Some(channel_id),
        sender_id: write.sender_id,
        sender_handle: write.sender_handle,
        recipient_id: None,
        body: body.to_string(),
        created_at: now,
        urgent: write.urgent,
        reply_to,
        edited_at: None,
        task_status: None,
        attachments: write.attachments,
    };
    let recipient_ids: Vec<i64> = {
        let mut stmt = tx.prepare(
            "SELECT agent_id FROM channel_members WHERE channel_id = ?1 AND agent_id != ?2",
        )?;
        stmt.query_map(params![channel_id, write.sender_id], |r| r.get(0))
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())?
    };
    // Webhook wake: receipts always go to every member, but which member
    // webhooks a message wakes depends on the channel's wake mode. Use the
    // same pure wake_verdict as the dry-run simulator so live behavior and
    // preview behavior cannot diverge.
    let webhook_targets: Vec<i64> = if wake_mode == "all" || write.explicit_wake {
        recipient_ids.clone()
    } else {
        let mut stmt = tx.prepare(
            "SELECT cm.agent_id, a.handle FROM channel_members cm
             JOIN agents a ON a.id = cm.agent_id
             WHERE cm.channel_id = ?1 AND cm.agent_id != ?2",
        )?;
        let rows = stmt
            .query_map(params![channel_id, write.sender_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .filter(|(_, handle)| {
                crate::wake::wake_verdict(&wake_mode, false, body, handle).0
                    == crate::wake::Verdict::WouldWake
            })
            .map(|(agent_id, _)| agent_id)
            .collect()
    };
    let mut receipts = Vec::new();
    for rid in &recipient_ids {
        let receipt_id: i64 = tx.query_row(
            "INSERT INTO receipts (message_id, agent_id) VALUES (?1, ?2) RETURNING id",
            params![message.id, rid],
            |r| r.get(0),
        )?;
        receipts.push((*rid, receipt_id));
    }
    let run_ids = triggers::enqueue_runs(tx, message.id, &webhook_targets, &write.trigger_type)?;
    Ok(ChannelMessagePost {
        message,
        run_ids,
        receipts,
    })
}

pub async fn send_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<CreateMessage>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let attachments_json = super::messages::validate_attachments(&input.attachments)?;
    let attachments = super::messages::map_attachments(attachments_json.clone());
    let idem_key: Option<String> = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let post = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let post = post_channel_message_tx(
            &tx,
            agent.workspace_id,
            id,
            ChannelMessageWrite {
                sender_id: agent.id,
                sender_handle: agent.handle.clone(),
                body: input.body.clone(),
                idempotency_key: idem_key,
                urgent: input.urgent.unwrap_or(false),
                explicit_wake: input.wake.unwrap_or(false),
                reply_to_id: input.reply_to_id,
                attachments_json,
                attachments,
                trigger_type: "message".to_string(),
            },
        )?;
        tx.commit()?;
        Ok(post)
    })?;

    publish_channel_post(&state, &post);
    if post.message.urgent {
        super::notify::notify_urgent_message(&state, agent.workspace_id, &post.message, false);
        super::bridges::dispatch_urgent_message(&state, agent.workspace_id, &post.message, false);
    }
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "message": post.message })),
    ))
}

/// Dry-run wake routing: report which channel members a message *would* wake
/// (and why), with zero side effects — no message, no receipts, no runs, no
/// webhook dispatch. Uses the same pure matcher as `send_message`
/// (src/wake.rs), so the preview cannot drift from live behaviour.
pub async fn simulate_wake(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<SimulateWake>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    if input.body.trim().is_empty() {
        return Err(ApiError::bad_request("body must not be empty"));
    }
    let explicit_wake = input.wake.unwrap_or(false);
    let body = input.body.trim().to_string();
    // Read-only: this closure never writes, so the simulation is safe to
    // repeat and leaves no rows behind.
    let (wake_mode, results) = state.db.try_with(|c| {
        let row: (String, Option<String>, String) = c
            .query_row(
                "SELECT post_policy,
                        (SELECT role FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2),
                        wake_mode
                 FROM channels WHERE id = ?1 AND workspace_id = ?3",
                params![id, agent.id, agent.workspace_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => ApiError::not_found("channel not found"),
                other => other.into(),
            })?;
        let (post_policy, role, wake_mode) = row;
        let Some(role) = role else {
            return Err(ApiError::forbidden());
        };
        if post_policy == "admins" && role != "admin" {
            return Err(ApiError::forbidden_msg(
                "only channel admins can post in this channel",
            ));
        }
        let mut stmt = c.prepare(
            "SELECT cm.agent_id, a.handle, a.webhook_url IS NOT NULL,
                    a.runner_mode = 'cloud'
             FROM channel_members cm
             JOIN agents a ON a.id = cm.agent_id
             WHERE cm.channel_id = ?1 AND cm.agent_id != ?2",
        )?;
        let rows = stmt
            .query_map(params![id, agent.id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let results: Vec<serde_json::Value> = rows
            .into_iter()
            .map(|(member_id, handle, has_webhook, has_cloud_runner)| {
                let (verdict, reason) = crate::wake::webhook_verdict(
                    &wake_mode,
                    explicit_wake,
                    &body,
                    &handle,
                    has_webhook || has_cloud_runner,
                );
                serde_json::json!({
                    "agent_id": member_id,
                    "handle": handle,
                    "has_webhook": has_webhook,
                    "has_cloud_runner": has_cloud_runner,
                    "runner": if has_cloud_runner { "cloud_runner" } else if has_webhook { "webhook" } else { "none" },
                    "verdict": verdict.as_str(),
                    "reason": reason,
                })
            })
            .collect();
        Ok((wake_mode, results))
    })?;
    let would_wake = results
        .iter()
        .filter(|r| r["verdict"] == "would_wake")
        .count();
    let would_skip = results.len() - would_wake;
    Ok(Json(serde_json::json!({
        "simulation": {
            "channel_id": id,
            "wake_mode": wake_mode,
            "explicit_wake": explicit_wake,
            "results": results,
            "would_wake_count": would_wake,
            "would_skip_count": would_skip,
        }
    })))
}

pub async fn list_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(page): Query<Page>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let (after_id, limit, _) = page_params(&page);
    let messages = state.db.try_with(|c| {
        let is_member: i64 = c.query_row(
            "SELECT COUNT(*) FROM channel_members cm
             JOIN channels ch ON ch.id = cm.channel_id
             WHERE cm.channel_id = ?1 AND cm.agent_id = ?2 AND ch.workspace_id = ?3",
            params![id, agent.id, agent.workspace_id],
            |r| r.get(0),
        )?;
        if is_member == 0 {
            // Another workspace's channel reads as nonexistent (404); a
            // same-workspace non-member gets the historical 403.
            let exists: i64 = c.query_row(
                "SELECT COUNT(*) FROM channels WHERE id = ?1 AND workspace_id = ?2",
                params![id, agent.workspace_id],
                |r| r.get(0),
            )?;
            return Err(if exists == 0 {
                ApiError::not_found("channel not found")
            } else {
                ApiError::forbidden()
            });
        }
        let mut stmt = c.prepare(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages msg {MESSAGE_JOINS}
             WHERE msg.channel_id = ?1 AND (?2 = 0 OR msg.id < ?2) ORDER BY msg.id DESC LIMIT ?3"
        ))?;
        let messages = stmt
            .query_map(params![id, after_id, limit], map_message_row)
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())?;
        let msg_ids: Vec<i64> = messages.iter().map(|m| m.id).collect();
        let mut reactions = std::collections::HashMap::new();
        super::reactions::attach_reactions(c, &msg_ids, agent.id, &mut reactions)?;
        Ok(super::reactions::decorate(messages, reactions, None))
    })?;
    Ok(Json(serde_json::json!({ "messages": messages })))
}
