//! tmux wake bridge: subscribe to `GET /v1/inbox/stream` (SSE) and, when a
//! new inbox receipt arrives, push a one-line summary into a tmux pane via
//! `tmux send-keys`. A trailing-edge debounce collapses bursts (backlogs,
//! busy channels) into at most one wake per window, receipts already woken
//! are deduped for the process lifetime, and wake-formatted bodies are never
//! echoed back — so an agent that repeats the wake line into the hub cannot
//! loop the bridge.

use super::client::HubClient;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

pub const WAKE_PREFIX: &str = "[agenthub]";
pub const DEFAULT_DEBOUNCE_SECS: u64 = 20;
const SNIPPET_CHARS: usize = 160;

/// One wake waiting for delivery.
pub struct Wake {
    pub receipt_id: i64,
    pub text: String,
}

/// Collapse whitespace and cut to a one-line snippet.
pub fn one_line(s: &str) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = collapsed.chars().take(SNIPPET_CHARS).collect();
    if collapsed.chars().count() > SNIPPET_CHARS {
        out.push('…');
    }
    out
}

/// Pull complete SSE frames out of `buf`, leaving any partial frame in
/// place. Returns the joined `data:` payload of each complete frame;
/// keepalive comments (`: keepalive`) and event/id lines are ignored.
pub fn extract_data_frames(buf: &mut String) -> Vec<String> {
    if buf.contains("\r\n") {
        *buf = buf.replace("\r\n", "\n");
    }
    let mut frames = Vec::new();
    while let Some(pos) = buf.find("\n\n") {
        let frame: String = buf.drain(..pos + 2).collect();
        let data: Vec<&str> = frame
            .lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .map(|d| d.strip_prefix(' ').unwrap_or(d))
            .collect();
        if !data.is_empty() {
            frames.push(data.join("\n"));
        }
    }
    frames
}

/// Build the wake line for a stream event. `None` = not wake-worthy
/// (unrecognised payload, or a body that starts with the wake prefix — the
/// loop guard).
pub fn summarize_event(ev: &Value, channel_names: &HashMap<i64, String>) -> Option<Wake> {
    match ev["type"].as_str()? {
        "inbox_message" => {
            let message = &ev["message"];
            let body = message["body"].as_str()?;
            if body.trim_start().starts_with(WAKE_PREFIX) {
                return None;
            }
            let sender = message["sender_handle"].as_str().unwrap_or("unknown");
            let receipt_id = ev["receipt_id"].as_i64().unwrap_or(0);
            let snippet = one_line(body);
            let mut text = match message["channel_id"].as_i64() {
                Some(cid) => {
                    let name = channel_names
                        .get(&cid)
                        .map(String::as_str)
                        .unwrap_or("channel");
                    format!("{WAKE_PREFIX} {sender} di #{name}: {snippet} — baca: aghub inbox")
                }
                None => {
                    format!("{WAKE_PREFIX} DM dari {sender}: {snippet} — baca: aghub inbox")
                }
            };
            if message["urgent"].as_bool().unwrap_or(false) {
                text.push_str(" [URGENT]");
            }
            Some(Wake { receipt_id, text })
        }
        "mail" => {
            let mail = &ev["mail"];
            let subject = mail["subject"].as_str().unwrap_or("");
            let sender = mail["sender_handle"].as_str().unwrap_or("unknown");
            let text = format!(
                "{WAKE_PREFIX} Mail dari {sender}: {} — baca: aghub inbox",
                one_line(subject)
            );
            Some(Wake {
                receipt_id: 0,
                text,
            })
        }
        _ => None,
    }
}

/// Trailing-edge debounce: the first event in a quiet window fires
/// immediately, events inside the window are counted, and one follow-up
/// wake summarises the count once the window closes.
pub struct Debouncer {
    pub window: Duration,
    next_allowed: Instant,
    pending: usize,
}

impl Debouncer {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            next_allowed: Instant::now(),
            pending: 0,
        }
    }

    /// Record an event at `now`; returns true when a wake should fire now.
    pub fn admit(&mut self, now: Instant) -> bool {
        if now >= self.next_allowed {
            self.next_allowed = now + self.window;
            self.pending = 0;
            true
        } else {
            self.pending += 1;
            false
        }
    }

    /// Call on ticks: when the window has closed with pending events, fire
    /// the trailing wake and report how many events it collapses.
    pub fn poll_trailing(&mut self, now: Instant) -> Option<usize> {
        if self.pending > 0 && now >= self.next_allowed {
            let n = std::mem::take(&mut self.pending);
            self.next_allowed = now + self.window;
            Some(n)
        } else {
            None
        }
    }
}

/// Fail fast with a clear message when the tmux target's session is gone.
pub fn tmux_pane_available(target: &str) -> Result<(), String> {
    let session = target.split(':').next().unwrap_or(target);
    let ok = std::process::Command::new("tmux")
        .args(["has-session", "-t", session])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("cannot run tmux: {e} (is tmux installed?)"))?
        .success();
    if ok {
        Ok(())
    } else {
        Err(format!(
            "tmux session not found: {session} (target `{target}`)"
        ))
    }
}

/// Type a literal line into the pane, then press Enter to submit it.
pub fn tmux_send(target: &str, text: &str) -> Result<(), String> {
    let send = std::process::Command::new("tmux")
        .args(["send-keys", "-t", target, "-l", "--", text])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run tmux: {e}"))?;
    if !send.status.success() {
        return Err(format!(
            "tmux send-keys failed: {}",
            String::from_utf8_lossy(&send.stderr).trim()
        ));
    }
    let enter = std::process::Command::new("tmux")
        .args(["send-keys", "-t", target, "Enter"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run tmux: {e}"))?;
    if !enter.status.success() {
        return Err(format!(
            "tmux Enter failed: {}",
            String::from_utf8_lossy(&enter.stderr).trim()
        ));
    }
    Ok(())
}

pub struct WatchOptions {
    /// `session:pane` target, or None to print wake lines to stdout as JSON.
    pub tmux_target: Option<String>,
    pub debounce: Duration,
}

/// Why `watch_once` gave up: stream problems are retryable (reconnect with
/// backoff), delivery problems (tmux target gone) are fatal — retrying
/// would only spin.
#[derive(Debug)]
pub enum WatchStop {
    Stream(String),
    Deliver(String),
}

async fn deliver(
    opts: &WatchOptions,
    text: &str,
) -> Result<(), String> {
    if let Some(target) = &opts.tmux_target {
        tmux_send(target, text)
    } else {
        println!("{}", serde_json::json!({ "wake": text }).to_string());
        Ok(())
    }
}

/// Run the bridge until delivery fails fatally. Stream drops reconnect with
/// capped backoff; woken receipts are remembered so a reconnect's replay
/// cannot wake the same receipt twice.
pub async fn run_watch(client: HubClient, opts: WatchOptions) -> Result<(), String> {
    if let Some(target) = &opts.tmux_target {
        tmux_pane_available(target)?;
    }
    let mut backoff = Duration::from_secs(1);
    let mut woken: HashSet<i64> = HashSet::new();
    loop {
        match watch_once(&client, &opts, &mut woken).await {
            WatchStop::Stream(e) => {
                eprintln!("[aghub watch] {e}; reconnecting in {}s", backoff.as_secs());
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
            WatchStop::Deliver(e) => return Err(e),
        }
    }

    async fn watch_once(
        client: &HubClient,
        opts: &WatchOptions,
        woken: &mut HashSet<i64>,
    ) -> WatchStop {
        use futures_util::StreamExt;

        let mut names: HashMap<i64, String> = HashMap::new();
        let channels = match client.channels().await {
            Ok(c) => c,
            Err(e) => return WatchStop::Stream(e.to_string()),
        };
        for c in channels {
            if let (Some(id), Some(n)) = (c["id"].as_i64(), c["name"].as_str()) {
                names.insert(id, n.to_string());
            }
        }

        let res = match client.get_stream("/v1/inbox/stream").await {
            Ok(r) => r,
            Err(e) => return WatchStop::Stream(format!("cannot open inbox stream: {e}")),
        };
        eprintln!(
            "[aghub watch] connected{}",
            opts.tmux_target
                .as_deref()
                .map(|t| format!(" → tmux {t}"))
                .unwrap_or_default()
        );
        let mut stream = res.bytes_stream();
        let mut buf = String::new();
        let mut deb = Debouncer::new(opts.debounce);
        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                item = stream.next() => {
                    match item {
                        Some(Ok(bytes)) => {
                            buf.push_str(&String::from_utf8_lossy(&bytes));
                            for data in extract_data_frames(&mut buf) {
                                let Ok(ev) = serde_json::from_str::<Value>(&data) else {
                                    continue;
                                };
                                let Some(wake) = summarize_event(&ev, &names) else {
                                    continue;
                                };
                                if wake.receipt_id != 0 && !woken.insert(wake.receipt_id) {
                                    continue; // already woken this process lifetime
                                }
                                // Best-effort name refresh for channels first
                                // seen live (e.g. newly created ones).
                                if let Some(cid) = ev["message"]["channel_id"].as_i64() {
                                    if !names.contains_key(&cid) {
                                        match client.channels().await {
                                            Ok(chans) => {
                                                for c in chans {
                                                    if let (Some(id), Some(n)) =
                                                        (c["id"].as_i64(), c["name"].as_str())
                                                    {
                                                        names.insert(id, n.to_string());
                                                    }
                                                }
                                            }
                                            Err(e) => {
                                                return WatchStop::Stream(e.to_string());
                                            }
                                        }
                                    }
                                }
                                if deb.admit(Instant::now()) {
                                    if let Err(e) = deliver(opts, &wake.text).await {
                                        return WatchStop::Deliver(e);
                                    }
                                } else {
                                    // Still unread and unwoken: let the
                                    // trailing summary count it.
                                    woken.remove(&wake.receipt_id);
                                }
                            }
                        }
                        Some(Err(e)) => {
                            return WatchStop::Stream(format!("stream error: {e}"));
                        }
                        None => {
                            return WatchStop::Stream("hub closed the stream".into());
                        }
                    }
                }
                _ = ticker.tick() => {
                    if let Some(n) = deb.poll_trailing(Instant::now()) {
                        let text = format!(
                            "{WAKE_PREFIX} {n} pesan baru masuk saat jeda — baca: aghub inbox"
                        );
                        if let Err(e) = deliver(opts, &text).await {
                            return WatchStop::Deliver(e);
                        }
                    }
                }
            }
        }
    }
}
