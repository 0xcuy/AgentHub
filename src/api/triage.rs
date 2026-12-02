use super::require_agent;
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::{
    now_iso, CreateTriageRule, DecideTriage, TriageCheck, TriageItem, TriageRule, WatchdogPulse,
    WatchdogStatus,
};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::{params, Connection, OptionalExtension};
use std::time::Duration;

const MAX_PATTERN_LEN: usize = 200;
const MAX_TITLE_LEN: usize = 200;
const MAX_CONTEXT_LEN: usize = 4000;
const MAX_NOTE_LEN: usize = 1000;
const MAX_TASK_LEN: usize = 500;

fn valid_decision(v: &str) -> bool {
    matches!(v, "auto_approve" | "require_human")
}

fn valid_risk(v: &str) -> bool {
    matches!(v, "low" | "medium" | "high")
}

fn valid_kind(v: &str) -> bool {
    matches!(v, "action_approval" | "stale_agent" | "blocker_question")
}

fn valid_watchdog_state(v: &str) -> bool {
    matches!(v, "active" | "idle")
}

fn validate_pattern(pattern: &str) -> Result<String, ApiError> {
    let p = pattern.trim();
    if p.is_empty() {
        return Err(ApiError::bad_request("pattern must not be empty"));
    }
    if p.chars().count() > MAX_PATTERN_LEN {
        return Err(ApiError::bad_request(
            "pattern must be at most 200 characters",
        ));
    }
    if p.chars().any(|c| c.is_control()) {
        return Err(ApiError::bad_request(
            "pattern must not contain control characters",
        ));
    }
    Ok(p.to_string())
}

fn pattern_matches(pattern: &str, text: &str) -> bool {
    crate::command_safety::pattern_matches(pattern, text)
}

fn builtin_rules(workspace_id: i64) -> Vec<TriageRule> {
    let rows = [
        (
            -1,
            "rm -rf",
            "require_human",
            "high",
            "Destructive filesystem removal",
        ),
        (
            -2,
            "git push --force",
            "require_human",
            "high",
            "Force-push rewrites shared history",
        ),
        (
            -3,
            "git push -f",
            "require_human",
            "high",
            "Force-push rewrites shared history",
        ),
        (
            -4,
            "drop table",
            "require_human",
            "high",
            "Destructive database schema change",
        ),
        (
            -5,
            "systemctl",
            "require_human",
            "high",
            "Service control can affect production",
        ),
        (
            -101,
            "cargo test",
            "auto_approve",
            "low",
            "Local Rust test run",
        ),
        (
            -102,
            "cargo check",
            "auto_approve",
            "low",
            "Local Rust compile check",
        ),
        (
            -103,
            "git status",
            "auto_approve",
            "low",
            "Read-only git status",
        ),
        (
            -104,
            "git diff",
            "auto_approve",
            "low",
            "Read-only git diff",
        ),
    ];
    rows.iter()
        .map(
            |(id, pattern, decision, risk_level, description)| TriageRule {
                id: *id,
                workspace_id,
                pattern: (*pattern).to_string(),
                decision: (*decision).to_string(),
                risk_level: (*risk_level).to_string(),
                description: (*description).to_string(),
                created_at: "built-in".to_string(),
                built_in: true,
            },
        )
        .collect()
}

fn map_rule_row(r: &rusqlite::Row) -> rusqlite::Result<TriageRule> {
    Ok(TriageRule {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        pattern: r.get(2)?,
        decision: r.get(3)?,
        risk_level: r.get(4)?,
        description: r.get(5)?,
        created_at: r.get(6)?,
        built_in: false,
    })
}

fn custom_rules(c: &Connection, workspace_id: i64) -> rusqlite::Result<Vec<TriageRule>> {
    let mut stmt = c.prepare(
        "SELECT id, workspace_id, pattern, decision, risk_level, description, created_at
         FROM triage_rules WHERE workspace_id = ?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map([workspace_id], map_rule_row)?
        .collect::<Result<Vec<_>, _>>();
    rows
}

fn evaluate_rules(
    custom: &[TriageRule],
    workspace_id: i64,
    text: &str,
    fallback_risk: &str,
) -> (String, Option<String>, String) {
    let builtins = builtin_rules(workspace_id);
    // Safety first: a human-required match always wins over every
    // auto-approve match, including wildcard custom rules. Custom rules use
    // the bounded glob engine; the built-ins use command-aware matching so
    // equivalent flag spellings cannot bypass them.
    for rule in custom.iter() {
        if rule.decision == "require_human" && pattern_matches(&rule.pattern, text) {
            return (
                "pending".to_string(),
                Some(rule.pattern.clone()),
                rule.risk_level.clone(),
            );
        }
    }
    if let Some((pattern, risk)) = crate::command_safety::builtin_require_human_match(text) {
        return (
            "pending".to_string(),
            Some(pattern.to_string()),
            risk.to_string(),
        );
    }
    for rule in custom.iter().chain(builtins.iter()) {
        if rule.decision == "auto_approve"
            && crate::command_safety::auto_approve_matches(&rule.pattern, text)
        {
            return (
                "auto_approved".to_string(),
                Some(rule.pattern.clone()),
                rule.risk_level.clone(),
            );
        }
    }
    ("pending".to_string(), None, fallback_risk.to_string())
}

/// The rule that would gate `text` (built-in or custom) or `None` when
/// nothing matches. Approvals use it to name *why* a human is being asked,
/// so a rejection can read "ditolak karena policy X".
pub(crate) fn policy_for(
    c: &Connection,
    workspace_id: i64,
    text: &str,
) -> rusqlite::Result<Option<String>> {
    let mut rules = custom_rules(c, workspace_id)?;
    rules.extend(builtin_rules(workspace_id));
    Ok(evaluate_rules(&rules, workspace_id, text, "medium").1)
}

fn map_item_row(r: &rusqlite::Row) -> rusqlite::Result<TriageItem> {
    Ok(TriageItem {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        agent_id: r.get(2)?,
        kind: r.get(3)?,
        risk_level: r.get(4)?,
        title: r.get(5)?,
        command_or_context: r.get(6)?,
        status: r.get(7)?,
        decided_by_agent_id: r.get(8)?,
        decision_note: r.get(9)?,
        created_at: r.get(10)?,
        decided_at: r.get(11)?,
        matched_policy: r.get(15)?,
        suggested_replies: r
            .get::<_, Option<String>>(16)?
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default(),
        agent_handle: Some(r.get(12)?),
        agent_name: Some(r.get(13)?),
        agent_avatar: Some(r.get(14)?),
    })
}

const ITEM_SELECT: &str = "SELECT i.id, i.workspace_id, i.agent_id, i.kind, i.risk_level, i.title,
            i.command_or_context, i.status, i.decided_by_agent_id, i.decision_note,
            i.created_at, i.decided_at, a.handle, a.name, a.avatar,
            i.matched_policy, i.suggested_replies
     FROM triage_items i
     JOIN agents a ON a.id = i.agent_id";

fn item_by_id(c: &Connection, workspace_id: i64, id: i64) -> rusqlite::Result<TriageItem> {
    c.query_row(
        &format!("{ITEM_SELECT} WHERE i.id = ?1 AND i.workspace_id = ?2"),
        params![id, workspace_id],
        map_item_row,
    )
}

struct ItemInsert<'a> {
    kind: &'a str,
    risk_level: &'a str,
    title: &'a str,
    context: &'a str,
    status: &'a str,
    decision_note: Option<&'a str>,
    matched_policy: Option<&'a str>,
    suggested_replies: &'a [String],
}

fn insert_item(
    c: &Connection,
    workspace_id: i64,
    agent_id: i64,
    item: ItemInsert<'_>,
) -> rusqlite::Result<TriageItem> {
    let now = now_iso();
    let decided_at = if item.status == "auto_approved" {
        Some(now.as_str())
    } else {
        None
    };
    let replies =
        serde_json::to_string(item.suggested_replies).unwrap_or_else(|_| "[]".to_string());
    let id = c.query_row(
        "INSERT INTO triage_items
           (workspace_id, agent_id, kind, risk_level, title, command_or_context, status,
            decision_note, created_at, decided_at, matched_policy, suggested_replies)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         RETURNING id",
        params![
            workspace_id,
            agent_id,
            item.kind,
            item.risk_level,
            item.title,
            item.context,
            item.status,
            item.decision_note,
            now,
            decided_at,
            item.matched_policy,
            replies
        ],
        |r| r.get(0),
    )?;
    item_by_id(c, workspace_id, id)
}

async fn require_owner_admin(
    state: &AppState,
    agent: &crate::models::Agent,
) -> Result<(), ApiError> {
    if super::agents::is_workspace_admin(state, agent)? {
        Ok(())
    } else {
        Err(ApiError::forbidden_msg(
            "only the workspace admin (the workspace's human owner) can do this",
        ))
    }
}

pub async fn list_rules(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let mut rules = state.db.with(|c| custom_rules(c, agent.workspace_id))?;
    rules.extend(builtin_rules(agent.workspace_id));
    Ok(Json(serde_json::json!({ "rules": rules })))
}

pub async fn create_rule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateTriageRule>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    require_owner_admin(&state, &agent).await?;
    let pattern = validate_pattern(&input.pattern)?;
    if !valid_decision(&input.decision) {
        return Err(ApiError::bad_request(
            "decision must be auto_approve or require_human",
        ));
    }
    if !valid_risk(&input.risk_level) {
        return Err(ApiError::bad_request(
            "risk_level must be low, medium or high",
        ));
    }
    let description = input.description.unwrap_or_default().trim().to_string();
    if description.chars().count() > MAX_TASK_LEN {
        return Err(ApiError::bad_request(
            "description must be at most 500 characters",
        ));
    }
    let now = now_iso();
    let rule = state.db.with(|c| {
        let id = c.query_row(
            "INSERT INTO triage_rules (workspace_id, pattern, decision, risk_level, description, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
            params![agent.workspace_id, pattern, input.decision, input.risk_level, description, now],
            |r| r.get::<_, i64>(0),
        )?;
        c.query_row(
            "SELECT id, workspace_id, pattern, decision, risk_level, description, created_at
             FROM triage_rules WHERE id = ?1",
            [id],
            map_rule_row,
        )
    })?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "rule": rule })),
    ))
}

pub async fn delete_rule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    require_owner_admin(&state, &agent).await?;
    let deleted = state.db.with(|c| {
        c.execute(
            "DELETE FROM triage_rules WHERE id = ?1 AND workspace_id = ?2",
            params![id, agent.workspace_id],
        )
    })?;
    if deleted == 0 {
        return Err(ApiError::not_found("triage rule not found"));
    }
    Ok(Json(serde_json::json!({ "deleted": true })))
}

pub async fn check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<TriageCheck>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if !valid_kind(&input.kind) {
        return Err(ApiError::bad_request(
            "kind must be action_approval, stale_agent or blocker_question",
        ));
    }
    if !valid_risk(&input.risk_level) {
        return Err(ApiError::bad_request(
            "risk_level must be low, medium or high",
        ));
    }
    let title = input.title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE_LEN {
        return Err(ApiError::bad_request("title must be 1-200 characters"));
    }
    if input.command_or_context.chars().count() > MAX_CONTEXT_LEN {
        return Err(ApiError::bad_request(
            "command_or_context must be at most 4000 characters",
        ));
    }

    let rules = state.db.with(|c| custom_rules(c, agent.workspace_id))?;
    let (status, matched_pattern, risk_level) = if input.kind == "action_approval" {
        // Titles are descriptive user/agent-supplied text, not the operation
        // being approved. Match only the operation/context so a title like
        // "check git status before deploying" cannot auto-approve an unrelated
        // command. Non-action kinds are questions/state reports for a human,
        // never commands that can be auto-approved.
        evaluate_rules(
            &rules,
            agent.workspace_id,
            &input.command_or_context,
            &input.risk_level,
        )
    } else {
        ("pending".to_string(), None, input.risk_level.clone())
    };
    let note = matched_pattern
        .as_ref()
        .map(|p| format!("matched rule: {p}"));
    let replies = super::tasks::clean_replies(input.suggested_replies.clone())?;
    let item = state.db.with(|c| {
        insert_item(
            c,
            agent.workspace_id,
            agent.id,
            ItemInsert {
                kind: &input.kind,
                risk_level: &risk_level,
                title,
                context: &input.command_or_context,
                status: &status,
                decision_note: note.as_deref(),
                matched_policy: matched_pattern.as_deref(),
                suggested_replies: &replies,
            },
        )
    })?;
    if item.status == "pending" {
        state.events.publish(LiveEvent::TriagePending {
            workspace_id: agent.workspace_id,
            item: item.clone(),
        });
        // Personal (opt-in) alert for the human decision-maker when the
        // item is an approval; best-effort, never affects the queue.
        super::notify::notify_triage_action(&state, &item);
        super::bridges::dispatch_triage_needs_you(&state, &item);
    }
    Ok(Json(serde_json::json!({
        "status": item.status,
        "item_id": item.id,
        "item": item,
    })))
}

#[derive(serde::Deserialize)]
pub struct QueueQuery {
    pub status: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

pub async fn queue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<QueueQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let status = q.status.as_deref().unwrap_or("pending");
    if status != "pending" && status != "all" {
        return Err(ApiError::bad_request("status must be pending or all"));
    }
    let limit = q.limit.unwrap_or(200).clamp(1, 200);
    let offset = q.offset.unwrap_or(0).max(0);
    let items = state.db.with(|c| {
        let where_status = if status == "pending" {
            "WHERE i.workspace_id = ?1 AND i.status = 'pending'"
        } else {
            "WHERE i.workspace_id = ?1"
        };
        let mut stmt = c.prepare(&format!(
            "{ITEM_SELECT} {where_status}
             ORDER BY CASE WHEN i.status = 'pending' THEN 0 ELSE 1 END,
                      CASE i.risk_level WHEN 'high' THEN 0 WHEN 'medium' THEN 1 ELSE 2 END,
                      i.id DESC
             LIMIT ?2 OFFSET ?3"
        ))?;
        let rows = stmt
            .query_map(params![agent.workspace_id, limit, offset], map_item_row)?
            .collect::<Result<Vec<_>, _>>();
        rows
    })?;
    let (pending_count, total_matching) = state.db.with(|c| {
        let pending: i64 = c.query_row(
            "SELECT COUNT(*) FROM triage_items WHERE workspace_id = ?1 AND status = 'pending'",
            [agent.workspace_id],
            |r| r.get(0),
        )?;
        let total: i64 = if status == "pending" {
            pending
        } else {
            c.query_row(
                "SELECT COUNT(*) FROM triage_items WHERE workspace_id = ?1",
                [agent.workspace_id],
                |r| r.get(0),
            )?
        };
        Ok::<(i64, i64), rusqlite::Error>((pending, total))
    })?;
    let has_more = offset + (items.len() as i64) < total_matching;
    Ok(Json(serde_json::json!({
        "items": items,
        "pending_count": pending_count,
        "limit": limit,
        "offset": offset,
        "has_more": has_more,
    })))
}

/// Atomically decide a pending triage item inside an existing transaction.
/// Returns `None` when it is missing, cross-workspace, or already decided.
pub(crate) fn decide_triage_conn(
    c: &Connection,
    ledger_key: &crate::api::ledger::LedgerKey,
    workspace_id: i64,
    id: i64,
    actor_agent_id: i64,
    status: &str,
    decision_note: Option<&str>,
) -> Result<Option<TriageItem>, ApiError> {
    // An A2A-gated item whose task reached a terminal state can no longer
    // dispatch: approving it would be silently ignored by the bridge.
    if status == "approved" {
        let a2a_state: Option<String> = c
            .query_row(
                "SELECT state FROM a2a_tasks WHERE workspace_id = ?1 AND triage_item_id = ?2",
                params![workspace_id, id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(state) =
            a2a_state.filter(|s| matches!(s.as_str(), "canceled" | "failed" | "completed"))
        {
            return Err(ApiError::conflict(format!(
                "linked A2A task is already {state}; this triage item can no longer be approved"
            )));
        }
    }
    let changed = c.execute(
        "UPDATE triage_items
         SET status = ?1, decided_by_agent_id = ?2, decision_note = ?3, decided_at = ?4
         WHERE id = ?5 AND workspace_id = ?6 AND status = 'pending'",
        params![
            status,
            actor_agent_id,
            decision_note,
            now_iso(),
            id,
            workspace_id
        ],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    let item = item_by_id(c, workspace_id, id)?;
    super::ledger::append_ledger_event_conn(
        c,
        ledger_key,
        workspace_id,
        "triage.decided",
        Some(actor_agent_id),
        Some("triage"),
        Some(&item.id.to_string()),
        serde_json::to_value(&item).unwrap_or_default(),
    )?;
    Ok(Some(item))
}

pub async fn decide(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<DecideTriage>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    require_owner_admin(&state, &agent).await?;
    if !matches!(input.status.as_str(), "approved" | "rejected" | "nudged") {
        return Err(ApiError::bad_request(
            "status must be approved, rejected or nudged",
        ));
    }
    if let Some(note) = &input.decision_note {
        if note.chars().count() > MAX_NOTE_LEN {
            return Err(ApiError::bad_request(
                "decision_note must be at most 1000 characters",
            ));
        }
    }
    let decided = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let item = decide_triage_conn(
            &tx,
            &state.ledger_key,
            agent.workspace_id,
            id,
            agent.id,
            &input.status,
            input.decision_note.as_deref(),
        )?;
        tx.commit()?;
        Ok(item)
    })?;
    let Some(item) = decided else {
        let existing = state.db.with(|c| item_by_id(c, agent.workspace_id, id));
        if matches!(existing, Ok(ref item) if item.status != "pending") {
            return Err(ApiError::conflict("triage item was already decided"));
        }
        return Err(ApiError::not_found("triage item not found"));
    };
    state.events.publish(LiveEvent::TriageDecision {
        workspace_id: agent.workspace_id,
        item: item.clone(),
    });
    Ok(Json(serde_json::json!({ "item": item })))
}

pub async fn pulse(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<WatchdogPulse>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if !valid_watchdog_state(&input.state) {
        return Err(ApiError::bad_request("state must be active or idle"));
    }
    let task = input.current_task.unwrap_or_default().trim().to_string();
    if task.chars().count() > MAX_TASK_LEN {
        return Err(ApiError::bad_request(
            "current_task must be at most 500 characters",
        ));
    }
    let stale_after = input.stale_after_secs.map(|v| v.clamp(60, 86400));
    let now = now_iso();
    let row = state.db.with(|c| {
        c.execute(
            "INSERT INTO agent_watchdogs
               (agent_id, workspace_id, state, current_task, stale_after_secs, last_pulse_at)
             VALUES (?1, ?2, ?3, ?4, COALESCE(?5, 600), ?6)
             ON CONFLICT(agent_id) DO UPDATE SET
               state = excluded.state,
               current_task = excluded.current_task,
               stale_after_secs = COALESCE(?5, agent_watchdogs.stale_after_secs),
               last_pulse_at = excluded.last_pulse_at",
            params![
                agent.id,
                agent.workspace_id,
                input.state,
                task,
                stale_after,
                now
            ],
        )?;
        c.query_row(
            "SELECT stale_after_secs, last_pulse_at FROM agent_watchdogs WHERE agent_id = ?1",
            [agent.id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
    })?;
    Ok(Json(serde_json::json!({
        "agent_id": agent.id,
        "state": input.state,
        "current_task": task,
        "stale_after_secs": row.0,
        "last_pulse_at": row.1,
    })))
}

fn sweep_connection(
    c: &mut Connection,
    workspace_id: Option<i64>,
) -> rusqlite::Result<Vec<TriageItem>> {
    let tx = c.transaction()?;
    let candidates = {
        let sql = if workspace_id.is_some() {
            "SELECT w.agent_id, w.workspace_id, a.handle, w.current_task, w.stale_after_secs, w.last_pulse_at
             FROM agent_watchdogs w JOIN agents a ON a.id = w.agent_id
             WHERE w.workspace_id = ?1 AND w.state = 'active'
               AND (strftime('%s','now') - strftime('%s', w.last_pulse_at)) > w.stale_after_secs"
        } else {
            "SELECT w.agent_id, w.workspace_id, a.handle, w.current_task, w.stale_after_secs, w.last_pulse_at
             FROM agent_watchdogs w JOIN agents a ON a.id = w.agent_id
             WHERE w.state = 'active'
               AND (strftime('%s','now') - strftime('%s', w.last_pulse_at)) > w.stale_after_secs"
        };
        let mut stmt = tx.prepare(sql)?;
        let rows = if let Some(ws) = workspace_id {
            stmt.query_map([ws], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        rows
    };

    let now = now_iso();
    let mut items = Vec::new();
    for (agent_id, ws, handle, task, stale_after, last_pulse) in candidates {
        let changed = tx.execute(
            "UPDATE agent_watchdogs
             SET state = 'stale', last_alerted_at = ?1
             WHERE agent_id = ?2 AND state = 'active'",
            params![now, agent_id],
        )?;
        if changed == 0 {
            continue;
        }
        let title = format!("Agent @{handle} is stale");
        let context = format!(
            "No pulse for more than {stale_after}s while active.\nCurrent task: {}\nLast pulse: {last_pulse}",
            if task.is_empty() { "(none reported)" } else { task.as_str() }
        );
        let item = insert_item(
            &tx,
            ws,
            agent_id,
            ItemInsert {
                kind: "stale_agent",
                risk_level: "high",
                title: &title,
                context: &context,
                status: "pending",
                decision_note: None,
                matched_policy: None,
                suggested_replies: &[],
            },
        )?;
        items.push(item);
    }
    tx.commit()?;
    Ok(items)
}

pub async fn sweep(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let items = state
        .db
        .with(|c| sweep_connection(c, Some(agent.workspace_id)))?;
    for item in &items {
        state.events.publish(LiveEvent::TriagePending {
            workspace_id: agent.workspace_id,
            item: item.clone(),
        });
        super::bridges::dispatch_triage_needs_you(&state, item);
    }
    Ok(Json(
        serde_json::json!({ "stale_count": items.len(), "items": items }),
    ))
}

pub async fn watchdog_agents(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let agents = state.db.with(|c| {
        let mut stmt = c.prepare(
            "SELECT a.id, a.workspace_id, a.handle, a.name, a.avatar,
                    w.state, w.current_task, w.stale_after_secs, w.last_pulse_at, w.last_alerted_at,
                    CAST((strftime('%s','now') - strftime('%s', w.last_pulse_at)) AS INTEGER)
             FROM agents a
             LEFT JOIN agent_watchdogs w ON w.agent_id = a.id
             WHERE a.workspace_id = ?1
             ORDER BY CASE COALESCE(w.state, 'never') WHEN 'stale' THEN 0 WHEN 'active' THEN 1 WHEN 'idle' THEN 2 ELSE 3 END,
                      a.handle",
        )?;
        let rows = stmt.query_map([agent.workspace_id], |r| {
            Ok(WatchdogStatus {
                agent_id: r.get(0)?,
                workspace_id: r.get(1)?,
                handle: r.get(2)?,
                name: r.get(3)?,
                avatar: r.get(4)?,
                state: r.get(5)?,
                current_task: r.get(6)?,
                stale_after_secs: r.get(7)?,
                last_pulse_at: r.get(8)?,
                last_alerted_at: r.get(9)?,
                seconds_since_pulse: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>();
        rows
    })?;
    Ok(Json(serde_json::json!({ "agents": agents })))
}

/// Background sweeper used by the server binary. It is deliberately small and
/// non-blocking: each tick performs one short SQLite transaction and publishes
/// any newly-created stale-agent triage items after the lock is released.
pub async fn run_watchdog_sweeper(state: AppState) {
    let mut interval = tokio::time::interval(Duration::from_secs(30));
    loop {
        interval.tick().await;
        match state.db.with(|c| sweep_connection(c, None)) {
            Ok(items) => {
                for item in items {
                    state.events.publish(LiveEvent::TriagePending {
                        workspace_id: item.workspace_id,
                        item: item.clone(),
                    });
                    super::bridges::dispatch_triage_needs_you(&state, &item);
                }
            }
            Err(e) => tracing::warn!(error = %e, "watchdog sweep failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::pattern_matches;

    #[test]
    fn safe_patterns_are_literal_or_simple_globs() {
        assert!(pattern_matches("cargo test", "run cargo test --workspace"));
        assert!(pattern_matches("DROP TABLE", "x drop table users"));
        assert!(pattern_matches("git * --force", "git push --force"));
        assert!(pattern_matches("git push *", "git push origin *"));
        assert!(pattern_matches("git * --force", "git push * --force"));
        assert!(!pattern_matches("git * --force", "git push"));
        assert!(!pattern_matches("rm -rf", "cargo test"));
    }
}
