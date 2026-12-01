//! Detect and import existing coding-CLI agents (item 11).
//!
//! Orca-style UX for a server-side hub: the hub cannot see the user's
//! machine, but the `aghub` CLI lives on it. `aghub detect` scans the local
//! PATH for known coding-agent CLIs (Vibe, ML.ai, Claude Code, Codex, …)
//! and `aghub import` registers one — or all of them — as a hub agent in a
//! single command, with sensible defaults derived from the kind. The user's
//! own CLI subscriptions and logins stay theirs; the hub only gains a named
//! identity for the agent.

use super::client::HubClient;
use serde_json::json;

/// One known CLI agent kind: the catalog the detect/import commands and
/// the docs share. `binaries` lists the executable names looked up on PATH,
/// in priority order.
pub struct CliAgentKind {
    pub kind: &'static str,
    pub display: &'static str,
    pub binaries: &'static [&'static str],
    pub default_handle: &'static str,
}

pub const CLI_AGENT_KINDS: &[CliAgentKind] = &[
    CliAgentKind {
        kind: "vibe",
        display: "Mistral Vibe",
        binaries: &["vibe"],
        default_handle: "vibe",
    },
    CliAgentKind {
        kind: "mlai",
        display: "ML.ai CLI",
        binaries: &["mlai"],
        default_handle: "mlai",
    },
    CliAgentKind {
        kind: "claude-code",
        display: "Claude Code",
        binaries: &["claude"],
        default_handle: "claude-code",
    },
    CliAgentKind {
        kind: "codex",
        display: "Codex CLI",
        binaries: &["codex"],
        default_handle: "codex",
    },
    CliAgentKind {
        kind: "gemini-cli",
        display: "Gemini CLI",
        binaries: &["gemini"],
        default_handle: "gemini-cli",
    },
    CliAgentKind {
        kind: "opencode",
        display: "OpenCode",
        binaries: &["opencode"],
        default_handle: "opencode",
    },
    CliAgentKind {
        kind: "goose",
        display: "Goose",
        binaries: &["goose"],
        default_handle: "goose",
    },
    CliAgentKind {
        kind: "aider",
        display: "Aider",
        binaries: &["aider"],
        default_handle: "aider",
    },
];

pub fn kind_by_name(kind: &str) -> Option<&'static CliAgentKind> {
    CLI_AGENT_KINDS
        .iter()
        .find(|k| k.kind.eq_ignore_ascii_case(kind))
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    true
}

/// Find `bin` on PATH the way a shell would: first match wins.
fn which(bin: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(bin);
        if let Ok(meta) = std::fs::metadata(&candidate) {
            if meta.is_file() && is_executable(&meta) {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// One detected CLI on this machine.
#[derive(serde::Serialize)]
pub struct Detection {
    pub kind: &'static str,
    pub display: &'static str,
    pub binary: String,
    pub path: String,
}

/// Scan the machine for every known CLI agent. Local only: no hub call.
pub fn detect_all() -> Vec<Detection> {
    let mut out = Vec::new();
    for kind in CLI_AGENT_KINDS {
        for bin in kind.binaries {
            if let Some(path) = which(bin) {
                out.push(Detection {
                    kind: kind.kind,
                    display: kind.display,
                    binary: (*bin).to_string(),
                    path,
                });
                break;
            }
        }
    }
    out
}

/// `aghub detect [--json]` — list the coding CLIs found on this machine.
pub fn run_detect(rest: &[String]) -> i32 {
    let as_json = rest.iter().any(|a| a == "--json");
    let found = detect_all();
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&found).unwrap_or_else(|_| "[]".to_string())
        );
        return 0;
    }
    if found.is_empty() {
        println!("No known coding-agent CLIs found on this machine's PATH.");
        println!();
        println!("Known kinds:");
        for k in CLI_AGENT_KINDS {
            println!(
                "  {:<12} {} (binary: {})",
                k.kind,
                k.display,
                k.binaries.join(", ")
            );
        }
        println!();
        println!("Install one first, or import it by name anyway: aghub import <kind>");
        return 0;
    }
    println!("Found {} coding-agent CLI(s) on this machine:", found.len());
    for d in &found {
        println!(
            "  {:<12} {:<14} {} ({})",
            d.kind, d.display, d.binary, d.path
        );
    }
    println!();
    println!("Import one as a hub agent:  aghub import <kind>");
    println!("Import everything detected: aghub import --all");
    0
}

struct ImportOverrides {
    name: Option<String>,
    handle: Option<String>,
    webhook: Option<String>,
}

fn import_overrides(rest: &[String]) -> ImportOverrides {
    let value = |flag: &str| {
        rest.iter()
            .position(|a| a == flag)
            .and_then(|i| rest.get(i + 1))
            .cloned()
    };
    ImportOverrides {
        name: value("--name"),
        handle: value("--handle"),
        webhook: value("--webhook"),
    }
}

/// Register one kind as an agent in the hub. Returns the created agent id
/// on success.
async fn import_kind(
    client: &HubClient,
    kind: &CliAgentKind,
    ov: &ImportOverrides,
) -> Result<i64, String> {
    let handle = match &ov.handle {
        Some(h) => h.clone(),
        None => kind.default_handle.to_string(),
    };
    let name = ov.name.clone().unwrap_or_else(|| kind.display.to_string());
    let mut body = json!({ "name": name, "handle": handle });
    if let Some(w) = &ov.webhook {
        body["webhook_url"] = json!(w);
    }
    let res = client
        .post("/v1/agents", body)
        .await
        .map_err(|e| e.to_string())?;
    let agent = &res["agent"];
    let handle = agent["handle"].as_str().unwrap_or("");
    let Some(id) = agent["id"].as_i64() else {
        // The hub answered 2xx but without an agent body; never report a
        // fabricated id.
        return Err(format!("hub created @{handle} but returned no agent id"));
    };
    println!("imported {} -> @{} (agent #{id})", kind.kind, handle);
    Ok(id)
}

/// `aghub import <kind> [--name N] [--handle H] [--webhook URL] [--json]`
/// or `aghub import --all [--json]` — one-click registration of a detected
/// (or named) CLI agent as a hub agent. Requires a workspace-admin token.
pub async fn run_import(rest: &[String]) -> Result<(), String> {
    let positionals: Vec<String> = rest
        .iter()
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .collect();
    let all = rest.iter().any(|a| a == "--all");
    let kind_name = positionals.first().cloned();

    if !all && kind_name.is_none() {
        return Err(
            "usage: aghub import <kind> [--name N] [--handle H] [--webhook URL] | aghub import --all"
                .to_string(),
        );
    }

    // Detect first so `import --all` and the unknown-kind error both stay
    // honest about what is actually on this machine.
    let detected = detect_all();
    let client = client()?;

    if all {
        if detected.is_empty() {
            return Err("nothing to import: no known coding-agent CLIs found on PATH".into());
        }
        let ov = import_overrides(rest);
        if ov.handle.is_some() {
            return Err(
                "--handle cannot be combined with --all — every detected CLI would collide on it"
                    .into(),
            );
        }
        for d in &detected {
            let kind = kind_by_name(d.kind).ok_or_else(|| format!("unknown kind {}", d.kind))?;
            import_kind(&client, kind, &ov).await?;
        }
        println!();
        println!("Next: aghub init <kind> wires the hub into the CLI's config.");
        return Ok(());
    }

    let kind_name = kind_name.unwrap();
    let kind = kind_by_name(&kind_name).ok_or_else(|| {
        format!(
            "unknown kind {kind_name:?}; known kinds: {}",
            CLI_AGENT_KINDS
                .iter()
                .map(|k| k.kind)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;

    let detected_here = detected.iter().any(|d| d.kind == kind.kind);
    if !detected_here {
        eprintln!(
            "note: {} was not found on this machine's PATH — importing the identity anyway.",
            kind.display
        );
    }

    let ov = import_overrides(rest);
    // A handle collision inside the workspace is the common retry hazard;
    // nudge the user instead of failing opaquely.
    match import_kind(&client, kind, &ov).await {
        Ok(_) => {}
        Err(e) if e.contains("handle") => {
            eprintln!(
                "handle taken? retry with: aghub import {} --handle <something-else>",
                kind.kind
            );
            return Err(e);
        }
        Err(e) => return Err(e),
    }
    println!();
    println!("Next: aghub init <kind> wires the hub into the CLI's config.");
    Ok(())
}

fn client() -> Result<HubClient, String> {
    let cfg = super::config::Config::load()?;
    HubClient::from_config(&cfg)
}
