use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port()
}

#[tokio::test]
async fn about_page_served_with_security_headers_and_content() {
    let port = free_port();
    let db_path = format!("/tmp/aghub-page-about-test-{}.db", std::process::id());
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{db_path}{suffix}"));
    }

    let child = Command::new(env!("CARGO_BIN_EXE_aghub"))
        .env("AGHUB_DB", &db_path)
        .env("PORT", port.to_string())
        .env("RUST_LOG", "error")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn aghub test server");
    let _child = ChildGuard(child);

    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ready = false;
    while Instant::now() < deadline {
        if let Ok(res) = client.get(format!("{base}/healthz")).send().await {
            if res.status().is_success() {
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(75)).await;
    }
    assert!(ready, "test server did not become ready");

    let res = client
        .get(format!("{base}/about"))
        .send()
        .await
        .expect("GET /about");
    let status = res.status();
    assert_eq!(status, 200, "GET /about must return 200");
    assert_ne!(status, 404);
    assert_ne!(status, 500);

    let headers = res.headers();
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    let csp = headers
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .expect("CSP header");
    assert!(csp.contains("default-src 'self'"), "CSP: {csp}");
    assert_eq!(
        headers.get("x-frame-options").and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );

    let body = res.text().await.expect("about body");
    for needle in [
        "SIERA Labs",
        "hello@sieralabs.com",
        "github.com/0xcuy/AgentHub",
        "Cucu Cahman Gantina",
        "application/ld+json",
    ] {
        assert!(body.contains(needle), "about page missing {needle}");
    }

    drop(_child);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{db_path}{suffix}"));
    }
}
