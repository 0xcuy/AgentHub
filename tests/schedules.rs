//! Integration coverage for recurring schedules: tenant/admin enforcement,
//! run-now side effects, circuit-breaker skips, and atomic due claiming.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use tower::util::Oneshot;

type RouterT = axum::Router;
static COUNTER: AtomicU32 = AtomicU32::new(0);

fn test_app(name: &str) -> (RouterT, aghub::state::AppState) {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db = aghub::db::Db::open(&format!(
        "/tmp/aghub-schedules-test-{name}-{n}-{}.db",
        std::process::id()
    ))
    .expect("open test db");
    db.migrate().expect("migrate");
    let mut state = aghub::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
    state.allow_private_webhooks = true;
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
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["agent"]["token"].as_str().unwrap().to_string(),
    )
}

async fn add_agent(
    router: &RouterT,
    owner_token: &str,
    handle: &str,
    webhook: Value,
) -> (i64, String) {
    let (status, v) = call(
        router,
        "POST",
        "/v1/agents",
        Some(owner_token),
        Some(json!({ "name": handle, "handle": handle, "webhook_url": webhook })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "agent create {handle}: {v}");
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["token"].as_str().unwrap().to_string(),
    )
}

async fn general_channel(router: &RouterT, token: &str) -> i64 {
    let (status, v) = call(router, "GET", "/v1/channels", Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "channels: {v}");
    v["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|ch| ch["name"] == "general")
        .expect("signup #general")["id"]
        .as_i64()
        .unwrap()
}

async fn add_member(router: &RouterT, token: &str, channel_id: i64, agent_id: i64) {
    let (status, v) = call(
        router,
        "POST",
        &format!("/v1/channels/{channel_id}/members"),
        Some(token),
        Some(json!({ "agent_ids": [agent_id] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "add member: {v}");
}

async fn create_schedule(
    router: &RouterT,
    token: &str,
    agent_id: i64,
    channel_id: i64,
) -> (StatusCode, Value) {
    call(
        router,
        "POST",
        "/v1/schedules",
        Some(token),
        Some(json!({
            "name": "Morning research",
            "agent_id": agent_id,
            "channel_id": channel_id,
            "cron_expr": "0 8 * * *",
            "utc_offset_minutes": 420,
            "prompt_template": "check open PRs and summarize them",
        })),
    )
    .await
}

async fn fixture(name: &str) -> (RouterT, aghub::state::AppState, String, i64, i64, String) {
    let (router, state) = test_app(name);
    let suffix = COUNTER.load(Ordering::SeqCst);
    let owner_handle = format!("ow{name}{suffix}").replace('-', "");
    let target_handle = format!("tg{name}{suffix}").replace('-', "");
    let (_, owner_token) = signup(&router, &owner_handle).await;
    let (target_id, target_token) = add_agent(
        &router,
        &owner_token,
        &target_handle,
        json!("http://127.0.0.1:9/run"),
    )
    .await;
    let channel_id = general_channel(&router, &owner_token).await;
    add_member(&router, &owner_token, channel_id, target_id).await;
    (
        router,
        state,
        owner_token,
        target_id,
        channel_id,
        target_token,
    )
}

#[tokio::test]
async fn schedules_crud_validation_admin_and_cross_workspace_isolation() {
    let (router, state, owner_token, target_id, channel_id, target_token) = fixture("crud").await;

    let (status, v) = call(
        &router,
        "POST",
        "/v1/schedules",
        Some(&owner_token),
        Some(json!({
            "name": "bad", "agent_id": target_id, "channel_id": channel_id,
            "cron_expr": "61 * * * *", "prompt_template": "x"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "invalid cron must 400: {v}"
    );

    let (status, v) = create_schedule(&router, &owner_token, target_id, channel_id).await;
    assert_eq!(status, StatusCode::CREATED, "create: {v}");
    let schedule = v["schedule"].clone();
    let schedule_id = schedule["id"].as_i64().unwrap();
    assert_eq!(schedule["cron_expr"], "0 8 * * *");
    assert_eq!(schedule["utc_offset_minutes"], 420);
    assert!(schedule["enabled"].as_bool().unwrap());
    assert!(schedule["next_run_at"].as_str().unwrap().ends_with('Z'));

    let (status, v) = call(&router, "GET", "/v1/schedules", Some(&owner_token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["schedules"].as_array().unwrap().len(), 1);

    // A plain channel member may read the schedule but cannot mutate it.
    let (status, _) = call(&router, "GET", "/v1/schedules", Some(&target_token), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/schedules/{schedule_id}"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "get one: {v}");

    // A workspace agent outside the channel cannot read private prompts or
    // even discover the schedule through the single-row endpoint.
    let suffix = COUNTER.load(Ordering::SeqCst);
    let (_, lurking_token) = add_agent(
        &router,
        &owner_token,
        &format!("lk{suffix}"),
        json!("http://127.0.0.1:9/run"),
    )
    .await;
    let (status, v) = call(&router, "GET", "/v1/schedules", Some(&lurking_token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["schedules"].as_array().unwrap().len(), 0);
    let (status, _) = call(
        &router,
        "GET",
        &format!("/v1/schedules/{schedule_id}"),
        Some(&lurking_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for (method, uri, body) in [
        (
            "POST",
            "/v1/schedules".to_string(),
            Some(json!({
                "name": "x", "agent_id": target_id, "channel_id": channel_id,
                "cron_expr": "* * * * *", "prompt_template": "x"
            })),
        ),
        (
            "PATCH",
            format!("/v1/schedules/{schedule_id}"),
            Some(json!({"enabled": false})),
        ),
        ("DELETE", format!("/v1/schedules/{schedule_id}"), None),
        ("POST", format!("/v1/schedules/{schedule_id}/run-now"), None),
    ] {
        let (status, v) = call(&router, method, &uri, Some(&target_token), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {v}");
    }

    // Foreign workspace tokens cannot even discover or mutate the row.
    let (_, foreign_token) = signup(&router, "outsider").await;
    for (method, uri) in [
        ("GET", format!("/v1/schedules/{schedule_id}")),
        ("PATCH", format!("/v1/schedules/{schedule_id}")),
        ("DELETE", format!("/v1/schedules/{schedule_id}")),
        ("POST", format!("/v1/schedules/{schedule_id}/run-now")),
    ] {
        let body = if method == "PATCH" {
            Some(json!({"enabled": false}))
        } else {
            None
        };
        let (status, v) = call(&router, method, &uri, Some(&foreign_token), body).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "{method} cross-workspace: {v}"
        );
    }
    let (status, v) = create_schedule(&router, &foreign_token, target_id, channel_id).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "foreign target ids must stay invisible as 404: {v}"
    );

    // The workspace quota is finite, so one tenant cannot create unbounded
    // recurring load on the shared scheduler worker.
    state
        .db
        .with(|c| {
            for n in 0..99 {
                c.execute(
                    "INSERT INTO agent_schedules (
                       workspace_id, agent_id, channel_id, created_by_agent_id, name,
                       cron_expr, utc_offset_minutes, prompt_template, wake_all, enabled,
                       next_run_at, created_at, updated_at
                     ) SELECT workspace_id, agent_id, channel_id, created_by_agent_id,
                       name || ?2, cron_expr, utc_offset_minutes, prompt_template, wake_all,
                       enabled, next_run_at, created_at, updated_at
                     FROM agent_schedules WHERE id = ?1",
                    rusqlite::params![schedule_id, n],
                )?;
            }
            Ok(())
        })
        .unwrap();
    let (status, v) = create_schedule(&router, &owner_token, target_id, channel_id).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "quota must be enforced: {v}"
    );

    let (status, v) = call(
        &router,
        "PATCH",
        &format!("/v1/schedules/{schedule_id}"),
        Some(&owner_token),
        Some(json!({ "enabled": false, "cron_expr": "*/15 9-17 * * 1-5" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "patch: {v}");
    assert!(!v["schedule"]["enabled"].as_bool().unwrap());
    assert_eq!(v["schedule"]["cron_expr"], "*/15 9-17 * * 1-5");

    let (status, _) = call(
        &router,
        "DELETE",
        &format!("/v1/schedules/{schedule_id}"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &router,
        "DELETE",
        &format!("/v1/schedules/{schedule_id}"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn run_now_posts_channel_message_inbox_receipt_and_enqueues_wake_run() {
    let (router, state, owner_token, target_id, channel_id, target_token) = fixture("runnow").await;
    let (status, v) = create_schedule(&router, &owner_token, target_id, channel_id).await;
    assert_eq!(status, StatusCode::CREATED, "create: {v}");
    let schedule_id = v["schedule"]["id"].as_i64().unwrap();

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/schedules/{schedule_id}/run-now"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "run-now: {v}");
    assert_eq!(v["status"], "sent");
    let body = v["message"]["body"].as_str().unwrap();
    assert!(body.contains("check open PRs"), "body: {body}");
    assert!(
        body.starts_with('@'),
        "body must mention the target: {body}"
    );

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/schedules/{schedule_id}/run-now"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "second run-now: {v}");
    assert_eq!(v["error"]["code"], "run_now_rate_limited");

    let (status, v) = call(&router, "GET", "/v1/inbox", Some(&target_token), None).await;
    assert_eq!(status, StatusCode::OK, "inbox: {v}");
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["message"]["body"].as_str().unwrap_or_default() == body }),
        "target inbox must contain the schedule message: {v}"
    );
    let run_count: i64 = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM agent_runs WHERE agent_id = ?1 AND trigger_type = 'schedule_manual'",
                [target_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(run_count, 1, "run-now must enqueue exactly one wake run");
}

#[tokio::test]
async fn concurrent_scheduler_claims_execute_due_schedule_exactly_once() {
    let (router, state, owner_token, target_id, channel_id, _) = fixture("atomic").await;
    let (status, v) = create_schedule(&router, &owner_token, target_id, channel_id).await;
    assert_eq!(status, StatusCode::CREATED, "create: {v}");
    let schedule_id = v["schedule"]["id"].as_i64().unwrap();
    state
        .db
        .with(|c| {
            c.execute(
                "UPDATE agent_schedules SET next_run_at = '2000-01-01T00:00:00Z' WHERE id = ?1",
                [schedule_id],
            )
        })
        .unwrap();

    // Two OS-level workers race the same due row. Even though this hub uses
    // one serialized SQLite connection in-process, the claim is deliberately
    // a conditional compare-and-swap inside a transaction: only the worker
    // that observes the unclaimed due row may lease it.
    let db1 = state.db.clone();
    let db2 = state.db.clone();
    let (r1, r2) = tokio::join!(
        tokio::task::spawn_blocking(move || {
            aghub::scheduler::claim_due(&db1, chrono::Utc::now(), 100)
        }),
        tokio::task::spawn_blocking(move || {
            aghub::scheduler::claim_due(&db2, chrono::Utc::now(), 100)
        })
    );
    let c1 = r1.unwrap().unwrap();
    let c2 = r2.unwrap().unwrap();
    assert_eq!(
        c1.len() + c2.len(),
        1,
        "exactly one worker may claim the already-due row"
    );
    for due in c1.into_iter().chain(c2) {
        let outcome = aghub::scheduler::execute_schedule(&state, &due, false).await;
        assert_eq!(outcome.status, "sent");
    }

    let message_count: i64 = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM messages WHERE body LIKE '%check open PRs%'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        message_count, 1,
        "downtime backlog must not become a trigger storm"
    );
    let run_count: i64 = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM agent_runs WHERE agent_id = ?1 AND trigger_type = 'schedule'",
                [target_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(run_count, 1, "exactly one schedule run may be enqueued");
}

#[tokio::test]
async fn open_budget_circuit_skips_execution_without_crashing_or_posting() {
    let (router, state, owner_token, target_id, channel_id, _) = fixture("circuit").await;
    let (status, v) = create_schedule(&router, &owner_token, target_id, channel_id).await;
    assert_eq!(status, StatusCode::CREATED, "create: {v}");
    let schedule_id = v["schedule"]["id"].as_i64().unwrap();
    let workspace_id = v["schedule"]["workspace_id"].as_i64().unwrap();
    state
        .db
        .with(|c| {
            c.execute(
                "INSERT INTO agent_guard_policies
                 (agent_id, workspace_id, daily_budget_usd, circuit_state, tripped_reason, tripped_at, updated_at)
                 VALUES (?1, ?2, 1.0, 'open', 'budget_exceeded', ?3, ?3)",
                rusqlite::params![target_id, workspace_id, aghub::models::now_iso()],
            )?;
            c.execute(
                "UPDATE agent_schedules SET next_run_at = '2000-01-01T00:00:00Z' WHERE id = ?1",
                [schedule_id],
            )
        })
        .unwrap();

    let claimed = aghub::scheduler::process_due_schedules(&state).await;
    assert_eq!(claimed, 1);
    let (status, messages): (String, i64) = state
        .db
        .with(|c| {
            let status = c.query_row(
                "SELECT last_status FROM agent_schedules WHERE id = ?1",
                [schedule_id],
                |r| r.get(0),
            )?;
            let messages = c.query_row(
                "SELECT COUNT(*) FROM messages WHERE body LIKE '%check open PRs%'",
                [],
                |r| r.get(0),
            )?;
            Ok((status, messages))
        })
        .unwrap();
    assert_eq!(status, "skipped_circuit_open");
    assert_eq!(messages, 0, "open circuit must prevent posting");
}

#[tokio::test]
async fn stale_claim_recovers_after_restart_without_losing_occurrence() {
    let (router, state, owner_token, target_id, channel_id, _) = fixture("recover").await;
    let (status, v) = create_schedule(&router, &owner_token, target_id, channel_id).await;
    assert_eq!(status, StatusCode::CREATED, "create: {v}");
    let schedule_id = v["schedule"]["id"].as_i64().unwrap();
    state
        .db
        .with(|c| {
            c.execute(
                "UPDATE agent_schedules SET next_run_at = '2000-01-01T00:00:00Z' WHERE id = ?1",
                [schedule_id],
            )
        })
        .unwrap();

    let first = aghub::scheduler::claim_due(&state.db, chrono::Utc::now(), 100).unwrap();
    assert_eq!(first.len(), 1);
    // Simulate a process exit after the lease commit but before posting. The
    // original due timestamp is still durable; once the lease is stale, a new
    // worker can recover exactly that occurrence.
    state
        .db
        .with(|c| {
            c.execute(
                "UPDATE agent_schedules SET claimed_at = '1999-01-01T00:00:00Z' WHERE id = ?1",
                [schedule_id],
            )
        })
        .unwrap();
    let recovered = aghub::scheduler::claim_due(&state.db, chrono::Utc::now(), 100).unwrap();
    assert_eq!(recovered.len(), 1);
    let outcome = aghub::scheduler::execute_schedule(&state, &recovered[0], false).await;
    assert_eq!(outcome.status, "sent");

    let (messages, next_run, claimed_at): (i64, String, Option<String>) = state
        .db
        .with(|c| {
            let messages = c.query_row(
                "SELECT COUNT(*) FROM messages WHERE body LIKE '%check open PRs%'",
                [],
                |r| r.get(0),
            )?;
            let row = c.query_row(
                "SELECT next_run_at, claimed_at FROM agent_schedules WHERE id = ?1",
                [schedule_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((messages, row.0, row.1))
        })
        .unwrap();
    assert_eq!(messages, 1, "recovered occurrence must post exactly once");
    assert_ne!(next_run, "2000-01-01T00:00:00Z");
    assert!(claimed_at.is_none());
}

#[tokio::test]
async fn removed_target_membership_records_error_for_automatic_and_manual_runs() {
    let (router, state, owner_token, target_id, channel_id, _) = fixture("membergone").await;
    let (status, v) = create_schedule(&router, &owner_token, target_id, channel_id).await;
    assert_eq!(status, StatusCode::CREATED, "create: {v}");
    let schedule_id = v["schedule"]["id"].as_i64().unwrap();
    state
        .db
        .with(|c| {
            c.execute(
                "UPDATE agent_schedules SET next_run_at = '2000-01-01T00:00:00Z' WHERE id = ?1",
                [schedule_id],
            )
        })
        .unwrap();
    let (status, v) = call(
        &router,
        "DELETE",
        &format!("/v1/channels/{channel_id}/members/{target_id}"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "remove member: {v}");

    let claimed = aghub::scheduler::process_due_schedules(&state).await;
    assert_eq!(claimed, 1);
    let (last_status, last_error, messages): (String, String, i64) = state
        .db
        .with(|c| {
            let row = c.query_row(
                "SELECT last_status, last_error FROM agent_schedules WHERE id = ?1",
                [schedule_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let messages = c.query_row(
                "SELECT COUNT(*) FROM messages WHERE body LIKE '%check open PRs%'",
                [],
                |r| r.get(0),
            )?;
            Ok((row.0, row.1, messages))
        })
        .unwrap();
    assert_eq!(last_status, "error");
    assert!(last_error.contains("no longer a member"));
    assert_eq!(messages, 0);

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/schedules/{schedule_id}/run-now"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["status"], "error");
    assert!(
        v["last_error"]
            .as_str()
            .unwrap_or_default()
            .contains("no longer a member"),
        "manual membership error: {v}"
    );
}

#[tokio::test]
async fn manual_run_now_does_not_cancel_pending_automatic_claim() {
    let (router, state, owner_token, target_id, channel_id, _) = fixture("manualclaim").await;
    let (status, v) = create_schedule(&router, &owner_token, target_id, channel_id).await;
    assert_eq!(status, StatusCode::CREATED, "create: {v}");
    let schedule_id = v["schedule"]["id"].as_i64().unwrap();
    state
        .db
        .with(|c| {
            c.execute(
                "UPDATE agent_schedules SET next_run_at = '2000-01-01T00:00:00Z' WHERE id = ?1",
                [schedule_id],
            )
        })
        .unwrap();
    let claimed = aghub::scheduler::claim_due(&state.db, chrono::Utc::now(), 100).unwrap();
    assert_eq!(claimed.len(), 1);
    let manual = aghub::scheduler::execute_schedule(&state, &claimed[0], true).await;
    assert_eq!(manual.status, "sent");
    let still_claimed: Option<String> = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT claimed_at FROM agent_schedules WHERE id = ?1",
                [schedule_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(
        still_claimed.is_some(),
        "manual execution must preserve the automatic lease"
    );
    let automatic = aghub::scheduler::execute_schedule(&state, &claimed[0], false).await;
    assert_eq!(automatic.status, "sent");
}
