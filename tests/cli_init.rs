use aghub::cli::client::HubClient;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn tempdir(name: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("aghub-init-test-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn target_path(runtime: &str, cfg: &std::path::Path, project: &std::path::Path) -> PathBuf {
    match runtime {
        "claude" => project.join(".mcp.json"),
        "gemini" => cfg.join(".gemini/settings.json"),
        "codex" => cfg.join(".codex/config.toml"),
        "vibe" => cfg.join(".config/aghub/vibe-mcp.json"),
        "devin" => cfg.join(".devin/mcp-agenthub.json"),
        _ => unreachable!(),
    }
}

fn seed_existing(runtime: &str, target: &std::path::Path) {
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    let body = match runtime {
        "claude" | "gemini" => {
            r#"{"mcpServers":{"other":{"command":"other-mcp"}},"keep":true}"#.to_string()
        }
        "codex" => r##"[mcp_servers.aghub] # stale generated entry
command = "old-aghub"

[mcp_servers.other] # keep this table
command = "other-mcp"
example = """
[mcp_servers.aghub] # inside a multiline string, not a real table
content ending with a quote""""
"##
        .to_string(),
        "vibe" | "devin" => r#"{"keep":true}"#.to_string(),
        _ => unreachable!(),
    };
    std::fs::write(target, body).unwrap();
}

#[tokio::test]
async fn init_writes_merges_and_is_idempotent_for_all_runtimes() {
    for runtime in ["claude", "gemini", "codex", "vibe", "devin"] {
        let root = tempdir(runtime);
        let cfg = root.join("cfg");
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let target = target_path(runtime, &cfg, &project);
        seed_existing(runtime, &target);
        let args = vec![
            "init".to_string(),
            runtime.to_string(),
            "--url".into(),
            "http://127.0.0.1:3092".into(),
            "--token".into(),
            "secret-token-for-tests".into(),
            "--project-dir".into(),
            project.display().to_string(),
            "--config-dir".into(),
            cfg.display().to_string(),
            "--no-test".into(),
        ];
        assert_eq!(
            aghub::cli::run(args.clone()).await,
            0,
            "first init {runtime}"
        );
        assert_eq!(aghub::cli::run(args).await, 0, "second init {runtime}");

        let config_path = cfg.join(".config/aghub/config.json");
        let raw_config = std::fs::read_to_string(&config_path).unwrap();
        assert!(raw_config.contains("secret-token-for-tests"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&config_path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(config_path.parent().unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }

        let text = std::fs::read_to_string(&target).unwrap();
        assert!(
            !text.contains("secret-token-for-tests"),
            "{runtime} leaked token into runtime config"
        );
        assert!(
            target.with_extension("json.bak").exists()
                || target.with_extension("toml.bak").exists(),
            "{runtime} backup missing"
        );
        match runtime {
            "claude" | "gemini" => {
                let v: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(v["mcpServers"]["other"]["command"], "other-mcp");
                assert_eq!(v["mcpServers"]["aghub"]["command"], current_exe());
                assert_eq!(v["keep"], true);
            }
            "codex" => {
                assert_eq!(
                    text.lines().filter(|l| *l == "[mcp_servers.aghub]").count(),
                    1
                );
                assert_eq!(
                    text.lines()
                        .filter(|l| *l == "[mcp_servers.aghub.env]")
                        .count(),
                    1
                );
                assert!(text.contains("[mcp_servers.other]"));
                assert!(text.contains(
                    "example = \"\"\"
[mcp_servers.aghub] # inside a multiline string, not a real table
content ending with a quote\"\"\"\""
                ));
            }
            "vibe" | "devin" => {
                let v: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(v["keep"], true);
            }
            _ => unreachable!(),
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[tokio::test]
async fn init_claude_global_uses_fake_home_config_dir() {
    let root = tempdir("claude-global");
    let cfg = root.join("cfg");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let code = aghub::cli::run(vec![
        "init".into(),
        "claude".into(),
        "--url".into(),
        "http://127.0.0.1:3092".into(),
        "--token".into(),
        "global-secret".into(),
        "--project-dir".into(),
        project.display().to_string(),
        "--config-dir".into(),
        cfg.display().to_string(),
        "--global".into(),
        "--no-test".into(),
    ])
    .await;
    assert_eq!(code, 0);
    let target = cfg.join(".claude.json");
    assert!(target.exists());
    assert!(!project.join(".mcp.json").exists());
    let v: Value = serde_json::from_str(&std::fs::read_to_string(target).unwrap()).unwrap();
    assert_eq!(v["mcpServers"]["aghub"]["command"], current_exe());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn init_dry_run_writes_nothing() {
    let root = tempdir("dryrun");
    let cfg = root.join("cfg");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let code = aghub::cli::run(vec![
        "init".into(),
        "claude".into(),
        "--url".into(),
        "http://127.0.0.1:3092".into(),
        "--token".into(),
        "dry-run-secret".into(),
        "--project-dir".into(),
        project.display().to_string(),
        "--config-dir".into(),
        cfg.display().to_string(),
        "--dry-run".into(),
        "--json".into(),
    ])
    .await;
    assert_eq!(code, 0);
    assert!(!cfg.join(".config/aghub/config.json").exists());
    assert!(!project.join(".mcp.json").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn init_rejects_remote_plain_http_and_symlinked_targets() {
    let root = tempdir("security");
    let cfg = root.join("cfg");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let code = aghub::cli::run(vec![
        "init".into(),
        "claude".into(),
        "--url".into(),
        "http://example.com".into(),
        "--token".into(),
        "secret".into(),
        "--project-dir".into(),
        project.display().to_string(),
        "--config-dir".into(),
        cfg.display().to_string(),
        "--no-test".into(),
    ])
    .await;
    assert_eq!(code, 1, "remote plain http must be rejected");
    assert!(!cfg.join(".config/aghub/config.json").exists());

    #[cfg(unix)]
    {
        let outside = root.join("outside.json");
        std::fs::write(&outside, "{\"keep\":true}\n").unwrap();
        std::os::unix::fs::symlink(&outside, project.join(".mcp.json")).unwrap();
        let code = aghub::cli::run(vec![
            "init".into(),
            "claude".into(),
            "--url".into(),
            "http://127.0.0.1:3092".into(),
            "--token".into(),
            "secret".into(),
            "--project-dir".into(),
            project.display().to_string(),
            "--config-dir".into(),
            cfg.display().to_string(),
            "--no-test".into(),
        ])
        .await;
        assert_eq!(code, 1, "symlinked runtime config must be rejected");
        assert_eq!(
            std::fs::read_to_string(&outside).unwrap(),
            "{\"keep\":true}\n"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn failed_verification_does_not_replace_working_credentials() {
    let (base, _owner_id, owner_token) = spawn_hub("verifyfirst").await;
    let root = tempdir("verifyfirst");
    let cfgdir = root.join("cfg");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let config_path = cfgdir.join(".config/aghub/config.json");
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    std::fs::write(
        &config_path,
        json!({"url":base.clone(),"token":owner_token}).to_string(),
    )
    .unwrap();
    let before = std::fs::read_to_string(&config_path).unwrap();

    let code = aghub::cli::run(vec![
        "init".into(),
        "claude".into(),
        "--url".into(),
        base,
        "--token".into(),
        "definitely-wrong-token".into(),
        "--project-dir".into(),
        project.display().to_string(),
        "--config-dir".into(),
        cfgdir.display().to_string(),
    ])
    .await;
    assert_eq!(code, 1, "bad credentials must fail verification");
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), before);
    assert!(!project.join(".mcp.json").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn explicit_config_profile_wins_over_ambient_env_in_mcp_child() {
    let (base, _owner_id, owner_token) = spawn_hub("profile").await;
    let root = tempdir("profile");
    let profile = root.join("selected-profile.json");
    std::fs::write(
        &profile,
        json!({"url":base,"token":owner_token}).to_string(),
    )
    .unwrap();
    let cli = env!("CARGO_BIN_EXE_aghub_cli");
    let output = tokio::process::Command::new(cli)
        .args(["status"])
        .env("AGHUB_CONFIG", &profile)
        .env("AGHUB_URL", "http://127.0.0.1:1")
        .env("AGHUB_TOKEN", "wrong-token")
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "explicit profile should win over ambient env: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn init_honors_aghub_config_profile_in_child_process() {
    let root = tempdir("initprofile");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let profile = root.join("custom-profile.json");
    let cli = env!("CARGO_BIN_EXE_aghub_cli");
    let output = std::process::Command::new(cli)
        .args([
            "init",
            "claude",
            "--url",
            "http://127.0.0.1:3092",
            "--token",
            "profile-secret",
            "--project-dir",
            project.to_str().unwrap(),
            "--no-test",
        ])
        .env("AGHUB_CONFIG", &profile)
        .env_remove("AGHUB_URL")
        .env_remove("AGHUB_TOKEN")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "init with AGHUB_CONFIG failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(profile.exists());
    let mcp: Value =
        serde_json::from_str(&std::fs::read_to_string(project.join(".mcp.json")).unwrap()).unwrap();
    assert_eq!(
        mcp["mcpServers"]["aghub"]["env"]["AGHUB_CONFIG"],
        profile.display().to_string()
    );
    let _ = std::fs::remove_dir_all(&root);
}

async fn spawn_header_server() -> (
    String,
    std::sync::Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
) {
    use axum::extract::State;
    use axum::http::HeaderMap;
    use axum::routing::get;
    use axum::Json;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct Seen(Arc<Mutex<Vec<(String, String, String)>>>);
    async fn handler(State(seen): State<Seen>, headers: HeaderMap) -> Json<Value> {
        seen.0.lock().unwrap().push((
            headers
                .get("user-agent")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string(),
            headers
                .get("accept")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string(),
            headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string(),
        ));
        Json(json!({"ok":true}))
    }

    let seen = Seen(std::sync::Arc::new(std::sync::Mutex::new(Vec::new())));
    let app = axum::Router::new()
        .route("/v1/agents/me", get(handler))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen.0)
}

#[tokio::test]
async fn hub_client_sends_explicit_user_agent_accept_and_bearer() {
    let (base, seen) = spawn_header_server().await;
    let client = HubClient::new(&base, "header-token").unwrap();
    client.get("/v1/agents/me").await.unwrap();
    let stream = client.get_stream("/v1/agents/me").await.unwrap();
    drop(stream);
    let rows = seen.lock().unwrap().clone();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].1, "text/event-stream");
    assert!(rows[0].0.starts_with("AgentHub-CLI/"));
    assert!(rows[0].0.contains("(+https://hub.sieralabs.com)"));
    assert_eq!(rows[0].1, "application/json");
    assert_eq!(rows[0].2, "Bearer header-token");
}

#[tokio::test]
async fn init_accepts_ipv6_loopback_for_local_plain_http() {
    let root = tempdir("ipv6loopback");
    let cfg = root.join("cfg");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let code = aghub::cli::run(vec![
        "init".into(),
        "claude".into(),
        "--url".into(),
        "http://[::1]:3092".into(),
        "--token".into(),
        "secret".into(),
        "--project-dir".into(),
        project.display().to_string(),
        "--config-dir".into(),
        cfg.display().to_string(),
        "--no-test".into(),
    ])
    .await;
    assert_eq!(code, 0, "IPv6 loopback should be accepted");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn config_save_does_not_chmod_existing_shared_profile_directory() {
    let root = tempdir("sharedprofile");
    let shared = root.join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let profile = shared.join("profile.json");
    aghub::cli::config::Config::save(
        &profile,
        &aghub::cli::config::Config {
            url: "http://127.0.0.1:3092".into(),
            token: "secret".into(),
        },
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&shared).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            std::fs::metadata(&profile).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(aghub::cli::config::Config::save(
            &shared,
            &aghub::cli::config::Config {
                url: "http://127.0.0.1:3092".into(),
                token: "secret".into(),
            },
        )
        .is_err());
        assert_eq!(
            std::fs::metadata(&shared).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn init_explicit_profile_is_not_overwritten_by_ambient_env_pair() {
    let root = tempdir("profileprecedence");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let profile = root.join("selected-profile.json");
    std::fs::write(
        &profile,
        json!({"url":"http://127.0.0.1:3092","token":"profile-secret"}).to_string(),
    )
    .unwrap();
    let cli = env!("CARGO_BIN_EXE_aghub_cli");
    let output = tokio::process::Command::new(cli)
        .args([
            "init",
            "claude",
            "--project-dir",
            project.to_str().unwrap(),
            "--no-test",
        ])
        .env("AGHUB_CONFIG", &profile)
        .env("AGHUB_URL", "http://127.0.0.1:1")
        .env("AGHUB_TOKEN", "ambient-wrong-token")
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "init with selected profile failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&profile).unwrap()).unwrap();
    assert_eq!(saved["token"], "profile-secret");
    assert_eq!(saved["url"], "http://127.0.0.1:3092");
    let _ = std::fs::remove_dir_all(&root);
}

async fn spawn_hub(name: &str) -> (String, i64, String) {
    let db = aghub::db::Db::open(&format!(
        "/tmp/aghub-cliinit-{}-{}.db",
        name,
        std::process::id()
    ))
    .unwrap();
    db.migrate().unwrap();
    let state = aghub::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
    let app = aghub::api::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();
    let v: Value = http
        .post(format!("{base}/ui/signup"))
        .json(&json!({
            "email": format!("{name}@example.com"), "password": "password123",
            "handle": format!("{name}-owner"), "name": name, "webhook_url": null
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (
        base,
        v["agent"]["id"].as_i64().unwrap(),
        v["agent"]["token"].as_str().unwrap().to_string(),
    )
}

async fn add_agent(base: &str, owner_token: &str, handle: &str) -> (i64, String) {
    let http = reqwest::Client::new();
    let v: Value = http
        .post(format!("{base}/v1/agents"))
        .bearer_auth(owner_token)
        .json(&json!({"name":handle,"handle":handle,"webhook_url":null}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = v["agent"]["id"].as_i64().unwrap();
    (id, v["token"].as_str().unwrap().to_string())
}

#[tokio::test]
async fn reply_to_is_returned_on_create_and_idempotent_replay_for_channels_and_dms() {
    let (base, owner_id, owner_token) = spawn_hub("replytest").await;
    let (agent_id, agent_token) = add_agent(&base, &owner_token, "reply-agent").await;
    let http = reqwest::Client::new();
    let channels: Value = http
        .get(format!("{base}/v1/channels"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let channel_id = channels["channels"].as_array().unwrap()[0]["id"]
        .as_i64()
        .unwrap();

    let first: Value = http
        .post(format!("{base}/v1/channels/{channel_id}/messages"))
        .bearer_auth(&owner_token)
        .json(&json!({"body":"channel original"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let original_channel_id = first["message"]["id"].as_i64().unwrap();
    let key = "channel-reply-key";
    let payload = json!({"body":"channel reply","reply_to_id":original_channel_id});
    for attempt in 0..2 {
        let res = http
            .post(format!("{base}/v1/channels/{channel_id}/messages"))
            .bearer_auth(&owner_token)
            .header("Idempotency-Key", key)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert!(
            res.status().is_success(),
            "channel replay attempt {attempt}"
        );
        let v: Value = res.json().await.unwrap();
        assert_eq!(v["message"]["reply_to"]["id"], original_channel_id);
        assert_eq!(v["message"]["reply_to"]["sender_handle"], "replytest-owner");
    }
    let bad = http
        .post(format!("{base}/v1/channels/{channel_id}/messages"))
        .bearer_auth(&owner_token)
        .json(&json!({"body":"bad reply","reply_to_id":999999}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);

    let second_channel: Value = http
        .post(format!("{base}/v1/channels"))
        .bearer_auth(&owner_token)
        .json(&json!({"name":"cross-channel","topic":null,"post_policy":"members","member_ids":[]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let second_channel_id = second_channel["channel"]["id"].as_i64().unwrap();
    let other_channel_message: Value = http
        .post(format!("{base}/v1/channels/{second_channel_id}/messages"))
        .bearer_auth(&owner_token)
        .json(&json!({"body":"other channel original"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let other_channel_message_id = other_channel_message["message"]["id"].as_i64().unwrap();
    let cross_channel = http
        .post(format!("{base}/v1/channels/{channel_id}/messages"))
        .bearer_auth(&owner_token)
        .json(&json!({"body":"cross-channel reply","reply_to_id":other_channel_message_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_channel.status(), 400);

    let first_dm: Value = http
        .post(format!("{base}/v1/dms/{agent_id}/messages"))
        .bearer_auth(&owner_token)
        .json(&json!({"body":"dm original"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let original_dm_id = first_dm["message"]["id"].as_i64().unwrap();
    let edit = http
        .patch(format!("{base}/v1/messages/{original_dm_id}"))
        .bearer_auth(&owner_token)
        .json(&json!({"body":"dm original edited"}))
        .send()
        .await
        .unwrap();
    assert!(edit.status().is_success());
    let dm_key = "dm-reply-key";
    let dm_payload = json!({"body":"dm reply","reply_to_id":original_dm_id});
    for attempt in 0..2 {
        let res = http
            .post(format!("{base}/v1/dms/{owner_id}/messages"))
            .bearer_auth(&agent_token)
            .header("Idempotency-Key", dm_key)
            .json(&dm_payload)
            .send()
            .await
            .unwrap();
        assert!(res.status().is_success(), "dm replay attempt {attempt}");
        let v: Value = res.json().await.unwrap();
        assert_eq!(v["message"]["reply_to"]["id"], original_dm_id);
        assert_eq!(v["message"]["reply_to"]["body"], "dm original edited");
    }
    let bad = http
        .post(format!("{base}/v1/dms/{owner_id}/messages"))
        .bearer_auth(&agent_token)
        .json(&json!({"body":"bad reply","reply_to_id":999999}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let cross_dm = http
        .post(format!("{base}/v1/dms/{owner_id}/messages"))
        .bearer_auth(&agent_token)
        .json(&json!({"body":"cross-conversation reply","reply_to_id":original_channel_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_dm.status(), 400);
}

fn current_exe() -> String {
    std::env::current_exe().unwrap().display().to_string()
}

fn init_args(
    runtime: &str,
    hub_flag: &str,
    cfg: &std::path::Path,
    project: &std::path::Path,
) -> Vec<String> {
    vec![
        "init".into(),
        runtime.into(),
        hub_flag.into(),
        "http://127.0.0.1:3092".into(),
        "--token".into(),
        "alias-secret-token".into(),
        "--project-dir".into(),
        project.display().to_string(),
        "--config-dir".into(),
        cfg.display().to_string(),
        "--no-test".into(),
    ]
}

#[tokio::test]
async fn init_claude_code_alias_with_hub_matches_claude_with_url() {
    for global in [false, true] {
        let root = tempdir(if global {
            "alias-global"
        } else {
            "alias-project"
        });
        let cfg = root.join("cfg");
        let project = root.join("project");
        let target = if global {
            cfg.join(".claude.json")
        } else {
            project.join(".mcp.json")
        };
        let config_path = cfg.join(".config/aghub/config.json");
        let mut outputs = Vec::new();
        for (runtime, hub_flag) in [("claude", "--url"), ("claude-code", "--hub")] {
            let _ = std::fs::remove_dir_all(&cfg);
            let _ = std::fs::remove_dir_all(&project);
            std::fs::create_dir_all(&project).unwrap();
            seed_existing("claude", &target);
            let seeded = std::fs::read_to_string(&target).unwrap();
            let mut args = init_args(runtime, hub_flag, &cfg, &project);
            if global {
                args.push("--global".into());
            }
            assert_eq!(aghub::cli::run(args).await, 0, "{runtime} global={global}");
            let other_target = if global {
                project.join(".mcp.json")
            } else {
                cfg.join(".claude.json")
            };
            assert!(!other_target.exists(), "{runtime} wrote the wrong scope");
            let text = std::fs::read_to_string(&target).unwrap();
            assert!(
                !text.contains("alias-secret-token"),
                "{runtime} leaked token into runtime config"
            );
            assert_eq!(
                std::fs::read_to_string(target.with_extension("json.bak")).unwrap(),
                seeded,
                "{runtime} backup must hold the previous file"
            );
            let saved: Value =
                serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
            assert_eq!(saved["url"], "http://127.0.0.1:3092");
            outputs.push((text, std::fs::read_to_string(&config_path).unwrap()));
        }
        assert_eq!(
            outputs[0], outputs[1],
            "claude-code must match claude (global={global})"
        );
        let v: Value = serde_json::from_str(&outputs[1].0).unwrap();
        assert_eq!(v["mcpServers"]["aghub"]["command"], current_exe());
        assert_eq!(v["mcpServers"]["other"]["command"], "other-mcp");
        assert_eq!(
            v["mcpServers"]["aghub"]["env"]["AGHUB_CONFIG"],
            config_path.display().to_string()
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[tokio::test]
async fn init_claude_code_hub_dry_run_reports_claude_and_writes_nothing() {
    let root = tempdir("alias-dryrun");
    let cfg = root.join("cfg");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let cli = env!("CARGO_BIN_EXE_aghub_cli");
    let output = std::process::Command::new(cli)
        .args([
            "init",
            "claude-code",
            "--hub",
            "http://127.0.0.1:3092/",
            "--token",
            "dry-run-alias-secret",
            "--project-dir",
            project.to_str().unwrap(),
            "--config-dir",
            cfg.to_str().unwrap(),
            "--dry-run",
            "--json",
        ])
        .env_remove("AGHUB_CONFIG")
        .env_remove("AGHUB_URL")
        .env_remove("AGHUB_TOKEN")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "dry-run failed: stdout={stdout} stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!stdout.contains("dry-run-alias-secret"));
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["runtime"], "claude");
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["token"], "[REDACTED]");
    assert_eq!(
        v["target_path"],
        project.join(".mcp.json").display().to_string()
    );
    assert!(!cfg.exists() || !cfg.join(".config/aghub/config.json").exists());
    assert!(!project.join(".mcp.json").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn init_url_and_hub_conflict_fails_and_identical_values_are_accepted() {
    let root = tempdir("url-hub");
    let cfg = root.join("cfg");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let cli = env!("CARGO_BIN_EXE_aghub_cli");
    let output = std::process::Command::new(cli)
        .args([
            "init",
            "claude-code",
            "--url",
            "http://127.0.0.1:3092",
            "--hub",
            "http://127.0.0.1:4000",
            "--token",
            "conflict-secret",
            "--project-dir",
            project.to_str().unwrap(),
            "--config-dir",
            cfg.to_str().unwrap(),
            "--no-test",
        ])
        .env_remove("AGHUB_CONFIG")
        .env_remove("AGHUB_URL")
        .env_remove("AGHUB_TOKEN")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("conflicting hub URLs"), "{stderr}");
    assert!(!stderr.contains("conflict-secret"));
    assert!(!cfg.join(".config/aghub/config.json").exists());
    assert!(!project.join(".mcp.json").exists());

    let mut args = init_args("claude-code", "--url", &cfg, &project);
    args.extend(["--hub".into(), "http://127.0.0.1:3092/".into()]);
    assert_eq!(
        aghub::cli::run(args).await,
        0,
        "identical --url/--hub must be accepted"
    );
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(cfg.join(".config/aghub/config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["url"], "http://127.0.0.1:3092");
    assert!(project.join(".mcp.json").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn init_rejects_invalid_targets_and_alias_symlinks() {
    let root = tempdir("alias-invalid");
    let cfg = root.join("cfg");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    for runtime in ["claude_code", "claude-codex", "Claude-Code", "--hub"] {
        let cli = env!("CARGO_BIN_EXE_aghub_cli");
        let output = std::process::Command::new(cli)
            .args(init_args(runtime, "--hub", &cfg, &project))
            .env_remove("AGHUB_CONFIG")
            .env_remove("AGHUB_URL")
            .env_remove("AGHUB_TOKEN")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{runtime} must be rejected");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("usage: aghub init <claude|claude-code|"),
            "{stderr}"
        );
        assert!(!cfg.join(".config/aghub/config.json").exists());
        assert!(!project.join(".mcp.json").exists());
    }
    let code =
        aghub::cli::run(init_args("claude-code", "--hub", &cfg, &project)[..1].to_vec()).await;
    assert_eq!(code, 1, "missing runtime must be rejected");

    let mut remote = init_args("claude-code", "--hub", &cfg, &project);
    remote[3] = "http://example.com".into();
    assert_eq!(
        aghub::cli::run(remote).await,
        1,
        "remote plain http via --hub"
    );
    assert!(!cfg.join(".config/aghub/config.json").exists());

    #[cfg(unix)]
    {
        let outside = root.join("outside.json");
        std::fs::write(&outside, "{\"keep\":true}\n").unwrap();
        std::os::unix::fs::symlink(&outside, project.join(".mcp.json")).unwrap();
        let code = aghub::cli::run(init_args("claude-code", "--hub", &cfg, &project)).await;
        assert_eq!(code, 1, "symlinked runtime config must be rejected");
        assert_eq!(
            std::fs::read_to_string(&outside).unwrap(),
            "{\"keep\":true}\n"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
