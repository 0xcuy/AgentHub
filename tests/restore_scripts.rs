use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn ledger_env_fingerprint_preserves_multiline_key_bytes() {
    if Command::new("python3").arg("--version").output().is_err() {
        return;
    }
    let mut child = Command::new("python3")
        .arg("scripts/ledger_env_fingerprint.py")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(
            br#"["AGHUB_LEDGER_KEY=line1\nline2","AGHUB_LEDGER_KEY_FILE=/k","AGHUB_DB=/db"]"#,
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "683376e290829b482c2655745caffa7a1dccfa10afaa62dac2b42dd6c68d0f83\n/k\n/db\n"
    );
}

/// End-to-end proof that a backup made by scripts/backup.sh can be restored
/// with data intact. Runs entirely in scratch: the source database is a
/// throwaway file holding a signed ledger, the restore target is a separate
/// throwaway file, and nothing points at a live database. Covers the
/// systemd/local mode (AGHUB_BACKUP_MODE=local), which the `docker compose
/// exec` based scripts could not reach on a systemd deployment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_and_scratch_restore_roundtrip_in_local_mode() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicU32, Ordering};
    use tower::util::Oneshot;

    if Command::new("python3").arg("--version").output().is_err() {
        return;
    }

    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "aghub-backup-rt-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("src.db");

    // Real server state on a scratch database: signup creates the workspace,
    // its signed genesis ledger entry, and an agent; then a channel message.
    let db = aghub::db::Db::open(src.to_str().unwrap()).unwrap();
    db.migrate().unwrap();
    let ledger_exists = aghub::api::ledger::LedgerKey::ledger_exists(&db);
    let key = aghub::api::ledger::LedgerKey::load(src.to_str().unwrap(), ledger_exists).unwrap();
    let st = aghub::state::AppState::with_ledger_key(db, reqwest::Client::new(), key);
    let app = aghub::api::build_router(st.clone());

    async fn call(
        app: axum::Router,
        method: &str,
        uri: String,
        tok: Option<String>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(t) = tok {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        let res = Oneshot::new(
            app.clone(),
            b.body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
                .unwrap(),
        )
        .await
        .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap_or(Value::Null)
            },
        )
    }

    let (s, v) = call(app.clone(), "POST", "/ui/signup".into(), None,
        Some(json!({"email":"owner@example.com","password":"password123","handle":"owner","name":"Owner"}))).await;
    assert_eq!(s, StatusCode::OK, "signup failed: {v}");
    let tok = v["agent"]["token"].as_str().unwrap().to_string();
    let (s, v) = call(
        app.clone(),
        "POST",
        "/v1/channels".into(),
        Some(tok.clone()),
        Some(json!({"name":"bak"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "channel create failed: {v}");
    let chan = v["channel"]["id"].as_i64().unwrap();
    let (s, _) = call(
        app.clone(),
        "POST",
        format!("/v1/channels/{chan}/messages"),
        Some(tok.clone()),
        Some(json!({"body":"backup roundtrip message"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "message post failed");

    // Include a real FTS row so the backup must round-trip the FTS5 virtual
    // table without trying to recreate its SQLite-managed shadow tables.
    let fts_content = "backup fts memory\0with nul";
    st.db
        .with(|c| {
            let agent_id: i64 = c.query_row("SELECT id FROM agents LIMIT 1", [], |r| r.get(0))?;
            c.execute(
                "INSERT INTO memories (agent_id, scope, kind, content, tags, created_at) \
                 VALUES (?1, 'private', 'fakta', ?2, '[]', '2026-01-01T00:00:00Z')",
                rusqlite::params![agent_id, fts_content],
            )?;
            let memory_id = c.last_insert_rowid();
            c.execute(
                "INSERT INTO memories_fts (content, memory_id) VALUES (?1, ?2)",
                rusqlite::params![fts_content, memory_id],
            )?;
            Ok(())
        })
        .unwrap();
    drop(app);

    let counts = |st: &aghub::state::AppState| -> (i64, i64, i64, i64, i64, i64) {
        st.db
            .with(|c| {
                Ok((
                    c.query_row("SELECT COUNT(*) FROM workspaces", [], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM agents", [], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM channels", [], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM audit_ledger", [], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM ledger_heads", [], |r| r.get(0))?,
                ))
            })
            .unwrap()
    };
    let expected = counts(&st);
    assert!(expected.4 > 0, "no signed ledger entries were created");
    assert!(expected.5 > 0, "no ledger checkpoints were created");
    drop(st);

    // Backup from the scratch source, in local (systemd) mode.
    let dump = dir.join("backup.sql");
    let out = Command::new("bash")
        .arg("scripts/backup.sh")
        .env("AGHUB_BACKUP_MODE", "local")
        .env("AGHUB_DB", &src)
        .env("AGHUB_BIN", env!("CARGO_BIN_EXE_aghub"))
        .arg(dump.as_os_str())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "backup.sh failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(dump.exists(), "no dump was written");
    assert!(
        dir.join("backup.sql.ledger.key").exists(),
        "ledger key sidecar missing"
    );

    // Restore into a separate scratch database and verify it.
    let restored = dir.join("restored.db");
    let out = Command::new("bash")
        .arg("scripts/restore.sh")
        .env("AGHUB_RESTORE_TO", &restored)
        .env("AGHUB_BIN", env!("CARGO_BIN_EXE_aghub"))
        .arg(dump.as_os_str())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "restore.sh failed\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("ledger key matches all 1 workspace checkpoints"),
        "ledger verification missing from restore output: {stdout}"
    );

    // Data intact: same table contents as the source, ledger included.
    let conn = rusqlite::Connection::open_with_flags(
        restored.as_os_str().to_str().unwrap(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let got: (i64, i64, i64, i64, i64, i64) = (
        conn.query_row("SELECT COUNT(*) FROM workspaces", [], |r| r.get(0))
            .unwrap(),
        conn.query_row("SELECT COUNT(*) FROM agents", [], |r| r.get(0))
            .unwrap(),
        conn.query_row("SELECT COUNT(*) FROM channels", [], |r| r.get(0))
            .unwrap(),
        conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap(),
        conn.query_row("SELECT COUNT(*) FROM audit_ledger", [], |r| r.get(0))
            .unwrap(),
        conn.query_row("SELECT COUNT(*) FROM ledger_heads", [], |r| r.get(0))
            .unwrap(),
    );
    assert_eq!(got, expected, "restored row counts differ from the source");
    let body: String = conn
        .query_row("SELECT body FROM messages LIMIT 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        body, "backup roundtrip message",
        "restored message lost its body"
    );
    let restored_memory: String = conn
        .query_row(
            "SELECT content FROM memories WHERE content LIKE 'backup fts memory%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        restored_memory, fts_content,
        "restored TEXT lost bytes after an embedded NUL"
    );
    let fts_hits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM memories_fts WHERE memories_fts MATCH 'backup'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fts_hits, 1, "restored FTS index lost the memory row");
    let sig: String = conn
        .query_row("SELECT signature_hex FROM audit_ledger LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(!sig.is_empty(), "restored ledger entry lost its signature");

    // A wrong key must be rejected, proving the verification is real.
    let wrong = dir.join("wrong.key");
    std::fs::write(&wrong, "not-the-backup-signing-key-aaaaaaaaaaaaaaaaaaaa").unwrap();
    let poisoned = dir.join("poisoned.db");
    let out = Command::new("bash")
        .arg("scripts/restore.sh")
        .env("AGHUB_RESTORE_TO", &poisoned)
        .env("AGHUB_BIN", env!("CARGO_BIN_EXE_aghub"))
        .env("LEDGER_KEY", &wrong)
        .arg(dump.as_os_str())
        .output()
        .unwrap();
    assert!(!out.status.success(), "restore accepted a wrong ledger key");

    assert!(
        std::fs::remove_dir_all(&dir).is_ok(),
        "could not clean up test scratch dir"
    );
}
