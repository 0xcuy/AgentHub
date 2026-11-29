use axum::http::header;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct TestServer {
    child: Child,
    db_path: String,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.db_path));
        }
    }
}

#[tokio::test]
async fn security_page_served_with_security_headers_and_honest_claims() {
    let binary = option_env!("CARGO_BIN_EXE_aghub").unwrap_or("target/debug/aghub");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);

    let db_path = format!(
        "/tmp/aghub-page-security-test-{}-{}.db",
        std::process::id(),
        port
    );
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{db_path}{suffix}"));
    }

    let child = Command::new(binary)
        .env("PORT", port.to_string())
        .env("AGHUB_DB", &db_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn aghub test server");
    let mut server = TestServer { child, db_path };

    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");
    let mut ready = false;
    for _ in 0..50 {
        if let Some(status) = server.child.try_wait().expect("check server process") {
            panic!("aghub test server exited early with {status}");
        }
        if client
            .get(format!("{base}/healthz"))
            .send()
            .await
            .is_ok()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ready, "aghub test server did not become ready");

    let res = client
        .get(format!("{base}/security"))
        .send()
        .await
        .expect("GET /security");
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    assert_eq!(
        res.headers().get(header::CONTENT_TYPE).expect("content type"),
        "text/html; charset=utf-8"
    );
    assert_eq!(
        res.headers().get(header::X_FRAME_OPTIONS).expect("xfo"),
        "DENY"
    );
    assert_eq!(
        res.headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .expect("nosniff"),
        "nosniff"
    );
    let hsts = res
        .headers()
        .get(header::STRICT_TRANSPORT_SECURITY)
        .expect("hsts")
        .to_str()
        .expect("hsts text");
    assert!(hsts.contains("max-age=31536000"));
    assert!(hsts.contains("includeSubDomains"));
    let csp = res
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .expect("csp")
        .to_str()
        .expect("csp text");
    assert!(csp.contains("frame-ancestors 'none'"));

    let html = res.text().await.expect("security html");
    for expected in [
        "Security architecture",
        "GET /v1/me/export",
        "privacy@sieralabs.com",
        "hello@sieralabs.com",
        "POST /v1/locks",
        "POST /v1/usage/report",
        "POST /v1/triage/check",
        "Idempotency-Key",
    ] {
        assert!(html.contains(expected), "security page missing {expected}");
    }
    assert!(!html.contains("<script"), "security page must not use inline scripts");
    assert!(
        !html.contains("SOC 2 Type II certified"),
        "must not claim false SOC 2 certification"
    );
    assert!(
        !html.contains("ISO 27001 certified"),
        "must not claim false ISO certification"
    );
}
