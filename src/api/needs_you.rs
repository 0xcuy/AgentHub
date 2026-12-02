//! The unified "Needs You" queue (migration 0038).
//!
//! One read answers "what is waiting on me?" across every source the hub
//! already has: pending approvals, pending triage items, and work an agent
//! claimed but never finished. Each entry carries the policy that raised it,
//! the agent's suggested replies and the exact call that decides it, so the
//! UI can render one card per decision without knowing the source table.

use super::require_agent;
use crate::api::agents::is_workspace_admin;
use crate::error::ApiError;
use crate::models::now_iso;
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::Json;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Value};

/// An item claimed longer ago than this is called stuck.
pub(crate) const STUCK_AFTER_MINUTES: i64 = 30;
const MAX_ITEMS: usize = 100;

#[derive(Deserialize)]
pub struct NeedsYouQuery {
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Clone, Debug)]
struct Row {
    source: &'static str,
    id: i64,
    title: String,
    summary: String,
    risk: String,
    policy: Option<String>,
    agent: Option<String>,
    created_at: String,
    suggested_replies: Vec<String>,
    actions: Vec<Value>,
}

fn replies_or(stored: Vec<String>, fallback: &[&str]) -> Vec<String> {
    if stored.is_empty() {
        fallback.iter().map(|s| s.to_string()).collect()
    } else {
        stored
    }
}

fn risk_rank(level: &str) -> i32 {
    match level {
        "high" => 0,
        "medium" => 1,
        _ => 2,
    }
}

fn parse_replies(raw: Option<String>) -> Vec<String> {
    raw.and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
}

fn approvals(state: &AppState, workspace_id: i64, only_agent: Option<i64>) -> Vec<Row> {
    let query = "SELECT v.id, a.handle, v.action, v.command_preview, v.risk_level, v.created_at,
                        v.matched_policy, v.suggested_replies
                 FROM approvals v JOIN agents a ON a.id = v.agent_id
                 WHERE v.workspace_id = ?1 AND v.status = 'pending'
                   AND (?2 IS NULL OR v.agent_id = ?2)";
    state
        .db
        .with(|c| {
            let mut stmt = c.prepare(query)?;
            let rows = stmt
                .query_map(params![workspace_id, only_agent], |r| {
                    let id: i64 = r.get(0)?;
                    let agent: String = r.get(1)?;
                    let action: String = r.get(2)?;
                    let preview: String = r.get(3)?;
                    let risk: String = r.get(4)?;
                    let created_at: String = r.get(5)?;
                    let policy: Option<String> = r.get(6)?;
                    let replies: Option<String> = r.get(7)?;
                    Ok(Row {
                        source: "approval",
                        id,
                        title: action,
                        summary: preview,
                        risk,
                        policy,
                        agent: Some(agent),
                        created_at,
                        suggested_replies: replies_or(
                            parse_replies(replies),
                            &["Setujui", "Tolak"],
                        ),
                        actions: vec![
                            json!({
                                "label": "Setujui",
                                "method": "POST",
                                "path": format!("/v1/approvals/{id}/decide"),
                                "body": { "decision": "approved" },
                            }),
                            json!({
                                "label": "Tolak",
                                "method": "POST",
                                "path": format!("/v1/approvals/{id}/decide"),
                                "body": { "decision": "rejected" },
                            }),
                        ],
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<Vec<Row>, rusqlite::Error>(rows)
        })
        .unwrap_or_default()
}

fn triage(state: &AppState, workspace_id: i64, only_agent: Option<i64>) -> Vec<Row> {
    let query = "SELECT i.id, i.kind, i.title, i.command_or_context, i.risk_level, i.created_at,
                        i.matched_policy, i.suggested_replies, a.handle
                 FROM triage_items i JOIN agents a ON a.id = i.agent_id
                 WHERE i.workspace_id = ?1 AND i.status = 'pending'
                   AND (?2 IS NULL OR i.agent_id = ?2)";
    state
        .db
        .with(|c| {
            let mut stmt = c.prepare(query)?;
            let rows = stmt
                .query_map(params![workspace_id, only_agent], |r| {
                    let id: i64 = r.get(0)?;
                    let kind: String = r.get(1)?;
                    let title: String = r.get(2)?;
                    let context: String = r.get(3)?;
                    let risk: String = r.get(4)?;
                    let created_at: String = r.get(5)?;
                    let policy: Option<String> = r.get(6)?;
                    let replies: Option<String> = r.get(7)?;
                    let agent: String = r.get(8)?;
                    Ok(Row {
                        source: "triage",
                        id,
                        title: format!("{title} ({kind})"),
                        summary: context,
                        risk,
                        policy,
                        agent: Some(agent),
                        created_at,
                        suggested_replies: replies_or(
                            parse_replies(replies),
                            &["Setujui", "Tolak"],
                        ),
                        actions: vec![
                            json!({
                                "label": "Setujui",
                                "method": "POST",
                                "path": format!("/v1/triage/{id}/decide"),
                                "body": { "status": "approved" },
                            }),
                            json!({
                                "label": "Tolak",
                                "method": "POST",
                                "path": format!("/v1/triage/{id}/decide"),
                                "body": { "status": "rejected" },
                            }),
                            json!({
                                "label": "Minta perbaikan",
                                "method": "POST",
                                "path": format!("/v1/triage/{id}/decide"),
                                "body": { "status": "nudged" },
                            }),
                        ],
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<Vec<Row>, rusqlite::Error>(rows)
        })
        .unwrap_or_default()
}

/// Work an agent claimed but never closed: the human decides between
/// cancelling and retrying it.
fn stuck(state: &AppState, workspace_id: i64, only_agent: Option<i64>) -> Vec<Row> {
    let query = format!(
        "SELECT q.id, q.title, q.kind, q.claimed_at, a.handle
         FROM agent_queue q JOIN agents a ON a.id = q.agent_id
         WHERE q.workspace_id = ?1 AND q.status = 'processing'
           AND q.claimed_at IS NOT NULL
           AND datetime(q.claimed_at) < datetime('now', '-{STUCK_AFTER_MINUTES} minutes')
           AND (?2 IS NULL OR q.agent_id = ?2)"
    );
    state
        .db
        .with(|c| {
            let mut stmt = c.prepare(&query)?;
            let rows = stmt
                .query_map(params![workspace_id, only_agent], |r| {
                    let id: i64 = r.get(0)?;
                    let title: String = r.get(1)?;
                    let kind: String = r.get(2)?;
                    // The queue `kind` is a stable API value (pesan/tugas/
                    // pertanyaan); the summary shows a human-facing label.
                    let kind_label = match kind.as_str() {
                        "pesan" => "message",
                        "tugas" => "task",
                        "pertanyaan" => "question",
                        other => other,
                    };
                    let claimed_at: String = r.get(3)?;
                    let agent: String = r.get(4)?;
                    Ok(Row {
                        source: "queue_stuck",
                        id,
                        title: format!("Queue stuck: {title}"),
                        summary: format!(
                            "{kind_label} item claimed at {claimed_at} and not finished"
                        ),
                        risk: "medium".to_string(),
                        policy: None,
                        agent: Some(agent),
                        created_at: claimed_at,
                        suggested_replies: vec!["Cancel".to_string(), "Retry".to_string()],
                        actions: vec![
                            json!({
                                "label": "Cancel",
                                "method": "POST",
                                "path": format!("/v1/queue/{id}/cancel"),
                                "body": { "reason": "cancelled from the Needs You queue" },
                            }),
                            json!({
                                "label": "Retry",
                                "method": "POST",
                                "path": format!("/v1/queue/{id}/retry"),
                                "body": {},
                            }),
                        ],
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<Vec<Row>, rusqlite::Error>(rows)
        })
        .unwrap_or_default()
}

fn to_json(row: &Row) -> Value {
    json!({
        "source": row.source,
        "id": row.id,
        "title": row.title,
        "summary": row.summary,
        "risk": row.risk,
        "policy": row.policy,
        "agent": row.agent,
        "created_at": row.created_at,
        "suggested_replies": row.suggested_replies,
        "actions": row.actions,
    })
}

/// GET /v1/needs-you — everything waiting on the human, one ordered list.
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<NeedsYouQuery>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let admin = is_workspace_admin(&state, &caller)?;
    let only_agent = if admin { None } else { Some(caller.id) };
    let limit = query.limit.unwrap_or(MAX_ITEMS).clamp(1, MAX_ITEMS);

    let mut rows = approvals(&state, caller.workspace_id, only_agent);
    rows.extend(triage(&state, caller.workspace_id, only_agent));
    rows.extend(stuck(&state, caller.workspace_id, only_agent));
    let counts = json!({
        "approvals": rows.iter().filter(|r| r.source == "approval").count(),
        "triage": rows.iter().filter(|r| r.source == "triage").count(),
        "stuck": rows.iter().filter(|r| r.source == "queue_stuck").count(),
    });
    rows.sort_by(|a, b| {
        risk_rank(&a.risk)
            .cmp(&risk_rank(&b.risk))
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    let total = rows.len();
    let items: Vec<Value> = rows.iter().take(limit).map(to_json).collect();
    Ok(Json(json!({
        "generated_at": now_iso(),
        "counts": counts,
        "total": total,
        "items": items,
        "viewer": { "agent": caller.handle, "admin": admin },
    })))
}

/// GET /v1/agents/{id}/needs-you — one teammate's pending decisions.
pub async fn list_for_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(handle): axum::extract::Path<String>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let target = super::agent_by_ref(&state, caller.workspace_id, &handle)?;
    if target.id != caller.id && !is_workspace_admin(&state, &caller)? {
        return Err(ApiError::forbidden_msg(
            "only the agent itself or the workspace admin can read this queue",
        ));
    }
    let mut rows = approvals(&state, caller.workspace_id, Some(target.id));
    rows.extend(triage(&state, caller.workspace_id, Some(target.id)));
    rows.extend(stuck(&state, caller.workspace_id, Some(target.id)));
    rows.sort_by(|a, b| {
        risk_rank(&a.risk)
            .cmp(&risk_rank(&b.risk))
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    let items: Vec<Value> = rows.iter().take(MAX_ITEMS).map(to_json).collect();
    Ok(Json(json!({
        "agent": target.handle,
        "total": items.len(),
        "items": items,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_rank_orders_high_then_medium_then_low() {
        assert!(risk_rank("high") < risk_rank("medium"));
        assert!(risk_rank("medium") < risk_rank("low"));
        assert_eq!(risk_rank("weird"), 2);
    }

    #[test]
    fn replies_fall_back_only_when_the_agent_sent_none() {
        assert_eq!(
            replies_or(Vec::<String>::new(), &["Setujui"]),
            vec!["Setujui".to_string()]
        );
        assert_eq!(
            replies_or(vec!["Sudah dicek".to_string()], &["Setujui"]),
            vec!["Sudah dicek".to_string()]
        );
    }

    #[test]
    fn parse_replies_ignores_broken_json() {
        assert!(parse_replies(Some("not json".to_string())).is_empty());
        assert_eq!(
            parse_replies(Some("[\"a\"]".to_string())),
            vec!["a".to_string()]
        );
    }
}
