//! One-command AgentHub onboarding for CLI/MCP runtimes.
//!
//! The runtime MCP configs never contain the bearer token. They point at the
//! aghub binary and set AGHUB_CONFIG to the mode-0600 config written here.

use super::client::HubClient;
use super::config::Config;
use serde_json::json;
use std::net::IpAddr;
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
        .filter(|s| !s.is_empty())
}

fn has(rest: &[String], name: &str) -> bool {
    rest.iter().any(|a| a == name)
}

const INIT_USAGE: &str = "usage: aghub init <claude|claude-code|codex|devin|vibe|gemini> [--url URL | --hub URL] [--token TOKEN] [--project-dir DIR] [--config-dir DIR] [--global] [--dry-run] [--no-test] [--json]";

/// Maps a user-supplied runtime name (including aliases) to its canonical name.
pub fn normalize_runtime(runtime: &str) -> Option<&'static str> {
    Some(match runtime {
        "claude" | "claude-code" => "claude",
        "codex" => "codex",
        "devin" => "devin",
        "vibe" => "vibe",
        "gemini" => "gemini",
        _ => return None,
    })
}

/// Resolves the hub URL flag: `--hub` is an alias for `--url`. Supplying both
/// is accepted only when they name the same hub (ignoring trailing slashes).
pub fn flag_hub_url(rest: &[String]) -> Result<Option<String>, String> {
    match (opt(rest, "--url"), opt(rest, "--hub")) {
        (Some(url), Some(hub)) if !urls_match(&url, &hub) => Err(format!(
            "conflicting hub URLs: --url {url} and --hub {hub}; pass only one"
        )),
        (Some(url), _) => Ok(Some(url)),
        (None, hub) => Ok(hub),
    }
}

fn absolutize(path: PathBuf) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path)
    } else {
        std::path::absolute(&path)
            .map_err(|e| format!("cannot resolve absolute path for {}: {e}", path.display()))
    }
}

fn home_base(config_dir: Option<&str>) -> Result<PathBuf, String> {
    let base = if let Some(dir) = config_dir.filter(|s| !s.trim().is_empty()) {
        PathBuf::from(dir)
    } else {
        std::env::var("HOME")
            .map(PathBuf::from)
            .map_err(|_| "HOME is not set; pass --config-dir".to_string())?
    };
    absolutize(base)
}

fn is_loopback_host(host: &str) -> bool {
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

fn validate_url(url: &str) -> Result<String, String> {
    let clean = url.trim().trim_end_matches('/').to_string();
    if !(clean.starts_with("http://") || clean.starts_with("https://")) {
        return Err("url must start with http:// or https://".into());
    }
    let parsed = reqwest::Url::parse(&clean).map_err(|e| format!("invalid url: {e}"))?;
    if parsed.scheme() == "http" {
        let host = parsed.host_str().unwrap_or_default();
        if !is_loopback_host(host) {
            return Err(
                "plain http is only allowed for loopback onboarding; use https for remote hubs"
                    .into(),
            );
        }
    }
    Ok(clean)
}

fn urls_match(left: &str, right: &str) -> bool {
    left.trim().trim_end_matches('/') == right.trim().trim_end_matches('/')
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
    let echo_disabled = if secret {
        match std::process::Command::new("stty").arg("-echo").status() {
            Ok(status) if status.success() => true,
            Ok(status) => {
                return Err(format!(
                    "cannot disable terminal echo for a secret prompt (stty exited {status}); pass --token"
                ));
            }
            Err(e) => {
                return Err(format!(
                    "cannot disable terminal echo for a secret prompt ({e}); pass --token"
                ));
            }
        }
    } else {
        false
    };
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    if echo_disabled {
        let restore = std::process::Command::new("stty").arg("echo").status();
        eprintln!();
        match restore {
            Ok(status) if status.success() => {}
            Ok(status) => {
                return Err(format!(
                    "cannot restore terminal echo (stty exited {status})"
                ))
            }
            Err(e) => return Err(format!("cannot restore terminal echo: {e}")),
        }
    }
    read.map_err(|e| format!("cannot read {prompt}: {e}"))?;
    Ok(line.trim().to_string())
}

fn atty_stdin() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

fn ensure_not_symlink(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "refusing to write through symlink {}; move it aside and retry",
            path.display()
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot inspect {}: {e}", path.display())),
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| "config".into());
    name.push(".bak");
    path.with_file_name(name)
}

fn backup(path: &Path) -> Result<(), String> {
    if path.exists() {
        ensure_not_symlink(path)?;
        let bak = backup_path(path);
        ensure_not_symlink(&bak)?;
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
    ensure_not_symlink(path)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    backup(path)?;
    std::fs::write(path, body).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(())
}

fn merge_mcp_json(path: &Path, exe: &str, aghub_config: &Path) -> Result<String, String> {
    ensure_not_symlink(path)?;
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

fn toml_table_name(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix("[[") {
        return rest.find("]]").map(|end| rest[..end].trim());
    }
    if !trimmed.starts_with('[') {
        return None;
    }
    trimmed[1..].find(']').map(|end| trimmed[1..1 + end].trim())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TomlMultilineString {
    None,
    Basic,
    Literal,
}

fn escaped(bytes: &[u8], pos: usize) -> bool {
    let mut backslashes = 0;
    let mut i = pos;
    while i > 0 && bytes[i - 1] == b'\\' {
        backslashes += 1;
        i -= 1;
    }
    backslashes % 2 == 1
}

fn scan_toml_multiline_string(line: &str, state: &mut TomlMultilineString) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_basic_single = false;
    let mut in_literal_single = false;
    while i < bytes.len() {
        match *state {
            TomlMultilineString::Basic => {
                if bytes[i] == 34 && !escaped(bytes, i) {
                    let mut end = i;
                    while end < bytes.len() && bytes[end] == 34 {
                        end += 1;
                    }
                    let run = end - i;
                    if run >= 3 {
                        // TOML permits one or two content quotes immediately
                        // before the closing delimiter, so a run of four or
                        // five quotes closes at its final three quotes.
                        let close_start = i + run - 3;
                        *state = TomlMultilineString::None;
                        i = close_start + 3;
                    } else {
                        i = end;
                    }
                } else {
                    i += 1;
                }
            }
            TomlMultilineString::Literal => {
                if bytes[i] == 39 {
                    let mut end = i;
                    while end < bytes.len() && bytes[end] == 39 {
                        end += 1;
                    }
                    let run = end - i;
                    if run >= 3 {
                        let close_start = i + run - 3;
                        *state = TomlMultilineString::None;
                        i = close_start + 3;
                    } else {
                        i = end;
                    }
                } else {
                    i += 1;
                }
            }
            TomlMultilineString::None => {
                if in_basic_single {
                    if bytes[i] == 34 && !escaped(bytes, i) {
                        in_basic_single = false;
                    }
                    i += 1;
                } else if in_literal_single {
                    if bytes[i] == 39 {
                        in_literal_single = false;
                    }
                    i += 1;
                } else if bytes[i..].starts_with(&[34, 34, 34]) {
                    *state = TomlMultilineString::Basic;
                    i += 3;
                } else if bytes[i..].starts_with(&[39, 39, 39]) {
                    *state = TomlMultilineString::Literal;
                    i += 3;
                } else if bytes[i] == 34 {
                    in_basic_single = true;
                    i += 1;
                } else if bytes[i] == 39 {
                    in_literal_single = true;
                    i += 1;
                } else if bytes[i] == b'#' {
                    break;
                } else {
                    i += 1;
                }
            }
        }
    }
}

fn strip_codex_blocks(existing: &str) -> String {
    let mut out = String::new();
    let mut skipping = false;
    let mut multiline = TomlMultilineString::None;
    for line in existing.lines() {
        if multiline == TomlMultilineString::None {
            if let Some(table) = toml_table_name(line) {
                if table == "mcp_servers.aghub" || table == "mcp_servers.aghub.env" {
                    skipping = true;
                    scan_toml_multiline_string(line, &mut multiline);
                    continue;
                }
                skipping = false;
            }
        }
        if !skipping {
            out.push_str(line);
            out.push('\n');
        }
        scan_toml_multiline_string(line, &mut multiline);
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
                "unsupported runtime {other}; choose claude, claude-code, codex, devin, vibe, or gemini"
            ));
        }
    })
}

fn config_path(home: &Path, config_dir_override: bool) -> Result<PathBuf, String> {
    if !config_dir_override {
        if let Ok(path) = std::env::var("AGHUB_CONFIG") {
            if !path.trim().is_empty() {
                return absolutize(PathBuf::from(path));
            }
        }
    }
    Ok(home.join(".config").join("aghub").join("config.json"))
}

fn token_for_url(
    url: &str,
    flag_token: Option<String>,
    env_url: Option<&str>,
    env_token: Option<String>,
    existing: Option<&Config>,
    prefer_existing_profile: bool,
) -> Result<String, String> {
    if let Some(token) = flag_token.filter(|t| !t.is_empty()) {
        return Ok(token);
    }
    let env_pair = || {
        if let (Some(env_url), Some(token)) =
            (env_url, env_token.as_ref().filter(|t| !t.is_empty()))
        {
            if urls_match(env_url, url) {
                return Some(token.clone());
            }
        }
        None
    };
    let existing_pair = || {
        existing.and_then(|cfg| {
            if urls_match(&cfg.url, url) {
                Some(cfg.token.clone())
            } else {
                None
            }
        })
    };
    let inherited = if prefer_existing_profile {
        existing_pair().or_else(env_pair)
    } else {
        env_pair().or_else(existing_pair)
    };
    if let Some(token) = inherited {
        return Ok(token);
    }
    if atty_stdin() {
        let token = prompt("AgentHub token", true)?;
        if token.is_empty() {
            return Err("missing AgentHub token".into());
        }
        return Ok(token);
    }
    Err("no token is known for the selected hub URL; pass --token explicitly".into())
}

pub async fn run(rest: &[String]) -> Result<InitOutcome, String> {
    let requested = rest.first().map(String::as_str).unwrap_or("");
    let Some(runtime) = normalize_runtime(requested) else {
        return Err(if requested.is_empty() || requested.starts_with('-') {
            INIT_USAGE.to_string()
        } else {
            format!(
                "unsupported runtime {requested}; choose claude, claude-code, codex, devin, vibe, or gemini\n{INIT_USAGE}"
            )
        });
    };
    let flag_url = flag_hub_url(rest)?;
    let dry_run = has(rest, "--dry-run");
    let no_test = has(rest, "--no-test") || dry_run;
    let json_out = has(rest, "--json");
    let global = has(rest, "--global");
    let config_dir = opt(rest, "--config-dir");
    let config_dir_override = config_dir.is_some();
    let home = home_base(config_dir.as_deref())?;
    let project = absolutize(
        opt(rest, "--project-dir")
            .map(PathBuf::from)
            .unwrap_or(std::env::current_dir().map_err(|e| e.to_string())?),
    )?;
    let explicit_profile = !config_dir_override
        && std::env::var("AGHUB_CONFIG")
            .ok()
            .filter(|p| !p.trim().is_empty())
            .is_some();
    let config_path = config_path(&home, config_dir_override)?;
    ensure_not_symlink(&config_path)?;
    let existing = Config::read_from(&config_path).ok();

    let flag_token = opt(rest, "--token");
    let env_url = std::env::var("AGHUB_URL")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let env_token = std::env::var("AGHUB_TOKEN").ok().filter(|s| !s.is_empty());
    let inherited_url = if explicit_profile {
        existing
            .as_ref()
            .map(|c| c.url.clone())
            .or_else(|| env_url.clone())
    } else {
        env_url
            .clone()
            .or_else(|| existing.as_ref().map(|c| c.url.clone()))
    };
    let url = flag_url
        .or(inherited_url)
        .map(|u| validate_url(&u))
        .transpose()?
        .unwrap_or_else(String::new);
    let url = if url.is_empty() {
        validate_url(&prompt("AgentHub URL", false)?)?
    } else {
        url
    };
    let token = token_for_url(
        &url,
        flag_token,
        env_url.as_deref(),
        env_token,
        existing.as_ref(),
        explicit_profile,
    )?;

    let cfg = Config {
        url: url.clone(),
        token: token.clone(),
    };

    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "aghub".to_string());
    let target = runtime_target(runtime, &home, &project, global, config_dir_override)?;
    ensure_not_symlink(&target)?;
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

    // Verify before replacing the operator's working credentials: a bad token,
    // WAF challenge, or unreachable hub must not break existing integrations.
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
    write_target(&target, &(body + "\n"), dry_run, &mut actions)?;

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
