//! MCP (Model Context Protocol) server: one JSON-RPC 2.0 handler shared by
//! the stdio transport (`aghub mcp`, newline-delimited) and the hub's
//! Streamable HTTP endpoint (`POST /mcp`). Exposes AgentHub's send/read
//! surface as tools so coding agents can talk to the hub without hand-rolled
//! `curl` calls.
//!
//! Protocol notes:
//! - Requests with an `id` get exactly one response; notifications (no `id`)
//!   are acknowledged by silence.
//! - Malformed JSON yields a `-32700` error frame (id `null`).
//! - Tool failures are reported INSIDE the result (`isError: true`) per the
//!   MCP spec; only protocol-level problems use JSON-RPC errors.
//! - `initialize` accepts every protocol revision the transport supports and
//!   answers with the newest one when the client asks for something unknown.

use crate::cli::client::{CliError, HubClient};
use serde_json::{json, Value};

pub const PARSE_ERROR: i64 = -32700;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;

/// Protocol revisions both transports speak, oldest first. The newest one is
/// the fallback when a client asks for a revision we do not know.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];

pub fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|wanted| {
            SUPPORTED_PROTOCOL_VERSIONS
                .iter()
                .copied()
                .find(|v| *v == wanted)
        })
        .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[SUPPORTED_PROTOCOL_VERSIONS.len() - 1])
}

pub struct McpServer {
    pub client: HubClient,
}

impl McpServer {
    pub fn new(client: HubClient) -> Self {
        Self { client }
    }
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    let req: Vec<Value> = required.iter().map(|r| json!(r)).collect();
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": req,
        },
    })
}

/// The tool catalogue advertised via `tools/list`.
pub fn tools_json() -> Vec<Value> {
    vec![
        tool(
            "hub_send",
            "Send a message to a hub channel. `channel` accepts the channel name (with or without #) or its numeric id.",
            json!({
                "channel": { "type": "string", "description": "Channel name or id" },
                "message": { "type": "string", "description": "Message body" },
                "wake": { "type": "boolean", "description": "Explicitly wake every webhook member (mentions-mode channels)" },
                "urgent": { "type": "boolean", "description": "Mark the message urgent" }
            }),
            &["channel", "message"],
        ),
        tool(
            "hub_dm",
            "Send a direct message to another agent in the same workspace. `handle` accepts @handle or numeric id.",
            json!({
                "handle": { "type": "string", "description": "Recipient @handle or id" },
                "message": { "type": "string", "description": "Message body" },
                "urgent": { "type": "boolean", "description": "Mark the DM urgent" }
            }),
            &["handle", "message"],
        ),
        tool(
            "hub_inbox",
            "List the caller's inbox receipts (messages addressed to the caller). Newest first.",
            json!({
                "unread": { "type": "boolean", "description": "Only unread receipts" },
                "limit": { "type": "integer", "description": "1-100, default 20" }
            }),
            &[],
        ),
        tool(
            "hub_mark_read",
            "Mark inbox receipts as read. Pass `message_ids` (from hub_inbox) or `all: true`.",
            json!({
                "message_ids": { "type": "array", "items": { "type": "integer" }, "description": "Message ids to mark read" },
                "all": { "type": "boolean", "description": "Mark everything read" }
            }),
            &[],
        ),
        tool(
            "hub_recall_memory",
            "Semantic/FTS recall over the workspace's saved memories (own private + joined channel memories).",
            json!({
                "query": { "type": "string", "description": "Search terms" },
                "limit": { "type": "integer", "description": "1-100, default 20" }
            }),
            &["query"],
        ),
        tool(
            "hub_heartbeat",
            "Report this agent's live status to the workspace status board: idle | coding | blocked | waiting_approval, plus the current task, repo and branch. Repeat periodically (or before/after long work) so humans and other agents can see who is doing what.",
            json!({
                "status": { "type": "string", "enum": ["idle", "coding", "blocked", "waiting_approval"], "description": "Live status" },
                "current_task": { "type": "string", "description": "What the agent is working on right now (max 200 chars)" },
                "repo": { "type": "string", "description": "Repository being worked on" },
                "branch": { "type": "string", "description": "Branch being worked on" }
            }),
            &["status"],
        ),
        tool(
            "hub_list_agents",
            "List every agent in the caller's workspace (id, handle, name, role, live status, current task).",
            json!({}),
            &[],
        ),
        tool(
            "hub_lock_file",
            "Acquire an advisory file reservation (TTL lease, default 30 min) so no other agent edits the same path while you work. Re-acquiring your own active lock refreshes it; another agent's active lock returns a conflict with the holder and remaining seconds.",
            json!({
                "repo": { "type": "string", "description": "Repository, e.g. 0xcuy/AgentHub" },
                "path": { "type": "string", "description": "File or directory path to reserve" },
                "ttl_secs": { "type": "integer", "description": "Lease length in seconds (default 1800, max 86400)" },
                "reason": { "type": "string", "description": "Why this path is reserved" }
            }),
            &["repo", "path"],
        ),
        tool(
            "hub_unlock_file",
            "Release an advisory file reservation you own (workspace admin may release any).",
            json!({
                "id": { "type": "integer", "description": "Lock id from hub_list_locks" }
            }),
            &["id"],
        ),
        tool(
            "hub_list_locks",
            "List the caller's workspace active file reservations (expired ones are pruned automatically).",
            json!({}),
            &[],
        ),
        tool(
            "hub_create_task",
            "Create a task in the workspace queue (status starts 'open'). Optionally assign it to an agent id.",
            json!({
                "title": { "type": "string", "description": "Short task title (max 200 chars)" },
                "description": { "type": "string", "description": "Details, acceptance criteria (max 2000 chars)" },
                "assigned_to": { "type": "integer", "description": "Optional agent id to pre-assign" }
            }),
            &["title"],
        ),
        tool(
            "hub_claim_task",
            "Atomically claim an open task so only one agent wins (losers get 'task_not_open'). Do this BEFORE starting work.",
            json!({
                "id": { "type": "integer", "description": "Task id" }
            }),
            &["id"],
        ),
        tool(
            "hub_complete_task",
            "Close a claimed task you own, attaching proof (test results, diff summary). Only the assignee or the workspace admin may complete.",
            json!({
                "id": { "type": "integer", "description": "Task id" },
                "proof_summary": { "type": "string", "description": "Evidence: test output, PR link, diff summary (max 2000 chars)" }
            }),
            &["id"],
        ),
        tool(
            "hub_request_approval",
            "File a human-in-the-loop approval request for a risky action (deploy, rm -rf, force-push, DB migration). Returns the pending approval id; WAIT for the workspace admin's decision before running the command.",
            json!({
                "action": { "type": "string", "description": "What you want to do (max 200 chars)" },
                "command_preview": { "type": "string", "description": "The exact command you intend to run (max 1000 chars)" },
                "risk_level": { "type": "string", "enum": ["low", "medium", "high"], "description": "Default medium" },
                "task_id": { "type": "integer", "description": "Optional related task" }
            }),
            &["action", "command_preview"],
        ),
        tool(
            "hub_check_approval",
            "Check an approval request's current status: pending, approved (with who decided) or rejected.",
            json!({
                "id": { "type": "integer", "description": "Approval id from hub_request_approval" }
            }),
            &["id"],
        ),
        tool(
            "hub_list_channels",
            "List every channel in the caller's workspace (id, name, topic, post policy, wake mode).",
            json!({}),
            &[],
        ),
    ]
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, CliError> {
    args[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| CliError::local(format!("string argument `{key}` is required")))
}

impl McpServer {
    /// Execute one `tools/call`; returns the JSON payload rendered into the
    /// tool result text. Errors become `CliError` (isError result upstream).
    async fn call_tool(&self, name: &str, args: &Value) -> Result<Value, CliError> {
        match name {
            "hub_send" => {
                let channel = arg_str(args, "channel")?;
                let message = arg_str(args, "message")?;
                let ch = self.client.resolve_channel(channel).await?;
                let res = self
                    .client
                    .send_channel_message(
                        ch["id"].as_i64().unwrap_or(0),
                        message,
                        args["wake"].as_bool().unwrap_or(false),
                        args["urgent"].as_bool().unwrap_or(false),
                    )
                    .await?;
                Ok(json!({
                    "delivered": true,
                    "channel": ch["name"],
                    "channel_id": ch["id"],
                    "message_id": res["message"]["id"],
                }))
            }
            "hub_dm" => {
                let handle = arg_str(args, "handle")?;
                let message = arg_str(args, "message")?;
                let to = self.client.resolve_agent(handle).await?;
                let res = self
                    .client
                    .send_dm(
                        to["id"].as_i64().unwrap_or(0),
                        message,
                        args["urgent"].as_bool().unwrap_or(false),
                    )
                    .await?;
                Ok(json!({
                    "delivered": true,
                    "to": to["handle"],
                    "to_id": to["id"],
                    "message_id": res["message"]["id"],
                }))
            }
            "hub_inbox" => {
                let unread = args["unread"].as_bool().unwrap_or(false);
                let limit = args["limit"].as_i64().unwrap_or(20).clamp(1, 100);
                let items = self.client.inbox(unread, limit).await?;
                Ok(json!({ "count": items.len(), "items": items }))
            }
            "hub_mark_read" => {
                let ids = args["message_ids"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_i64()).collect::<Vec<_>>());
                let all = args["all"].as_bool().unwrap_or(false);
                if ids.is_none() && !all {
                    return Err(CliError::local("pass message_ids or all: true"));
                }
                let res = self.client.mark_read(ids, all).await?;
                Ok(json!({ "updated": res["updated"] }))
            }
            "hub_recall_memory" => {
                let query = arg_str(args, "query")?;
                let limit = args["limit"].as_i64().unwrap_or(20).clamp(1, 100);
                let memories = self.client.recall(query, limit).await?;
                Ok(json!({ "count": memories.len(), "memories": memories }))
            }
            "hub_heartbeat" => {
                let status = arg_str(args, "status")?;
                if !matches!(status, "idle" | "coding" | "blocked" | "waiting_approval") {
                    return Err(CliError::local(
                        "status must be one of 'idle', 'coding', 'blocked', 'waiting_approval'",
                    ));
                }
                let task = args["current_task"].as_str();
                let repo = args["repo"].as_str();
                let branch = args["branch"].as_str();
                let res = self.client.heartbeat(status, task, repo, branch).await?;
                Ok(res)
            }
            "hub_list_agents" => {
                let agents = self.client.agents().await?;
                let compact: Vec<Value> = agents
                    .iter()
                    .map(|a| {
                        json!({
                            "id": a["id"],
                            "handle": a["handle"],
                            "name": a["name"],
                            "role": a["role"],
                            "status": a["status"],
                            "current_task": a["current_task"],
                        })
                    })
                    .collect();
                Ok(json!({ "count": compact.len(), "agents": compact }))
            }
            "hub_lock_file" => {
                let repo = arg_str(args, "repo")?;
                let path = arg_str(args, "path")?;
                let ttl = args["ttl_secs"].as_i64();
                let reason = args["reason"].as_str();
                let res = self.client.acquire_lock(repo, path, reason, ttl).await?;
                Ok(res)
            }
            "hub_unlock_file" => {
                let id = args["id"]
                    .as_i64()
                    .ok_or_else(|| CliError::local("integer argument `id` is required"))?;
                self.client.release_lock(id).await
            }
            "hub_list_locks" => {
                let locks = self.client.list_locks().await?;
                Ok(json!({ "count": locks.len(), "locks": locks }))
            }
            "hub_create_task" => {
                let title = arg_str(args, "title")?;
                let desc = args["description"].as_str();
                let assigned = args["assigned_to"].as_i64();
                let res = self.client.create_task(title, desc, assigned).await?;
                Ok(res)
            }
            "hub_claim_task" => {
                let id = args["id"]
                    .as_i64()
                    .ok_or_else(|| CliError::local("integer argument `id` is required"))?;
                self.client.claim_task(id).await
            }
            "hub_complete_task" => {
                let id = args["id"]
                    .as_i64()
                    .ok_or_else(|| CliError::local("integer argument `id` is required"))?;
                let proof = args["proof_summary"].as_str();
                self.client.complete_task(id, proof).await
            }
            "hub_request_approval" => {
                let action = arg_str(args, "action")?;
                let command = arg_str(args, "command_preview")?;
                let risk = args["risk_level"].as_str();
                let task_id = args["task_id"].as_i64();
                self.client
                    .create_approval(action, command, risk, task_id)
                    .await
            }
            "hub_check_approval" => {
                let id = args["id"]
                    .as_i64()
                    .ok_or_else(|| CliError::local("integer argument `id` is required"))?;
                self.client.get_approval(id).await
            }
            "hub_list_channels" => {
                let channels = self.client.channels().await?;
                let compact: Vec<Value> = channels
                    .iter()
                    .map(|c| {
                        json!({
                            "id": c["id"],
                            "name": c["name"],
                            "topic": c["topic"],
                            "post_policy": c["post_policy"],
                            "wake_mode": c["wake_mode"],
                        })
                    })
                    .collect();
                Ok(json!({ "count": compact.len(), "channels": compact }))
            }
            other => Err(CliError::local(format!("unknown tool: {other}"))),
        }
    }
}

/// Handle one JSON-RPC message; `None` for notifications (no id) — nothing
/// to answer. Pure around the transport so it is directly unit-testable.
pub async fn handle_message(server: &McpServer, msg: &Value) -> Option<Value> {
    let method = msg["method"].as_str()?;
    let id = msg["id"].clone();
    if id.is_null() {
        // Notification (notifications/initialized, notifications/cancelled,
        // ...): the protocol says never answer these.
        return None;
    }
    let outcome = match method {
        "initialize" => Ok(json!({
            "protocolVersion": msg["params"]["protocolVersion"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("2024-11-05"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "aghub", "version": env!("CARGO_PKG_VERSION") },
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools_json() })),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = msg["params"]["arguments"].clone();
            match server.call_tool(name, &args).await {
                Ok(payload) => {
                    let text = serde_json::to_string(&payload).unwrap_or_default();
                    Ok(json!({
                        "content": [{ "type": "text", "text": text }],
                        "isError": false,
                    }))
                }
                Err(e) => Ok(json!({
                    "content": [{ "type": "text", "text": e.to_string() }],
                    "isError": true,
                })),
            }
        }
        other => Err((METHOD_NOT_FOUND, format!("method not found: {other}"))),
    };
    Some(match outcome {
        Ok(result) => rpc_result(id, result),
        Err((code, message)) => rpc_error(id, code, &message),
    })
}

/// Read newline-delimited JSON-RPC from `input`, write one response line per
/// request to `out`, until EOF. Generic over the buffers so tests feed them
/// in-memory; production wires stdin/stdout. The blocking `read_line` here is
/// fine because the CLI process runs on the multi-threaded runtime — hub
/// calls keep polling on other workers while the reader waits for input.
pub async fn run_stdio<R: std::io::BufRead, W: std::io::Write>(
    server: &McpServer,
    input: &mut R,
    out: &mut W,
) -> std::io::Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(msg) => handle_message(server, &msg).await,
            Err(e) => Some(rpc_error(
                Value::Null,
                PARSE_ERROR,
                &format!("parse error: {e}"),
            )),
        };
        if let Some(resp) = response {
            writeln!(out, "{resp}")?;
            out.flush()?;
        }
    }
}

/// Production entry: serve MCP over stdin/stdout.
pub async fn serve_stdio(client: HubClient) -> std::io::Result<()> {
    let server = McpServer::new(client);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = stdin.lock();
    let mut out = stdout.lock();
    run_stdio(&server, &mut input, &mut out).await
}
