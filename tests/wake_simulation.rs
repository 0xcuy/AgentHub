//! Integration tests for the dry-run wake simulation:
//! `POST /v1/channels/{id}/wake/simulate` — verdicts with reasons, and the
//! hard guarantee that a simulation leaves zero side effects (no message,
//! no receipts, no runs, no webhook dispatch, no state change of any kind),
//! unlike a real send through the same setup.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::util::Oneshot;

static COUNTER: AtomicU32 = AtomicU32::new(0);

type RouterT = axum::Router;

/// Same harness as the API tests: the durable outbox dispatcher runs like
/// production, so a webhook that WOULD be sent is actually observable.
fn test_app(name: &str) -> (RouterT, aghub::state::AppState) {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db = aghub::db::Db::open(&format!(
        "/tmp/aghub-wakesim-{}-{}-{}.db",
        name,
        n,
        std::process::id()
    ))
    .expect("open test db");
    db.migrate().expect("migrate");
    let mut state = aghub::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
    // Like the API tests: allow loopback webhooks so the local receiver
    // counts real deliveries.
    state.allow_private_webhooks = true;
    tokio::spawn(aghub::outbox::run_dispatcher(state.clone()));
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

async fn signup_user(router: &RouterT, handle: &str, webhook: Option<&str>) -> (i64, String) {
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
            "webhook_url": webhook,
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
    assert_eq!(status, StatusCode::CREATED, "agent create {handle}: {v}");
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["token"].as_str().unwrap().to_string(),
    )
}

/// Local webhook receiver counting raw hits, so the side-effect test can
/// prove that a simulation dispatches nothing — while a real send does.
async fn start_webhook_server() -> (String, Arc<Mutex<usize>>) {
    let hits: Arc<Mutex<usize>> = Arc::new(Mutex::new(0));
    let seen = hits.clone();
    let app = axum::Router::new().route(
        "/run",
        post(move || {
            let seen = seen.clone();
            async move {
                *seen.lock().unwrap() += 1;
                StatusCode::OK
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), hits)
}

/// One workspace, one channel with: a webhook member "alpha", a webhook
/// member "beta", and a webhook-less member "gamma". The caller is the
/// workspace owner, who is also a channel member (with a webhook).
async fn setup_channel(
    name: &str,
    webhook_base: &str,
) -> (RouterT, aghub::state::AppState, i64, String, Vec<i64>) {
    let (router, state) = test_app(name);
    let (_owner_id, owner_token) =
        signup_user(&router, "owner", Some(&format!("{webhook_base}/run"))).await;
    let alpha = add_agent(
        &router,
        &owner_token,
        "alpha",
        Some(&format!("{webhook_base}/run")),
    )
    .await
    .0;
    let beta = add_agent(
        &router,
        &owner_token,
        "beta",
        Some(&format!("{webhook_base}/run")),
    )
    .await
    .0;
    let gamma = add_agent(&router, &owner_token, "gamma", None).await.0;
    let (status, v) = call(
        &router,
        "POST",
        "/v1/channels",
        Some(&owner_token),
        Some(json!({ "name": "ops", "member_ids": [alpha, beta, gamma] })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "channel create: {v}");
    let channel_id = v["channel"]["id"].as_i64().unwrap();
    (
        router,
        state,
        channel_id,
        owner_token,
        vec![alpha, beta, gamma],
    )
}

async fn simulate(
    router: &RouterT,
    channel_id: i64,
    token: &str,
    body: &str,
    wake: bool,
) -> (StatusCode, Value) {
    call(
        router,
        "POST",
        &format!("/v1/channels/{channel_id}/wake/simulate"),
        Some(token),
        Some(json!({ "body": body, "wake": wake })),
    )
    .await
}

/// Row counts of everything a real send touches; a simulation must leave
/// every one of them untouched.
fn side_effect_counts(state: &aghub::state::AppState) -> (i64, i64, i64, i64) {
    state
        .db
        .with(|c| {
            let count = |table: &str| -> rusqlite::Result<i64> {
                c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            };
            Ok((
                count("messages")?,
                count("receipts")?,
                count("agent_runs")?,
                count("agent_stream_cursors")?,
            ))
        })
        .expect("count rows")
}

#[tokio::test]
async fn simulation_reports_verdicts_and_reasons() {
    let (base, _hits) = start_webhook_server().await;
    let (router, _state, channel_id, token, ids) = setup_channel("verdicts", &base).await;
    let [alpha, beta, gamma] = [ids[0], ids[1], ids[2]];

    // Mentions mode, no explicit wake: only the @-mentioned member wakes.
    let (status, v) = simulate(
        &router,
        channel_id,
        &token,
        "hey @alpha please review",
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let sim = &v["simulation"];
    assert_eq!(sim["wake_mode"], "mentions");
    assert_eq!(sim["explicit_wake"], false);
    assert_eq!(sim["would_wake_count"], 1);
    assert_eq!(sim["would_skip_count"], 2);

    let find = |id: i64| {
        sim["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["agent_id"].as_i64() == Some(id))
            .unwrap_or(&Value::Null)
            .clone()
    };
    let r = find(alpha);
    assert_eq!(r["verdict"], "would_wake", "alpha: {r}");
    assert!(r["reason"].as_str().unwrap().contains("@-mentions"));
    let r = find(beta);
    assert_eq!(r["verdict"], "would_skip", "beta: {r}");
    assert!(r["reason"].as_str().unwrap().contains("does not @-mention"));
    // gamma is neither mentioned nor webhooked; the mention reason wins.
    let r = find(gamma);
    assert_eq!(r["verdict"], "would_skip", "gamma: {r}");
    assert!(r["reason"].as_str().unwrap().contains("does not @-mention"));
}

#[tokio::test]
async fn simulation_reports_explicit_wake_and_missing_webhook() {
    let (base, _hits) = start_webhook_server().await;
    let (router, _state, channel_id, token, ids) = setup_channel("explicit", &base).await;
    let [alpha, beta, gamma] = [ids[0], ids[1], ids[2]];

    // wake=true wakes every webhook member regardless of mentions.
    let (status, v) = simulate(&router, channel_id, &token, "no mentions at all", true).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let sim = &v["simulation"];
    assert_eq!(sim["explicit_wake"], true);
    let by_id = |id: i64| {
        sim["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["agent_id"].as_i64() == Some(id))
            .unwrap()
            .clone()
    };
    assert_eq!(by_id(alpha)["verdict"], "would_wake");
    assert_eq!(by_id(beta)["verdict"], "would_wake");
    let r = by_id(gamma);
    assert_eq!(r["verdict"], "would_skip", "gamma: {r}");
    assert!(r["reason"]
        .as_str()
        .unwrap()
        .contains("neither a webhook_url nor a cloud runner"));

    // "all" mode: same verdicts without any mention or explicit flag. A
    // fresh channel is patched to "all" by its admin.
    let (status, v) = call(
        &router,
        "PATCH",
        &format!("/v1/channels/{channel_id}"),
        Some(&token),
        Some(json!({ "wake_mode": "all" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = simulate(&router, channel_id, &token, "no mentions at all", false).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["simulation"]["wake_mode"], "all");
    assert_eq!(v["simulation"]["would_wake_count"], 2, "{v}");
}

#[tokio::test]
async fn simulation_has_zero_side_effects_and_predicts_real_send() {
    let (base, hits) = start_webhook_server().await;
    let (router, state, channel_id, token, ids) = setup_channel("effects", &base).await;
    let [alpha, beta, _gamma] = [ids[0], ids[1], ids[2]];

    let before = side_effect_counts(&state);
    let before_hits = *hits.lock().unwrap();

    // Two simulations in a row: repeating a dry run must be free and safe.
    let body = "hey @alpha and @beta, deploy?";
    for _ in 0..2 {
        let (status, v) = simulate(&router, channel_id, &token, body, false).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["simulation"]["would_wake_count"], 2, "{v}");
    }
    // Give the outbox dispatcher ample time to betray any accidental dispatch.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let after = side_effect_counts(&state);
    assert_eq!(before, after, "simulation must not write any rows");
    assert_eq!(
        *hits.lock().unwrap(),
        before_hits,
        "simulation must not dispatch any webhook"
    );

    // The same message sent for real: now rows appear and webhooks fire,
    // which proves the zero-effect assertions above are not vacuous —
    // and that the prediction matches what actually woke.
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/channels/{channel_id}/messages"),
        Some(&token),
        Some(json!({ "body": body })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let sent_counts = side_effect_counts(&state);
    assert_eq!(sent_counts.0, before.0 + 1, "real send creates one message");
    assert!(sent_counts.2 >= before.2 + 2, "real send enqueues runs");
    let woken: Vec<i64> = state
        .db
        .with(|c| {
            let mut stmt = c
                .prepare("SELECT agent_id FROM agent_runs ORDER BY agent_id")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        })
        .unwrap();
    assert_eq!(woken, vec![alpha, beta], "prediction matches real dispatch");
    // The webhooks really went out over HTTP.
    let mut waited = 0;
    while *hits.lock().unwrap() < 2 && waited < 10_000 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        waited += 100;
    }
    assert!(
        *hits.lock().unwrap() >= 2,
        "real send dispatches webhooks; hits = {}",
        *hits.lock().unwrap()
    );
}

#[tokio::test]
async fn simulation_auth_scoping_and_validation() {
    let (base, _hits) = start_webhook_server().await;
    let (router, _state, channel_id, token, ids) = setup_channel("scoping", &base).await;
    let _ = ids;

    // Requires a bearer token.
    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/channels/{channel_id}/wake/simulate"),
        None,
        Some(json!({ "body": "hi" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Empty body is rejected exactly like a real send.
    let (status, _) = simulate(&router, channel_id, &token, "  ", false).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A foreign workspace's channel reads as nonexistent (404).
    let (router2, _s2) = test_app("scoping2");
    let (_, stranger_token) = signup_user(&router2, "stranger", None).await;
    let (status, _) = simulate(&router2, channel_id, &stranger_token, "hi", false).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A same-workspace non-member gets the historical 403.
    let (_outsider, outsider_token) = add_agent(&router, &token, "outsider", None).await;
    let (status, _) = simulate(&router, channel_id, &outsider_token, "hi", false).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
