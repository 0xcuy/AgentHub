//! Integration tests for the Wake Gateway: `GET /v1/stream` — auth, the
//! `?events=` filter, long-poll delivery of task/approval events, and SSE
//! delivery over a real connection.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tower::util::Oneshot;
type RouterT = axum::Router;

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn test_app(name: &str) -> RouterT {
    test_app_with_state(name).0
}

/// Router plus its AppState, for tests that need the SSE ticket store.
fn test_app_with_state(name: &str) -> (RouterT, aghub::state::AppState) {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db = aghub::db::Db::open(&format!(
        "/tmp/aghub-stream-{}-{}-{}.db",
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
    router: RouterT,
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
    let res = Oneshot::new(router, req).await.unwrap();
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
        router.clone(),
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

async fn add_agent(router: &RouterT, owner_token: &str, handle: &str) -> (i64, String) {
    let (status, v) = call(
        router.clone(),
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

async fn create_task(router: &RouterT, token: &str, title: &str) -> i64 {
    let (status, v) = call(
        router.clone(),
        "POST",
        "/v1/tasks",
        Some(token),
        Some(json!({ "title": title })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "task create: {v}");
    v["task"]["id"].as_i64().unwrap()
}

/// Start a long-poll in the background, then trigger actions and collect
/// what the poll returns.
async fn poll_collect(
    router: RouterT,
    token: String,
    query: &str,
) -> tokio::task::JoinHandle<(StatusCode, Value)> {
    let uri = format!("/v1/stream?mode=poll&{query}");
    let handle = tokio::spawn(async move { call(router, "GET", &uri, Some(&token), None).await });
    // Give the handler a moment to subscribe before publishing.
    tokio::time::sleep(Duration::from_millis(300)).await;
    handle
}

#[tokio::test]
async fn stream_requires_auth() {
    let app = test_app("auth");
    for uri in [
        "/v1/stream",
        "/v1/stream?mode=poll&wait=1",
        "/v1/stream?events=task",
    ] {
        let (status, _) = call(app.clone(), "GET", uri, None, None).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{uri} must require a token"
        );
    }
}

/// A bearer token in the query string is no longer accepted on the SSE
/// routes: long-lived credentials must not sit in URLs (logs, history,
/// Referer). Header-less clients use the short-lived ticket instead.
#[tokio::test]
async fn stream_rejects_bearer_token_in_query_string() {
    let app = test_app("noQueryToken");
    let (_, token) = signup(&app, "st-noq").await;
    for uri in [
        format!("/v1/stream?mode=poll&wait=1&token={token}"),
        format!("/v1/inbox/stream?token={token}"),
    ] {
        let (status, v) = call(app.clone(), "GET", &uri, None, None).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "?token= must be rejected on {uri}: {v}"
        );
    }
}

/// POST /v1/stream/ticket exchanges a bearer token for a one-use,
/// short-lived ticket that opens the SSE stream; the ticket dies on
/// first use, on garbage, and after its TTL.
#[tokio::test]
async fn sse_ticket_mints_redeems_and_expires() {
    let (app, state) = test_app_with_state("sseTicket");
    let (_, token) = signup(&app, "st-ticket").await;

    // Minting requires the bearer token.
    let (status, _) = call(app.clone(), "POST", "/v1/stream/ticket", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Mint and open the poll stream with ?ticket=.
    let (status, v) = call(app.clone(), "POST", "/v1/stream/ticket", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let ticket = v["ticket"]
        .as_str()
        .expect("ticket in response")
        .to_string();
    assert_eq!(v["expires_in"].as_u64(), Some(60));
    let (status, v) = call(
        app.clone(),
        "GET",
        &format!("/v1/stream?mode=poll&wait=1&ticket={ticket}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "ticket must open the stream: {v}");

    // Single use: the same ticket never works twice.
    let (status, _) = call(
        app.clone(),
        "GET",
        &format!("/v1/stream?mode=poll&wait=1&ticket={ticket}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "ticket must be one-use");

    // Garbage tickets are rejected.
    let (status, _) = call(
        app.clone(),
        "GET",
        "/v1/stream?mode=poll&wait=1&ticket=deadbeef",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A ticket past its TTL is rejected even if never used.
    let short = state
        .sse_tickets
        .issue_with_custom_ttl(1, std::time::Duration::from_millis(50));
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let (status, _) = call(
        app.clone(),
        "GET",
        &format!("/v1/stream?mode=poll&wait=1&ticket={short}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "expired ticket must fail");
}

/// The inbox SSE route accepts the same ticket flow. Only the handshake
/// is asserted — the SSE body is an unbounded stream and must not be
/// collected to completion.
#[tokio::test]
async fn inbox_stream_accepts_ticket() {
    let app = test_app("sseInboxTicket");
    let (_, token) = signup(&app, "st-iticket").await;
    let (status, v) = call(app.clone(), "POST", "/v1/stream/ticket", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let ticket = v["ticket"].as_str().unwrap();
    let req = Request::builder()
        .uri(format!("/v1/inbox/stream?ticket={ticket}"))
        .body(Body::empty())
        .unwrap();
    let res = Oneshot::new(app, req).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "ticket must open the inbox stream"
    );
    assert_eq!(
        res.headers().get("content-type").unwrap(),
        "text/event-stream"
    );
    drop(res); // closes the stream
}

#[tokio::test]
async fn stream_rejects_unknown_types_with_clear_message() {
    let app = test_app("types400");
    let (_, token) = signup(&app, "st-400").await;
    for uri in [
        "/v1/stream?events=bogus",
        "/v1/stream?mode=poll&wait=1&events=task,wat",
    ] {
        let (status, v) = call(app.clone(), "GET", uri, Some(&token), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {v}");
        let msg = v["error"]["message"].as_str().unwrap();
        assert!(msg.contains("unknown event type"), "message: {msg}");
        assert!(msg.contains("approval"), "lists valid types: {msg}");
    }
    // A valid filter is accepted (poll with nothing to wait for times out
    // fast with an empty array).
    let (status, v) = call(
        app.clone(),
        "GET",
        "/v1/stream?mode=poll&wait=1&events=task",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["events"].as_array().map(Vec::len).unwrap_or(0), 0);
}

#[tokio::test]
async fn poll_returns_task_and_approval_events() {
    let app = test_app("taskflow");
    let (_, owner) = signup(&app, "st-owner").await;

    // Task created → task/created event with a unique id.
    let poll = poll_collect(app.clone(), owner.clone(), "wait_secs=5").await;
    let task_id = create_task(&app, &owner, "wake gateway test").await;
    let (status, v) = poll.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{v}");
    let events = v["events"].as_array().cloned().unwrap_or_default();
    let ev = events
        .iter()
        .find(|e| e["type"] == "task")
        .expect("task event in poll result");
    assert_eq!(ev["action"], "created");
    assert_eq!(ev["task"]["id"], task_id);
    assert!(ev["id"].as_u64().is_some(), "event carries an id: {ev}");
    let cursor1 = v["next_cursor"].as_u64().unwrap();

    // Claim → task/claimed.
    let q = format!("wait_secs=5&since={cursor1}");
    let poll = poll_collect(app.clone(), owner.clone(), &q).await;
    let (status, _) = call(
        app.clone(),
        "POST",
        &format!("/v1/tasks/{task_id}/claim"),
        Some(&owner),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, v) = poll.await.unwrap();
    let ev = v["events"].as_array().cloned().unwrap_or_default();
    assert!(
        ev.iter()
            .any(|e| e["type"] == "task" && e["action"] == "claimed"),
        "claimed event: {v}"
    );
    let cursor2 = v["next_cursor"].as_u64().unwrap();

    // Complete → task/completed.
    let q = format!("wait_secs=5&since={cursor2}");
    let poll = poll_collect(app.clone(), owner.clone(), &q).await;
    let (status, _) = call(
        app.clone(),
        "POST",
        &format!("/v1/tasks/{task_id}/complete"),
        Some(&owner),
        Some(json!({ "proof_summary": "done" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, v) = poll.await.unwrap();
    let ev = v["events"].as_array().cloned().unwrap_or_default();
    assert!(
        ev.iter()
            .any(|e| e["type"] == "task" && e["action"] == "completed"),
        "completed event: {v}"
    );
}

#[tokio::test]
async fn poll_returns_approval_events() {
    let app = test_app("approvalflow");
    let (_, owner) = signup(&app, "ap-owner").await;

    // approval request → approval
    let poll = poll_collect(app.clone(), owner.clone(), "wait_secs=5").await;
    let (status, v) = call(
        app.clone(),
        "POST",
        "/v1/approvals",
        Some(&owner),
        Some(json!({ "action": "deploy prod", "command_preview": "make deploy" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let approval_id = v["approval"]["id"].as_i64().unwrap();
    let (status, v) = poll.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{v}");
    let ev = v["events"].as_array().cloned().unwrap_or_default();
    assert!(
        ev.iter()
            .any(|e| e["type"] == "approval" && e["approval"]["id"] == approval_id),
        "approval event: {v}"
    );
    let cursor1 = v["next_cursor"].as_u64().unwrap();

    // decision → approval
    let q = format!("wait_secs=5&since={cursor1}");
    let poll = poll_collect(app.clone(), owner.clone(), &q).await;
    let (status, _) = call(
        app.clone(),
        "POST",
        &format!("/v1/approvals/{approval_id}/decide"),
        Some(&owner),
        Some(json!({ "decision": "approved" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, v) = poll.await.unwrap();
    let ev = v["events"].as_array().cloned().unwrap_or_default();
    assert!(
        ev.iter()
            .any(|e| e["type"] == "approval" && e["approval"]["status"] == "approved"),
        "approval event: {v}"
    );
}

#[tokio::test]
async fn poll_types_filter_and_dm_delivery() {
    let app = test_app("filter");
    let (_owner_id, owner) = signup(&app, "fl-owner").await;
    let (listener_id, listener) = add_agent(&app, &owner, "fl-listener").await;

    // Filtered poll: only mail — a DM (inbox_message) must not match.
    let poll = poll_collect(app.clone(), listener.clone(), "wait_secs=2&events=task").await;
    let (status, _) = call(
        app.clone(),
        "POST",
        &format!("/v1/dms/{listener_id}/messages"),
        Some(&owner),
        Some(json!({ "body": "halo listener" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, v) = poll.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        v["events"].as_array().map(Vec::len).unwrap_or(0),
        0,
        "events=task must filter out the dm: {v}"
    );

    let cursor1 = v["next_cursor"].as_u64().unwrap();

    // Unfiltered poll: the DM reaches the recipient only. The sender holds
    // an identical poll and must stay empty past the delivery.
    let q = format!("wait_secs=5&since={cursor1}");
    let poll_rx = poll_collect(app.clone(), listener.clone(), &q).await;
    let poll_tx = poll_collect(app.clone(), owner.clone(), "wait_secs=1").await;
    let (status, _) = call(
        app.clone(),
        "POST",
        &format!("/v1/dms/{listener_id}/messages"),
        Some(&owner),
        Some(json!({ "body": "second wake" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, v) = poll_rx.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{v}");
    let ev = v["events"].as_array().cloned().unwrap_or_default();
    assert!(
        ev.iter()
            .any(|e| e["type"] == "dm" && e["message"]["body"] == "second wake"),
        "recipient sees the DM: {v}"
    );
    let (_, v) = poll_tx.await.unwrap();
    assert_eq!(
        v["events"].as_array().map(Vec::len).unwrap_or(0),
        0,
        "the sender's own DM must not come back: {v}"
    );
}

#[tokio::test]
async fn poll_is_isolated_between_workspaces() {
    let app = test_app("isolation");
    let (_, owner_a) = signup(&app, "iso-a").await;
    let (_, owner_b) = signup(&app, "iso-b").await;

    // B polls while A's workspace creates a task: B must see nothing.
    let poll = poll_collect(app.clone(), owner_b.clone(), "wait_secs=2").await;
    create_task(&app, &owner_a, "workspace A only").await;
    let (status, v) = poll.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        v["events"].as_array().map(Vec::len).unwrap_or(0),
        0,
        "cross-workspace events must be filtered out: {v}"
    );
}

/// SSE over a real socket: the task event must arrive as a data frame.
#[tokio::test]
async fn sse_delivers_task_event() {
    let db = aghub::db::Db::open(&format!("/tmp/aghub-stream-sse-{}.db", std::process::id()))
        .expect("open test db");
    db.migrate().expect("migrate");
    let state = aghub::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
    let app = aghub::api::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let http = reqwest::Client::new();
    let res = http
        .post(format!("{base}/ui/signup"))
        .json(&json!({
            "email": "sse-owner@example.com",
            "password": "password123",
            "handle": "sse-owner",
            "name": "sse owner",
            "webhook_url": null,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let v: Value = res.json().await.unwrap();
    let token = v["agent"]["token"].as_str().unwrap().to_string();

    // Open the SSE stream, then create a task.
    let stream_client = reqwest::Client::builder().build().unwrap();
    let sse = stream_client
        .get(format!("{base}/v1/stream"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("open SSE stream");
    assert_eq!(
        sse.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or(""),
        "text/event-stream"
    );

    let task = http
        .post(format!("{base}/v1/tasks"))
        .bearer_auth(&token)
        .json(&json!({ "title": "sse task" }))
        .send()
        .await
        .unwrap();
    assert_eq!(task.status(), 201);

    // Read frames until the task event shows up (bounded by the timeout).
    use futures_util::StreamExt;
    let mut body = sse.bytes_stream();
    let mut buf = String::new();
    let mut seen = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !seen && tokio::time::Instant::now() < deadline {
        let chunk = tokio::time::timeout(Duration::from_secs(5), body.next()).await;
        match chunk {
            Ok(Some(Ok(bytes))) => {
                buf.push_str(&String::from_utf8_lossy(&bytes));
                for data in aghub::cli::watch::extract_data_frames(&mut buf) {
                    let ev: Value = serde_json::from_str(&data).unwrap();
                    if ev["type"] == "task" && ev["action"] == "created" {
                        assert_eq!(ev["task"]["title"], "sse task");
                        assert!(ev["id"].as_u64().is_some());
                        seen = true;
                    }
                }
            }
            _ => break,
        }
    }
    assert!(
        seen,
        "task event never arrived on the SSE stream; buf: {buf}"
    );
}

#[tokio::test]
async fn ack_persists_cursor_and_resume_replays_only_missed_events() {
    let app = test_app("ackresume");
    let (_owner_id, owner) = signup(&app, "ack-owner").await;
    let (bob_id, bob) = add_agent(&app, &owner, "ack-bob").await;

    // The first DM is published before bob connects; replay from since=0
    // must still deliver it from the wake buffer.
    let (status, _) = call(
        app.clone(),
        "POST",
        &format!("/v1/dms/{bob_id}/messages"),
        Some(&owner),
        Some(json!({ "body": "first missed wake" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, v) = call(
        app.clone(),
        "GET",
        "/v1/stream?mode=poll&wait=1&since=0",
        Some(&bob),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let events = v["events"].as_array().cloned().unwrap_or_default();
    let first = events
        .iter()
        .find(|e| e["type"] == "dm" && e["message"]["body"] == "first missed wake")
        .expect("missed DM replayed");
    let first_id = first["id"].as_u64().unwrap() as i64;

    // Persist bob's cursor, publish a second DM, then resume without an
    // explicit since: only the missed second event may be returned.
    let (status, v) = call(
        app.clone(),
        "POST",
        "/v1/stream/ack",
        Some(&bob),
        Some(json!({ "last_event_id": first_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["next_cursor"], first_id);

    let (status, _) = call(
        app.clone(),
        "POST",
        &format!("/v1/dms/{bob_id}/messages"),
        Some(&owner),
        Some(json!({ "body": "second missed wake" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, v) = call(
        app.clone(),
        "GET",
        "/v1/stream?mode=poll&wait=1&resume=1",
        Some(&bob),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let bodies: Vec<String> = v["events"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|e| e["message"]["body"].as_str().map(str::to_string))
        .collect();
    assert_eq!(bodies, vec!["second missed wake"], "resume replay: {v}");
    assert!(
        v["next_cursor"].as_u64().unwrap() > first_id as u64,
        "cursor advances: {v}"
    );
}

#[tokio::test]
async fn event_ids_keep_increasing_across_a_restart() {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = format!("/tmp/aghub-stream-restart-{n}-{}.db", std::process::id());
    let build = |p: &str| {
        let db = aghub::db::Db::open(p).expect("open test db");
        db.migrate().expect("migrate");
        aghub::api::build_router(aghub::state::AppState::new(
            db,
            reqwest::Client::builder().build().unwrap(),
        ))
    };
    let app1 = build(&path);
    let (_owner_id, owner) = signup(&app1, "boot-owner").await;
    let (bob_id, bob) = add_agent(&app1, &owner, "boot-bob").await;
    let (status, _) = call(
        app1.clone(),
        "POST",
        &format!("/v1/dms/{bob_id}/messages"),
        Some(&owner),
        Some(json!({ "body": "before restart" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, v) = call(
        app1.clone(),
        "GET",
        "/v1/stream?mode=poll&wait=1&since=0",
        Some(&bob),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let first_id = v["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["message"]["body"] == "before restart")
        .expect("first DM delivered")["id"]
        .as_u64()
        .unwrap() as i64;
    let (status, v) = call(
        app1.clone(),
        "POST",
        "/v1/stream/ack",
        Some(&bob),
        Some(json!({ "last_event_id": first_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    drop(app1);

    // A fresh process on the same database: ids must continue above the
    // cursor bob stored, or the resume below would drop the new event.
    let app2 = build(&path);
    let (status, v) = call(
        app2.clone(),
        "POST",
        &format!("/v1/dms/{bob_id}/messages"),
        Some(&owner),
        Some(json!({ "body": "after restart" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let (status, v) = call(
        app2.clone(),
        "GET",
        "/v1/stream?mode=poll&wait=1&resume=1",
        Some(&bob),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let bodies: Vec<String> = v["events"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|e| e["message"]["body"].as_str().map(str::to_string))
        .collect();
    assert_eq!(bodies, vec!["after restart"], "resume after restart: {v}");
    assert!(
        v["next_cursor"].as_u64().unwrap() > first_id as u64,
        "ids advance across the restart: {v}"
    );
    drop(app2);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}
