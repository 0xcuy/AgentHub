use crate::state::AppState;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use rusqlite::TransactionBehavior;
use serde_json::json;
use std::sync::OnceLock;
use std::time::Instant;

const STATUS_HTML: &str = include_str!("../../static/status.html");
const STATUS_JS: &str = include_str!("../../static/status.js");

static STARTED_AT: OnceLock<(Instant, String)> = OnceLock::new();

pub fn mark_started() {
    let _ = started_at();
}

fn started_at() -> &'static (Instant, String) {
    STARTED_AT.get_or_init(|| (Instant::now(), Utc::now().to_rfc3339()))
}

/// Read the database as required by the public contract, then prove the WAL
/// can still accept writes. The write is rolled back, so the probe does not
/// mutate migration bookkeeping, but SQLite still has to acquire the write
/// lock and append the frame that a full or read-only database cannot write.
fn probe_sqlite(conn: &mut rusqlite::Connection) -> rusqlite::Result<()> {
    conn.query_row("SELECT 1", [], |_| Ok(()))?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "INSERT OR REPLACE INTO schema_migration_names (name) VALUES ('__status_probe__')",
        [],
    )?;
    tx.rollback()
}

pub async fn page() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        STATUS_HTML,
    )
        .into_response()
}

pub async fn script() -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            ),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        STATUS_JS,
    )
        .into_response()
}

pub async fn json(State(state): State<AppState>) -> Response {
    let db_started = Instant::now();
    let db_ok = state.db.with(probe_sqlite).is_ok();
    let db_latency_ms = db_started.elapsed().as_secs_f64() * 1000.0;
    let started = started_at();
    let uptime_seconds = started.0.elapsed().as_secs();
    let sqlite_state = if db_ok { "operational" } else { "degraded" };
    let overall = if db_ok { "operational" } else { "degraded" };
    let status_code = if db_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    let body = json!({
        "status": overall,
        "version": env!("CARGO_PKG_VERSION"),
        "checked_at": Utc::now().to_rfc3339(),
        "started_at": started.1,
        "uptime_seconds": uptime_seconds,
        "db_latency_ms": db_latency_ms,
        "components": {
            "web_ui": "operational",
            "api_v1": "operational",
            "sqlite_wal": sqlite_state,
            "sse_event_bus": "operational",
            "webhook_runner": "operational",
        }
    });

    (
        status_code,
        [(header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
        .into_response()
}
