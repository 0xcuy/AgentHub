use super::agents::is_workspace_admin;
use super::ledger::dm_allowed_conn;
use super::{extract_id, require_agent};
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::{now_iso, reply_snippet, Message, MessageReply};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};

const DL_COLS: &str = "dl.id, dl.workspace_id, dl.source_agent_id, dl.run_id, \
     dl.intended_target_type, dl.intended_target_raw, dl.failure_code, dl.failure_reason, \
     dl.reply_body, dl.reply_to_id, dl.metadata_json, dl.status, dl.resent_target_type, \
     dl.resent_target_id, dl.resent_message_id, dl.resent_by_agent_id, dl.resend_count, \
     dl.created_at, dl.resent_at, sa.handle, sa.name";
const DL_JOINS: &str = "JOIN agents sa ON sa.id = dl.source_agent_id";
const MAX_DEAD_LETTER_BODY_BYTES: usize = 64 * 1024;
const MAX_DEAD_LETTERS_PER_WORKSPACE: i64 = 1000;
const DEFAULT_DEAD_LETTER_PAGE: i64 = 100;
const MAX_DEAD_LETTER_PAGE: i64 = 200;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliverReplyInput {
    pub run_id: Option<i64>,
    pub target_type: String,
    pub target: String,
    pub body: String,
    pub reply_to_id: Option<i64>,
    pub metadata: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateDeadLetterInput {
    pub run_id: Option<i64>,
    pub target_type: String,
    pub target: Option<String>,
    pub intended_target_raw: Option<String>,
    pub failure_code: Option<String>,
    pub failure_reason: Option<String>,
    pub body: Option<String>,
    pub reply_body: Option<String>,
    pub reply_to_id: Option<i64>,
    pub metadata: Option<Value>,
}

fn deserialize_present_reply_to<'de, D>(deserializer: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<i64>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResendInput {
    pub target_type: String,
    pub target_id: Option<i64>,
    pub target_handle: Option<String>,
    /// Absent preserves the original parent when it is valid for the corrected
    /// conversation; explicit null clears it.
    #[serde(default, deserialize_with = "deserialize_present_reply_to")]
    pub reply_to_id: Option<Option<i64>>,
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub status: Option<String>,
    pub after_id: Option<i64>,
    pub limit: Option<i64>,
}

#[derive(Clone, Debug)]
struct Failure {
    code: String,
    reason: String,
}

impl Failure {
    fn new(code: &str, reason: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            reason: reason.into(),
        }
    }

    fn with_attempt(self, target_type: &str, raw_target: &str) -> Self {
        let mut target = raw_target
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(120)
            .collect::<String>();
        if raw_target.chars().count() > 120 {
            target.push('…');
        }
        Self {
            code: self.code,
            reason: format!("resend to {target_type} '{target}' failed: {}", self.reason),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ResolvedTarget {
    Dm(i64),
    Channel(i64),
}

pub(crate) struct SenderRef {
    pub(crate) id: i64,
    pub(crate) handle: String,
    pub(crate) workspace_id: i64,
}

pub(crate) struct InsertedMessage {
    pub(crate) message: Message,
    pub(crate) run_ids: Vec<i64>,
    pub(crate) receipts: Vec<(i64, i64)>,
}

enum DeliverWrite {
    // Boxed: the delivered variant carries a full Message (including its
    // attachment list) and dwarfs the failure arm.
    Delivered(Box<InsertedMessage>),
    Failed {
        dead_letter_id: i64,
        failure_code: String,
        failure_reason: String,
        dead_letter: Value,
    },
}

enum ResendWrite {
    Delivered {
        inserted: Box<InsertedMessage>,
        dead_letter: Value,
    },
    Failed {
        failure: Failure,
    },
}

fn valid_target_type(v: &str) -> bool {
    matches!(v, "dm" | "channel")
}

fn map_dead_letter_row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let metadata_raw: String = r.get(10)?;
    let metadata = serde_json::from_str::<Value>(&metadata_raw).unwrap_or_else(|_| json!({}));
    Ok(json!({
        "id": r.get::<_, i64>(0)?,
        "workspace_id": r.get::<_, i64>(1)?,
        "source_agent_id": r.get::<_, i64>(2)?,
        "source_agent_handle": r.get::<_, String>(19)?,
        "source_agent_name": r.get::<_, String>(20)?,
        "run_id": r.get::<_, Option<i64>>(3)?,
        "intended_target_type": r.get::<_, String>(4)?,
        "intended_target_raw": r.get::<_, String>(5)?,
        "failure_code": r.get::<_, String>(6)?,
        "failure_reason": r.get::<_, String>(7)?,
        "reply_body": r.get::<_, String>(8)?,
        "reply_to_id": r.get::<_, Option<i64>>(9)?,
        "metadata": metadata,
        "status": r.get::<_, String>(11)?,
        "resent_target_type": r.get::<_, Option<String>>(12)?,
        "resent_target_id": r.get::<_, Option<i64>>(13)?,
        "resent_message_id": r.get::<_, Option<i64>>(14)?,
        "resent_by_agent_id": r.get::<_, Option<i64>>(15)?,
        "resend_count": r.get::<_, i64>(16)?,
        "created_at": r.get::<_, String>(17)?,
        "resent_at": r.get::<_, Option<String>>(18)?,
    }))
}

fn load_dead_letter_tx(
    tx: &rusqlite::Transaction,
    workspace_id: i64,
    id: i64,
) -> Result<Option<Value>, rusqlite::Error> {
    tx.query_row(
        &format!("SELECT {DL_COLS} FROM reply_dead_letters dl {DL_JOINS} WHERE dl.id = ?1 AND dl.workspace_id = ?2"),
        params![id, workspace_id],
        map_dead_letter_row,
    ).optional()
}

fn load_dead_letter(
    state: &AppState,
    workspace_id: i64,
    id: i64,
) -> Result<Option<Value>, ApiError> {
    Ok(state.db.with(|c| {
        c.query_row(
            &format!("SELECT {DL_COLS} FROM reply_dead_letters dl {DL_JOINS} WHERE dl.id = ?1 AND dl.workspace_id = ?2"),
            params![id, workspace_id],
            map_dead_letter_row,
        ).optional()
    })?)
}

fn validate_run_tx(
    tx: &rusqlite::Transaction,
    sender: &SenderRef,
    run_id: Option<i64>,
) -> Result<(), ApiError> {
    if let Some(run_id) = run_id {
        let exists: i64 = tx.query_row(
            "SELECT COUNT(*) FROM agent_runs r JOIN agents a ON a.id = r.agent_id
             WHERE r.id = ?1 AND r.agent_id = ?2 AND a.workspace_id = ?3",
            params![run_id, sender.id, sender.workspace_id],
            |r| r.get(0),
        )?;
        if exists == 0 {
            return Err(ApiError::not_found("run not found"));
        }
    }
    Ok(())
}

struct DeadLetterDraft<'a> {
    run_id: Option<i64>,
    target_type: &'a str,
    target_raw: &'a str,
    failure: &'a Failure,
    reply_body: &'a str,
    reply_to_id: Option<i64>,
    metadata: &'a Value,
}

fn insert_dead_letter_tx(
    tx: &rusqlite::Transaction,
    sender: &SenderRef,
    draft: &DeadLetterDraft<'_>,
) -> Result<i64, rusqlite::Error> {
    let metadata_json = serde_json::to_string(draft.metadata).unwrap_or_else(|_| "{}".to_string());
    tx.query_row(
        "INSERT INTO reply_dead_letters (
            workspace_id, source_agent_id, run_id, intended_target_type, intended_target_raw,
            failure_code, failure_reason, reply_body, reply_to_id, metadata_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) RETURNING id",
        params![
            sender.workspace_id,
            sender.id,
            draft.run_id,
            draft.target_type,
            draft.target_raw,
            draft.failure.code,
            draft.failure.reason,
            draft.reply_body,
            draft.reply_to_id,
            metadata_json,
            now_iso(),
        ],
        |r| r.get(0),
    )
}

fn parse_handle_or_id(raw: &str, prefix: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix(prefix)
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn resolve_dm_target_tx(
    tx: &rusqlite::Transaction,
    workspace_id: i64,
    raw: &str,
) -> Result<Option<i64>, rusqlite::Error> {
    let mut target = raw.trim().to_string();
    if let Some(rest) = target.strip_prefix("dm:").map(str::to_string) {
        target = rest;
    }
    // `@` always denotes a handle, even when the handle itself is numeric;
    // bare digits and `dm:<digits>` remain the numeric-id forms.
    let force_handle = target.starts_with('@');
    target = parse_handle_or_id(&target, "@");
    if target.is_empty() {
        return Ok(None);
    }
    if !force_handle && target.chars().all(|c| c.is_ascii_digit()) {
        let id = target.parse::<i64>().unwrap_or(-1);
        tx.query_row(
            "SELECT id FROM agents WHERE id = ?1 AND workspace_id = ?2",
            params![id, workspace_id],
            |r| r.get(0),
        )
        .optional()
    } else {
        tx.query_row(
            "SELECT id FROM agents WHERE handle = ?1 AND workspace_id = ?2",
            params![target, workspace_id],
            |r| r.get(0),
        )
        .optional()
    }
}

fn resolve_channel_target_tx(
    tx: &rusqlite::Transaction,
    workspace_id: i64,
    raw: &str,
) -> Result<Option<i64>, rusqlite::Error> {
    let mut target = raw.trim().to_string();
    if let Some(rest) = target.strip_prefix("channel:").map(str::to_string) {
        target = rest;
    }
    // `#` always denotes a channel name, even when the name itself is numeric;
    // bare digits and `channel:<digits>` remain the numeric-id forms.
    let force_name = target.starts_with('#');
    target = parse_handle_or_id(&target, "#");
    if target.is_empty() {
        return Ok(None);
    }
    if !force_name && target.chars().all(|c| c.is_ascii_digit()) {
        let id = target.parse::<i64>().unwrap_or(-1);
        tx.query_row(
            "SELECT id FROM channels WHERE id = ?1 AND workspace_id = ?2",
            params![id, workspace_id],
            |r| r.get(0),
        )
        .optional()
    } else {
        tx.query_row(
            "SELECT id FROM channels WHERE name = ?1 AND workspace_id = ?2",
            params![target, workspace_id],
            |r| r.get(0),
        )
        .optional()
    }
}

fn validate_dm_target_tx(
    tx: &rusqlite::Transaction,
    sender: &SenderRef,
    recipient_id: Option<i64>,
) -> Result<Result<i64, Failure>, rusqlite::Error> {
    let Some(recipient_id) = recipient_id else {
        return Ok(Err(Failure::new(
            "recipient_not_found",
            "recipient not found in this workspace",
        )));
    };
    if recipient_id == sender.id {
        return Ok(Err(Failure::new(
            "recipient_invalid",
            "cannot deliver a reply as a DM to the source agent itself",
        )));
    }
    if !dm_allowed_conn(tx, sender.workspace_id, sender.id, recipient_id)? {
        return Ok(Err(Failure::new(
            "dm_policy_blocked",
            "direct messages to this agent are restricted by policy",
        )));
    }
    Ok(Ok(recipient_id))
}

fn channel_access_tx(
    tx: &rusqlite::Transaction,
    sender: &SenderRef,
    channel_id: i64,
) -> Result<Result<(String, String), Failure>, rusqlite::Error> {
    let row: Option<(String, Option<String>, String)> = tx
        .query_row(
            "SELECT post_policy,
                (SELECT role FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2),
                wake_mode
         FROM channels WHERE id = ?1 AND workspace_id = ?3",
            params![channel_id, sender.id, sender.workspace_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((post_policy, role, wake_mode)) = row else {
        return Ok(Err(Failure::new(
            "channel_not_found",
            "channel not found in this workspace",
        )));
    };
    let Some(role) = role else {
        return Ok(Err(Failure::new(
            "not_a_member",
            "source agent is not a member of the target channel",
        )));
    };
    if post_policy == "admins" && role != "admin" {
        return Ok(Err(Failure::new(
            "channel_post_policy_blocked",
            "only channel admins can post in the target channel",
        )));
    }
    Ok(Ok((post_policy, wake_mode)))
}

fn validate_target_tx(
    tx: &rusqlite::Transaction,
    sender: &SenderRef,
    target_type: &str,
    raw: &str,
) -> Result<Result<ResolvedTarget, Failure>, rusqlite::Error> {
    match target_type {
        "dm" => {
            let resolved = resolve_dm_target_tx(tx, sender.workspace_id, raw)?;
            Ok(validate_dm_target_tx(tx, sender, resolved)?.map(ResolvedTarget::Dm))
        }
        "channel" => {
            let Some(channel_id) = resolve_channel_target_tx(tx, sender.workspace_id, raw)? else {
                return Ok(Err(Failure::new(
                    "channel_not_found",
                    "channel not found in this workspace",
                )));
            };
            match channel_access_tx(tx, sender, channel_id)? {
                Ok(_) => Ok(Ok(ResolvedTarget::Channel(channel_id))),
                Err(f) => Ok(Err(f)),
            }
        }
        _ => Ok(Err(Failure::new(
            "target_type_invalid",
            "target_type must be 'dm' or 'channel'",
        ))),
    }
}

fn validate_dm_reply_tx(
    tx: &rusqlite::Transaction,
    sender_id: i64,
    recipient_id: i64,
    reply_to_id: Option<i64>,
) -> Result<Result<(), Failure>, rusqlite::Error> {
    if let Some(reply_id) = reply_to_id {
        let in_conversation: i64 = tx.query_row(
            "SELECT COUNT(*) FROM messages WHERE id = ?1 AND channel_id IS NULL
             AND ((sender_id = ?2 AND recipient_id = ?3) OR (sender_id = ?3 AND recipient_id = ?2))",
            params![reply_id, sender_id, recipient_id],
            |r| r.get(0),
        )?;
        if in_conversation == 0 {
            return Ok(Err(Failure::new(
                "reply_target_invalid",
                "reply_to_id must reference a message in this conversation",
            )));
        }
    }
    Ok(Ok(()))
}

fn validate_channel_reply_tx(
    tx: &rusqlite::Transaction,
    channel_id: i64,
    reply_to_id: Option<i64>,
) -> Result<Result<(), Failure>, rusqlite::Error> {
    if let Some(reply_id) = reply_to_id {
        let in_channel: i64 = tx.query_row(
            "SELECT COUNT(*) FROM messages WHERE id = ?1 AND channel_id = ?2",
            params![reply_id, channel_id],
            |r| r.get(0),
        )?;
        if in_channel == 0 {
            return Ok(Err(Failure::new(
                "reply_target_invalid",
                "reply_to_id must reference a message in this channel",
            )));
        }
    }
    Ok(Ok(()))
}

fn message_reply_tx(
    tx: &rusqlite::Transaction,
    reply_to_id: Option<i64>,
) -> Result<Option<MessageReply>, rusqlite::Error> {
    reply_to_id.map(|reply_id| {
        tx.query_row(
            "SELECT msg.id, a.handle, msg.body FROM messages msg JOIN agents a ON a.id = msg.sender_id WHERE msg.id = ?1",
            [reply_id],
            |r| Ok(MessageReply {
                id: r.get(0)?,
                sender_handle: r.get(1)?,
                body: reply_snippet(&r.get::<_, String>(2)?),
            }),
        )
    }).transpose()
}

fn insert_dm_message_tx(
    tx: &rusqlite::Transaction,
    sender: &SenderRef,
    recipient_id: i64,
    body: &str,
    reply_to_id: Option<i64>,
    enqueue_runs: bool,
) -> Result<InsertedMessage, rusqlite::Error> {
    let now = now_iso();
    let msg_id: i64 = tx.query_row(
        "INSERT INTO messages (sender_id, recipient_id, body, reply_to_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
        params![sender.id, recipient_id, body, reply_to_id, now],
        |r| r.get(0),
    )?;
    let receipt_id: i64 = tx.query_row(
        "INSERT INTO receipts (message_id, agent_id) VALUES (?1, ?2) RETURNING id",
        params![msg_id, recipient_id],
        |r| r.get(0),
    )?;
    let run_ids = if enqueue_runs {
        crate::triggers::enqueue_runs(tx, msg_id, &[recipient_id], "message")?
    } else {
        Vec::new()
    };
    Ok(InsertedMessage {
        message: Message {
            id: msg_id,
            channel_id: None,
            sender_id: sender.id,
            sender_handle: sender.handle.clone(),
            recipient_id: Some(recipient_id),
            body: body.to_string(),
            created_at: now,
            urgent: false,
            reply_to: message_reply_tx(tx, reply_to_id)?,
            edited_at: None,
            task_status: None,
            attachments: Vec::new(),
        },
        run_ids,
        receipts: vec![(recipient_id, receipt_id)],
    })
}

fn insert_channel_message_tx(
    tx: &rusqlite::Transaction,
    sender: &SenderRef,
    channel_id: i64,
    body: &str,
    reply_to_id: Option<i64>,
    enqueue_runs: bool,
) -> Result<InsertedMessage, rusqlite::Error> {
    let wake_mode: String = tx.query_row(
        "SELECT wake_mode FROM channels WHERE id = ?1",
        [channel_id],
        |r| r.get(0),
    )?;
    let now = now_iso();
    let msg_id: i64 = tx.query_row(
        "INSERT INTO messages (channel_id, sender_id, body, urgent, reply_to_id, created_at)
         VALUES (?1, ?2, ?3, 0, ?4, ?5) RETURNING id",
        params![channel_id, sender.id, body, reply_to_id, now],
        |r| r.get(0),
    )?;
    let message = Message {
        id: msg_id,
        channel_id: Some(channel_id),
        sender_id: sender.id,
        sender_handle: sender.handle.clone(),
        recipient_id: None,
        body: body.to_string(),
        created_at: now,
        urgent: false,
        reply_to: message_reply_tx(tx, reply_to_id)?,
        edited_at: None,
        task_status: None,
        attachments: Vec::new(),
    };
    let recipient_ids: Vec<i64> = {
        let mut stmt = tx.prepare(
            "SELECT agent_id FROM channel_members WHERE channel_id = ?1 AND agent_id != ?2",
        )?;
        stmt.query_map(params![channel_id, sender.id], |r| r.get(0))
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())?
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
    let run_ids = if enqueue_runs {
        let webhook_targets: Vec<i64> = if wake_mode == "all" {
            recipient_ids.clone()
        } else {
            let body_lower = message.body.to_lowercase();
            let mut stmt = tx.prepare(
                "SELECT cm.agent_id, a.handle FROM channel_members cm
                 JOIN agents a ON a.id = cm.agent_id
                 WHERE cm.channel_id = ?1 AND cm.agent_id != ?2",
            )?;
            let rows = stmt
                .query_map(params![channel_id, sender.id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows.into_iter()
                .filter(|(_, handle)| crate::wake::mention_matches(&body_lower, handle))
                .map(|(agent_id, _)| agent_id)
                .collect()
        };
        crate::triggers::enqueue_runs(tx, message.id, &webhook_targets, "message")?
    } else {
        Vec::new()
    };
    Ok(InsertedMessage {
        message,
        run_ids,
        receipts,
    })
}

pub(crate) fn publish_inserted(state: &AppState, inserted: &InsertedMessage) {
    for (agent_id, receipt_id) in &inserted.receipts {
        state.events.publish(LiveEvent::InboxMessage {
            agent_id: *agent_id,
            receipt_id: *receipt_id,
            message: inserted.message.clone(),
        });
    }
    if !inserted.run_ids.is_empty() {
        state.outbox_notify.notify_waiters();
    }
}

pub(crate) fn publish_dead_letter(state: &AppState, workspace_id: i64, dead_letter: Value) {
    state.events.publish(LiveEvent::ReplyDeliveryFailed {
        workspace_id,
        dead_letter,
    });
}

fn target_failure_error(failure: &Failure) -> ApiError {
    match failure.code.as_str() {
        "recipient_not_found" | "channel_not_found" | "run_not_found" => {
            ApiError::with_code(StatusCode::NOT_FOUND, "not_found", failure.reason.clone())
        }
        "dm_policy_blocked" | "not_a_member" | "channel_post_policy_blocked" => {
            ApiError::with_code(StatusCode::FORBIDDEN, "forbidden", failure.reason.clone())
        }
        _ => ApiError::bad_request(failure.reason.clone()),
    }
}

pub(crate) fn sender_ref(agent: &crate::models::Agent) -> SenderRef {
    SenderRef {
        id: agent.id,
        handle: agent.handle.clone(),
        workspace_id: agent.workspace_id,
    }
}

fn load_sender_tx(
    tx: &rusqlite::Transaction,
    workspace_id: i64,
    agent_id: i64,
) -> Result<Option<SenderRef>, rusqlite::Error> {
    tx.query_row(
        "SELECT id, handle, workspace_id FROM agents WHERE id = ?1 AND workspace_id = ?2",
        params![agent_id, workspace_id],
        |r| {
            Ok(SenderRef {
                id: r.get(0)?,
                handle: r.get(1)?,
                workspace_id: r.get(2)?,
            })
        },
    )
    .optional()
}

fn valid_delivery_input(target_type: &str, body: &str) -> Result<(), ApiError> {
    if !valid_target_type(target_type) {
        return Err(ApiError::bad_request(
            "target_type must be 'dm' or 'channel'",
        ));
    }
    if body.trim().is_empty() {
        return Err(ApiError::bad_request("body must not be empty"));
    }
    Ok(())
}

fn enforce_dead_letter_body_limit(body: &str) -> Result<(), ApiError> {
    if body.len() > MAX_DEAD_LETTER_BODY_BYTES {
        return Err(ApiError::bad_request("body must be at most 65536 bytes"));
    }
    Ok(())
}

fn valid_dead_letter_input(target_type: &str, body: &str) -> Result<(), ApiError> {
    valid_delivery_input(target_type, body)?;
    enforce_dead_letter_body_limit(body)
}

fn enforce_dead_letter_quota_tx(
    tx: &rusqlite::Transaction,
    workspace_id: i64,
) -> Result<(), ApiError> {
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM reply_dead_letters WHERE workspace_id = ?1",
        [workspace_id],
        |r| r.get(0),
    )?;
    if count >= MAX_DEAD_LETTERS_PER_WORKSPACE {
        return Err(ApiError::with_code(
            StatusCode::TOO_MANY_REQUESTS,
            "dead_letter_quota_exceeded",
            "workspace dead-letter storage quota reached; resend or discard existing entries before saving more",
        ));
    }
    Ok(())
}

pub(crate) enum GeneratedReplyWrite {
    Delivered(Box<InsertedMessage>),
    DeadLettered {
        failure_code: String,
        failure_reason: String,
        dead_letter: Value,
    },
}

/// Internal variant of POST /v1/replies/deliver used by the built-in cloud
/// runner. The target is already a numeric conversation id, but all channel
/// membership/post-policy and DM policy checks are enforced exactly as they
/// are for externally generated replies. Failed delivery still preserves the
/// generated body as a dead letter so paid model output is not lost.
#[allow(clippy::too_many_arguments)]
pub(crate) fn deliver_generated_reply_tx(
    tx: &rusqlite::Transaction,
    sender: &SenderRef,
    run_id: Option<i64>,
    target_type: &str,
    target_id: i64,
    body: &str,
    reply_to_id: Option<i64>,
    metadata: &Value,
) -> Result<GeneratedReplyWrite, ApiError> {
    let raw = target_id.to_string();
    let target = match target_type {
        "dm" => {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agents WHERE id = ?1 AND workspace_id = ?2)",
                params![target_id, sender.workspace_id],
                |r| r.get(0),
            )?;
            if !exists {
                return dead_letter_write(
                    tx,
                    sender,
                    run_id,
                    target_type,
                    &raw,
                    Failure::new(
                        "recipient_not_found",
                        "recipient not found in this workspace",
                    ),
                    body,
                    reply_to_id,
                    metadata,
                );
            }
            if !super::ledger::dm_allowed_conn(tx, sender.workspace_id, sender.id, target_id)? {
                return dead_letter_write(
                    tx,
                    sender,
                    run_id,
                    target_type,
                    &raw,
                    Failure::new(
                        "dm_policy_blocked",
                        "direct messages to this agent are restricted by policy",
                    ),
                    body,
                    reply_to_id,
                    metadata,
                );
            }
            ResolvedTarget::Dm(target_id)
        }
        "channel" => match channel_access_tx(tx, sender, target_id)? {
            Ok(_) => ResolvedTarget::Channel(target_id),
            Err(failure) => {
                return dead_letter_write(
                    tx,
                    sender,
                    run_id,
                    target_type,
                    &raw,
                    failure,
                    body,
                    reply_to_id,
                    metadata,
                )
            }
        },
        _ => {
            return dead_letter_write(
                tx,
                sender,
                run_id,
                target_type,
                &raw,
                Failure::new(
                    "target_type_invalid",
                    "target_type must be 'dm' or 'channel'",
                ),
                body,
                reply_to_id,
                metadata,
            )
        }
    };
    let reply_valid = match target {
        ResolvedTarget::Dm(recipient_id) => {
            validate_dm_reply_tx(tx, sender.id, recipient_id, reply_to_id)?
        }
        ResolvedTarget::Channel(channel_id) => {
            validate_channel_reply_tx(tx, channel_id, reply_to_id)?
        }
    };
    if let Err(failure) = reply_valid {
        return dead_letter_write(
            tx,
            sender,
            run_id,
            target_type,
            &raw,
            failure,
            body,
            reply_to_id,
            metadata,
        );
    }
    let inserted = match target {
        ResolvedTarget::Dm(recipient_id) => {
            insert_dm_message_tx(tx, sender, recipient_id, body, reply_to_id, true)?
        }
        ResolvedTarget::Channel(channel_id) => {
            insert_channel_message_tx(tx, sender, channel_id, body, reply_to_id, true)?
        }
    };
    Ok(GeneratedReplyWrite::Delivered(Box::new(inserted)))
}

#[allow(clippy::too_many_arguments)]
fn dead_letter_write(
    tx: &rusqlite::Transaction,
    sender: &SenderRef,
    run_id: Option<i64>,
    target_type: &str,
    raw: &str,
    failure: Failure,
    body: &str,
    reply_to_id: Option<i64>,
    metadata: &Value,
) -> Result<GeneratedReplyWrite, ApiError> {
    enforce_dead_letter_body_limit(body)?;
    enforce_dead_letter_quota_tx(tx, sender.workspace_id)?;
    let id = insert_dead_letter_tx(
        tx,
        sender,
        &DeadLetterDraft {
            run_id,
            target_type,
            target_raw: raw,
            failure: &failure,
            reply_body: body,
            reply_to_id,
            metadata,
        },
    )?;
    let dead_letter =
        load_dead_letter_tx(tx, sender.workspace_id, id)?.expect("dead letter inserted");
    Ok(GeneratedReplyWrite::DeadLettered {
        failure_code: failure.code,
        failure_reason: failure.reason,
        dead_letter,
    })
}

/// POST /v1/replies/deliver — deliver a generated reply, or preserve it as a
/// dead letter when the target is invalid. A 202 means the expensive answer is
/// durable and must not be regenerated merely because delivery failed.
pub async fn deliver_reply(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<DeliverReplyInput>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    valid_delivery_input(&input.target_type, &input.body)?;
    if input.target.trim().is_empty() {
        return Err(ApiError::bad_request("target must not be empty"));
    }
    let sender = sender_ref(&agent);
    let metadata = input.metadata.clone().unwrap_or_else(|| json!({}));
    let outcome = state.db.try_with(|c| {
        let tx = c.transaction()?;
        validate_run_tx(&tx, &sender, input.run_id)?;
        let validated = validate_target_tx(&tx, &sender, &input.target_type, &input.target)?;
        let write = match validated {
            Err(failure) => {
                enforce_dead_letter_body_limit(&input.body)?;
                enforce_dead_letter_quota_tx(&tx, sender.workspace_id)?;
                let id = insert_dead_letter_tx(
                    &tx,
                    &sender,
                    &DeadLetterDraft {
                        run_id: input.run_id,
                        target_type: &input.target_type,
                        target_raw: input.target.trim(),
                        failure: &failure,
                        reply_body: &input.body,
                        reply_to_id: input.reply_to_id,
                        metadata: &metadata,
                    },
                )?;
                let dead_letter = load_dead_letter_tx(&tx, sender.workspace_id, id)?
                    .expect("dead letter inserted");
                DeliverWrite::Failed {
                    dead_letter_id: id,
                    failure_code: failure.code.to_string(),
                    failure_reason: failure.reason,
                    dead_letter,
                }
            }
            Ok(target) => {
                let reply_valid = match target {
                    ResolvedTarget::Dm(recipient_id) => {
                        validate_dm_reply_tx(&tx, sender.id, recipient_id, input.reply_to_id)?
                    }
                    ResolvedTarget::Channel(channel_id) => {
                        validate_channel_reply_tx(&tx, channel_id, input.reply_to_id)?
                    }
                };
                match reply_valid {
                    Err(failure) => {
                        enforce_dead_letter_body_limit(&input.body)?;
                        enforce_dead_letter_quota_tx(&tx, sender.workspace_id)?;
                        let id = insert_dead_letter_tx(
                            &tx,
                            &sender,
                            &DeadLetterDraft {
                                run_id: input.run_id,
                                target_type: &input.target_type,
                                target_raw: input.target.trim(),
                                failure: &failure,
                                reply_body: &input.body,
                                reply_to_id: input.reply_to_id,
                                metadata: &metadata,
                            },
                        )?;
                        let dead_letter = load_dead_letter_tx(&tx, sender.workspace_id, id)?
                            .expect("dead letter inserted");
                        DeliverWrite::Failed {
                            dead_letter_id: id,
                            failure_code: failure.code.to_string(),
                            failure_reason: failure.reason,
                            dead_letter,
                        }
                    }
                    Ok(()) => {
                        let inserted = match target {
                            ResolvedTarget::Dm(recipient_id) => insert_dm_message_tx(
                                &tx,
                                &sender,
                                recipient_id,
                                &input.body,
                                input.reply_to_id,
                                true,
                            )?,
                            ResolvedTarget::Channel(channel_id) => insert_channel_message_tx(
                                &tx,
                                &sender,
                                channel_id,
                                &input.body,
                                input.reply_to_id,
                                true,
                            )?,
                        };
                        DeliverWrite::Delivered(Box::new(inserted))
                    }
                }
            }
        };
        tx.commit()?;
        Ok(write)
    })?;

    match outcome {
        DeliverWrite::Delivered(inserted) => {
            let message = inserted.message.clone();
            publish_inserted(&state, &inserted);
            Ok((
                StatusCode::CREATED,
                Json(json!({ "delivered": true, "message": message })),
            )
                .into_response())
        }
        DeliverWrite::Failed {
            dead_letter_id,
            failure_code,
            failure_reason,
            dead_letter,
        } => {
            publish_dead_letter(&state, agent.workspace_id, dead_letter.clone());
            Ok((
                StatusCode::ACCEPTED,
                Json(json!({
                    "delivered": false,
                    "saved_dead_letter": true,
                    "dead_letter_id": dead_letter_id,
                    "failure_code": failure_code,
                    "failure_reason": failure_reason,
                    "dead_letter": dead_letter,
                })),
            )
                .into_response())
        }
    }
}

/// POST /v1/dead-letters — direct capture for runtimes that already caught a
/// delivery error from an older DM/channel send path.
pub async fn create_dead_letter(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateDeadLetterInput>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let body = input
        .body
        .clone()
        .or(input.reply_body.clone())
        .unwrap_or_default();
    valid_dead_letter_input(&input.target_type, &body)?;
    let target_raw = input
        .target
        .clone()
        .or(input.intended_target_raw.clone())
        .unwrap_or_default()
        .trim()
        .to_string();
    if target_raw.is_empty() {
        return Err(ApiError::bad_request("target must not be empty"));
    }
    let failure_code = input
        .failure_code
        .clone()
        .unwrap_or_else(|| "delivery_failed".to_string());
    if failure_code.trim().is_empty() {
        return Err(ApiError::bad_request("failure_code must not be empty"));
    }
    let failure_reason = input
        .failure_reason
        .clone()
        .unwrap_or_else(|| "reply delivery failed".to_string());
    if failure_reason.trim().is_empty() {
        return Err(ApiError::bad_request("failure_reason must not be empty"));
    }
    let sender = sender_ref(&agent);
    let metadata = input.metadata.clone().unwrap_or_else(|| json!({}));
    let (id, dead_letter) = state.db.try_with(|c| {
        let tx = c.transaction()?;
        validate_run_tx(&tx, &sender, input.run_id)?;
        enforce_dead_letter_quota_tx(&tx, sender.workspace_id)?;
        let failure = Failure {
            code: failure_code.clone(),
            reason: failure_reason.clone(),
        };
        let id = insert_dead_letter_tx(
            &tx,
            &sender,
            &DeadLetterDraft {
                run_id: input.run_id,
                target_type: &input.target_type,
                target_raw: &target_raw,
                failure: &failure,
                reply_body: &body,
                reply_to_id: input.reply_to_id,
                metadata: &metadata,
            },
        )?;
        let dead_letter =
            load_dead_letter_tx(&tx, sender.workspace_id, id)?.expect("dead letter inserted");
        tx.commit()?;
        Ok((id, dead_letter))
    })?;
    publish_dead_letter(&state, agent.workspace_id, dead_letter.clone());
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "saved_dead_letter": true,
            "dead_letter_id": id,
            "dead_letter": dead_letter,
        })),
    ))
}

pub async fn list_dead_letters(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if let Some(status) = q.status.as_deref() {
        if !matches!(status, "pending_resend" | "resent" | "discarded") {
            return Err(ApiError::bad_request(
                "status must be pending_resend, resent, or discarded",
            ));
        }
    }
    let limit = q.limit.unwrap_or(DEFAULT_DEAD_LETTER_PAGE);
    if !(1..=MAX_DEAD_LETTER_PAGE).contains(&limit) {
        return Err(ApiError::bad_request("limit must be between 1 and 200"));
    }
    let admin = is_workspace_admin(&state, &agent)?;
    let status = q.status.unwrap_or_default();
    let after_id = q.after_id.unwrap_or(0);
    let (items, total_count) = state.db.with(|c| {
        let total_count: i64 = c.query_row(
            "SELECT COUNT(*) FROM reply_dead_letters dl
             WHERE dl.workspace_id = ?1 AND (?2 = '' OR dl.status = ?2)
               AND (?3 = 1 OR dl.source_agent_id = ?4)",
            params![agent.workspace_id, status, i64::from(admin), agent.id],
            |r| r.get(0),
        )?;
        let mut stmt = c.prepare(&format!(
            "SELECT {DL_COLS} FROM reply_dead_letters dl {DL_JOINS}
             WHERE dl.workspace_id = ?1 AND (?2 = '' OR dl.status = ?2)
               AND (?3 = 1 OR dl.source_agent_id = ?4)
               AND (?5 = 0 OR dl.id < ?5)
             ORDER BY dl.id DESC LIMIT ?6"
        ))?;
        stmt.query_map(
            params![
                agent.workspace_id,
                status,
                i64::from(admin),
                agent.id,
                after_id,
                limit + 1
            ],
            map_dead_letter_row,
        )
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        .map(|items| (items, total_count))
    })?;
    let mut items = items;
    let has_more = items.len() as i64 > limit;
    if has_more {
        items.pop();
    }
    let next_after_id = if has_more {
        items.last().and_then(|item| item["id"].as_i64())
    } else {
        None
    };
    Ok(Json(json!({
        "dead_letters": items,
        "next_after_id": next_after_id,
        "total_count": total_count,
    })))
}

fn raw_target_for_resend(input: &ResendInput) -> Result<String, ApiError> {
    if let Some(id) = input.target_id {
        return Ok(id.to_string());
    }
    if let Some(handle) = input.target_handle.as_deref() {
        let handle = handle.trim();
        if !handle.is_empty() {
            return Ok(
                if input.target_type == "channel"
                    && !handle.starts_with('#')
                    && handle
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    format!("#{handle}")
                } else {
                    handle.to_string()
                },
            );
        }
    }
    Err(ApiError::bad_request(
        "target_id or target_handle is required",
    ))
}

/// POST /v1/dead-letters/{id}/resend — write the stored body to a corrected
/// recipient. This deliberately never enqueues an agent run: resending is a
/// delivery operation, not another inference turn.
pub async fn resend_dead_letter(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<ResendInput>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    if !valid_target_type(&input.target_type) {
        return Err(ApiError::bad_request(
            "target_type must be 'dm' or 'channel'",
        ));
    }
    let Some(existing) = load_dead_letter(&state, caller.workspace_id, id)? else {
        return Err(ApiError::not_found("dead letter not found"));
    };
    let source_agent_id = existing["source_agent_id"].as_i64().unwrap_or_default();
    let admin = is_workspace_admin(&state, &caller)?;
    if caller.id != source_agent_id && !admin {
        return Err(ApiError::forbidden_msg(
            "only the source agent or the workspace admin can resend a dead-letter reply",
        ));
    }
    if existing["status"].as_str() == Some("discarded") {
        return Err(ApiError::bad_request(
            "discarded dead letters cannot be resent",
        ));
    }
    let raw_target = raw_target_for_resend(&input)?;
    let explicit_reply_to = input.reply_to_id.is_some();
    let requested_reply_to = match input.reply_to_id {
        Some(v) => v,
        None => existing["reply_to_id"].as_i64(),
    };
    let reply_body = existing["reply_body"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let outcome = state.db.try_with(|c| {
        // Take the write lock before re-reading status so a concurrent discard
        // cannot commit between authorization/validation and the resend write.
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current_status: String = tx.query_row(
            "SELECT status FROM reply_dead_letters WHERE id = ?1 AND workspace_id = ?2",
            params![id, caller.workspace_id],
            |r| r.get(0),
        )?;
        if current_status == "discarded" {
            return Err(ApiError::bad_request(
                "discarded dead letters cannot be resent",
            ));
        }
        let Some(sender) = load_sender_tx(&tx, caller.workspace_id, source_agent_id)? else {
            return Err(ApiError::not_found("source agent not found"));
        };
        let validated = validate_target_tx(&tx, &sender, &input.target_type, &raw_target)?;
        let write = match validated {
            Err(failure) => ResendWrite::Failed {
                failure: failure.with_attempt(&input.target_type, &raw_target),
            },
            Ok(target) => {
                let mut effective_reply_to = requested_reply_to;
                let mut reply_valid = match target {
                    ResolvedTarget::Dm(recipient_id) => {
                        validate_dm_reply_tx(&tx, sender.id, recipient_id, effective_reply_to)?
                    }
                    ResolvedTarget::Channel(channel_id) => {
                        validate_channel_reply_tx(&tx, channel_id, effective_reply_to)?
                    }
                };
                // The original parent belongs to the failed conversation. When
                // the operator did not explicitly choose a parent, dropping an
                // invalid inherited parent is the delivery-preserving behavior;
                // an explicit non-null id still fails loudly.
                if !explicit_reply_to && effective_reply_to.is_some() && reply_valid.is_err() {
                    effective_reply_to = None;
                    reply_valid = match target {
                        ResolvedTarget::Dm(recipient_id) => {
                            validate_dm_reply_tx(&tx, sender.id, recipient_id, None)?
                        }
                        ResolvedTarget::Channel(channel_id) => {
                            validate_channel_reply_tx(&tx, channel_id, None)?
                        }
                    };
                }
                match reply_valid {
                    Err(failure) => ResendWrite::Failed {
                        failure: failure.with_attempt(&input.target_type, &raw_target),
                    },
                    Ok(()) => {
                        let inserted = match target {
                            ResolvedTarget::Dm(recipient_id) => insert_dm_message_tx(
                                &tx,
                                &sender,
                                recipient_id,
                                &reply_body,
                                effective_reply_to,
                                false,
                            )?,
                            ResolvedTarget::Channel(channel_id) => insert_channel_message_tx(
                                &tx,
                                &sender,
                                channel_id,
                                &reply_body,
                                effective_reply_to,
                                false,
                            )?,
                        };
                        let updated = tx.execute(
                            "UPDATE reply_dead_letters
                             SET status = 'resent', resent_target_type = ?1, resent_target_id = ?2,
                                 resent_message_id = ?3, resent_by_agent_id = ?4,
                                 resend_count = resend_count + 1, resent_at = ?5
                             WHERE id = ?6 AND status <> 'discarded'",
                            params![
                                input.target_type,
                                match target {
                                    ResolvedTarget::Dm(v) | ResolvedTarget::Channel(v) => v,
                                },
                                inserted.message.id,
                                caller.id,
                                now_iso(),
                                id,
                            ],
                        )?;
                        if updated == 0 {
                            return Err(ApiError::bad_request(
                                "discarded dead letters cannot be resent",
                            ));
                        }
                        let dead_letter = load_dead_letter_tx(&tx, caller.workspace_id, id)?
                            .expect("dead letter updated");
                        ResendWrite::Delivered {
                            inserted: Box::new(inserted),
                            dead_letter,
                        }
                    }
                }
            }
        };
        if let ResendWrite::Failed { failure } = &write {
            tx.execute(
                "UPDATE reply_dead_letters
                 SET status = 'pending_resend', failure_code = ?1, failure_reason = ?2
                 WHERE id = ?3 AND status <> 'discarded'",
                params![failure.code, failure.reason, id],
            )?;
        }
        tx.commit()?;
        Ok(write)
    })?;

    match outcome {
        ResendWrite::Delivered {
            inserted,
            dead_letter,
        } => {
            let message = inserted.message.clone();
            publish_inserted(&state, &inserted);
            Ok(Json(json!({ "dead_letter": dead_letter, "message": message })).into_response())
        }
        ResendWrite::Failed { failure } => Err(target_failure_error(&failure)),
    }
}

pub async fn discard_dead_letter(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let Some(existing) = load_dead_letter(&state, caller.workspace_id, id)? else {
        return Err(ApiError::not_found("dead letter not found"));
    };
    let source_agent_id = existing["source_agent_id"].as_i64().unwrap_or_default();
    let admin = is_workspace_admin(&state, &caller)?;
    if caller.id != source_agent_id && !admin {
        return Err(ApiError::forbidden_msg(
            "only the source agent or the workspace admin can discard a dead-letter reply",
        ));
    }
    state.db.try_with(|c| {
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE reply_dead_letters SET status = 'discarded' WHERE id = ?1 AND workspace_id = ?2",
            params![id, caller.workspace_id],
        )?;
        tx.commit()?;
        Ok(())
    })?;
    let dead_letter =
        load_dead_letter(&state, caller.workspace_id, id)?.expect("dead letter exists");
    Ok(Json(json!({ "dead_letter": dead_letter })))
}
