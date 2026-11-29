use aghub::api::build_router;
use aghub::models::now_iso;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::util::Oneshot;

fn test_app() -> axum::Router {
    test_app_with_db().0
}

fn test_app_with_db() -> (axum::Router, aghub::db::Db) {
    let db = aghub::db::Db::open(":memory:").expect("open test db");
    db.migrate().expect("migrate");
    db.with(|c| {
        c.execute(
            "INSERT INTO agents (handle, name, token, webhook_url, created_at, workspace_id)
             VALUES ('bootstrap', 'Bootstrap', 'test-bootstrap-token', NULL, ?1, 1)",
            [now_iso()],
        )?;
        c.execute(
            "INSERT INTO users (email, password_hash, agent_id, created_at)
             SELECT 'bootstrap@test.local', 'x', id, ?1 FROM agents WHERE handle = 'bootstrap'",
            [now_iso()],
        )?;
        c.execute(
            "UPDATE workspaces SET owner_user_id = (SELECT id FROM users WHERE email = 'bootstrap@test.local') WHERE id = 1",
            [],
        )?;
        Ok(())
    })
    .expect("seed bootstrap workspace admin");
    let state = aghub::state::AppState::new(
        db.clone(),
        reqwest::Client::builder().build().unwrap(),
    );
    // The seeded workspace stands in for one created through the API, which
    // always starts its audit chain with a signed genesis entry.
    db.try_with(|c| {
        aghub::api::ledger::append_genesis(c, &state.ledger_key, 1)?;
        Ok(())
    })
    .expect("genesis for seeded workspace");
    let router = build_router(state);
    (router, db)
}

async fn call(
    router: &axum::Router,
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
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

async fn register(router: &axum::Router, handle: &str) -> String {
    let (status, v) = call(
        router,
        "POST",
        "/v1/agents",
        Some("test-bootstrap-token"),
        Some(json!({ "name": handle, "handle": handle })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "register failed: {v}");
    v["token"].as_str().unwrap().to_string()
}

fn handoff_body(title: &str) -> Value {
    json!({
        "title": title,
        "goal": "Continue the implementation from the frozen context.",
        "repo": "0xcuy/AgentHub",
        "branch": "feat/handoff-and-proof-cards",
        "worktree_path": "/root/agenthub-handoff-proofs",
        "files_changed": ["src/api/handoffs.rs", "static/handoffs.js"],
        "tests_status": "cargo test passes locally",
        "blockers": "none",
        "next_step": "Run the live UI verification"
    })
}

async fn create_handoff(router: &axum::Router, token: &str, title: &str) -> Value {
    let (status, v) = call(
        router,
        "POST",
        "/v1/handoffs",
        Some(token),
        Some(handoff_body(title)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create handoff failed: {v}");
    v["handoff"].clone()
}

async fn create_proof(router: &axum::Router, token: &str, handoff_id: Option<i64>) -> Value {
    let (status, v) = call(
        router,
        "POST",
        "/v1/proofs",
        Some(token),
        Some(json!({
            "handoff_id": handoff_id,
            "title": "Verification proof",
            "repo": "0xcuy/AgentHub",
            "branch": "feat/handoff-and-proof-cards",
            "commit_sha": "abc1234",
            "diff_stat": " 2 files changed, 120 insertions(+)",
            "files_touched": ["src/api/proofs.rs", "tests/handoffs_proofs.rs"],
            "test_command": "cargo test",
            "test_passed": true,
            "test_output_excerpt": "test result: ok. 120 passed; 0 failed"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create proof failed: {v}");
    v["proof"].clone()
}

fn seed_cross_workspace_agent(db: &aghub::db::Db, handle: &str, token: &str) {
    db.with(|c| {
        c.execute(
            "INSERT INTO workspaces (owner_user_id, slug, name, created_at)
             VALUES (NULL, ?1, 'Other Workspace', ?2)",
            rusqlite::params![format!("other-{handle}"), now_iso()],
        )?;
        let workspace_id = c.last_insert_rowid();
        c.execute(
            "INSERT INTO agents (handle, name, token, webhook_url, created_at, workspace_id)
             VALUES (?1, ?1, ?2, NULL, ?3, ?4)",
            rusqlite::params![handle, token, now_iso(), workspace_id],
        )?;
        Ok(())
    })
    .expect("seed cross-workspace agent");
}

#[tokio::test]
async fn handoff_create_list_get_and_status_filter() {
    let router = test_app();
    let token = register(&router, "handoff-maker").await;
    let created = create_handoff(&router, &token, "Frozen phase 1").await;
    assert_eq!(created["status"], "open");
    assert_eq!(created["from_agent_handle"], "handoff-maker");
    assert_eq!(created["files_changed"].as_array().unwrap().len(), 2);
    let id = created["id"].as_i64().unwrap();

    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/handoffs/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["handoff"]["title"], "Frozen phase 1");

    let (status, v) = call(
        &router,
        "GET",
        "/v1/handoffs?status=open",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["handoffs"].as_array().unwrap().len(), 1);
    let (status, v) = call(
        &router,
        "GET",
        "/v1/handoffs?status=picked_up",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["handoffs"].as_array().unwrap().len(), 0);

    let (status, _) = call(
        &router,
        "GET",
        "/v1/handoffs?status=bogus",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn atomic_double_pickup_has_exactly_one_winner_and_complete_works() {
    let router = test_app();
    let creator = register(&router, "handoff-creator").await;
    let alice = register(&router, "handoff-alice").await;
    let bob = register(&router, "handoff-bob").await;
    let handoff = create_handoff(&router, &creator, "Race me").await;
    let id = handoff["id"].as_i64().unwrap();
    let uri = format!("/v1/handoffs/{id}/pickup");

    let first = call(&router, "POST", &uri, Some(&alice), None);
    let second = call(&router, "POST", &uri, Some(&bob), None);
    let ((s1, v1), (s2, v2)) = tokio::join!(first, second);
    let statuses = [s1, s2];
    assert_eq!(
        statuses.iter().filter(|s| **s == StatusCode::OK).count(),
        1,
        "{v1} {v2}"
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|s| **s == StatusCode::CONFLICT)
            .count(),
        1,
        "{v1} {v2}"
    );

    let winner = if s1 == StatusCode::OK { &alice } else { &bob };
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{id}/complete"),
        Some(winner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["handoff"]["status"], "completed");

    // Completing twice is a conflict with a stable code, matching the
    // task_done / already_decided conventions elsewhere in the API.
    let (status, v2) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{id}/complete"),
        Some(winner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "double complete: {v2}");
    assert_eq!(v2["error"]["code"], "already_completed", "{v2}");

    let (status, _) = call(&router, "POST", &uri, Some(&alice), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn directed_handoff_cannot_be_picked_up_by_another_agent() {
    let router = test_app();
    let creator = register(&router, "directed-creator").await;
    let target = register(&router, "directed-target").await;
    let other = register(&router, "directed-other").await;
    let me: Value = call(&router, "GET", "/v1/agents/me", Some(&target), None)
        .await
        .1;
    let target_id = me["agent"]["id"].as_i64().unwrap();
    let mut body = handoff_body("Directed packet");
    body["to_agent_id"] = json!(target_id);
    let (status, v) = call(&router, "POST", "/v1/handoffs", Some(&creator), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let id = v["handoff"]["id"].as_i64().unwrap();

    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{id}/pickup"),
        Some(&other),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{id}/pickup"),
        Some(&target),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["handoff"]["claimed_by_agent_handle"], "directed-target");
}

#[tokio::test]
async fn cross_workspace_handoffs_and_proofs_are_not_found() {
    let (router, db) = test_app_with_db();
    seed_cross_workspace_agent(&db, "outsider", "outsider-token");
    let worker = register(&router, "isolation-worker").await;
    let handoff = create_handoff(&router, &worker, "Private workspace packet").await;
    let handoff_id = handoff["id"].as_i64().unwrap();
    let proof = create_proof(&router, &worker, Some(handoff_id)).await;
    let proof_id = proof["id"].as_i64().unwrap();

    let (status, v) = call(&router, "GET", "/v1/handoffs", Some("outsider-token"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["handoffs"].as_array().unwrap().len(), 0);
    let (status, _) = call(
        &router,
        "GET",
        &format!("/v1/handoffs/{handoff_id}"),
        Some("outsider-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/pickup"),
        Some("outsider-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, v) = call(&router, "GET", "/v1/proofs", Some("outsider-token"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["proofs"].as_array().unwrap().len(), 0);
    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/proofs/{proof_id}/review"),
        Some("outsider-token"),
        Some(json!({ "review_status": "verified" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn invalid_handoff_input_is_rejected() {
    let router = test_app();
    let token = register(&router, "handoff-validation").await;
    let (status, _) = call(
        &router,
        "POST",
        "/v1/handoffs",
        Some(&token),
        Some(json!({ "title": " ", "goal": "x" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = call(
        &router,
        "POST",
        "/v1/handoffs",
        Some(&token),
        Some(json!({ "title": "x", "goal": "x", "to_agent_id": 99999 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn proof_create_list_filter_and_admin_review_transitions() {
    let router = test_app();
    let worker = register(&router, "proof-worker").await;
    let handoff = create_handoff(&router, &worker, "Proof source").await;
    let proof = create_proof(&router, &worker, handoff["id"].as_i64()).await;
    let id = proof["id"].as_i64().unwrap();
    assert_eq!(proof["review_status"], "pending");
    assert_eq!(proof["test_passed"], true);
    assert_eq!(proof["handoff_title"], "Proof source");

    let (status, v) = call(
        &router,
        "GET",
        "/v1/proofs?review_status=pending",
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["proofs"].as_array().unwrap().len(), 1);

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/proofs/{id}/review"),
        Some(&worker),
        Some(json!({ "review_status": "verified", "review_note": "self approval" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/proofs/{id}/review"),
        Some("test-bootstrap-token"),
        Some(json!({ "review_status": "verified", "review_note": "evidence checked" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["proof"]["review_status"], "verified");
    assert_eq!(v["proof"]["reviewed_by_agent_handle"], "bootstrap");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/proofs/{id}/review"),
        Some("test-bootstrap-token"),
        Some(json!({ "review_status": "needs_changes", "review_note": "rerun mobile check" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["proof"]["review_status"], "needs_changes");
    assert_eq!(v["proof"]["review_note"], "rerun mobile check");

    let (status, v) = call(
        &router,
        "GET",
        "/v1/proofs?review_status=pending",
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["proofs"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn proof_validation_rejects_empty_required_fields_and_bad_handoff() {
    let router = test_app();
    let token = register(&router, "proof-validation").await;
    let (status, _) = call(
        &router,
        "POST",
        "/v1/proofs",
        Some(&token),
        Some(json!({ "title": "", "test_command": "cargo test", "test_passed": true })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = call(
        &router,
        "POST",
        "/v1/proofs",
        Some(&token),
        Some(json!({
            "title": "x", "test_command": "cargo test", "test_passed": true, "handoff_id": 99999
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn unauthenticated_handoff_and_proof_calls_are_rejected() {
    let router = test_app();
    for (method, uri, body) in [
        ("GET", "/v1/handoffs", None),
        (
            "POST",
            "/v1/handoffs",
            Some(json!({ "title": "x", "goal": "x" })),
        ),
        ("GET", "/v1/proofs", None),
        (
            "POST",
            "/v1/proofs",
            Some(json!({ "title": "x", "test_command": "x", "test_passed": true })),
        ),
    ] {
        let (status, _) = call(&router, method, uri, None, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
    }
}
