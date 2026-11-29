//! One-command AgentHub onboarding for CLI/MCP runtimes.
//!
//! The runtime MCP configs never contain the bearer token. They point at the
//! aghub binary and set AGHUB_CONFIG to the mode-0600 config written here.

use super::client::HubClient;
use super::config::Config;
use serde_json::json;
use std::path::{Path, PathBuf};

pub struct InitOutcome {
    pub runtime: String,
    pub config_path: PathBuf,
    pub target_path: PathBuf,
    pub dry_run: bool,
}

fn opt(rest: &[String], name: &str) -> Option<String> {
    rest.iter()
        .position(|a| a == name)
        .and_then(|i| rest.get(i + 1))
        .map(|s| s.trim().to_string())
}

fn has(rest: &[String], name: &str) -> bool {
    rest.iter().any(|a| a == name)
}

fn home_base(config_dir: Option<&str>) -> Result<PathBuf, String> {
    if let Some(dir) = config_dir.filter(|s| !s.trim().is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    std::env::var("HOME")
        .map(PathBuf::from)
        .map_err(|_| "HOME is not set; pass --config-dir".to_string())
}

fn validate_url(url: &str) -> Result<String, String> {
    let clean = url.trim().trim_end_matches('/').to_string();
    if !(clean.starts_with("http://") || clean.starts_with("https://")) {
        return Err("url must start with http:// or https://".into());
    }
    Ok(clean)
}

fn prompt(prompt: &str, secret: bool) -> Result<String, String> {
    use std::io::Write;
    if !atty_stdin() {
        return Err(format!(
            "missing {prompt}; pass flags/env or run interactively"
        ));
    }
    eprint!("{prompt}: ");
    let _ = std::io::stderr().flush();
    if secret {
        let _ = std::process::Command::new("stty").arg("-echo").status();
    }
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    if secret {
        let _ = std::process::Command::new("stty").arg("echo").status();
        eprintln!();
    }
    read.map_err(|e| format!("cannot read {prompt}: {e}"))?;
    Ok(line.trim().to_string())
}

fn atty_stdin() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

fn backup(path: &Path) -> Result<(), String> {
    if path.exists() {
        let bak = path.with_extension(format!(
            "{}bak",
            path.extension()
                .map(|e| format!("{}.", e.to_string_lossy()))
                .unwrap_or_default()
        ));
        std::fs::copy(path, &bak).map_err(|e| {
            format!(
                "cannot back up {} to {}: {e}",
                path.display(),
                bak.display()
            )
        })?;
    }
    Ok(())
}

fn write_target(
    path: &Path,
    body: &str,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), String> {
    actions.push(format!("write {}", path.display()));
    if dry_run {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    backup(path)?;
    std::fs::write(path, body).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(())
}

fn merge_mcp_json(path: &Path, exe: &str, aghub_config: &Path) -> Result<String, String> {
    let mut root = if path.exists() {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        serde_json::from_str(&raw)
            .map_err(|e| format!("invalid JSON in {}: {e}", path.display()))?
    } else {
        json!({})
    };
    if !root.is_object() {
        return Err(format!("{} must contain a JSON object", path.display()));
    }
    root["mcpServers"]["aghub"] = json!({
        "command": exe,
        "args": ["mcp"],
        "env": { "AGHUB_CONFIG": aghub_config.display().to_string() }
    });
    serde_json::to_string_pretty(&root).map_err(|e| e.to_string())
}

fn strip_codex_blocks(existing: &str) -> String {
    let mut out = String::new();
    let mut skipping = false;
    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed == "[mcp_servers.aghub]" || trimmed == "[mcp_servers.aghub.env]" {
            skipping = true;
            continue;
        }
        if skipping && trimmed.starts_with('[') && trimmed.ends_with(']') {
            skipping = false;
        }
        if !skipping {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

fn codex_config(existing: &str, exe: &str, aghub_config: &Path) -> String {
    let base = strip_codex_blocks(existing);
    let escaped_exe = exe.replace('\\', "\\\\").replace('"', "\\\"");
    let escaped_cfg = aghub_config
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!(
        "{}{}[mcp_servers.aghub]\ncommand = \"{}\"\nargs = [\"mcp\"]\n\n[mcp_servers.aghub.env]\nAGHUB_CONFIG = \"{}\"\n",
        base,
        if base.is_empty() { "" } else { "\n\n" },
        escaped_exe,
        escaped_cfg
    )
}

fn vibe_manifest(existing: &str, exe: &str, aghub_config: &Path) -> Result<String, String> {
    let mut root: serde_json::Value = if existing.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(existing)
            .map_err(|e| format!("invalid existing vibe helper JSON: {e}"))?
    };
    if !root.is_object() {
        return Err("vibe helper config must be a JSON object".into());
    }
    root["name"] = json!("agenthub");
    root["transport"] = json!("stdio");
    root["command"] = json!(exe);
    root["args"] = json!(["mcp"]);
    root["env"] = json!({ "AGHUB_CONFIG": aghub_config.display().to_string() });
    root["installHint"] = json!(format!(
        "vibe mcp add --transport stdio --command {} --arg mcp aghub",
        exe
    ));
    serde_json::to_string_pretty(&root).map_err(|e| e.to_string())
}

fn devin_manifest(
    existing: &str,
    exe: &str,
    aghub_config: &Path,
    hub_url: &str,
) -> Result<String, String> {
    let mut root: serde_json::Value = if existing.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(existing)
            .map_err(|e| format!("invalid existing devin MCP JSON: {e}"))?
    };
    if !root.is_object() {
        return Err("devin MCP manifest must be a JSON object".into());
    }
    root["mcpServers"]["aghub"] = json!({
        "command": exe,
        "args": ["mcp"],
        "env": { "AGHUB_CONFIG": aghub_config.display().to_string() }
    });
    root["agenthub"] = json!({ "url": hub_url, "token": "[REDACTED]" });
    serde_json::to_string_pretty(&root).map_err(|e| e.to_string())
}

fn runtime_target(
    runtime: &str,
    home: &Path,
    project: &Path,
    global: bool,
    config_dir_override: bool,
) -> Result<PathBuf, String> {
    Ok(match runtime {
        "claude" => {
            if global {
                home.join(".claude.json")
            } else {
                project.join(".mcp.json")
            }
        }
        "gemini" => home.join(".gemini").join("settings.json"),
        "codex" => home.join(".codex").join("config.toml"),
        "vibe" => home.join(".config").join("aghub").join("vibe-mcp.json"),
        "devin" => {
            if config_dir_override {
                home.join(".devin").join("mcp-agenthub.json")
            } else {
                project.join(".devin").join("mcp-agenthub.json")
            }
        }
        other => {
            return Err(format!(
                "unsupported runtime {other}; choose claude, codex, devin, vibe, or gemini"
            ))
        }
    })
}

pub async fn run(rest: &[String]) -> Result<InitOutcome, String> {
    let runtime = rest.first().map(String::as_str).unwrap_or("");
    if !matches!(runtime, "claude" | "codex" | "devin" | "vibe" | "gemini") {
        return Err("usage: aghub init <claude|codex|devin|vibe|gemini> [--url URL] [--token TOKEN] [--project-dir DIR] [--config-dir DIR] [--global] [--dry-run] [--no-test] [--json]".into());
    }
    let dry_run = has(rest, "--dry-run");
    let no_test = has(rest, "--no-test") || dry_run;
    let json_out = has(rest, "--json");
    let global = has(rest, "--global");
    let home = home_base(opt(rest, "--config-dir").as_deref())?;
    let project = opt(rest, "--project-dir")
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir().map_err(|e| e.to_string())?);
    let config_path = home.join(".config").join("aghub").join("config.json");
    let existing = Config::read_from(&config_path).ok();

    let url = opt(rest, "--url")
        .or_else(|| std::env::var("AGHUB_URL").ok())
        .or_else(|| existing.as_ref().map(|c| c.url.clone()))
        .map(|u| validate_url(&u))
        .transpose()?
        .unwrap_or_else(String::new);
    let url = if url.is_empty() {
        validate_url(&prompt("AgentHub URL", false)?)?
    } else {
        url
    };
    let token = opt(rest, "--token")
        .or_else(|| std::env::var("AGHUB_TOKEN").ok())
        .or_else(|| existing.as_ref().map(|c| c.token.clone()))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| prompt("AgentHub token", true).unwrap_or_default());
    if token.is_empty() {
        return Err("missing AgentHub token".into());
    }

    let cfg = Config {
        url: url.clone(),
        token: token.clone(),
    };
    let mut actions = Vec::new();
    if dry_run {
        actions.push(format!(
            "write {} (token [REDACTED])",
            config_path.display()
        ));
    } else {
        backup(&config_path)?;
        Config::save(&config_path, &cfg)?;
        actions.push(format!(
            "write {} (mode 600, token [REDACTED])",
            config_path.display()
        ));
    }

    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "aghub".to_string());
    let target = runtime_target(
        runtime,
        &home,
        &project,
        global,
        opt(rest, "--config-dir").is_some(),
    )?;
    let body = match runtime {
        "claude" | "gemini" => merge_mcp_json(&target, &exe, &config_path)?,
        "codex" => {
            let existing = if target.exists() {
                std::fs::read_to_string(&target).map_err(|e| e.to_string())?
            } else {
                String::new()
            };
            codex_config(&existing, &exe, &config_path)
        }
        "vibe" => {
            let existing = if target.exists() {
                std::fs::read_to_string(&target).map_err(|e| e.to_string())?
            } else {
                String::new()
            };
            vibe_manifest(&existing, &exe, &config_path)?
        }
        "devin" => {
            let existing = if target.exists() {
                std::fs::read_to_string(&target).map_err(|e| e.to_string())?
            } else {
                String::new()
            };
            devin_manifest(&existing, &exe, &config_path, &url)?
        }
        _ => unreachable!(),
    };
    write_target(&target, &(body + "\n"), dry_run, &mut actions)?;

    let mut verify = serde_json::json!({ "skipped": true });
    if !no_test {
        let client = HubClient::new(&url, &token)?;
        let me = match client.get("/v1/agents/me").await {
            Ok(me) => me,
            Err(e) => {
                let hint = if e.status == Some(403) {
                    " — if this is a Cloudflare HTML challenge, upgrade the CLI and check the User-Agent troubleshooting in /docs"
                } else {
                    ""
                };
                return Err(format!("identity verification failed: {e}{hint}"));
            }
        };
        // Self-DM is intentionally rejected by the API, so the write/read smoke
        // check is an authenticated inbox read rather than a guaranteed-400 DM.
        client
            .inbox(false, 1)
            .await
            .map_err(|e| format!("inbox smoke check failed: {e}"))?;
        let agent = &me["agent"];
        verify = json!({
            "skipped": false,
            "handle": agent["handle"].as_str().unwrap_or("unknown"),
            "workspace_id": agent["workspace_id"].as_i64().unwrap_or(0),
            "workspace_name": me["workspace"]["name"].as_str().or_else(|| agent["workspace_name"].as_str()).unwrap_or("unavailable"),
            "inbox_smoke": true
        });
    }

    let outcome = InitOutcome {
        runtime: runtime.into(),
        config_path,
        target_path: target,
        dry_run,
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "runtime": runtime,
                "config_path": outcome.config_path.display().to_string(),
                "target_path": outcome.target_path.display().to_string(),
                "dry_run": dry_run,
                "token": "[REDACTED]",
                "actions": actions,
                "verification": verify,
            }))
            .unwrap_or_default()
        );
    } else {
        for action in &actions {
            println!("{action}{}", if dry_run { " (dry-run)" } else { "" });
        }
        if !verify["skipped"].as_bool().unwrap_or(true) {
            println!(
                "verified agent @{} in workspace {} ({})",
                verify["handle"], verify["workspace_id"], verify["workspace_name"]
            );
        }
        match runtime {
            "vibe" => {
                println!("run: vibe mcp add --transport stdio --command {exe} --arg mcp aghub")
            }
            "devin" => {
                println!("devin MCP manifest written; import it in your Devin MCP configuration")
            }
            _ => println!("restart or reload your {runtime} MCP client to pick up agenthub"),
        }
    }
    Ok(outcome)
}
