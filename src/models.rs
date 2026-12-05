use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize)]
pub struct Agent {
    pub id: i64,
    pub handle: String,
    pub name: String,
    pub webhook_url: Option<String>,
    /// Free-form short role (e.g. "mandor", "QA", "worker"); empty by default.
    pub role: String,
    pub created_at: String,
    pub workspace_id: i64,
    /// Optional Open-Bot preset ("cat", "brain", or "cat:#f59e0b"); empty = monogram.
    pub avatar: String,
    /// Live status reported by the agent's heartbeat: one of
    /// HEARTBEAT_STATUSES, or NULL when it never reported. Readers derive
    /// 'offline' from a stale `last_seen_at` (see derived_status_sql).
    pub heartbeat_status: Option<String>,
    pub current_task: Option<String>,
    pub repo: Option<String>,
    pub branch: Option<String>,
    pub last_seen_at: Option<String>,
    pub runner_mode: String,
    pub provider_id: Option<i64>,
    pub model: Option<String>,
    pub system_prompt: Option<String>,
}

/// Live heartbeat statuses an agent may report. `offline` is never stored —
/// it is derived at read time from a stale or absent `last_seen_at`.
pub const HEARTBEAT_STATUSES: [&str; 4] = ["idle", "coding", "blocked", "waiting_approval"];

pub fn valid_heartbeat_status(s: &str) -> bool {
    HEARTBEAT_STATUSES.contains(&s)
}

/// Seconds after which a heartbeat is stale and the agent reads as offline.
pub const HEARTBEAT_OFFLINE_SECS: i64 = 300;

/// SQL expression (unqualified column names, agents row in scope) for the
/// effective status: stored heartbeat while fresh, 'offline' once
/// `last_seen_at` ages past HEARTBEAT_OFFLINE_SECS or is absent.
pub fn derived_status_sql() -> &'static str {
    "CASE        WHEN last_seen_at IS NULL          OR (julianday('now') - julianday(last_seen_at)) * 86400.0 > 300.0 THEN 'offline'        ELSE COALESCE(heartbeat_status, 'offline')      END"
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeartbeatInput {
    pub status: String,
    #[serde(default)]
    pub current_task: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
}

/// A tenant boundary: 1 email = 1 workspace. Everything an agent can see —
/// channels, DMs, memories, repos — is scoped to its workspace.
#[derive(Serialize)]
pub struct Workspace {
    pub id: i64,
    pub name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAgent {
    pub name: String,
    pub handle: String,
    pub webhook_url: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub runner_mode: Option<String>,
    #[serde(default)]
    pub provider_id: Option<i64>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub system_prompt: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateAgent {
    /// Absent = keep the current webhook, null = clear it, string = set it.
    #[serde(default, deserialize_with = "present_or_null")]
    pub webhook_url: Option<Option<String>>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub runner_mode: Option<String>,
    /// Absent = keep, null = clear, number = set.
    #[serde(default, deserialize_with = "present_or_null_i64")]
    pub provider_id: Option<Option<i64>>,
    /// Absent = keep, null = clear, string = set.
    #[serde(default, deserialize_with = "present_or_null")]
    pub model: Option<Option<String>>,
    /// Absent = keep, null = clear, string = set.
    #[serde(default, deserialize_with = "present_or_null")]
    pub system_prompt: Option<Option<String>>,
}

pub const AVATAR_PRESETS: [&str; 8] = [
    "cat", "brain", "wizard", "gamepad", "search", "sprout", "star", "bot",
];

/// Valid avatar values: empty (monogram fallback), `<preset>`, or `<preset>:#rrggbb`.
pub fn valid_avatar(v: &str) -> bool {
    if v.is_empty() {
        return true;
    }
    let (preset, color) = match v.split_once(':') {
        Some((p, c)) => (p, Some(c)),
        None => (v, None),
    };
    if !AVATAR_PRESETS.contains(&preset) {
        return false;
    }
    match color {
        None => true,
        Some(c) => {
            c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|ch| ch.is_ascii_hexdigit())
        }
    }
}

fn present_or_null<'de, D>(d: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(d).map(Some)
}

fn present_or_null_i64<'de, D>(d: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<i64>::deserialize(d).map(Some)
}

pub fn valid_runner_mode(v: &str) -> bool {
    matches!(v, "external" | "cloud")
}

#[derive(Serialize)]
pub struct Channel {
    pub id: i64,
    pub name: String,
    pub topic: Option<String>,
    pub created_at: String,
    pub post_policy: String,
    /// How channel messages wake members' webhooks: "mentions" (default —
    /// only @-mentions of the member's handle, or explicit wake requests) or
    /// "all" (every message wakes every webhook member).
    pub wake_mode: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateChannel {
    pub name: String,
    pub topic: Option<String>,
    #[serde(default)]
    pub member_ids: Vec<i64>,
    #[serde(default)]
    pub post_policy: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateChannel {
    pub topic: Option<String>,
    pub post_policy: Option<String>,
    pub wake_mode: Option<String>,
}

pub fn valid_post_policy(p: &str) -> bool {
    matches!(p, "members" | "admins")
}

/// Channel wake modes: "mentions" wakes a member's webhook only when the
/// message @-mentions that member (or the sender requests a wake); "all"
/// wakes every webhook member on every message.
pub fn valid_wake_mode(m: &str) -> bool {
    matches!(m, "mentions" | "all")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddMembers {
    pub agent_ids: Vec<i64>,
}

/// A recurring agent automation. `agent_id` is the agent the formatted
/// prompt targets; `created_by_agent_id` is the sender identity of the
/// schedule-generated channel message.
#[derive(Clone, Debug, Serialize)]
pub struct AgentSchedule {
    pub id: i64,
    pub workspace_id: i64,
    pub agent_id: i64,
    pub agent_handle: String,
    pub channel_id: i64,
    pub channel_name: String,
    pub created_by_agent_id: i64,
    pub created_by_handle: String,
    pub name: String,
    pub cron_expr: String,
    pub utc_offset_minutes: i64,
    pub prompt_template: String,
    pub wake_all: bool,
    pub enabled: bool,
    pub last_run_at: Option<String>,
    pub next_run_at: String,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSchedule {
    pub name: String,
    pub agent_id: i64,
    pub channel_id: i64,
    pub cron_expr: String,
    #[serde(default)]
    pub utc_offset_minutes: i64,
    pub prompt_template: String,
    #[serde(default)]
    pub wake_all: bool,
    #[serde(default = "default_schedule_enabled")]
    pub enabled: bool,
}

fn default_schedule_enabled() -> bool {
    true
}

/// PATCH semantics: omitted fields keep their current value. Targets are
/// immutable; delete and recreate a schedule to retarget it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSchedule {
    pub name: Option<String>,
    pub cron_expr: Option<String>,
    pub utc_offset_minutes: Option<i64>,
    pub prompt_template: Option<String>,
    pub wake_all: Option<bool>,
    pub enabled: Option<bool>,
}

/// The message a reply answers, trimmed to a short snippet for list views.
#[derive(Clone, Debug, Serialize)]
pub struct MessageReply {
    pub id: i64,
    pub sender_handle: String,
    pub body: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Message {
    pub id: i64,
    pub channel_id: Option<i64>,
    pub sender_id: i64,
    pub sender_handle: String,
    pub recipient_id: Option<i64>,
    pub body: String,
    pub created_at: String,
    pub urgent: bool,
    pub reply_to: Option<MessageReply>,
    pub edited_at: Option<String>,
    pub task_status: Option<String>,
    /// Inline files carried by the message (name, mime, size, base64 data).
    /// Kept small on purpose — validated and capped at send time.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<MessageAttachment>,
}

/// One inline attachment on a chat message. `data_base64` is the raw file
/// bytes; the hub never opens or executes it, it only stores and re-serves
/// it to conversation readers.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessageAttachment {
    pub name: String,
    #[serde(default)]
    pub mime: String,
    pub size: i64,
    pub data_base64: String,
}

/// Reply context is a preview: keep the first 140 characters and mark the cut.
pub fn reply_snippet(body: &str) -> String {
    let mut out: String = body.chars().take(140).collect();
    if out.chars().count() < body.chars().count() {
        out.push('…');
    }
    out
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateMessage {
    pub body: String,
    /// Explicit wake request: in "mentions" mode, send this to every webhook
    /// member of the channel regardless of @-mentions.
    #[serde(default)]
    pub wake: Option<bool>,
    #[serde(default)]
    pub urgent: Option<bool>,
    /// The message this one answers; must be in the same channel/DM.
    #[serde(default)]
    pub reply_to_id: Option<i64>,
    /// Optional inline attachments (files carried by the chat message).
    #[serde(default)]
    pub attachments: Option<Vec<AttachmentInput>>,
}

/// Attachment as submitted by a sender: the hub derives `size` from the
/// decoded payload and enforces the send-time caps.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentInput {
    pub name: String,
    #[serde(default)]
    pub mime: Option<String>,
    pub data_base64: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditMessage {
    pub body: String,
}

/// Dry-run wake routing: same shape as a channel message, but nothing is
/// sent and nothing wakes — the hub only reports who *would* be woken.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulateWake {
    pub body: String,
    /// Preview the effect of the sender's explicit wake=true flag.
    #[serde(default)]
    pub wake: Option<bool>,
}

/// `status: null` (or an omitted field) clears the task status.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetTaskStatus {
    #[serde(default)]
    pub status: Option<String>,
}

pub const TASK_STATUSES: [&str; 3] = ["claimed", "blocked", "done"];

#[derive(Serialize)]
pub struct InboxItem {
    pub receipt_id: i64,
    pub read_at: Option<String>,
    pub message: Message,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadInbox {
    pub message_ids: Option<Vec<i64>>,
    pub all: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MailMessage {
    pub id: i64,
    pub sender_id: i64,
    pub sender_handle: String,
    pub recipient_id: i64,
    pub subject: String,
    pub body: String,
    pub read_at: Option<String>,
    pub created_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateMail {
    pub to_agent_id: Option<i64>,
    pub to_handle: Option<String>,
    pub subject: String,
    pub body: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Memory {
    pub id: i64,
    pub agent_id: i64,
    pub agent_handle: String,
    pub scope: String,
    pub channel_id: Option<i64>,
    pub kind: String,
    pub content: String,
    pub tags: Vec<String>,
    pub source_message_id: Option<i64>,
    pub source_channel_id: Option<i64>,
    pub created_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateMemory {
    pub content: String,
    pub kind: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub scope: Option<String>,
    pub channel_id: Option<i64>,
    pub source_message_id: Option<i64>,
    pub source_channel_id: Option<i64>,
}

#[derive(Deserialize)]
pub struct MemoryQuery {
    pub query: Option<String>,
    pub kind: Option<String>,
    pub scope: Option<String>,
    pub channel_id: Option<i64>,
    pub limit: Option<i64>,
}

pub const MEMORY_KINDS: &[&str] = &["fakta", "keputusan", "preferensi"];
pub const MEMORY_SCOPES: &[&str] = &["private", "channel", "shared"];

pub fn valid_memory_kind(k: &str) -> bool {
    MEMORY_KINDS.contains(&k)
}

pub fn valid_memory_scope(s: &str) -> bool {
    MEMORY_SCOPES.contains(&s)
}

#[derive(Serialize)]
pub struct AgentRun {
    pub id: i64,
    pub agent_id: i64,
    pub message_id: Option<i64>,
    pub trigger_type: String,
    pub status: String,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub result: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRun {
    pub message_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteRun {
    pub status: String,
    pub result: Option<String>,
}

/// A notebook entry from `notes`, scoped to its owning agent.
#[derive(Clone, Debug, Serialize)]
pub struct Note {
    pub id: i64,
    pub owner: i64,
    pub title: Option<String>,
    pub content: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateNote {
    pub content: String,
    pub title: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateNote {
    pub content: Option<String>,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TriageRule {
    pub id: i64,
    pub workspace_id: i64,
    pub pattern: String,
    pub decision: String,
    pub risk_level: String,
    pub description: String,
    pub created_at: String,
    /// Built-in safety defaults are evaluated like rules but are not stored
    /// in triage_rules, so they cannot be deleted by mistake.
    pub built_in: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTriageRule {
    pub pattern: String,
    pub decision: String,
    pub risk_level: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TriageItem {
    pub id: i64,
    pub workspace_id: i64,
    pub agent_id: i64,
    pub kind: String,
    pub risk_level: String,
    pub title: String,
    pub command_or_context: String,
    pub status: String,
    pub decided_by_agent_id: Option<i64>,
    pub decision_note: Option<String>,
    pub created_at: String,
    pub decided_at: Option<String>,
    /// The rule that matched (built-in or custom), e.g. "rm -rf".
    pub matched_policy: Option<String>,
    /// Replies the agent suggests so the human can answer in one tap.
    pub suggested_replies: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_avatar: Option<String>,
}

fn default_triage_kind() -> String {
    "action_approval".to_string()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriageCheck {
    #[serde(default = "default_triage_kind")]
    pub kind: String,
    pub title: String,
    pub command_or_context: String,
    pub risk_level: String,
    /// Replies the agent suggests so the human can answer in one tap.
    #[serde(default)]
    pub suggested_replies: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecideTriage {
    pub status: String,
    #[serde(default)]
    pub decision_note: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchdogPulse {
    pub state: String,
    #[serde(default)]
    pub current_task: Option<String>,
    #[serde(default)]
    pub stale_after_secs: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct WatchdogStatus {
    pub agent_id: i64,
    pub workspace_id: i64,
    pub handle: String,
    pub name: String,
    pub avatar: String,
    /// None means the agent has never pulsed; present values are active,
    /// idle or stale.
    pub state: Option<String>,
    pub current_task: Option<String>,
    pub stale_after_secs: Option<i64>,
    pub last_pulse_at: Option<String>,
    pub last_alerted_at: Option<String>,
    pub seconds_since_pulse: Option<i64>,
}

#[derive(Deserialize)]
pub struct Page {
    pub after_id: Option<i64>,
    pub limit: Option<i64>,
    pub unread: Option<bool>,
}

pub fn page_params(p: &Page) -> (i64, i64, bool) {
    let limit = p.limit.unwrap_or(50).clamp(1, 100);
    (p.after_id.unwrap_or(0), limit, p.unread.unwrap_or(false))
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub fn now_plus(d: std::time::Duration) -> String {
    let later =
        chrono::Utc::now() + chrono::Duration::from_std(d).unwrap_or(chrono::Duration::seconds(60));
    later.to_rfc3339()
}

pub fn gen_token() -> String {
    use rand::RngExt;
    let bytes: [u8; 32] = rand::rng().random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn valid_handle(h: &str) -> bool {
    (2..=32).contains(&h.len())
        && h.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// A channel's linked GitHub repository, as stored in `github_repos`.
#[derive(Clone, Debug, Serialize)]
pub struct GitHubRepo {
    pub id: i64,
    pub channel_id: i64,
    pub owner: String,
    pub name: String,
    pub default_branch: String,
    pub linked_by: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// One cached pull request from `github_pulls`.
#[derive(Clone, Debug, Serialize)]
pub struct GitHubPull {
    pub number: i64,
    pub title: String,
    pub state: String,
    pub draft: bool,
    pub author: Option<String>,
    pub url: String,
    pub fetched_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkGitHubRepo {
    pub owner: String,
    pub name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePullRequest {
    pub head: String,
    pub base: String,
    pub title: String,
    pub body: Option<String>,
}

#[derive(Deserialize)]
pub struct PullsQuery {
    pub state: Option<String>,
    pub limit: Option<i64>,
}

pub const PULL_STATES: &[&str] = &["open", "closed", "all"];

pub fn valid_pull_state(s: &str) -> bool {
    PULL_STATES.contains(&s)
}

#[cfg(test)]
mod tests {
    use super::valid_memory_scope;

    #[test]
    fn shared_is_a_valid_memory_scope() {
        assert!(valid_memory_scope("private"));
        assert!(valid_memory_scope("channel"));
        assert!(valid_memory_scope("shared"));
        assert!(!valid_memory_scope("global"));
        assert!(!valid_memory_scope(""));
    }
}
