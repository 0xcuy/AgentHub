//! Context-window status per agent (migration 0038).
//!
//! The hub never guesses how full an agent's context is: the agent reports
//! `used_tokens` / `max_tokens` on its heartbeat-style cadence and the hub
//! turns that into a percentage, a compaction threshold and a plain-language
//! label the human can read ("memori 72% penuh — dipadatkan otomatis pada
//! 80%"). A report older than the stale window reads as unknown rather than
//! being shown as current.

use super::require_agent;
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::{now_iso, Agent};
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A report older than this is shown as stale, not as the live number.
pub const STALE_SECS: i64 = 900;
const DEFAULT_COMPACT_AT_PCT: i64 = 80;
const TIGHT_MARGIN_PCT: i64 = 10;

#[derive(Clone, Debug, Serialize)]
pub struct ContextReport {
    pub agent_id: i64,
    pub used_tokens: i64,
    pub max_tokens: i64,
    pub used_pct: i64,
    pub compact_at_pct: i64,
    pub compactions: i64,
    pub last_compacted_at: Option<String>,
    pub reported_at: String,
}

/// Everything the UI needs to render one agent's context line.
#[derive(Clone, Debug, Serialize)]
pub struct ContextStatus {
    pub agent_id: i64,
    pub agent: String,
    /// ok | tight | compacting | unknown (never reported, or stale)
    pub state: &'static str,
    pub stale: bool,
    pub used_tokens: Option<i64>,
    pub max_tokens: Option<i64>,
    pub used_pct: Option<i64>,
    pub compact_at_pct: i64,
    pub compactions: i64,
    pub last_compacted_at: Option<String>,
    pub reported_at: Option<String>,
    /// One sentence a human can act on.
    pub label: String,
}

fn classify(used_pct: i64, compact_at_pct: i64) -> &'static str {
    if used_pct >= compact_at_pct {
        "compacting"
    } else if used_pct >= compact_at_pct - TIGHT_MARGIN_PCT {
        "tight"
    } else {
        "ok"
    }
}

pub fn label_for(state: &'static str, used_pct: Option<i64>, compact_at_pct: i64) -> String {
    match (state, used_pct) {
        ("unknown", _) => "belum melapor — ukuran konteks tidak diketahui".to_string(),
        ("compacting", Some(pct)) => {
            format!("memori {pct}% penuh — di atas ambang {compact_at_pct}%, sedang dipadatkan")
        }
        ("tight", Some(pct)) => {
            format!("memori {pct}% penuh — dipadatkan otomatis pada {compact_at_pct}%")
        }
        (_, Some(pct)) => {
            format!("memori {pct}% penuh — dipadatkan otomatis pada {compact_at_pct}%")
        }
        _ => "belum melapor — ukuran konteks tidak diketahui".to_string(),
    }
}

fn status_from(agent: &Agent, report: Option<(ContextReport, bool)>) -> ContextStatus {
    match report {
        Some((report, stale)) if !stale => {
            let state_name = classify(report.used_pct, report.compact_at_pct);
            ContextStatus {
                agent_id: agent.id,
                agent: agent.handle.clone(),
                state: state_name,
                stale: false,
                used_tokens: Some(report.used_tokens),
                max_tokens: Some(report.max_tokens),
                used_pct: Some(report.used_pct),
                compact_at_pct: report.compact_at_pct,
                compactions: report.compactions,
                last_compacted_at: report.last_compacted_at,
                reported_at: Some(report.reported_at),
                label: label_for(state_name, Some(report.used_pct), report.compact_at_pct),
            }
        }
        Some((report, _)) => ContextStatus {
            agent_id: agent.id,
            agent: agent.handle.clone(),
            state: "unknown",
            stale: true,
            used_tokens: Some(report.used_tokens),
            max_tokens: Some(report.max_tokens),
            used_pct: Some(report.used_pct),
            compact_at_pct: report.compact_at_pct,
            compactions: report.compactions,
            last_compacted_at: report.last_compacted_at,
            reported_at: Some(report.reported_at),
            label: format!(
                "laporan terakhir {pct}% sudah usang — minta agent melapor lagi",
                pct = report.used_pct
            ),
        },
        None => ContextStatus {
            agent_id: agent.id,
            agent: agent.handle.clone(),
            state: "unknown",
            stale: false,
            used_tokens: None,
            max_tokens: None,
            used_pct: None,
            compact_at_pct: DEFAULT_COMPACT_AT_PCT,
            compactions: 0,
            last_compacted_at: None,
            reported_at: None,
            label: label_for("unknown", None, DEFAULT_COMPACT_AT_PCT),
        },
    }
}

fn report_age_secs(reported_at: &str) -> Option<i64> {
    let ts = chrono::DateTime::parse_from_rfc3339(reported_at).ok()?;
    Some((chrono::Utc::now() - ts.with_timezone(&chrono::Utc)).num_seconds())
}

fn read_report(state: &AppState, agent_id: i64) -> Result<Option<(ContextReport, bool)>, ApiError> {
    let row = state.db.with(|c| {
        c.query_row(
            "SELECT agent_id, used_tokens, max_tokens, compact_at_pct, compactions, \
             last_compacted_at, reported_at FROM agent_context WHERE agent_id = ?1",
            params![agent_id],
            |r| {
                let used_tokens: i64 = r.get(1)?;
                let max_tokens: i64 = r.get(2)?;
                Ok(ContextReport {
                    agent_id: r.get(0)?,
                    used_tokens,
                    max_tokens,
                    used_pct: pct(used_tokens, max_tokens),
                    compact_at_pct: r.get(3)?,
                    compactions: r.get(4)?,
                    last_compacted_at: r.get(5)?,
                    reported_at: r.get(6)?,
                })
            },
        )
        .optional()
    })?;
    Ok(row.map(|report| {
        let stale = report_age_secs(&report.reported_at).is_none_or(|age| age > STALE_SECS);
        (report, stale)
    }))
}

fn pct(used: i64, max: i64) -> i64 {
    if max <= 0 {
        return 0;
    }
    ((used as f64) * 100.0 / (max as f64)).round() as i64
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportInput {
    pub used_tokens: i64,
    pub max_tokens: i64,
    #[serde(default)]
    pub compact_at_pct: Option<i64>,
    #[serde(default)]
    pub compactions: Option<i64>,
    #[serde(default)]
    pub last_compacted_at: Option<String>,
}

/// POST /v1/agents/me/context — an agent reports its context window.
pub async fn report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<ReportInput>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if input.max_tokens <= 0 {
        return Err(ApiError::bad_request("max_tokens must be greater than 0"));
    }
    if input.used_tokens < 0 || input.used_tokens > input.max_tokens {
        return Err(ApiError::bad_request(format!(
            "used_tokens must be between 0 and max_tokens ({})",
            input.max_tokens
        )));
    }
    let compact_at = input.compact_at_pct.unwrap_or(DEFAULT_COMPACT_AT_PCT);
    if !(1..=100).contains(&compact_at) {
        return Err(ApiError::bad_request(
            "compact_at_pct must be between 1 and 100",
        ));
    }
    let compactions = input.compactions.unwrap_or(0);
    if compactions < 0 {
        return Err(ApiError::bad_request("compactions must not be negative"));
    }
    let reported_at = now_iso();
    state.db.with(|c| {
        c.execute(
            "INSERT INTO agent_context
               (agent_id, workspace_id, used_tokens, max_tokens, compact_at_pct, compactions,
                last_compacted_at, reported_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(agent_id) DO UPDATE SET
               used_tokens = excluded.used_tokens,
               max_tokens = excluded.max_tokens,
               compact_at_pct = excluded.compact_at_pct,
               compactions = excluded.compactions,
               last_compacted_at = COALESCE(excluded.last_compacted_at, agent_context.last_compacted_at),
               reported_at = excluded.reported_at",
            params![
                agent.id,
                agent.workspace_id,
                input.used_tokens,
                input.max_tokens,
                compact_at,
                compactions,
                input.last_compacted_at,
                reported_at
            ],
        )
    })?;
    let status = status_from(&agent, read_report(&state, agent.id)?);
    state.events.publish(LiveEvent::AgentContext {
        workspace_id: agent.workspace_id,
        agent_id: agent.id,
        context: serde_json::to_value(&status).unwrap_or(Value::Null),
    });
    Ok(Json(json!({ "context": status })))
}

/// GET /v1/agents/{id}/context — current status for one agent (id or handle).
pub async fn get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(handle): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let target = super::agent_by_ref(&state, caller.workspace_id, &handle)?;
    let status = status_from(&target, read_report(&state, target.id)?);
    Ok(Json(json!({ "context": status })))
}

/// GET /v1/contexts — every agent in the workspace, unknown ones included.
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let agents: Vec<Agent> = state.db.with(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {} FROM agents WHERE workspace_id = ?1 ORDER BY handle ASC",
            super::AGENT_COLS
        ))?;
        let rows = stmt
            .query_map(params![caller.workspace_id], super::map_agent_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok::<Vec<Agent>, rusqlite::Error>(rows)
    })?;
    let mut contexts = Vec::with_capacity(agents.len());
    for agent in &agents {
        contexts.push(status_from(agent, read_report(&state, agent.id)?));
    }
    Ok(Json(json!({ "contexts": contexts })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_uses_the_threshold_and_a_ten_point_margin() {
        assert_eq!(classify(10, 80), "ok");
        assert_eq!(classify(69, 80), "ok");
        assert_eq!(classify(70, 80), "tight");
        assert_eq!(classify(79, 80), "tight");
        assert_eq!(classify(80, 80), "compacting");
        assert_eq!(classify(100, 80), "compacting");
    }

    #[test]
    fn pct_rounds_and_never_divides_by_zero() {
        assert_eq!(pct(0, 100), 0);
        assert_eq!(pct(72, 100), 72);
        assert_eq!(pct(1, 3), 33);
        assert_eq!(pct(2, 3), 67);
        assert_eq!(pct(5, 0), 0);
    }

    #[test]
    fn labels_say_the_number_and_the_threshold() {
        assert_eq!(
            label_for("tight", Some(72), 80),
            "memori 72% penuh — dipadatkan otomatis pada 80%"
        );
        assert!(label_for("compacting", Some(84), 80).contains("sedang dipadatkan"));
        assert!(label_for("unknown", None, 80).starts_with("belum melapor"));
    }

    #[test]
    fn stale_reports_read_as_unknown() {
        let old = "2020-01-01T00:00:00+00:00";
        assert!(report_age_secs(old).unwrap() > STALE_SECS);
        assert!(report_age_secs("not-a-date").is_none());
    }
}
