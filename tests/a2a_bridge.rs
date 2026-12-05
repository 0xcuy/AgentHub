//! Integration tests for the Agent2Agent bridge (migration 0025).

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
        "/tmp/aghub-a2a-test-{}-{}-{}.db",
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

fn rpc(method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": format!("test-{method}"),
        "method": method,
        "params": params,
    })
}

fn send_message(text: &str) -> Value {
    rpc(
        "message/send",
        json!({
            "message": {
                "role": "user",
                "parts": [{ "kind": "text", "text": text }],
            }
        }),
    )
}

async fn create_a2a_task(router: &RouterT, caller: &str, target_handle: &str, text: &str) -> Value {
    let (status, v) = call(
        router,
        "POST",
        &format!("/v1/a2a/agents/{target_handle}"),
        Some(caller),
        Some(send_message(text)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "A2A RPC HTTP status: {v}");
    assert!(v.get("error").is_none(), "A2A send error: {v}");
    v["result"].clone()
}

#[tokio::test]
async fn gateway_card_public_and_agent_card_workspace_scoped() {
    let app = test_app("cards");
    let (_owner_id, owner) = signup(&app, "a2a-owner").await;
    let (target_id, target) = add_agent(&app, &owner, "a2a-target").await;
    let (_outsider_id, outsider) = signup(&app, "a2a-outside").await;

    let (status, card) = call(&app, "GET", "/.well-known/agent.json", None, None).await;
    assert_eq!(status, StatusCode::OK, "gateway card: {card}");
    assert_eq!(card["name"], "SIERA AgentHub A2A Gateway");
    assert_eq!(card["capabilities"]["pushNotifications"], true);
    assert_eq!(card["authentication"]["schemes"][0], "Bearer");
    assert!(card["url"].as_str().unwrap().ends_with("/v1/a2a/rpc"));
    assert!(
        !card.to_string().contains("a2a-target"),
        "public card leaked tenant data"
    );

    let (status, _) = call(
        &app,
        "GET",
        "/v1/a2a/agents/a2a-target/agent.json",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "card must be opt-in before discovery"
    );

    let (status, v) = call(
        &app,
        "PUT",
        &format!("/v1/a2a/agents/{target_id}/card"),
        Some(&target),
        Some(json!({
            "description": "Rust systems and protocol implementation agent",
            "discoverable": true,
            "skills": [
                { "id": "rust-systems", "name": "Rust systems", "description": "Builds Rust protocol infrastructure" }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "card update: {v}");
    assert_eq!(v["config"]["discoverable"], true);

    let (status, card) = call(
        &app,
        "GET",
        "/v1/a2a/agents/a2a-target/agent.json",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "discoverable card: {card}");
    assert_eq!(card["name"], "a2a-target");
    assert!(card["url"]
        .as_str()
        .unwrap()
        .ends_with("/v1/a2a/agents/a2a-target"));
    assert_eq!(card["skills"][0]["id"], "rust-systems");

    let (status, _) = call(
        &app,
        "GET",
        "/v1/a2a/agents/a2a-target/agent.json",
        Some(&outsider),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "cross-workspace card must be hidden"
    );
}

/// Decode the `x` field of the JWKS entry into the raw Ed25519 public key.
fn jwks_public_key(jwks: &Value) -> Vec<u8> {
    use base64::Engine;
    let entry = &jwks["keys"][0];
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(entry["x"].as_str().expect("jwks x field"))
        .expect("jwks x is base64url")
}

/// Decode the signature entry's protected header.
fn protected_header(card: &Value) -> Value {
    use base64::Engine;
    let protected = card["signatures"][0]["protected"]
        .as_str()
        .expect("signature protected header");
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(protected)
        .expect("protected header is base64url");
    serde_json::from_slice(&raw).expect("protected header is JSON")
}

#[tokio::test]
async fn signed_agent_cards_verify_against_the_public_jwks() {
    let app = test_app("signed-cards");
    let (_owner_id, owner) = signup(&app, "a2a-sig-owner").await;
    let (target_id, target) = add_agent(&app, &owner, "a2a-sig-target").await;

    // The JWKS is public and exposes only the Ed25519 verification key.
    let (status, jwks) = call(&app, "GET", "/v1/a2a/jwks.json", None, None).await;
    assert_eq!(status, StatusCode::OK, "jwks: {jwks}");
    let entry = &jwks["keys"][0];
    assert_eq!(entry["kty"], "OKP");
    assert_eq!(entry["crv"], "Ed25519");
    assert_eq!(entry["alg"], "EdDSA");
    assert_eq!(entry["use"], "sig");
    let public = jwks_public_key(&jwks);
    assert_eq!(public.len(), 32, "Ed25519 public key is 32 bytes");

    // The gateway card declares its v1.0 interface and carries a signature
    // that verifies with that key.
    let (status, card) = call(&app, "GET", "/.well-known/agent.json", None, None).await;
    assert_eq!(status, StatusCode::OK, "gateway card: {card}");
    assert_eq!(card["version"], "1.0.0");
    assert_eq!(card["supportedInterfaces"][0]["protocolBinding"], "JSONRPC");
    assert!(
        card["supportedInterfaces"][0]["url"]
            .as_str()
            .expect("interface url")
            .ends_with("/v1/a2a/rpc"),
        "interface url points at the JSON-RPC endpoint: {card}"
    );
    let header = protected_header(&card);
    assert_eq!(header["alg"], "EdDSA");
    assert_eq!(header["kid"], entry["kid"], "kid matches the JWKS entry");
    assert!(
        header["jku"]
            .as_str()
            .expect("jku header")
            .ends_with("/v1/a2a/jwks.json"),
        "jku points at the public JWKS: {header}"
    );
    aghub::api::a2a_signing::verify_card_signature(&card, &public)
        .expect("gateway card verifies with the hub public key");

    // Tampering the declared interface (what a v1.0 client connects to)
    // breaks verification, so the signature covers the routing data.
    let mut hijacked = card.clone();
    hijacked["supportedInterfaces"][0]["url"] = json!("https://evil.example.com/a2a");
    assert!(
        aghub::api::a2a_signing::verify_card_signature(&hijacked, &public).is_err(),
        "a rewritten supportedInterfaces entry must fail verification"
    );

    // A tampered card no longer verifies.
    let mut tampered = card.clone();
    tampered["description"] = json!("tampered description");
    let err = aghub::api::a2a_signing::verify_card_signature(&tampered, &public)
        .expect_err("tampered card must fail verification");
    assert!(err.contains("signature mismatch"), "{err}");

    // A legacy unsigned card is rejected by verification (receivers treat it
    // as unverified rather than failing to parse it).
    let mut legacy = card.clone();
    legacy["signatures"] = json!([]);
    let err = aghub::api::a2a_signing::verify_card_signature(&legacy, &public)
        .expect_err("unsigned card must not verify");
    assert!(err.contains("no signatures"), "{err}");

    // Discoverable agent cards are signed with the same key.
    let (status, v) = call(
        &app,
        "PUT",
        &format!("/v1/a2a/agents/{target_id}/card"),
        Some(&target),
        Some(json!({
            "description": "Rust systems and protocol implementation agent",
            "discoverable": true,
            "skills": [
                { "id": "rust-systems", "name": "Rust systems", "description": "Builds Rust protocol infrastructure" }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "card update: {v}");
    let (status, agent_card) = call(
        &app,
        "GET",
        "/v1/a2a/agents/a2a-sig-target/agent.json",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "agent card: {agent_card}");
    let header = protected_header(&agent_card);
    assert_eq!(header["kid"], entry["kid"], "agent card kid matches JWKS");
    aghub::api::a2a_signing::verify_card_signature(&agent_card, &public)
        .expect("agent card verifies with the hub public key");

    // Tampering the served card (e.g. after a man-in-the-middle rewrite)
    // breaks verification the same way.
    let mut tampered = agent_card.clone();
    tampered["skills"][0]["name"] = json!("Skill you can trust");
    assert!(
        aghub::api::a2a_signing::verify_card_signature(&tampered, &public).is_err(),
        "tampered agent card must fail verification"
    );
}

#[tokio::test]
async fn message_send_creates_dm_task_and_syncs_completion() {
    let app = test_app("sendSync");
    let (_owner_id, owner) = signup(&app, "a2a-sync-owner").await;
    let (_caller_id, caller) = add_agent(&app, &owner, "a2a-caller").await;
    let (target_id, target) = add_agent(&app, &owner, "a2a-worker").await;
    let (_outsider_id, outsider) = add_agent(&app, &owner, "a2a-outsider").await;

    let task = create_a2a_task(
        &app,
        &caller,
        "a2a-worker",
        "Review the protocol bridge implementation",
    )
    .await;
    assert_eq!(task["status"]["state"], "submitted");
    assert!(task["id"].as_str().unwrap().len() >= 32);
    assert!(task["contextId"].as_str().unwrap().len() >= 32);
    assert_eq!(
        task["history"][0]["parts"][0]["text"],
        "Review the protocol bridge implementation"
    );
    let hub_task_id = task["metadata"]["hubTaskId"].as_i64().unwrap();
    let dm_id = task["metadata"]["dmMessageId"].as_i64().unwrap();
    assert!(hub_task_id > 0);
    assert!(dm_id > 0);

    let (status, dms) = call(
        &app,
        "GET",
        &format!(
            "/v1/dms/{}/messages",
            task["metadata"]["callerAgentId"].as_i64().unwrap()
        ),
        Some(&target),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "target can read DM: {dms}");
    assert_eq!(
        dms["messages"][0]["body"],
        "Review the protocol bridge implementation"
    );

    let (status, tasks) = call(&app, "GET", "/v1/tasks", Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(tasks["tasks"][0]["id"], hub_task_id);
    assert_eq!(tasks["tasks"][0]["assigned_to"], target_id);
    assert_eq!(tasks["tasks"][0]["status"], "open");
    assert!(
        !tasks["tasks"][0]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("Review the protocol bridge implementation"),
        "A2A task description leaks private request text"
    );

    let (status, outsider_tasks) = call(&app, "GET", "/v1/tasks", Some(&outsider), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !outsider_tasks["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == hub_task_id),
        "A2A-linked task visible to nonparticipant"
    );
    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{hub_task_id}/claim"),
        Some(&outsider),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "outsider must not steal targeted assignment"
    );

    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{hub_task_id}/claim"),
        Some(&target),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "claim: {v}");
    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{hub_task_id}/complete"),
        Some(&target),
        Some(json!({ "proof_summary": "A2A bridge reviewed and tests passed" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "complete: {v}");

    let (status, v) = call(
        &app,
        "POST",
        "/v1/a2a/rpc",
        Some(&caller),
        Some(rpc("tasks/get", json!({ "id": task["id"] }))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tasks/get HTTP: {v}");
    assert!(v.get("error").is_none(), "tasks/get error: {v}");
    assert_eq!(v["result"]["status"]["state"], "completed");
    assert_eq!(
        v["result"]["artifacts"][0]["parts"][0]["text"],
        "A2A bridge reviewed and tests passed"
    );
}

#[tokio::test]
async fn high_risk_message_is_gated_then_approval_dispatches() {
    let app = test_app("riskGate");
    let (_owner_id, owner) = signup(&app, "a2a-risk-owner").await;
    let (caller_id, caller) = add_agent(&app, &owner, "a2a-risk-caller").await;
    let (_target_id, target) = add_agent(&app, &owner, "a2a-risk-worker").await;

    let task = create_a2a_task(
        &app,
        &caller,
        "a2a-risk-worker",
        "Please run rm -rf /tmp/a2a-danger after review",
    )
    .await;
    assert_eq!(task["status"]["state"], "input-required");
    let triage_id = task["metadata"]["triageItemId"].as_i64().unwrap();
    assert!(triage_id > 0);
    assert!(
        task["metadata"]["hubTaskId"].is_null(),
        "gated task must not dispatch early"
    );

    let (status, dms) = call(
        &app,
        "GET",
        &format!("/v1/dms/{caller_id}/messages"),
        Some(&target),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        dms["messages"].as_array().unwrap().len(),
        0,
        "risky DM sent before approval"
    );

    let (status, queue) = call(
        &app,
        "GET",
        "/v1/triage/queue?status=pending",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(queue["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["id"] == triage_id));

    let (status, v) = call(
        &app,
        "POST",
        &format!("/v1/triage/{triage_id}/decide"),
        Some(&owner),
        Some(json!({ "status": "approved", "decision_note": "approved for isolated /tmp path" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "triage approve: {v}");

    let (status, v) = call(
        &app,
        "POST",
        "/v1/a2a/rpc",
        Some(&caller),
        Some(rpc("tasks/get", json!({ "id": task["id"] }))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        v["result"]["status"]["state"], "submitted",
        "approval did not dispatch: {v}"
    );
    assert!(v["result"]["metadata"]["hubTaskId"].is_i64());
    assert!(v["result"]["metadata"]["dmMessageId"].is_i64());

    let (status, dms) = call(
        &app,
        "GET",
        &format!("/v1/dms/{caller_id}/messages"),
        Some(&target),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        dms["messages"].as_array().unwrap().len(),
        1,
        "approved task did not create DM"
    );
    let hub_task_id = v["result"]["metadata"]["hubTaskId"].as_i64().unwrap();
    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{hub_task_id}/claim"),
        Some(&target),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{hub_task_id}/complete"),
        Some(&target),
        Some(json!({ "proof_summary": "approved work proof" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, completed) = call(
        &app,
        "POST",
        "/v1/a2a/rpc",
        Some(&caller),
        Some(rpc("tasks/get", json!({ "id": task["id"] }))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(completed["result"]["status"]["state"], "completed");
    assert_eq!(
        completed["result"]["artifacts"][0]["parts"][0]["text"],
        "approved work proof"
    );

    // A rejected approval becomes a failed A2A task instead of dispatching.
    let rejected = create_a2a_task(
        &app,
        &caller,
        "a2a-risk-worker",
        "Please systemctl restart production",
    )
    .await;
    let rejected_triage = rejected["metadata"]["triageItemId"].as_i64().unwrap();
    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/triage/{rejected_triage}/decide"),
        Some(&owner),
        Some(json!({ "status": "rejected", "decision_note": "too risky" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, v) = call(
        &app,
        "POST",
        "/v1/a2a/rpc",
        Some(&caller),
        Some(rpc("tasks/get", json!({ "id": rejected["id"] }))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["result"]["status"]["state"], "failed");
}

#[tokio::test]
async fn circuit_open_rejects_message_send_with_structured_error() {
    let app = test_app("circuit");
    let (_owner_id, owner) = signup(&app, "a2a-circuit-owner").await;
    let (_caller_id, caller) = add_agent(&app, &owner, "a2a-circuit-caller").await;
    let (target_id, target) = add_agent(&app, &owner, "a2a-circuit-worker").await;

    let (status, v) = call(
        &app,
        "PUT",
        &format!("/v1/agents/{target_id}/budget"),
        Some(&owner),
        Some(json!({ "daily_budget_usd": 0.0, "max_repeated_errors": 3 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "set budget: {v}");
    let (status, v) = call(
        &app,
        "POST",
        "/v1/usage/report",
        Some(&target),
        Some(json!({ "model": "test-model", "input_tokens": 1, "output_tokens": 1, "cost_usd": 0.01 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "usage report: {v}");
    assert_eq!(v["circuit_state"], "open");

    let (status, v) = call(
        &app,
        "POST",
        "/v1/a2a/agents/a2a-circuit-worker",
        Some(&caller),
        Some(send_message("safe ordinary question")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["error"]["code"], -32010, "expected circuit error: {v}");
    assert_eq!(v["error"]["message"], "circuit_breaker_open");
    assert_eq!(v["error"]["data"]["code"], "circuit_breaker_open");
    assert_eq!(v["error"]["data"]["circuit_owner"], "target");
}

#[tokio::test]
async fn push_config_rejects_ssrf_and_never_leaks_token() {
    let app = test_app("pushcfg");
    let old_flag = std::env::var("AGHUB_ALLOW_PRIVATE_WEBHOOKS").ok();
    std::env::remove_var("AGHUB_ALLOW_PRIVATE_WEBHOOKS");
    let (_owner_id, owner) = signup(&app, "a2a-push-owner").await;
    let (_caller_id, caller) = add_agent(&app, &owner, "a2a-push-caller").await;
    let (_target_id, _target) = add_agent(&app, &owner, "a2a-push-worker").await;
    let task = create_a2a_task(&app, &caller, "a2a-push-worker", "safe push config test").await;

    for bad in [
        "http://169.254.169.254/latest/meta-data",
        "http://127.0.0.1:8080/hook",
    ] {
        let (status, v) = call(
            &app,
            "POST",
            "/v1/a2a/rpc",
            Some(&caller),
            Some(rpc(
                "tasks/pushNotificationConfig/set",
                json!({
                    "id": task["id"],
                    "pushNotificationConfig": { "url": bad, "token": "secret-hook-token" }
                }),
            )),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["error"]["code"], -32011, "SSRF URL accepted {bad}: {v}");
        assert_eq!(v["error"]["data"]["code"], "invalid_webhook_url");
    }

    // A receiver need not exist in DNS yet; setup often happens before the
    // receiver starts. Delivery still validates and pins DNS at send time.
    let (status, v) = call(
        &app,
        "POST",
        "/v1/a2a/rpc",
        Some(&caller),
        Some(rpc(
            "tasks/pushNotificationConfig/set",
            json!({
                "id": task["id"],
                "pushNotificationConfig": { "url": "https://receiver-not-started.invalid/hook" }
            }),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        v.get("error").is_none(),
        "not-yet-resolvable receiver rejected: {v}"
    );

    let (status, v) = call(
        &app,
        "POST",
        "/v1/a2a/rpc",
        Some(&caller),
        Some(rpc(
            "tasks/pushNotificationConfig/set",
            json!({
                "id": task["id"],
                "pushNotificationConfig": { "url": "https://8.8.8.8/a2a-push", "token": "secret-hook-token" }
            }),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(v.get("error").is_none(), "valid push config rejected: {v}");
    assert_eq!(v["result"]["pushNotificationConfig"]["hasToken"], true);
    assert_eq!(
        v["result"]["pushNotificationConfig"]["reachability"],
        "unverified-at-setup"
    );
    assert!(!v.to_string().contains("secret-hook-token"));

    let (status, v) = call(
        &app,
        "POST",
        "/v1/a2a/rpc",
        Some(&caller),
        Some(rpc(
            "tasks/pushNotificationConfig/get",
            json!({ "id": task["id"] }),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        v["result"]["pushNotificationConfig"]["url"],
        "https://8.8.8.8/a2a-push"
    );
    assert_eq!(v["result"]["pushNotificationConfig"]["hasToken"], true);
    assert_eq!(v["result"]["pushNotificationConfig"]["tokenMasked"], true);
    assert_eq!(
        v["result"]["pushNotificationConfig"]["lastDeliveryError"],
        Value::Null
    );
    assert_eq!(
        v["result"]["pushNotificationConfig"]["lastDeliveryAt"],
        Value::Null
    );
    assert_eq!(
        v["result"]["pushNotificationConfig"]["lastDeliveryOutcome"],
        Value::Null
    );
    assert!(
        !v.to_string().contains("secret-hook-token"),
        "token leaked in get: {v}"
    );

    if let Some(value) = old_flag {
        std::env::set_var("AGHUB_ALLOW_PRIVATE_WEBHOOKS", value);
    }
}

#[tokio::test]
async fn cancel_and_standard_json_rpc_errors() {
    let app = test_app("rpcErrors");
    let (_owner_id, owner) = signup(&app, "a2a-error-owner").await;
    let (_caller_id, caller) = add_agent(&app, &owner, "a2a-error-caller").await;
    let (_target_id, _target) = add_agent(&app, &owner, "a2a-error-worker").await;
    let task = create_a2a_task(&app, &caller, "a2a-error-worker", "safe cancel test").await;
    let hub_task_id = task["metadata"]["hubTaskId"].as_i64().unwrap();
    let (_outsider_id, outsider) = add_agent(&app, &owner, "a2a-error-outsider").await;

    let (status, v) = call(
        &app,
        "POST",
        "/v1/a2a/rpc",
        Some(&outsider),
        Some(rpc("tasks/get", json!({ "id": task["id"] }))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["error"]["code"], -32004, "outsider response: {v}");

    let (status, v) = call(
        &app,
        "POST",
        "/v1/a2a/rpc",
        Some(&caller),
        Some(rpc("tasks/cancel", json!({ "id": task["id"] }))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        v["result"]["status"]["state"], "canceled",
        "cancel failed: {v}"
    );

    let (status, tasks) = call(&app, "GET", "/v1/tasks", Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK);
    let hub = tasks["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == hub_task_id)
        .unwrap();
    assert_eq!(hub["status"], "blocked");

    let finished = create_a2a_task(
        &app,
        &caller,
        "a2a-error-worker",
        "safe finish before cancel",
    )
    .await;
    let finished_hub = finished["metadata"]["hubTaskId"].as_i64().unwrap();
    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{finished_hub}/claim"),
        Some(&_target),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/tasks/{finished_hub}/complete"),
        Some(&_target),
        Some(json!({ "proof_summary": "finished proof" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, v) = call(
        &app,
        "POST",
        "/v1/a2a/rpc",
        Some(&caller),
        Some(rpc("tasks/cancel", json!({ "id": finished["id"] }))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["error"]["code"], -32002, "completed cancel: {v}");

    let (status, v) = call(
        &app,
        "POST",
        "/v1/a2a/rpc",
        Some(&caller),
        Some(rpc("unknown/method", json!({}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["error"]["code"], -32601);

    let (status, v) = call(
        &app,
        "POST",
        "/v1/a2a/rpc",
        Some(&caller),
        Some(rpc("tasks/get", json!({}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["error"]["code"], -32602);
}

#[tokio::test]
async fn destructive_command_variants_are_gated() {
    let app = test_app("riskVariants");
    let (_owner_id, owner) = signup(&app, "a2a-variant-owner").await;
    let (_caller_id, caller) = add_agent(&app, &owner, "a2a-variant-caller").await;
    let (_target_id, _target) = add_agent(&app, &owner, "a2a-variant-worker").await;

    for command in [
        "rm -fr /tmp/a2a-danger",
        "rm -r -f /tmp/a2a-danger",
        "rm --recursive --force /tmp/a2a-danger",
        "git push origin +main",
        "git push --force-with-lease",
        "echo $(rm -rf /tmp/a2a-danger)",
        "rm -rf</tmp/a2a-input",
        "rm -r$force /tmp/a2a-danger",
    ] {
        let task = create_a2a_task(&app, &caller, "a2a-variant-worker", command).await;
        assert_eq!(
            task["status"]["state"], "input-required",
            "variant bypassed human review: {command}: {task}"
        );
        assert!(task["metadata"]["triageItemId"].as_i64().unwrap() > 0);
    }
}

async fn publish_card(
    router: &RouterT,
    token: &str,
    agent_id: i64,
    description: &str,
    skills: Value,
) {
    let (status, v) = call(
        router,
        "PUT",
        &format!("/v1/a2a/agents/{agent_id}/card"),
        Some(token),
        Some(json!({
            "description": description,
            "discoverable": true,
            "skills": skills,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "card update: {v}");
}

fn registry_handles(v: &Value) -> Vec<String> {
    v["registry"]["agents"]
        .as_array()
        .map(|agents| {
            agents
                .iter()
                .map(|a| a["handle"].as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn registry_lists_only_discoverable_agents_in_the_callers_workspace() {
    let app = test_app("registryScope");
    let (_owner_id, owner) = signup(&app, "reg-owner").await;
    let (shown_id, shown) = add_agent(&app, &owner, "reg-shown").await;
    let (hidden_id, hidden) = add_agent(&app, &owner, "reg-hidden").await;
    publish_card(
        &app,
        &shown,
        shown_id,
        "Rust systems and protocol implementation agent",
        json!([
            { "id": "rust-systems", "name": "Rust systems", "tags": ["backend", "rust"] }
        ]),
    )
    .await;
    let (status, v) = call(
        &app,
        "PUT",
        &format!("/v1/a2a/agents/{hidden_id}/card"),
        Some(&hidden),
        Some(json!({ "description": "hidden", "discoverable": false, "skills": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");

    let (_other_owner, outsider) = signup(&app, "reg-outsider").await;
    let (other_id, other) = add_agent(&app, &outsider, "reg-other").await;
    publish_card(
        &app,
        &other,
        other_id,
        "Python data pipelines agent",
        json!([{ "id": "python-data", "name": "Python data", "tags": ["data"] }]),
    )
    .await;

    let (status, v) = call(&app, "GET", "/v1/a2a/registry", Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK, "registry: {v}");
    assert_eq!(v["registry"]["count"], 1, "only opt-in agents: {v}");
    assert_eq!(registry_handles(&v), vec!["reg-shown"]);
    let entry = &v["registry"]["agents"][0];
    assert_eq!(entry["name"], "reg-shown");
    assert_eq!(
        entry["description"],
        "Rust systems and protocol implementation agent"
    );
    assert!(entry["card_url"]
        .as_str()
        .unwrap()
        .ends_with("/v1/a2a/agents/reg-shown/agent.json"));
    assert_eq!(entry["skills"][0]["id"], "rust-systems");
    assert_eq!(entry["skills"][0]["tags"][0], "backend");

    let (status, v) = call(&app, "GET", "/v1/a2a/registry", Some(&outsider), None).await;
    assert_eq!(status, StatusCode::OK, "outsider registry: {v}");
    assert_eq!(
        registry_handles(&v),
        vec!["reg-other"],
        "cross-workspace agents must not leak: {v}"
    );

    let (status, _) = call(&app, "GET", "/v1/a2a/registry", None, None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "registry requires an agent token"
    );
}

#[tokio::test]
async fn registry_filters_by_skill_tag_text_and_limit() {
    let app = test_app("registryFilters");
    let (_owner_id, owner) = signup(&app, "regfilter-owner").await;
    let (rust_id, rust) = add_agent(&app, &owner, "reg-rust").await;
    let (py_id, py) = add_agent(&app, &owner, "reg-python").await;
    publish_card(
        &app,
        &rust,
        rust_id,
        "Rust systems and protocol work",
        json!([{ "id": "rust-systems", "name": "Rust systems", "tags": ["backend", "rust"] }]),
    )
    .await;
    publish_card(
        &app,
        &py,
        py_id,
        "Python data pipelines",
        json!([{ "id": "python-data", "name": "Python data", "tags": ["data"] }]),
    )
    .await;

    let cases = [
        ("?skill=rust", vec!["reg-rust"]),
        ("?skill=PYTHON", vec!["reg-python"]),
        ("?tag=backend", vec!["reg-rust"]),
        ("?tag=missing", vec![]),
        ("?q=protocol", vec!["reg-rust"]),
        ("?q=DATA", vec!["reg-python"]),
        ("?skill=nope", vec![]),
        ("?limit=1", vec!["reg-python"]),
        ("?skill=rust&tag=backend", vec!["reg-rust"]),
    ];
    for (query, expected) in cases {
        let (status, v) = call(
            &app,
            "GET",
            &format!("/v1/a2a/registry{query}"),
            Some(&owner),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{query}: {v}");
        assert_eq!(registry_handles(&v), expected, "filter {query}: {v}");
        assert_eq!(v["registry"]["count"], expected.len(), "count {query}: {v}");
    }
}
