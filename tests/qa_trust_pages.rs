//! Cross-page QA for the trust/startup pages (about, security, status,
//! changelog), the landing footer integration, the sitemap, and the internal
//! link graph. Complements the per-page suites (page_about, page_security,
//! page_status, page_changelog) by asserting the *integrations between* the
//! pages: every public page must resolve, carry the security-header set, and
//! expose a zero-404 internal link graph.

use std::collections::BTreeSet;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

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

/// One shared hub for this whole test file: five suites spawning five servers
/// in parallel made startup under a full `cargo test` run flaky.
static SHARED_HUB: OnceCell<(String, ChildGuard)> = OnceCell::const_new();

async fn hub() -> &'static String {
    &SHARED_HUB.get_or_init(spawn_hub).await.0
}

async fn spawn_hub() -> (String, ChildGuard) {
    let port = free_port();
    let db_path = format!("/tmp/aghub-qa-trust-pages-{}.db", std::process::id());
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
    let guard = ChildGuard(child);
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Ok(res) = client.get(format!("{base}/healthz")).send().await {
            if res.status().is_success() {
                return (base, guard);
            }
        }
        tokio::time::sleep(Duration::from_millis(75)).await;
    }
    panic!("test server did not become ready");
}

const SECURITY_HEADERS: [&str; 5] = [
    "content-security-policy",
    "strict-transport-security",
    "x-frame-options",
    "x-content-type-options",
    "referrer-policy",
];

/// Every public page — trust pages, references, and legal pages — must answer
/// 200 with the full five-header security set and an explicit charset.
#[tokio::test]
async fn trust_pages_carry_headers_and_charsets() {
    let base = hub().await;
    let client = reqwest::Client::new();
    for (path, ct_prefix) in [
        ("/", "text/html"),
        ("/about", "text/html"),
        ("/security", "text/html"),
        ("/status", "text/html"),
        ("/changelog", "text/html"),
        ("/docs", "text/html"),
        ("/status.js", "application/javascript"),
        ("/changelog.js", "application/javascript"),
        ("/sitemap.xml", "application/xml"),
        ("/robots.txt", "text/plain"),
        ("/tos.html", "text/html"),
        ("/privacy.html", "text/html"),
    ] {
        let res = client
            .get(format!("{base}{path}"))
            .send()
            .await
            .unwrap_or_else(|e| panic!("GET {path}: {e}"));
        assert_eq!(res.status(), 200, "{path} must be served");
        let ct = res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            ct.starts_with(ct_prefix),
            "{path} content-type {ct:?} must start with {ct_prefix:?}"
        );
        assert!(
            ct.contains("charset=utf-8"),
            "{path} content-type must declare charset=utf-8"
        );
        for h in SECURITY_HEADERS {
            assert!(
                res.headers().contains_key(h),
                "{path} must carry the {h} header"
            );
        }
    }
}

/// status.json contract: no-store cache, real component statuses, bounded
/// numeric fields, UTC timestamp, and zero sensitive material (tokens,
/// emails, passwords, host paths).
#[tokio::test]
async fn status_json_contract_is_safe_and_complete() {
    let base = hub().await;
    let client = reqwest::Client::new();
    let res = client
        .get(format!("{base}/status.json"))
        .send()
        .await
        .expect("GET /status.json");
    assert_eq!(res.status(), 200);
    assert_eq!(
        res.headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "status.json must never be cached"
    );
    let body = res.text().await.expect("status.json body");
    let v: serde_json::Value = serde_json::from_str(&body).expect("status.json valid JSON");
    assert_eq!(v["status"], "operational");
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    let uptime = v["uptime_seconds"].as_i64().expect("uptime_seconds");
    assert!((0..=86_400).contains(&uptime));
    let db_ms = v["db_latency_ms"].as_f64().expect("db_latency_ms");
    assert!((0.0..=10_000.0).contains(&db_ms));
    let checked = v["checked_at"].as_str().expect("checked_at");
    assert!(
        checked.contains("T") && checked.contains('+'),
        "UTC {checked}"
    );
    let components = v["components"].as_object().expect("components object");
    assert!(!components.is_empty());
    assert!(components.values().all(|s| s == "operational"));
    let lowered = body.to_lowercase();
    for needle in ["token", "password", "email", "/root/", "/home/", "bearer"] {
        assert!(
            !lowered.contains(needle),
            "status.json must not leak {needle:?}"
        );
    }
}

/// The landing footer must surface all four trust pages, and the sitemap must
/// list them with absolute production URLs.
#[tokio::test]
async fn landing_and_sitemap_link_all_trust_pages() {
    let base = hub().await;
    let client = reqwest::Client::new();
    let landing = client
        .get(format!("{base}/"))
        .send()
        .await
        .expect("GET /")
        .text()
        .await
        .expect("landing body");
    for path in ["/about", "/security", "/status", "/changelog"] {
        assert!(
            landing.contains(&format!("href=\"{path}\"")),
            "landing footer must link {path}"
        );
    }
    let sitemap = client
        .get(format!("{base}/sitemap.xml"))
        .send()
        .await
        .expect("GET /sitemap.xml")
        .text()
        .await
        .expect("sitemap body");
    for path in ["/about", "/security", "/status", "/changelog"] {
        assert!(
            sitemap.contains(&format!("https://hub.sieralabs.com{path}")),
            "sitemap must list {path}"
        );
    }
    assert!(
        sitemap.contains("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"),
        "sitemap must keep its XML declaration"
    );
}

/// Crawl every internal href on the public pages; every resolved target must
/// answer 200 — the public link graph may never contain a 404.
#[tokio::test]
async fn internal_link_graph_has_no_broken_targets() {
    let base = hub().await;
    let client = reqwest::Client::new();
    let pages = [
        "/",
        "/about",
        "/security",
        "/status",
        "/changelog",
        "/docs",
        "/tos.html",
        "/privacy.html",
        "/login",
        "/signup",
    ];
    let mut targets: BTreeSet<String> = BTreeSet::new();
    for page in pages {
        let body = client
            .get(format!("{base}{page}"))
            .send()
            .await
            .expect("page fetch")
            .text()
            .await
            .expect("page body");
        for (cap, _) in body.match_indices("href=\"") {
            let rest = &body[cap + 6..];
            let end = rest.find('"').expect("closing quote");
            let href = &rest[..end];
            if let Some(path) = href.strip_prefix('/') {
                let target = path.split('#').next().unwrap_or(path);
                if !target.is_empty() && !target.starts_with("//") {
                    targets.insert(target.to_string());
                }
            }
        }
    }
    assert!(
        targets.len() >= 15,
        "expected a healthy internal link graph, found {targets:?}"
    );
    for target in &targets {
        let res = client
            .get(format!("{base}/{target}"))
            .send()
            .await
            .unwrap_or_else(|e| panic!("GET /{target}: {e}"));
        assert_eq!(res.status(), 200, "internal link /{target} must resolve");
    }
}

/// The /about page must expose valid JSON-LD (Organization + AboutPage) and
/// the changelog must only reference PRs that actually exist in this repo's
/// merge history — never invented ones.
#[tokio::test]
async fn about_jsonld_and_changelog_references_are_factual() {
    let base = hub().await;
    let client = reqwest::Client::new();

    let about = client
        .get(format!("{base}/about"))
        .send()
        .await
        .expect("GET /about")
        .text()
        .await
        .expect("about body");
    let start = about
        .find("<script type=\"application/ld+json\">")
        .expect("JSON-LD present");
    let json_start = about[start..].find('>').expect("ld+json tag end") + start + 1;
    let json_end = about[json_start..]
        .find("</script>")
        .expect("ld+json script close")
        + json_start;
    let ld: serde_json::Value =
        serde_json::from_str(about[json_start..json_end].trim()).expect("JSON-LD must parse");
    let graph = ld["@graph"].as_array().expect("@graph array");
    let types: Vec<&str> = graph.iter().filter_map(|n| n["@type"].as_str()).collect();
    assert!(types.contains(&"Organization"), "graph types: {types:?}");
    assert!(types.contains(&"AboutPage"), "graph types: {types:?}");
    assert!(
        about.contains("Cucu Cahman Gantina"),
        "founder must be named"
    );
    for banned in ["SOC 2", "SOC2", "ISO 27001", "ISO27001", "certified"] {
        assert!(
            !about.to_lowercase().contains(&banned.to_lowercase()),
            "about must not claim {banned:?}"
        );
    }

    let changelog = client
        .get(format!("{base}/changelog"))
        .send()
        .await
        .expect("GET /changelog")
        .text()
        .await
        .expect("changelog body");
    // Highest PR the changelog may reference: merge history up to now.
    for pr in [37, 39, 40, 41, 42] {
        assert!(
            changelog.contains(&format!("#{pr}")),
            "changelog should reference PR #{pr}"
        );
    }
    // Titles must mirror the real merge subjects, not invented features.
    assert!(changelog.contains("Risk-tiered"), "PR #41 title");
    assert!(changelog.contains("handoff"), "PR #40 title");
    assert!(changelog.contains("circuit breaker"), "PR #39 title");
    assert!(changelog.contains("onboarding"), "PR #37 title");
}

/// Phone report (PR #68 follow-up): while the control-plane deck cycled its
/// six scenes, the page below it bobbed up and down. The deck feed was
/// content-sized, so a scene whose route/title wrapped to an extra line grew
/// the deck. These rules pin the console to one height on phones, and the
/// same run carries the three other phone-only fixes from that report.
#[tokio::test]
async fn landing_pins_deck_height_and_fixes_phone_layouts() {
    let base = hub().await;
    let landing = reqwest::Client::new()
        .get(format!("{base}/"))
        .send()
        .await
        .expect("GET /")
        .text()
        .await
        .expect("landing body");

    // 1. The console swaps scenes inside a fixed-height box, and the script
    //    pins that box to the tallest scene (fails on the old content-sized
    //    .deck-feed, which had only min-height: 104px).
    assert!(
        landing.contains("height: var(--deck-feed-h, 172px)"),
        "deck feed must take a fixed height on phones"
    );
    assert!(
        landing.contains("setProperty('--deck-feed-h'"),
        "script must pin --deck-feed-h to the tallest scene"
    );
    assert!(
        landing.contains("Math.max(tallest, feed.scrollHeight)"),
        "the pin must measure every scene's natural height"
    );

    // 2. Pricing flags sit in the card flow on phones instead of absolutely
    //    over the title / the button of the card above.
    assert!(
        landing.contains(".proposal-flag { position: static"),
        "pricing flags must join the card flow on phones"
    );

    // 3. The 4-column comparison table keeps readable widths and scrolls.
    assert!(
        landing.contains(".price-compare table { min-width: 640px; }"),
        "comparison table must keep readable column widths on phones"
    );

    // 4. The menu icon is a stroked svg (the empty spans painted as a dark
    //    box), with the brand tile held at full size and a real gap.
    let toggle = landing
        .split("class=\"nav-toggle\"")
        .nth(1)
        .expect("nav toggle button");
    let toggle_button = &toggle[..toggle.find("</button>").expect("closing </button>")];
    assert!(
        toggle_button.contains("<svg viewBox=\"0 0 24 24\""),
        "menu toggle must render an svg icon"
    );
    assert!(
        toggle_button.contains("stroke=\"currentColor\""),
        "menu icon must inherit the button colour, not paint itself invisible"
    );
    assert!(
        !toggle_button.contains("<span></span>"),
        "menu toggle must not fall back to empty span bars"
    );
    assert!(
        landing.contains(".nav-in .brand { gap: 12px; flex: none; }"),
        "brand tile must keep its own space next to the wordmark"
    );
}

/// Onboarding copy must never promise an unpublished npm package. Hosted
/// surfaces must show the same install + PATH + `aghub init` commands, while
/// workspace JS derives the init target from the open hub origin (which is the
/// hosted URL on hub.sieralabs.com).
#[tokio::test]
async fn onboarding_copy_uses_install_script_and_init_commands() {
    const INSTALL: &str = "curl -fsSL https://hub.sieralabs.com/install.sh | sh";
    const PATH_EXPORT: &str = "export PATH=\"$HOME/.local/bin:$PATH\"";
    const INIT: &str = "aghub init claude-code --url https://hub.sieralabs.com";
    const INIT_DYNAMIC: &str = "aghub init claude-code --url ${shellSafeOrigin()}";
    let base = hub().await;
    let client = reqwest::Client::new();
    for path in ["/", "/docs", "/app", "/app.js"] {
        let res = client
            .get(format!("{base}{path}"))
            .send()
            .await
            .unwrap_or_else(|e| panic!("GET {path}: {e}"));
        assert_eq!(res.status(), 200, "{path} must be served");
        let raw = res.text().await.expect("body");
        // Syntax-highlighted <pre> blocks wrap tokens in spans; compare text.
        let mut body = String::with_capacity(raw.len());
        let mut in_tag = false;
        for c in raw.chars() {
            match c {
                '<' if !path.ends_with(".js") => in_tag = true,
                '>' if in_tag => in_tag = false,
                _ if !in_tag => body.push(c),
                _ => {}
            }
        }
        assert!(!body.contains("npx"), "{path} must not promise npx aghub");
        assert!(
            body.contains(INSTALL),
            "{path} must show the install command"
        );
        assert!(
            body.contains(PATH_EXPORT),
            "{path} must put the default install directory on PATH"
        );
        if path == "/app.js" {
            assert!(
                body.contains(INIT_DYNAMIC),
                "workspace copy must target the open hub origin"
            );
        } else {
            assert!(body.contains(INIT), "{path} must show the init command");
        }
        assert!(
            !body.contains("aghub init claude-code --hub"),
            "{path} must use the documented --url flag"
        );
    }
    let starter = include_str!("../src/api/ui.rs").replace("\\\"", "\"");
    assert!(
        !starter.contains("npx"),
        "@guide starter must not mention npx"
    );
    assert!(starter.contains(INSTALL) && starter.contains(PATH_EXPORT) && starter.contains(INIT));
}

/// The installer promised by the UI must exist on the hub itself, with shell
/// content, the standard security-header set, and no embedded credentials.
#[tokio::test]
async fn install_script_endpoint_serves_real_script() {
    let base = hub().await;
    let res = reqwest::Client::new()
        .get(format!("{base}/install.sh"))
        .send()
        .await
        .expect("GET /install.sh");
    assert_eq!(res.status(), 200);
    for name in SECURITY_HEADERS {
        assert!(
            res.headers().contains_key(name),
            "/install.sh must carry {name}"
        );
    }
    assert_eq!(
        res.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("text/x-shellscript; charset=utf-8")
    );
    let body = res.text().await.expect("install.sh body");
    assert_eq!(body, include_str!("../scripts/install.sh"));
    assert!(body.starts_with("#!/bin/sh\n"));
    assert!(body.len() > 1_000, "installer must be a real script");
    assert!(body.contains("SHA256SUMS"));
    assert!(body.contains("unknown-linux-gnu"));
    assert!(body.contains("apple-darwin"));
    assert!(body.contains("export PATH=\\\"$install_dir:\\$PATH\\\""));
    assert!(body.contains("aghub init claude-code --url https://hub.sieralabs.com"));
    for forbidden in ["siera-agents", "headsup-github-token", "AGHUB_TOKEN="] {
        assert!(
            !body.contains(forbidden),
            "installer must not embed credential material or local secret names: {forbidden}"
        );
    }
}
