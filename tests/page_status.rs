use aghub::api::build_router;
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::util::Oneshot;

fn test_app_with_state() -> (axum::Router, aghub::state::AppState) {
    let db = aghub::db::Db::open(":memory:").expect("open test db");
    db.migrate().expect("migrate");
    let state = aghub::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
    (build_router(state.clone()), state)
}

fn test_app() -> axum::Router {
    test_app_with_state().0
}

async fn get(router: axum::Router, uri: &str) -> axum::response::Response {
    let req = Request::builder()
        .uri(uri)
        .body(Body::empty())
        .expect("build request");
    Oneshot::new(router, req).await.expect("response")
}

#[tokio::test]
async fn status_page_is_public_html_with_strict_script_csp() {
    let res = get(test_app(), "/status").await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/html")));
    let csp = res
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .expect("status page has CSP");
    assert!(csp.contains("script-src 'self'"));
    assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("Live process telemetry"));
    assert!(html.contains("/status.js"));
    assert!(!html.contains("<script>"));
}

#[tokio::test]
async fn status_script_is_public_javascript() {
    let res = get(test_app(), "/status.js").await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/javascript")));
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let js = String::from_utf8(body.to_vec()).unwrap();
    assert!(js.contains("/status.json"));
    assert!(!js.contains("innerHTML"));
}

#[tokio::test]
async fn status_json_reports_live_health_without_sensitive_data() {
    let res = get(test_app(), "/status.json").await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(body.to_vec()).unwrap();
    let json: Value = serde_json::from_str(&text).expect("valid json");

    assert_eq!(json["status"], "operational");
    assert!(json["uptime_seconds"].as_u64().is_some());
    assert!(json["db_latency_ms"].as_f64().is_some_and(|v| v >= 0.0));
    assert_eq!(json["components"]["web_ui"], "operational");
    assert_eq!(json["components"]["api_v1"], "operational");
    assert_eq!(json["components"]["sqlite_wal"], "operational");
    assert_eq!(json["components"]["sse_event_bus"], "operational");
    assert_eq!(json["components"]["webhook_runner"], "operational");

    let lowered = text.to_lowercase();
    for forbidden in [
        "workspace",
        "agent_id",
        "handle",
        "token",
        "message",
        "/root/",
        "/var/lib",
        "aghub.db",
    ] {
        assert!(
            !lowered.contains(forbidden),
            "exposed sensitive marker {forbidden}"
        );
    }
}

#[tokio::test]
async fn sqlite_write_probe_leaves_no_migration_bookkeeping_residue() {
    let (router, state) = test_app_with_state();
    for _ in 0..2 {
        let res = get(router.clone(), "/status.json").await;
        assert_eq!(res.status(), StatusCode::OK);
    }
    let residue: i64 = state
        .db
        .with(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM schema_migration_names WHERE name = '__status_probe__'",
                [],
                |row| row.get(0),
            )
        })
        .expect("probe residue query");
    assert_eq!(residue, 0);
}

#[tokio::test]
async fn status_json_does_not_consume_the_shared_anonymous_api_quota() {
    let router = test_app();
    for _ in 0..300 {
        let res = get(router.clone(), "/v1/channels").await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    let res = get(router.clone(), "/v1/channels").await;
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);

    let res = get(router, "/status.json").await;
    assert_eq!(res.status(), StatusCode::OK);
}
