//! Personal, opt-in notifications for the human decision-maker (feature 6).
//!
//! The shared Telegram forwarder pings a whole chat; this module is the
//! private counterpart: the workspace admin who can actually decide gets a
//! notification addressed to their user account the moment an approval is
//! filed, without polling the dashboard ("I have to keep checking it to
//! know when to come back" — ParadevAI/Paradev#9818).
//!
//! Everything is opt-in per user and OFF by default: `user_notify_prefs`
//! has no row until the user saves preferences, and a missing row means
//! both switches are off. Approval notifications (the approval gate plus
//! pending `action_approval` triage items) and completion notifications
//! are two SEPARATE switches, so turning one off never touches the other.
//!
//! Every notification payload carries the subject ids plus a deep link
//! (`/app?approval=<id>`, `/app?triage=<id>`, `/app?task=<id>`), so after
//! login the user lands on THAT approval instead of the general dashboard.

use super::ui::current_session;
use crate::error::ApiError;
use crate::models::{now_iso, TriageItem};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use rusqlite::{params, Connection, OptionalExtension};

const MAX_TITLE_LEN: usize = 200;
const MAX_BODY_LEN: usize = 300;

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct NotifyPrefs {
    pub approvals: bool,
    pub completions: bool,
}

/// Preferences for one user. A missing row (never saved) is "everything
/// off" — the default for new and legacy users alike.
pub fn prefs_for_user(c: &Connection, user_id: i64) -> rusqlite::Result<NotifyPrefs> {
    c.query_row(
        "SELECT approvals, completions FROM user_notify_prefs WHERE user_id = ?1",
        [user_id],
        |r| {
            Ok(NotifyPrefs {
                approvals: r.get::<_, i64>(0)? != 0,
                completions: r.get::<_, i64>(1)? != 0,
            })
        },
    )
    .optional()
    .map(|row| row.unwrap_or_default())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetNotifyPrefs {
    /// Partial update: only the fields present are changed, so toggling
    /// one switch off can never silently flip the other.
    #[serde(default)]
    pub approvals: Option<bool>,
    #[serde(default)]
    pub completions: Option<bool>,
}

/// The workspace's human owner (the agent that may decide approvals), if
/// the workspace has one. Legacy workspaces without an owner user get no
/// personal notifications — there is nobody to address.
fn owner_user_id(c: &Connection, workspace_id: i64) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT owner_user_id FROM workspaces WHERE id = ?1",
        [workspace_id],
        |r| r.get(0),
    )
    .optional()
    .map(|v| v.flatten())
}

fn owner_identity(
    c: &Connection,
    workspace_id: i64,
) -> rusqlite::Result<Option<(i64, i64, String)>> {
    c.query_row(
        "SELECT u.id, a.id, a.handle FROM workspaces w
         JOIN users u ON u.id = w.owner_user_id
         JOIN agents a ON a.id = u.agent_id
         WHERE w.id = ?1",
        [workspace_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct UserNotification {
    pub id: i64,
    pub workspace_id: i64,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub approval_id: Option<i64>,
    pub triage_item_id: Option<i64>,
    pub task_id: Option<i64>,
    pub deep_link: String,
    pub read_at: Option<String>,
    pub created_at: String,
}

const NOTIFICATION_COLS: &str = "id, workspace_id, kind, title, body, approval_id, \
     triage_item_id, task_id, deep_link, read_at, created_at";

fn map_notification_row(r: &rusqlite::Row) -> rusqlite::Result<UserNotification> {
    Ok(UserNotification {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        kind: r.get(2)?,
        title: r.get(3)?,
        body: r.get(4)?,
        approval_id: r.get(5)?,
        triage_item_id: r.get(6)?,
        task_id: r.get(7)?,
        deep_link: r.get(8)?,
        read_at: r.get(9)?,
        created_at: r.get(10)?,
    })
}

fn notification_by_id(
    c: &Connection,
    user_id: i64,
    id: i64,
) -> rusqlite::Result<Option<UserNotification>> {
    c.query_row(
        &format!(
            "SELECT {NOTIFICATION_COLS} FROM user_notifications WHERE id = ?1 AND user_id = ?2"
        ),
        params![id, user_id],
        map_notification_row,
    )
    .optional()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max).collect()
}

#[allow(clippy::too_many_arguments)]
fn insert_notification(
    c: &Connection,
    user_id: i64,
    workspace_id: i64,
    kind: &str,
    title: &str,
    body: &str,
    approval_id: Option<i64>,
    triage_item_id: Option<i64>,
    task_id: Option<i64>,
    deep_link: &str,
) -> rusqlite::Result<UserNotification> {
    let now = now_iso();
    c.execute(
        "INSERT INTO user_notifications
           (user_id, workspace_id, kind, title, body, approval_id, triage_item_id, task_id, deep_link, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            user_id,
            workspace_id,
            kind,
            truncate_chars(title, MAX_TITLE_LEN),
            truncate_chars(body, MAX_BODY_LEN),
            approval_id,
            triage_item_id,
            task_id,
            deep_link,
            now
        ],
    )?;
    notification_by_id(c, user_id, c.last_insert_rowid())?
        .ok_or(rusqlite::Error::QueryReturnedNoRows)
}

/// Best-effort delivery: a notification failure must never fail the API
/// call that produced the approval/task — the shared forwarder keeps its
/// behavior and the row itself still exists.
fn deliver<F>(state: &AppState, label: &str, f: F)
where
    F: FnOnce(&Connection) -> rusqlite::Result<()>,
{
    if let Err(e) = state.db.with(|c| f(c)) {
        tracing::warn!(error = %e, kind = label, "personal notification not delivered");
    }
}

/// An approval was filed and is pending: tell the workspace owner, if they
/// opted in, with the approval id and the deep link to that exact approval.
pub fn notify_approval(state: &AppState, approval: &super::tasks::Approval) {
    deliver(state, "approval_requested", |c| {
        let Some(user_id) = owner_user_id(c, approval.workspace_id)? else {
            return Ok(());
        };
        if !prefs_for_user(c, user_id)?.approvals {
            return Ok(());
        }
        insert_notification(
            c,
            user_id,
            approval.workspace_id,
            "approval_requested",
            &format!("Approval needed: {}", approval.action),
            &approval.command_preview,
            Some(approval.id),
            None,
            approval.task_id,
            &format!("/app?approval={}", approval.id),
        )?;
        Ok(())
    });
}

/// A pending `action_approval` triage item was filed: same opt-in switch
/// as the approval gate, deep link opens that exact triage item.
pub fn notify_triage_action(state: &AppState, item: &TriageItem) {
    if item.kind != "action_approval" || item.status != "pending" {
        return;
    }
    deliver(state, "triage_action", |c| {
        let Some(user_id) = owner_user_id(c, item.workspace_id)? else {
            return Ok(());
        };
        if !prefs_for_user(c, user_id)?.approvals {
            return Ok(());
        }
        insert_notification(
            c,
            user_id,
            item.workspace_id,
            "triage_action",
            &item.title,
            &item.command_or_context,
            None,
            Some(item.id),
            None,
            &format!("/app?triage={}", item.id),
        )?;
        Ok(())
    });
}

/// An urgent mention or direct message arrived for the workspace owner's
/// agent. Unlike approval/completion mail these are operational interrupts:
/// subscribing a browser or Telegram bridge is the opt-in, while the in-app
/// row preserves the audit trail and deep link.
pub fn notify_urgent_message(
    state: &AppState,
    workspace_id: i64,
    message: &crate::models::Message,
    direct: bool,
) {
    deliver(
        state,
        if direct {
            "direct_message"
        } else {
            "urgent_message"
        },
        |c| {
            let Some((user_id, owner_agent_id, owner_handle)) = owner_identity(c, workspace_id)?
            else {
                return Ok(());
            };
            // Mobile interrupts are personal: a DM only qualifies when it was
            // sent to the owner's agent, and a channel urgent only when it actually
            // mentions the owner. Otherwise inter-agent traffic would leak into
            // the human owner's inbox and phone.
            if direct {
                if message.recipient_id != Some(owner_agent_id) {
                    return Ok(());
                }
            } else {
                if !crate::wake::mention_matches(&message.body.to_lowercase(), &owner_handle) {
                    return Ok(());
                }
                let is_member: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2)",
                    rusqlite::params![message.channel_id.unwrap_or_default(), owner_agent_id],
                    |r| r.get::<_, i64>(0),
                )? != 0;
                if !is_member {
                    return Ok(());
                }
            }
            let kind = if direct {
                "direct_message"
            } else {
                "urgent_message"
            };
            let title = if direct {
                format!("Direct message from @{}", message.sender_handle)
            } else {
                format!("Urgent mention from @{}", message.sender_handle)
            };
            let deep_link = if direct {
                "/app?inbox=1".to_string()
            } else {
                format!("/app?channel={}", message.channel_id.unwrap_or_default())
            };
            insert_notification(
                c,
                user_id,
                workspace_id,
                kind,
                &title,
                &message.body,
                None,
                None,
                None,
                &deep_link,
            )?;
            Ok(())
        },
    );
}

/// A task reached `done`: completion notifications have their OWN switch,
/// so they can be silenced without touching approval alerts.
pub fn notify_task_completed(state: &AppState, task: &super::tasks::Task) {
    if task.status != "done" {
        return;
    }
    deliver(state, "completion", |c| {
        let Some(user_id) = owner_user_id(c, task.workspace_id)? else {
            return Ok(());
        };
        if !prefs_for_user(c, user_id)?.completions {
            return Ok(());
        }
        insert_notification(
            c,
            user_id,
            task.workspace_id,
            "completion",
            &format!("Task done: {}", task.title),
            task.proof_summary.as_deref().unwrap_or(""),
            None,
            None,
            Some(task.id),
            &format!("/app?task={}", task.id),
        )?;
        Ok(())
    });
}

fn require_session(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<crate::api::ui::Session, ApiError> {
    current_session(state, headers)?.ok_or_else(|| ApiError::unauthorized_msg("not signed in"))
}

/// GET /ui/api/notify/prefs — the signed-in human's notification switches.
pub async fn get_prefs(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = require_session(&state, &headers)?;
    let prefs = state
        .db
        .with(|c| prefs_for_user(c, session.user_id))
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({ "prefs": prefs })))
}

/// PUT /ui/api/notify/prefs — partial update of the switches. Saving one
/// switch never changes the other.
pub async fn set_prefs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<SetNotifyPrefs>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = require_session(&state, &headers)?;
    if input.approvals.is_none() && input.completions.is_none() {
        return Err(ApiError::bad_request(
            "provide at least one of 'approvals' or 'completions'",
        ));
    }
    let prefs = state.db.try_with(|c| {
        let tx = c.transaction()?;
        tx.execute(
            "INSERT INTO user_notify_prefs (user_id, approvals, completions, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(user_id) DO UPDATE SET
                   approvals = COALESCE(?5, user_notify_prefs.approvals),
                   completions = COALESCE(?6, user_notify_prefs.completions),
                   updated_at = ?4",
            params![
                session.user_id,
                input.approvals.unwrap_or(false) as i64,
                input.completions.unwrap_or(false) as i64,
                now_iso(),
                input.approvals.map(|v| v as i64),
                input.completions.map(|v| v as i64),
            ],
        )?;
        let prefs = prefs_for_user(&tx, session.user_id)?;
        tx.commit()?;
        Ok(prefs)
    })?;
    Ok(Json(serde_json::json!({ "prefs": prefs })))
}

#[derive(serde::Deserialize)]
pub struct NotificationsQuery {
    pub unread: Option<String>,
    pub kind: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// GET /ui/api/notifications — the signed-in human's personal notification
/// inbox. `?unread=1` keeps only unread rows; every payload carries the
/// subject ids and the deep link that opens the exact approval/task.
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<NotificationsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = require_session(&state, &headers)?;
    let unread_only = matches!(q.unread.as_deref(), Some("1") | Some("true"));
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let offset = q.offset.unwrap_or(0).max(0);
    let (notifications, unread) = state
        .db
        .with(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {NOTIFICATION_COLS} FROM user_notifications
                 WHERE user_id = ?1
                   AND (?2 = 0 OR read_at IS NULL)
                   AND (?3 = '' OR kind = ?3)
                 ORDER BY id DESC LIMIT ?4 OFFSET ?5"
            ))?;
            let rows = stmt
                .query_map(
                    params![
                        session.user_id,
                        unread_only as i64,
                        q.kind.clone().unwrap_or_default(),
                        limit,
                        offset
                    ],
                    map_notification_row,
                )?
                .collect::<Result<Vec<_>, _>>()?;
            let unread: i64 = c.query_row(
                "SELECT COUNT(*) FROM user_notifications WHERE user_id = ?1 AND read_at IS NULL",
                [session.user_id],
                |r| r.get(0),
            )?;
            Ok((rows, unread))
        })
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({
        "notifications": notifications,
        "unread": unread,
        "limit": limit,
        "offset": offset,
    })))
}

/// POST /ui/api/notifications/{id}/read — mark one personal notification
/// read (idempotent: an already-read row is returned unchanged).
pub async fn mark_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = require_session(&state, &headers)?;
    let notification = state.db.try_with(|c| {
        let tx = c.transaction()?;
        tx.execute(
            "UPDATE user_notifications SET read_at = ?1
                 WHERE id = ?2 AND user_id = ?3 AND read_at IS NULL",
            params![now_iso(), id, session.user_id],
        )?;
        let n = notification_by_id(&tx, session.user_id, id)?;
        tx.commit()?;
        Ok(n)
    })?;
    match notification {
        Some(n) => Ok(Json(serde_json::json!({ "notification": n }))),
        None => Err(ApiError::not_found("notification not found")),
    }
}
