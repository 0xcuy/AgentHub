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

async fn create_handoff(router: &axum::Router, token: &str) -> Value {
    let (status, v) = call(
        router,
        "POST",
        "/v1/handoffs",
        Some(token),
        Some(json!({
            "title": "Fifteen article analysis",
            "goal": "Analyze every article in the checklist, not only the last one.",
            "repo": "0xcuy/AgentHub",
            "branch": "feat/handoff-items"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create handoff failed: {v}");
    v["handoff"].clone()
}

fn item_batch(count: usize) -> Value {
    json!({
        "items": (1..=count).map(|n| json!({
            "item_key": format!("art-{n:02}"),
            "title": format!("Article {n} <script>alert(1)</script>"),
            "input_ref": format!("https://example.test/articles/{n}")
        })).collect::<Vec<_>>()
    })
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

#[tokio::test]
async fn fifteen_item_progress_validation_and_checked_completion() {
    let (router, _) = test_app_with_db();
    let creator = register(&router, "checklist-creator").await;
    let worker = register(&router, "checklist-worker").await;
    let handoff = create_handoff(&router, &creator).await;
    let handoff_id = handoff["id"].as_i64().unwrap();

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/items"),
        Some(&creator),
        Some(item_batch(15)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "batch create failed: {v}");
    assert_eq!(v["items"].as_array().unwrap().len(), 15);
    assert_eq!(v["progress"]["total"], 15);
    assert_eq!(
        v["items"][0]["title"],
        "Article 1 <script>alert(1)</script>"
    );

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/items"),
        Some(&creator),
        Some(json!({ "items": [{ "item_key": "art-01", "title": "duplicate" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "duplicate key: {v}");
    assert_eq!(v["error"]["code"], "duplicate_item_key");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/complete"),
        Some(&creator),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "open completion: {v}");
    assert_eq!(v["error"]["code"], "conflict");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/pickup"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "pickup failed: {v}");

    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/handoffs/{handoff_id}/items"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let first_id = v["items"][0]["id"].as_i64().unwrap();

    let (status, v) = call(
        &router,
        "PATCH",
        &format!("/v1/handoffs/{handoff_id}/items/{first_id}"),
        Some(&worker),
        Some(json!({ "status": "done" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "done without summary: {v}");

    let (status, v) = call(
        &router,
        "PATCH",
        &format!("/v1/handoffs/{handoff_id}/items/{first_id}"),
        Some(&worker),
        Some(json!({ "status": "skipped" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "skipped without reason: {v}"
    );

    let (status, v) = call(
        &router,
        "PATCH",
        &format!("/v1/handoffs/{handoff_id}/items/{first_id}"),
        Some(&worker),
        Some(json!({ "status": "done", "result_summary": "Article 1 analyzed" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "valid done update failed: {v}");
    assert_eq!(v["progress"]["done"], 1);

    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/handoffs/{handoff_id}/items"),
        Some(&creator),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["progress"]["total"], 15);
    assert_eq!(v["progress"]["done"], 1);
    assert_eq!(v["progress"]["pending"], 14);
    assert_eq!(v["progress"]["label"], "1 / 15 done (14 remaining)");
    assert_eq!(v["missing_items"].as_array().unwrap().len(), 14);

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/complete-checked"),
        Some(&worker),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "incomplete close must fail: {v}"
    );
    assert_eq!(v["error"]["code"], "incomplete_handoff");
    assert_eq!(v["pending_count"], 14);
    assert_eq!(v["missing_items"].as_array().unwrap().len(), 14);

    let (status, v) = call(
        &router,
        "GET",
        &format!("/v1/handoffs/{handoff_id}/items?status=pending"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let pending_items = v["items"].as_array().unwrap().clone();
    assert_eq!(pending_items.len(), 14);
    for item in pending_items.iter().take(13) {
        let item_id = item["id"].as_i64().unwrap();
        let (status, v) = call(
            &router,
            "PATCH",
            &format!("/v1/handoffs/{handoff_id}/items/{item_id}"),
            Some(&worker),
            Some(json!({
                "status": "done",
                "result_summary": format!("{} analyzed", item["item_key"].as_str().unwrap())
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "item {item_id} done failed: {v}");
    }
    let skipped = pending_items[13].clone();
    let skipped_id = skipped["id"].as_i64().unwrap();
    let (status, v) = call(
        &router,
        "PATCH",
        &format!("/v1/handoffs/{handoff_id}/items/{skipped_id}"),
        Some(&worker),
        Some(json!({ "status": "skipped", "skip_reason": "Source article was unavailable" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "valid skip failed: {v}");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/complete-checked"),
        Some(&worker),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "complete-checked failed: {v}");
    assert_eq!(v["handoff"]["status"], "completed");
    assert_eq!(v["progress"]["resolved"], 15);
    assert_eq!(v["progress"]["is_complete"], true);
    assert_eq!(v["progress"]["label"], "15 / 15 resolved");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/complete"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "repeat completion: {v}");
    assert_eq!(v["error"]["code"], "already_completed");
}

#[tokio::test]
async fn checklist_routes_enforce_workspace_isolation_and_permissions() {
    let (router, db) = test_app_with_db();
    seed_cross_workspace_agent(&db, "outsider-items", "outsider-items-token");
    let creator = register(&router, "items-creator").await;
    let worker = register(&router, "items-worker").await;
    let handoff = create_handoff(&router, &creator).await;
    let handoff_id = handoff["id"].as_i64().unwrap();

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/items"),
        Some(&creator),
        Some(item_batch(2)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let item_id = v["items"][0]["id"].as_i64().unwrap();

    for (method, uri, body) in [
        ("GET", format!("/v1/handoffs/{handoff_id}/items"), None),
        (
            "POST",
            format!("/v1/handoffs/{handoff_id}/items"),
            Some(json!({ "items": [{ "item_key": "x", "title": "x" }] })),
        ),
        (
            "PATCH",
            format!("/v1/handoffs/{handoff_id}/items/{item_id}"),
            Some(json!({ "status": "done", "result_summary": "x" })),
        ),
        (
            "POST",
            format!("/v1/handoffs/{handoff_id}/complete-checked"),
            Some(json!({})),
        ),
    ] {
        let (status, _) = call(&router, method, &uri, Some("outsider-items-token"), body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
    }

    let (status, v) = call(
        &router,
        "PATCH",
        &format!("/v1/handoffs/{handoff_id}/items/{item_id}"),
        Some(&worker),
        Some(json!({ "status": "done", "result_summary": "not allowed before pickup" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/items"),
        Some(&worker),
        Some(json!({ "items": [{ "item_key": "forbidden", "title": "forbidden" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
}

#[tokio::test]
async fn batch_rejects_empty_oversized_or_duplicate_payload_items() {
    let (router, _) = test_app_with_db();
    let creator = register(&router, "batch-creator").await;
    let handoff = create_handoff(&router, &creator).await;
    let handoff_id = handoff["id"].as_i64().unwrap();
    let uri = format!("/v1/handoffs/{handoff_id}/items");

    let (status, _) = call(
        &router,
        "POST",
        &uri,
        Some(&creator),
        Some(json!({ "items": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = call(
        &router,
        "POST",
        &uri,
        Some(&creator),
        Some(json!({ "items": [
            { "item_key": "dup", "title": "one" },
            { "item_key": "dup", "title": "two" }
        ] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let too_many = json!({
        "items": (1..=201).map(|n| json!({ "item_key": format!("i{n}"), "title": "x" })).collect::<Vec<_>>()
    });
    let (status, _) = call(&router, "POST", &uri, Some(&creator), Some(too_many)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[test]
fn handoff_item_updated_event_uses_dotted_sse_type() {
    let event = aghub::events::LiveEvent::HandoffItemUpdated {
        workspace_id: 1,
        handoff_id: 2,
        item: json!({ "id": 3 }),
        progress: json!({ "total": 15 }),
    };
    let encoded = serde_json::to_value(event).unwrap();
    assert_eq!(encoded["type"], "handoff.item_updated");
}

#[tokio::test]
async fn only_admin_can_force_complete_with_unresolved_items() {
    let (router, _) = test_app_with_db();
    let creator = register(&router, "force-creator").await;
    let worker = register(&router, "force-worker").await;
    let handoff = create_handoff(&router, &creator).await;
    let handoff_id = handoff["id"].as_i64().unwrap();
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/items"),
        Some(&creator),
        Some(item_batch(1)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/pickup"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/complete-checked"),
        Some(&worker),
        Some(json!({ "allow_incomplete": true })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/complete-checked"),
        Some("test-bootstrap-token"),
        Some(json!({ "allow_incomplete": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["handoff"]["status"], "completed");
    assert_eq!(v["progress"]["pending"], 1);
}

#[tokio::test]
async fn legacy_complete_cannot_bypass_unresolved_checklist_items() {
    let (router, _) = test_app_with_db();
    let creator = register(&router, "legacy-creator").await;
    let worker = register(&router, "legacy-worker").await;
    let handoff = create_handoff(&router, &creator).await;
    let handoff_id = handoff["id"].as_i64().unwrap();
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/items"),
        Some(&creator),
        Some(item_batch(1)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let item_id = v["items"][0]["id"].as_i64().unwrap();
    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/pickup"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/complete"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "incomplete_handoff");
    assert_eq!(v["pending_count"], 1);

    let (status, v) = call(
        &router,
        "PATCH",
        &format!("/v1/handoffs/{handoff_id}/items/{item_id}"),
        Some(&worker),
        Some(json!({ "status": "done", "result_summary": "finished" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/complete"),
        Some(&worker),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["handoff"]["status"], "completed");
}

#[tokio::test]
async fn adding_items_publishes_live_item_updated_event() {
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
    let mut rx = state.events.subscribe();
    let router = build_router(state);

    let creator = register(&router, "sse-creator").await;
    let handoff = create_handoff(&router, &creator).await;
    let handoff_id = handoff["id"].as_i64().unwrap();

    let (status, v) = call(
        &router,
        "POST",
        &format!("/v1/handoffs/{handoff_id}/items"),
        Some(&creator),
        Some(json!({
            "items": [{ "item_key": "item-01", "title": "First item" }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{v}");

    let mut saw_item_event = false;
    while let Ok(ev) = rx.try_recv() {
        if let aghub::events::LiveEvent::HandoffItemUpdated {
            handoff_id: ev_hid,
            item,
            progress,
            ..
        } = ev.event
        {
            if ev_hid == handoff_id && item["item_key"] == "item-01" && progress["total"] == 1 {
                saw_item_event = true;
            }
        }
    }
    assert!(
        saw_item_event,
        "adding handoff items must emit LiveEvent::HandoffItemUpdated"
    );
}
