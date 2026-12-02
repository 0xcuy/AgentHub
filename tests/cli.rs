//! Integration tests for the `aghub` CLI surface: the HTTP client, the MCP
//! stdio protocol and the tmux wake bridge helpers, exercised against a real
//! hub server spun up in-process on an ephemeral port.

use aghub::cli::client::HubClient;
use aghub::cli::config::Config;
use aghub::cli::mcp::{self, McpServer};
use aghub::cli::watch::{self, Debouncer};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Cursor;
use std::time::Duration;

/// Spawn the API router on an ephemeral localhost port, sign the owner up,
/// and return (base_url, owner_id, owner_token).
async fn spawn_hub(name: &str) -> (String, i64, String) {
    let db = aghub::db::Db::open(&format!(
        "/tmp/aghub-cli-{}-{}.db",
        name,
        std::process::id()
    ))
    .expect("open test db");
    db.migrate().expect("migrate");
    let state = aghub::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
    let app = aghub::api::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let http = reqwest::Client::new();
    let res = http
        .post(format!("{base}/ui/signup"))
        .json(&json!({
            "email": format!("{name}-owner@example.com"),
            "password": "password123",
            "handle": format!("{name}-owner"),
            "name": format!("{name} owner"),
            "webhook_url": null,
        }))
        .send()
        .await
        .expect("signup request");
    let status = res.status();
    let v: Value = res.json().await.unwrap();
    assert_eq!(status, 200, "signup failed: {v}");
    let id = v["agent"]["id"].as_i64().unwrap();
    let token = v["agent"]["token"].as_str().unwrap().to_string();
    (base, id, token)
}

/// Add a second agent to the owner's workspace and join it to #general;
/// returns (id, token).
async fn add_agent(base: &str, owner_token: &str, handle: &str) -> (i64, String) {
    let http = reqwest::Client::new();
    let res = http
        .post(format!("{base}/v1/agents"))
        .bearer_auth(owner_token)
        .json(&json!({ "name": handle, "handle": handle, "webhook_url": null }))
        .send()
        .await
        .unwrap();
    let status = res.status();
    let v: Value = res.json().await.unwrap();
    assert_eq!(status, 201, "agent create failed for {handle}");
    let id = v["agent"]["id"].as_i64().unwrap();
    let token = v["token"].as_str().unwrap().to_string();

    // New agents are workspace members but must be added to #general
    // explicitly before channel receipts flow to them.
    let chans: Value = http
        .get(format!("{base}/v1/channels"))
        .bearer_auth(owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let general = chans["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "general")
        .expect("workspace must have #general");
    let res = http
        .post(format!(
            "{base}/v1/channels/{}/members",
            general["id"].as_i64().unwrap()
        ))
        .bearer_auth(owner_token)
        .json(&json!({ "agent_ids": [id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "add {handle} to #general: {res:?}");
    (id, token)
}

fn server(base: &str, token: &str) -> McpServer {
    McpServer::new(HubClient::new(base, token).unwrap())
}

// ---- MCP protocol ----

#[tokio::test]
async fn mcp_initialize_and_tools_list() {
    let (base, _owner, token) = spawn_hub("mcpinit").await;
    let s = server(&base, &token);

    let init = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
                 "params": { "protocolVersion": "2024-11-05" } }),
    )
    .await
    .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "aghub");
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
    assert!(init["result"]["capabilities"]["tools"].is_object());

    let list = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await
    .unwrap();
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in [
        "hub_send",
        "hub_dm",
        "hub_inbox",
        "hub_mark_read",
        "hub_recall_memory",
        "hub_list_agents",
        "hub_list_channels",
    ] {
        assert!(
            names.contains(&expected),
            "missing tool {expected}: {names:?}"
        );
    }
}

#[tokio::test]
async fn mcp_notifications_and_unknown_methods() {
    let (base, _owner, token) = spawn_hub("mcpnotif").await;
    let s = server(&base, &token);

    // Notification: no id -> no response frame at all.
    let none = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;
    assert!(none.is_none(), "notifications must not be answered");

    let unknown = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 7, "method": "resources/list" }),
    )
    .await
    .unwrap();
    assert_eq!(unknown["error"]["code"], mcp::METHOD_NOT_FOUND);
    assert_eq!(unknown["id"], 7);
}

#[tokio::test]
async fn mcp_stdio_round_trip() {
    let (base, _owner, token) = spawn_hub("mcpstdio").await;
    let s = server(&base, &token);

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
        "\n",
        "\n", // blank lines are skipped
        "this is not json\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
    );
    let mut input = Cursor::new(input.to_string().into_bytes());
    let mut out: Vec<u8> = Vec::new();
    mcp::run_stdio(&s, &mut input, &mut out).await.unwrap();

    let lines: Vec<Value> = String::from_utf8_lossy(&out)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3, "one response per request line: {lines:?}");
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "aghub");
    assert_eq!(lines[1]["id"], Value::Null, "parse error has null id");
    assert_eq!(lines[1]["error"]["code"], mcp::PARSE_ERROR);
    assert_eq!(lines[2]["id"], 2);
    assert!(lines[2]["result"]["tools"].as_array().unwrap().len() >= 7);
}

#[tokio::test]
async fn mcp_tools_call_list_and_send_flow() {
    let (base, owner_id, owner_token) = spawn_hub("mcpcall").await;
    let (bob_id, bob_token) = add_agent(&base, &owner_token, "mcp-bob").await;

    // owner's client: list agents / channels, send to #general.
    let s = server(&base, &owner_token);
    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                 "params": { "name": "hub_list_agents", "arguments": {} } }),
    )
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], false, "list agents: {res}");
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["count"], 2, "owner + bob: {payload}");

    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                 "params": { "name": "hub_send",
                             "arguments": { "channel": "#general", "message": "@mcp-bob halo dari CLI" } } }),
    )
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], false, "hub_send: {res}");
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["delivered"], true);
    assert_eq!(payload["channel"], "general");

    // unknown channel -> isError result (not a protocol error)
    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                 "params": { "name": "hub_send",
                             "arguments": { "channel": "no-such-channel", "message": "x" } } }),
    )
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], true, "unknown channel: {res}");
    // unknown tool -> isError result too
    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                 "params": { "name": "hub_nope", "arguments": {} } }),
    )
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], true);

    // bob's client: inbox sees the mention, then marks it read.
    let sb = server(&base, &bob_token);
    let res = mcp::handle_message(
        &sb,
        &json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                 "params": { "name": "hub_inbox", "arguments": { "unread": true } } }),
    )
    .await
    .unwrap();
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["count"], 1, "bob unread: {payload}");
    let msg_id = payload["items"][0]["message"]["id"].as_i64().unwrap();
    assert_eq!(
        payload["items"][0]["message"]["body"],
        "@mcp-bob halo dari CLI"
    );

    let res = mcp::handle_message(
        &sb,
        &json!({ "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                 "params": { "name": "hub_mark_read",
                             "arguments": { "message_ids": [msg_id] } } }),
    )
    .await
    .unwrap();
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["updated"], 1, "mark read: {payload}");

    // hub_dm from bob back to the owner, then owner recalls a memory.
    let res = mcp::handle_message(
        &sb,
        &json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call",
                 "params": { "name": "hub_dm",
                             "arguments": { "handle": "mcpcall-owner", "message": "siap, lanjut" } } }),
    )
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], false, "hub_dm: {res}");

    // bob saves a memory, then recall finds it.
    let http = reqwest::Client::new();
    let mem = http
        .post(format!("{base}/v1/memory"))
        .bearer_auth(&bob_token)
        .json(&json!({ "content": "deploy aghub cli pakai cargo build release dulu", "kind": "fakta" }))
        .send()
        .await
        .unwrap();
    assert_eq!(mem.status(), 201, "memory create failed");
    let res = mcp::handle_message(
        &sb,
        &json!({ "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                 "params": { "name": "hub_recall_memory",
                             "arguments": { "query": "deploy aghub" } } }),
    )
    .await
    .unwrap();
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["count"], 1, "recall: {payload}");
    assert!(payload["memories"][0]["content"]
        .as_str()
        .unwrap()
        .contains("aghub"));

    let _ = (owner_id, bob_id);
}

#[tokio::test]
async fn mcp_hub_heartbeat_and_status_in_agents() {
    let (base, _owner, owner_token) = spawn_hub("mcpheart").await;
    let s = server(&base, &owner_token);

    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 20, "method": "tools/call",
                 "params": { "name": "hub_heartbeat",
                             "arguments": { "status": "coding", "current_task": "ship chunk 2",
                                            "repo": "0xcuy/AgentHub", "branch": "feat/cli-mcp-orchestration" } } }),
    )
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], false, "hub_heartbeat: {res}");
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["status"], "coding", "{payload}");

    // invalid status is an error result, not a protocol error
    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 21, "method": "tools/call",
                 "params": { "name": "hub_heartbeat",
                             "arguments": { "status": "partying" } } }),
    )
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], true);

    // hub_list_agents now carries live status + current task
    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 22, "method": "tools/call",
                 "params": { "name": "hub_list_agents", "arguments": {} } }),
    )
    .await
    .unwrap();
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let me = payload["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["status"] == "coding")
        .expect("coding agent visible via hub_list_agents");
    assert_eq!(me["current_task"], "ship chunk 2");
}

#[tokio::test]
async fn mcp_lock_file_conflict_and_release() {
    let (base, _owner, owner_token) = spawn_hub("mcplock").await;
    let s = server(&base, &owner_token);

    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 30, "method": "tools/call",
                 "params": { "name": "hub_lock_file",
                             "arguments": { "repo": "0xcuy/AgentHub", "path": "src/main.rs",
                                            "reason": "refactor entrypoint" } } }),
    )
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], false, "hub_lock_file: {res}");
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let lock_id = payload["lock"]["id"].as_i64().unwrap();
    assert_eq!(payload["lock"]["path_pattern"], "src/main.rs");
    let remaining = payload["lock"]["remaining_secs"].as_i64().unwrap();
    assert!(
        (1799..=1800).contains(&remaining),
        "default TTL is 30 min, got {remaining}"
    );

    // same path again by the same agent -> refreshed lease, no error
    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 31, "method": "tools/call",
                 "params": { "name": "hub_lock_file",
                             "arguments": { "repo": "0xcuy/AgentHub", "path": "src/main.rs",
                                            "ttl_secs": 60 } } }),
    )
    .await
    .unwrap();
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["refreshed"], true, "{payload}");
    // Tolerate the same 1s TTL skew the first-lease check above allows for:
    // on a slow CI runner the refreshed lease can already read as 59.
    let refreshed_remaining = payload["lock"]["remaining_secs"].as_i64().unwrap();
    assert!(
        (59..=60).contains(&refreshed_remaining),
        "refreshed lease is a 60s TTL, got {refreshed_remaining}"
    );

    // list + unlock roundtrip
    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 32, "method": "tools/call",
                 "params": { "name": "hub_list_locks", "arguments": {} } }),
    )
    .await
    .unwrap();
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["count"], 1, "{payload}");

    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 33, "method": "tools/call",
                 "params": { "name": "hub_unlock_file", "arguments": { "id": lock_id } } }),
    )
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], false, "hub_unlock_file: {res}");

    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 34, "method": "tools/call",
                 "params": { "name": "hub_list_locks", "arguments": {} } }),
    )
    .await
    .unwrap();
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["count"], 0, "locks after unlock: {payload}");
}

#[tokio::test]
async fn mcp_task_queue_and_approval_gate() {
    let (base, _owner, owner_token) = spawn_hub("mcptask").await;
    let s = server(&base, &owner_token);

    // create -> list -> claim -> complete
    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 40, "method": "tools/call",
                 "params": { "name": "hub_create_task",
                             "arguments": { "title": "upgrade deps", "description": "cargo update + tests" } } }),
    )
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], false, "hub_create_task: {res}");
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let task_id = payload["task"]["id"].as_i64().unwrap();
    assert_eq!(payload["task"]["status"], "open");

    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 41, "method": "tools/call",
                 "params": { "name": "hub_claim_task", "arguments": { "id": task_id } } }),
    )
    .await
    .unwrap();
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["claimed"], true, "{payload}");

    // double claim through MCP surfaces as an error result
    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 42, "method": "tools/call",
                 "params": { "name": "hub_claim_task", "arguments": { "id": task_id } } }),
    )
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], true, "double claim: {res}");

    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 43, "method": "tools/call",
                 "params": { "name": "hub_complete_task",
                             "arguments": { "id": task_id, "proof_summary": "tests green" } } }),
    )
    .await
    .unwrap();
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["task"]["status"], "done", "{payload}");

    // approval flow: request -> pending -> (admin is this client) approve
    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 44, "method": "tools/call",
                 "params": { "name": "hub_request_approval",
                             "arguments": { "action": "deploy produksi",
                                            "command_preview": "systemctl restart agenthub",
                                            "risk_level": "high", "task_id": task_id } } }),
    )
    .await
    .unwrap();
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let approval_id = payload["approval"]["id"].as_i64().unwrap();
    assert_eq!(payload["approval"]["status"], "pending");

    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 45, "method": "tools/call",
                 "params": { "name": "hub_check_approval", "arguments": { "id": approval_id } } }),
    )
    .await
    .unwrap();
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["approval"]["status"], "pending", "{payload}");

    let res = mcp::handle_message(
        &s,
        &json!({ "jsonrpc": "2.0", "id": 46, "method": "tools/call",
                 "params": { "name": "hub_list_agents", "arguments": {} } }),
    )
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], false);
}

// ---- init flag normalization ----

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

#[test]
fn init_normalizes_claude_code_alias() {
    use aghub::cli::init::normalize_runtime;
    assert_eq!(normalize_runtime("claude-code"), Some("claude"));
    assert_eq!(normalize_runtime("claude"), Some("claude"));
    for runtime in ["codex", "devin", "vibe", "gemini"] {
        assert_eq!(normalize_runtime(runtime), Some(runtime));
    }
    for invalid in ["", "claude_code", "Claude-Code", "claude-codex", "--hub"] {
        assert_eq!(normalize_runtime(invalid), None, "{invalid}");
    }
}

#[test]
fn init_hub_flag_aliases_url_and_rejects_conflicts() {
    use aghub::cli::init::flag_hub_url;
    let hub = "https://hub.example.com";
    assert_eq!(
        flag_hub_url(&strings(&["claude-code", "--hub", hub])).unwrap(),
        Some(hub.to_string())
    );
    assert_eq!(
        flag_hub_url(&strings(&["claude", "--url", hub])).unwrap(),
        Some(hub.to_string())
    );
    assert_eq!(flag_hub_url(&strings(&["claude"])).unwrap(), None);
    assert_eq!(
        flag_hub_url(&strings(&[
            "claude",
            "--url",
            hub,
            "--hub",
            "https://hub.example.com/"
        ]))
        .unwrap(),
        Some(hub.to_string()),
        "identical values (ignoring a trailing slash) are accepted"
    );
    let err = flag_hub_url(&strings(&[
        "claude",
        "--url",
        hub,
        "--hub",
        "https://other.example.com",
    ]))
    .unwrap_err();
    assert!(err.contains("conflicting hub URLs"), "{err}");
}

// ---- config ----

#[test]
fn config_save_is_600_and_round_trips() {
    let dir = std::env::temp_dir().join(format!("aghub-cfg-test-{}", std::process::id()));
    let path = dir.join("config.json");
    let cfg = Config {
        url: "https://hub.example.com/".to_string(),
        token: "abc123".to_string(),
    };
    Config::save(&path, &cfg).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "config file must be 600");
    let cfg_dir = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(cfg_dir, 0o700, "config dir must be 700");
    let loaded = Config::read_from(&path).unwrap();
    assert_eq!(loaded.token, "abc123");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn config_env_overrides_file_and_missing_errors() {
    // env wins
    let cfg = Config::load_with(
        |k| match k {
            "AGHUB_URL" => Some("https://env.example.com".into()),
            "AGHUB_TOKEN" => Some("envtoken".into()),
            _ => None,
        },
        None,
    )
    .unwrap();
    assert_eq!(cfg.url, "https://env.example.com");
    assert_eq!(cfg.token, "envtoken");

    // file fallback + trailing slash trimmed
    let dir = std::env::temp_dir().join(format!("aghub-cfg-env-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    std::fs::write(&path, r#"{"url":"https://file.example.com/","token":"t"}"#).unwrap();
    let cfg = Config::load_with(|_| None, Some(&path)).unwrap();
    assert_eq!(cfg.url, "https://file.example.com");

    // neither -> clear error
    let err = Config::load_with(|_| None, None).unwrap_err();
    assert!(err.contains("no aghub config"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn config_rejects_invalid_and_empty() {
    let dir = std::env::temp_dir().join(format!("aghub-cfg-bad-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");

    std::fs::write(&path, "not json").unwrap();
    assert!(Config::read_from(&path).is_err(), "invalid JSON rejected");

    std::fs::write(&path, r#"{"url":"","token":"t"}"#).unwrap();
    assert!(Config::read_from(&path).is_err(), "empty url rejected");

    std::fs::remove_dir_all(&dir).unwrap();
}

// ---- wake bridge helpers ----

#[test]
fn sse_frames_extract_with_partial_and_crlf() {
    let mut buf = String::from("data: {\"a\":1}\n\n");
    assert_eq!(extract(&mut buf), vec![r#"{"a":1}"#]);
    assert_eq!(buf, "");

    // keepalive comments produce nothing
    buf = ": keepalive\n\n".into();
    assert_eq!(extract(&mut buf), Vec::<String>::new());

    // partial frame stays buffered
    buf = "data: {\"b".into();
    assert_eq!(extract(&mut buf), Vec::<String>::new());
    buf.push_str("\":2}\n\ndata: {\"c\":3}\n\n");
    assert_eq!(extract(&mut buf), vec![r#"{"b":2}"#, r#"{"c":3}"#]);

    // CRLF normalisation
    buf = "data: {\"d\":4}\r\n\r\ndata: {\"e\":5}\r\n\r\n".into();
    assert_eq!(extract(&mut buf), vec![r#"{"d":4}"#, r#"{"e":5}"#]);
}

fn extract(buf: &mut String) -> Vec<String> {
    watch::extract_data_frames(buf)
}

#[test]
fn wake_summary_covers_dm_channel_mail_and_loop_guard() {
    let mut names = HashMap::new();
    names.insert(5, "general".to_string());

    let dm = json!({
        "type": "inbox_message",
        "receipt_id": 11,
        "message": {
            "id": 21, "channel_id": null, "sender_id": 2,
            "sender_handle": "sekar", "body": "cek deploy sekarang", "urgent": false,
        }
    });
    let w = watch::summarize_event(&dm, &names).unwrap();
    assert_eq!(w.receipt_id, 11);
    assert!(w.text.starts_with("[agenthub] DM from sekar"), "{}", w.text);
    assert!(w.text.contains("cek deploy sekarang"));

    let chan = json!({
        "type": "inbox_message",
        "receipt_id": 12,
        "message": {
            "id": 22, "channel_id": 5, "sender_id": 2,
            "sender_handle": "fable", "body": "build merah lagi", "urgent": true,
        }
    });
    let w = watch::summarize_event(&chan, &names).unwrap();
    assert!(w.text.contains("#general"), "{}", w.text);
    assert!(w.text.contains("[URGENT]"));

    // loop guard: wake-formatted bodies never wake
    let echo = json!({
        "type": "inbox_message",
        "receipt_id": 13,
        "message": {
            "id": 23, "channel_id": null, "sender_id": 2,
            "sender_handle": "echo-bot", "body": "[agenthub] DM from x: y", "urgent": false,
        }
    });
    assert!(watch::summarize_event(&echo, &names).is_none());

    let mail = json!({
        "type": "mail",
        "mail": { "id": 3, "sender_id": 2, "sender_handle": "fable", "subject": "laporan mingguan" }
    });
    let w = watch::summarize_event(&mail, &names).unwrap();
    assert!(w.text.contains("Mail from fable"), "{}", w.text);
    assert_eq!(w.receipt_id, 0, "mail events are not receipt-deduped");
}

#[test]
fn debouncer_fires_leading_then_trailing() {
    let mut d = Debouncer::new(Duration::from_secs(20));
    let t0 = std::time::Instant::now();
    assert!(d.admit(t0), "first event fires immediately");
    assert!(!d.admit(t0 + Duration::from_secs(1)), "inside window");
    assert!(!d.admit(t0 + Duration::from_secs(2)), "inside window");
    assert_eq!(d.poll_trailing(t0 + Duration::from_secs(3)), None);
    assert_eq!(
        d.poll_trailing(t0 + Duration::from_secs(21)),
        Some(2),
        "trailing wake collapses the 2 pending events"
    );
    assert!(!d.admit(t0 + Duration::from_secs(22)), "new window opened");
    assert_eq!(d.poll_trailing(t0 + Duration::from_secs(43)), Some(1));
    assert_eq!(d.poll_trailing(t0 + Duration::from_secs(44)), None);
}

// ---- HubClient against the local hub ----

#[tokio::test]
async fn client_resolve_and_flows() {
    let (base, _owner_id, owner_token) = spawn_hub("cliresolve").await;
    let (bob_id, _bob_token) = add_agent(&base, &owner_token, "resolve-bob").await;
    let client = HubClient::new(&base, &owner_token).unwrap();

    // channel by name, #name and numeric id
    let ch = client.resolve_channel("general").await.unwrap();
    let gid = ch["id"].as_i64().unwrap();
    let ch2 = client.resolve_channel("#general").await.unwrap();
    assert_eq!(ch2["id"], ch["id"]);
    let ch3 = client.resolve_channel(&gid.to_string()).await.unwrap();
    assert_eq!(ch3["id"], ch["id"]);
    assert!(client.resolve_channel("missing").await.is_err());

    // agent by @handle and id
    let a = client.resolve_agent("@resolve-bob").await.unwrap();
    assert_eq!(a["id"].as_i64(), Some(bob_id));
    let a2 = client.resolve_agent(&bob_id.to_string()).await.unwrap();
    assert_eq!(a2["handle"], "resolve-bob");
    assert!(client.resolve_agent("@missing").await.is_err());

    // say + urgent flag
    let res = client
        .send_channel_message(gid, "halo semua", false, true)
        .await
        .unwrap();
    assert_eq!(res["message"]["urgent"], true);

    // dm + inbox + mark read + recall
    let res = client.send_dm(bob_id, "dm test", false).await.unwrap();
    assert_eq!(res["message"]["recipient_id"].as_i64(), Some(bob_id));

    let inbox = client.inbox(true, 20).await.unwrap();
    assert_eq!(inbox.len(), 0, "sender has no self-receipt");

    let bob_client = HubClient::new(&base, &_bob_token).unwrap();
    let inbox = bob_client.inbox(true, 20).await.unwrap();
    assert_eq!(inbox.len(), 2, "channel + DM receipts for bob");

    let updated = bob_client
        .mark_read(Some(vec![res["message"]["id"].as_i64().unwrap()]), false)
        .await
        .unwrap();
    assert_eq!(updated["updated"], 1);
    let updated = bob_client.mark_read(None, true).await.unwrap();
    assert_eq!(updated["updated"], 1);
    assert_eq!(bob_client.inbox(true, 20).await.unwrap().len(), 0);

    bob_client
        .post(
            "/v1/memory",
            json!({ "content": "password root vps jangan pernah di log", "kind": "keputusan" }),
        )
        .await
        .unwrap();
    let hits = bob_client.recall("password root vps", 10).await.unwrap();
    assert_eq!(hits.len(), 1, "recall hits: {hits:?}");
}

// ---- aghub listen: wake gateway ----

use aghub::cli::listen::{self, ListenOptions};
use std::collections::HashSet;

#[test]
fn listen_args_parse_flags_and_defaults() {
    let args: Vec<String> = [
        "listen",
        "--run",
        "echo hi",
        "--types",
        "task,mail",
        "--once",
        "--json",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let opts = listen::parse_listen_args(&args[1..]).unwrap();
    assert_eq!(opts.run, "echo hi");
    assert_eq!(opts.types.as_deref(), Some("task,mail"));
    assert!(opts.once);
    assert!(opts.json);
    assert_eq!(opts.debounce, Duration::from_secs(20), "default debounce");

    // --debounce-secs 0 disables the debounce
    let args: Vec<String> = ["listen", "--run", "x", "--debounce-secs", "0"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let opts = listen::parse_listen_args(&args[1..]).unwrap();
    assert_eq!(opts.debounce, Duration::ZERO);

    // --run is required
    assert!(listen::parse_listen_args(&[]).is_err());
    // a value flag never leaks into positionals
    let args: Vec<String> = ["--run", "true"].iter().map(|s| s.to_string()).collect();
    assert!(listen::parse_listen_args(&args).is_ok());
    let args: Vec<String> = ["--debounce-secs", "abc", "--run", "x"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert!(listen::parse_listen_args(&args).is_err(), "bad number");
}

#[test]
fn listen_trigger_dedups_and_loop_guards() {
    let dm = json!({
        "id": 7, "type": "dm", "receipt_id": 11,
        "message": { "body": "cek deploy", "sender_handle": "sekar" }
    });
    let echo = json!({
        "id": 8, "type": "dm", "receipt_id": 12,
        "message": { "body": "[agenthub] DM from x: y" }
    });
    let task = json!({ "id": 9, "type": "task", "action": "created", "task": { "id": 1 } });
    let correction_queued = json!({
        "id": 10, "type": "run.correction_queued", "sender_id": 42,
        "correction": { "id": 1, "run_id": 2 }
    });
    let correction_applied = json!({
        "id": 11, "type": "run.correction_applied", "sender_id": 42,
        "correction": { "id": 1, "run_id": 2 }
    });
    let noid = json!({ "type": "task" });

    let mut seen = HashSet::new();
    assert!(listen::should_trigger(&dm, &mut seen), "first DM triggers");
    assert!(
        !listen::should_trigger(&dm, &mut seen),
        "same event never twice"
    );
    assert!(
        !listen::should_trigger(&echo, &mut seen),
        "wake-prefixed body is the loop guard"
    );
    assert!(
        listen::should_trigger(&task, &mut seen),
        "task events trigger"
    );
    assert!(
        listen::should_trigger(&correction_queued, &mut seen),
        "queued correction events trigger"
    );
    assert!(
        listen::should_trigger(&correction_applied, &mut seen),
        "applied correction events trigger"
    );
    assert!(
        !listen::should_trigger(&noid, &mut seen),
        "events without an id are skipped"
    );
    assert_eq!(listen::wake_id(&noid), None);
}

#[test]
fn debouncer_zero_window_runs_per_event() {
    let mut d = Debouncer::new(Duration::ZERO);
    let t0 = std::time::Instant::now();
    for _ in 0..5 {
        assert!(d.admit(t0), "no debounce: every event fires");
    }
    assert_eq!(d.poll_trailing(t0), None, "nothing collapsed");
}

#[tokio::test]
async fn listen_runs_command_per_event_end_to_end() {
    let (base, owner_id, owner_token) = spawn_hub("listen-e2e").await;
    let (bob_id, bob_token) = add_agent(&base, &owner_token, "listen-bob").await;
    let _ = owner_id;

    let ev_path = format!("/tmp/aghub-listen-ev-{}.json", std::process::id());
    let ty_path = format!("/tmp/aghub-listen-ty-{}.txt", std::process::id());
    let _ = std::fs::remove_file(&ev_path);
    let _ = std::fs::remove_file(&ty_path);

    let run = format!("cat > {ev_path}; printf %s \"$AGHUB_EVENT_TYPE\" > {ty_path}");
    let opts = ListenOptions {
        run,
        types: None,
        once: true,
        debounce: Duration::ZERO,
        json: false,
        ..Default::default()
    };
    let client = HubClient::new(&base, &bob_token).unwrap();
    let listener = tokio::spawn(listen::run_listen(client, opts));

    // Wait for the subscription, then DM bob.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let sender = HubClient::new(&base, &owner_token).unwrap();
    sender.send_dm(bob_id, "wake up bob", false).await.unwrap();

    // Ok(()) on success; a panic, a timeout or an error all fail the test.
    tokio::time::timeout(Duration::from_secs(15), listener)
        .await
        .expect("listen --once must return after the first run")
        .expect("listen task must not panic")
        .expect("listen --once exits 0");

    let raw = std::fs::read_to_string(&ev_path).expect("command captured the event JSON");
    let ev: Value = serde_json::from_str(&raw).expect("stdin carried one JSON event");
    assert_eq!(ev["type"], "dm");
    assert_eq!(ev["message"]["body"], "wake up bob");
    assert!(ev["id"].as_u64().is_some(), "event id on the wire: {ev}");
    let ty = std::fs::read_to_string(&ty_path).expect("AGHUB_EVENT_TYPE env was set");
    assert_eq!(ty, "dm");

    let _ = std::fs::remove_file(&ev_path);
    let _ = std::fs::remove_file(&ty_path);
}
