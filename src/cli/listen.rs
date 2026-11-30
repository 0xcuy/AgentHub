//! Wake Gateway CLI: `aghub listen --run "<cmd>"`.
//!
//! The listener subscribes to `GET /v1/stream`, resumes from `?since=`, and
//! executes the command through `sh -c` with the event supplied only through
//! environment variables and newline-delimited JSON on stdin — never by
//! interpolating the payload into the shell command. Runs are processed in
//! order. With the default `--max-concurrent 1` a running command is the
//! concurrency guard: later events remain queued in the stream and are then
//! handled cleanly, one at a time, with no orphaned children.

use super::client::HubClient;
use super::watch::{self, Debouncer, WAKE_PREFIX};
use serde_json::Value;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Reconnect backoff required by the wake gateway contract: 1s, 2s, 4s,
/// then capped exponential growth to at most 30s.
const BACKOFFS_SECS: [u64; 5] = [1, 2, 4, 8, 30];
const DEFAULT_EVENTS: &str = "dm,task,approval";

pub struct ListenOptions {
    /// Command executed through `sh -c`; event payloads are never inserted
    /// into this string.
    pub run: String,
    /// Optional legacy `?types=` filter. `--events` is the preferred flag.
    pub types: Option<String>,
    /// Comma-separated wake kinds; default `dm,task,approval`.
    pub events: String,
    /// Exit 0 after the first completed batch/run.
    pub once: bool,
    /// Trailing-edge debounce; zero disables it.
    pub debounce: Duration,
    /// Print one JSON object per completed run instead of log lines.
    pub json: bool,
    /// Optional durable cursor file, written atomically with mode 600.
    pub cursor_file: Option<String>,
    /// Parsed for script compatibility. Ordered queueing is always safe; 1
    /// is the default and strongest guard.
    pub max_concurrent: usize,
    /// Fall back to bounded long-poll after repeated SSE failures.
    pub poll_fallback: bool,
}

impl Default for ListenOptions {
    fn default() -> Self {
        Self {
            run: String::new(),
            types: None,
            events: DEFAULT_EVENTS.to_string(),
            once: false,
            debounce: Duration::from_secs(watch::DEFAULT_DEBOUNCE_SECS),
            json: false,
            cursor_file: None,
            max_concurrent: 1,
            poll_fallback: false,
        }
    }
}

/// Parse `aghub listen` arguments. `--run` is required.
pub fn parse_listen_args(rest: &[String]) -> Result<ListenOptions, String> {
    const USAGE: &str = "usage: aghub listen --run \"<cmd>\" [--events dm,task,approval] [--once] [--cursor-file P] [--max-concurrent N] [--poll-fallback] [--debounce-secs N (default 20)] [--json]";
    let run = super::opt_value(rest, "--run").ok_or(USAGE)?;
    if run.trim().is_empty() {
        return Err("--run must not be empty".into());
    }
    let types = super::opt_value(rest, "--types").map(|s| s.trim().to_string());
    if types.as_deref() == Some("") {
        return Err("--types must not be empty".into());
    }
    let events = super::opt_value(rest, "--events")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_EVENTS.to_string());
    for kind in events.split(',') {
        if !matches!(
            kind.trim(),
            "dm"
                | "mention"
                | "channel_message"
                | "task"
                | "approval"
                | "reply.delivery_failed"
                | "run.correction_queued"
                | "run.correction_applied"
        ) {
            return Err(format!(
                "invalid --events entry {:?}; valid: dm,mention,channel_message,task,approval,reply.delivery_failed,run.correction_queued,run.correction_applied",
                kind.trim()
            ));
        }
    }
    let debounce = match super::opt_value(rest, "--debounce-secs") {
        None => Duration::from_secs(watch::DEFAULT_DEBOUNCE_SECS),
        Some(s) => Duration::from_secs(
            s.parse::<u64>()
                .map_err(|_| format!("invalid --debounce-secs {s:?}: use a whole number of seconds"))?,
        ),
    };
    let max_concurrent = match super::opt_value(rest, "--max-concurrent") {
        None => 1,
        Some(s) => s
            .parse::<usize>()
            .ok()
            .filter(|n| *n >= 1)
            .ok_or_else(|| format!("invalid --max-concurrent {s:?}: use a number >= 1"))?,
    };
    Ok(ListenOptions {
        run,
        types,
        events,
        once: super::flag(rest, "--once"),
        debounce,
        json: super::flag(rest, "--json"),
        cursor_file: super::opt_value(rest, "--cursor-file"),
        max_concurrent,
        poll_fallback: super::flag(rest, "--poll-fallback"),
    })
}

/// The event's wake id: server-assigned and monotonic. `None` when the
/// event is malformed or is the `[agenthub]` self-echo loop guard.
pub fn wake_id(ev: &Value) -> Option<u64> {
    let id = ev["id"].as_u64()?;
    let ty = ev["type"].as_str()?;
    if !matches!(
        ty,
        "dm"
            | "mention"
            | "channel_message"
            | "inbox_message"
            | "task"
            | "approval"
            | "run.correction_queued"
            | "run.correction_applied"
    ) {
        return None;
    }
    if matches!(ty, "dm" | "mention" | "channel_message" | "inbox_message") {
        let body = ev["message"]["body"].as_str()?;
        if body.trim_start().starts_with(WAKE_PREFIX) {
            return None;
        }
    }
    Some(id)
}

/// Dedup + self-loop guard in one: true when this event should be considered
/// for a run, recording its id so the same event never runs twice in this
/// process. `self_agent_id` additionally drops any server-side self echo.
pub fn should_trigger_for(ev: &Value, seen: &mut HashSet<u64>, self_agent_id: i64) -> bool {
    if ev["sender_id"].as_i64() == Some(self_agent_id) && self_agent_id > 0 {
        return false;
    }
    match wake_id(ev) {
        Some(id) => seen.insert(id),
        None => false,
    }
}

/// Compatibility wrapper used by older tests and embedders.
pub fn should_trigger(ev: &Value, seen: &mut HashSet<u64>) -> bool {
    should_trigger_for(ev, seen, 0)
}

struct Cursor {
    value: u64,
    file: Option<String>,
}

impl Cursor {
    fn load(file: Option<&String>) -> Self {
        let value = file
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        Self {
            value,
            file: file.cloned(),
        }
    }

    fn save(&mut self, value: u64) {
        self.value = self.value.max(value);
        let Some(path) = &self.file else { return };
        let path = std::path::Path::new(path);
        let tmp = path.with_extension(format!(
            "tmp-{}",
            std::process::id()
        ));
        let write_result = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.create(true).write(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            writeln!(f, "{}", self.value)?;
            f.sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
            }
            std::fs::rename(&tmp, path)?;
            Ok(())
        })();
        if let Err(e) = write_result {
            let _ = std::fs::remove_file(&tmp);
            eprintln!("[aghub listen] warning: cannot save cursor file: {e}");
        }
    }
}

enum ListenStop {
    Stream(String),
    Auth(String),
    Once,
    Repoll,
}

pub async fn run_listen(client: HubClient, opts: ListenOptions) -> Result<(), String> {
    if opts.max_concurrent > 1 {
        eprintln!(
            "[aghub listen] note: events are executed as an ordered queue; --max-concurrent {} does not reorder them",
            opts.max_concurrent
        );
    }
    let self_id = client
        .me()
        .await
        .ok()
        .and_then(|me| {
            me["agent"]["id"]
                .as_i64()
                .or_else(|| me["id"].as_i64())
        })
        .unwrap_or(0);
    let mut seen: HashSet<u64> = HashSet::new();
    let mut deb = Debouncer::new(opts.debounce);
    let mut cursor = Cursor::load(opts.cursor_file.as_ref());
    let mut attempt = 0usize;
    let mut sse_failures = 0usize;
    let mut use_poll = false;
    loop {
        let stop = if use_poll {
            poll_once(&client, &opts, &mut seen, &mut cursor, self_id).await
        } else {
            listen_sse_once(&client, &opts, &mut seen, &mut deb, &mut cursor, self_id).await
        };
        match stop {
            ListenStop::Once => return Ok(()),
            ListenStop::Auth(e) => return Err(e),
            ListenStop::Repoll => continue,
            ListenStop::Stream(e) => {
                if !use_poll {
                    sse_failures += 1;
                    if opts.poll_fallback && sse_failures >= 3 {
                        eprintln!("[aghub listen] SSE repeatedly failed; falling back to long-poll wait=20");
                        use_poll = true;
                        continue;
                    }
                }
                let secs = BACKOFFS_SECS[attempt.min(BACKOFFS_SECS.len() - 1)];
                attempt += 1;
                eprintln!("[aghub listen] {e}; reconnecting in {secs}s");
                tokio::time::sleep(Duration::from_secs(secs)).await;
            }
        }
    }
}

fn selected_events(opts: &ListenOptions) -> String {
    opts.types.clone().unwrap_or_else(|| opts.events.clone())
}

fn stream_path(opts: &ListenOptions, since: u64, poll: bool) -> Result<String, String> {
    let events = selected_events(opts);
    if !events
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ',' | '.' | '-' | '_'))
    {
        return Err(format!("invalid event filter {events:?}"));
    }
    let mode = if poll { "poll" } else { "sse" };
    let mut path = format!(
        "/v1/stream?mode={mode}&since={since}&events={}",
        events.replace(',', "%2C")
    );
    if poll {
        path.push_str("&wait=20");
    }
    Ok(path)
}

async fn listen_sse_once(
    client: &HubClient,
    opts: &ListenOptions,
    seen: &mut HashSet<u64>,
    deb: &mut Debouncer,
    cursor: &mut Cursor,
    self_id: i64,
) -> ListenStop {
    use futures_util::StreamExt;

    let path = match stream_path(opts, cursor.value, false) {
        Ok(p) => p,
        Err(e) => return ListenStop::Auth(e),
    };
    let res = match client.get_stream(&path).await {
        Ok(r) => r,
        Err(e) if matches!(e.status, Some(400) | Some(401) | Some(403)) => {
            return ListenStop::Auth(format!("hub rejected the stream: {e}"))
        }
        Err(e) => return ListenStop::Stream(format!("cannot open stream: {e}")),
    };
    eprintln!(
        "[aghub listen] connected (events: {}, since: {}), running: {}",
        selected_events(opts),
        cursor.value,
        opts.run
    );
    let mut stream = res.bytes_stream();
    let mut buf = String::new();
    // Events inside a debounce window are held here and executed in order
    // once the window closes — never dropped — so the cursor only ever
    // advances past events that actually ran.
    let mut pending: Vec<Value> = Vec::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            item = stream.next() => {
                match item {
                    Some(Ok(bytes)) => {
                        buf.push_str(&String::from_utf8_lossy(&bytes));
                        for data in watch::extract_data_frames(&mut buf) {
                            let Ok(ev) = serde_json::from_str::<Value>(&data) else { continue };
                            if !should_trigger_for(&ev, seen, self_id) { continue }
                            if opts.debounce.is_zero() || deb.admit(Instant::now()) {
                                match fire(opts, &ev, cursor, client).await {
                                    Ok(true) => return ListenStop::Once,
                                    Ok(false) => {}
                                    Err(e) => return ListenStop::Auth(e),
                                }
                            } else {
                                eprintln!(
                                    "[aghub listen] debounce: deferring event {} ({}) for the end of the window",
                                    ev["id"], ev["type"].as_str().unwrap_or("?")
                                );
                                pending.push(ev);
                            }
                        }
                    }
                    Some(Err(e)) => return ListenStop::Stream(format!("stream error: {e}")),
                    None => return ListenStop::Stream("hub closed the stream".into()),
                }
            }
            _ = ticker.tick() => {
                if !opts.debounce.is_zero() && deb.poll_trailing(Instant::now()).is_some() {
                    for ev in pending.drain(..) {
                        match fire(opts, &ev, cursor, client).await {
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

async fn poll_once(
    client: &HubClient,
    opts: &ListenOptions,
    seen: &mut HashSet<u64>,
    cursor: &mut Cursor,
    self_id: i64,
) -> ListenStop {
    let path = match stream_path(opts, cursor.value, true) {
        Ok(p) => p,
        Err(e) => return ListenStop::Auth(e),
    };
    let res = match client.get(&path).await {
        Ok(v) => v,
        Err(e) if matches!(e.status, Some(400) | Some(401) | Some(403)) => {
            return ListenStop::Auth(format!("hub rejected long-poll: {e}"))
        }
        Err(e) => return ListenStop::Stream(format!("long-poll failed: {e}")),
    };
    let events = res["events"].as_array().cloned().unwrap_or_default();
    if events.is_empty() {
        if let Some(c) = res["next_cursor"].as_u64() {
            cursor.save(c);
        }
        return ListenStop::Repoll;
    }
    for ev in events {
        if !should_trigger_for(&ev, seen, self_id) {
            continue;
        }
        match fire(opts, &ev, cursor, client).await {
            Ok(true) => return ListenStop::Once,
            Ok(false) => {}
            Err(e) => return ListenStop::Auth(e),
        }
    }
    if let Some(c) = res["next_cursor"].as_u64() {
        cursor.save(c);
    }
    ListenStop::Repoll
}

/// Run the command for one event. Ok(true) means `--once` fired. The event
/// is delivered as NDJSON on stdin and through exact AGHUB_EVENT_* env vars;
/// it is never concatenated into the shell command string.
async fn fire(
    opts: &ListenOptions,
    ev: &Value,
    cursor: &mut Cursor,
    client: &HubClient,
) -> Result<bool, String> {
    let mut payload = ev.to_string();
    payload.push('\n');
    let event_id = ev["id"].as_u64().unwrap_or(0);
    let kind = ev["type"].as_str().unwrap_or("");
    let workspace = ev["workspace_id"].as_i64().map(|n| n.to_string()).unwrap_or_default();
    let mut child = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(&opts.run)
        .env("AGHUB_EVENT_ID", event_id.to_string())
        .env("AGHUB_EVENT_KIND", kind)
        .env("AGHUB_EVENT_TYPE", kind) // legacy alias for early adopters
        .env("AGHUB_EVENT_JSON", ev.to_string())
        .env("AGHUB_WORKSPACE_ID", workspace)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot spawn --run command: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        if let Err(e) = stdin.write_all(payload.as_bytes()).await {
            eprintln!("[aghub listen] warning: cannot write event to stdin: {e}");
        }
        let _ = stdin.flush().await;
    }
    let output = child
        .wait_with_output()
        .await
        .map_err(|e| format!("--run command failed: {e}"))?;
    if !output.stdout.is_empty() {
        print!("{}", String::from_utf8_lossy(&output.stdout));
    }
    let code = output.status.code().unwrap_or(1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr_summary = stderr.trim().chars().take(500).collect::<String>();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if event_id > 0 {
        cursor.save(event_id);
        let ack = client
            .post("/v1/stream/ack", serde_json::json!({ "last_event_id": cursor.value }))
            .await;
        if let Err(e) = ack {
            eprintln!("[aghub listen] warning: cannot ack cursor: {e}");
        }
    }
    if opts.json {
        println!(
            "{}",
            serde_json::json!({
                "event": ev,
                "exit_code": code,
                "stderr": stderr_summary,
            })
        );
    } else if stderr_summary.is_empty() {
        eprintln!("[aghub listen] ts={ts} event {event_id} ({kind}) exit={code}");
    } else {
        eprintln!("[aghub listen] ts={ts} event {event_id} ({kind}) exit={code} stderr={stderr_summary:?}");
    }
    Ok(opts.once)
}
