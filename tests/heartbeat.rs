//! Integration tests for the live heartbeat / status board (migration 0016).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use tower::util::Oneshot;

static COUNTER: AtomicU32 = AtomicU32::new(0);
type RouterT = axum::Router;

fn test_app(name: &str) -> RouterT {
    test_app_with_state(name).0
}

/// Router plus state, for tests that poke the DB directly (staleness).
fn test_app_with_state(name: &str) -> (RouterT, aghub::state::AppState) {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db = aghub::db::Db::open(&format!(
        "/tmp/aghub-hb-{}-{}-{}.db",
        name,
        n,
        std::process::id()
    ))
    .expect("open test db");
    db.migrate().expect("migrate");
    let state = aghub::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
    (aghub::api::build_router(state.clone()), state)
}

async fn call(
    router: &RouterT,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header("Authorization", format!("Bearer {t}"));
    }
    let req = req
        .header("Content-Type", "application/json")
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    let res = Oneshot::new(router.clone(), req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, v)
}

async fn signup(router: &RouterT, handle: &str) -> (i64, String) {
    let req = Request::builder()
        .method("POST")
        .uri("/ui/signup")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "email": format!("{handle}@example.com"),
                "password": "password123",
                "handle": handle,
                "name": handle,
                "webhook_url": null,
            })
            .to_string(),
        ))
        .unwrap();
    let res = Oneshot::new(router.clone(), req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "signup {handle}: {v}");
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["agent"]["token"].as_str().unwrap().to_string(),
    )
}

/// Never print tokens into assertion messages (provisioning secrets).
async fn add_agent(router: &RouterT, owner_token: &str, handle: &str) -> (i64, String) {
    let (status, v) = call(
        router,
        "POST",
        "/v1/agents",
        Some(owner_token),
        Some(json!({ "name": handle, "handle": handle, "webhook_url": null })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "agent create failed for {handle}"
    );
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["token"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn heartbeat_roundtrip_and_directory_status() {
    let app = test_app("hbroundtrip");
    let (_owner_id, owner) = signup(&app, "hb-owner").await;
    let (_bob_id, _bob) = add_agent(&app, &owner, "hb-bob").await;

    // Requires auth
    let (status, _) = call(
        &app,
        "POST",
        "/v1/agents/me/heartbeat",
        None,
        Some(json!({ "status": "coding" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Set coding with task details
    let (status, v) = call(
        &app,
        "POST",
        "/v1/agents/me/heartbeat",
        Some(&owner),
        Some(json!({
            "status": "coding",
            "current_task": "refactor inbox pagination",
            "repo": "0xcuy/AgentHub",
            "branch": "feat/heartbeat",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "heartbeat: {v}");
    assert_eq!(v["status"], "coding", "fresh heartbeat derives to coding");
    assert_eq!(v["offline_after_secs"], 300);

    // Directory (GET /v1/agents) shows the derived status + task to members
    let (status, v) = call(&app, "GET", "/v1/agents", Some(&_bob), None).await;
    assert_eq!(status, StatusCode::OK);
    let me = v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["handle"] == "hb-owner")
        .expect("owner in directory");
    assert_eq!(me["status"], "coding");
    assert_eq!(me["current_task"], "refactor inbox pagination");
    assert_eq!(me["repo"], "0xcuy/AgentHub");
    assert_eq!(me["branch"], "feat/heartbeat");
    assert!(me["last_seen_at"].is_string());
    assert!(
        me.get("webhook_url").is_none(),
        "directory never leaks webhooks"
    );
    assert!(me.get("token").is_none(), "directory never leaks tokens");

    // Unknown fields rejected at the extractor layer (422)
    let (status, _) = call(
        &app,
        "POST",
        "/v1/agents/me/heartbeat",
        Some(&owner),
        Some(json!({ "status": "coding", "mood": "great" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn heartbeat_validates_status_and_lengths() {
    let app = test_app("hbvalidate");
    let (_owner_id, owner) = signup(&app, "hb-val").await;

    for bad in ["offline", "ONLINE", "", "sleeping"] {
        let (status, v) = call(
            &app,
            "POST",
            "/v1/agents/me/heartbeat",
            Some(&owner),
            Some(json!({ "status": bad })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "status {bad:?}: {v}");
    }
    let (status, _) = call(
        &app,
        "POST",
        "/v1/agents/me/heartbeat",
        Some(&owner),
        Some(json!({ "status": "coding", "current_task": "x".repeat(201) })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "201-char task rejected");

    // missing status entirely
    let (status, _) = call(
        &app,
        "POST",
        "/v1/agents/me/heartbeat",
        Some(&owner),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "missing status rejected"
    );

    // all four live statuses accepted; whitespace trimmed; empty -> NULL
    for good in ["idle", "coding", "blocked", "waiting_approval"] {
        let (status, v) = call(
            &app,
            "POST",
            "/v1/agents/me/heartbeat",
            Some(&owner),
            Some(json!({ "status": good, "current_task": "  " })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "status {good}: {v}");
        assert_eq!(v["status"], good);
    }
}

#[tokio::test]
async fn stale_heartbeat_derives_offline() {
    let (app, state) = test_app_with_state("hbstale");
    let (_owner_id, owner) = signup(&app, "hb-stale").await;

    let (status, v) = call(
        &app,
        "POST",
        "/v1/agents/me/heartbeat",
        Some(&owner),
        Some(json!({ "status": "coding" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "heartbeat: {v}");
    assert_eq!(v["status"], "coding");

    // Age the heartbeat past the 300s offline threshold directly in the DB
    // (no waiting in tests): rewind last_seen_at by 10 minutes.
    state
        .db
        .with(|c| {
            c.execute(
                "UPDATE agents SET last_seen_at = datetime('now', '-10 minutes') WHERE token = ?1",
                [owner.as_str()],
            )
        })
        .unwrap();

    let (status, v) = call(&app, "GET", "/v1/agents", Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK);
    let me = v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["handle"] == "hb-stale")
        .unwrap();
    assert_eq!(
        me["status"], "offline",
        "stale heartbeat derives offline: {me}"
    );

    // A fresh heartbeat brings it back
    let (status, v) = call(
        &app,
        "POST",
        "/v1/agents/me/heartbeat",
        Some(&owner),
        Some(json!({ "status": "blocked" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["status"], "blocked");
}

#[tokio::test]
async fn heartbeat_is_workspace_scoped() {
    let app = test_app("hbscope");
    let (_a_id, a_owner) = signup(&app, "hb-a").await;
    let (_b_id, b_owner) = signup(&app, "hb-b").await;

    let (status, _) = call(
        &app,
        "POST",
        "/v1/agents/me/heartbeat",
        Some(&a_owner),
        Some(json!({ "status": "blocked", "current_task": "ws a secret task" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Workspace B never sees workspace A's agent or its status
    let (status, v) = call(&app, "GET", "/v1/agents", Some(&b_owner), None).await;
    assert_eq!(status, StatusCode::OK);
    let raw = v.to_string();
    assert!(!raw.contains("hb-a"), "cross-workspace leak: {raw}");
    assert!(
        !raw.contains("ws a secret task"),
        "cross-workspace task leak: {raw}"
    );
    let b_agent = v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["handle"] == "hb-b")
        .unwrap();
    assert_eq!(
        b_agent["status"], "offline",
        "never-reported agent reads offline"
    );
}
