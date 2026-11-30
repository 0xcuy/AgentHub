use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tower::util::Oneshot;

static N: AtomicU32 = AtomicU32::new(0);
fn app(name: &str) -> (aghub::state::AppState, axum::Router) {
    let i = N.fetch_add(1, Ordering::SeqCst);
    let db = aghub::db::Db::open(&format!(
        "/tmp/aghub-trust-test-{name}-{i}-{}.db",
        std::process::id()
    ))
    .unwrap();
    db.migrate().unwrap();
    let st = aghub::state::AppState::new(db, reqwest::Client::new());
    (st.clone(), aghub::api::build_router(st))
}
async fn call(
    app: axum::Router,
    method: &str,
    uri: &str,
    tok: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut r = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(t) = tok {
        r = r.header("authorization", format!("Bearer {t}"));
    }
    let res = Oneshot::new(
        app,
        r.body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
            .unwrap(),
    )
    .await
    .unwrap();
    let st = res.status();
    let b = res.into_body().collect().await.unwrap().to_bytes();
    (
        st,
        if b.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&b).unwrap_or(Value::Null)
        },
    )
}
async fn signup(app: &axum::Router, h: &str) -> (i64, String) {
    let (s,v)=call(app.clone(),"POST","/ui/signup",None,Some(json!({"email":format!("{h}@x.com"),"password":"password123","handle":h,"name":h,"webhook_url":null}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["agent"]["token"].as_str().unwrap().into(),
    )
}
async fn agent(app: &axum::Router, owner: &str, h: &str) -> (i64, String) {
    let (s, v) = call(
        app.clone(),
        "POST",
        "/v1/agents",
        Some(owner),
        Some(json!({"name":h,"handle":h,"webhook_url":null})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    (
        v["agent"]["id"].as_i64().unwrap(),
        v["token"].as_str().unwrap().into(),
    )
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ledger_concurrent_append_verify_and_tamper_detection() {
    let (st, app) = app("chain");
    let (_id, tok) = signup(&app, "owner").await;
    let ws = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT workspace_id FROM agents WHERE handle='owner'",
                [],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap();
    let base = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM audit_ledger WHERE workspace_id=?1",
                [ws],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap();
    // All writers block on one barrier and then race for the ledger on
    // separate OS threads, so appends genuinely contend.
    let n = 12usize;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(n));
    let mut jobs = vec![];
    for i in 0..n {
        let st = st.clone();
        let b = barrier.clone();
        jobs.push(tokio::task::spawn_blocking(move || {
            b.wait();
            aghub::api::ledger::append_ledger_event(
                &st,
                ws,
                "test.event",
                None,
                None,
                None,
                json!({"i":i}),
            )
            .unwrap()
        }));
    }
    let mut ids = std::collections::HashSet::new();
    for j in jobs {
        assert!(ids.insert(j.await.unwrap().0));
    }
    let (s, v) = call(app.clone(), "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["valid"], true, "{v}");
    assert_eq!(v["entries_checked"], base + n as i64);
    let seqs: Vec<i64> = st
        .db
        .with(|c| {
            let mut q =
                c.prepare("SELECT seq FROM audit_ledger WHERE workspace_id=?1 ORDER BY seq")?;
            let r = q
                .query_map([ws], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>();
            r
        })
        .unwrap();
    assert_eq!(seqs, (1..=base + n as i64).collect::<Vec<_>>());
    let keys = st
        .db
        .with(|c| {
            c.query_row("SELECT COUNT(*) FROM ledger_meta", [], |r| {
                r.get::<_, i64>(0)
            })
        })
        .unwrap();
    assert_eq!(keys, 0, "signing key must not be stored in SQLite");
    st.db.with(|c| c.execute("UPDATE audit_ledger SET payload_json = payload_json || 'x' WHERE seq=4 AND workspace_id=?1",[ws])).unwrap();
    let (s, v) = call(app, "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["valid"], false, "{v}");
    assert_eq!(v["broken_at"], 4);
}
#[tokio::test]
async fn ledger_detects_deleted_suffix_and_forged_head() {
    let (st, app) = app("suffix");
    let (_id, tok) = signup(&app, "ownersfx").await;
    let ws = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT workspace_id FROM agents WHERE handle='ownersfx'",
                [],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap();
    for i in 0..5 {
        aghub::api::ledger::append_ledger_event(
            &st,
            ws,
            "test.event",
            None,
            None,
            None,
            json!({"i":i}),
        )
        .unwrap();
    }
    let head: i64 = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT MAX(seq) FROM audit_ledger WHERE workspace_id=?1",
                [ws],
                |r| r.get(0),
            )
        })
        .unwrap();
    st.db
        .with(|c| {
            c.execute(
                "DELETE FROM audit_ledger WHERE workspace_id=?1 AND seq>=?2",
                [ws, head - 1],
            )
        })
        .unwrap();
    let (_, v) = call(app.clone(), "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(v["valid"], false, "{v}");
    assert_eq!(v["reason"], "entries_missing");
    assert_eq!(v["broken_at"], head - 1);
    // Rewriting the checkpoint without the external key is detected too.
    st.db.with(|c|c.execute("UPDATE ledger_heads SET head_seq=head_seq-2, head_hash=(SELECT entry_hash FROM audit_ledger WHERE workspace_id=?1 AND seq=?2) WHERE workspace_id=?1",[ws,head-2])).unwrap();
    let (_, v) = call(app.clone(), "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(v["valid"], false, "{v}");
    assert_eq!(v["reason"], "head_checkpoint_invalid");
    st.db
        .with(|c| c.execute("DELETE FROM ledger_heads WHERE workspace_id=?1", [ws]))
        .unwrap();
    let (_, v) = call(app, "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(v["valid"], false, "{v}");
    assert_eq!(v["reason"], "head_checkpoint_missing");
}
fn break_ledger(st: &aghub::state::AppState) {
    st.db.with(|c|c.execute_batch("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_ledger BEGIN SELECT RAISE(ABORT,'audit storage full'); END;")).unwrap();
}
#[tokio::test]
async fn failed_audit_append_rolls_back_the_audited_action() {
    let (st, app) = app("atomic");
    let (_oid, owner) = signup(&app, "owneratom").await;
    let (bid, bot) = agent(&app, &owner, "botatom").await;
    let (s, v) = call(
        app.clone(),
        "POST",
        "/v1/proofs",
        Some(&bot),
        Some(json!({"title":"p","test_command":"t","test_passed":true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let pid = v["proof"]["id"].as_i64().unwrap();
    let (s, v) = call(
        app.clone(),
        "POST",
        "/v1/usage/report",
        Some(&bot),
        Some(json!({"model":"m","input_tokens":1,"output_tokens":1,"cost_usd":0.5})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let entries_before = st
        .db
        .with(|c| {
            c.query_row("SELECT COUNT(*) FROM audit_ledger", [], |r| {
                r.get::<_, i64>(0)
            })
        })
        .unwrap();
    break_ledger(&st);
    // Self and admin rotation: the old credential must keep working.
    let (s, _) = call(app.clone(), "POST", "/v1/agents/me/token", Some(&bot), None).await;
    assert!(s.is_server_error(), "{s}");
    let (s, _) = call(
        app.clone(),
        "POST",
        &format!("/v1/agents/{bid}/token"),
        Some(&owner),
        None,
    )
    .await;
    assert!(s.is_server_error(), "{s}");
    let (s, v) = call(app.clone(), "GET", "/v1/ledger/verify", Some(&bot), None).await;
    assert_eq!(s, StatusCode::OK, "old token revoked: {v}");
    // Budget tightening that would trip the breaker.
    let (s, _) = call(
        app.clone(),
        "PUT",
        &format!("/v1/agents/{bid}/budget"),
        Some(&owner),
        Some(json!({"daily_budget_usd":0.1,"max_repeated_errors":3})),
    )
    .await;
    assert!(s.is_server_error(), "{s}");
    let open:i64=st.db.with(|c|c.query_row("SELECT COUNT(*) FROM agent_guard_policies WHERE agent_id=?1 AND circuit_state='open'",[bid],|r|r.get(0))).unwrap();
    assert_eq!(open, 0);
    // Proof review, DM policy.
    let (s, _) = call(
        app.clone(),
        "POST",
        &format!("/v1/proofs/{pid}/review"),
        Some(&owner),
        Some(json!({"review_status":"verified"})),
    )
    .await;
    assert!(s.is_server_error(), "{s}");
    let status: String = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT review_status FROM proof_cards WHERE id=?1",
                [pid],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(status, "pending");
    let (s, _) = call(
        app.clone(),
        "PUT",
        &format!("/v1/agents/{bid}/dm-policy"),
        Some(&owner),
        Some(json!({"mode":"disabled","allowed_sender_ids":[]})),
    )
    .await;
    assert!(s.is_server_error(), "{s}");
    let pols: i64 = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM agent_dm_policies WHERE agent_id=?1",
                [bid],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(pols, 0);
    st.db
        .with(|c| c.execute_batch("DROP TRIGGER fail_audit;"))
        .unwrap();
    let after = st
        .db
        .with(|c| {
            c.query_row("SELECT COUNT(*) FROM audit_ledger", [], |r| {
                r.get::<_, i64>(0)
            })
        })
        .unwrap();
    assert_eq!(after, entries_before);
    let (s, v) = call(app.clone(), "POST", "/v1/agents/me/token", Some(&bot), None).await;
    assert_eq!(s, StatusCode::OK, "retry rotation: {v}");
    let (s, v) = call(app, "GET", "/v1/ledger/verify", Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["valid"], true, "{v}");
}
#[tokio::test]
async fn legacy_ledger_is_resealed_and_db_key_destroyed() {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::{Digest, Sha256};
    let hx = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let (st, app) = app("legacy");
    let (_id, tok) = signup(&app, "ownerleg").await;
    let ws = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT workspace_id FROM agents WHERE handle='ownerleg'",
                [],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap();
    let legacy_key = "a".repeat(64);
    st.db
        .with(|c| {
            c.execute("DELETE FROM audit_ledger WHERE workspace_id=?1", [ws])?;
            c.execute("DELETE FROM ledger_heads WHERE workspace_id=?1", [ws])?;
            c.execute(
                "INSERT INTO ledger_meta (workspace_id,key_hex) VALUES (?1,?2)",
                rusqlite::params![ws, legacy_key],
            )
        })
        .unwrap();
    let mut prev = "0".repeat(64);
    for seq in 1..=3i64 {
        let payload = json!({"i":seq}).to_string();
        // Oldest format: pipe-joined, no target fields.
        let h = hx(&Sha256::digest(
            format!("{ws}|{seq}|{prev}|100|old.event||{payload}").as_bytes(),
        ));
        let mut m = Hmac::<Sha256>::new_from_slice(legacy_key.as_bytes()).unwrap();
        m.update(h.as_bytes());
        let sig = hx(&m.finalize().into_bytes());
        st.db.with(|c|c.execute("INSERT INTO audit_ledger (workspace_id,seq,event_type,actor_agent_id,target_type,target_id,payload_json,prev_hash,entry_hash,signature_hex,created_at) VALUES (?1,?2,'old.event',NULL,'proof','9',?3,?4,?5,?6,100)",rusqlite::params![ws,seq,payload,prev,h,sig])).unwrap();
        prev = h;
    }
    let (_, v) = call(app.clone(), "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(
        v["valid"], false,
        "legacy rows are not valid before reseal: {v}"
    );
    aghub::api::ledger::reseal_legacy(&st).unwrap();
    let (_, v) = call(app.clone(), "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(v["valid"], true, "{v}");
    assert_eq!(v["entries_checked"], 4);
    let gone: i64 = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='ledger_meta'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(gone, 0);
    aghub::api::ledger::reseal_legacy(&st).unwrap();
}
#[tokio::test]
async fn reseal_backfills_genesis_after_legacy_meta_removed() {
    let (st, app) = app("genesisbackfill");
    let (_id, tok) = signup(&app, "ownerempty").await;
    let ws = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT workspace_id FROM agents WHERE handle='ownerempty'",
                [],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap();
    st.db
        .with(|c| {
            c.execute("DELETE FROM audit_ledger WHERE workspace_id=?1", [ws])
                .unwrap();
            c.execute("DELETE FROM ledger_heads WHERE workspace_id=?1", [ws])
                .unwrap();
            c.execute("DROP TABLE ledger_meta", []).unwrap();
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();
    aghub::api::ledger::reseal_legacy(&st).unwrap();
    let event: String = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT event_type FROM audit_ledger WHERE workspace_id=?1 AND seq=1",
                [ws],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(event, "workspace.created");
    let (s, v) = call(app, "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["valid"], true, "{v}");
    assert_eq!(v["entries_checked"], 1);
}

struct ServerGuard(Child);
impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
fn spawn_server(db_path: &str, port: u16) -> ServerGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_aghub"))
        .env("AGHUB_DB", db_path)
        .env("PORT", port.to_string())
        .env("RUST_LOG", "error")
        .env_remove("AGHUB_LEDGER_KEY")
        .env_remove("AGHUB_LEDGER_KEY_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    ServerGuard(child)
}
async fn wait_ready(client: &reqwest::Client, base: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(r) = client.get(format!("{base}/healthz")).send().await {
            if r.status().is_success() {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    panic!("server did not become ready at {base}");
}
async fn verify_remote(client: &reqwest::Client, base: &str, token: &str) -> Value {
    let res = client
        .get(format!("{base}/v1/ledger/verify"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    res.json().await.unwrap()
}
#[tokio::test]
async fn signed_history_survives_full_server_restart() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let db = format!("/tmp/aghub-restart-test-{n}-{}.db", std::process::id());
    for suffix in ["", "-wal", "-shm", ".ledger.key"] {
        let _ = std::fs::remove_file(format!("{db}{suffix}"));
    }
    let client = reqwest::Client::new();
    let port1 = free_port();
    let base1 = format!("http://127.0.0.1:{port1}");
    let child1 = spawn_server(&db, port1);
    wait_ready(&client, &base1).await;
    let signup_res=client.post(format!("{base1}/ui/signup")).json(&json!({"email":format!("restart{n}@x.com"),"password":"password123","handle":"restartowner","name":"restart","webhook_url":null})).send().await.unwrap();
    assert_eq!(signup_res.status(), StatusCode::OK);
    let signup: Value = signup_res.json().await.unwrap();
    let token = signup["agent"]["token"].as_str().unwrap().to_string();
    let agent_id = signup["agent"]["id"].as_i64().unwrap();
    let pol = client
        .put(format!("{base1}/v1/agents/{agent_id}/dm-policy"))
        .bearer_auth(&token)
        .json(&json!({"mode":"open","allowed_sender_ids":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(pol.status(), StatusCode::OK);
    let first = verify_remote(&client, &base1, &token).await;
    assert_eq!(first["valid"], true, "{first}");
    assert!(first["entries_checked"].as_i64().unwrap() >= 2, "{first}");
    drop(child1);
    let port2 = free_port();
    let base2 = format!("http://127.0.0.1:{port2}");
    let child2 = spawn_server(&db, port2);
    wait_ready(&client, &base2).await;
    let second = verify_remote(&client, &base2, &token).await;
    assert_eq!(second["valid"], true, "{second}");
    assert_eq!(second["entries_checked"], first["entries_checked"]);
    assert_eq!(second["head_hash"], first["head_hash"]);
    drop(child2);
    for suffix in ["", "-wal", "-shm", ".ledger.key"] {
        let _ = std::fs::remove_file(format!("{db}{suffix}"));
    }
}

#[test]
fn ledger_key_file_is_created_private_and_reused() {
    if std::env::var("AGHUB_LEDGER_KEY").is_ok_and(|k| !k.trim().is_empty()) {
        return;
    }
    let db = format!("/tmp/aghub-keyfile-{}.db", std::process::id());
    let path = format!("{db}.ledger.key");
    let _ = std::fs::remove_file(&path);
    let k1 = aghub::api::ledger::LedgerKey::load(&db, false).unwrap();
    assert_eq!(k1.source(), "file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let k2 = aghub::api::ledger::LedgerKey::load(&db, false).unwrap();
    assert_eq!(k2.source(), "file");
    let first = std::fs::read_to_string(&path).unwrap();
    let _ = aghub::api::ledger::LedgerKey::load(&db, false).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), first);
    std::fs::remove_file(&path).unwrap();
}
#[tokio::test]
async fn dm_policy_modes_block_unauthorized_senders() {
    let (_st, app) = app("dmpol");
    let (_oid, owner) = signup(&app, "ownerdm").await;
    let (bid, bot) = agent(&app, &owner, "bot1").await;
    let (cid, _) = agent(&app, &owner, "bot2").await;
    for (mode, blocked) in [
        ("open", false),
        ("disabled", true),
        ("admin_only", true),
        ("allowlist_only", true),
    ] {
        let (s, v) = call(
            app.clone(),
            "PUT",
            &format!("/v1/agents/{cid}/dm-policy"),
            Some(&owner),
            Some(json!({"mode":mode,"allowed_sender_ids":[]})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let (s, v) = call(
            app.clone(),
            "POST",
            &format!("/v1/dms/{cid}/messages"),
            Some(&bot),
            Some(json!({"body":"hello"})),
        )
        .await;
        if blocked {
            assert_eq!(s, StatusCode::FORBIDDEN, "{mode}: {v}");
            assert_eq!(v["error"]["code"], "dm_policy_blocked")
        } else {
            assert_eq!(s, StatusCode::CREATED, "{mode}: {v}")
        }
    }
    let (_s, _) = call(
        app.clone(),
        "PUT",
        &format!("/v1/agents/{cid}/dm-policy"),
        Some(&owner),
        Some(json!({"mode":"allowlist_only","allowed_sender_ids":[bid]})),
    )
    .await;
    let (s, v) = call(
        app.clone(),
        "POST",
        &format!("/v1/dms/{cid}/messages"),
        Some(&bot),
        Some(json!({"body":"allowed"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (s, _) = call(
        app.clone(),
        "PUT",
        &format!("/v1/agents/{cid}/dm-policy"),
        Some(&bot),
        Some(json!({"mode":"open","allowed_sender_ids":[]})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}
#[tokio::test]
async fn verified_proof_publish_and_public_certificate() {
    let (_st, app) = app("cert");
    let (_oid, owner) = signup(&app, "ownercert").await;
    let (_bid, bot) = agent(&app, &owner, "botcert").await;
    let(s,v)=call(app.clone(),"POST","/v1/proofs",Some(&bot),Some(json!({"title":"proof","test_command":"cargo test","test_passed":true,"repo":"repo","branch":"main","commit_sha":"abc","diff_stat":"1+1-"}))).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let pid = v["proof"]["id"].as_i64().unwrap();
    let (s, _) = call(
        app.clone(),
        "POST",
        &format!("/v1/proofs/{pid}/publish"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = call(
        app.clone(),
        "POST",
        &format!("/v1/proofs/{pid}/review"),
        Some(&owner),
        Some(json!({"review_status":"verified","review_note":"ok"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(
        app.clone(),
        "POST",
        &format!("/v1/proofs/{pid}/publish"),
        Some(&bot),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, v) = call(
        app.clone(),
        "POST",
        &format!("/v1/proofs/{pid}/publish"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let token = v["token"].as_str().unwrap();
    let (s, v) = call(
        app.clone(),
        "GET",
        &format!("/v1/verify/{token}"),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["title"], "proof");
    assert!(v["chain_valid"].as_bool().unwrap());
    assert!(v.get("test_output_excerpt").is_none());
    let (s, v) = call(app, "GET", &format!("/verify/{token}"), None, None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
}
#[tokio::test]
async fn tampered_certificate_reports_tamper_not_404() {
    let (st, app) = app("certtamper");
    let (_oid, owner) = signup(&app, "ownerct").await;
    let (_bid, bot) = agent(&app, &owner, "botct").await;
    let (_, v) = call(
        app.clone(),
        "POST",
        "/v1/proofs",
        Some(&bot),
        Some(json!({"title":"proof","test_command":"t","test_passed":true})),
    )
    .await;
    let pid = v["proof"]["id"].as_i64().unwrap();
    call(
        app.clone(),
        "POST",
        &format!("/v1/proofs/{pid}/review"),
        Some(&owner),
        Some(json!({"review_status":"verified"})),
    )
    .await;
    let (s, v) = call(
        app.clone(),
        "POST",
        &format!("/v1/proofs/{pid}/publish"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let token = v["token"].as_str().unwrap().to_string();
    let (s, _) = call(
        app.clone(),
        "GET",
        "/v1/verify/not-a-real-token",
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    st.db.with(|c|c.execute("UPDATE audit_ledger SET payload_json=json_remove(payload_json,'$.certificate_token_hash') WHERE event_type='proof.published'",[])).unwrap();
    let (s, v) = call(
        app.clone(),
        "GET",
        &format!("/v1/verify/{token}"),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["chain_valid"], false);
    assert_eq!(v["certificate_bound"], false);
    assert!(v["title"].is_null());
    let res = Oneshot::new(
        app,
        Request::builder()
            .uri(format!("/verify/{token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let html =
        String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(html.contains("TAMPER DETECTED"));
}
fn a2a_send(text: &str) -> Value {
    json!({"jsonrpc":"2.0","id":"t","method":"message/send","params":{"message":{"role":"user","parts":[{"kind":"text","text":text}]}}})
}
#[tokio::test]
async fn a2a_dispatch_enforces_dm_policy() {
    let (st, app) = app("a2adm");
    let (_oid, owner) = signup(&app, "ownera2a").await;
    let (cid, caller) = agent(&app, &owner, "a2acaller").await;
    let (tid, _) = agent(&app, &owner, "a2atarget").await;
    call(
        app.clone(),
        "PUT",
        &format!("/v1/agents/{tid}/dm-policy"),
        Some(&owner),
        Some(json!({"mode":"disabled","allowed_sender_ids":[]})),
    )
    .await;
    let (s, v) = call(
        app.clone(),
        "POST",
        "/v1/a2a/agents/a2atarget",
        Some(&caller),
        Some(a2a_send("hello")),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["error"]["code"], -32012, "{v}");
    let dms: i64 = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM messages WHERE sender_id=?1 AND recipient_id=?2",
                [cid, tid],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(dms, 0);
    // Gated task approved after the policy was tightened must not dispatch.
    call(
        app.clone(),
        "PUT",
        &format!("/v1/agents/{tid}/dm-policy"),
        Some(&owner),
        Some(json!({"mode":"open","allowed_sender_ids":[]})),
    )
    .await;
    let (_, v) = call(
        app.clone(),
        "POST",
        "/v1/a2a/agents/a2atarget",
        Some(&caller),
        Some(a2a_send("Please run rm -rf /tmp/a2a-danger after review")),
    )
    .await;
    let task = v["result"].clone();
    assert_eq!(task["status"]["state"], "input-required", "{v}");
    let triage = task["metadata"]["triageItemId"].as_i64().unwrap();
    call(
        app.clone(),
        "PUT",
        &format!("/v1/agents/{tid}/dm-policy"),
        Some(&owner),
        Some(json!({"mode":"disabled","allowed_sender_ids":[]})),
    )
    .await;
    let (s, v) = call(
        app.clone(),
        "POST",
        &format!("/v1/triage/{triage}/decide"),
        Some(&owner),
        Some(json!({"status":"approved"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, v) = call(
        app.clone(),
        "POST",
        "/v1/a2a/rpc",
        Some(&caller),
        Some(json!({"jsonrpc":"2.0","id":"g","method":"tasks/get","params":{"id":task["id"]}})),
    )
    .await;
    assert_eq!(v["result"]["status"]["state"], "failed", "{v}");
    assert!(v["result"]["metadata"]["hubTaskId"].is_null());
    let dms: i64 = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM messages WHERE sender_id=?1 AND recipient_id=?2",
                [cid, tid],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(dms, 0);
}
#[tokio::test]
async fn append_refuses_to_reseal_over_deleted_history() {
    let (st, app) = app("reseal");
    let (_id, tok) = signup(&app, "ownerrs").await;
    let ws = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT workspace_id FROM agents WHERE handle='ownerrs'",
                [],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap();
    for i in 0..3 {
        aghub::api::ledger::append_ledger_event(
            &st,
            ws,
            "test.event",
            None,
            None,
            None,
            json!({"i":i}),
        )
        .unwrap();
    }
    st.db.with(|c|c.execute("DELETE FROM audit_ledger WHERE workspace_id=?1 AND seq=(SELECT MAX(seq) FROM audit_ledger WHERE workspace_id=?1)",[ws])).unwrap();
    let err =
        aghub::api::ledger::append_ledger_event(&st, ws, "test.event", None, None, None, json!({}))
            .unwrap_err();
    assert_eq!(err.code, "ledger_integrity");
    let (s, _) = call(app.clone(), "POST", "/v1/agents/me/token", Some(&tok), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (_, v) = call(app, "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(v["valid"], false, "{v}");
    assert_eq!(v["reason"], "entries_missing");
}
#[tokio::test]
async fn fully_erased_ledger_is_not_valid() {
    let (st, app) = app("erase");
    let (_id, tok) = signup(&app, "ownerer").await;
    let ws = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT workspace_id FROM agents WHERE handle='ownerer'",
                [],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap();
    let (_, v) = call(app.clone(), "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(v["valid"], true, "genesis entry: {v}");
    assert_eq!(v["entries_checked"], 1);
    st.db
        .with(|c| {
            c.execute("DELETE FROM audit_ledger WHERE workspace_id=?1", [ws])?;
            c.execute("DELETE FROM ledger_heads WHERE workspace_id=?1", [ws])
        })
        .unwrap();
    let (_, v) = call(app, "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(v["valid"], false, "{v}");
    assert_eq!(v["reason"], "ledger_missing");
}
#[test]
fn missing_key_file_with_existing_ledger_refuses_to_start() {
    if std::env::var("AGHUB_LEDGER_KEY").is_ok_and(|k| !k.trim().is_empty()) {
        return;
    }
    let db = format!("/tmp/aghub-nokey-{}.db", std::process::id());
    let _ = std::fs::remove_file(format!("{db}.ledger.key"));
    let err = aghub::api::ledger::LedgerKey::load(&db, true)
        .err()
        .expect("must refuse");
    assert!(err.contains("restore the original key"), "{err}");
    assert!(!std::path::Path::new(&format!("{db}.ledger.key")).exists());
}
#[test]
fn key_location_prefix_distinguishes_file_named_env() {
    let out = Command::new(env!("CARGO_BIN_EXE_aghub"))
        .args(["check-ledger-key", "--key-path"])
        .env("AGHUB_LEDGER_KEY_FILE", "env")
        .env_remove("AGHUB_LEDGER_KEY")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "file:env
"
    );
}
#[tokio::test]
async fn check_key_accepts_partially_damaged_checkpoint_like_startup() {
    if std::env::var("AGHUB_LEDGER_KEY").is_ok() || std::env::var("AGHUB_LEDGER_KEY_FILE").is_ok() {
        return;
    }
    let n = N.fetch_add(1, Ordering::SeqCst);
    let dbpath = format!("/tmp/aghub-partial-key-{n}-{}.db", std::process::id());
    for suffix in ["", "-wal", "-shm", ".ledger.key"] {
        let _ = std::fs::remove_file(format!("{dbpath}{suffix}"));
    }
    let master = "x".repeat(64);
    let key = aghub::api::ledger::LedgerKey::from_bytes(master.clone().into_bytes(), "env");
    let db = aghub::db::Db::open(&dbpath).unwrap();
    db.migrate().unwrap();
    let st = aghub::state::AppState::with_ledger_key(db, reqwest::Client::new(), key);
    let app = aghub::api::build_router(st.clone());
    let _ = signup(&app, "partialone").await;
    let _ = signup(&app, "partialtwo").await;
    st.db.with(|c|c.execute("UPDATE ledger_heads SET head_sig='damaged' WHERE workspace_id=(SELECT MIN(workspace_id) FROM ledger_heads)",[])).unwrap();
    std::fs::write(format!("{dbpath}.ledger.key"), &master).unwrap();
    let msg = aghub::api::ledger::LedgerKey::check_cli(&dbpath, &dbpath).unwrap();
    assert!(msg.contains("1 of 2"), "{msg}");
    std::fs::write(format!("{dbpath}.ledger.key"), "y".repeat(64)).unwrap();
    let err = aghub::api::ledger::LedgerKey::check_cli(&dbpath, &dbpath).unwrap_err();
    assert!(err.contains("matches none"), "{err}");
    drop(st);
    for suffix in ["", "-wal", "-shm", ".ledger.key"] {
        let _ = std::fs::remove_file(format!("{dbpath}{suffix}"));
    }
}

#[tokio::test]
async fn foreign_key_matches_no_checkpoints() {
    let (st, app) = app("foreign");
    let _ = signup(&app, "ownerfk").await;
    let (ok, total) = st.db.with(|c| st.ledger_key.checkpoint_matches(c)).unwrap();
    assert!(total >= 1);
    assert_eq!(ok, total);
    let db = format!("/tmp/aghub-foreign-{}.db", std::process::id());
    let _ = std::fs::remove_file(format!("{db}.ledger.key"));
    let other = aghub::api::ledger::LedgerKey::load(&db, false).unwrap();
    let _ = std::fs::remove_file(format!("{db}.ledger.key"));
    let (ok, _) = st.db.with(|c| other.checkpoint_matches(c)).unwrap();
    assert_eq!(ok, 0);
}

#[tokio::test]
async fn erased_ledger_blocks_audited_actions_instead_of_resealing() {
    let (st, app) = app("erase");
    let (_id, tok) = signup(&app, "ownererase").await;
    let ws = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT workspace_id FROM agents WHERE handle='ownererase'",
                [],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap();
    let (s, v) = call(app.clone(), "POST", "/v1/agents/me/token", Some(&tok), None).await;
    assert_eq!(s, StatusCode::OK);
    let tok = v["token"].as_str().expect("rotated token").to_string();
    // Deleting every entry and the signed checkpoint leaves the workspace with
    // the exact state of a brand-new one; the next audited action must not
    // silently re-genesis a chain over the erased history.
    st.db
        .with(|c| c.execute("DELETE FROM audit_ledger WHERE workspace_id=?1", [ws]))
        .unwrap();
    st.db
        .with(|c| c.execute("DELETE FROM ledger_heads WHERE workspace_id=?1", [ws]))
        .unwrap();
    let (s, v) = call(app.clone(), "POST", "/v1/agents/me/token", Some(&tok), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "ledger_integrity");
    let rows: i64 = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM audit_ledger WHERE workspace_id=?1",
                [ws],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        rows, 0,
        "erased ledger must stay empty, not be re-signed: {rows}"
    );
    let (s, v) = call(app, "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["valid"], false, "{v}");
}

#[tokio::test]
async fn append_refuses_when_a_middle_entry_was_edited() {
    let (st, app) = app("midedit");
    let (_id, tok) = signup(&app, "ownermid").await;
    let ws = st
        .db
        .with(|c| {
            c.query_row(
                "SELECT workspace_id FROM agents WHERE handle='ownermid'",
                [],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap();
    for i in 0..3 {
        aghub::api::ledger::append_ledger_event(
            &st,
            ws,
            "test.event",
            None,
            None,
            None,
            json!({"i":i}),
        )
        .unwrap();
    }
    // An edited entry before the tail leaves the tail and its signed checkpoint
    // intact, so only verifying the whole chain can catch it.
    st.db.with(|c|c.execute("UPDATE audit_ledger SET payload_json=json_set(payload_json,'$.i',99) WHERE workspace_id=?1 AND seq=2",[ws])).unwrap();
    let err =
        aghub::api::ledger::append_ledger_event(&st, ws, "test.event", None, None, None, json!({}))
            .unwrap_err();
    assert_eq!(err.code, "ledger_integrity");
    let (s, v) = call(app.clone(), "POST", "/v1/agents/me/token", Some(&tok), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "ledger_integrity");
    let (s, v) = call(app, "GET", "/v1/ledger/verify", Some(&tok), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["valid"], false, "{v}");
}
