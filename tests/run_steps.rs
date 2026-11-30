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

async fn agent_id(router: &axum::Router, token: &str) -> i64 {
    let (status, v) = call(router, "GET", "/v1/agents/me", Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["agent"]["id"].as_i64().unwrap()
}

fn insert_run(db: &aghub::db::Db, agent_id: i64) -> i64 {
    db.with(|c| {
        c.query_row(
            "INSERT INTO agent_runs (agent_id, message_id, trigger_type, created_at, updated_at)
             VALUES (?1, NULL, 'manual', ?2, ?2) RETURNING id",
            rusqlite::params![agent_id, now_iso()],
            |r| r.get(0),
        )
    })
    .expect("insert run")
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

async fn begin_step(
    router: &axum::Router,
    token: &str,
    run_id: i64,
    step_key: &str,
    step_order: i64,
    has_external_effect: bool,
) -> (StatusCode, Value) {
    call(
        router,
        "POST",
        &format!("/v1/runs/{run_id}/steps/begin"),
        Some(token),
        Some(json!({
            "step_key": step_key,
            "step_order": step_order,
            "idempotency_key": format!("idem-{step_key}"),
            "has_external_effect": has_external_effect,
            "external_check_hint": if has_external_effect { "https://provider.example/payments/pay_123" } else { "" },
        })),
    )
    .await
}

async fn complete_step(
    router: &axum::Router,
    token: &str,
    run_id: i64,
    step_key: &str,
    output_ref: &str,
) -> (StatusCode, Value) {
    call(
        router,
        "POST",
        &format!("/v1/runs/{run_id}/steps/{step_key}/complete"),
        Some(token),
        Some(json!({
            "output_ref": output_ref,
            "output_summary": format!("finished {step_key}"),
        })),
    )
    .await
}

#[tokio::test]
async fn resume_skips_completed_steps_and_guards_uncertain_external_effect() {
    let (router, db) = test_app_with_db();
    let worker = register(&router, "step-worker").await;
    let outsider = register(&router, "step-outsider").await;
    let worker_id = agent_id(&router, &worker).await;
    let run_id = insert_run(&db, worker_id);

    for (key, order, output) in [
        ("fetch_sources", 1, "proof#sources-1"),
        ("build_report", 2, "commit:abc123"),
    ] {
        let (status, v) = begin_step(&router, &worker, run_id, key, order, false).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        assert_eq!(v["action"], "execute");
        assert_eq!(v["step"]["status"], "in_progress");
        let (status, v) = complete_step(&router, &worker, run_id, key, output).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["step"]["status"], "completed");
        assert_eq!(v["step"]["output_ref"], output);
        assert!(v["step"]["completed_at"].is_string());
    }

    let (status, v) = begin_step(&router, &worker, run_id, "send_invoice", 3, true).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    assert_eq!(v["step"]["status"], "in_progress");
    assert_eq!(v["step"]["attempt_count"], 1);
    // The worker now "dies": no complete/fail receipt is written for step 3.
    // Even before another begin marks it uncertain, the resume plan exposes the
    // unfinished external effect as requiring operator verification.
    let (status, crashed_plan) = call(
        &router,
        "GET",
        &format!("/v1/runs/{run_id}/resume-plan"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{crashed_plan}");
    let crashed_checks = crashed_plan["check_before_retry_steps"].as_array().unwrap();
    assert_eq!(crashed_checks.len(), 1);
    assert_eq!(crashed_checks[0]["step_key"], "send_invoice");
    assert_eq!(crashed_checks[0]["status"], "in_progress");

    for (key, output) in [
        ("fetch_sources", "proof#sources-1"),
        ("build_report", "commit:abc123"),
    ] {
        let order = if key == "fetch_sources" { 1 } else { 2 };
        let (status, v) = begin_step(&router, &worker, run_id, key, order, false).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["action"], "skip");
        assert_eq!(v["reason"], "already_completed");
        assert_eq!(v["step"]["output_ref"], output);
        assert_eq!(v["step"]["output_summary"], format!("finished {key}"));
    }

    let (status, v) = begin_step(&router, &worker, run_id, "send_invoice", 3, true).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["action"], "verify_first");
    assert_eq!(v["reason"], "external_effect_uncertain");
    assert_eq!(v["step"]["status"], "uncertain_needs_check");
    assert_eq!(
        v["step"]["attempt_count"], 1,
        "a blocked verification must not count as a retry"
    );
    assert_eq!(
        v["step"]["external_check_hint"],
        "https://provider.example/payments/pay_123"
    );

    let (status, plan) = call(
        &router,
        "GET",
        &format!("/v1/runs/{run_id}/resume-plan"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    let skip = plan["skip_steps"].as_array().unwrap();
    assert_eq!(skip.len(), 2);
    assert_eq!(skip[0]["step_key"], "fetch_sources");
    assert_eq!(skip[0]["output_ref"], "proof#sources-1");
    assert_eq!(skip[1]["step_key"], "build_report");
    let check = plan["check_before_retry_steps"].as_array().unwrap();
    assert_eq!(check.len(), 1);
    assert_eq!(check[0]["step_key"], "send_invoice");
    assert_eq!(plan["next_pending_order"], 3);
    assert_eq!(plan["steps"].as_array().unwrap().len(), 3);

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/steps/send_invoice/resolve-check"),
        Some(&outsider),
        Some(json!({ "resolution": "verified_safe_to_retry" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/steps/send_invoice/resolve-check"),
        Some(&worker),
        Some(json!({ "resolution": "bogus" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/steps/send_invoice/resolve-check"),
        Some(&worker),
        Some(json!({ "resolution": "verified_safe_to_retry", "note": "Provider confirms no invoice was created" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["step"]["status"], "verified_safe_to_retry");

    let (status, v) = begin_step(&router, &worker, run_id, "send_invoice", 3, true).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["action"], "execute");
    assert_eq!(v["step"]["status"], "in_progress");
    assert_eq!(v["step"]["attempt_count"], 2);
}

#[tokio::test]
async fn verified_completed_external_effect_is_never_executed_again() {
    let (router, db) = test_app_with_db();
    let worker = register(&router, "verify-worker").await;
    let worker_id = agent_id(&router, &worker).await;
    let run_id = insert_run(&db, worker_id);

    let (status, _) = begin_step(&router, &worker, run_id, "deploy_release", 1, true).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, v) = begin_step(&router, &worker, run_id, "deploy_release", 1, true).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["action"], "verify_first");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/steps/deploy_release/resolve-check"),
        Some("test-bootstrap-token"),
        Some(json!({
            "resolution": "verified_completed",
            "output_ref": "deploy:prod-451",
            "note": "Deployment already visible in provider audit log"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["step"]["status"], "verified_completed");
    assert_eq!(v["step"]["output_ref"], "deploy:prod-451");

    let (status, v) = begin_step(&router, &worker, run_id, "deploy_release", 1, true).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["action"], "skip");
    assert_eq!(v["step"]["status"], "verified_completed");
    assert_eq!(v["step"]["output_ref"], "deploy:prod-451");
}

#[tokio::test]
async fn ambiguous_external_failure_requires_check_but_definite_failure_can_retry() {
    let (router, db) = test_app_with_db();
    let worker = register(&router, "failure-worker").await;
    let worker_id = agent_id(&router, &worker).await;
    let run_id = insert_run(&db, worker_id);

    let (status, _) = begin_step(&router, &worker, run_id, "charge_card", 1, true).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/steps/charge_card/fail"),
        Some(&worker),
        Some(json!({ "ambiguous": true, "error_detail": "timeout after payment submit" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["step"]["status"], "uncertain_needs_check");

    let (status, v) = begin_step(&router, &worker, run_id, "run_tests", 2, false).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/steps/run_tests/fail"),
        Some(&worker),
        Some(json!({ "ambiguous": true, "error_detail": "local test process crashed" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        v["step"]["status"], "failed",
        "non-external work is deterministic and safe to retry"
    );
    let (status, v) = begin_step(&router, &worker, run_id, "run_tests", 2, false).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["action"], "execute");
    assert_eq!(v["step"]["attempt_count"], 2);
}

#[tokio::test]
async fn cross_workspace_steps_are_not_found_and_input_is_validated() {
    let (router, db) = test_app_with_db();
    seed_cross_workspace_agent(&db, "step-outsider-ws", "outsider-ws-token");
    let worker = register(&router, "isolated-step-worker").await;
    let worker_id = agent_id(&router, &worker).await;
    let run_id = insert_run(&db, worker_id);

    let (status, v) = begin_step(
        &router,
        "outsider-ws-token",
        run_id,
        "fetch_sources",
        1,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/runs/{run_id}/resume-plan"),
        Some("outsider-ws-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{v}");

    let bad_bodies = [
        json!({ "step_key": "", "step_order": 1, "has_external_effect": false }),
        json!({ "step_key": "bad/key", "step_order": 1, "has_external_effect": false }),
        json!({ "step_key": "negative", "step_order": -1, "has_external_effect": false }),
    ];
    for body in bad_bodies {
        let (status, v) = call(
            &router,
            "POST",
            &format!("/v1/runs/{run_id}/steps/begin"),
            Some(&worker),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    }

    let (status, v) = call(
        &router,
        "GET",
        "/v1/run-steps/recent-runs?limit=10",
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v["runs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["id"] == run_id));
}

#[tokio::test]
async fn checkpoint_details_are_owner_admin_only_and_summaries_omit_message_metadata() {
    let (router, db) = test_app_with_db();
    let worker = register(&router, "private-step-worker").await;
    let outsider = register(&router, "private-step-outsider").await;
    let worker_id = agent_id(&router, &worker).await;
    let run_id = insert_run(&db, worker_id);

    let (status, _) = begin_step(&router, &worker, run_id, "fetch_sources", 1, false).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) =
        complete_step(&router, &worker, run_id, "fetch_sources", "secret-output#1").await;
    assert_eq!(status, StatusCode::OK);

    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/runs/{run_id}/resume-plan"),
        Some(&outsider),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");

    let (status, v) = call(
        &router,
        "GET",
        "/v1/run-steps/recent-runs?limit=10",
        Some(&outsider),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["runs"].as_array().unwrap().len(), 0);

    let (status, v) = call(
        &router,
        "GET",
        "/v1/run-steps/recent-runs?limit=10",
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let run = v["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run_id)
        .expect("own run listed");
    assert!(run.get("message_id").is_none());
    assert!(run.get("trigger_type").is_none());
    assert!(run.get("last_error").is_none());

    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/runs/{run_id}/resume-plan"),
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["steps"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn stale_resolution_cannot_approve_a_newer_external_attempt() {
    let (router, db) = test_app_with_db();
    let worker = register(&router, "stale-resolution-worker").await;
    let worker_id = agent_id(&router, &worker).await;
    let run_id = insert_run(&db, worker_id);

    let (status, _) = begin_step(&router, &worker, run_id, "send_invoice", 1, true).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, v) = begin_step(&router, &worker, run_id, "send_invoice", 1, true).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["step"]["status"], "uncertain_needs_check");
    assert_eq!(v["step"]["attempt_count"], 1);

    // A forced retry starts attempt 2. A decision made against attempt 1 must
    // not approve this newer external-effect attempt.
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/steps/begin"),
        Some(&worker),
        Some(json!({
            "step_key": "send_invoice",
            "step_order": 1,
            "has_external_effect": true,
            "force_retry": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["action"], "execute");
    assert_eq!(v["step"]["attempt_count"], 2);

    for body in [
        json!({ "resolution": "verified_safe_to_retry" }),
        json!({ "resolution": "verified_safe_to_retry", "attempt_count": 1 }),
    ] {
        let (status, v) = call(
            &router,
            "POST",
            &format!("/v1/runs/{run_id}/steps/send_invoice/resolve-check"),
            Some(&worker),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
    }

    // Even a correctly attempt-bound decision cannot approve an attempt while
    // it is still merely in_progress: the worker may still be live. It must
    // first become uncertain_needs_check through a blocked resume or an
    // ambiguous failure report.
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/steps/send_invoice/resolve-check"),
        Some(&worker),
        Some(json!({ "resolution": "verified_safe_to_retry", "attempt_count": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/steps/send_invoice/fail"),
        Some(&worker),
        Some(json!({ "ambiguous": true, "error_detail": "timeout in attempt 2" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["step"]["status"], "uncertain_needs_check");
    assert_eq!(v["step"]["attempt_count"], 2);

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/runs/{run_id}/steps/send_invoice/resolve-check"),
        Some(&worker),
        Some(json!({ "resolution": "verified_safe_to_retry", "attempt_count": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["step"]["status"], "verified_safe_to_retry");
}
