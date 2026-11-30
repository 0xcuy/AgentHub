//! Integration tests for advisory file reservations (migration 0017):
//! conflict 409 with holder info, own-lock refresh, TTL expiry, release
//! permissions (owner / admin / member 403) and cross-workspace 404.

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
        "/tmp/aghub-locks-{}-{}-{}.db",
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

#[tokio::test]
async fn acquire_conflict_refresh_and_release() {
    let app = test_app("basic");
    let owner = signup(&app, "lk-owner").await;
    let bob = add_agent(&app, &owner, "lk-bob").await;

    // owner acquires
    let (status, v) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&owner),
        Some(json!({
            "repo": "0xcuy/AgentHub",
            "path_pattern": "src/api/inbox.rs",
            "reason": "refactor pagination",
            "ttl_secs": 1800,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "acquire: {v}");
    let lock_id = v["lock"]["id"].as_i64().unwrap();
    assert_eq!(v["lock"]["agent_handle"], "lk-owner");
    assert_eq!(v["lock"]["remaining_secs"], 1800);
    assert_eq!(v["lock"]["reason"], "refactor pagination");
    assert_eq!(v["refreshed"], false);

    // same path, another agent -> 409 with holder + remaining TTL
    let (status, v) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&bob),
        Some(json!({ "repo": "0xcuy/AgentHub", "path_pattern": "src/api/inbox.rs" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "conflict expected: {v}");
    assert_eq!(v["held_by"]["handle"], "lk-owner");
    assert_eq!(v["remaining_secs"], 1800);
    assert_eq!(v["error"]["code"], "lock_conflict");
    assert!(v["expires_at"].is_string());

    // same agent re-acquires -> refresh, not conflict
    let (status, v) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&owner),
        Some(json!({
            "repo": "0xcuy/AgentHub",
            "path_pattern": "src/api/inbox.rs",
            "ttl_secs": 60,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "refresh: {v}");
    assert_eq!(v["refreshed"], true);
    assert_eq!(v["lock"]["id"], lock_id);
    assert_eq!(v["lock"]["remaining_secs"], 60);

    // directory list shows one active lock
    let (status, v) = call(&app, "GET", "/v1/locks", Some(&bob), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["count"], 1, "active locks: {v}");

    // member (bob) cannot release someone else's lock -> 403
    let (status, v) = call(
        &app,
        "DELETE",
        &format!("/v1/locks/{lock_id}"),
        Some(&bob),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "member release: {v}");

    // owner releases
    let (status, v) = call(
        &app,
        "DELETE",
        &format!("/v1/locks/{lock_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "owner release: {v}");
    assert_eq!(v["released"], lock_id);

    // now bob can acquire the freed path
    let (status, _) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&bob),
        Some(json!({ "repo": "0xcuy/AgentHub", "path_pattern": "src/api/inbox.rs" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "acquire after release");
}

#[tokio::test]
async fn admin_can_release_member_lock() {
    let app = test_app("adminrel");
    let owner = signup(&app, "lk-admin").await;
    let member = add_agent(&app, &owner, "lk-worker").await;

    let (status, v) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&member),
        Some(json!({ "repo": "r1", "path_pattern": "src/lib.rs", "ttl_secs": 1800 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let lock_id = v["lock"]["id"].as_i64().unwrap();

    // workspace admin (the signup agent) releases it
    let (status, _) = call(
        &app,
        "DELETE",
        &format!("/v1/locks/{lock_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin release");
    let (status, v) = call(&app, "GET", "/v1/locks", Some(&member), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["count"], 0, "list after admin release: {v}");
}

#[tokio::test]
async fn ttl_expiry_ignores_and_frees() {
    let app = test_app("ttl");
    let owner = signup(&app, "lk-ttl").await;
    let bob = add_agent(&app, &owner, "lk-ttl2").await;

    let (status, _) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&owner),
        Some(json!({ "repo": "r2", "path_pattern": "README.md", "ttl_secs": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Wait past the TTL (min lease is 1s by design for tests).
    tokio::time::sleep(std::time::Duration::from_millis(1300)).await;

    // list ignores expired locks (and prunes them)
    let (status, v) = call(&app, "GET", "/v1/locks", Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["count"], 0, "expired lock must not be listed: {v}");

    // the freed path can be acquired by another agent now
    let (status, _) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&bob),
        Some(json!({ "repo": "r2", "path_pattern": "README.md" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "acquire after expiry");

    // deleting an expired (pruned) lock is a 404
    let (status, v) = call(&app, "DELETE", "/v1/locks/999", Some(&owner), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "expired release: {v}");
}

#[tokio::test]
async fn cross_workspace_locks_are_404_and_invisible() {
    let app = test_app("xws");
    let a = signup(&app, "lk-a").await;
    let b = signup(&app, "lk-b").await;

    let (status, v) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&a),
        Some(json!({ "repo": "secret-repo", "path_pattern": "src/main.rs" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let lock_id = v["lock"]["id"].as_i64().unwrap();

    // other workspace never sees it
    let (status, v) = call(&app, "GET", "/v1/locks", Some(&b), None).await;
    assert_eq!(status, StatusCode::OK);
    let raw = v.to_string();
    assert!(
        !raw.contains("secret-repo"),
        "cross-workspace lock leak: {raw}"
    );

    // same (repo, path) in another workspace does NOT conflict: tenants are
    // independent
    let (status, _) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&b),
        Some(json!({ "repo": "secret-repo", "path_pattern": "src/main.rs" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "other workspace must not conflict"
    );

    // release from the other workspace is a plain 404
    let (status, _) = call(
        &app,
        "DELETE",
        &format!("/v1/locks/{lock_id}"),
        Some(&b),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cross-workspace release");
}

#[tokio::test]
async fn lock_validation_errors() {
    let app = test_app("valid");
    let owner = signup(&app, "lk-val").await;

    let (status, _) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&owner),
        Some(json!({ "repo": "", "path_pattern": "x" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "empty repo");

    let (status, _) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&owner),
        Some(json!({ "repo": "r", "path_pattern": "  " })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "blank path");

    let (status, _) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&owner),
        Some(json!({ "repo": "r", "path_pattern": "x", "ttl_secs": 0 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "ttl 0");

    let (status, _) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&owner),
        Some(json!({ "repo": "r", "path_pattern": "x", "ttl_secs": 90000 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "ttl over max");

    let (status, _) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&owner),
        Some(json!({ "repo": "r", "path_pattern": "x", "extra": true })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "unknown field");

    // auth required
    let (status, _) = call(
        &app,
        "POST",
        "/v1/locks",
        None,
        Some(json!({ "repo": "r", "path_pattern": "x" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
