use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU32, Ordering};
use tower::util::Oneshot;

static COUNTER: AtomicU32 = AtomicU32::new(0);
type RouterT = axum::Router;

fn test_app_with_state(name: &str) -> (RouterT, aghub::state::AppState) {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db = aghub::db::Db::open(&format!(
        "/tmp/aghub-deadletters-test-{}-{}-{}.db",
        name,
        n,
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

async fn signup_user(router: &RouterT, handle: &str) -> (i64, String) {
    let req = Request::builder()
        .method("POST")
        .uri("/ui/signup")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "email": format!("{handle}@example.com"),
                "password": "password123",
                "handle": handle,
                "name": handle,
                "webhook_url": null,
            })
            .to_string(),
        ))
        .unwrap();
    let res = Oneshot::new(router.clone(), req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(status, StatusCode::OK, "signup failed: {v}");
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["agent"]["token"].as_str().unwrap().to_string(),
    )
}

async fn add_agent(
    router: &RouterT,
    owner_token: &str,
    handle: &str,
    webhook: Option<&str>,
) -> (i64, String) {
    let (status, v) = call(
        router,
        "POST",
        "/v1/agents",
        Some(owner_token),
        Some(json!({ "name": handle, "handle": handle, "webhook_url": webhook })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "agent create failed for {handle}"
    );
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["token"].as_str().unwrap().to_string(),
    )
}

fn run_count(state: &aghub::state::AppState) -> i64 {
    state
        .db
        .with(|c| c.query_row("SELECT COUNT(*) FROM agent_runs", [], |r| r.get(0)))
        .unwrap()
}

fn message_count_to(state: &aghub::state::AppState, recipient_id: i64) -> i64 {
    state
        .db
        .with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM messages WHERE recipient_id = ?1",
                [recipient_id],
                |r| r.get(0),
            )
        })
        .unwrap()
}

async fn make_dead_letter(router: &RouterT, source_token: &str, body: &str) -> Value {
    let (status, v) = call(
        router,
        "POST",
        "/v1/replies/deliver",
        Some(source_token),
        Some(json!({
            "target_type": "dm",
            "target": "@typo_bot",
            "body": body,
            "metadata": { "model": "test-model", "cost": 0.01 }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "deliver failure capture: {v}");
    assert_eq!(v["delivered"], false);
    assert_eq!(v["saved_dead_letter"], true);
    assert_eq!(v["failure_code"], "recipient_not_found");
    v["dead_letter"].clone()
}

#[tokio::test]
async fn failed_dm_delivery_preserves_full_reply() {
    let (router, state) = test_app_with_state("capture");
    let (_admin_id, admin_token) = signup_user(&router, "dladmin1").await;
    let (_source_id, source_token) = add_agent(&router, &admin_token, "dlsource1", None).await;
    let answer = "expensive answer <script>alert(1)</script>\nwith exact whitespace  ";

    let dead_letter = make_dead_letter(&router, &source_token, answer).await;
    assert_eq!(dead_letter["status"], "pending_resend");
    assert_eq!(dead_letter["reply_body"], answer);
    assert_eq!(dead_letter["failure_code"], "recipient_not_found");
    assert_eq!(dead_letter["intended_target_raw"], "@typo_bot");

    let stored_body: String = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT reply_body FROM reply_dead_letters WHERE id = ?1",
                [dead_letter["id"].as_i64().unwrap()],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(stored_body, answer);

    let (status, v) = call(
        &router,
        "GET",
        "/v1/dead-letters?status=pending_resend",
        Some(&source_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["dead_letters"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn resend_delivers_saved_reply_without_new_agent_run() {
    let (router, state) = test_app_with_state("resend");
    let (_admin_id, admin_token) = signup_user(&router, "dladmin2").await;
    let (_source_id, source_token) = add_agent(&router, &admin_token, "dlsource2", None).await;
    let (target_id, target_token) = add_agent(
        &router,
        &admin_token,
        "dltarget2",
        Some("http://127.0.0.1:9/webhook"),
    )
    .await;
    let answer = "stored answer that must not be regenerated";
    let dead_letter = make_dead_letter(&router, &source_token, answer).await;
    let before_runs = run_count(&state);

    let (status, v) = call(
        &router,
        "POST",
        &format!(
            "/v1/dead-letters/{}/resend",
            dead_letter["id"].as_i64().unwrap()
        ),
        Some(&source_token),
        Some(json!({ "target_type": "dm", "target_id": target_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "resend failed: {v}");
    assert_eq!(v["dead_letter"]["status"], "resent");
    assert_eq!(v["dead_letter"]["resend_count"], 1);
    assert_eq!(v["message"]["body"], answer);
    assert_eq!(v["message"]["recipient_id"], target_id);
    assert_eq!(
        run_count(&state),
        before_runs,
        "resend must not enqueue a new agent run"
    );

    let (status, inbox) = call(&router, "GET", "/v1/inbox", Some(&target_token), None).await;
    assert_eq!(status, StatusCode::OK);
    let bodies: Vec<&str> = inbox["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["message"]["body"].as_str())
        .collect();
    assert!(
        bodies.contains(&answer),
        "target inbox did not contain exact saved body: {inbox}"
    );

    let (status, dm) = call(
        &router,
        "GET",
        &format!(
            "/v1/dms/{}/messages",
            v["message"]["sender_id"].as_i64().unwrap()
        ),
        Some(&target_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        dm["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"] == answer)
    );
}

#[tokio::test]
async fn resend_rejects_cross_workspace_target_with_404_and_sends_nothing() {
    let (router, state) = test_app_with_state("crossws");
    let (_admin_id, admin_token) = signup_user(&router, "dladmin3").await;
    let (_source_id, source_token) = add_agent(&router, &admin_token, "dlsource3", None).await;
    let (foreign_id, _foreign_token) = signup_user(&router, "foreignws3").await;
    let dead_letter = make_dead_letter(&router, &source_token, "do not leak cross workspace").await;

    let (status, _) = call(
        &router,
        "POST",
        &format!(
            "/v1/dead-letters/{}/resend",
            dead_letter["id"].as_i64().unwrap()
        ),
        Some(&source_token),
        Some(json!({ "target_type": "dm", "target_id": foreign_id })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(message_count_to(&state, foreign_id), 0);

    let (status, v) = call(
        &router,
        "GET",
        "/v1/dead-letters",
        Some(&source_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["dead_letters"][0]["status"], "pending_resend");
}

#[tokio::test]
async fn third_party_agent_cannot_resend_or_discard_another_agents_dead_letter() {
    let (router, _state) = test_app_with_state("forbidden");
    let (_admin_id, admin_token) = signup_user(&router, "dladmin4").await;
    let (_source_id, source_token) = add_agent(&router, &admin_token, "dlsource4", None).await;
    let (target_id, _target_token) = add_agent(&router, &admin_token, "dltarget4", None).await;
    let (_third_id, third_token) = add_agent(&router, &admin_token, "dlthird4", None).await;
    let dead_letter = make_dead_letter(&router, &source_token, "private saved answer").await;
    let id = dead_letter["id"].as_i64().unwrap();

    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/dead-letters/{id}/resend"),
        Some(&third_token),
        Some(json!({ "target_type": "dm", "target_id": target_id })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/dead-letters/{id}/discard"),
        Some(&third_token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn successful_deliver_sends_immediately_and_discard_marks_dead_letter() {
    let (router, _state) = test_app_with_state("deliver");
    let (_admin_id, admin_token) = signup_user(&router, "dladmin5").await;
    let (_source_id, source_token) = add_agent(&router, &admin_token, "dlsource5", None).await;
    let (target_id, _target_token) = add_agent(&router, &admin_token, "dltarget5", None).await;

    let (status, v) = call(
        &router,
        "POST",
        "/v1/replies/deliver",
        Some(&source_token),
        Some(json!({
            "target_type": "dm",
            "target": target_id.to_string(),
            "body": "deliver now",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "direct deliver failed: {v}");
    assert_eq!(v["delivered"], true);
    assert_eq!(v["message"]["body"], "deliver now");

    let dead_letter = make_dead_letter(&router, &source_token, "discard me").await;
    let (status, v) = call(
        &router,
        "POST",
        &format!(
            "/v1/dead-letters/{}/discard",
            dead_letter["id"].as_i64().unwrap()
        ),
        Some(&admin_token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["dead_letter"]["status"], "discarded");
}

#[tokio::test]
async fn numeric_handle_after_at_sign_is_not_misrouted_as_an_id() {
    let (router, _state) = test_app_with_state("numerichandle");
    let (_admin_id, admin_token) = signup_user(&router, "dladmin6").await;
    let (_source_id, source_token) = add_agent(&router, &admin_token, "dlsource6", None).await;
    let (numeric_id, _numeric_token) = add_agent(&router, &admin_token, "42", None).await;

    let (status, v) = call(
        &router,
        "POST",
        "/v1/replies/deliver",
        Some(&source_token),
        Some(json!({
            "target_type": "dm",
            "target": "@42",
            "body": "numeric handle delivery",
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "numeric handle deliver failed: {v}"
    );
    assert_eq!(v["message"]["recipient_id"], numeric_id);
}

#[tokio::test]
async fn dead_letter_listing_is_limited_to_source_or_admin_and_paginates() {
    let (router, _state) = test_app_with_state("visibility");
    let (_admin_id, admin_token) = signup_user(&router, "dladmin7").await;
    let (_source_id, source_token) = add_agent(&router, &admin_token, "dlsource7", None).await;
    let (_third_id, third_token) = add_agent(&router, &admin_token, "dlthird7", None).await;
    let first = make_dead_letter(&router, &source_token, "first private answer").await;
    let second = make_dead_letter(&router, &source_token, "second private answer").await;

    let (status, v) = call(
        &router,
        "GET",
        "/v1/dead-letters?status=pending_resend",
        Some(&third_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        v["dead_letters"].as_array().unwrap().len(),
        0,
        "third party must not see private saved replies"
    );
    assert_eq!(v["total_count"], 0);

    let (status, v) = call(
        &router,
        "GET",
        "/v1/dead-letters?status=pending_resend",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        v["dead_letters"].as_array().unwrap().len(),
        2,
        "admin must retain operator visibility"
    );

    let (status, page1) = call(
        &router,
        "GET",
        "/v1/dead-letters?status=pending_resend&limit=1",
        Some(&source_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page1["dead_letters"][0]["id"], second["id"]);
    let cursor = page1["next_after_id"]
        .as_i64()
        .expect("first page must expose a continuation");
    let (status, page2) = call(
        &router,
        "GET",
        &format!("/v1/dead-letters?status=pending_resend&limit=1&after_id={cursor}"),
        Some(&source_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page2["dead_letters"][0]["id"], first["id"]);
    assert!(page2["next_after_id"].is_null());
}

#[tokio::test]
async fn resend_to_new_conversation_drops_invalid_inherited_reply_parent() {
    let (router, _state) = test_app_with_state("threadmove");
    let (admin_id, admin_token) = signup_user(&router, "dladmin8").await;
    let (_source_id, source_token) = add_agent(&router, &admin_token, "dlsource8", None).await;
    let (target_id, _target_token) = add_agent(&router, &admin_token, "dltarget8", None).await;

    let (status, parent) = call(
        &router,
        "POST",
        &format!("/v1/dms/{admin_id}/messages"),
        Some(&source_token),
        Some(json!({ "body": "original conversation parent" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "parent send failed: {parent}");
    let parent_id = parent["message"]["id"].as_i64().unwrap();

    let (status, captured) = call(
        &router,
        "POST",
        "/v1/replies/deliver",
        Some(&source_token),
        Some(json!({
            "target_type": "dm",
            "target": "@typo_bot",
            "body": "threaded saved answer",
            "reply_to_id": parent_id,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "capture failed: {captured}");
    let id = captured["dead_letter"]["id"].as_i64().unwrap();

    let (status, resent) = call(
        &router,
        "POST",
        &format!("/v1/dead-letters/{id}/resend"),
        Some(&source_token),
        Some(json!({ "target_type": "dm", "target_id": target_id })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "cross-conversation resend failed: {resent}"
    );
    assert!(
        resent["message"]["reply_to"].is_null(),
        "inherited parent from another conversation must not be retained"
    );
}

#[tokio::test]
async fn filtered_stream_accepts_and_scopes_reply_delivery_failed_events() {
    let (router, _state) = test_app_with_state("streamfilter");
    let (_admin_id, admin_token) = signup_user(&router, "dladmin9").await;
    let (_source_id, source_token) = add_agent(&router, &admin_token, "dlsource9", None).await;
    let (_third_id, third_token) = add_agent(&router, &admin_token, "dlthird9", None).await;
    let dead_letter = make_dead_letter(&router, &source_token, "streamed private answer").await;

    let (status, v) = call(
        &router,
        "GET",
        "/v1/stream?mode=poll&events=reply.delivery_failed&wait=1",
        Some(&source_token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "filtered stream rejected reply.delivery_failed: {v}"
    );
    assert!(
        v["events"].as_array().unwrap().iter().any(|event| {
            event["type"] == "reply.delivery_failed"
                && event["dead_letter"]["id"] == dead_letter["id"]
        }),
        "source did not receive its filtered dead-letter event: {v}"
    );

    let (status, v) = call(
        &router,
        "GET",
        "/v1/stream?mode=poll&events=reply.delivery_failed&wait=1",
        Some(&third_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        v["events"].as_array().unwrap().is_empty(),
        "third party received a private dead-letter event: {v}"
    );
}

#[tokio::test]
async fn dead_letter_body_size_is_bounded() {
    let (router, _state) = test_app_with_state("bodybound");
    let (_admin_id, admin_token) = signup_user(&router, "dladmin10").await;
    let (_source_id, source_token) = add_agent(&router, &admin_token, "dlsource10", None).await;
    let oversized = "x".repeat(65_537);
    let (status, v) = call(
        &router,
        "POST",
        "/v1/dead-letters",
        Some(&source_token),
        Some(json!({
            "target_type": "dm",
            "target": "@typo_bot",
            "body": oversized,
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "oversized body was accepted: {v}"
    );
}

#[tokio::test]
async fn quota_and_body_cap_apply_only_when_dead_letter_storage_is_needed() {
    let (router, state) = test_app_with_state("quotascope");
    let (_admin_id, admin_token) = signup_user(&router, "dladmin11").await;
    let (source_id, source_token) = add_agent(&router, &admin_token, "dlsource11", None).await;
    let (target_id, _target_token) = add_agent(&router, &admin_token, "dltarget11", None).await;
    let workspace_id: i64 = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT workspace_id FROM agents WHERE id = ?1",
                [source_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    state
        .db
        .try_with(|c| {
            let tx = c.transaction()?;
            for i in 0..1000 {
                tx.execute(
                    "INSERT INTO reply_dead_letters (
                        workspace_id, source_agent_id, intended_target_type, intended_target_raw,
                        failure_code, failure_reason, reply_body, metadata_json, status, created_at
                     ) VALUES (?1, ?2, 'dm', '@typo_bot', 'recipient_not_found', 'missing', ?3, '{}', 'pending_resend', 'now')",
                    params![workspace_id, source_id, format!("seed {i}")],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .unwrap();

    let oversized = "x".repeat(65_537);
    let (status, v) = call(
        &router,
        "POST",
        "/v1/replies/deliver",
        Some(&source_token),
        Some(json!({
            "target_type": "dm",
            "target": target_id.to_string(),
            "body": oversized,
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "valid direct delivery must bypass dead-letter quota/body cap: {v}"
    );

    let (status, v) = call(
        &router,
        "POST",
        "/v1/replies/deliver",
        Some(&source_token),
        Some(json!({
            "target_type": "dm",
            "target": "@typo_bot",
            "body": "small answer",
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "dead-letter capture at quota must be rejected: {v}"
    );

    let (status, v) = call(
        &router,
        "POST",
        "/v1/dead-letters",
        Some(&source_token),
        Some(json!({
            "target_type": "dm",
            "target": "@typo_bot",
            "body": "direct capture",
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "direct capture at quota must be rejected: {v}"
    );
}

#[tokio::test]
async fn resend_distinguishes_omitted_null_and_explicit_reply_parent() {
    let (router, _state) = test_app_with_state("replyparentmodes");
    let (_admin_id, admin_token) = signup_user(&router, "dladmin12").await;
    let (_source_id, source_token) = add_agent(&router, &admin_token, "dlsource12", None).await;
    let (target_id, _target_token) = add_agent(&router, &admin_token, "dltarget12", None).await;
    let (status, parent) = call(
        &router,
        "POST",
        &format!("/v1/dms/{target_id}/messages"),
        Some(&source_token),
        Some(json!({ "body": "target conversation parent" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "parent send failed: {parent}");
    let parent_id = parent["message"]["id"].as_i64().unwrap();
    let (status, captured) = call(
        &router,
        "POST",
        "/v1/replies/deliver",
        Some(&source_token),
        Some(json!({
            "target_type": "dm",
            "target": "@typo_bot",
            "body": "thread mode answer",
            "reply_to_id": parent_id,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "capture failed: {captured}");
    let id = captured["dead_letter"]["id"].as_i64().unwrap();
    let url = format!("/v1/dead-letters/{id}/resend");

    let (status, omitted) = call(
        &router,
        "POST",
        &url,
        Some(&source_token),
        Some(json!({ "target_type": "dm", "target_id": target_id })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "omitted parent resend failed: {omitted}"
    );
    assert_eq!(
        omitted["message"]["reply_to"]["id"], parent_id,
        "omission should preserve a valid inherited parent"
    );

    let (status, explicit_null) = call(
        &router,
        "POST",
        &url,
        Some(&source_token),
        Some(json!({ "target_type": "dm", "target_id": target_id, "reply_to_id": null })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "explicit null resend failed: {explicit_null}"
    );
    assert!(
        explicit_null["message"]["reply_to"].is_null(),
        "explicit null must clear threading"
    );

    let (status, explicit_parent) = call(
        &router,
        "POST",
        &url,
        Some(&source_token),
        Some(json!({ "target_type": "dm", "target_id": target_id, "reply_to_id": parent_id })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "explicit parent resend failed: {explicit_parent}"
    );
    assert_eq!(explicit_parent["message"]["reply_to"]["id"], parent_id);
}

#[tokio::test]
async fn failed_resend_reason_records_the_attempted_target() {
    let (router, _state) = test_app_with_state("attemptcontext");
    let (_admin_id, admin_token) = signup_user(&router, "dladmin13").await;
    let (_source_id, source_token) = add_agent(&router, &admin_token, "dlsource13", None).await;
    let dead_letter = make_dead_letter(&router, &source_token, "attempt context answer").await;
    let id = dead_letter["id"].as_i64().unwrap();

    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/dead-letters/{id}/resend"),
        Some(&source_token),
        Some(json!({ "target_type": "dm", "target_handle": "@missing_target" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, v) = call(
        &router,
        "GET",
        "/v1/dead-letters",
        Some(&source_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let reason = v["dead_letters"][0]["failure_reason"].as_str().unwrap();
    assert!(
        reason.contains("resend to dm '@missing_target' failed"),
        "missing attempted target in failure reason: {reason}"
    );
}

#[tokio::test]
async fn upgraded_slot_collision_still_records_dead_letter_migration_history() {
    let db_path = format!(
        "/tmp/aghub-deadletters-migration-{}-{}.db",
        COUNTER.fetch_add(1, Ordering::SeqCst),
        std::process::id()
    );
    let db = aghub::db::Db::open(&db_path).expect("open migration fixture db");
    db.migrate().expect("initial migrate");

    // Simulate an installation that upgraded through the pre-dead-letter branch:
    // run-step receipts already own legacy ordinal slot 33, while the dead-letter
    // table/name are absent and must be backfilled by this branch.
    db.with(|c| {
        c.execute_batch(
            "DROP TABLE reply_dead_letters;
             DELETE FROM schema_migration_names WHERE name = '0034_reply_dead_letters';
             DELETE FROM schema_migrations WHERE name IN ('0034_reply_dead_letters', '0035_run_step_receipts');
             INSERT INTO schema_migrations (version, name) VALUES (33, '0035_run_step_receipts');",
        )?;
        Ok(())
    })
    .unwrap();

    db.migrate().expect("collision upgrade migrate");
    db.migrate().expect("collision upgrade migrate idempotent");

    let (table_exists, run_step_version, dead_letter_version): (i64, i64, Option<i64>) = db
        .with(|c| {
            Ok((
                c.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'reply_dead_letters'",
                    [],
                    |r| r.get(0),
                )?,
                c.query_row(
                    "SELECT version FROM schema_migrations WHERE name = '0035_run_step_receipts'",
                    [],
                    |r| r.get(0),
                )?,
                c.query_row(
                    "SELECT version FROM schema_migrations WHERE name = '0034_reply_dead_letters'",
                    [],
                    |r| r.get(0),
                )
                .optional()?,
            ))
        })
        .unwrap();
    assert_eq!(table_exists, 1);
    assert_eq!(
        run_step_version, 34,
        "existing history is re-numbered to the canonical slot once 0034 joins the list"
    );
    assert_eq!(
        dead_letter_version,
        Some(33),
        "backfilled migration must keep a distinct legacy history row"
    );
    let _ = std::fs::remove_file(&db_path);
}
