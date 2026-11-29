//! Integration tests for the public /changelog page served by the real binary.
//! The routes live in src/main.rs rather than the library router, so these
//! tests spawn the same server process users hit in production.

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

static COUNTER: AtomicU32 = AtomicU32::new(0);

struct TestServer {
    child: Child,
    base: String,
    db: String,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", self.db, suffix));
        }
    }
}

async fn start_server(name: &str) -> TestServer {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral test port");
    let port = listener.local_addr().expect("test port").port();
    drop(listener);
    let db = format!(
        "/tmp/aghub-changelog-test-{}-{}-{}.db",
        name,
        n,
        std::process::id()
    );
    let bin = option_env!("CARGO_BIN_EXE_aghub").unwrap_or("target/debug/aghub");
    let child = Command::new(bin)
        .env("PORT", port.to_string())
        .env("AGHUB_DB", &db)
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn aghub test server");
    let server = TestServer {
        child,
        base: format!("http://127.0.0.1:{port}"),
        db,
    };
    let client = reqwest::Client::new();
    for _ in 0..80 {
        if let Ok(res) = client.get(format!("{}/healthz", server.base)).send().await {
            if res.status().is_success() {
                return server;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("changelog test server did not become ready");
}

#[tokio::test]
async fn changelog_page_is_served_with_csp_and_real_repository_links() {
    let server = start_server("page").await;
    let res = reqwest::get(format!("{}/changelog", server.base))
        .await
        .expect("GET /changelog");
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let content_type = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        content_type.starts_with("text/html"),
        "content-type: {content_type}"
    );
    let csp = res
        .headers()
        .get(reqwest::header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(csp.contains("script-src 'self'"), "csp: {csp}");
    let body = res.text().await.expect("read changelog body");
    for expected in [
        "github.com/0xcuy/AgentHub",
        "PR #42",
        "PR #41",
        "PR #40",
        "PR #39",
        "PR #37",
        "4da09db",
        "a98f4bb",
        "aa5fc6a",
        "/changelog.js",
    ] {
        assert!(body.contains(expected), "missing {expected}");
    }
    assert!(
        !body.contains("<script>"),
        "changelog must not use inline scripts"
    );
}

#[tokio::test]
async fn changelog_script_is_served_as_application_javascript() {
    let server = start_server("script").await;
    let res = reqwest::get(format!("{}/changelog.js", server.base))
        .await
        .expect("GET /changelog.js");
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let content_type = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        content_type.starts_with("application/javascript"),
        "content-type: {content_type}"
    );
    let body = res.text().await.expect("read changelog.js body");
    assert!(body.contains("data-filter"));
    assert!(body.contains("date-group"));
}
