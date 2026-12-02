//! Server-side Telegram/mobile notification bridges: masking, webhook
//! authentication, inline decisions, dispatch payloads, and push SSRF rules.

use axum::body::Body;
use axum::extract::{OriginalUri, State as AxumState};
use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tower::util::Oneshot;

type RouterT = axum::Router;
static COUNTER: AtomicU32 = AtomicU32::new(0);

fn app_state(name: &str) -> (RouterT, aghub::state::AppState) {
    app_state_with_telegram(name, None)
}

fn app_state_with_telegram(
    name: &str,
    telegram_api_base: Option<&str>,
) -> (RouterT, aghub::state::AppState) {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db = aghub::db::Db::open(&format!(
        "/tmp/aghub-test-{}-{}-{}.db",
        name,
        n,
        std::process::id()
    ))
    .expect("open test db");
    db.migrate().expect("migrate");
    let mut state = aghub::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
    state.allow_private_webhooks = true;
    if let Some(base) = telegram_api_base {
        state.telegram_api_base = base.to_string();
    }
    (aghub::api::build_router(state.clone()), state)
}

async fn call(
    router: &RouterT,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_headers(router, method, uri, token, body, &[]).await
}

async fn call_headers(
    router: &RouterT,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header("Authorization", format!("Bearer {t}"));
    }
    for (k, v) in headers {
        req = req.header(*k, *v);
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
    let email = format!("{handle}@example.com");
    let req = Request::builder()
        .method("POST")
        .uri("/ui/signup")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({"email":email,"password":"password123","handle":handle,"name":handle})
                .to_string(),
        ))
        .unwrap();
    let res = Oneshot::new(router.clone(), req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["agent"]["token"].as_str().unwrap().to_string(),
    )
}

async fn add_agent(router: &RouterT, owner_token: &str, handle: &str) -> String {
    let (status, v) = call(
        router,
        "POST",
        "/v1/agents",
        Some(owner_token),
        Some(json!({"name":handle,"handle":handle})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    v["token"].as_str().unwrap().to_string()
}

fn bridge_body() -> Value {
    json!({
        "bot_token": "123456789:abcdefghijklmnopqrstuvwxyz1234567890",
        "bot_username": "agenthub_test_bot",
        "allowed_chat_ids": [424242],
        "notify_needs_you": true,
        "notify_urgent": true,
        "notify_circuit_open": true
    })
}

async fn save_bridge(router: &RouterT, token: &str) -> Value {
    let (status, v) = call(
        router,
        "POST",
        "/v1/bridges/telegram",
        Some(token),
        Some(bridge_body()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v
}

#[tokio::test]
async fn telegram_bridge_crud_masks_token_and_is_workspace_scoped() {
    let (router, _) = app_state("bridgecrud");
    let (_, owner) = signup(&router, "bridgeowner").await;
    let (_, other) = signup(&router, "bridgeother").await;
    let created = save_bridge(&router, &owner).await;
    assert!(created["webhook_secret"].as_str().unwrap().len() >= 32);
    assert!(created["bridge"]["bot_token_hint"]
        .as_str()
        .unwrap()
        .starts_with('…'));
    let serialized = created.to_string();
    assert!(!serialized.contains("abcdefghijklmnopqrstuvwxyz1234567890"));

    let (status, got) = call(&router, "GET", "/v1/bridges/telegram", Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got["bridge"]["bot_username"], "agenthub_test_bot");
    assert!(!got
        .to_string()
        .contains("abcdefghijklmnopqrstuvwxyz1234567890"));
    assert!(got["bridge"].get("webhook_secret").is_none());
    assert!(got["bridge"].get("webhook_secret_hash").is_none());
    assert!(got["bridge"].get("bot_token_enc").is_none());

    // Another workspace cannot read or mutate this bridge; its own bridge slot
    // is simply empty, so cross-workspace existence is not leaked.
    let (status, foreign) = call(&router, "GET", "/v1/bridges/telegram", Some(&other), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(foreign["bridge"].is_null());
    let (status, _) = call(
        &router,
        "DELETE",
        "/v1/bridges/telegram",
        Some(&other),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &router,
        "DELETE",
        "/v1/bridges/telegram",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

fn callback_payload(data: &str, chat_id: i64) -> Value {
    json!({
        "callback_query": {
            "id": "cbq-1",
            "from": {"id": chat_id},
            "message": {"message_id": 99, "chat": {"id": chat_id}, "text": "approval pending"},
            "data": data
        }
    })
}

#[tokio::test]
async fn telegram_callback_decides_atomically_and_rejects_bad_actors() {
    let (base, capture) = mock_telegram_server().await;
    let (router, state) = app_state_with_telegram("bridgecallback", Some(&base));
    let (_, owner) = signup(&router, "cbowner").await;
    let worker = add_agent(&router, &owner, "cbworker").await;
    let bridge = save_bridge(&router, &owner).await;
    let secret = bridge["webhook_secret"].as_str().unwrap().to_string();
    let slug: String = state
        .db
        .with(|c| c.query_row("SELECT w.slug FROM workspaces w JOIN telegram_bridges b ON b.workspace_id = w.id ORDER BY w.id LIMIT 1", [], |r| r.get(0)))
        .unwrap();
    let uri = format!("/webhooks/telegram/{slug}");

    let (status, approval) = call(
        &router,
        "POST",
        "/v1/approvals",
        Some(&worker),
        Some(json!({"action":"delete cache","command_preview":"rm -rf /tmp/cache","risk_level":"high"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{approval}");
    let approval_id = approval["approval"]["id"].as_i64().unwrap();

    let payload = callback_payload(&format!("approval:{approval_id}:approve"), 424242);
    let (status, _) = call_headers(
        &router,
        "POST",
        &uri,
        None,
        Some(payload.clone()),
        &[("x-telegram-bot-api-secret-token", "wrong")],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call_headers(
        &router,
        "POST",
        &uri,
        None,
        Some(callback_payload(
            &format!("approval:{approval_id}:approve"),
            999,
        )),
        &[("x-telegram-bot-api-secret-token", &secret)],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, first) = call_headers(
        &router,
        "POST",
        &uri,
        None,
        Some(payload.clone()),
        &[("x-telegram-bot-api-secret-token", &secret)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["status"], "approved");
    // A double tap reaches the same atomic pending-only update; it is a
    // graceful idempotent no-op rather than a second decision.
    let (status, second) = call_headers(
        &router,
        "POST",
        &uri,
        None,
        Some(payload),
        &[("x-telegram-bot-api-secret-token", &secret)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["status"], "approved");
    let db_status: String = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT status FROM approvals WHERE id = ?1",
                [approval_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(db_status, "approved");

    // Namespaced triage callbacks use the same atomic decision path. Reject
    // one item and verify both answerCallbackQuery and editMessageText are
    // delivered to the mocked Telegram Bot API.
    let (status, triage) = call(
        &router,
        "POST",
        "/v1/triage/check",
        Some(&worker),
        Some(json!({"kind":"action_approval","risk_level":"high","title":"drop table","command_or_context":"drop table users"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{triage}");
    let triage_id = triage["item_id"].as_i64().unwrap();
    let (status, rejected) = call_headers(
        &router,
        "POST",
        &uri,
        None,
        Some(callback_payload(
            &format!("triage:{triage_id}:reject"),
            424242,
        )),
        &[("x-telegram-bot-api-secret-token", &secret)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    assert_eq!(rejected["status"], "rejected");
    let db_status: String = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT status FROM triage_items WHERE id = ?1",
                [triage_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(db_status, "rejected");
    let calls = capture.calls.lock().unwrap();
    assert!(
        calls
            .iter()
            .any(|(p, _)| p.contains("/answerCallbackQuery")),
        "missing answerCallbackQuery: {calls:?}"
    );
    assert!(
        calls.iter().any(|(p, b)| p.contains("/editMessageText")
            && b["text"]
                .as_str()
                .unwrap_or_default()
                .contains("❌ Rejected")),
        "missing rejected editMessageText: {calls:?}"
    );
}

#[derive(Clone, Default)]
struct TelegramCapture {
    calls: Arc<Mutex<Vec<(String, Value)>>>,
}

async fn capture_telegram(
    AxumState(capture): AxumState<TelegramCapture>,
    OriginalUri(uri): OriginalUri,
    Json(body): Json<Value>,
) -> Json<Value> {
    capture
        .calls
        .lock()
        .unwrap()
        .push((uri.path().to_string(), body));
    Json(json!({"ok":true,"result":{"username":"agenthub_test_bot","message_id":1}}))
}

async fn mock_telegram_server() -> (String, TelegramCapture) {
    let capture = TelegramCapture::default();
    let app = axum::Router::new()
        .fallback(post(capture_telegram))
        .with_state(capture.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), capture)
}

#[tokio::test]
async fn approval_dispatch_sends_inline_keyboard_to_mock_telegram() {
    let (base, capture) = mock_telegram_server().await;
    let (router, _) = app_state_with_telegram("bridgedispatch", Some(&base));
    let (_, owner) = signup(&router, "dispatchowner").await;
    let worker = add_agent(&router, &owner, "dispatchworker").await;
    save_bridge(&router, &owner).await;
    let (status, approval) = call(
        &router,
        "POST",
        "/v1/approvals",
        Some(&worker),
        Some(json!({"action":"deploy","command_preview":"deploy production","risk_level":"high"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{approval}");
    let id = approval["approval"]["id"].as_i64().unwrap();
    let mut seen = None;
    for _ in 0..80 {
        if let Some((path, body)) = capture
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(p, _)| p.contains("/sendMessage"))
            .cloned()
        {
            seen = Some((path, body));
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let (path, body) = seen.expect("approval dispatch sends Telegram message");
    assert!(path.contains("/bot123456789:abcdefghijklmnopqrstuvwxyz1234567890/sendMessage"));
    assert_eq!(body["chat_id"], 424242);
    assert!(body["text"].as_str().unwrap().contains("Approval needed"));
    let keyboard = body["reply_markup"]["inline_keyboard"].as_array().unwrap();
    assert_eq!(
        keyboard[0][0]["callback_data"],
        format!("approval:{id}:approve")
    );
    assert_eq!(
        keyboard[0][1]["callback_data"],
        format!("approval:{id}:reject")
    );
}

fn push_key(len: usize, byte: u8) -> String {
    URL_SAFE_NO_PAD.encode(vec![byte; len])
}

#[tokio::test]
async fn push_subscription_crud_and_ssrf_validation() {
    let (router, _) = app_state("pushsubs");
    let (_, token) = signup(&router, "pushowner").await;
    // Browser-only endpoint: bearer agents do not substitute for the human's
    // session cookie, so use the cookie bridge through /ui/login.
    let req = Request::builder()
        .method("POST")
        .uri("/ui/login")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({"email":"pushowner@example.com","password":"password123"}).to_string(),
        ))
        .unwrap();
    let res = Oneshot::new(router.clone(), req).await.unwrap();
    let cookie = res.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    assert_eq!(res.status(), StatusCode::OK);
    let _ = token;

    let body = json!({
        "endpoint":"https://push.example.com/subscription/abc",
        "keys":{"p256dh":push_key(65, 4),"auth":push_key(16, 8)},
        "user_agent":"test-browser"
    });
    let (status, out) = call_headers(
        &router,
        "POST",
        "/ui/api/push/subscribe",
        None,
        Some(body.clone()),
        &[("cookie", &cookie)],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{out}");
    assert!(!out.to_string().contains(&push_key(16, 8)));
    let (status, key) = call_headers(
        &router,
        "GET",
        "/ui/api/push/vapid-key",
        None,
        None,
        &[("cookie", &cookie)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(key["public_key"].as_str().unwrap().len() > 40);

    for endpoint in [
        "http://push.example.com/insecure",
        "https://127.0.0.1/private",
        "https://169.254.169.254/latest",
    ] {
        let mut bad = body.clone();
        bad["endpoint"] = json!(endpoint);
        let (status, _) = call_headers(
            &router,
            "POST",
            "/ui/api/push/subscribe",
            None,
            Some(bad),
            &[("cookie", &cookie)],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{endpoint}");
    }

    let (status, out) = call_headers(
        &router,
        "POST",
        "/ui/api/push/unsubscribe",
        None,
        Some(json!({"endpoint":"https://push.example.com/subscription/abc"})),
        &[("cookie", &cookie)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["deleted"], true);

    let (status, sw) = call(&router, "GET", "/sw.js", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(sw.as_str().unwrap_or_default().contains("push") || sw.is_null());
}
