//! Line-by-line work reviews with feedback pushed back to the agent
//! (migration 0038).
//!
//! A review stores the work product itself (pasted text — a diff, a file, a
//! command transcript) and one comment per line. "Send" formats the whole
//! review — every line comment plus an optional overall note — into a DM
//! to the reviewed agent through the ordinary DM machinery: inbox receipt,
//! webhook wake, and an audit-ledger entry. The reviewer is a workspace
//! member (typically the human owner's agent); the recipient keeps every
//! DM-policy and governance guarantee it already has.

use super::ledger::{append_ledger_event_conn, check_dm_permission_conn};
use super::messages::{map_message_row, MESSAGE_COLUMNS, MESSAGE_JOINS};
use super::{extract_id, require_agent};
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::{now_iso, Message};
use crate::state::AppState;
use crate::triggers;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::params;
use serde_json::json;

pub const REVIEW_STATUSES: [&str; 2] = ["open", "sent"];

const MAX_TITLE: usize = 200;
const MAX_CONTENT: usize = 64_000;
const MAX_COMMENT: usize = 2000;
const MAX_NOTE: usize = 2000;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateReview {
    pub agent_id: i64,
    pub title: String,
    pub content: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewLineInput {
    pub line_no: i64,
    pub comment: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendReview {
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(serde::Deserialize)]
pub struct ListQuery {
    pub agent_id: Option<i64>,
    pub after_id: Option<i64>,
    pub limit: Option<i64>,
}

const REVIEW_COLS: &str =
    "r.id, r.workspace_id, r.agent_id, a.handle, r.title, r.content, r.status, \
     r.created_by, c.handle, r.created_at, r.updated_at, r.sent_at";

#[derive(Clone, Debug, serde::Serialize)]
pub struct WorkReview {
    pub id: i64,
    pub workspace_id: i64,
    pub agent_id: i64,
    pub agent_handle: String,
    pub title: String,
    pub status: String,
    pub created_by: i64,
    pub created_by_handle: String,
    pub created_at: String,
    pub updated_at: String,
    pub sent_at: Option<String>,
    /// Number of lines in the stored work product (content).
    pub line_count: i64,
}

fn map_review_row(r: &rusqlite::Row) -> rusqlite::Result<WorkReview> {
    let content: String = r.get(5)?;
    let line_count = content.lines().count().max(1) as i64;
    Ok(WorkReview {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        agent_id: r.get(2)?,
        agent_handle: r.get(3)?,
        title: r.get(4)?,
        status: r.get(6)?,
        created_by: r.get(7)?,
        created_by_handle: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
        sent_at: r.get(11)?,
        line_count,
    })
}

const REVIEW_SQL: &str = "FROM work_reviews r \
     JOIN agents a ON a.id = r.agent_id \
     JOIN agents c ON c.id = r.created_by";

fn review_by_id(
    c: &rusqlite::Connection,
    workspace_id: i64,
    id: i64,
) -> Result<WorkReview, ApiError> {
    c.query_row(
        &format!("SELECT {REVIEW_COLS} {REVIEW_SQL} WHERE r.id = ?1 AND r.workspace_id = ?2"),
        params![id, workspace_id],
        map_review_row,
    )
    .map_err(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => ApiError::not_found("review not found"),
        other => other.into(),
    })
}

fn lines_for_review(c: &rusqlite::Connection, id: i64) -> Result<Vec<serde_json::Value>, ApiError> {
    let mut stmt = c.prepare(
        "SELECT l.line_no, l.comment, au.handle, l.author_agent_id, l.created_at, l.updated_at
         FROM work_review_lines l JOIN agents au ON au.id = l.author_agent_id
         WHERE l.review_id = ?1 ORDER BY l.line_no ASC",
    )?;
    let lines = stmt
        .query_map(params![id], |r| {
            Ok(json!({
                "line_no": r.get::<_, i64>(0)?,
                "comment": r.get::<_, String>(1)?,
                "author_handle": r.get::<_, String>(2)?,
                "author_agent_id": r.get::<_, i64>(3)?,
                "created_at": r.get::<_, String>(4)?,
                "updated_at": r.get::<_, String>(5)?,
            }))
        })
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())?;
    Ok(lines)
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

fn review_content(c: &rusqlite::Connection, id: i64) -> Result<String, ApiError> {
    Ok(c.query_row(
        "SELECT content FROM work_reviews WHERE id = ?1",
        params![id],
        |r| r.get(0),
    )?)
}

/// The DM body the agent receives when the reviewer sends the feedback:
/// the note (if any) first, then every line comment in order.
fn feedback_body(review: &WorkReview, lines: &[serde_json::Value], note: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "[review] {} — @{}\n",
        review.title, review.agent_handle
    ));
    if !note.is_empty() {
        out.push_str(&format!("{note}\n"));
    }
    out.push_str(&format!("{} line comment(s):\n", lines.len()));
    for line in lines {
        let no = line["line_no"].as_i64().unwrap_or(0);
        let comment = line["comment"].as_str().unwrap_or_default();
        let author = line["author_handle"].as_str().unwrap_or_default();
        out.push_str(&format!("  L{no} (@{author}): {comment}\n"));
    }
    out.push_str("Reply here or fix the flagged lines, then resubmit.");
    out
}

/// POST /v1/reviews — open a review of an agent's work.
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateReview>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let title = trim_bounded(&input.title, "title", MAX_TITLE)?;
    let content = trim_bounded(&input.content, "content", MAX_CONTENT)?;
    let review = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let in_ws: i64 = tx.query_row(
            "SELECT COUNT(*) FROM agents WHERE id = ?1 AND workspace_id = ?2",
            params![input.agent_id, agent.workspace_id],
            |r| r.get(0),
        )?;
        if in_ws == 0 {
            return Err(ApiError::bad_request("agent_id is not in your workspace"));
        }
        let now = now_iso();
        let id: i64 = tx.query_row(
            "INSERT INTO work_reviews
               (workspace_id, agent_id, title, content, status, created_by, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'open', ?5, ?6, ?6) RETURNING id",
            params![
                agent.workspace_id,
                input.agent_id,
                title,
                content,
                agent.id,
                now
            ],
            |r| r.get(0),
        )?;
        append_ledger_event_conn(
            &tx,
            &state.ledger_key,
            agent.workspace_id,
            "review.created",
            Some(agent.id),
            Some("review"),
            Some(&id.to_string()),
            json!({"agent_id": input.agent_id, "title": title, "lines": content.lines().count()}),
        )?;
        let review = review_by_id(&tx, agent.workspace_id, id)?;
        tx.commit()?;
        Ok(review)
    })?;
    Ok((StatusCode::CREATED, Json(json!({ "review": review }))))
}

/// GET /v1/reviews — the workspace's reviews, newest first.
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let after_id = q.after_id.unwrap_or(0);
    let reviews = state.db.with(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {REVIEW_COLS} {REVIEW_SQL}
             WHERE r.workspace_id = ?1
               AND (?2 = 0 OR r.agent_id = ?2)
               AND (?4 = 0 OR r.id < ?4)
             ORDER BY r.id DESC LIMIT ?3"
        ))?;
        let reviews = stmt
            .query_map(
                params![agent.workspace_id, q.agent_id.unwrap_or(0), limit, after_id],
                map_review_row,
            )
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())?;
        // Attach per-review comment counts for the list view.
        let mut counts: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
        for r in &reviews {
            let n: i64 = c.query_row(
                "SELECT COUNT(*) FROM work_review_lines WHERE review_id = ?1",
                params![r.id],
                |x| x.get(0),
            )?;
            counts.insert(r.id, n);
        }
        Ok(reviews
            .into_iter()
            .map(|r| {
                let mut v = json!({
                    "id": r.id,
                    "agent_id": r.agent_id,
                    "agent_handle": r.agent_handle,
                    "title": r.title,
                    "status": r.status,
                    "created_by": r.created_by,
                    "created_by_handle": r.created_by_handle,
                    "created_at": r.created_at,
                    "updated_at": r.updated_at,
                    "sent_at": r.sent_at,
                    "line_count": r.line_count,
                });
                if let Some(o) = v.as_object_mut() {
                    o.insert("comment_count".to_string(), json!(counts[&r.id]));
                }
                v
            })
            .collect::<Vec<_>>())
    })?;
    Ok(Json(json!({ "reviews": reviews })))
}

/// GET /v1/reviews/{id} — one review, with its lines and content.
pub async fn get_one(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let (review, lines, content) = state.db.try_with(|c| {
        let review = review_by_id(c, agent.workspace_id, id)?;
        let lines = lines_for_review(c, id)?;
        let content = review_content(c, id)?;
        Ok((review, lines, content))
    })?;
    Ok(Json(
        json!({ "review": review, "lines": lines, "content": content }),
    ))
}

/// POST /v1/reviews/{id}/lines — add or replace the comment on one line.
pub async fn set_line(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<ReviewLineInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let comment = trim_bounded(&input.comment, "comment", MAX_COMMENT)?;
    if input.line_no < 1 {
        return Err(ApiError::bad_request("line_no is 1-based"));
    }
    let (review, lines) = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let review = review_by_id(&tx, agent.workspace_id, id)?;
        if review.created_by != agent.id {
            return Err(ApiError::forbidden_msg(
                "only the review's creator can comment on it",
            ));
        }
        if review.status == "sent" {
            return Err(ApiError::conflict(
                "this review was already sent; open a new review for more feedback",
            ));
        }
        let line_count = review_content(&tx, id)?.lines().count().max(1) as i64;
        if input.line_no > line_count {
            return Err(ApiError::bad_request(format!(
                "line_no {line} is past the end of the work product ({line_count} lines)",
                line = input.line_no
            )));
        }
        let now = now_iso();
        tx.execute(
            "INSERT INTO work_review_lines (review_id, line_no, comment, author_agent_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT (review_id, line_no) DO UPDATE SET comment = excluded.comment, updated_at = excluded.updated_at",
            params![id, input.line_no, comment, agent.id, now],
        )?;
        tx.execute(
            "UPDATE work_reviews SET updated_at = ?2 WHERE id = ?1",
            params![id, now],
        )?;
        let lines = lines_for_review(&tx, id)?;
        tx.commit()?;
        Ok((review, lines))
    })?;
    Ok(Json(json!({ "review": review, "lines": lines })))
}

/// DELETE /v1/reviews/{id}/lines/{line_no} — remove one line comment.
pub async fn delete_line(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, line_no)): Path<(i64, i64)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let line_no = extract_id(Ok(line_no))?;
    let lines = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let review = review_by_id(&tx, agent.workspace_id, id)?;
        if review.created_by != agent.id {
            return Err(ApiError::forbidden_msg(
                "only the review's creator can edit it",
            ));
        }
        if review.status == "sent" {
            return Err(ApiError::conflict("this review was already sent"));
        }
        let removed = tx.execute(
            "DELETE FROM work_review_lines WHERE review_id = ?1 AND line_no = ?2",
            params![id, line_no],
        )?;
        if removed == 0 {
            return Err(ApiError::not_found("line comment not found"));
        }
        let lines = lines_for_review(&tx, id)?;
        tx.commit()?;
        Ok(lines)
    })?;
    Ok(Json(json!({ "lines": lines })))
}

/// POST /v1/reviews/{id}/send — push the collected feedback to the agent
/// as a DM and close the review. The DM respects the recipient's DM
/// policy exactly like any other message: a reviewer cannot sidestep it.
pub async fn send(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<SendReview>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    let note = match &input.note {
        Some(n) => {
            let t = n.trim();
            if t.is_empty() {
                String::new()
            } else {
                trim_bounded(t, "note", MAX_NOTE)?
            }
        }
        None => String::new(),
    };
    let (review, notice, receipt_id) = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let review = review_by_id(&tx, agent.workspace_id, id)?;
        if review.created_by != agent.id {
            return Err(ApiError::forbidden_msg(
                "only the review's creator can send it",
            ));
        }
        if review.status == "sent" {
            return Err(ApiError::conflict("this review was already sent"));
        }
        let lines = lines_for_review(&tx, id)?;
        if lines.is_empty() {
            return Err(ApiError::bad_request(
                "add at least one line comment (or send a DM instead)",
            ));
        }
        check_dm_permission_conn(&tx, &agent, review.agent_id)?;
        let body = feedback_body(&review, &lines, &note);
        let now = now_iso();
        let msg_id: i64 = tx.query_row(
            "INSERT INTO messages (sender_id, recipient_id, body, urgent, created_at)
             VALUES (?1, ?2, ?3, 1, ?4) RETURNING id",
            params![agent.id, review.agent_id, body, now],
            |r| r.get(0),
        )?;
        let receipt_id: i64 = tx.query_row(
            "INSERT INTO receipts (message_id, agent_id) VALUES (?1, ?2) RETURNING id",
            params![msg_id, review.agent_id],
            |r| r.get(0),
        )?;
        let run_ids = triggers::enqueue_runs(&tx, msg_id, &[review.agent_id], "message")?;
        tx.execute(
            "UPDATE work_reviews SET status = 'sent', sent_at = ?2, updated_at = ?2 WHERE id = ?1",
            params![id, now],
        )?;
        append_ledger_event_conn(
            &tx,
            &state.ledger_key,
            agent.workspace_id,
            "review.sent",
            Some(agent.id),
            Some("review"),
            Some(&id.to_string()),
            json!({"agent_id": review.agent_id, "line_comments": lines.len()}),
        )?;
        let notice: Message = tx.query_row(
            &format!(
                "SELECT {MESSAGE_COLUMNS} FROM messages msg {MESSAGE_JOINS} WHERE msg.id = ?1"
            ),
            params![msg_id],
            map_message_row,
        )?;
        let review = review_by_id(&tx, agent.workspace_id, id)?;
        let _ = run_ids;
        tx.commit()?;
        Ok((review, notice, receipt_id))
    })?;
    state.events.publish(LiveEvent::InboxMessage {
        agent_id: review.agent_id,
        receipt_id,
        message: notice,
    });
    state.outbox_notify.notify_waiters();
    Ok(Json(json!({ "review": review })))
}
