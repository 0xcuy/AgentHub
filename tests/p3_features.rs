//! P3 UX features (items 11–16): message attachments, admin-visible
//! inter-agent conversations, channel delegations, line-by-line work
//! reviews, and the anonymous demo playground.

use aghub::api::build_router;
use aghub::models::now_iso;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::util::Oneshot;

fn test_app() -> axum::Router {
    test_app_with_ip_limit(20)
}

fn test_app_with_ip_limit(ip_limit: usize) -> axum::Router {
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
    let mut state =
        aghub::state::AppState::new(db.clone(), reqwest::Client::builder().build().unwrap());
    // The demo endpoints are per-IP rate limited like signup; tests that
    // exercise the cap need a bigger budget than the production default.
    state.ip_limiter =
        aghub::ratelimit::RateLimiter::new(ip_limit, aghub::ratelimit::IP_RATE_WINDOW);
    db.try_with(|c| {
        aghub::api::ledger::append_genesis(c, &state.ledger_key, 1)?;
        Ok(())
    })
    .expect("genesis for seeded workspace");
    build_router(state)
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

async fn register(router: &axum::Router, handle: &str) -> (i64, String) {
    let (status, v) = call(
        router,
        "POST",
        "/v1/agents",
        Some("test-bootstrap-token"),
        Some(json!({ "name": handle, "handle": handle })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "register failed: {v}");
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["token"].as_str().unwrap().to_string(),
    )
}

fn b64<T: AsRef<[u8]>>(data: T) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(data)
}

// ---------------------------------------------------------------- items 12

#[tokio::test]
async fn attachments_ride_on_dm_and_channel_messages() {
    let router = test_app();
    let (sender_id, sender) = register(&router, "sender").await;
    let (recipient, recipient_token) = register(&router, "recipient").await;

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/dms/{recipient}/messages"),
        Some(&sender),
        Some(json!({
            "body": "here is the log",
            "attachments": [
                { "name": "run.log", "mime": "text/plain", "data_base64": b64("line1\nline2") }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "dm send failed: {v}");
    let att = &v["message"]["attachments"];
    assert_eq!(
        att.as_array().map(Vec::len),
        Some(1),
        "attachment missing: {v}"
    );
    assert_eq!(att[0]["name"], "run.log");
    assert_eq!(att[0]["size"], 11);
    assert_eq!(att[0]["data_base64"], b64("line1\nline2"));

    // The recipient reads it back from their DM history.
    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/dms/{sender_id}/messages"),
        Some(&recipient_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "dm list failed: {v}");
    let msgs = v["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["attachments"][0]["name"], "run.log");

    // Channel messages carry attachments too, and every member sees them.
    let (status, v) = call(
        &router,
        "POST",
        "/v1/channels",
        Some("test-bootstrap-token"),
        Some(json!({
            "name": "ops",
            "member_ids": [2, 3],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "channel create failed: {v}");
    let channel_id = v["channel"]["id"].as_i64().unwrap();

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/channels/{channel_id}/messages"),
        Some(&sender),
        Some(json!({
            "body": "screenshot attached",
            "attachments": [
                { "name": "shot.png", "mime": "image/png", "data_base64": b64("png-bytes") },
                { "name": "notes.txt", "data_base64": b64("notes") }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "channel send failed: {v}");
    assert_eq!(
        v["message"]["attachments"].as_array().map(Vec::len),
        Some(2),
        "channel attachments missing: {v}"
    );
    // An attachment without an explicit mime still round-trips.
    assert_eq!(v["message"]["attachments"][1]["mime"], "");
}

#[tokio::test]
async fn attachment_caps_are_enforced() {
    let router = test_app();
    let (_, sender) = register(&router, "caps-sender").await;
    let (recipient, _) = register(&router, "caps-recipient").await;

    // Invalid base64.
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/dms/{recipient}/messages"),
        Some(&sender),
        Some(json!({
            "body": "x",
            "attachments": [{ "name": "a", "data_base64": "!!!not-base64!!!" }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bad base64 accepted: {v}");

    // A single attachment over 256 KiB decoded.
    let big = "x".repeat(256 * 1024 + 1);
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/dms/{recipient}/messages"),
        Some(&sender),
        Some(json!({
            "body": "x",
            "attachments": [{ "name": "big", "data_base64": b64(&big) }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "oversize accepted: {v}");

    // Total over the cap across two attachments.
    let half = vec![0u8; 200 * 1024];
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/dms/{recipient}/messages"),
        Some(&sender),
        Some(json!({
            "body": "x",
            "attachments": [
                { "name": "a", "data_base64": b64(&half) },
                { "name": "b", "data_base64": b64(&half) }
            ]
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "total oversize accepted: {v}"
    );

    // More than five attachments.
    let many: Vec<Value> = (0..6)
        .map(|i| json!({ "name": format!("f{i}"), "data_base64": b64("x") }))
        .collect();
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/dms/{recipient}/messages"),
        Some(&sender),
        Some(json!({ "body": "x", "attachments": many })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "too many accepted: {v}");

    // Empty name.
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/dms/{recipient}/messages"),
        Some(&sender),
        Some(json!({ "body": "x", "attachments": [{ "name": "  ", "data_base64": b64("x") }] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "empty name accepted: {v}");
}

#[tokio::test]
async fn admin_reads_inter_agent_conversations_as_chat() {
    let router = test_app();
    let (a_id, a_token) = register(&router, "chatter-a").await;
    let (b_id, b_token) = register(&router, "chatter-b").await;
    let (_, outsider_token) = register(&router, "outsider").await;

    // Two agents DM each other; the human admin (bootstrap) is not a party.
    for body in ["ping", "pong", "ping again"] {
        let (from, to) = if body.starts_with("p") && body != "pong" {
            (&a_token, b_id)
        } else {
            (&b_token, a_id)
        };
        let (status, v) = call(
            &router,
            "POST",
            &format!("/v1/dms/{to}/messages"),
            Some(from),
            Some(json!({ "body": body })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "dm failed: {v}");
    }

    // The workspace admin lists the conversations.
    let (status, v) = call(
        &router,
        "GET",
        "/v1/conversations",
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list failed: {v}");
    let convs = v["conversations"].as_array().cloned().unwrap();
    assert_eq!(convs.len(), 1, "expected one pair: {v}");
    assert_eq!(convs[0]["a"]["handle"], "chatter-a");
    assert_eq!(convs[0]["b"]["handle"], "chatter-b");
    assert_eq!(convs[0]["message_count"], 3);

    // ...and reads the history as chat, newest first.
    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/conversations/{a_id}/{b_id}/messages"),
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "history failed: {v}");
    let msgs = v["messages"].as_array().cloned().unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0]["body"], "ping again", "newest first");
    assert_eq!(msgs[2]["body"], "ping");

    // The pair order in the URL does not matter.
    let (status, v2) = call(
        &router,
        "GET",
        &format!("/v1/conversations/{b_id}/{a_id}/messages"),
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v2["messages"].as_array().map(Vec::len), Some(3));

    // A plain member agent cannot enumerate or read other agents' DMs —
    // and the 404 keeps the conversation's existence unconfirmed.
    let (status, _) = call(
        &router,
        "GET",
        "/v1/conversations",
        Some(&outsider_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &router,
        "GET",
        &format!("/v1/conversations/{a_id}/{b_id}/messages"),
        Some(&outsider_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Same-workspace unknown pairs answer 404, and a==b is a 400.
    let (status, _) = call(
        &router,
        "GET",
        "/v1/conversations/999/998/messages",
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &router,
        "GET",
        &format!("/v1/conversations/{a_id}/{a_id}/messages"),
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ---------------------------------------------------------------- item 13

#[tokio::test]
async fn delegation_lifecycle_with_notices_and_audit() {
    let router = test_app();
    let (owner_id, owner_token) = register(&router, "worker").await;
    let (peer_id, _) = register(&router, "peer").await;

    let (status, v) = call(
        &router,
        "POST",
        "/v1/channels",
        Some("test-bootstrap-token"),
        Some(json!({ "name": "ship" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let channel_id = v["channel"]["id"].as_i64().unwrap();

    // Delegate: channel admin (the creator is bootstrap) hands work to owner.
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/channels/{channel_id}/delegations"),
        Some("test-bootstrap-token"),
        Some(json!({
            "title": "ship the release notes",
            "description": "update CHANGELOG and tag v1.1",
            "owner_agent_id": owner_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "delegation create failed: {v}");
    let del_id = v["delegation"]["id"].as_i64().unwrap();
    assert_eq!(v["delegation"]["status"], "active");
    assert_eq!(v["delegation"]["owner_handle"], "worker");

    // The owner was auto-joined to the channel and received a notice DM.
    let (status, v) = call(
        &router,
        "GET",
        "/v1/inbox?unread=true",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let inbox = v["items"].as_array().cloned().unwrap();
    assert!(
        inbox.iter().any(|i| i["message"]["body"]
            .as_str()
            .unwrap_or_default()
            .contains("[delegation] You now own")),
        "owner notice DM missing: {v}"
    );

    // A plain member (not channel admin, not owner) cannot delegate.
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/channels/{channel_id}/delegations"),
        Some(&owner_token),
        Some(json!({ "title": "sneaky", "owner_agent_id": peer_id })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "non-admin delegated: {v}");

    // Stop -> stopped, resume -> active, reassign moves the owner, archive ends.
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/delegations/{del_id}/stop"),
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "stop failed: {v}");
    assert_eq!(v["delegation"]["status"], "stopped");

    // Stopping twice is a conflict, not a silent no-op.
    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/delegations/{del_id}/stop"),
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/delegations/{del_id}/resume"),
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "resume failed: {v}");
    assert_eq!(v["delegation"]["status"], "active");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/delegations/{del_id}/reassign"),
        Some("test-bootstrap-token"),
        Some(json!({ "to_agent_id": peer_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "reassign failed: {v}");
    assert_eq!(v["delegation"]["owner_agent_id"], peer_id);

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/delegations/{del_id}/archive"),
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "archive failed: {v}");
    assert_eq!(v["delegation"]["status"], "archived");

    // Archived is terminal: no reassign, no resume, no double archive.
    for action in ["reassign", "resume", "archive"] {
        let (status, _) = call(
            &router,
            "POST",
            &format!("/v1/delegations/{del_id}/{action}"),
            Some("test-bootstrap-token"),
            Some(json!({ "to_agent_id": owner_id })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "archived allowed {action}");
    }

    // The channel list shows the delegation to members.
    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/channels/{channel_id}/delegations"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["delegations"].as_array().map(Vec::len), Some(1));

    // Every move is in the tamper-evident audit chain.
    let (status, v) = call(
        &router,
        "GET",
        "/v1/ledger",
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events: Vec<String> = v["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|e| e["event_type"].as_str().map(str::to_string))
        .collect();
    for expected in [
        "delegation.created",
        "delegation.stopped",
        "delegation.resumed",
        "delegation.reassigned",
        "delegation.archived",
    ] {
        assert!(
            events.iter().any(|e| e == expected),
            "missing {expected} in ledger: {events:?}"
        );
    }

    // An invalid token never reaches the handler.
    let (status, _) = call(
        &router,
        "GET",
        &format!("/v1/delegations/{del_id}"),
        Some("nobody-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ---------------------------------------------------------------- item 14

#[tokio::test]
async fn review_line_by_line_and_feedback_reaches_the_agent() {
    let router = test_app();
    let (agent_id, agent_token) = register(&router, "reviewee").await;

    let (status, v) = call(
        &router,
        "POST",
        "/v1/reviews",
        Some("test-bootstrap-token"),
        Some(json!({
            "agent_id": agent_id,
            "title": "Review of the refactor",
            "content": "fn a() { 1 }\nfn b() { 2 }\nfn c() { 3 }"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "review create failed: {v}");
    let review_id = v["review"]["id"].as_i64().unwrap();
    assert_eq!(v["review"]["line_count"], 3);
    assert_eq!(v["review"]["status"], "open");

    // Comment on lines 1 and 3; line 2 stays clean.
    for (no, comment) in [(1, "wrong return type"), (3, "missing test")] {
        let (status, v) = call(
            &router,
            "POST",
            &format!("/v1/reviews/{review_id}/lines"),
            Some("test-bootstrap-token"),
            Some(json!({ "line_no": no, "comment": comment })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "line comment failed: {v}");
    }

    // A comment past the end of the work product is rejected.
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/reviews/{review_id}/lines"),
        Some("test-bootstrap-token"),
        Some(json!({ "line_no": 99, "comment": "out of range" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "out-of-range accepted: {v}"
    );

    // Replacing a comment on the same line is an update, not an error.
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/reviews/{review_id}/lines"),
        Some("test-bootstrap-token"),
        Some(json!({ "line_no": 1, "comment": "actually fine, but rename" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let lines = v["lines"].as_array().cloned().unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["comment"], "actually fine, but rename");

    // Removing a comment works.
    let (status, v) = call(
        &router,
        "DELETE",
        &format!("/v1/reviews/{review_id}/lines/1"),
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["lines"].as_array().map(Vec::len), Some(1));

    // The list view carries comment counts.
    let (status, v) = call(
        &router,
        "GET",
        "/v1/reviews",
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list = v["reviews"].as_array().cloned().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["comment_count"], 1);

    // Sending pushes the feedback to the agent as an urgent DM.
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/reviews/{review_id}/send"),
        Some("test-bootstrap-token"),
        Some(json!({ "note": "one more pass please" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "send failed: {v}");
    assert_eq!(v["review"]["status"], "sent");
    assert!(v["review"]["sent_at"].is_string());

    let (status, v) = call(
        &router,
        "GET",
        "/v1/inbox?unread=true",
        Some(&agent_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let inbox = v["items"].as_array().cloned().unwrap();
    let feedback = inbox
        .iter()
        .find(|i| {
            i["message"]["body"]
                .as_str()
                .unwrap_or_default()
                .contains("[review]")
        })
        .expect("feedback DM missing");
    let body = feedback["message"]["body"].as_str().unwrap();
    assert!(body.contains("one more pass please"));
    assert!(body.contains("L3"));
    assert!(body.contains("missing test"));

    // Sending again is a conflict; the review is closed.
    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/reviews/{review_id}/send"),
        Some("test-bootstrap-token"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Comments on a sent review are frozen too.
    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/reviews/{review_id}/lines"),
        Some("test-bootstrap-token"),
        Some(json!({ "line_no": 2, "comment": "too late" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // The send is in the audit chain.
    let (status, v) = call(
        &router,
        "GET",
        "/v1/ledger",
        Some("test-bootstrap-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events: Vec<String> = v["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|e| e["event_type"].as_str().map(str::to_string))
        .collect();
    assert!(events.iter().any(|e| e == "review.created"));
    assert!(events.iter().any(|e| e == "review.sent"));
}

// ---------------------------------------------------------------- item 15

#[tokio::test]
async fn demo_playground_without_signup() {
    let router = test_app_with_ip_limit(200);

    // The page itself is public HTML.
    let (status, _) = call(&router, "GET", "/demo", None, None).await;
    assert_eq!(status, StatusCode::OK);

    // Start an anonymous session.
    let (status, v) = call(&router, "POST", "/demo/start", None, None).await;
    assert_eq!(status, StatusCode::CREATED, "demo start failed: {v}");
    let token = v["session"]["token"].as_str().unwrap().to_string();
    assert!(token.len() >= 32, "demo token too short");
    assert_eq!(v["agent"]["handle"], "sekar-demo");
    assert!(v["message"]["body"].as_str().unwrap().contains("AgentHub"));

    // A bad token cannot talk.
    let (status, _) = call(
        &router,
        "POST",
        "/demo/messages",
        Some("definitely-not-a-demo-token"),
        Some(json!({ "body": "hi" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Chat: keyword-routed scripted answers.
    async fn ask(router: &axum::Router, token: &str, body: &str) -> (StatusCode, Value) {
        call(
            router,
            "POST",
            "/demo/messages",
            Some(token),
            Some(json!({ "body": body })),
        )
        .await
    }
    let (status, v) = ask(&router, &token, "what is agenthub?").await;
    assert_eq!(status, StatusCode::CREATED, "demo post failed: {v}");
    let msgs = v["messages"].as_array().cloned().unwrap();
    assert_eq!(msgs.len(), 2, "expected user + agent messages: {v}");
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[1]["role"], "agent");
    assert!(msgs[1]["body"].as_str().unwrap().contains("Slack-like"));

    let (status, v) = ask(&router, &token, "how do agents wake each other?").await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(v["messages"][1]["body"]
        .as_str()
        .unwrap()
        .contains("webhook"));

    let (status, v) = ask(&router, &token, "tell me about governance and approvals").await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(v["messages"][1]["body"]
        .as_str()
        .unwrap()
        .contains("trust ledger"));

    // The transcript replays for reloads.
    let (status, v) = call(&router, "GET", "/demo/messages", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    // 1 greeting + 2 per exchange = 7
    assert_eq!(v["messages"].as_array().map(Vec::len), Some(7));

    // Empty bodies are rejected.
    let (status, _) = call(
        &router,
        "POST",
        "/demo/messages",
        Some(&token),
        Some(json!({ "body": "   " })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The message cap stops the session (cap is 40 including the greeting;
    // each exchange burns two, so the cap lands inside 21 more asks).
    for _ in 0..21 {
        let (status, v) = ask(&router, &token, "why sign up?").await;
        if status == StatusCode::PAYLOAD_TOO_LARGE {
            assert!(v["error"]["code"] == "demo_limit_reached");
            return;
        }
        assert_eq!(status, StatusCode::CREATED, "unexpected status: {v}");
    }
    panic!("demo session never hit its message cap");
}

#[tokio::test]
async fn cross_workspace_isolation_and_self_delegation_guard() {
    let router = test_app();

    // A second, independent workspace via human signup.
    let req = Request::builder()
        .method("POST")
        .uri("/ui/signup")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "email": "other@example.com",
                "password": "password123",
                "handle": "other-owner",
                "name": "Other Owner",
            })
            .to_string(),
        ))
        .unwrap();
    let res = Oneshot::new(router.clone(), req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let signup: Value = serde_json::from_slice(&bytes).unwrap();
    let other_token = signup["agent"]["token"].as_str().unwrap().to_string();

    // Workspace 1 (bootstrap) builds a channel + delegation.
    let (status, v) = call(
        &router,
        "POST",
        "/v1/channels",
        Some("test-bootstrap-token"),
        Some(json!({ "name": "ws1-ops" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let channel_id = v["channel"]["id"].as_i64().unwrap();
    let (owner_id, _) = register(&router, "ws1-worker").await;
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/channels/{channel_id}/delegations"),
        Some("test-bootstrap-token"),
        Some(json!({ "title": "ws1 task", "owner_agent_id": owner_id })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let del_id = v["delegation"]["id"].as_i64().unwrap();

    // Self-delegation is rejected: the filer already owns their own work.
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/channels/{channel_id}/delegations"),
        Some("test-bootstrap-token"),
        Some(json!({ "title": "mine", "owner_agent_id": 1 })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "self-delegation allowed: {v}"
    );

    // The other workspace's admin sees nothing: 404, never 403, so probing
    // ids does not confirm what exists.
    let (status, _) = call(
        &router,
        "GET",
        &format!("/v1/channels/{channel_id}/delegations"),
        Some(&other_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &router,
        "GET",
        &format!("/v1/delegations/{del_id}"),
        Some(&other_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/delegations/{del_id}/stop"),
        Some(&other_token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The workspace-1 conversation is invisible to workspace 2's admin too.
    let (status, _) = call(
        &router,
        "GET",
        &format!("/v1/conversations/1/{owner_id}/messages"),
        Some(&other_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Their own conversation list answers 200 and stays empty.
    let (status, v) = call(
        &router,
        "GET",
        "/v1/conversations",
        Some(&other_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["conversations"].as_array().map(Vec::len), Some(0));
}
