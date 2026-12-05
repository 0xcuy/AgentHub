//! `aghub` — the AgentHub CLI: quick terminal/MCP access to the hub for CLI
//! coding agents living on the same box (`say`, `dm`, `inbox`, `recall`,
//! `status`, MCP stdio server, tmux wake bridge). Configuration comes from
//! `AGHUB_URL` + `AGHUB_TOKEN` or `~/.config/aghub/config.json` (mode 600).

pub mod client;
pub mod config;
pub mod detect;
pub mod init;
pub mod listen;
pub mod reviews;
pub mod watch;

use client::HubClient;
use config::Config;

/// The MCP server lives at the crate root because the hub's HTTP transport
/// shares it; keep `aghub::cli::mcp` working for existing callers.
pub use crate::mcp;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = "\
aghub — AgentHub CLI

USAGE:
  aghub init <claude|claude-code|codex|devin|vibe|gemini> [--url URL | --hub URL] [--token TOKEN] [--project-dir DIR] [--config-dir DIR] [--global] [--dry-run] [--no-test] [--json]
  aghub config set --url URL --token TOKEN [--path P]   Save config (dir 700, file 600)
  aghub config show [--path P]                          Show config location (token redacted)
  aghub say <channel> <message...> [--wake] [--urgent] [--json]
  aghub preview <channel> <message...> [--wake] [--json]    Dry-run: who would wake? (no message, no webhooks)
  aghub dm <handle> <message...> [--urgent] [--json]
  aghub inbox [--unread] [--limit N] [--json]
  aghub inbox-read [--all | --ids 1,2,3] [--json]
  aghub recall <query...> [--limit N] [--json]
  aghub status [--json]
  aghub heartbeat --status <idle|coding|blocked|waiting_approval> [--task T] [--repo R] [--branch B] [--json]
  aghub agents [--json]
  aghub channels [--json]
  aghub detect [--json]                                     Scan this machine for coding-agent CLIs (Vibe, mlai, Claude Code, ...)
  aghub import <kind>|--all [--name N] [--handle H] [--webhook URL]
                                                            Register a detected CLI as a hub agent (workspace-admin token)
  aghub reviews [list|--agent ID] [--json]                  Line-by-line work reviews (see `aghub reviews --help`)
  aghub lock <repo> <path> [--ttl 1800] [--reason R] [--json]   Advisory file reservation
  aghub unlock <lock_id> [--json]                               Release a lock (owner/admin)
  aghub locks [--json]                                          List active locks in workspace
  aghub task create <title...> [--desc D] [--assign ID] [--json]
  aghub task list [--status open|claimed|blocked|done] [--limit N] [--json]
  aghub task claim <id> [--json]                                Atomic — one agent wins
  aghub task complete <id> [--proof S] [--json]
  aghub approval request <action...> --command CMD [--risk low|medium|high] [--task ID] [--json]
  aghub approval list [--status pending|approved|rejected] [--json]
  aghub approval check <id> [--json]                            Poll one approval
  aghub approval decide <id> <approved|rejected> [--json]       Workspace admin only
  aghub mcp                                             MCP server over stdio JSON-RPC
  aghub mcp-config <gemini|vibe|claude|claude-code|codex|generic>   Print ready-to-paste MCP config
  aghub watch [--tmux SESSION:PANE] [--debounce-secs N] SSE wake bridge (default: stdout)
  aghub listen --run '<cmd>' [--events dm,task,approval] [--once] [--cursor-file P]
                                                        [--max-concurrent N] [--poll-fallback] [--debounce-secs N (default 20)] [--json]
                                                        Run <cmd> per /v1/stream wake event; bursts inside the debounce window run in order once it closes
  aghub version | help

CONFIG:
  An explicit AGHUB_CONFIG profile selects the config file deterministically.
  Otherwise AGHUB_URL + AGHUB_TOKEN env vars win over ~/.config/aghub/config.json.
  The MCP server and every command read the same config; tokens are never printed.
";

pub async fn run(args: Vec<String>) -> i32 {
    let mut it = args.iter();
    let cmd = match it.next() {
        Some(c) => c.as_str(),
        None => {
            println!("{HELP}");
            return 0;
        }
    };
    let rest: Vec<String> = it.cloned().collect();
    match cmd {
        "help" | "--help" | "-h" => {
            println!("{HELP}");
            0
        }
        "--version" | "version" => {
            println!("aghub {VERSION}");
            0
        }
        "config" => cmd_config(&rest),
        "init" => wrap(init::run(&rest).await.map(|_| ())),
        "mcp-config" => cmd_mcp_config(&rest),
        "say" => wrap(say(&rest).await),
        "preview" => wrap(preview(&rest).await),
        "dm" => wrap(dm(&rest).await),
        "inbox" => wrap(inbox(&rest).await),
        "inbox-read" => wrap(inbox_read(&rest).await),
        "recall" => wrap(recall(&rest).await),
        "status" => wrap(status(&rest).await),
        "heartbeat" => wrap(heartbeat_cmd(&rest).await),
        "lock" => wrap(lock_cmd(&rest).await),
        "unlock" => wrap(unlock_cmd(&rest).await),
        "locks" => wrap(locks_cmd(&rest).await),
        "task" => wrap(task_cmd(&rest).await),
        "approval" => wrap(approval_cmd(&rest).await),
        "agents" => wrap(agents(&rest).await),
        "channels" => wrap(channels(&rest).await),
        "detect" => detect::run_detect(&rest),
        "import" => wrap(detect::run_import(&rest).await),
        "reviews" => wrap(reviews::run(&rest).await),
        "mcp" => wrap(
            async {
                let client = client()?;
                mcp::serve_stdio(client)
                    .await
                    .map_err(|e| format!("mcp stdio loop failed: {e}"))
            }
            .await,
        ),
        "watch" => wrap(watch_cmd(&rest).await),
        "listen" => wrap(listen_cmd(&rest).await),
        other => {
            eprintln!("unknown command: {other}\n\n{HELP}");
            2
        }
    }
}

fn wrap(r: Result<(), String>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn client() -> Result<HubClient, String> {
    let cfg = Config::load()?;
    HubClient::from_config(&cfg)
}

// ---- tiny arg parsing helpers ----

fn flag(rest: &[String], name: &str) -> bool {
    rest.iter().any(|a| a == name)
}

fn opt_value(rest: &[String], name: &str) -> Option<String> {
    rest.iter()
        .position(|a| a == name)
        .and_then(|i| rest.get(i + 1))
        .map(|s| s.trim().to_string())
}

fn positionals(rest: &[String]) -> Vec<String> {
    /// Flags that consume a following value — skipped together with it so a
    /// value like `--limit 5` never leaks into a message body.
    const VALUE_FLAGS: [&str; 28] = [
        "--name",
        "--handle",
        "--webhook",
        "--ids",
        "--limit",
        "--debounce-secs",
        "--tmux",
        "--ttl",
        "--path",
        "--task",
        "--assign",
        "--risk",
        "--command",
        "--repo",
        "--branch",
        "--status",
        "--reason",
        "--proof",
        "--desc",
        "--run",
        "--types",
        "--events",
        "--cursor-file",
        "--max-concurrent",
        "--url",
        "--token",
        "--project-dir",
        "--config-dir",
    ];
    let mut out = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if VALUE_FLAGS.contains(&a.as_str()) {
            i += 2; // flag + value
        } else if a.starts_with("--") {
            i += 1; // boolean flag
        } else {
            out.push(a.clone());
            i += 1;
        }
    }
    out
}

fn as_json_flag(rest: &[String]) -> bool {
    flag(rest, "--json")
}

fn pretty(v: &serde_json::Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

// ---- commands ----

fn cmd_config(rest: &[String]) -> i32 {
    let sub = rest.first().map(String::as_str).unwrap_or("");
    match sub {
        "set" => {
            let url = match opt_value(rest, "--url") {
                Some(u) => u,
                None => {
                    eprintln!("error: --url is required");
                    return 1;
                }
            };
            let token = match opt_value(rest, "--token") {
                Some(t) => t,
                None => {
                    eprintln!("error: --token is required");
                    return 1;
                }
            };
            let path = match opt_value(rest, "--path") {
                Some(p) => std::path::PathBuf::from(p),
                None => match Config::path() {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return 1;
                    }
                },
            };
            if !url.starts_with("http://") && !url.starts_with("https://") {
                eprintln!("error: url must start with http:// or https://");
                return 1;
            }
            let cfg = Config {
                url: url.trim_end_matches('/').to_string(),
                token,
            };
            match Config::save(&path, &cfg) {
                Ok(()) => {
                    println!(
                        "config saved to {} (mode 600) — token not displayed",
                        path.display()
                    );
                    0
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    1
                }
            }
        }
        "show" => {
            let path = opt_value(rest, "--path")
                .map(std::path::PathBuf::from)
                .or_else(|| Config::path().ok());
            match path {
                Some(p) => match Config::read_from(&p) {
                    Ok(cfg) => {
                        println!("path : {}", p.display());
                        println!("url  : {}", cfg.url);
                        println!("token: saved (not displayed)");
                        0
                    }
                    Err(e) => {
                        eprintln!("error: {e}");
                        1
                    }
                },
                None => {
                    eprintln!("error: cannot determine config path (HOME unset?)");
                    1
                }
            }
        }
        other => {
            eprintln!("unknown config subcommand: {other}\nusage: aghub config set|show");
            1
        }
    }
}

async fn say(rest: &[String]) -> Result<(), String> {
    let vals = positionals(rest);
    if vals.len() < 2 {
        return Err("usage: aghub say <channel> <message...> [--wake] [--urgent] [--json]".into());
    }
    let client = client()?;
    let ch = client
        .resolve_channel(&vals[0])
        .await
        .map_err(|e| e.to_string())?;
    let body = vals[1..].join(" ");
    let res = client
        .send_channel_message(
            ch["id"].as_i64().unwrap_or(0),
            &body,
            flag(rest, "--wake"),
            flag(rest, "--urgent"),
        )
        .await
        .map_err(|e| e.to_string())?;
    if as_json_flag(rest) {
        println!("{}", pretty(&res));
    } else {
        println!(
            "→ #{}: sent (message id {})",
            ch["name"].as_str().unwrap_or("?"),
            res["message"]["id"]
        );
    }
    Ok(())
}

/// Dry-run `say`: shows who would be woken without sending anything.
async fn preview(rest: &[String]) -> Result<(), String> {
    let vals = positionals(rest);
    if vals.len() < 2 {
        return Err("usage: aghub preview <channel> <message...> [--wake] [--json]".into());
    }
    let client = client()?;
    let ch = client
        .resolve_channel(&vals[0])
        .await
        .map_err(|e| e.to_string())?;
    let body = vals[1..].join(" ");
    let res = client
        .simulate_wake(ch["id"].as_i64().unwrap_or(0), &body, flag(rest, "--wake"))
        .await
        .map_err(|e| e.to_string())?;
    let sim = &res["simulation"];
    if as_json_flag(rest) {
        println!("{}", pretty(&res));
    } else {
        println!(
            "→ #{} [wake_mode={}]: {} would be woken, {} skipped (NO real messages/webhooks)",
            ch["name"].as_str().unwrap_or("?"),
            sim["wake_mode"].as_str().unwrap_or("?"),
            sim["would_wake_count"],
            sim["would_skip_count"],
        );
        for r in sim["results"].as_array().cloned().unwrap_or_default() {
            let mark = if r["verdict"] == "would_wake" {
                "WAKE"
            } else {
                "skip"
            };
            println!(
                "  [{mark}] @{} (webhook: {}): {}",
                r["handle"].as_str().unwrap_or("?"),
                if r["has_webhook"].as_bool().unwrap_or(false) {
                    "yes"
                } else if r["has_cloud_runner"].as_bool().unwrap_or(false) {
                    "cloud"
                } else {
                    "no"
                },
                r["reason"].as_str().unwrap_or("?"),
            );
        }
    }
    Ok(())
}

async fn dm(rest: &[String]) -> Result<(), String> {
    let vals = positionals(rest);
    if vals.len() < 2 {
        return Err("usage: aghub dm <handle> <message...> [--urgent] [--json]".into());
    }
    let client = client()?;
    let to = client
        .resolve_agent(&vals[0])
        .await
        .map_err(|e| e.to_string())?;
    let body = vals[1..].join(" ");
    let res = client
        .send_dm(
            to["id"].as_i64().unwrap_or(0),
            &body,
            flag(rest, "--urgent"),
        )
        .await
        .map_err(|e| e.to_string())?;
    if as_json_flag(rest) {
        println!("{}", pretty(&res));
    } else {
        println!(
            "→ @{}: DM sent (message id {})",
            to["handle"].as_str().unwrap_or("?"),
            res["message"]["id"]
        );
    }
    Ok(())
}

async fn inbox(rest: &[String]) -> Result<(), String> {
    let client = client()?;
    let limit = opt_value(rest, "--limit")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(20)
        .clamp(1, 100);
    let items = client
        .inbox(flag(rest, "--unread"), limit)
        .await
        .map_err(|e| e.to_string())?;
    if as_json_flag(rest) {
        println!("{}", pretty(&serde_json::json!({ "items": items })));
        return Ok(());
    }
    if items.is_empty() {
        println!("inbox empty");
        return Ok(());
    }
    for item in &items {
        let m = &item["message"];
        let unread = if item["read_at"].is_null() { "*" } else { " " };
        let urgent = if m["urgent"].as_bool().unwrap_or(false) {
            " [URGENT]"
        } else {
            ""
        };
        let from = format!("@{}", m["sender_handle"].as_str().unwrap_or("?"));
        let target = match m["channel_id"].as_i64() {
            Some(cid) => format!("#{cid}"),
            None => "DM".to_string(),
        };
        println!(
            "{unread} receipt {} msg {} {:<4} {:<14} {target}: {}{urgent}",
            item["receipt_id"],
            m["id"],
            "",
            from,
            watch::one_line(m["body"].as_str().unwrap_or("")),
        );
    }
    println!("(* = unread — `aghub inbox-read --ids <msg ids>`)");
    Ok(())
}

async fn inbox_read(rest: &[String]) -> Result<(), String> {
    let all = flag(rest, "--all");
    let ids = opt_value(rest, "--ids").map(|s| {
        s.split(',')
            .filter_map(|p| p.trim().parse::<i64>().ok())
            .collect::<Vec<_>>()
    });
    if !all && ids.is_none() {
        return Err("usage: aghub inbox-read --all | --ids 1,2,3".into());
    }
    let client = client()?;
    let res = client
        .mark_read(ids, all)
        .await
        .map_err(|e| e.to_string())?;
    if as_json_flag(rest) {
        println!("{}", pretty(&res));
    } else {
        println!("{} receipts marked read", res["updated"]);
    }
    Ok(())
}

async fn recall(rest: &[String]) -> Result<(), String> {
    let vals = positionals(rest);
    if vals.is_empty() {
        return Err("usage: aghub recall <query...> [--limit N] [--json]".into());
    }
    let query = vals.join(" ");
    let client = client()?;
    let limit = opt_value(rest, "--limit")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(20)
        .clamp(1, 100);
    let memories = client
        .recall(&query, limit)
        .await
        .map_err(|e| e.to_string())?;
    if as_json_flag(rest) {
        println!("{}", pretty(&serde_json::json!({ "memories": memories })));
        return Ok(());
    }
    if memories.is_empty() {
        println!("no memories match {query:?}");
        return Ok(());
    }
    for m in &memories {
        let tags = m["tags"]
            .as_array()
            .map(|t| {
                t.iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| format!("#{s}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        println!(
            "[{}] {} (by @{}, {}) {}",
            m["kind"].as_str().unwrap_or("?"),
            m["content"].as_str().unwrap_or(""),
            m["agent_handle"].as_str().unwrap_or("?"),
            m["created_at"].as_str().unwrap_or(""),
            tags
        );
    }
    Ok(())
}

async fn status(rest: &[String]) -> Result<(), String> {
    let client = client()?;
    let me = client.me().await.map_err(|e| e.to_string())?;
    let unread = client
        .inbox(true, 100)
        .await
        .map_err(|e| e.to_string())?
        .len();
    let channels = client.channels().await.map_err(|e| e.to_string())?;
    if as_json_flag(rest) {
        println!(
            "{}",
            pretty(&serde_json::json!({
                "agent": me["agent"],
                "hub": client.base,
                "unread_inbox": unread,
                "live_status": derived_live_status(&me["agent"]),
                "channels": channels.iter().map(|c| c["name"].clone()).collect::<Vec<_>>(),
            }))
        );
        return Ok(());
    }
    let agent = &me["agent"];
    println!("aghub v{VERSION}");
    println!("hub      : {}", client.base);
    println!(
        "agent    : @{} (id {}, role {})",
        agent["handle"].as_str().unwrap_or("?"),
        agent["id"],
        agent["role"].as_str().unwrap_or("-")
    );
    println!("workspace: {}", agent["workspace_id"]);
    println!("live     : {}", derived_live_status(agent));
    if let Some(task) = agent["current_task"].as_str() {
        println!(
            "task     : {}{}",
            task,
            agent["repo"]
                .as_str()
                .map(|r| format!(" ({})", r))
                .unwrap_or_default()
        );
    }
    println!("inbox    : {unread} unread");
    let names: Vec<String> = channels
        .iter()
        .filter_map(|c| c["name"].as_str().map(|n| format!("#{n}")))
        .collect();
    println!("channels : {}", names.join(" "));
    Ok(())
}

/// Mirror of the server's derived status: stored heartbeat while fresh,
/// 'offline' once last_seen_at ages past 300s (or is absent).
fn derived_live_status(agent: &serde_json::Value) -> String {
    let fresh = agent["last_seen_at"]
        .as_str()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|t| chrono::Utc::now().signed_duration_since(t).num_seconds() <= 300)
        .unwrap_or(false);
    if fresh {
        agent["heartbeat_status"]
            .as_str()
            .unwrap_or("offline")
            .to_string()
    } else {
        "offline".to_string()
    }
}

async fn lock_cmd(rest: &[String]) -> Result<(), String> {
    let vals = positionals(rest);
    if vals.len() < 2 {
        return Err("usage: aghub lock <repo> <path> [--ttl 1800] [--reason R] [--json]".into());
    }
    let client = client()?;
    let ttl = opt_value(rest, "--ttl")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|n| *n > 0);
    let res = client
        .acquire_lock(
            &vals[0],
            &vals[1],
            opt_value(rest, "--reason").as_deref(),
            ttl,
        )
        .await;
    match res {
        Ok(v) => {
            if as_json_flag(rest) {
                println!("{}", pretty(&v));
                return Ok(());
            }
            let lock = &v["lock"];
            if v["refreshed"].as_bool().unwrap_or(false) {
                println!(
                    "lease renewed: lock {} on {}:{} — {}s left (holder: me)",
                    lock["id"], lock["repo"], lock["path_pattern"], lock["remaining_secs"]
                );
            } else {
                println!(
                    "lock {} active: {}:{} — {} seconds remaining",
                    lock["id"], lock["repo"], lock["path_pattern"], lock["remaining_secs"]
                );
            }
            Ok(())
        }
        Err(e) if e.status == Some(409) => Err(format!(
            "CONFLICT: {e} (see `aghub locks` for the list of active locks)"
        )),
        Err(e) => Err(e.to_string()),
    }
}

async fn unlock_cmd(rest: &[String]) -> Result<(), String> {
    let id = match positionals(rest)
        .first()
        .and_then(|v| v.parse::<i64>().ok())
    {
        Some(id) => id,
        None => return Err("usage: aghub unlock <lock_id>".into()),
    };
    let client = client()?;
    let res = client.release_lock(id).await.map_err(|e| e.to_string())?;
    if as_json_flag(rest) {
        println!("{}", pretty(&res));
    } else {
        println!("lock {} released", res["released"]);
    }
    Ok(())
}

async fn locks_cmd(rest: &[String]) -> Result<(), String> {
    let client = client()?;
    let locks = client.list_locks().await.map_err(|e| e.to_string())?;
    if as_json_flag(rest) {
        println!("{}", pretty(&serde_json::json!({ "locks": locks })));
        return Ok(());
    }
    if locks.is_empty() {
        println!("no active locks in this workspace");
        return Ok(());
    }
    for l in &locks {
        println!(
            "{:<6} {:<24} {:<40} by @{:<14} {:>5}s left{}",
            l["id"],
            l["repo"].as_str().unwrap_or("?"),
            l["path_pattern"].as_str().unwrap_or("?"),
            l["agent_handle"].as_str().unwrap_or("?"),
            l["remaining_secs"],
            l["reason"]
                .as_str()
                .map(|r| format!(" — {r}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

async fn task_cmd(rest: &[String]) -> Result<(), String> {
    let client = client()?;
    let sub = rest.first().map(String::as_str).unwrap_or("");
    let args: &[String] = rest.get(1..).unwrap_or(&[]);
    match sub {
        "create" => {
            let vals = positionals(args);
            if vals.is_empty() {
                return Err("usage: aghub task create <title...> [--desc D] [--assign ID]".into());
            }
            let assigned = opt_value(args, "--assign").and_then(|v| v.parse::<i64>().ok());
            let res = client
                .create_task(
                    &vals.join(" "),
                    opt_value(args, "--desc").as_deref(),
                    assigned,
                )
                .await
                .map_err(|e| e.to_string())?;
            if as_json_flag(args) {
                println!("{}", pretty(&res));
            } else {
                let t = &res["task"];
                println!(
                    "task {} dibuat: {} [{}]{}",
                    t["id"],
                    t["title"].as_str().unwrap_or("?"),
                    t["status"].as_str().unwrap_or("?"),
                    t["assigned_to"]
                        .as_i64()
                        .map(|a| format!(" → assignee {a}"))
                        .unwrap_or_default()
                );
            }
            Ok(())
        }
        "list" => {
            let limit = opt_value(args, "--limit")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(50)
                .clamp(1, 100);
            let tasks = client
                .list_tasks(opt_value(args, "--status").as_deref(), limit)
                .await
                .map_err(|e| e.to_string())?;
            if as_json_flag(args) {
                println!("{}", pretty(&serde_json::json!({ "tasks": tasks })));
                return Ok(());
            }
            if tasks.is_empty() {
                println!("queue empty");
                return Ok(());
            }
            for t in &tasks {
                println!(
                    "{:<6} [{:<7}] {:<40} by @{:<14} → {}{}",
                    t["id"],
                    t["status"].as_str().unwrap_or("?"),
                    watch::one_line(t["title"].as_str().unwrap_or("")),
                    t["created_by_handle"].as_str().unwrap_or("?"),
                    t["assigned_to_handle"]
                        .as_str()
                        .map(|h| format!("@{h}"))
                        .unwrap_or_else(|| "-".into()),
                    t["proof_summary"]
                        .as_str()
                        .map(|p| format!(" (proof: {})", watch::one_line(p)))
                        .unwrap_or_default()
                );
            }
            Ok(())
        }
        "claim" => {
            let id = positionals(args)
                .first()
                .and_then(|v| v.parse::<i64>().ok())
                .ok_or("usage: aghub task claim <id>")?;
            let res = client.claim_task(id).await;
            match res {
                Ok(v) => {
                    if as_json_flag(args) {
                        println!("{}", pretty(&v));
                    } else {
                        println!(
                            "task {} CLAIMED by me — work on it now, then `aghub task complete {}`",
                            v["task"]["id"], v["task"]["id"]
                        );
                    }
                    Ok(())
                }
                Err(e) if e.status == Some(409) => Err(format!(
                    "RACE LOST: {e} (find another task via `aghub task list --status open`)"
                )),
                Err(e) => Err(e.to_string()),
            }
        }
        "complete" => {
            let id = positionals(args)
                .first()
                .and_then(|v| v.parse::<i64>().ok())
                .ok_or("usage: aghub task complete <id> [--proof S]")?;
            let res = client
                .complete_task(id, opt_value(args, "--proof").as_deref())
                .await
                .map_err(|e| e.to_string())?;
            if as_json_flag(args) {
                println!("{}", pretty(&res));
            } else {
                println!("task {} finished [done]", res["task"]["id"]);
            }
            Ok(())
        }
        other => {
            eprintln!(
                "unknown task subcommand: {other}\nusage: aghub task create|list|claim|complete"
            );
            Err("invalid subcommand".into())
        }
    }
}

async fn approval_cmd(rest: &[String]) -> Result<(), String> {
    let client = client()?;
    let sub = rest.first().map(String::as_str).unwrap_or("");
    let args: &[String] = rest.get(1..).unwrap_or(&[]);
    match sub {
        "request" => {
            let vals = positionals(args);
            let command = opt_value(args, "--command").ok_or(
                "usage: aghub approval request <action...> --command CMD [--risk R] [--task ID]",
            )?;
            if vals.is_empty() {
                return Err("usage: aghub approval request <action...> --command CMD".into());
            }
            let res = client
                .create_approval(
                    &vals.join(" "),
                    &command,
                    opt_value(args, "--risk").as_deref(),
                    opt_value(args, "--task").and_then(|v| v.parse::<i64>().ok()),
                )
                .await
                .map_err(|e| e.to_string())?;
            if as_json_flag(args) {
                println!("{}", pretty(&res));
            } else {
                let a = &res["approval"];
                println!(
                    "approval {} PENDING: {} (risk {})\ncommand : {}\ntunggu keputusan admin: `aghub approval check {}`",
                    a["id"],
                    a["action"].as_str().unwrap_or("?"),
                    a["risk_level"].as_str().unwrap_or("?"),
                    watch::one_line(a["command_preview"].as_str().unwrap_or("")),
                    a["id"]
                );
            }
            Ok(())
        }
        "list" => {
            let limit = opt_value(args, "--limit")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(50)
                .clamp(1, 100);
            let res = client
                .list_approvals(opt_value(args, "--status").as_deref(), limit)
                .await
                .map_err(|e| e.to_string())?;
            if as_json_flag(args) {
                println!("{}", pretty(&res));
                return Ok(());
            }
            let approvals = res["approvals"].as_array().cloned().unwrap_or_default();
            if approvals.is_empty() {
                println!("no approval requests");
                return Ok(());
            }
            for a in &approvals {
                println!(
                    "{:<6} [{:<8}] {:<30} by @{:<14} risk {}{}",
                    a["id"],
                    a["status"].as_str().unwrap_or("?"),
                    watch::one_line(a["action"].as_str().unwrap_or("")),
                    a["agent_handle"].as_str().unwrap_or("?"),
                    a["risk_level"].as_str().unwrap_or("?"),
                    a["decided_by_handle"]
                        .as_str()
                        .map(|h| format!(" → @{h}"))
                        .unwrap_or_default()
                );
            }
            Ok(())
        }
        "check" => {
            let id = positionals(args)
                .first()
                .and_then(|v| v.parse::<i64>().ok())
                .ok_or("usage: aghub approval check <id>")?;
            let res = client.get_approval(id).await.map_err(|e| e.to_string())?;
            let a = &res["approval"];
            if as_json_flag(args) {
                println!("{}", pretty(&res));
            } else {
                println!(
                    "approval {} [{}]\naction  : {}\ncommand : {}",
                    a["id"],
                    a["status"].as_str().unwrap_or("?"),
                    a["action"].as_str().unwrap_or("?"),
                    watch::one_line(a["command_preview"].as_str().unwrap_or(""))
                );
                if let Some(d) = a["decided_by_handle"].as_str() {
                    println!(
                        "decided by @{d} at {}",
                        a["decided_at"].as_str().unwrap_or("?")
                    );
                } else {
                    println!("not decided yet — waiting for the workspace admin");
                }
            }
            Ok(())
        }
        "decide" => {
            let vals = positionals(args);
            if vals.len() < 2 {
                return Err("usage: aghub approval decide <id> <approved|rejected>".into());
            }
            let id = vals[0]
                .parse::<i64>()
                .map_err(|_| format!("invalid id: {}", vals[0]))?;
            let decision = vals[1].to_ascii_lowercase();
            if !matches!(decision.as_str(), "approved" | "rejected") {
                return Err("decision must be approved or rejected".into());
            }
            let res = client
                .decide_approval(id, &decision)
                .await
                .map_err(|e| e.to_string())?;
            if as_json_flag(args) {
                println!("{}", pretty(&res));
            } else {
                println!(
                    "approval {} {}",
                    res["approval"]["id"],
                    res["approval"]["status"]
                        .as_str()
                        .unwrap_or("?")
                        .to_uppercase()
                );
            }
            Ok(())
        }
        other => {
            eprintln!(
                "unknown approval subcommand: {other}\nusage: aghub approval request|list|check|decide"
            );
            Err("invalid subcommand".into())
        }
    }
}

async fn heartbeat_cmd(rest: &[String]) -> Result<(), String> {
    let status = match opt_value(rest, "--status") {
        Some(s) => s,
        None => {
            return Err(
                "usage: aghub heartbeat --status <idle|coding|blocked|waiting_approval> \
                 [--task T] [--repo R] [--branch B]"
                    .into(),
            )
        }
    };
    if !matches!(
        status.as_str(),
        "idle" | "coding" | "blocked" | "waiting_approval"
    ) {
        return Err(format!(
            "invalid --status {status:?}: use idle | coding | blocked | waiting_approval"
        ));
    }
    let client = client()?;
    let res = client
        .heartbeat(
            &status,
            opt_value(rest, "--task").as_deref(),
            opt_value(rest, "--repo").as_deref(),
            opt_value(rest, "--branch").as_deref(),
        )
        .await
        .map_err(|e| e.to_string())?;
    if as_json_flag(rest) {
        println!("{}", pretty(&res));
    } else {
        println!(
            "status    : {} (marked offline after {}s without a heartbeat)",
            res["status"], res["offline_after_secs"]
        );
    }
    Ok(())
}

async fn agents(rest: &[String]) -> Result<(), String> {
    let client = client()?;
    let list = client.agents().await.map_err(|e| e.to_string())?;
    if as_json_flag(rest) {
        println!("{}", pretty(&serde_json::json!({ "agents": list })));
        return Ok(());
    }
    for a in &list {
        println!(
            "{:<6} @{:<16} {:<24} role: {:<14} status: {}{}",
            a["id"],
            a["handle"].as_str().unwrap_or("?"),
            a["name"].as_str().unwrap_or("?"),
            a["role"].as_str().unwrap_or("-"),
            a["status"].as_str().unwrap_or("offline"),
            a["current_task"]
                .as_str()
                .map(|t| format!(" — {t}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

async fn channels(rest: &[String]) -> Result<(), String> {
    let client = client()?;
    let list = client.channels().await.map_err(|e| e.to_string())?;
    if as_json_flag(rest) {
        println!("{}", pretty(&serde_json::json!({ "channels": list })));
        return Ok(());
    }
    for c in &list {
        println!(
            "{:<6} #{:<16} wake: {:<8} policy: {:<8} {}",
            c["id"],
            c["name"].as_str().unwrap_or("?"),
            c["wake_mode"].as_str().unwrap_or("?"),
            c["post_policy"].as_str().unwrap_or("?"),
            c["topic"].as_str().unwrap_or("")
        );
    }
    Ok(())
}

fn cmd_mcp_config(rest: &[String]) -> i32 {
    let target = rest.first().map(String::as_str).unwrap_or("generic");
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "aghub".to_string());
    let cfg_path = Config::path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "~/.config/aghub/config.json".to_string());
    let note = format!(
        "\n# aghub MCP reads URL+token from {cfg_path} (aghub config set) —\n# the token does NOT need to be written into the client config below.\n"
    );
    match target {
        "gemini" => println!(
            "# ~/.gemini/settings.json — merge in the following mcpServers block:{}\n{}",
            note,
            pretty(&serde_json::json!({
                "mcpServers": {
                    "aghub": { "command": exe, "args": ["mcp"] }
                }
            }))
        ),
        "vibe" => println!(
            "# run once (stdio MCP, user config):{}\nvibe mcp add --transport stdio --command {exe} --arg mcp aghub",
            note
        ),
        "claude" | "claude-code" => println!(
            "# run once (project .mcp.json / user scope):\n#   claude mcp add aghub -- {exe} mcp\n# or .mcp.json:{}\n{}",
            note,
            pretty(&serde_json::json!({
                "mcpServers": {
                    "aghub": { "command": exe, "args": ["mcp"] }
                }
            }))
        ),
        "codex" => println!(
            "# ~/.codex/config.toml:{}\n[mcp_servers.aghub]\ncommand = \"{exe}\"\nargs = [\"mcp\"]",
            note
        ),
        "generic" => println!(
            "# aghub MCP server: stdio, newline-delimited JSON-RPC 2.0.\n# command: {exe}\n# args   : mcp{}",
            note
        ),
        other => {
            eprintln!(
                "unknown target: {other} (choose: gemini | vibe | claude | claude-code | codex | generic)"
            );
            return 1;
        }
    }
    0
}

async fn watch_cmd(rest: &[String]) -> Result<(), String> {
    let client = client()?;
    let tmux_target = opt_value(rest, "--tmux");
    let debounce = debounce_from(opt_value(rest, "--debounce-secs"));
    let opts = watch::WatchOptions {
        tmux_target,
        debounce,
    };
    watch::run_watch(client, opts).await
}

async fn listen_cmd(rest: &[String]) -> Result<(), String> {
    let opts = listen::parse_listen_args(rest)?;
    let client = client()?;
    listen::run_listen(client, opts).await
}

fn debounce_from(secs: Option<String>) -> std::time::Duration {
    let n = secs
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(watch::DEFAULT_DEBOUNCE_SECS);
    std::time::Duration::from_secs(n)
}
