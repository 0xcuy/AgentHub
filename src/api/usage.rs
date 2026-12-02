use super::{extract_id, require_agent};
use crate::api::agents::is_workspace_admin;
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::{now_iso, Agent};
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use rusqlite::params;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageReport {
    pub run_id: Option<i64>,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    #[serde(default)]
    pub cached_tokens: i64,
    pub cost_usd: f64,
    pub step_name: Option<String>,
    pub error_signature: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetBudget {
    /// Null clears the daily dollar cap. Zero is valid: any positive-cost
    /// report exceeds it.
    pub daily_budget_usd: Option<f64>,
    pub max_repeated_errors: i64,
}

struct GuardPolicy {
    daily_budget_usd: Option<f64>,
    max_repeated_errors: i64,
    circuit_state: String,
    tripped_reason: Option<String>,
    tripped_at: Option<String>,
    reset_at: Option<String>,
}

struct ReportOutcome {
    allowed: bool,
    circuit_state: String,
    tripped_reason: Option<String>,
    today_cost_usd: f64,
    remaining_budget_usd: Option<f64>,
    repeated_error_count: i64,
    event_id: Option<i64>,
    just_tripped: bool,
}

fn map_policy_row(r: &rusqlite::Row) -> rusqlite::Result<GuardPolicy> {
    Ok(GuardPolicy {
        daily_budget_usd: r.get(0)?,
        max_repeated_errors: r.get(1)?,
        circuit_state: r.get(2)?,
        tripped_reason: r.get(3)?,
        tripped_at: r.get(4)?,
        reset_at: r.get(5)?,
    })
}

const MAX_REPORT_TOKENS: i64 = 100_000_000;
const BUDGET_EPSILON: f64 = 1e-9;

const POLICY_COLS: &str =
    "daily_budget_usd, max_repeated_errors, circuit_state, tripped_reason, tripped_at, reset_at";

fn policy_for(
    c: &rusqlite::Connection,
    workspace_id: i64,
    agent_id: i64,
) -> rusqlite::Result<GuardPolicy> {
    c.query_row(
        &format!(
            "SELECT {POLICY_COLS} FROM agent_guard_policies WHERE workspace_id = ?1 AND agent_id = ?2"
        ),
        params![workspace_id, agent_id],
        map_policy_row,
    )
}

fn ensure_policy(
    c: &rusqlite::Connection,
    workspace_id: i64,
    agent_id: i64,
) -> rusqlite::Result<GuardPolicy> {
    c.execute(
        "INSERT OR IGNORE INTO agent_guard_policies (agent_id, workspace_id, updated_at)
         VALUES (?1, ?2, ?3)",
        params![agent_id, workspace_id, now_iso()],
    )?;
    policy_for(c, workspace_id, agent_id)
}

fn utc_day_start() -> String {
    chrono::Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("midnight is valid")
        .and_utc()
        .to_rfc3339()
}

fn hours_ago(hours: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::hours(hours)).to_rfc3339()
}

fn today_cost(c: &rusqlite::Connection, workspace_id: i64, agent_id: i64) -> rusqlite::Result<f64> {
    c.query_row(
        "SELECT COALESCE(SUM(cost_usd), 0.0) FROM agent_usage_events
         WHERE workspace_id = ?1 AND agent_id = ?2 AND created_at >= ?3",
        params![workspace_id, agent_id, utc_day_start()],
        |r| r.get(0),
    )
}

fn consecutive_error_count(
    c: &rusqlite::Connection,
    workspace_id: i64,
    agent_id: i64,
    reset_at: Option<&str>,
    limit: i64,
) -> rusqlite::Result<i64> {
    let mut stmt = c.prepare(
        "SELECT error_signature FROM agent_usage_events
         WHERE workspace_id = ?1 AND agent_id = ?2
           AND (?3 IS NULL OR created_at > ?3)
         ORDER BY id DESC LIMIT ?4",
    )?;
    let rows = stmt
        .query_map(params![workspace_id, agent_id, reset_at, limit], |r| {
            r.get::<_, Option<String>>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let Some(first) = rows.first().and_then(|v| v.as_deref()) else {
        return Ok(0);
    };
    if first.trim().is_empty() {
        return Ok(0);
    }
    Ok(rows
        .iter()
        .take_while(|sig| sig.as_deref() == Some(first))
        .count() as i64)
}

fn budget_exceeded(cost: f64, budget: f64) -> bool {
    cost > budget + BUDGET_EPSILON
}

fn guard_trip_reason(policy: &GuardPolicy, cost: f64, repeated: i64) -> Option<&'static str> {
    if policy
        .daily_budget_usd
        .is_some_and(|budget| budget_exceeded(cost, budget))
    {
        Some("budget_exceeded")
    } else if repeated >= policy.max_repeated_errors {
        Some("repeated_error_loop")
    } else {
        None
    }
}

/// Internal circuit check for server-side executors. The public report API is
/// intentionally agent-authenticated, but the built-in runner spends the
/// workspace key itself and must enforce exactly the same policy row.
pub(crate) fn cloud_circuit_open(
    c: &rusqlite::Connection,
    workspace_id: i64,
    agent_id: i64,
) -> rusqlite::Result<bool> {
    Ok(ensure_policy(c, workspace_id, agent_id)?.circuit_state == "open")
}

/// Record one server-side model invocation and apply the circuit-breaker
/// policy atomically. Returns the trip reason when this event opened the
/// circuit. Unlike the public endpoint there is no caller-confusion check:
/// the runner already proved the run belongs to this agent in this workspace.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_cloud_usage_tx(
    tx: &rusqlite::Transaction<'_>,
    workspace_id: i64,
    agent_id: i64,
    run_id: i64,
    model: &str,
    input_tokens: i64,
    output_tokens: i64,
    cached_tokens: i64,
    cost_usd: f64,
    error_signature: Option<&str>,
) -> rusqlite::Result<Option<&'static str>> {
    let policy = ensure_policy(tx, workspace_id, agent_id)?;
    // Even when another concurrent invocation already opened the circuit,
    // this provider call still happened and must remain billable/auditable.
    tx.execute(
        "INSERT INTO agent_usage_events
           (workspace_id, agent_id, run_id, model, input_tokens, output_tokens,
            cached_tokens, cost_usd, step_name, error_signature, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'cloud_runner', ?9, ?10)",
        params![
            workspace_id,
            agent_id,
            run_id,
            model,
            input_tokens.max(0),
            output_tokens.max(0),
            cached_tokens.max(0),
            if cost_usd.is_finite() {
                cost_usd.max(0.0)
            } else {
                0.0
            },
            error_signature,
            now_iso(),
        ],
    )?;
    let cost = today_cost(tx, workspace_id, agent_id)?;
    let repeated = consecutive_error_count(
        tx,
        workspace_id,
        agent_id,
        policy.reset_at.as_deref(),
        policy.max_repeated_errors,
    )?;
    let reason = guard_trip_reason(&policy, cost, repeated);
    if let Some(reason) = reason {
        let now = now_iso();
        tx.execute(
            "UPDATE agent_guard_policies
             SET circuit_state = 'open', tripped_reason = ?1, tripped_at = ?2, updated_at = ?2
             WHERE workspace_id = ?3 AND agent_id = ?4",
            params![reason, now, workspace_id, agent_id],
        )?;
    }
    Ok(reason)
}

fn usage_status_json(
    allowed: bool,
    policy: &GuardPolicy,
    today_cost_usd: f64,
    repeated_error_count: i64,
    event_id: Option<i64>,
) -> serde_json::Value {
    let remaining_budget_usd = policy
        .daily_budget_usd
        .map(|budget| (budget - today_cost_usd).max(0.0));
    serde_json::json!({
        "allowed": allowed,
        "circuit_state": policy.circuit_state,
        "tripped_reason": policy.tripped_reason,
        "tripped_at": policy.tripped_at,
        "today_cost_usd": today_cost_usd,
        "daily_budget_usd": policy.daily_budget_usd,
        "remaining_budget_usd": remaining_budget_usd,
        "max_repeated_errors": policy.max_repeated_errors,
        "repeated_error_count": repeated_error_count,
        "event_id": event_id,
    })
}

fn short_text(v: Option<String>, max_chars: usize) -> Option<String> {
    v.map(|s| s.trim().chars().take(max_chars).collect::<String>())
        .filter(|s| !s.is_empty())
}

fn validate_report(input: &UsageReport) -> Result<(), ApiError> {
    if input.model.trim().is_empty() || input.model.chars().count() > 120 {
        return Err(ApiError::bad_request("model must be 1-120 characters"));
    }
    if input.input_tokens < 0
        || input.output_tokens < 0
        || input.cached_tokens < 0
        || input.input_tokens > MAX_REPORT_TOKENS
        || input.output_tokens > MAX_REPORT_TOKENS
        || input.cached_tokens > MAX_REPORT_TOKENS
    {
        return Err(ApiError::bad_request(
            "token counts must be non-negative and at most 100000000 per report",
        ));
    }
    if !input.cost_usd.is_finite() || input.cost_usd < 0.0 {
        return Err(ApiError::bad_request(
            "cost_usd must be a non-negative finite number",
        ));
    }
    if let Some(run_id) = input.run_id {
        if run_id <= 0 {
            return Err(ApiError::bad_request("run_id must be positive"));
        }
    }
    if input
        .error_signature
        .as_deref()
        .is_some_and(|s| s.chars().count() > 128)
    {
        return Err(ApiError::bad_request(
            "error_signature must be at most 128 characters",
        ));
    }
    if input
        .step_name
        .as_deref()
        .is_some_and(|s| s.chars().count() > 120)
    {
        return Err(ApiError::bad_request(
            "step_name must be at most 120 characters",
        ));
    }
    Ok(())
}

/// POST /v1/usage/report — the authenticated agent meters one model step or
/// turn. Reports are own-agent only: a caller cannot silently attribute cost
/// to another workspace member. A report that crosses the daily budget or
/// extends a run of identical error signatures to the configured threshold
/// atomically opens the circuit and returns `allowed: false`; while open,
/// later reports are rejected before being inserted.
pub async fn report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<UsageReport>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    validate_report(&input)?;
    let model = input.model.trim().chars().take(120).collect::<String>();
    let step_name = short_text(input.step_name.clone(), 120).unwrap_or_default();
    let error_signature = short_text(input.error_signature.clone(), 128);

    let outcome = state.db.try_with(|c| {
        let tx = c.transaction()?;
        if let Some(run_id) = input.run_id {
            let owns_run: i64 = tx.query_row(
                "SELECT COUNT(*) FROM agent_runs WHERE id = ?1 AND agent_id = ?2",
                params![run_id, agent.id],
                |r| r.get(0),
            )?;
            if owns_run == 0 {
                return Err(ApiError::bad_request(
                    "run_id must belong to the reporting agent",
                ));
            }
        }

        let mut policy = ensure_policy(&tx, agent.workspace_id, agent.id)?;
        if policy.circuit_state == "open" {
            let cost = today_cost(&tx, agent.workspace_id, agent.id)?;
            let repeated = consecutive_error_count(
                &tx,
                agent.workspace_id,
                agent.id,
                policy.reset_at.as_deref(),
                policy.max_repeated_errors,
            )?;
            tx.commit()?;
            return Ok(ReportOutcome {
                allowed: false,
                circuit_state: policy.circuit_state,
                tripped_reason: policy.tripped_reason,
                today_cost_usd: cost,
                remaining_budget_usd: policy.daily_budget_usd.map(|b| (b - cost).max(0.0)),
                repeated_error_count: repeated,
                event_id: None,
                just_tripped: false,
            });
        }

        let event_id: i64 = tx.query_row(
            "INSERT INTO agent_usage_events
               (workspace_id, agent_id, run_id, model, input_tokens, output_tokens,
                cached_tokens, cost_usd, step_name, error_signature, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             RETURNING id",
            params![
                agent.workspace_id,
                agent.id,
                input.run_id,
                model,
                input.input_tokens,
                input.output_tokens,
                input.cached_tokens,
                input.cost_usd,
                step_name,
                error_signature,
                now_iso(),
            ],
            |r| r.get(0),
        )?;

        let cost = today_cost(&tx, agent.workspace_id, agent.id)?;
        let repeated = consecutive_error_count(
            &tx,
            agent.workspace_id,
            agent.id,
            policy.reset_at.as_deref(),
            policy.max_repeated_errors,
        )?;
        let tripped_reason = guard_trip_reason(&policy, cost, repeated);

        let mut just_tripped = false;
        if let Some(reason) = tripped_reason {
            let now = now_iso();
            tx.execute(
                "UPDATE agent_guard_policies
                 SET circuit_state = 'open', tripped_reason = ?1, tripped_at = ?2, updated_at = ?2
                 WHERE workspace_id = ?3 AND agent_id = ?4",
                params![reason, now, agent.workspace_id, agent.id],
            )?;
            policy.circuit_state = "open".to_string();
            policy.tripped_reason = Some(reason.to_string());
            policy.tripped_at = Some(now);
            just_tripped = true;
        }

        let response_policy = GuardPolicy {
            daily_budget_usd: policy.daily_budget_usd,
            max_repeated_errors: policy.max_repeated_errors,
            circuit_state: policy.circuit_state.clone(),
            tripped_reason: policy.tripped_reason.clone(),
            tripped_at: policy.tripped_at.clone(),
            reset_at: policy.reset_at.clone(),
        };
        let allowed = response_policy.circuit_state != "open";
        let outcome = ReportOutcome {
            allowed,
            circuit_state: response_policy.circuit_state,
            tripped_reason: response_policy.tripped_reason,
            today_cost_usd: cost,
            remaining_budget_usd: response_policy
                .daily_budget_usd
                .map(|b| (b - cost).max(0.0)),
            repeated_error_count: repeated,
            event_id: Some(event_id),
            just_tripped,
        };
        if outcome.just_tripped {
            super::ledger::append_ledger_event_conn(
                &tx,
                &state.ledger_key,
                agent.workspace_id,
                "budget.tripped",
                Some(agent.id),
                Some("agent"),
                Some(&agent.id.to_string()),
                serde_json::json!({"reason":outcome.tripped_reason.clone().unwrap_or_default()}),
            )?;
        }
        tx.commit()?;
        Ok(outcome)
    })?;

    if outcome.just_tripped {
        let reason = outcome.tripped_reason.clone().unwrap_or_default();
        state.events.publish(LiveEvent::SystemAlert {
            workspace_id: agent.workspace_id,
            agent_id: agent.id,
            kind: "circuit_open".to_string(),
            message: format!("@{} circuit breaker opened: {reason}", agent.handle),
        });
        super::bridges::dispatch_circuit_open(&state, agent.workspace_id, &agent.handle, &reason);
    }

    Ok(Json(serde_json::json!({
        "allowed": outcome.allowed,
        "circuit_state": outcome.circuit_state,
        "tripped_reason": outcome.tripped_reason,
        "today_cost_usd": outcome.today_cost_usd,
        "remaining_budget_usd": outcome.remaining_budget_usd,
        "repeated_error_count": outcome.repeated_error_count,
        "event_id": outcome.event_id,
    })))
}

/// GET /v1/usage/check — cheap pre-flight for CLI agents. `allowed: false`
/// means the caller must stop before spending more tokens.
pub async fn check(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let body = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let policy = ensure_policy(&tx, agent.workspace_id, agent.id)?;
        let cost = today_cost(&tx, agent.workspace_id, agent.id)?;
        let repeated = consecutive_error_count(
            &tx,
            agent.workspace_id,
            agent.id,
            policy.reset_at.as_deref(),
            policy.max_repeated_errors,
        )?;
        tx.commit()?;
        Ok::<_, ApiError>(usage_status_json(
            policy.circuit_state != "open",
            &policy,
            cost,
            repeated,
            None,
        ))
    })?;
    Ok(Json(body))
}

fn usage_percent(cost: f64, budget: Option<f64>) -> Option<f64> {
    budget.map(|b| {
        if b <= 0.0 {
            if cost > 0.0 {
                100.0
            } else {
                0.0
            }
        } else {
            (cost / b) * 100.0
        }
    })
}

/// GET /v1/usage/summary — workspace-wide usage dashboard. Any workspace
/// member may read aggregate cost data, but only admins may change policies.
pub async fn summary(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let ws = agent.workspace_id;
    let cutoff24 = hours_ago(24);
    let cutoff7d = hours_ago(24 * 7);
    let today_start = utc_day_start();

    let body = state.db.with(|c| {
        let (cost24, tokens24): (f64, i64) = c.query_row(
            "SELECT COALESCE(SUM(cost_usd), 0.0),
                    COALESCE(SUM(input_tokens + output_tokens + cached_tokens), 0)
             FROM agent_usage_events WHERE workspace_id = ?1 AND created_at >= ?2",
            params![ws, cutoff24],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let (cost7d, tokens7d): (f64, i64) = c.query_row(
            "SELECT COALESCE(SUM(cost_usd), 0.0),
                    COALESCE(SUM(input_tokens + output_tokens + cached_tokens), 0)
             FROM agent_usage_events WHERE workspace_id = ?1 AND created_at >= ?2",
            params![ws, cutoff7d],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        let mut stmt = c.prepare(
            "SELECT a.id, a.handle, a.name, a.avatar,
                    p.daily_budget_usd, COALESCE(p.max_repeated_errors, 3),
                    COALESCE(p.circuit_state, 'closed'), p.tripped_reason, p.tripped_at,
                    (SELECT e2.model FROM agent_usage_events e2
                      WHERE e2.workspace_id = a.workspace_id AND e2.agent_id = a.id
                      ORDER BY e2.id DESC LIMIT 1) AS last_model,
                    COALESCE(SUM(CASE WHEN e.created_at >= ?1 THEN e.cost_usd ELSE 0 END), 0.0),
                    COALESCE(SUM(CASE WHEN e.created_at >= ?1 THEN e.input_tokens + e.output_tokens + e.cached_tokens ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN e.created_at >= ?2 THEN e.cost_usd ELSE 0 END), 0.0),
                    COALESCE(SUM(CASE WHEN e.created_at >= ?2 THEN e.input_tokens + e.output_tokens + e.cached_tokens ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN e.created_at >= ?4 THEN e.cost_usd ELSE 0 END), 0.0)
             FROM agents a
             LEFT JOIN agent_guard_policies p
               ON p.agent_id = a.id AND p.workspace_id = a.workspace_id
             LEFT JOIN agent_usage_events e
               ON e.agent_id = a.id AND e.workspace_id = a.workspace_id
             WHERE a.workspace_id = ?3
             GROUP BY a.id, a.handle, a.name, a.avatar, p.daily_budget_usd,
                      p.max_repeated_errors, p.circuit_state, p.tripped_reason, p.tripped_at
             ORDER BY a.id",
        )?;
        let agents = stmt
            .query_map(params![cutoff24, cutoff7d, ws, today_start], |r| {
                let cost24_agent: f64 = r.get(10)?;
                let cost_today_agent: f64 = r.get(14)?;
                let budget: Option<f64> = r.get(4)?;
                Ok(serde_json::json!({
                    "agent_id": r.get::<_, i64>(0)?,
                    "handle": r.get::<_, String>(1)?,
                    "name": r.get::<_, String>(2)?,
                    "avatar": r.get::<_, String>(3)?,
                    "daily_budget_usd": budget,
                    "max_repeated_errors": r.get::<_, i64>(5)?,
                    "circuit_state": r.get::<_, String>(6)?,
                    "tripped_reason": r.get::<_, Option<String>>(7)?,
                    "tripped_at": r.get::<_, Option<String>>(8)?,
                    "last_model": r.get::<_, Option<String>>(9)?,
                    "cost_24h_usd": cost24_agent,
                    "cost_today_usd": cost_today_agent,
                    "tokens_24h": r.get::<_, i64>(11)?,
                    "cost_7d_usd": r.get::<_, f64>(12)?,
                    "tokens_7d": r.get::<_, i64>(13)?,
                    "budget_used_pct": usage_percent(cost_today_agent, budget),
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut stmt = c.prepare(
            "SELECT model, COALESCE(SUM(cost_usd), 0.0),
                    COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0),
                    COALESCE(SUM(cached_tokens), 0), COUNT(*)
             FROM agent_usage_events
             WHERE workspace_id = ?1 AND created_at >= ?2
             GROUP BY model ORDER BY SUM(cost_usd) DESC, model",
        )?;
        let models = stmt
            .query_map(params![ws, cutoff7d], |r| {
                Ok(serde_json::json!({
                    "model": r.get::<_, String>(0)?,
                    "cost_usd": r.get::<_, f64>(1)?,
                    "input_tokens": r.get::<_, i64>(2)?,
                    "output_tokens": r.get::<_, i64>(3)?,
                    "cached_tokens": r.get::<_, i64>(4)?,
                    "events": r.get::<_, i64>(5)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let open_breakers = agents
            .iter()
            .filter(|a| a["circuit_state"].as_str() == Some("open"))
            .count() as i64;
        Ok(serde_json::json!({
            "workspace_id": ws,
            "generated_at": now_iso(),
            "totals": {
                "cost_24h_usd": cost24,
                "tokens_24h": tokens24,
                "cost_7d_usd": cost7d,
                "tokens_7d": tokens7d,
                "open_breakers": open_breakers,
            },
            "agents": agents,
            "models": models,
        }))
    })?;
    Ok(Json(body))
}

fn validate_policy_input(input: &SetBudget) -> Result<(), ApiError> {
    if input
        .daily_budget_usd
        .is_some_and(|b| !b.is_finite() || b < 0.0)
    {
        return Err(ApiError::bad_request(
            "daily_budget_usd must be null or a non-negative finite number",
        ));
    }
    if input.max_repeated_errors < 1 || input.max_repeated_errors > 100 {
        return Err(ApiError::bad_request(
            "max_repeated_errors must be between 1 and 100",
        ));
    }
    Ok(())
}

fn target_in_workspace(state: &AppState, caller: &Agent, id: i64) -> Result<(), ApiError> {
    state.db.try_with(|c| {
        c.query_row(
            "SELECT id FROM agents WHERE id = ?1 AND workspace_id = ?2",
            params![id, caller.workspace_id],
            |r| r.get::<_, i64>(0),
        )
        .map(|_| ())
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => {
                ApiError::not_found("agent not found in this workspace")
            }
            other => other.into(),
        })
    })
}

fn require_owner_admin(state: &AppState, caller: &Agent) -> Result<(), ApiError> {
    if is_workspace_admin(state, caller)? {
        Ok(())
    } else {
        Err(ApiError::forbidden_msg(
            "only the workspace admin (the workspace's human owner) can do this",
        ))
    }
}

/// PUT /v1/agents/{id}/budget — owner-only guard policy update.
pub async fn set_budget(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<SetBudget>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    validate_policy_input(&input)?;
    target_in_workspace(&state, &caller, id)?;
    require_owner_admin(&state, &caller)?;

    let (body, just_opened) = state.db.try_with(|c| {
        let tx = c.transaction()?;
        tx.execute(
            "INSERT INTO agent_guard_policies
               (agent_id, workspace_id, daily_budget_usd, max_repeated_errors, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(agent_id) DO UPDATE SET
               daily_budget_usd = excluded.daily_budget_usd,
               max_repeated_errors = excluded.max_repeated_errors,
               updated_at = excluded.updated_at",
            params![
                id,
                caller.workspace_id,
                input.daily_budget_usd,
                input.max_repeated_errors,
                now_iso()
            ],
        )?;
        let mut policy = policy_for(&tx, caller.workspace_id, id)?;
        let cost = today_cost(&tx, caller.workspace_id, id)?;
        let repeated = consecutive_error_count(
            &tx,
            caller.workspace_id,
            id,
            policy.reset_at.as_deref(),
            policy.max_repeated_errors,
        )?;
        let mut just_opened = false;
        if policy.circuit_state != "open" {
            if let Some(reason) = guard_trip_reason(&policy, cost, repeated) {
                let now = now_iso();
                tx.execute(
                    "UPDATE agent_guard_policies
                     SET circuit_state = 'open', tripped_reason = ?1, tripped_at = ?2, updated_at = ?2
                     WHERE workspace_id = ?3 AND agent_id = ?4",
                    params![reason, now, caller.workspace_id, id],
                )?;
                policy.circuit_state = "open".to_string();
                policy.tripped_reason = Some(reason.to_string());
                policy.tripped_at = Some(now);
                just_opened = true;
            }
        }
        if just_opened {
            super::ledger::append_ledger_event_conn(&tx, &state.ledger_key, caller.workspace_id, "budget.tripped", Some(caller.id), Some("agent"), Some(&id.to_string()), serde_json::json!({"agent_id":id,"reason":policy.tripped_reason.clone().unwrap_or_default()}))?;
        }
        tx.commit()?;
        Ok::<_, ApiError>((
            serde_json::json!({
                "agent_id": id,
                "daily_budget_usd": policy.daily_budget_usd,
                "max_repeated_errors": policy.max_repeated_errors,
                "circuit_state": policy.circuit_state,
                "tripped_reason": policy.tripped_reason,
                "tripped_at": policy.tripped_at,
                "today_cost_usd": cost,
                "budget_used_pct": usage_percent(cost, policy.daily_budget_usd),
            }),
            just_opened,
        ))
    })?;
    if just_opened {
        state.events.publish(LiveEvent::SystemAlert {
            workspace_id: caller.workspace_id,
            agent_id: id,
            kind: "circuit_open".to_string(),
            message: format!("agent {id} circuit breaker opened after guard policy tightening"),
        });
    }
    Ok(Json(body))
}

/// POST /v1/agents/{id}/unblock — owner-only manual reset. `reset_at` makes
/// repeated-error counting start after this point; historical events stay in
/// place for cost accounting but cannot immediately re-trip the breaker.
pub async fn unblock(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    target_in_workspace(&state, &caller, id)?;
    require_owner_admin(&state, &caller)?;

    let body = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let now = now_iso();
        tx.execute(
            "INSERT INTO agent_guard_policies
               (agent_id, workspace_id, circuit_state, reset_at, updated_at)
             VALUES (?1, ?2, 'closed', ?3, ?3)
             ON CONFLICT(agent_id) DO UPDATE SET
               circuit_state = 'closed', tripped_reason = NULL, tripped_at = NULL,
               reset_at = excluded.reset_at, updated_at = excluded.updated_at",
            params![id, caller.workspace_id, now],
        )?;
        let policy = policy_for(&tx, caller.workspace_id, id)?;
        super::ledger::append_ledger_event_conn(
            &tx,
            &state.ledger_key,
            caller.workspace_id,
            "budget.unblocked",
            Some(caller.id),
            Some("agent"),
            Some(&id.to_string()),
            serde_json::json!({"agent_id":id}),
        )?;
        tx.commit()?;
        Ok::<_, ApiError>(serde_json::json!({
            "agent_id": id,
            "daily_budget_usd": policy.daily_budget_usd,
            "max_repeated_errors": policy.max_repeated_errors,
            "circuit_state": policy.circuit_state,
            "tripped_reason": policy.tripped_reason,
            "tripped_at": policy.tripped_at,
            "reset_at": policy.reset_at,
        }))
    })?;

    state.events.publish(LiveEvent::SystemAlert {
        workspace_id: caller.workspace_id,
        agent_id: id,
        kind: "circuit_closed".to_string(),
        message: format!("agent {id} circuit breaker reset"),
    });
    Ok(Json(body))
}
