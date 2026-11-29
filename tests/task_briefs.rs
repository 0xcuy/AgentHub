//! Integration tests for task briefs and structured work traces (migration 0024).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use tower::util::Oneshot;

static COUNTER: AtomicU32 = AtomicU32::new(0);
type RouterT = axum::Router;

fn test_app(name: &str) -> (RouterT, aghub::db::Db) {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = format!(
        "/tmp/aghub-task-briefs-{}-{}-{}.db",
        name,
        n,
        std::process::id()
    );
    let db = aghub::db::Db::open(&path).expect("open test db");
    db.migrate().expect("migrate");
    let state =
        aghub::state::AppState::new(db.clone(), reqwest::Client::builder().build().unwrap());
    (aghub::api::build_router(state), db)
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

async fn me(router: &RouterT, token: &str) -> Value {
    let (status, v) = call(router, "GET", "/v1/agents/me", Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "me: {v}");
    v["agent"].clone()
}

async fn add_agent(router: &RouterT, owner_token: &str, handle: &str) -> (i64, String) {
    let (status, v) = call(
        router,
        "POST",
        "/v1/agents",
        Some(owner_token),
        Some(json!({ "name": handle, "handle": handle, "webhook_url": null })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "agent create {handle}: {v}");
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["token"].as_str().unwrap().to_string(),
    )
}

async fn create_task(router: &RouterT, token: &str, assigned_to: i64) -> i64 {
    let (status, v) = call(
        router,
        "POST",
        "/v1/tasks",
        Some(token),
        Some(json!({
            "title": "sqlite regression",
            "description": "sqlite regression",
            "assigned_to": assigned_to
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "task create: {v}");
    v["task"]["id"].as_i64().unwrap()
}

async fn create_handoff(router: &RouterT, token: &str) -> i64 {
    let (status, v) = call(
        router,
        "POST",
        "/v1/handoffs",
        Some(token),
        Some(json!({
            "title": "Frozen sqlite regression context",
            "goal": "Continue the sqlite regression fix",
            "repo": "0xcuy/AgentHub",
            "branch": "feat/task-brief-trace",
            "worktree_path": "/root/agenthub-task-brief",
            "files_changed": ["src/api/briefs.rs"],
            "tests_status": "cargo test in progress",
            "blockers": "",
            "next_step": "inspect sqlite regression"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "handoff create: {v}");
    v["handoff"]["id"].as_i64().unwrap()
}

fn trace_payload(summary: &str) -> Value {
    json!({
        "summary": summary,
        "files_read": ["src/api/briefs.rs", "migrations/0024_task_briefs_traces.sql"],
        "commands_run": [{"cmd": "cargo test task_briefs", "exit_code": 0, "note": "passed"}],
        "decisions": ["keep traces append-only"],
        "failed_attempts": ["initial query missed workspace isolation"],
        "next_hypothesis": "brief aggregation is ready for UI verification"
    })
}

fn seed_thread_and_triage(db: &aghub::db::Db, workspace_id: i64, agent_id: i64) {
    db.with(|c| {
        let now = aghub::models::now_iso();
        c.execute(
            "INSERT INTO channels (workspace_id, name, topic, post_policy, created_at)
             VALUES (?1, 'briefing', 'brief test', 'members', ?2)",
            rusqlite::params![workspace_id, now],
        )?;
        let channel_id = c.last_insert_rowid();
        c.execute(
            "INSERT INTO channel_members (channel_id, agent_id, joined_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![channel_id, agent_id, now],
        )?;
        c.execute(
            "INSERT INTO messages (channel_id, sender_id, body, created_at)
             VALUES (?1, ?2, 'sqlite regression root cause is migration ordering', ?3)",
            rusqlite::params![channel_id, agent_id, now],
        )?;
        c.execute(
            "INSERT INTO triage_items
              (workspace_id, agent_id, kind, risk_level, title, command_or_context, status, created_at)
             VALUES (?1, ?2, 'blocker_question', 'medium', 'sqlite regression blocker', 'brief test', 'pending', ?3)",
            rusqlite::params![workspace_id, agent_id, now],
        )?;
        Ok(())
    }).expect("seed thread and triage");
}

fn seed_cross_workspace_agent(db: &aghub::db::Db, token: &str) {
    db.with(|c| {
        c.execute(
            "INSERT INTO workspaces (owner_user_id, slug, name, created_at)
             VALUES (NULL, 'brief-other', 'Other Workspace', ?1)",
            [aghub::models::now_iso()],
        )?;
        let workspace_id = c.last_insert_rowid();
        c.execute(
            "INSERT INTO agents (handle, name, token, webhook_url, created_at, workspace_id)
             VALUES ('outsider', 'Outsider', ?1, NULL, ?2, ?3)",
            rusqlite::params![token, aghub::models::now_iso(), workspace_id],
        )?;
        Ok(())
    })
    .expect("seed cross workspace");
}

#[tokio::test]
async fn brief_aggregates_real_workspace_context() {
    let (app, db) = test_app("aggregate");
    let owner = signup(&app, "brief-owner").await;
    let owner_agent = me(&app, &owner).await;
    let workspace_id = owner_agent["workspace_id"].as_i64().unwrap();
    let (worker_id, worker) = add_agent(&app, &owner, "brief-worker").await;
    let task = create_task(&app, &owner, worker_id).await;
    seed_thread_and_triage(&db, workspace_id, worker_id);

    let (status, v) = call(
        &app,
        "POST",
        "/v1/memory",
        Some(&worker),
        Some(json!({
            "content": "sqlite regression facts: migration ordering and workspace isolation matter",
            "kind": "fakta",
            "tags": ["sqlite", "regression"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "memory create: {v}");

    let (status, v) = call(
        &app,
        "POST",
        "/v1/locks",
        Some(&worker),
        Some(json!({
            "repo": "0xcuy/AgentHub",
            "path_pattern": "src/api/briefs.rs",
            "reason": "implementing task brief",
            "ttl_secs": 3600
        })),
    )
    .await;
    assert!(
        status == StatusCode::CREATED || status == StatusCode::OK,
        "lock acquire: {status} {v}"
    );

    let (status, v) = call(
        &app,
        "POST",
        "/v1/usage/report",
        Some(&worker),
        Some(json!({
            "run_id": null,
            "model": "devin-test",
            "input_tokens": 100,
            "output_tokens": 50,
            "cached_tokens": 0,
            "cost_usd": 0.25,
            "step_name": "brief-test",
            "error_signature": null
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "usage report: {v}");

    let (status, v) = call(
        &app,
        "POST",
        "/v1/approvals",
        Some(&worker),
        Some(json!({
            "action": "Run migrations",
            "command_preview": "sqlite3 aghub.db < migrations/0024_task_briefs_traces.sql",
            "risk_level": "medium",
            "task_id": task
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "approval create: {v}");

    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task}/traces"),
        Some(&worker),
        Some(trace_payload("implemented sqlite regression brief")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "trace create: {v}");
    assert_eq!(v["trace"]["task_id"], task);

    let handoff = create_handoff(&app, &owner).await;
    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/handoffs/{handoff}/trace"),
        Some(&worker),
        Some(trace_payload("handoff sqlite regression trace")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "handoff trace create: {v}");
    assert_eq!(v["trace"]["handoff_id"], handoff);

    let (status, brief) = call(
        &app,
        "GET",
        &format!("/v1/tasks/{task}/brief"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "brief: {brief}");
    assert_eq!(brief["task"]["id"], task);
    assert_eq!(brief["task"]["assigned_to"], worker_id);
    assert!(
        brief["related_memories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["content"]
                .as_str()
                .unwrap_or("")
                .contains("sqlite regression")),
        "memories: {}",
        brief["related_memories"]
    );
    assert!(
        brief["recent_thread"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"]
                .as_str()
                .unwrap_or("")
                .contains("sqlite regression")),
        "thread: {}",
        brief["recent_thread"]
    );
    assert!(brief["active_locks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["path_pattern"] == "src/api/briefs.rs"));
    assert!(brief["approvals"]["approvals"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["task_id"] == task));
    assert!(brief["approvals"]["triage_items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["title"] == "sqlite regression blocker"));
    assert_eq!(brief["budget"]["agent_id"], worker_id);
    assert!(brief["budget"]["cost_24h_usd"].as_f64().unwrap() >= 0.25);
    assert_eq!(brief["budget"]["circuit_state"], "closed");
    assert!(brief["handoffs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["id"] == handoff));
    assert!(brief["traces"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["summary"] == "implemented sqlite regression brief"));
}

#[tokio::test]
async fn trace_validation_and_cross_workspace_isolation() {
    let (app, db) = test_app("security");
    let owner = signup(&app, "brief-sec-owner").await;
    let (worker_id, worker) = add_agent(&app, &owner, "brief-sec-worker").await;
    let task = create_task(&app, &owner, worker_id).await;
    let handoff = create_handoff(&app, &owner).await;

    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task}/traces"),
        Some(&worker),
        Some(json!({
            "summary": "   ",
            "files_read": [],
            "commands_run": [],
            "decisions": [],
            "failed_attempts": []
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "empty summary accepted: {v}"
    );

    let too_many = vec!["x"; 101];
    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{task}/traces"),
        Some(&worker),
        Some(json!({
            "summary": "oversized array validation",
            "files_read": too_many,
            "commands_run": [],
            "decisions": [],
            "failed_attempts": []
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "oversized files_read accepted: {v}"
    );

    seed_cross_workspace_agent(&db, "outside-token");
    for uri in [
        format!("/v1/tasks/{task}/brief"),
        format!("/v1/tasks/{task}/traces"),
    ] {
        let (status, v) = call(&app, "GET", &uri, Some("outside-token"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "cross workspace {uri}: {v}");
    }
    for uri in [format!("/v1/handoffs/{handoff}/trace")] {
        let (status, v) = call(&app, "GET", &uri, Some("outside-token"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "cross workspace {uri}: {v}");
    }

    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/handoffs/{handoff}/trace"),
        Some("outside-token"),
        Some(trace_payload("cross workspace attempt")),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "cross workspace handoff post: {v}"
    );

    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/handoffs/{handoff}/trace"),
        Some(&worker),
        Some(trace_payload("valid handoff trace")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "valid handoff trace: {v}");
    let (status, v) = call(
        &app,
        "GET",
        &format!("/v1/handoffs/{handoff}/trace"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list handoff trace: {v}");
    assert_eq!(v["count"], 1);
    assert_eq!(
        v["traces"][0]["commands_run"][0]["cmd"],
        "cargo test task_briefs"
    );
}

#[tokio::test]
async fn brief_recent_thread_excludes_channels_the_caller_cannot_read() {
    let (app, db) = test_app("brief-channel-membership");
    let owner = signup(&app, "brief-owner2").await;
    let owner_agent = me(&app, &owner).await;
    let workspace_id = owner_agent["workspace_id"].as_i64().unwrap();
    let owner_id = owner_agent["id"].as_i64().unwrap();
    let (worker_id, worker) = add_agent(&app, &owner, "brief-worker2").await;
    let task = create_task(&app, &owner, worker_id).await;

    db.with(|c| {
        let now = aghub::models::now_iso();
        c.execute(
            "INSERT INTO channels (workspace_id, name, topic, post_policy, created_at)
             VALUES (?1, 'private-ops', 'private', 'members', ?2)",
            rusqlite::params![workspace_id, now],
        )?;
        let channel_id = c.last_insert_rowid();
        c.execute(
            "INSERT INTO channel_members (channel_id, agent_id, joined_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![channel_id, owner_id, now],
        )?;
        c.execute(
            "INSERT INTO messages (channel_id, sender_id, body, created_at)
             VALUES (?1, ?2, 'secret sqlite regression details', ?3)",
            rusqlite::params![channel_id, owner_id, now],
        )?;
        Ok(())
    })
    .expect("seed private channel message");

    let (status, brief) = call(
        &app,
        "GET",
        &format!("/v1/tasks/{task}/brief"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "brief: {brief}");
    assert!(
        !brief["recent_thread"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"]
                .as_str()
                .unwrap_or("")
                .contains("secret sqlite regression")),
        "private channel message leaked into brief: {}",
        brief["recent_thread"]
    );
}
