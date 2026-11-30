//! Personal approval notifications (feature 6): per-user opt-in preferences,
//! notification payload with approval id + deep link, and the separate
//! completion toggle.
//!
//! Origin: ParadevAI/Paradev#9818 — "I have to keep checking it to know
//! when to come back." The workspace admin should be told that an approval
//! is waiting and land on that exact approval, without polling.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use tower::util::Oneshot;

type RouterT = axum::Router;

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn test_app(name: &str) -> RouterT {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db = aghub::db::Db::open(&format!(
        "/tmp/aghub-test-{}-{}-{}.db",
        name,
        n,
        std::process::id()
    ))
    .expect("open test db");
    db.migrate().expect("migrate");
    let mut state = aghub::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
    state.allow_private_webhooks = true;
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

/// Same as `call` but with a session cookie (the human UI surface).
async fn call_cookie(
    router: &RouterT,
    method: &str,
    uri: &str,
    cookie: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("cookie", cookie)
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

/// Human signup: creates the user, their workspace (they are the admin)
/// and their linked agent. Returns (email, agent token, session cookie).
async fn signup(router: &RouterT, handle: &str) -> (String, String, String) {
    let email = format!("{handle}@example.com");
    let req = Request::builder()
        .method("POST")
        .uri("/ui/signup")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "email": email,
                "password": "password123",
                "handle": handle,
                "name": handle,
            })
            .to_string(),
        ))
        .unwrap();
    let res = Oneshot::new(router.clone(), req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "signup failed for {handle}");
    let cookie = res
        .headers()
        .get("set-cookie")
        .expect("signup sets the session cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    let token = v["agent"]["token"].as_str().unwrap().to_string();
    (email, token, cookie)
}

async fn login_cookie(router: &RouterT, email: &str) -> String {
    let req = Request::builder()
        .method("POST")
        .uri("/ui/login")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({ "email": email, "password": "password123" }).to_string(),
        ))
        .unwrap();
    let res = Oneshot::new(router.clone(), req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "login {email} must succeed");
    res.headers()
        .get("set-cookie")
        .expect("login sets the session cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

/// Add a worker agent to the owner's workspace; it files approvals.
async fn add_agent(router: &RouterT, owner_token: &str, handle: &str) -> String {
    let (status, v) = call(
        router,
        "POST",
        "/v1/agents",
        Some(owner_token),
        Some(json!({ "name": handle, "handle": handle })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "agent create failed for {handle}"
    );
    v["token"].as_str().unwrap().to_string()
}

async fn put_prefs(router: &RouterT, cookie: &str, body: Value) -> (StatusCode, Value) {
    call_cookie(router, "PUT", "/ui/api/notify/prefs", cookie, Some(body)).await
}

async fn get_prefs(router: &RouterT, cookie: &str) -> (StatusCode, Value) {
    call_cookie(router, "GET", "/ui/api/notify/prefs", cookie, None).await
}

async fn list_notifications(router: &RouterT, cookie: &str, query: &str) -> (StatusCode, Value) {
    call_cookie(
        router,
        "GET",
        &format!("/ui/api/notifications{query}"),
        cookie,
        None,
    )
    .await
}

async fn file_approval(router: &RouterT, token: &str, action: &str) -> (i64, Value) {
    let (status, v) = call(
        router,
        "POST",
        "/v1/approvals",
        Some(token),
        Some(json!({
            "action": action,
            "command_preview": "deploy --prod",
            "risk_level": "high",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "approval create failed: {v}");
    let id = v["approval"]["id"].as_i64().unwrap();
    (id, v["approval"].clone())
}

// --- preference toggles ---

#[tokio::test]
async fn prefs_default_off_and_toggle_independently() {
    let router = test_app("notify-prefs");
    let (_email, _token, cookie) = signup(&router, "owner").await;

    // Default: no saved row = both switches off.
    let (status, v) = get_prefs(&router, &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["prefs"]["approvals"], false, "default must be off: {v}");
    assert_eq!(v["prefs"]["completions"], false, "default must be off: {v}");

    // Toggling one switch must not flip the other.
    let (status, v) = put_prefs(&router, &cookie, json!({ "approvals": true })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["prefs"]["approvals"], true);
    assert_eq!(v["prefs"]["completions"], false);

    let (status, v) = put_prefs(&router, &cookie, json!({ "completions": true })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["prefs"]["approvals"], true);
    assert_eq!(v["prefs"]["completions"], true);

    let (status, v) = put_prefs(&router, &cookie, json!({ "approvals": false })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["prefs"]["approvals"], false);
    assert_eq!(
        v["prefs"]["completions"], true,
        "completion switch must stay untouched"
    );

    // Toggling off persists (a fresh read sees the saved row).
    let (status, v) = get_prefs(&router, &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["prefs"]["approvals"], false);
    assert_eq!(v["prefs"]["completions"], true);

    // Empty update is rejected; unknown fields too.
    let (status, _) = put_prefs(&router, &cookie, json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Unknown fields are rejected by deny_unknown_fields (axum answers 422).
    let (status, _) = put_prefs(&router, &cookie, json!({ "approvals": true, "extra": 1 })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Session cookie required: bearer tokens do not reach these endpoints.
    let (status, _) = call(&router, "GET", "/ui/api/notify/prefs", Some("nope"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call_cookie(
        &router,
        "GET",
        "/ui/api/notify/prefs",
        "aghub_session=x",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// --- opt-in delivery: default off means no notifications ---

#[tokio::test]
async fn no_notifications_until_the_owner_opts_in() {
    let router = test_app("notify-optin");
    let (_email, owner_token, cookie) = signup(&router, "owner").await;
    let worker = add_agent(&router, &owner_token, "worker").await;

    // Preference never saved: filing an approval produces nothing.
    let (approval_id, _) = file_approval(&router, &worker, "deploy prod").await;
    let (status, v) = list_notifications(&router, &cookie, "?limit=50").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        v["notifications"].as_array().map(Vec::len),
        Some(0),
        "opt-in feature must stay silent by default: {v}"
    );
    assert_eq!(v["unread"], 0);

    // Opt in: the NEXT approval notifies (the earlier one stays silent —
    // it was filed while the switch was off).
    let (status, _v) = put_prefs(&router, &cookie, json!({ "approvals": true })).await;
    assert_eq!(status, StatusCode::OK);
    let (second_id, _) = file_approval(&router, &worker, "deploy prod again").await;
    let (status, v) = list_notifications(&router, &cookie, "?limit=50").await;
    assert_eq!(status, StatusCode::OK);
    let items = v["notifications"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1, "exactly one notification after opt-in: {v}");
    assert_eq!(items[0]["approval_id"].as_i64(), Some(second_id));
    assert_ne!(items[0]["approval_id"].as_i64(), Some(approval_id));

    // Opt back out: new approvals are silent again, old rows untouched.
    let (status, _v) = put_prefs(&router, &cookie, json!({ "approvals": false })).await;
    assert_eq!(status, StatusCode::OK);
    let (_third_id, _) = file_approval(&router, &worker, "deploy prod once more").await;
    let (status, v) = list_notifications(&router, &cookie, "?limit=50").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["notifications"].as_array().unwrap().len(), 1);
}

// --- payload: approval id + deep link ---

#[tokio::test]
async fn approval_notification_payload_carries_id_and_deep_link() {
    let router = test_app("notify-payload");
    let (email, owner_token, cookie) = signup(&router, "owner").await;
    let worker = add_agent(&router, &owner_token, "worker").await;

    let (status, _) = put_prefs(&router, &cookie, json!({ "approvals": true })).await;
    assert_eq!(status, StatusCode::OK);

    let (approval_id, approval) = file_approval(&router, &worker, "rm production data").await;

    let (status, v) = list_notifications(&router, &cookie, "?limit=50").await;
    assert_eq!(status, StatusCode::OK);
    let items = v["notifications"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1);
    let n = &items[0];
    assert_eq!(n["kind"], "approval_requested");
    assert_eq!(
        n["approval_id"].as_i64(),
        Some(approval_id),
        "payload must carry the approval id: {n}"
    );
    assert_eq!(
        n["deep_link"].as_str(),
        Some(format!("/app?approval={approval_id}").as_str()),
        "deep link must open that exact approval: {n}"
    );
    assert!(n["title"].as_str().unwrap().contains("rm production data"));
    assert_eq!(n["body"], approval["command_preview"]);
    assert!(n["read_at"].is_null(), "fresh notification is unread");
    assert_eq!(v["unread"], 1);

    // The login page lands on the first unread approval notification: a
    // fresh session must see it with the right deep link.
    let fresh_cookie = login_cookie(&router, &email).await;
    let (status, v) = list_notifications(&router, &fresh_cookie, "?unread=1&limit=10").await;
    assert_eq!(status, StatusCode::OK);
    let unread = v["notifications"].as_array().unwrap().clone();
    assert_eq!(unread.len(), 1);
    assert_eq!(unread[0]["approval_id"].as_i64(), Some(approval_id));
    assert!(unread[0]["deep_link"]
        .as_str()
        .unwrap()
        .starts_with("/app?approval="));

    // Mark read: unread list empties, re-marking is idempotent.
    let id = n["id"].as_i64().unwrap();
    let (status, v) = call_cookie(
        &router,
        "POST",
        &format!("/ui/api/notifications/{id}/read"),
        &cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "mark read failed: {v}");
    assert!(!v["notification"]["read_at"].is_null());
    let (status, v) = list_notifications(&router, &cookie, "?unread=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["notifications"].as_array().unwrap().len(), 0);
    assert_eq!(v["unread"], 0);
    let (status, v) = call_cookie(
        &router,
        "POST",
        &format!("/ui/api/notifications/{id}/read"),
        &cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "mark read must be idempotent: {v}");

    // Another user's notifications are invisible (per-user inbox).
    let (_other_email, _other_token, other_cookie) = signup(&router, "otherowner").await;
    let (status, v) = list_notifications(&router, &other_cookie, "?limit=50").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["notifications"].as_array().unwrap().len(), 0);
    let (status, _) = call_cookie(
        &router,
        "POST",
        &format!("/ui/api/notifications/{id}/read"),
        &other_cookie,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "foreign notification ids must 404"
    );
}

// --- triage action_approval shares the approvals switch ---

#[tokio::test]
async fn pending_triage_action_notifies_auto_approved_does_not() {
    let router = test_app("notify-triage");
    let (_email, owner_token, cookie) = signup(&router, "owner").await;
    let worker = add_agent(&router, &owner_token, "worker").await;
    let (status, _) = put_prefs(&router, &cookie, json!({ "approvals": true })).await;
    assert_eq!(status, StatusCode::OK);

    // A require_human action lands in the queue as pending: notify.
    let (status, v) = call(
        &router,
        "POST",
        "/v1/triage/check",
        Some(&worker),
        Some(json!({
            "kind": "action_approval",
            "title": "Wipe the production database",
            "command_or_context": "drop table users",
            "risk_level": "high",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "triage check failed: {v}");
    assert_eq!(v["status"], "pending");
    let item_id = v["item_id"].as_i64().unwrap();

    let (status, v) = list_notifications(&router, &cookie, "?limit=50").await;
    assert_eq!(status, StatusCode::OK);
    let items = v["notifications"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1, "pending action_approval must notify: {v}");
    assert_eq!(items[0]["kind"], "triage_action");
    assert_eq!(items[0]["triage_item_id"].as_i64(), Some(item_id));
    assert_eq!(
        items[0]["deep_link"].as_str(),
        Some(format!("/app?triage={item_id}").as_str())
    );

    // An auto-approved action never waits for a human: no notification.
    let (status, v) = call(
        &router,
        "POST",
        "/v1/triage/check",
        Some(&worker),
        Some(json!({
            "kind": "action_approval",
            "title": "Run the test suite",
            "command_or_context": "cargo test",
            "risk_level": "low",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["status"], "auto_approved");
    let (status, v) = list_notifications(&router, &cookie, "?limit=50").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        v["notifications"].as_array().unwrap().len(),
        1,
        "auto_approved must not notify"
    );
}

// --- completion has its own switch ---

/// Create, claim and complete one task as the given worker; returns its id.
async fn done_task(router: &RouterT, owner_token: &str, worker: &str, title: &str) -> i64 {
    let (status, v) = call(
        router,
        "POST",
        "/v1/tasks",
        Some(owner_token),
        Some(json!({ "title": title })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "task create failed: {v}");
    let task_id = v["task"]["id"].as_i64().unwrap();
    let (status, _) = call(
        router,
        "POST",
        &format!("/v1/tasks/{task_id}/claim"),
        Some(worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "claim failed");
    let (status, v) = call(
        router,
        "POST",
        &format!("/v1/tasks/{task_id}/complete"),
        Some(worker),
        Some(json!({ "proof_summary": "all green" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "complete failed: {v}");
    task_id
}

#[tokio::test]
async fn completion_toggle_is_honored_separately() {
    let router = test_app("notify-completion");
    let (_email, owner_token, cookie) = signup(&router, "owner").await;
    let worker = add_agent(&router, &owner_token, "worker").await;

    // Both switches start off: a completed task notifies nobody.
    let _t1 = done_task(&router, &owner_token, &worker, "quiet task").await;
    let (status, v) = list_notifications(&router, &cookie, "?limit=50").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        v["notifications"].as_array().unwrap().len(),
        0,
        "completions off by default"
    );

    // Completions ON, approvals OFF: only the completion fires.
    let (status, v) = put_prefs(&router, &cookie, json!({ "completions": true })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["prefs"]["approvals"], false);

    let t2 = done_task(&router, &owner_token, &worker, "noisy task").await;
    let (status, v) = list_notifications(&router, &cookie, "?limit=50").await;
    assert_eq!(status, StatusCode::OK);
    let items = v["notifications"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1, "exactly one completion notification: {v}");
    assert_eq!(items[0]["kind"], "completion");
    assert_eq!(items[0]["task_id"].as_i64(), Some(t2));
    assert_eq!(
        items[0]["deep_link"].as_str(),
        Some(format!("/app?task={t2}").as_str())
    );
    assert!(items[0]["title"].as_str().unwrap().contains("noisy task"));

    // Approvals stay OFF while completions are ON: filing an approval
    // produces nothing — the two switches are independent in BOTH ways.
    let (_approval_id, _) = file_approval(&router, &worker, "deploy prod").await;
    let (status, v) = list_notifications(&router, &cookie, "?limit=50").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        v["notifications"].as_array().unwrap().len(),
        1,
        "approvals switch is off; approval must not notify: {v}"
    );

    // Turn completions off again: new completions go silent, and the
    // approvals switch can be flipped on without resurrecting completions.
    let (status, _v) = put_prefs(
        &router,
        &cookie,
        json!({ "completions": false, "approvals": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let t3 = done_task(&router, &owner_token, &worker, "silent again").await;
    let (_approval_id, _) = file_approval(&router, &worker, "deploy prod 2").await;
    let (status, v) = list_notifications(&router, &cookie, "?limit=50").await;
    assert_eq!(status, StatusCode::OK);
    let items = v["notifications"].as_array().unwrap().clone();
    assert_eq!(items.len(), 2, "one completion + one approval: {v}");
    assert!(
        !items.iter().any(|n| n["task_id"].as_i64() == Some(t3)),
        "completion for the silenced task must not exist: {v}"
    );
    assert_eq!(
        items[0]["kind"], "approval_requested",
        "newest row is the approval: {v}"
    );
}
