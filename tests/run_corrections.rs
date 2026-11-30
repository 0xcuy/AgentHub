use aghub::api::build_router;
use aghub::models::now_iso;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::util::Oneshot;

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
    let state =
        aghub::state::AppState::new(db.clone(), reqwest::Client::builder().build().unwrap());
    db.try_with(|c| {
        aghub::api::ledger::append_genesis(c, &state.ledger_key, 1)?;
        Ok(())
    })
    .expect("genesis for seeded workspace");
    (build_router(state), db)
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

fn seed_run(db: &aghub::db::Db, agent_token: &str, status: &str) -> i64 {
    db.with(|c| {
        let agent_id: i64 = c.query_row(
            "SELECT id FROM agents WHERE token = ?1",
            [agent_token],
            |r| r.get(0),
        )?;
        c.execute(
            "INSERT INTO messages (sender_id, recipient_id, body, created_at)
             VALUES (?1, ?1, 'steer this run', ?2)",
            rusqlite::params![agent_id, now_iso()],
        )?;
        let message_id = c.last_insert_rowid();
        c.execute(
            "INSERT INTO agent_runs (agent_id, message_id, trigger_type, status, created_at, updated_at)
             VALUES (?1, ?2, 'manual', ?3, ?4, ?4)",
            rusqlite::params![agent_id, message_id, status, now_iso()],
        )?;
        Ok(c.last_insert_rowid())
    })
    .expect("seed run")
}

fn seed_other_workspace_run(db: &aghub::db::Db) -> (i64, String) {
    db.with(|c| {
        c.execute(
            "INSERT INTO workspaces (owner_user_id, slug, name, created_at)
             VALUES (NULL, 'corrections-other', 'Other Workspace', ?1)",
            [now_iso()],
        )?;
        let workspace_id = c.last_insert_rowid();
        c.execute(
            "INSERT INTO agents (handle, name, token, webhook_url, created_at, workspace_id)
             VALUES ('other-worker', 'Other Worker', 'other-worker-token', NULL, ?1, ?2)",
            rusqlite::params![now_iso(), workspace_id],
        )?;
        let agent_id = c.last_insert_rowid();
        c.execute(
            "INSERT INTO messages (sender_id, recipient_id, body, created_at)
             VALUES (?1, ?1, 'other workspace run', ?2)",
            rusqlite::params![agent_id, now_iso()],
        )?;
        let message_id = c.last_insert_rowid();
        c.execute(
            "INSERT INTO agent_runs (agent_id, message_id, trigger_type, status, created_at, updated_at)
             VALUES (?1, ?2, 'manual', 'queued', ?3, ?3)",
            rusqlite::params![agent_id, message_id, now_iso()],
        )?;
        Ok((c.last_insert_rowid(), "other-worker-token".to_string()))
    })
    .expect("seed other workspace run")
}

async fn post_correction(
    router: &axum::Router,
    token: &str,
    run_id: i64,
    text: &str,
) -> (StatusCode, Value) {
    call(
        router,
        "POST",
        &format!("/v1/runs/{run_id}/corrections"),
        Some(token),
        Some(json!({ "instruction": text, "priority": "normal" })),
    )
    .await
}

#[test]
fn openapi_documents_run_correction_worker_endpoints() {
    let spec = include_str!("../openapi.yaml");
    for needle in [
        "/v1/runs/{id}/corrections:",
        "/v1/runs/{id}/corrections/poll:",
        "/v1/runs/{id}/corrections/{correction_id}/apply:",
        "/v1/run-corrections/active-runs:",
        "run.correction_queued",
        "run.correction_applied",
        "so retrying after a lost",
        "#/components/schemas/RunCorrectionResponse",
        "#/components/schemas/RunCorrectionListResponse",
        "#/components/schemas/RunCorrectionActiveRunsResponse",
        "RunCorrectionSummary:",
        "RunCorrectionTarget:",
    ] {
        assert!(spec.contains(needle), "openapi.yaml missing {needle}");
    }
}

#[tokio::test]
async fn corrections_queue_poll_seen_and_apply_flow() {
    let (router, db) = test_app_with_db();
    let token = "test-bootstrap-token";
    let run_id = seed_run(&db, token, "queued");

    let (status, first) =
        post_correction(&router, token, run_id, "Use the compact table layout").await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(first["correction"]["status"], "queued");
    let (status, second) =
        post_correction(&router, token, run_id, "Keep the API backward compatible").await;
    assert_eq!(status, StatusCode::CREATED, "{second}");

    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/runs/{run_id}/corrections?status=queued"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["corrections"].as_array().unwrap().len(), 2);
    assert_eq!(v["summary"]["queued_count"], 2);
    assert_eq!(v["queued_count"], 2);

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/corrections/poll"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let polled = v["corrections"].as_array().unwrap();
    assert_eq!(polled.len(), 2);
    assert!(polled.iter().all(|c| c["status"] == "seen"));
    assert!(polled.iter().all(|c| c["seen_at"].is_string()));

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/corrections/poll"),
        Some(token),
        Some(json!({ "mark_seen": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let retry_polled = v["corrections"].as_array().unwrap();
    assert_eq!(retry_polled.len(), 2);
    assert!(retry_polled.iter().all(|c| c["status"] == "seen"));

    let correction_id = first["correction"]["id"].as_i64().unwrap();
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/corrections/{correction_id}/apply"),
        Some(token),
        Some(json!({ "worker_note": "Applied before the rendering step" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["correction"]["status"], "applied");
    assert_eq!(
        v["correction"]["worker_note"],
        "Applied before the rendering step"
    );
    assert!(v["correction"]["applied_at"].is_string());

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/corrections/poll"),
        Some(token),
        Some(json!({ "mark_seen": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let pending = v["corrections"].as_array().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["status"], "seen");
    assert_ne!(pending[0]["id"], correction_id);

    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/runs/{run_id}/corrections?status=all"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["summary"]["queued_count"], 0);
    assert_eq!(v["summary"]["seen_count"], 1);
    assert_eq!(v["summary"]["applied_count"], 1);
}

#[tokio::test]
async fn corrections_reject_empty_terminal_and_cross_workspace_runs() {
    let (router, db) = test_app_with_db();
    let token = "test-bootstrap-token";
    let active_run = seed_run(&db, token, "queued");

    let (status, v) = post_correction(&router, token, active_run, "   ").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");

    let finished_run = seed_run(&db, token, "succeeded");
    let (status, v) = post_correction(&router, token, finished_run, "too late").await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "run_already_finished");

    let (other_run, other_token) = seed_other_workspace_run(&db);
    let (status, v) = post_correction(&router, token, other_run, "cross workspace probe").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/runs/{other_run}/corrections"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{v}");

    let own_run = seed_run(&db, &other_token, "queued");
    let (status, v) = post_correction(&router, token, own_run, "another probe").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
}

#[tokio::test]
async fn active_run_targets_are_workspace_scoped_and_poll_requires_worker() {
    let (router, db) = test_app_with_db();
    let owner_token = "test-bootstrap-token";
    let run_id = seed_run(&db, owner_token, "delivered");
    let (other_run, _) = seed_other_workspace_run(&db);

    let (status, v) = call(
        &router,
        "GET",
        "/v1/run-corrections/active-runs",
        Some(owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let ids: Vec<i64> = v["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert!(ids.contains(&run_id));
    assert!(!ids.contains(&other_run));

    let member = register(&router, "steering-member").await;
    let (status, v) = post_correction(&router, &member, run_id, "Please narrow the diff").await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "workspace member may steer: {v}"
    );

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/corrections/poll"),
        Some(&member),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/corrections/poll"),
        Some(owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["corrections"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn corrections_are_capped_per_run() {
    let (router, db) = test_app_with_db();
    let token = "test-bootstrap-token";
    let run_id = seed_run(&db, token, "queued");
    db.with(|c| {
        let agent_id: i64 =
            c.query_row("SELECT id FROM agents WHERE token = ?1", [token], |r| {
                r.get(0)
            })?;
        for index in 0..100 {
            let status = if index == 0 { "queued" } else { "applied" };
            c.execute(
                "INSERT INTO run_corrections
                 (workspace_id, run_id, author_agent_id, instruction, priority, status, created_at)
                 VALUES (1, ?1, ?2, ?3, 'normal', ?4, ?5)",
                rusqlite::params![
                    run_id,
                    agent_id,
                    format!("existing correction {index}"),
                    status,
                    now_iso()
                ],
            )?;
        }
        Ok(())
    })
    .expect("seed correction cap");

    let (status, v) = post_correction(&router, token, run_id, "one correction too many").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert_eq!(v["error"]["code"], "correction_limit_reached");
}
