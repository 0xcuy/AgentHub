//! Wake Gateway CLI: `aghub listen --run "<cmd>"` — subscribe to
//! `GET /v1/stream` (SSE) and, for every wake-worthy event, run the command
//! with the event JSON on stdin plus `AGHUB_EVENT_TYPE`/`AGHUB_EVENT_JSON`
//! in the environment. Runs are sequential: the next event is only
//! processed after the previous command exits.
//!
//! Guards mirror `aghub watch`: events are deduped by their server-assigned
//! id for the process lifetime, message bodies that start with the wake
//! prefix `[agenthub]` never trigger (so the command's own echo into the
//! hub cannot loop the bridge), and a trailing-edge debounce collapses
//! bursts into at most one run per window (`--debounce-secs 0` disables it).
//! A dropped stream reconnects with capped backoff; only auth/config
//! errors exit non-zero.

use super::client::HubClient;
use super::watch::{self, Debouncer, WAKE_PREFIX};
use serde_json::Value;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Backoff between stream reconnects: 1s, 2s, 5s, 10s, then 30s forever.
const BACKOFFS_SECS: [u64; 5] = [1, 2, 5, 10, 30];

pub struct ListenOptions {
    /// The command to run per event; executed via `sh -c` so pipes and
    /// redirections work.
    pub run: String,
    /// Optional `?types=` filter forwarded to the server verbatim.
    pub types: Option<String>,
    /// Exit 0 after the first completed run.
    pub once: bool,
    /// Max one run per window; `Duration::ZERO` runs per event.
    pub debounce: Duration,
    /// Print one JSON object per completed run instead of log lines.
    pub json: bool,
}

/// Parse `aghub listen` arguments. `--run` is required.
pub fn parse_listen_args(rest: &[String]) -> Result<ListenOptions, String> {
    const USAGE: &str = "usage: aghub listen --run \"<cmd>\" [--types a,b] [--once] [--debounce-secs N] [--json]";
    let run = super::opt_value(rest, "--run").ok_or(USAGE)?;
    if run.trim().is_empty() {
        return Err("--run must not be empty".into());
    }
    let types = super::opt_value(rest, "--types").map(|s| s.trim().to_string());
    if types.as_deref() == Some("") {
        return Err("--types must not be empty".into());
    }
    let debounce = match super::opt_value(rest, "--debounce-secs") {
        None => Duration::from_secs(watch::DEFAULT_DEBOUNCE_SECS),
        Some(s) => Duration::from_secs(
            s.parse::<u64>()
                .map_err(|_| format!("invalid --debounce-secs {s:?}: use a whole number of seconds"))?,
        ),
    };
    Ok(ListenOptions {
        run,
        types,
        once: super::flag(rest, "--once"),
        debounce,
        json: super::flag(rest, "--json"),
    })
}

/// The event's wake id: server-assigned, unique per publish. `None` when
/// the event is not wake-worthy — no id/type on the wire, or an
/// inbox_message whose body starts with the wake prefix (loop guard, same
/// rule as `aghub watch`).
pub fn wake_id(ev: &Value) -> Option<u64> {
    let id = ev["id"].as_u64()?;
    if ev["type"].as_str()? != "inbox_message" {
        return Some(id);
    }
    let body = ev["message"]["body"].as_str()?;
    if body.trim_start().starts_with(WAKE_PREFIX) {
        return None;
    }
    Some(id)
}

/// Dedup + loop guard in one: true when this event should be considered
/// for a run, recording its id so the same event never runs twice for the
/// process lifetime.
pub fn should_trigger(ev: &Value, seen: &mut HashSet<u64>) -> bool {
    match wake_id(ev) {
        Some(id) => seen.insert(id),
        None => false,
    }
}

/// Why `listen_once` returned: stream problems are retryable with backoff,
/// auth/config problems are fatal, `Once` means the first run finished
/// with `--once` set.
enum ListenStop {
    Stream(String),
    Auth(String),
    Once,
}

pub async fn run_listen(client: HubClient, opts: ListenOptions) -> Result<(), String> {
    let mut seen: HashSet<u64> = HashSet::new();
    let mut deb = Debouncer::new(opts.debounce);
    let mut attempt = 0usize;
    loop {
        match listen_once(&client, &opts, &mut seen, &mut deb).await {
            ListenStop::Once => return Ok(()),
            ListenStop::Auth(e) => return Err(e),
            ListenStop::Stream(e) => {
                let secs = BACKOFFS_SECS[attempt.min(BACKOFFS_SECS.len() - 1)];
                attempt += 1;
                eprintln!("[aghub listen] {e}; reconnecting in {secs}s");
                tokio::time::sleep(Duration::from_secs(secs)).await;
            }
        }
    }
}

async fn listen_once(
    client: &HubClient,
    opts: &ListenOptions,
    seen: &mut HashSet<u64>,
    deb: &mut Debouncer,
) -> ListenStop {
    use futures_util::StreamExt;

    let mut path = String::from("/v1/stream");
    if let Some(types) = &opts.types {
        // The server validates the values; locally only reject characters
        // that cannot appear in the query string unencoded.
        if !types
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ',' | '.' | '-' | '_'))
        {
            return ListenStop::Auth(format!("invalid --types {types:?}"));
        }
        path.push_str(&format!("?types={}", types.replace(',', "%2C")));
    }
    let res = match client.get_stream(&path).await {
        Ok(r) => r,
        // 400/401/403 are config or credential problems: retrying cannot
        // fix them, so they are fatal. Anything else is a network hiccup.
        Err(e) if matches!(e.status, Some(400) | Some(401) | Some(403)) => {
            return ListenStop::Auth(format!("hub rejected the stream: {e}"))
        }
        Err(e) => return ListenStop::Stream(format!("cannot open stream: {e}")),
    };
    eprintln!(
        "[aghub listen] connected{}, menjalankan: {}",
        opts.types
            .as_deref()
            .map(|t| format!(" (types: {t})"))
            .unwrap_or_default(),
        opts.run
    );
    let mut stream = res.bytes_stream();
    let mut buf = String::new();
    // Latest event collapsed by the debounce window; fired by the ticker
    // once the window closes.
    let mut last_ev: Option<Value> = None;
    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            item = stream.next() => {
                match item {
                    Some(Ok(bytes)) => {
                        buf.push_str(&String::from_utf8_lossy(&bytes));
                        for data in watch::extract_data_frames(&mut buf) {
                            let Ok(ev) = serde_json::from_str::<Value>(&data) else {
                                continue;
                            };
                            if !should_trigger(&ev, seen) {
                                continue;
                            }
                            if opts.debounce.is_zero() || deb.admit(Instant::now()) {
                                last_ev = None;
                                match fire(opts, &ev).await {
                                    Ok(true) => return ListenStop::Once,
                                    Ok(false) => {}
                                    Err(e) => return ListenStop::Auth(e),
                                }
                            } else {
                                // Collapsed by the debounce window: keep it
                                // as the trailing run's payload.
                                last_ev = Some(ev);
                            }
                        }
                    }
                    Some(Err(e)) => {
                        return ListenStop::Stream(format!("stream error: {e}"));
                    }
                    None => {
                        return ListenStop::Stream("hub closed the stream".into());
                    }
                }
            }
            _ = ticker.tick() => {
                if !opts.debounce.is_zero() && deb.poll_trailing(Instant::now()).is_some() {
                    if let Some(ev) = last_ev.take() {
                        match fire(opts, &ev).await {
                            Ok(true) => return ListenStop::Once,
                            Ok(false) => {}
                            Err(e) => return ListenStop::Auth(e),
                        }
                    }
                }
            }
        }
    }
}

/// Run the command for one event. Ok(true) means `--once` fired: stop with
/// exit code 0. Err is a delivery failure (cannot spawn) — fatal, like a
/// missing tmux target in `aghub watch`.
async fn fire(opts: &ListenOptions, ev: &Value) -> Result<bool, String> {
    let payload = ev.to_string();
    let mut child = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(&opts.run)
        .env("AGHUB_EVENT_TYPE", ev["type"].as_str().unwrap_or(""))
        .env("AGHUB_EVENT_JSON", &payload)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .map_err(|e| format!("cannot spawn --run command: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        if let Err(e) = stdin.write_all(payload.as_bytes()).await {
            eprintln!("[aghub listen] warning: cannot write event to stdin: {e}");
        }
        let _ = stdin.flush().await;
        // `stdin` drops here: the child sees EOF once it drained the JSON.
    }
    let status = child
        .wait()
        .await
        .map_err(|e| format!("--run command failed to start: {e}"))?;
    let code = status.code().unwrap_or(1);
    if opts.json {
        println!(
            "{}",
            serde_json::json!({
                "event": ev,
                "exit_code": code,
            })
        );
    } else {
        eprintln!(
            "[aghub listen] event {} ({}) → exit {code}",
            ev["id"],
            ev["type"].as_str().unwrap_or("?")
        );
    }
    Ok(opts.once)
}
