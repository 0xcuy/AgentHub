//! Integration tests for the task queue (atomic claim) and the human
//! approval gate (migration 0018).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use tower::util::Oneshot;

static COUNTER: AtomicU32 = AtomicU32::new(0);
type RouterT = axum::Router;

fn test_app(name: &str) -> RouterT {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db = aghub::db::Db::open(&format!(
        "/tmp/aghub-tasks-{}-{}-{}.db",
        name,
        n,
        std::process::id()
    ))
    .expect("open test db");
    db.migrate().expect("migrate");
    let state = aghub::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
    aghub::api::build_router(state)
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

async fn signup(router: &RouterT, handle: &str) -> String {
    let (status, v) = call(
        router,
        "POST",
        "/ui/signup",
        None,
        Some(json!({
            "email": format!("{handle}@example.com"),
            "password": "password123",
            "handle": handle,
            "name": handle,
            "webhook_url": null,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "signup {handle}: {v}");
    v["agent"]["token"].as_str().unwrap().to_string()
}

async fn add_agent(router: &RouterT, owner_token: &str, handle: &str) -> String {
    let (status, v) = call(
        router,
        "POST",
        "/v1/agents",
        Some(owner_token),
        Some(json!({ "name": handle, "handle": handle, "webhook_url": null })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "agent create {handle}");
    v["token"].as_str().unwrap().to_string()
}

async fn create_task(router: &RouterT, token: &str, title: &str) -> i64 {
    let (status, v) = call(
        router,
        "POST",
        "/v1/tasks",
        Some(token),
        Some(json!({ "title": title, "description": "do the thing" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "task create: {v}");
    v["task"]["id"].as_i64().unwrap()
}

#[tokio::test]
async fn atomic_double_claim_only_one_agent_wins() {
    let app = test_app("race");
    let owner = signup(&app, "tk-race").await;
    let a = add_agent(&app, &owner, "tk-a").await;
    let b = add_agent(&app, &owner, "tk-b").await;
    let task = create_task(&app, &owner, "refactor inbox").await;

    // Both claim concurrently; SQLite's connection mutex serializes the two
    // UPDATE ... WHERE status='open' statements — exactly one wins.
    let uri = format!("/v1/tasks/{task}/claim");
    let (ra, rb) = tokio::join!(
        call(&app, "POST", uri.as_str(), Some(&a), None),
        call(&app, "POST", uri.as_str(), Some(&b), None),
    );
    let statuses = [ra.0, rb.0];
    let winners = statuses.iter().filter(|s| **s == StatusCode::OK).count();
    let conflicts = statuses
        .iter()
        .filter(|s| **s == StatusCode::CONFLICT)
        .count();
    assert_eq!(
        winners, 1,
        "exactly one claim winner: {statuses:?} {ra:?} {rb:?}"
    );
    assert_eq!(conflicts, 1, "exactly one 409 loser: {statuses:?}");

    // The loser's body names the current state.
    let (loser, winner) = if ra.0 == StatusCode::CONFLICT {
        (&ra, &rb)
    } else {
        (&rb, &ra)
    };
    assert_eq!(loser.1["error"]["code"], "task_not_open");
    assert_eq!(winner.1["claimed"], true);
    assert_eq!(winner.1["task"]["status"], "claimed");

    // A third claim after the race also loses.
    let c = add_agent(&app, &owner, "tk-c").await;
    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task}/claim"),
        Some(&c),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");

    // Queue view: the task shows claimed + assignee.
    let (status, v) = call(&app, "GET", "/v1/tasks?status=claimed", Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["count"], 1);
    assert!(v["tasks"][0]["assigned_to_handle"].is_string(), "{v}");
}

#[tokio::test]
async fn complete_flow_and_permissions() {
    let app = test_app("complete");
    let owner = signup(&app, "tk-cmp").await;
    let worker = add_agent(&app, &owner, "tk-worker").await;
    let outsider = signup(&app, "tk-outsider").await;
    let task = create_task(&app, &owner, "ship heartbeat").await;

    // Cannot complete an unclaimed task
    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task}/complete"),
        Some(&owner),
        Some(json!({ "proof_summary": "tests" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "unclaimed complete: {v}");
    assert_eq!(v["error"]["code"], "task_not_claimed");

    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task}/claim"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // A random other-workspace agent gets a 404, not a 403 (no existence leak)
    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task}/complete"),
        Some(&outsider),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cross-workspace complete");
    // Same for claim
    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task}/claim"),
        Some(&outsider),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cross-workspace claim");

    // Another member (non-assignee, non-admin) cannot complete
    let bystander = add_agent(&app, &owner, "tk-bystander").await;
    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task}/complete"),
        Some(&bystander),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "bystander complete: {v}");

    // The assignee completes with proof
    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task}/complete"),
        Some(&worker),
        Some(json!({ "proof_summary": "cargo test 116/116 green" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "assignee complete: {v}");
    assert_eq!(v["task"]["status"], "done");
    assert_eq!(v["task"]["proof_summary"], "cargo test 116/116 green");

    // Double completion conflicts
    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task}/complete"),
        Some(&worker),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "task_done");

    // Admin may complete someone else's claimed task
    let task2 = create_task(&app, &owner, "admin closes it").await;
    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task2}/claim"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task2}/complete"),
        Some(&owner),
        Some(json!({ "proof_summary": "closed by admin" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin complete");
}

#[tokio::test]
async fn task_validation_and_listing() {
    let app = test_app("valid");
    let owner = signup(&app, "tk-val").await;
    let member = add_agent(&app, &owner, "tk-member").await;

    let (status, _) = call(
        &app,
        "POST",
        "/v1/tasks",
        Some(&owner),
        Some(json!({ "title": "  " })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "blank title");

    let (status, _) = call(
        &app,
        "POST",
        "/v1/tasks",
        Some(&owner),
        Some(json!({ "title": "x", "unknown": true })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "unknown field");

    // assigned_to must be a same-workspace agent
    let outsider = signup(&app, "tk-val-out").await;
    let (status, v) = call(
        &app,
        "POST",
        "/v1/tasks",
        Some(&owner),
        Some(json!({ "title": "x", "assigned_to": 42 })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "assignee outside workspace: {v}"
    );
    let _ = outsider;

    // member may create + list; list only shows own workspace
    let task = create_task(&app, &member, "member task").await;
    assert!(task > 0);
    let (status, v) = call(&app, "GET", "/v1/tasks", Some(&member), None).await;
    assert_eq!(status, StatusCode::OK);
    let raw = v.to_string();
    assert!(raw.contains("member task"));
    assert!(
        !raw.contains("tk-val-out"),
        "cross-workspace leak in list: {raw}"
    );

    // status filter validation
    let (status, _) = call(&app, "GET", "/v1/tasks?status=nope", Some(&owner), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bad status filter");
}

#[tokio::test]
async fn approval_gate_admin_only_decisions() {
    let app = test_app("gate");
    let owner = signup(&app, "ap-admin").await; // workspace admin
    let worker = add_agent(&app, &owner, "ap-worker").await;
    let task = create_task(&app, &owner, "deploy staging").await;

    // Worker files a high-risk request
    let (status, v) = call(
        &app,
        "POST",
        "/v1/approvals",
        Some(&worker),
        Some(json!({
            "action": "deploy produksi",
            "command_preview": "systemctl restart agenthub && ./scripts/rollback.sh",
            "risk_level": "high",
            "task_id": task,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "approval create: {v}");
    let approval = v["approval"]["id"].as_i64().unwrap();
    assert_eq!(v["approval"]["status"], "pending");
    assert_eq!(v["approval"]["risk_level"], "high");
    assert_eq!(v["approval"]["agent_handle"], "ap-worker");

    // invalid risk level
    let (status, _) = call(
        &app,
        "POST",
        "/v1/approvals",
        Some(&worker),
        Some(json!({ "action": "x", "command_preview": "y", "risk_level": "extreme" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // task_id must exist in the workspace
    let (status, _) = call(
        &app,
        "POST",
        "/v1/approvals",
        Some(&worker),
        Some(json!({ "action": "x", "command_preview": "y", "task_id": 999 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "nonexistent task_id");

    // non-admin cannot decide
    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/approvals/{approval}/decide"),
        Some(&worker),
        Some(json!({ "decision": "approved" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "worker decide: {v}");

    // invalid decision value (even from admin)
    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/approvals/{approval}/decide"),
        Some(&owner),
        Some(json!({ "decision": "maybe" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // pending list shows it (worker sees the queue; badge data)
    let (status, v) = call(
        &app,
        "GET",
        "/v1/approvals?status=pending",
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["pending"], 1, "{v}");
    assert_eq!(
        v["approvals"][0]["command_preview"],
        "systemctl restart agenthub && ./scripts/rollback.sh"
    );

    // single approval view (hub_check_approval)
    let (status, v) = call(
        &app,
        "GET",
        &format!("/v1/approvals/{approval}"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["approval"]["status"], "pending");

    // admin approves
    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/approvals/{approval}/decide"),
        Some(&owner),
        Some(json!({ "decision": "approved" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin decide: {v}");
    assert_eq!(v["approval"]["status"], "approved");
    assert_eq!(v["approval"]["decided_by_handle"], "ap-admin");
    assert!(v["approval"]["decided_at"].is_string());

    // pending count back to 0
    let (status, v) = call(
        &app,
        "GET",
        "/v1/approvals?status=pending",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["pending"], 0);

    // double decision conflicts
    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/approvals/{approval}/decide"),
        Some(&owner),
        Some(json!({ "decision": "rejected" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "already_decided");

    // cross-workspace decide is 404
    let other = signup(&app, "ap-other").await;
    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/approvals/{approval}/decide"),
        Some(&other),
        Some(json!({ "decision": "approved" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cross-workspace decide");

    // cross-workspace view is 404 too
    let (status, _) = call(
        &app,
        "GET",
        &format!("/v1/approvals/{approval}"),
        Some(&other),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
