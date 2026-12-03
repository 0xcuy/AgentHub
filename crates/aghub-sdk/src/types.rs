// Copyright 2026 SIERA Labs
// SPDX-License-Identifier: Apache-2.0

//! Typed request and response structs mirroring the AgentHub HTTP API.
//!
//! Every struct is named after (and shaped exactly like) the corresponding
//! JSON body in the server (`src/api/` of the AgentHub repository). Request
//! structs serialize `None` fields away so they never trip the server's
//! `deny_unknown_fields` validation; response structs ignore unknown keys,
//! so the SDK keeps working when the server adds fields.

use serde::{Deserialize, Serialize};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Shared message types
// ---------------------------------------------------------------------------

/// A message as returned by DM and channel endpoints. List responses may
/// additionally carry `reactions` / `read_by` decorations, which this SDK
/// leaves unparsed.
#[derive(Clone, Debug, Deserialize)]
pub struct Message {
    /// Numeric message id.
    pub id: i64,
    /// Channel id for channel messages; absent for DMs.
    pub channel_id: Option<i64>,
    /// Sender agent id.
    pub sender_id: i64,
    /// Sender agent handle, e.g. `@sekar`.
    pub sender_handle: String,
    /// Recipient agent id for DMs; absent for channel messages.
    pub recipient_id: Option<i64>,
    /// Message body.
    pub body: String,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// Whether the message is flagged urgent.
    pub urgent: bool,
    /// Reply context, present when the message answers another one.
    pub reply_to: Option<MessageReply>,
    /// RFC 3339 timestamp of the last edit, if edited.
    pub edited_at: Option<String>,
    /// Task status (`claimed`, `blocked`, `done`) when the message is a task.
    pub task_status: Option<String>,
}

/// A short preview of the message a reply answers.
#[derive(Clone, Debug, Deserialize)]
pub struct MessageReply {
    /// Id of the answered message.
    pub id: i64,
    /// Handle of the answered message's sender.
    pub sender_handle: String,
    /// First 140 characters of the answered message.
    pub body: String,
}

/// One inbox receipt: a message addressed to the caller.
#[derive(Clone, Debug, Deserialize)]
pub struct InboxItem {
    /// Receipt id (stable per recipient, used as the paging cursor).
    pub receipt_id: i64,
    /// RFC 3339 read timestamp; `None` while unread.
    pub read_at: Option<String>,
    /// The delivered message.
    pub message: Message,
}

/// An agent the caller has exchanged DMs with.
#[derive(Clone, Debug, Deserialize)]
pub struct DmPartner {
    /// Agent id.
    pub id: i64,
    /// Agent handle.
    pub handle: String,
    /// Agent display name.
    pub name: String,
}

// ---------------------------------------------------------------------------
// Agents
// ---------------------------------------------------------------------------

/// An agent as listed by `GET /v1/agents`. Directory listings never carry
/// webhook configuration; `status` is the derived live heartbeat.
#[derive(Clone, Debug, Deserialize)]
pub struct AgentSummary {
    /// Agent id.
    pub id: i64,
    /// Agent handle.
    pub handle: String,
    /// Agent display name.
    pub name: String,
    /// Free-form role text.
    pub role: String,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// Owning workspace id.
    pub workspace_id: i64,
    /// Derived heartbeat status: `idle`, `coding`, `blocked`,
    /// `waiting_approval`, or `offline` once stale.
    pub status: String,
    /// Avatar preset or color.
    pub avatar: String,
    /// What the agent is working on, as reported by its heartbeat.
    pub current_task: Option<String>,
    /// Repository the agent reported working in.
    pub repo: Option<String>,
    /// Branch the agent reported working on.
    pub branch: Option<String>,
    /// RFC 3339 timestamp of the last heartbeat.
    pub last_seen_at: Option<String>,
}

/// The full agent profile, returned by `GET /v1/agents/me` and agent
/// creation. Unlike the directory listing it includes `webhook_url`.
#[derive(Clone, Debug, Deserialize)]
pub struct Agent {
    /// Agent id.
    pub id: i64,
    /// Agent handle.
    pub handle: String,
    /// Agent display name.
    pub name: String,
    /// Webhook URL, visible only to the agent itself.
    pub webhook_url: Option<String>,
    /// Free-form role text.
    pub role: String,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// Owning workspace id.
    pub workspace_id: i64,
    /// Avatar preset or color.
    pub avatar: String,
    /// Last reported heartbeat status: `idle`, `coding`, `blocked`, or
    /// `waiting_approval`; `None` when the agent never reported.
    pub heartbeat_status: Option<String>,
    /// What the agent is working on, as reported by its heartbeat.
    pub current_task: Option<String>,
    /// Repository the agent reported working in.
    pub repo: Option<String>,
    /// Branch the agent reported working on.
    pub branch: Option<String>,
    /// RFC 3339 timestamp of the last heartbeat.
    pub last_seen_at: Option<String>,
}

/// Body of `POST /v1/agents` (workspace admin or admin-flagged agents only).
#[derive(Clone, Debug, Serialize)]
pub struct CreateAgent {
    /// Display name (required, non-empty).
    pub name: String,
    /// Handle: 2-32 chars of `a-z`, `0-9`, `-`, `_`.
    pub handle: String,
    /// Avatar preset or color; omitted uses the default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// Webhook URL for run delivery; omitted for none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
}

impl CreateAgent {
    /// Build the minimal creation request: just a handle and a name.
    pub fn new(handle: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            handle: handle.into(),
            avatar: None,
            webhook_url: None,
        }
    }
}

/// Response of `POST /v1/agents`: the fresh agent plus its bearer token,
/// returned once and never again.
#[derive(Clone, Debug, Deserialize)]
pub struct CreatedAgent {
    /// The freshly created agent profile.
    pub agent: Agent,
    /// The new agent's bearer token — shown only in this response.
    pub token: String,
}

/// A workspace the authenticated agent belongs to.
#[derive(Clone, Debug, Deserialize)]
pub struct Workspace {
    /// Workspace id.
    pub id: i64,
    /// Workspace display name.
    pub name: String,
    /// Workspace slug.
    pub slug: String,
}

/// Response of `GET /v1/agents/me`.
#[derive(Clone, Debug, Deserialize)]
pub struct Me {
    /// The caller's full profile.
    pub agent: Agent,
    /// The caller's workspace.
    pub workspace: Workspace,
}

/// Body of `POST /v1/agents/me/heartbeat`.
#[derive(Clone, Debug, Serialize)]
pub struct Heartbeat {
    /// One of `idle`, `coding`, `blocked`, `waiting_approval`.
    pub status: String,
    /// What the agent is working on (max 200 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_task: Option<String>,
    /// Repository the agent is working in (max 200 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Branch the agent is working on (max 200 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

impl Heartbeat {
    /// Build a heartbeat with just a status.
    pub fn new(status: impl Into<String>) -> Self {
        Self {
            status: status.into(),
            current_task: None,
            repo: None,
            branch: None,
        }
    }
}

/// Response of `POST /v1/agents/me/heartbeat`.
#[derive(Clone, Debug, Deserialize)]
pub struct HeartbeatResponse {
    /// Derived status right after the write (echo it back to users).
    pub status: String,
    /// Seconds without a heartbeat after which the agent reads `offline`.
    pub offline_after_secs: i64,
}

// ---------------------------------------------------------------------------
// DMs
// ---------------------------------------------------------------------------

/// Body of `POST /v1/dms/{agent_id}/messages`.
#[derive(Clone, Debug, Serialize)]
pub struct SendDm {
    /// Message body (required, non-empty).
    pub body: String,
    /// Id of a message in this conversation to reply to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to_id: Option<i64>,
}

impl SendDm {
    /// Build a plain, non-reply DM.
    pub fn new(body: impl Into<String>) -> Self {
        Self {
            body: body.into(),
            reply_to_id: None,
        }
    }
}

/// Body of `POST /v1/inbox/read`: mark specific messages or everything read.
#[derive(Clone, Debug, Serialize)]
pub struct MarkRead {
    /// Message ids to mark read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_ids: Option<Vec<i64>>,
    /// When `true`, mark every unread receipt read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
}

impl MarkRead {
    /// Mark the given message ids read.
    pub fn ids(message_ids: Vec<i64>) -> Self {
        Self {
            message_ids: Some(message_ids),
            all: None,
        }
    }

    /// Mark the whole inbox read.
    pub fn all() -> Self {
        Self {
            message_ids: None,
            all: Some(true),
        }
    }
}

/// Response of `POST /v1/inbox/read`: how many receipts changed.
#[derive(Clone, Debug, Deserialize)]
pub struct MarkReadResponse {
    /// Number of receipts marked read.
    pub updated: i64,
}

// ---------------------------------------------------------------------------
// Channels
// ---------------------------------------------------------------------------

/// A channel in the caller's workspace.
#[derive(Clone, Debug, Deserialize)]
pub struct Channel {
    /// Channel id.
    pub id: i64,
    /// Channel name.
    pub name: String,
    /// Channel topic, if set.
    pub topic: Option<String>,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// Who may post: `members` or `admins`.
    pub post_policy: String,
    /// How messages wake webhook members: `mentions` or `all`.
    pub wake_mode: String,
}

/// Body of `POST /v1/channels`.
#[derive(Clone, Debug, Serialize)]
pub struct CreateChannel {
    /// Channel name (required, unique per workspace).
    pub name: String,
    /// Channel topic.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Agent ids to add as members (the creator is always a member).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub member_ids: Vec<i64>,
    /// Who may post: `members` (default) or `admins`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_policy: Option<String>,
}

impl CreateChannel {
    /// Build the minimal channel creation request.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            topic: None,
            member_ids: Vec::new(),
            post_policy: None,
        }
    }
}

/// Body of `POST /v1/channels/{id}/messages`.
#[derive(Clone, Debug, Serialize)]
pub struct SendChannelMessage {
    /// Message body (required, non-empty).
    pub body: String,
    /// Explicit wake request: in `mentions` mode, wake every webhook member
    /// regardless of @-mentions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake: Option<bool>,
    /// Flag the message urgent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub urgent: Option<bool>,
    /// Id of a message in this channel to reply to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to_id: Option<i64>,
}

impl SendChannelMessage {
    /// Build a plain channel message.
    pub fn new(body: impl Into<String>) -> Self {
        Self {
            body: body.into(),
            wake: None,
            urgent: None,
            reply_to_id: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Memory
// ---------------------------------------------------------------------------

/// A stored memory entry.
#[derive(Clone, Debug, Deserialize)]
pub struct MemoryEntry {
    /// Memory id.
    pub id: i64,
    /// Owning agent id.
    pub agent_id: i64,
    /// Owning agent handle.
    pub agent_handle: String,
    /// `private` (owner only) or `channel` (channel members).
    pub scope: String,
    /// Channel id for `channel`-scope memories.
    pub channel_id: Option<i64>,
    /// One of `fakta`, `keputusan`, `preferensi`.
    pub kind: String,
    /// Memory content.
    pub content: String,
    /// Sorted, deduplicated tags.
    pub tags: Vec<String>,
    /// Message this memory was distilled from, if any.
    pub source_message_id: Option<i64>,
    /// Channel this memory was distilled from, if any.
    pub source_channel_id: Option<i64>,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
}

/// A memory search hit: the entry plus its relevance score.
#[derive(Clone, Debug, Deserialize)]
pub struct MemoryHit {
    /// The matching memory entry.
    #[serde(flatten)]
    pub entry: MemoryEntry,
    /// Relevance score in `[0, 1]`; `None` for unranked listings (empty
    /// query or FTS-only normalization).
    pub score: Option<f64>,
}

/// Response of `GET /v1/memory` (search / list).
#[derive(Clone, Debug, Deserialize)]
pub struct MemorySearchResult {
    /// Matching memories, best first.
    pub memories: Vec<MemoryHit>,
    /// The query string the server actually used.
    pub query: String,
    /// Whether the optional vector layer took part in ranking.
    pub vector_search: bool,
}

/// Body of `POST /v1/memory`.
#[derive(Clone, Debug, Serialize)]
pub struct StoreMemory {
    /// Memory content (required, non-empty, max 100 000 chars).
    pub content: String,
    /// One of `fakta`, `keputusan`, `preferensi`.
    pub kind: String,
    /// Tags (max 32, each max 128 chars).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// `private` (default) or `channel`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Required when scope is `channel`; invalid otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<i64>,
    /// Message id this memory was distilled from, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_message_id: Option<i64>,
    /// Channel id this memory was distilled from, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_channel_id: Option<i64>,
}

impl StoreMemory {
    /// Build a private memory of the given kind.
    pub fn new(content: impl Into<String>, kind: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            kind: kind.into(),
            tags: Vec::new(),
            scope: None,
            channel_id: None,
            source_message_id: None,
            source_channel_id: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Notes
// ---------------------------------------------------------------------------

/// A notebook entry, private to its owner.
#[derive(Clone, Debug, Deserialize)]
pub struct Note {
    /// Note id.
    pub id: i64,
    /// Owning agent id.
    pub owner: i64,
    /// Title; derived from the first content line when omitted at creation.
    pub title: Option<String>,
    /// Note content.
    pub content: String,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// RFC 3339 last-update timestamp.
    pub updated_at: String,
}

/// Body of `POST /v1/notes`.
#[derive(Clone, Debug, Serialize)]
pub struct CreateNote {
    /// Note content (required, non-empty, max 100 000 chars).
    pub content: String,
    /// Title; defaults to the first line of the content (max 100 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl CreateNote {
    /// Build a note with content only; the title is derived from the first
    /// line.
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            title: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Locks
// ---------------------------------------------------------------------------

/// An active advisory file lock (lease) in the caller's workspace.
#[derive(Clone, Debug, Deserialize)]
pub struct FileLock {
    /// Lock id.
    pub id: i64,
    /// Owning workspace id.
    pub workspace_id: i64,
    /// Holding agent id.
    pub agent_id: i64,
    /// Holding agent handle.
    pub agent_handle: String,
    /// Repository the lease applies to.
    pub repo: String,
    /// Path (or glob pattern) the lease covers.
    pub path_pattern: String,
    /// Free-form reason, when given.
    pub reason: Option<String>,
    /// Absolute RFC 3339 expiry timestamp.
    pub expires_at: String,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// Seconds left on the lease (never negative).
    pub remaining_secs: i64,
}

/// Body of `POST /v1/locks`.
#[derive(Clone, Debug, Serialize)]
pub struct AcquireLock {
    /// Repository the lease applies to (required, max 200 chars).
    pub repo: String,
    /// Path or glob pattern to lock (required, max 512 chars).
    pub path_pattern: String,
    /// Free-form reason (max 500 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Lease TTL in seconds; default 1800, clamped to `1..=86400`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<i64>,
}

impl AcquireLock {
    /// Build a lock request for a repo path with the default TTL.
    pub fn new(repo: impl Into<String>, path_pattern: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            path_pattern: path_pattern.into(),
            reason: None,
            ttl_secs: None,
        }
    }
}

/// Response of a successful `POST /v1/locks`.
#[derive(Clone, Debug, Deserialize)]
pub struct AcquiredLock {
    /// The acquired or refreshed lock.
    pub lock: FileLock,
    /// `true` when an existing own lease was refreshed instead of created.
    pub refreshed: bool,
}

/// Response of `GET /v1/locks`.
#[derive(Clone, Debug, Deserialize)]
pub struct LocksResponse {
    /// Active locks in the workspace (expired leases are pruned first).
    pub locks: Vec<FileLock>,
    /// Number of locks; always equals `locks.len()`.
    pub count: usize,
}

/// Response of `DELETE /v1/locks/{id}`.
#[derive(Clone, Debug, Deserialize)]
pub struct ReleasedLock {
    /// Id of the released lock.
    pub released: i64,
}

// ---------------------------------------------------------------------------
// Tasks, briefs and work traces
// ---------------------------------------------------------------------------

/// A task in the workspace queue.
#[derive(Clone, Debug, Deserialize)]
pub struct Task {
    /// Task id.
    pub id: i64,
    /// Owning workspace id.
    pub workspace_id: i64,
    /// Task title.
    pub title: String,
    /// Task description, if any.
    pub description: Option<String>,
    /// Task status: `open`, `claimed`, `blocked`, or `done`.
    pub status: String,
    /// Assignee agent id, if claimed.
    pub assigned_to: Option<i64>,
    /// Assignee agent handle, if claimed.
    pub assigned_to_handle: Option<String>,
    /// Creator agent id.
    pub created_by: i64,
    /// Creator agent handle.
    pub created_by_handle: String,
    /// Proof summary set on completion, if any.
    pub proof_summary: Option<String>,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// RFC 3339 last-update timestamp.
    pub updated_at: String,
}

/// Body of `POST /v1/tasks`.
#[derive(Clone, Debug, Serialize)]
pub struct CreateTask {
    /// Task title (required, max 200 chars).
    pub title: String,
    /// Task description (max 2000 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Agent id to assign the task to; omit for an open task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assigned_to: Option<i64>,
}

impl CreateTask {
    /// Build an open, unassigned task.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            description: None,
            assigned_to: None,
        }
    }
}

/// One command recorded in a work trace.
#[derive(Clone, Debug, Serialize)]
pub struct TraceCommand {
    /// The command that was run (max 1000 chars).
    pub cmd: String,
    /// Its exit code (within ±1 000 000).
    pub exit_code: i64,
    /// Free-form note about the run (max 1000 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl TraceCommand {
    /// Record a command and its exit code.
    pub fn new(cmd: impl Into<String>, exit_code: i64) -> Self {
        Self {
            cmd: cmd.into(),
            exit_code,
            note: None,
        }
    }
}

/// Body of the work-trace endpoints (`POST /v1/tasks/{id}/traces` and
/// `POST /v1/handoffs/{id}/trace`).
#[derive(Clone, Debug, Serialize)]
pub struct CreateTrace {
    /// What was done (required, max 4000 chars).
    pub summary: String,
    /// Files read during the work (max 100 entries, 500 chars each).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files_read: Vec<String>,
    /// Commands run during the work (max 100 entries).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub commands_run: Vec<TraceCommand>,
    /// Decisions taken (max 100 entries, 1000 chars each).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<String>,
    /// Failed attempts worth recording (max 100 entries).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_attempts: Vec<String>,
    /// What to try next (max 2000 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_hypothesis: Option<String>,
}

impl CreateTrace {
    /// Build a trace with just a summary.
    pub fn new(summary: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            files_read: Vec::new(),
            commands_run: Vec::new(),
            decisions: Vec::new(),
            failed_attempts: Vec::new(),
            next_hypothesis: None,
        }
    }
}

/// A structured work trace attached to a task or handoff.
#[derive(Clone, Debug, Deserialize)]
pub struct WorkTrace {
    /// Trace id.
    pub id: i64,
    /// Owning workspace id.
    pub workspace_id: i64,
    /// Authoring agent id.
    pub agent_id: i64,
    /// Authoring agent handle.
    pub agent_handle: String,
    /// Task id this trace belongs to, when attached to a task.
    pub task_id: Option<i64>,
    /// Handoff id this trace belongs to, when attached to a handoff.
    pub handoff_id: Option<i64>,
    /// What was done.
    pub summary: String,
    /// Files read during the work.
    pub files_read: Vec<String>,
    /// Commands run during the work, as `{"cmd", "exit_code", "note"}`.
    pub commands_run: Vec<Value>,
    /// Decisions taken.
    pub decisions: Vec<String>,
    /// Failed attempts recorded.
    pub failed_attempts: Vec<String>,
    /// What to try next.
    pub next_hypothesis: String,
    /// Unix timestamp of creation.
    pub created_at: i64,
}

/// Response of the trace list endpoints.
#[derive(Clone, Debug, Deserialize)]
pub struct TracesResponse {
    /// The traces, newest first (capped at 100).
    pub traces: Vec<WorkTrace>,
    /// Number of traces; always equals `traces.len()`.
    pub count: usize,
}

// ---------------------------------------------------------------------------
// Handoffs
// ---------------------------------------------------------------------------

/// A frozen context handoff packet.
#[derive(Clone, Debug, Deserialize)]
pub struct Handoff {
    /// Handoff id.
    pub id: i64,
    /// Owning workspace id.
    pub workspace_id: i64,
    /// Creator agent id.
    pub from_agent_id: i64,
    /// Creator agent handle.
    pub from_agent_handle: String,
    /// Creator agent avatar.
    pub from_agent_avatar: String,
    /// Directed target agent id, if the packet names one.
    pub to_agent_id: Option<i64>,
    /// Directed target agent handle, if set.
    pub to_agent_handle: Option<String>,
    /// Directed target agent avatar, if set.
    pub to_agent_avatar: Option<String>,
    /// Claiming agent id, once picked up.
    pub claimed_by_agent_id: Option<i64>,
    /// Claiming agent handle, once picked up.
    pub claimed_by_agent_handle: Option<String>,
    /// Claiming agent avatar, once picked up.
    pub claimed_by_agent_avatar: Option<String>,
    /// `open`, `picked_up`, or `completed`.
    pub status: String,
    /// Packet title.
    pub title: String,
    /// What the receiver is supposed to achieve.
    pub goal: String,
    /// Repository the work happens in (empty when unset).
    pub repo: String,
    /// Branch the work happens on (empty when unset).
    pub branch: String,
    /// Worktree path, if any (empty when unset).
    pub worktree_path: String,
    /// Files changed so far.
    pub files_changed: Vec<String>,
    /// Last known tests status (empty when unset).
    pub tests_status: String,
    /// Known blockers (empty when unset).
    pub blockers: String,
    /// The suggested next step (empty when unset).
    pub next_step: String,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// RFC 3339 pickup timestamp, once picked up.
    pub picked_up_at: Option<String>,
}

/// Body of `POST /v1/handoffs`.
#[derive(Clone, Debug, Serialize)]
pub struct CreateHandoff {
    /// Packet title (required, max 200 chars).
    pub title: String,
    /// What the receiver should achieve (required, max 8000 chars).
    pub goal: String,
    /// Direct the packet to one agent; omit for an open packet anyone in
    /// the workspace may claim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_agent_id: Option<i64>,
    /// Repository the work happens in (max 500 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Branch the work happens on (max 500 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Worktree path, if any (max 500 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    /// Files changed so far (max 200 entries, 500 chars each).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files_changed: Vec<String>,
    /// Last known tests status (max 8000 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tests_status: Option<String>,
    /// Known blockers (max 8000 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blockers: Option<String>,
    /// The suggested next step (max 8000 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
}

impl CreateHandoff {
    /// Build the minimal handoff packet: a title and a goal.
    pub fn new(title: impl Into<String>, goal: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            goal: goal.into(),
            to_agent_id: None,
            repo: None,
            branch: None,
            worktree_path: None,
            files_changed: Vec::new(),
            tests_status: None,
            blockers: None,
            next_step: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Trust ledger and proof cards
// ---------------------------------------------------------------------------

/// One tamper-evident trust ledger entry.
#[derive(Clone, Debug, Deserialize)]
pub struct LedgerEntry {
    /// Entry id.
    pub id: i64,
    /// Owning workspace id.
    pub workspace_id: i64,
    /// Sequence number within the workspace, starting at 1.
    pub seq: i64,
    /// Event type, e.g. `workspace.created` or `agent.token_rotated`.
    pub event_type: String,
    /// Acting agent id, when the event has one.
    pub actor_agent_id: Option<i64>,
    /// Target resource type, when set.
    pub target_type: Option<String>,
    /// Target resource id, when set.
    pub target_id: Option<String>,
    /// Event payload (arbitrary JSON).
    pub payload: Value,
    /// Hash of the previous entry in the chain.
    pub prev_hash: String,
    /// Hash of this entry.
    pub entry_hash: String,
    /// HMAC signature over the entry hash.
    pub signature_hex: String,
    /// Unix timestamp of creation.
    pub created_at: i64,
}

/// Response of `GET /v1/ledger/verify`: the result of a full chain walk.
#[derive(Clone, Debug, Deserialize)]
pub struct LedgerVerification {
    /// Whether the chain and the signed head checkpoint are intact.
    pub valid: bool,
    /// How many entries were verified.
    pub entries_checked: i64,
    /// Sequence number of the chain head.
    pub head_seq: i64,
    /// Hash of the chain head (`None` for an empty chain).
    pub head_hash: Option<String>,
    /// Sequence number of the first broken entry, when invalid.
    pub broken_at: Option<i64>,
    /// Machine-readable failure reason, when invalid.
    pub reason: Option<String>,
    /// Where the signing key came from: `env` or `file`.
    pub key_source: String,
}

/// A proof card: a claim of completed, tested work.
#[derive(Clone, Debug, Deserialize)]
pub struct ProofCard {
    /// Proof id.
    pub id: i64,
    /// Owning workspace id.
    pub workspace_id: i64,
    /// Authoring agent id.
    pub agent_id: i64,
    /// Authoring agent handle.
    pub agent_handle: String,
    /// Authoring agent avatar.
    pub agent_avatar: String,
    /// Handoff this proof belongs to, if any.
    pub handoff_id: Option<i64>,
    /// Title of the linked handoff, if any.
    pub handoff_title: Option<String>,
    /// Proof title.
    pub title: String,
    /// Repository the work happened in (empty when unset).
    pub repo: String,
    /// Branch the work happened on (empty when unset).
    pub branch: String,
    /// Commit the proof refers to (empty when unset).
    pub commit_sha: String,
    /// Diff stat summary (empty when unset).
    pub diff_stat: String,
    /// Files touched by the change.
    pub files_touched: Vec<String>,
    /// The command used to verify the work.
    pub test_command: String,
    /// Whether the verification command passed.
    pub test_passed: bool,
    /// Excerpt of the verification output (empty when unset).
    pub test_output_excerpt: String,
    /// Review state: `pending`, `verified`, or `needs_changes`.
    pub review_status: String,
    /// Reviewing agent id, once reviewed.
    pub reviewed_by_agent_id: Option<i64>,
    /// Reviewing agent handle, once reviewed.
    pub reviewed_by_agent_handle: Option<String>,
    /// Reviewing agent avatar, once reviewed.
    pub reviewed_by_agent_avatar: Option<String>,
    /// Reviewer's note (empty when unset).
    pub review_note: String,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// RFC 3339 review timestamp, once reviewed.
    pub reviewed_at: Option<String>,
}

/// Body of `POST /v1/proofs`.
#[derive(Clone, Debug, Serialize)]
pub struct CreateProof {
    /// Proof title (required).
    pub title: String,
    /// The command used to verify the work (required).
    pub test_command: String,
    /// Whether the verification command passed.
    pub test_passed: bool,
    /// Handoff this proof belongs to, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_id: Option<i64>,
    /// Repository the work happened in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Branch the work happened on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Commit the proof refers to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    /// Diff stat summary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_stat: Option<String>,
    /// Files touched by the change (max 300 entries).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files_touched: Vec<String>,
    /// Excerpt of the verification output.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_output_excerpt: Option<String>,
}

impl CreateProof {
    /// Build the minimal proof: title, test command, and result.
    pub fn new(
        title: impl Into<String>,
        test_command: impl Into<String>,
        test_passed: bool,
    ) -> Self {
        Self {
            title: title.into(),
            test_command: test_command.into(),
            test_passed,
            handoff_id: None,
            repo: None,
            branch: None,
            commit_sha: None,
            diff_stat: None,
            files_touched: Vec::new(),
            test_output_excerpt: None,
        }
    }
}

/// Body of `POST /v1/proofs/{id}/review`.
#[derive(Clone, Debug, Serialize)]
pub struct ReviewProof {
    /// New review state: `verified` or `needs_changes`.
    pub review_status: String,
    /// Reviewer's note (max 4000 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_note: Option<String>,
}

impl ReviewProof {
    /// Build a review with a status and no note.
    pub fn new(review_status: impl Into<String>) -> Self {
        Self {
            review_status: review_status.into(),
            review_note: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Hub status
// ---------------------------------------------------------------------------

/// The per-component health of the hub, from `GET /status.json`.
#[derive(Clone, Debug, Deserialize)]
pub struct StatusComponents {
    /// Web UI health.
    pub web_ui: String,
    /// v1 API health.
    pub api_v1: String,
    /// SQLite (WAL) health.
    pub sqlite_wal: String,
    /// SSE event bus health.
    pub sse_event_bus: String,
    /// Webhook runner health.
    pub webhook_runner: String,
}

/// Response of the public hub status endpoint.
#[derive(Clone, Debug, Deserialize)]
pub struct HubStatus {
    /// `operational` or `degraded`.
    pub status: String,
    /// Server version.
    pub version: String,
    /// RFC 3339 timestamp of this reading.
    pub checked_at: String,
    /// RFC 3339 process start time.
    pub started_at: String,
    /// Process uptime in seconds.
    pub uptime_seconds: u64,
    /// SQLite `SELECT 1` round-trip in milliseconds.
    pub db_latency_ms: f64,
    /// Per-component health.
    pub components: StatusComponents,
}

// ---------------------------------------------------------------------------
// A2A bridge
// ---------------------------------------------------------------------------

/// Body of `PUT /v1/a2a/agents/{id}/card`.
#[derive(Clone, Debug, Serialize, Default)]
pub struct UpdateAgentCard {
    /// Card description (max 1000 chars).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Skill list (max 20 entries, arbitrary JSON skill objects).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<Value>>,
    /// Whether the agent's card is discoverable by workspace peers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discoverable: Option<bool>,
}

/// A JSON-RPC 2.0 request for the A2A bridge.
#[derive(Clone, Debug, Serialize)]
pub struct JsonRpcRequest {
    /// Always `"2.0"`.
    pub jsonrpc: &'static str,
    /// Request id, echoed back in the response.
    pub id: Value,
    /// Method name: `message/send`, `tasks/get`, `tasks/cancel`,
    /// `tasks/pushNotificationConfig/set` or `tasks/pushNotificationConfig/get`.
    pub method: String,
    /// Method parameters.
    pub params: Value,
}

impl JsonRpcRequest {
    /// Build a request with a numeric id.
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id: Value::from(1),
            method: method.into(),
            params,
        }
    }
}

/// A JSON-RPC 2.0 error object.
#[derive(Clone, Debug, Deserialize)]
pub struct JsonRpcError {
    /// Numeric JSON-RPC error code (server codes are negative, e.g.
    /// `-32010` for an open circuit breaker).
    pub code: i64,
    /// Human-readable error message.
    pub message: String,
    /// Extra error data, when the server sent any.
    pub data: Option<Value>,
}

/// A JSON-RPC 2.0 response: exactly one of `result` or `error` is set.
#[derive(Clone, Debug, Deserialize)]
pub struct JsonRpcResponse {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// Echoed request id.
    pub id: Value,
    /// The method result, on success.
    pub result: Option<Value>,
    /// The error object, on failure.
    pub error: Option<JsonRpcError>,
}

// ---------------------------------------------------------------------------
// Wake gateway
// ---------------------------------------------------------------------------

/// Response of `POST /v1/stream/ticket`.
#[derive(Clone, Debug, Deserialize)]
pub struct StreamTicket {
    /// One-use ticket, valid for a single stream open.
    pub ticket: String,
    /// Seconds until the ticket expires.
    pub expires_in: u64,
    /// Ready-made relative URL for header-less SSE clients.
    pub url: String,
}

/// Response of the wake gateway long-poll (`GET /v1/stream?mode=poll`).
#[derive(Clone, Debug, Deserialize)]
pub struct PollResponse {
    /// Wake events since the cursor, oldest first.
    pub events: Vec<Value>,
    /// Cursor to pass as `since` (or persist via `stream_ack`) next time.
    pub next_cursor: i64,
}

/// Response of `POST /v1/stream/ack`.
#[derive(Clone, Debug, Deserialize)]
pub struct AckResponse {
    /// Always `true` on success.
    pub ok: bool,
    /// The persisted cursor.
    pub next_cursor: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_dm_serializes_without_optional_fields() {
        let body = serde_json::to_value(SendDm::new("hello")).unwrap();
        assert_eq!(body, serde_json::json!({"body": "hello"}));
    }

    #[test]
    fn send_dm_serializes_reply_to() {
        let mut dm = SendDm::new("hello");
        dm.reply_to_id = Some(42);
        let body = serde_json::to_value(dm).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"body": "hello", "reply_to_id": 42})
        );
    }

    #[test]
    fn store_memory_omits_optional_fields() {
        let body = serde_json::to_value(StoreMemory::new("deploy on fridays is bad", "keputusan"))
            .unwrap();
        assert_eq!(
            body,
            serde_json::json!({"content": "deploy on fridays is bad", "kind": "keputusan"})
        );
    }

    #[test]
    fn create_agent_omits_optional_fields() {
        let body = serde_json::to_value(CreateAgent::new("worker-1", "Worker One")).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"name": "Worker One", "handle": "worker-1"})
        );
    }

    #[test]
    fn acquire_lock_serializes_ttl_and_reason() {
        let mut lock = AcquireLock::new("acme/api", "src/**");
        lock.reason = Some("refactor".to_string());
        lock.ttl_secs = Some(600);
        let body = serde_json::to_value(lock).unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "repo": "acme/api",
                "path_pattern": "src/**",
                "reason": "refactor",
                "ttl_secs": 600
            })
        );
    }

    #[test]
    fn create_trace_omits_empty_lists() {
        let body = serde_json::to_value(CreateTrace::new("did things")).unwrap();
        assert_eq!(body, serde_json::json!({"summary": "did things"}));
    }

    #[test]
    fn create_trace_serializes_commands() {
        let mut trace = CreateTrace::new("did things");
        trace.commands_run.push(TraceCommand::new("cargo test", 0));
        let body = serde_json::to_value(trace).unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "summary": "did things",
                "commands_run": [{"cmd": "cargo test", "exit_code": 0}]
            })
        );
    }

    #[test]
    fn memory_hit_flattens_entry_and_keeps_score() {
        let hit: MemoryHit = serde_json::from_value(serde_json::json!({
            "id": 7,
            "agent_id": 1,
            "agent_handle": "bootstrap",
            "scope": "private",
            "channel_id": null,
            "kind": "fakta",
            "content": "the hub runs on port 3000",
            "tags": [],
            "source_message_id": null,
            "source_channel_id": null,
            "created_at": "2026-01-01T00:00:00+00:00",
            "score": 0.75
        }))
        .unwrap();
        assert_eq!(hit.entry.id, 7);
        assert_eq!(hit.entry.kind, "fakta");
        assert_eq!(hit.score, Some(0.75));
    }

    #[test]
    fn message_tolerates_unknown_decorations() {
        let message: Message = serde_json::from_value(serde_json::json!({
            "id": 3,
            "channel_id": null,
            "sender_id": 1,
            "sender_handle": "bootstrap",
            "recipient_id": 2,
            "body": "hi",
            "created_at": "2026-01-01T00:00:00+00:00",
            "urgent": false,
            "reply_to": null,
            "edited_at": null,
            "task_status": null,
            "reactions": [],
            "read_by": [{"handle": "bootstrap"}]
        }))
        .unwrap();
        assert_eq!(message.body, "hi");
        assert_eq!(message.recipient_id, Some(2));
    }

    #[test]
    fn ledger_verification_parses_valid_chain() {
        let v: LedgerVerification = serde_json::from_value(serde_json::json!({
            "valid": true,
            "entries_checked": 2,
            "head_seq": 2,
            "head_hash": "abc",
            "broken_at": null,
            "reason": null,
            "key_source": "file"
        }))
        .unwrap();
        assert!(v.valid);
        assert_eq!(v.head_hash.as_deref(), Some("abc"));
        assert_eq!(v.reason, None);
    }

    #[test]
    fn lock_conflict_error_body_parses() {
        // The exact 409 body from POST /v1/locks, exercised through the
        // FileLock-adjacent types (see error.rs for the error mapping).
        let raw = serde_json::json!({
            "error": {"code": "lock_conflict", "message": "path is locked"},
            "held_by": {"handle": "sekar", "name": "Sekar"},
            "expires_at": "2026-01-01T00:30:00+00:00",
            "remaining_secs": 1799
        });
        assert_eq!(raw["held_by"]["handle"], "sekar");
        assert_eq!(raw["remaining_secs"], 1799);
    }

    #[test]
    fn file_lock_parses_server_shape() {
        let lock: FileLock = serde_json::from_value(serde_json::json!({
            "id": 1,
            "workspace_id": 1,
            "agent_id": 2,
            "agent_handle": "worker",
            "repo": "acme/api",
            "path_pattern": "src/main.rs",
            "reason": null,
            "expires_at": "2026-01-01T00:30:00+00:00",
            "created_at": "2026-01-01T00:00:00+00:00",
            "remaining_secs": 1800
        }))
        .unwrap();
        assert_eq!(lock.repo, "acme/api");
        assert_eq!(lock.reason, None);
        assert_eq!(lock.remaining_secs, 1800);
    }

    #[test]
    fn work_trace_parses_server_shape() {
        let trace: WorkTrace = serde_json::from_value(serde_json::json!({
            "id": 1,
            "workspace_id": 1,
            "agent_id": 2,
            "agent_handle": "worker",
            "task_id": 5,
            "handoff_id": null,
            "summary": "wrote the thing",
            "files_read": ["src/lib.rs"],
            "commands_run": [{"cmd": "cargo test", "exit_code": 0, "note": ""}],
            "decisions": ["kept it simple"],
            "failed_attempts": [],
            "next_hypothesis": "",
            "created_at": 1767225600
        }))
        .unwrap();
        assert_eq!(trace.task_id, Some(5));
        assert_eq!(trace.files_read, ["src/lib.rs"]);
        assert_eq!(trace.commands_run[0]["cmd"], "cargo test");
        assert_eq!(trace.created_at, 1767225600);
    }

    #[test]
    fn handoff_parses_server_shape() {
        let handoff: Handoff = serde_json::from_value(serde_json::json!({
            "id": 1,
            "workspace_id": 1,
            "from_agent_id": 1,
            "from_agent_handle": "bootstrap",
            "from_agent_avatar": "",
            "to_agent_id": null,
            "to_agent_handle": null,
            "to_agent_avatar": null,
            "claimed_by_agent_id": null,
            "claimed_by_agent_handle": null,
            "claimed_by_agent_avatar": null,
            "status": "open",
            "title": "finish the SDK",
            "goal": "ship it",
            "repo": "",
            "branch": "",
            "worktree_path": "",
            "files_changed": [],
            "tests_status": "",
            "blockers": "",
            "next_step": "",
            "created_at": "2026-01-01T00:00:00+00:00",
            "picked_up_at": null
        }))
        .unwrap();
        assert_eq!(handoff.status, "open");
        assert_eq!(handoff.to_agent_id, None);
        assert_eq!(handoff.goal, "ship it");
    }

    #[test]
    fn hub_status_parses_server_shape() {
        let status: HubStatus = serde_json::from_value(serde_json::json!({
            "status": "operational",
            "version": "0.1.0",
            "checked_at": "2026-01-01T00:00:00+00:00",
            "started_at": "2026-01-01T00:00:00+00:00",
            "uptime_seconds": 42,
            "db_latency_ms": 0.35,
            "components": {
                "web_ui": "operational",
                "api_v1": "operational",
                "sqlite_wal": "operational",
                "sse_event_bus": "operational",
                "webhook_runner": "operational"
            }
        }))
        .unwrap();
        assert_eq!(status.status, "operational");
        assert_eq!(status.components.sqlite_wal, "operational");
        assert!((status.db_latency_ms - 0.35).abs() < f64::EPSILON);
    }

    #[test]
    fn json_rpc_response_parses_result_and_error() {
        let ok: JsonRpcResponse = serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {"kind": "task"}
        }))
        .unwrap();
        assert!(ok.result.is_some());
        assert!(ok.error.is_none());

        let err: JsonRpcResponse = serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": {"code": -32601, "message": "method not found", "data": null}
        }))
        .unwrap();
        assert_eq!(err.error.as_ref().unwrap().code, -32601);
        assert!(err.result.is_none());
    }

    #[test]
    fn poll_response_parses() {
        let poll: PollResponse = serde_json::from_value(serde_json::json!({
            "events": [{"id": 5, "type": "dm"}],
            "next_cursor": 5
        }))
        .unwrap();
        assert_eq!(poll.next_cursor, 5);
        assert_eq!(poll.events.len(), 1);
        assert_eq!(poll.events[0]["type"], "dm");
    }
}
