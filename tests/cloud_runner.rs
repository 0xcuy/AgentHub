use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tower::util::Oneshot;

static COUNTER: AtomicU32 = AtomicU32::new(0);
type RouterT = axum::Router;

fn test_state(name: &str) -> (RouterT, aghub::state::AppState) {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db = aghub::db::Db::open(&format!(
        "/tmp/aghub-test-cloud-{name}-{n}-{}.db",
        std::process::id()
    ))
    .expect("open test db");
    db.migrate().expect("migrate");
    let mut state = aghub::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
    state.allow_private_webhooks = true;
    // No background dispatcher: each test drives the outbox explicitly.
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
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "signup failed: {v}");
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["agent"]["token"].as_str().unwrap().to_string(),
    )
}

async fn start_openai_mock(reply: &'static str) -> (String, Arc<Mutex<Vec<Value>>>) {
    let hits = Arc::new(Mutex::new(Vec::new()));
    let seen = hits.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: axum::http::HeaderMap, body: String| {
            let seen = seen.clone();
            async move {
                let mut v: Value = serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
                v["_authorization"] = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string)
                    .into();
                seen.lock().unwrap().push(v);
                axum::Json(json!({
                    "id": "chatcmpl-test",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": reply}}],
                    "usage": {"prompt_tokens": 123, "completion_tokens": 17, "prompt_tokens_details": {"cached_tokens": 3}}
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), hits)
}

async fn create_provider(router: &RouterT, token: &str, base: &str) -> i64 {
    let (status, v) = call(
        router,
        "POST",
        "/v1/providers",
        Some(token),
        Some(json!({
            "provider": "custom",
            "label": "local mock",
            "base_url": format!("{base}/v1"),
            "api_key": "sk-local-test-secret",
            "default_model": "mock-model",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "provider create failed: {v}");
    assert!(!v.to_string().contains("sk-local-test-secret"));
    assert!(v
        .get("provider")
        .and_then(|p| p.get("encrypted_api_key"))
        .is_none());
    v["provider"]["id"].as_i64().unwrap()
}

async fn create_cloud_agent(
    router: &RouterT,
    token: &str,
    handle: &str,
    provider_id: i64,
) -> (i64, String) {
    let (status, v) = call(
        router,
        "POST",
        "/v1/agents",
        Some(token),
        Some(json!({
            "name": handle,
            "handle": handle,
            "runner_mode": "cloud",
            "provider_id": provider_id,
            "model": "mock-model",
            "system_prompt": format!("You are {handle}. Reply briefly."),
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "cloud agent create failed: {v}"
    );
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["token"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn provider_crud_is_admin_scoped_encrypted_and_cross_tenant_safe() {
    let (router, state) = test_state("provider-security");
    let (_owner1, token1) = signup(&router, "ownerone").await;
    let (_owner2, token2) = signup(&router, "ownertwo").await;
    let (base, _hits) = start_openai_mock("ok").await;
    let provider_id = create_provider(&router, &token1, &base).await;

    let ciphertext: String = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT encrypted_api_key FROM workspace_llm_providers WHERE id = ?1",
                [provider_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(ciphertext.starts_with("v1:"));
    assert!(!ciphertext.contains("sk-local-test-secret"));

    let (status, listed) = call(&router, "GET", "/v1/providers", Some(&token1), None).await;
    assert_eq!(status, StatusCode::OK);
    let rendered = listed.to_string();
    assert!(!rendered.contains("sk-local-test-secret"));
    assert!(!rendered.contains("encrypted_api_key"));
    assert!(rendered.contains("••••cret"));

    let (status, export) = call(&router, "GET", "/v1/me/export", Some(&token1), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!export.to_string().contains("sk-local-test-secret"));
    assert!(!export.to_string().contains("encrypted_api_key"));

    let (status, test) = call(
        &router,
        "POST",
        &format!("/v1/providers/{provider_id}/test"),
        Some(&token1),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(test["ok"], true, "provider test failed: {test}");
    assert!(!test.to_string().contains("sk-local-test-secret"));

    let (status, foreign_list) = call(&router, "GET", "/v1/providers", Some(&token2), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(foreign_list["providers"].as_array().unwrap().len(), 0);
    let (status, _) = call(
        &router,
        "DELETE",
        &format!("/v1/providers/{provider_id}"),
        Some(&token2),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "cross-workspace provider must be invisible"
    );
    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/providers/{provider_id}/test"),
        Some(&token2),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A delegated non-owner agent cannot read or mutate provider credentials.
    let (status, v) = call(
        &router,
        "POST",
        "/v1/agents",
        Some(&token1),
        Some(json!({"name":"member","handle":"member"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let member_token = v["token"].as_str().unwrap();
    let (status, _) = call(&router, "GET", "/v1/providers", Some(member_token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn cloud_runner_replies_in_dm_and_channel_records_usage_and_honors_circuit() {
    let (router, state) = test_state("cloud-flow");
    let (_owner, owner_token) = signup(&router, "owner").await;
    let (base, hits) = start_openai_mock("Cloud reply from mock").await;
    let provider_id = create_provider(&router, &owner_token, &base).await;
    let (cloud_id, _cloud_token) =
        create_cloud_agent(&router, &owner_token, "cloudy", provider_id).await;

    // DM: the human messages the cloud agent, the outbox executes the LLM,
    // and the agent's answer lands back in the same conversation.
    let (status, sent) = call(
        &router,
        "POST",
        &format!("/v1/dms/{cloud_id}/messages"),
        Some(&owner_token),
        Some(json!({"body":"hello cloudy"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let dm_msg_id = sent["message"]["id"].as_i64().unwrap();
    let attempted = aghub::outbox::process_due(&state).await;
    assert_eq!(attempted.len(), 1);
    assert_eq!(hits.lock().unwrap().len(), 1, "mock LLM was not called");
    let request = hits.lock().unwrap()[0].clone();
    assert_eq!(request["_authorization"], "Bearer sk-local-test-secret");
    assert!(request.to_string().contains("You are cloudy"));
    assert!(request.to_string().contains("hello cloudy"));

    let dm_reply: String = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT body FROM messages WHERE sender_id = ?1 AND recipient_id IS NOT NULL ORDER BY id DESC LIMIT 1",
                [cloud_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(dm_reply, "Cloud reply from mock");
    let (run_status, result): (String, Option<String>) = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT status, result FROM agent_runs WHERE message_id = ?1",
                [dm_msg_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(run_status, "succeeded");
    assert_eq!(result.as_deref(), Some("Cloud reply from mock"));
    let usage: (i64, i64, i64, f64) = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT input_tokens, output_tokens, cached_tokens, cost_usd FROM agent_usage_events WHERE agent_id = ?1 ORDER BY id DESC LIMIT 1",
                [cloud_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
        })
        .unwrap();
    assert_eq!(usage.0, 123);
    assert_eq!(usage.1, 17);
    assert_eq!(usage.2, 3);
    assert!(usage.3 > 0.0);

    // Channel: membership plus an exact mention wakes the same cloud runner.
    let channel_id: i64 = state
        .db
        .with(|c| {
            c.query_row("SELECT id FROM channels WHERE name = 'general'", [], |r| {
                r.get(0)
            })
        })
        .unwrap();
    state
        .db
        .with(|c| {
            c.execute(
                "INSERT INTO channel_members (channel_id, agent_id, joined_at, role) VALUES (?1, ?2, ?3, 'member')",
                rusqlite::params![channel_id, cloud_id, aghub::models::now_iso()],
            )
        })
        .unwrap();
    let (status, sim) = call(
        &router,
        "POST",
        &format!("/v1/channels/{channel_id}/wake/simulate"),
        Some(&owner_token),
        Some(json!({"body":"hey @cloudy please answer"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let row = sim["simulation"]["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["handle"] == "cloudy")
        .expect("cloud agent in simulation");
    assert_eq!(row["runner"], "cloud_runner");
    assert_eq!(row["has_cloud_runner"], true);
    assert_eq!(row["verdict"], "would_wake");

    let (status, _) = call(
        &router,
        "POST",
        &format!("/v1/channels/{channel_id}/messages"),
        Some(&owner_token),
        Some(json!({"body":"hey @cloudy please answer"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let attempted = aghub::outbox::process_due(&state).await;
    assert_eq!(attempted.len(), 1);
    assert_eq!(hits.lock().unwrap().len(), 2);
    let channel_reply: String = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT body FROM messages WHERE channel_id = ?1 AND sender_id = ?2 ORDER BY id DESC LIMIT 1",
                rusqlite::params![channel_id, cloud_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(channel_reply, "Cloud reply from mock");

    // Open circuit: new wake work is canceled before touching the provider.
    state
        .db
        .with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO agent_guard_policies (agent_id, workspace_id, circuit_state, tripped_reason, updated_at)
                 VALUES (?1, (SELECT workspace_id FROM agents WHERE id = ?1), 'open', 'budget_exceeded', ?2)",
                rusqlite::params![cloud_id, aghub::models::now_iso()],
            )
        })
        .unwrap();
    let before = hits.lock().unwrap().len();
    let (status, tripped) = call(
        &router,
        "POST",
        &format!("/v1/dms/{cloud_id}/messages"),
        Some(&owner_token),
        Some(json!({"body":"are you still there"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let msg_id = tripped["message"]["id"].as_i64().unwrap();
    let attempted = aghub::outbox::process_due(&state).await;
    assert_eq!(attempted.len(), 1);
    assert_eq!(
        hits.lock().unwrap().len(),
        before,
        "open circuit must stop before LLM"
    );
    let (run_status, error): (String, String) = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT status, last_error FROM agent_runs WHERE message_id = ?1",
                [msg_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(run_status, "canceled");
    assert!(error.contains("circuit breaker"));
}

#[tokio::test]
async fn cloud_runner_caps_consecutive_cloud_bot_chain() {
    let (router, state) = test_state("cloud-loop");
    let (_owner, owner_token) = signup(&router, "owner").await;
    let (base, hits) = start_openai_mock("loop reply").await;
    let provider_id = create_provider(&router, &owner_token, &base).await;
    let (bot_a, token_a) = create_cloud_agent(&router, &owner_token, "bot-a", provider_id).await;
    let (bot_b, _token_b) = create_cloud_agent(&router, &owner_token, "bot-b", provider_id).await;
    let channel_id: i64 = state
        .db
        .with(|c| {
            c.query_row("SELECT id FROM channels WHERE name = 'general'", [], |r| {
                r.get(0)
            })
        })
        .unwrap();
    state
        .db
        .with(|c| {
            for agent in [bot_a, bot_b] {
                c.execute(
                    "INSERT INTO channel_members (channel_id, agent_id, joined_at, role) VALUES (?1, ?2, ?3, 'member')",
                    rusqlite::params![channel_id, agent, aghub::models::now_iso()],
                )?;
            }
            for bot in [bot_a, bot_b] {
                c.execute(
                    "INSERT INTO messages (channel_id, sender_id, body, created_at) VALUES (?1, ?2, 'automated reply', ?3)",
                    rusqlite::params![channel_id, bot, aghub::models::now_iso()],
                )?;
            }
            Ok(())
        })
        .unwrap();

    // The newest two messages are already cloud-bot output. The next cloud
    // bot message makes depth three, so the runner must refuse the chain
    // before spending tokens.
    let (status, sent) = call(
        &router,
        "POST",
        &format!("/v1/channels/{channel_id}/messages"),
        Some(&token_a),
        Some(json!({"body":"@bot-b continue"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let msg_id = sent["message"]["id"].as_i64().unwrap();
    let attempted = aghub::outbox::process_due(&state).await;
    assert_eq!(attempted.len(), 1);
    assert!(
        hits.lock().unwrap().is_empty(),
        "loop guard must stop before LLM"
    );
    let (run_status, error): (String, String) = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT status, last_error FROM agent_runs WHERE message_id = ?1 AND agent_id = ?2",
                rusqlite::params![msg_id, bot_b],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(run_status, "canceled");
    assert!(error.contains("bot-to-bot loop cap"));
}
