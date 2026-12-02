//! Recurring agent automations: a strict five-field cron evaluator plus the
//! background scheduler that atomically claims due rows before posting their
//! formatted wake prompt.
//!
//! The parser intentionally implements the portable cron subset documented
//! by the API: `*`, numbers, comma lists, ranges and steps. It does not use
//! month/day names or non-standard extensions. Day-of-week accepts 0-7 with
//! both 0 and 7 meaning Sunday. When both day-of-month and day-of-week are
//! restricted, standard cron OR semantics apply.

use crate::api::channels::{post_channel_message_tx, publish_channel_post, ChannelMessageWrite};
use crate::db::Db;
use crate::error::ApiError;
use crate::models::{now_iso, Message};
use crate::state::AppState;
use chrono::{DateTime, Datelike, Duration, Timelike, Utc};
use rusqlite::{params, OptionalExtension};
use std::collections::BTreeSet;
use std::time::Duration as StdDuration;

const TICK_INTERVAL: StdDuration = StdDuration::from_secs(15);
const CLAIM_BATCH_LIMIT: i64 = 100;
const PER_WORKSPACE_TICK_LIMIT: i64 = 10;
const CLAIM_LEASE_SECONDS: i64 = 300;
// Eleven years covers even the 2096→2104 eight-year leap-day gap with margin,
// while keeping pathological impossible expressions strictly bounded.
const MAX_SCAN_DAYS: i64 = 366 * 400;

#[derive(Clone, Debug)]
pub struct CronExpression {
    minutes: Vec<u32>,
    hours: Vec<u32>,
    days_of_month: Vec<u32>,
    months: Vec<u32>,
    days_of_week: Vec<u32>,
    dom_starts_wildcard: bool,
    dow_starts_wildcard: bool,
}

fn parse_u32(raw: &str, field: &str) -> Result<u32, String> {
    if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("invalid {field} value {raw:?}"));
    }
    raw.parse::<u32>()
        .map_err(|_| format!("invalid {field} value {raw:?}"))
}

fn parse_field(
    spec: &str,
    field: &str,
    min: u32,
    max: u32,
    sunday_alias: bool,
) -> Result<(Vec<u32>, bool), String> {
    if spec.is_empty() {
        return Err(format!("{field} field must not be empty"));
    }
    let mut values = BTreeSet::new();
    for part in spec.split(',') {
        if part.is_empty() {
            return Err(format!("{field} field contains an empty list item"));
        }
        let mut pieces = part.split('/');
        let base = pieces.next().unwrap_or_default();
        let step_raw = pieces.next();
        if pieces.next().is_some() {
            return Err(format!("{field} field contains too many '/' separators"));
        }
        let step = match step_raw {
            None => 1,
            Some(raw) => {
                let n = parse_u32(raw, field)?;
                if n == 0 {
                    return Err(format!("{field} step must be at least 1"));
                }
                n
            }
        };
        let (start, end) = if base == "*" {
            (min, max)
        } else if let Some((left, right)) = base.split_once('-') {
            let start = parse_u32(left, field)?;
            let end = parse_u32(right, field)?;
            if start > end {
                return Err(format!("{field} range {base:?} starts after it ends"));
            }
            (start, end)
        } else {
            let value = parse_u32(base, field)?;
            if step_raw.is_some() {
                return Err(format!(
                    "{field} step must apply to '*' or a range, not a single value"
                ));
            }
            (value, value)
        };
        if start < min || end > max {
            return Err(format!(
                "{field} value out of range {min}..={max} in {part:?}"
            ));
        }
        let mut value = start;
        while value <= end {
            let normalized = if sunday_alias && value == 7 { 0 } else { value };
            values.insert(normalized);
            if end - value < step {
                break;
            }
            value += step;
        }
    }
    if values.is_empty() {
        return Err(format!("{field} field selects no values"));
    }
    // Cron day-field semantics depend on whether the field syntactically
    // starts with '*', not on whether expansion happens to cover the domain.
    // This distinction matters for expressions such as */2 versus 1-31.
    let starts_wildcard = spec.trim_start().starts_with('*');
    Ok((values.into_iter().collect(), starts_wildcard))
}

/// Parse and validate a five-field cron expression.
pub fn parse_cron(expr: &str) -> Result<CronExpression, String> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err("cron expression must have exactly 5 fields: minute hour day-of-month month day-of-week".to_string());
    }
    let (minutes, _) = parse_field(fields[0], "minute", 0, 59, false)?;
    let (hours, _) = parse_field(fields[1], "hour", 0, 23, false)?;
    let (days_of_month, dom_starts_wildcard) =
        parse_field(fields[2], "day-of-month", 1, 31, false)?;
    let (months, _) = parse_field(fields[3], "month", 1, 12, false)?;
    let (days_of_week, dow_starts_wildcard) = parse_field(fields[4], "day-of-week", 0, 7, true)?;
    Ok(CronExpression {
        minutes,
        hours,
        days_of_month,
        months,
        days_of_week,
        dom_starts_wildcard,
        dow_starts_wildcard,
    })
}

pub fn valid_utc_offset(minutes: i64) -> bool {
    (-720..=840).contains(&minutes)
}

fn date_matches(cron: &CronExpression, date: chrono::NaiveDate) -> bool {
    if !cron.months.contains(&date.month()) {
        return false;
    }
    let dom_match = cron.days_of_month.contains(&date.day());
    let dow_match = cron
        .days_of_week
        .contains(&date.weekday().num_days_from_sunday());
    if cron.dom_starts_wildcard || cron.dow_starts_wildcard {
        // A field beginning with '*' (including stepped forms like */2) is
        // conjunctive; since a plain '*' always matches this degenerates to
        // using the other field alone.
        dom_match && dow_match
    } else {
        // Standard cron: explicitly restricted DOM and DOW are ORed.
        dom_match || dow_match
    }
}

/// First cron occurrence strictly after `after`. `utc_offset_minutes` is a
/// fixed offset from UTC (for example WIB is 420); the result is always UTC.
/// The scan is explicitly bounded, so impossible month/day combinations can
/// never hang the API or scheduler loop.
pub fn next_after(
    cron: &CronExpression,
    utc_offset_minutes: i64,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, String> {
    if !valid_utc_offset(utc_offset_minutes) {
        return Err("utc_offset_minutes must be between -720 and 840".to_string());
    }
    let local = after + Duration::minutes(utc_offset_minutes);
    // Cron has minute resolution and occurrences are strictly after `after`.
    let start_ts = local.timestamp().div_euclid(60) * 60 + 60;
    let start_local = DateTime::from_timestamp(start_ts, 0)
        .ok_or_else(|| "cron start timestamp out of range".to_string())?
        .naive_utc();
    let start_date = start_local.date();
    let start_minute_of_day = start_local.hour() * 60 + start_local.minute();

    for day_offset in 0..MAX_SCAN_DAYS {
        let Some(date) = start_date.checked_add_signed(Duration::days(day_offset)) else {
            return Err("cron scan overflowed the supported date range".to_string());
        };
        if !date_matches(cron, date) {
            continue;
        }
        let earliest = if day_offset == 0 {
            start_minute_of_day
        } else {
            0
        };
        for &hour in &cron.hours {
            for &minute in &cron.minutes {
                let minute_of_day = hour * 60 + minute;
                if minute_of_day < earliest {
                    continue;
                }
                let naive = date
                    .and_hms_opt(hour, minute, 0)
                    .ok_or_else(|| "cron produced an invalid local datetime".to_string())?;
                let utc_ts = naive.and_utc().timestamp() - utc_offset_minutes * 60;
                return DateTime::from_timestamp(utc_ts, 0)
                    .ok_or_else(|| "cron result timestamp out of range".to_string());
            }
        }
    }
    Err("cron expression has no occurrence within the next 400 years".to_string())
}

pub fn compute_next(
    cron_expr: &str,
    utc_offset_minutes: i64,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, String> {
    let cron = parse_cron(cron_expr)?;
    next_after(&cron, utc_offset_minutes, after)
}

/// Schedule timestamps use whole-second RFC3339 UTC in one canonical shape,
/// so SQLite's lexicographic comparison is reliable.
pub fn format_time(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[derive(Clone, Debug)]
pub struct DueSchedule {
    pub id: i64,
    pub workspace_id: i64,
    pub agent_id: i64,
    pub agent_handle: String,
    pub channel_id: i64,
    pub created_by_agent_id: i64,
    pub created_by_handle: String,
    pub cron_expr: String,
    pub utc_offset_minutes: i64,
    pub prompt_template: String,
    pub wake_all: bool,
    pub due_at: String,
}

type DueRow = (
    i64,
    i64,
    i64,
    String,
    i64,
    i64,
    String,
    String,
    i64,
    String,
    bool,
    String,
);

fn map_due_row(r: &rusqlite::Row) -> rusqlite::Result<DueRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
        r.get(11)?,
    ))
}

fn due_from_row(row: DueRow) -> DueSchedule {
    DueSchedule {
        id: row.0,
        workspace_id: row.1,
        agent_id: row.2,
        agent_handle: row.3,
        channel_id: row.4,
        created_by_agent_id: row.5,
        created_by_handle: row.6,
        cron_expr: row.7,
        utc_offset_minutes: row.8,
        prompt_template: row.9,
        wake_all: row.10,
        due_at: row.11,
    }
}

const DUE_SELECT: &str = "SELECT s.id, s.workspace_id, s.agent_id, target.handle,
       s.channel_id, s.created_by_agent_id, creator.handle,
       s.cron_expr, s.utc_offset_minutes, s.prompt_template, s.wake_all, s.next_run_at
FROM agent_schedules s
JOIN agents target ON target.id = s.agent_id
JOIN agents creator ON creator.id = s.created_by_agent_id";

/// Claim due schedules with a short durable lease, without advancing their
/// occurrence yet. The occurrence is advanced in the same transaction as the
/// durable execution outcome, so a restart cannot lose a claimed prompt. If
/// the process dies mid-execution, the stale lease becomes claimable again.
/// A per-workspace slice prevents one tenant's due rows from consuming the
/// whole shared batch.
pub fn claim_due(db: &Db, now: DateTime<Utc>, limit: i64) -> Result<Vec<DueSchedule>, ApiError> {
    let now_text = format_time(now);
    let stale_text = format_time(now - Duration::seconds(CLAIM_LEASE_SECONDS));
    db.try_with(|c| {
        let tx = c.transaction()?;
        let rows = {
            let mut stmt = tx.prepare(&format!(
                "SELECT * FROM (
                   SELECT ranked.*, ROW_NUMBER() OVER (
                     PARTITION BY ranked.workspace_id ORDER BY ranked.next_run_at, ranked.id
                   ) AS workspace_rank
                   FROM ({DUE_SELECT}
                    WHERE s.enabled = 1 AND s.next_run_at <= ?1
                      AND (s.claimed_at IS NULL OR s.claimed_at <= ?2)
                   ) ranked
                 )
                 WHERE workspace_rank <= {PER_WORKSPACE_TICK_LIMIT}
                 ORDER BY next_run_at, id LIMIT ?3"
            ))?;
            let rows = stmt
                .query_map(
                    params![now_text, stale_text, limit.clamp(1, CLAIM_BATCH_LIMIT)],
                    map_due_row,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut claimed = Vec::new();
        for row in rows {
            let due = due_from_row(row);
            let changed = tx.execute(
                "UPDATE agent_schedules
                 SET claimed_at = ?2, updated_at = ?3
                 WHERE id = ?1 AND enabled = 1 AND next_run_at = ?4
                   AND (claimed_at IS NULL OR claimed_at <= ?5)",
                params![due.id, now_text, now_iso(), due.due_at, stale_text],
            )?;
            if changed == 1 {
                claimed.push(due);
            }
        }
        tx.commit()?;
        Ok(claimed)
    })
}

pub fn execution_context(
    db: &Db,
    workspace_id: i64,
    schedule_id: i64,
) -> Result<Option<DueSchedule>, ApiError> {
    let row = db.with(|c| {
        c.query_row(
            &format!("{DUE_SELECT} WHERE s.id = ?1 AND s.workspace_id = ?2"),
            params![schedule_id, workspace_id],
            map_due_row,
        )
        .map(Some)
    });
    match row {
        Ok(v) => Ok(v.map(due_from_row)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub struct ExecutionOutcome {
    pub status: String,
    pub last_error: Option<String>,
    pub message: Option<Message>,
}

fn mark_result(
    db: &Db,
    due: &DueSchedule,
    manual: bool,
    status: &str,
    error: Option<&str>,
) -> Result<(), ApiError> {
    let next = if manual {
        None
    } else {
        parse_cron(&due.cron_expr)
            .ok()
            .and_then(|cron| next_after(&cron, due.utc_offset_minutes, Utc::now()).ok())
            .map(format_time)
    };
    db.with(|c| {
        if manual || next.is_some() {
            c.execute(
                "UPDATE agent_schedules
                 SET next_run_at = COALESCE(?2, next_run_at), last_run_at = ?3,
                     last_status = ?4, last_error = ?5, updated_at = ?3,
                     claimed_at = CASE WHEN ?6 THEN claimed_at ELSE NULL END
                 WHERE id = ?1",
                params![due.id, next, now_iso(), status, error, manual],
            )
        } else {
            c.execute(
                "UPDATE agent_schedules
                 SET enabled = 0, last_run_at = ?2, last_status = ?3,
                     last_error = ?4, updated_at = ?2, claimed_at = NULL
                 WHERE id = ?1",
                params![due.id, now_iso(), status, error],
            )
        }
    })?;
    Ok(())
}

fn finish_row_tx(
    tx: &rusqlite::Transaction,
    due: &DueSchedule,
    next_run_at: Option<&str>,
    status: &str,
    error: Option<&str>,
    manual: bool,
) -> rusqlite::Result<()> {
    let now = now_iso();
    tx.execute(
        "UPDATE agent_schedules
         SET next_run_at = COALESCE(?2, next_run_at), last_run_at = ?3,
             last_status = ?4, last_error = ?5, updated_at = ?3,
             claimed_at = CASE WHEN ?6 THEN claimed_at ELSE NULL END
         WHERE id = ?1",
        params![due.id, next_run_at, now, status, error, manual],
    )?;
    Ok(())
}

/// Execute one claimed schedule. For automatic executions the lease validity,
/// target membership, circuit-breaker outcome, channel message, receipts,
/// wake-run enqueue, next occurrence and terminal schedule state are handled
/// transactionally. A crash therefore rolls back both posting and advancement;
/// the unexpired claim becomes stale and can be recovered instead of losing
/// that occurrence. SSE/outbox notification happens only after commit.
pub async fn execute_schedule(
    state: &AppState,
    due: &DueSchedule,
    manual: bool,
) -> ExecutionOutcome {
    let trigger_type = if manual {
        "schedule_manual"
    } else {
        "schedule"
    };
    let idempotency_key = if manual {
        format!(
            "schedule:{}:manual:{}",
            due.id,
            crate::models::gen_token()
                .chars()
                .take(16)
                .collect::<String>()
        )
    } else {
        format!("schedule:{}:{}", due.id, due.due_at)
    };
    let body = format!("@{} {}", due.agent_handle, due.prompt_template.trim());
    let result = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let mut next_run_at: Option<String> = None;
        if !manual {
            let still_claimed: Option<i64> = tx
                .query_row(
                    "SELECT id FROM agent_schedules
                     WHERE id = ?1 AND enabled = 1 AND next_run_at = ?2 AND claimed_at IS NOT NULL",
                    params![due.id, due.due_at],
                    |r| r.get(0),
                )
                .optional()?;
            if still_claimed.is_none() {
                tx.commit()?;
                return Ok((None, "stale_claim".to_string(), None));
            }
            let parsed = match parse_cron(&due.cron_expr) {
                Ok(parsed) => parsed,
                Err(err) => {
                    let message = format!("invalid stored cron expression: {err}");
                    tx.execute(
                        "UPDATE agent_schedules
                         SET enabled = 0, last_run_at = ?2, last_status = 'error',
                             last_error = ?3, updated_at = ?2, claimed_at = NULL
                         WHERE id = ?1",
                        params![due.id, now_iso(), message],
                    )?;
                    tx.commit()?;
                    return Ok((None, "error".to_string(), Some(message)));
                }
            };
            match next_after(&parsed, due.utc_offset_minutes, Utc::now()) {
                Ok(next) => next_run_at = Some(format_time(next)),
                Err(message) => {
                    tx.execute(
                        "UPDATE agent_schedules
                         SET enabled = 0, last_run_at = ?2, last_status = 'error',
                             last_error = ?3, updated_at = ?2, claimed_at = NULL
                         WHERE id = ?1",
                        params![due.id, now_iso(), message],
                    )?;
                    tx.commit()?;
                    return Ok((None, "error".to_string(), Some(message)));
                }
            }
        }

        let target_member: i64 = tx.query_row(
            "SELECT COUNT(*) FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2",
            params![due.channel_id, due.agent_id],
            |r| r.get(0),
        )?;
        if target_member == 0 {
            let message = "target agent is no longer a member of the schedule channel".to_string();
            finish_row_tx(
                &tx,
                due,
                next_run_at.as_deref(),
                "error",
                Some(&message),
                manual,
            )?;
            tx.commit()?;
            return Ok((None, "error".to_string(), Some(message)));
        }

        let circuit: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT circuit_state, tripped_reason FROM agent_guard_policies
                 WHERE workspace_id = ?1 AND agent_id = ?2",
                params![due.workspace_id, due.agent_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if circuit.as_ref().is_some_and(|(state, _)| state == "open") {
            let reason = circuit.and_then(|(_, reason)| reason);
            finish_row_tx(
                &tx,
                due,
                next_run_at.as_deref(),
                "skipped_circuit_open",
                reason.as_deref(),
                manual,
            )?;
            tx.commit()?;
            return Ok((None, "skipped_circuit_open".to_string(), reason));
        }
        let post = post_channel_message_tx(
            &tx,
            due.workspace_id,
            due.channel_id,
            ChannelMessageWrite {
                sender_id: due.created_by_agent_id,
                sender_handle: due.created_by_handle.clone(),
                body,
                idempotency_key: Some(idempotency_key),
                urgent: false,
                explicit_wake: due.wake_all,
                reply_to_id: None,
                attachments_json: None,
                attachments: Vec::new(),
                trigger_type: trigger_type.to_string(),
            },
        )?;
        finish_row_tx(&tx, due, next_run_at.as_deref(), "sent", None, manual)?;
        tx.commit()?;
        Ok((Some(post), "sent".to_string(), None))
    });

    match result {
        Ok((Some(post), status, _)) => {
            publish_channel_post(state, &post);
            ExecutionOutcome {
                status,
                last_error: None,
                message: Some(post.message),
            }
        }
        Ok((None, status, error)) => ExecutionOutcome {
            status,
            last_error: error,
            message: None,
        },
        Err(e) => {
            let message = e.message.clone();
            if let Err(mark_err) = mark_result(&state.db, due, manual, "error", Some(&message)) {
                tracing::error!(schedule_id = due.id, error = %mark_err.message, "failed to record schedule error");
            }
            ExecutionOutcome {
                status: "error".to_string(),
                last_error: Some(message),
                message: None,
            }
        }
    }
}

/// Test hook and production tick body: claim everything due right now and
/// execute each claimed row once. Returns the number of claimed rows.
pub async fn process_due_schedules(state: &AppState) -> usize {
    let claimed = match claim_due(&state.db, Utc::now(), CLAIM_BATCH_LIMIT) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e.message, "schedule claim tick failed");
            return 0;
        }
    };
    let count = claimed.len();
    for due in claimed {
        let outcome = execute_schedule(state, &due, false).await;
        if outcome.status == "error" {
            tracing::warn!(
                schedule_id = due.id,
                error = outcome.last_error.as_deref().unwrap_or("unknown"),
                "scheduled automation failed"
            );
        }
    }
    count
}

/// Long-running scheduler loop. Ticks are small and independent; a database
/// error is logged and retried on the next tick rather than killing the task.
pub async fn run_scheduler(state: AppState) {
    let mut tick = tokio::time::interval(TICK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        process_due_schedules(&state).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime<Utc> {
        DateTime::from_naive_utc_and_offset(
            chrono::NaiveDate::from_ymd_opt(y, mo, d)
                .unwrap()
                .and_hms_opt(h, mi, s)
                .unwrap(),
            Utc,
        )
    }

    fn next(expr: &str, after: DateTime<Utc>, offset: i64) -> DateTime<Utc> {
        compute_next(expr, offset, after).expect(expr)
    }

    #[test]
    fn cron_steps_ranges_and_weekdays() {
        assert_eq!(
            next("*/15 * * * *", utc(2025, 1, 1, 0, 7, 30), 0),
            utc(2025, 1, 1, 0, 15, 0)
        );
        assert_eq!(
            next("0 9 * * 1-5", utc(2025, 1, 3, 10, 0, 0), 0),
            utc(2025, 1, 6, 9, 0, 0)
        );
        assert_eq!(
            next("0 8 * * *", utc(2025, 1, 1, 0, 0, 0), 420),
            utc(2025, 1, 1, 1, 0, 0)
        );
    }

    #[test]
    fn cron_comma_lists_and_standard_dom_dow_or_semantics() {
        assert_eq!(
            next("0,30 9,17 1,15 * *", utc(2025, 1, 1, 9, 0, 0), 0),
            utc(2025, 1, 1, 9, 30, 0)
        );
        // The 2nd is neither dom=1 nor Sunday, so the next match is Sunday
        // even though day-of-month remains restricted to 1.
        assert_eq!(
            next("0 9 1 * 0", utc(2025, 1, 2, 0, 0, 0), 0),
            utc(2025, 1, 5, 9, 0, 0)
        );
        // A stepped wildcard remains conjunctive: Monday the 6th is a weekday
        // but not an odd day-of-month, so Tuesday the 7th is first.
        assert_eq!(
            next("0 9 */2 * 1-5", utc(2025, 1, 3, 10, 0, 0), 0),
            utc(2025, 1, 7, 9, 0, 0)
        );
        // An explicit full range is not syntactically '*': it is ORed with
        // restricted weekdays and therefore matches every day.
        assert_eq!(
            next("0 9 1-31 * 1-5", utc(2025, 1, 3, 10, 0, 0), 0),
            utc(2025, 1, 4, 9, 0, 0)
        );
    }

    #[test]
    fn cron_rejects_invalid_syntax_and_bounds() {
        for expr in [
            "61 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "5-1 * * * *",
            "1/2 * * * *",
            "a * * * *",
            "* * * *",
        ] {
            assert!(parse_cron(expr).is_err(), "{expr} must be invalid");
        }
    }

    #[test]
    fn cron_leap_day_and_month_boundaries_are_bounded() {
        assert_eq!(
            next("0 9 29 2 *", utc(2023, 3, 1, 0, 0, 0), 0),
            utc(2024, 2, 29, 9, 0, 0)
        );
        assert_eq!(
            next("0 0 31 1 *", utc(2025, 1, 30, 23, 59, 30), 0),
            utc(2025, 1, 31, 0, 0, 0)
        );
        // April 31 is syntactically valid but impossible: the scan terminates
        // with an error instead of looping forever.
        assert!(compute_next("0 0 31 4 *", 0, utc(2025, 1, 1, 0, 0, 0)).is_err());
        // A complete Gregorian scan still finds sparse leap-day/weekday
        // combinations decades apart instead of disabling them at runtime.
        assert_eq!(
            next("0 9 29 2 */7", utc(2032, 2, 29, 9, 0, 0), 0),
            utc(2060, 2, 29, 9, 0, 0)
        );
    }

    #[test]
    fn cron_exact_minute_is_strictly_after_input() {
        assert_eq!(
            next("* * * * *", utc(2025, 1, 1, 0, 0, 0), 0),
            utc(2025, 1, 1, 0, 1, 0)
        );
    }
}
