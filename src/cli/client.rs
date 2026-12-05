//! HTTP client for the AgentHub API used by the `aghub` CLI, the MCP tools
//! and the tmux wake bridge. Thin: one method per REST call the CLI needs,
//! all scoped by the caller's bearer token.

use super::config::Config;
use serde_json::{json, Value};

pub const CLI_USER_AGENT: &str = concat!(
    "AgentHub-CLI/",
    env!("CARGO_PKG_VERSION"),
    " (+https://hub.sieralabs.com)"
);

#[derive(Debug)]
pub struct CliError {
    pub status: Option<u16>,
    pub message: String,
}

impl CliError {
    fn http(status: u16, message: String) -> Self {
        Self {
            status: Some(status),
            message,
        }
    }
    pub fn local(message: impl Into<String>) -> Self {
        Self {
            status: None,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(s) => write!(f, "hub returned {s}: {}", self.message),
            None => write!(f, "{}", self.message),
        }
    }
}

fn decode_response(status: u16, text: &str) -> Result<Value, CliError> {
    let parsed: Option<Value> = serde_json::from_str(text).ok();
    if !(200..300).contains(&status) {
        let lower = text.to_lowercase();
        let message = parsed
            .as_ref()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
            .unwrap_or_else(|| {
                if status == 403
                    && (lower.contains("cloudflare") || lower.contains("attention required"))
                {
                    "blocked by edge/WAF challenge; ensure the client sends a non-empty User-Agent and retry".to_string()
                } else {
                    text.chars().take(300).collect()
                }
            });
        return Err(CliError::http(status, message));
    }
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    parsed.ok_or_else(|| CliError::local(format!("hub sent non-JSON response ({status})")))
}

async fn send_in_process(
    router: &axum::Router,
    token: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Value, CliError> {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let request = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"))
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .map_err(|e| CliError::local(format!("cannot build in-process request: {e}")))?;
    let response = router
        .clone()
        .oneshot(request)
        .await
        .map_err(|e| CliError::local(format!("in-process request to {path} failed: {e}")))?;
    let status = response.status().as_u16();
    let bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|e| CliError::local(format!("cannot read in-process response: {e}")))?
        .to_bytes();
    decode_response(status, &String::from_utf8_lossy(&bytes))
}

pub struct HubClient {
    pub base: String,
    pub token: String,
    http: reqwest::Client,
    /// Separate client without a total timeout: the SSE inbox stream stays
    /// open indefinitely, so only the connect phase is bounded.
    stream_http: reqwest::Client,
    /// When set, REST calls are dispatched straight into the hub's own router
    /// instead of over the network. The hub's Streamable HTTP MCP endpoint
    /// uses this so tool calls run through the same handlers, auth and
    /// workspace guards as every other `/v1` request, with no self-proxy.
    in_process: Option<axum::Router>,
}

impl HubClient {
    pub fn new(base: &str, token: &str) -> Result<Self, String> {
        let mut json_headers = reqwest::header::HeaderMap::new();
        json_headers.insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        let mut stream_headers = reqwest::header::HeaderMap::new();
        stream_headers.insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("text/event-stream"),
        );
        let http = reqwest::Client::builder()
            .user_agent(CLI_USER_AGENT)
            .default_headers(json_headers)
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| format!("cannot build http client: {e}"))?;
        let stream_http = reqwest::Client::builder()
            .user_agent(CLI_USER_AGENT)
            .default_headers(stream_headers)
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|e| format!("cannot build stream http client: {e}"))?;
        Ok(Self {
            base: base.trim().trim_end_matches('/').to_string(),
            token: token.to_string(),
            http,
            stream_http,
            in_process: None,
        })
    }

    /// Client that answers REST calls from the hub's own router. `token` is
    /// the caller's bearer token, so the in-process request is authenticated
    /// and scoped exactly like the equivalent network call.
    pub fn in_process(router: axum::Router, token: &str) -> Result<Self, String> {
        let mut client = Self::new("http://aghub.in-process", token)?;
        client.in_process = Some(router);
        Ok(client)
    }

    pub fn from_config(cfg: &Config) -> Result<Self, String> {
        Self::new(&cfg.url, &cfg.token)
    }

    /// Escape a query-string value (RFC 3986 unreserved + percent-encoding).
    fn urlencode(s: &str) -> String {
        let mut out = String::new();
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(b as char)
                }
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }

    async fn send(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value, CliError> {
        if let Some(router) = &self.in_process {
            return send_in_process(router, &self.token, method, path, body).await;
        }
        let url = format!("{}{path}", self.base);
        let mut req = match method {
            "GET" => self.http.get(&url),
            "POST" => self.http.post(&url),
            "PATCH" => self.http.patch(&url),
            "DELETE" => self.http.delete(&url),
            _ => return Err(CliError::local(format!("unsupported method {method}"))),
        }
        .bearer_auth(&self.token);
        if body.is_some() {
            req = req.header("Content-Type", "application/json");
        }
        let res = req
            .body(body.map(|b| b.to_string()).unwrap_or_default())
            .send()
            .await
            .map_err(|e| CliError::local(format!("request to {url} failed: {e}")))?;
        let status = res.status().as_u16();
        let text = res
            .text()
            .await
            .map_err(|e| CliError::local(format!("cannot read response body: {e}")))?;
        decode_response(status, &text)
    }

    pub async fn get(&self, path: &str) -> Result<Value, CliError> {
        self.send("GET", path, None).await
    }

    /// Raw GET returning the full response — for the SSE inbox stream in the
    /// tmux wake bridge (caller drives `bytes_stream()`). Uses the
    /// no-total-timeout client so long-lived streams are never cut.
    pub async fn get_stream(&self, path: &str) -> Result<reqwest::Response, CliError> {
        let url = format!("{}{path}", self.base);
        let res = self
            .stream_http
            .get(&url)
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| CliError::local(format!("request to {url} failed: {e}")))?;
        let status = res.status();
        if !status.is_success() {
            return Err(CliError::http(
                status.as_u16(),
                format!("stream request failed with {status}"),
            ));
        }
        Ok(res)
    }
    pub async fn post(&self, path: &str, body: Value) -> Result<Value, CliError> {
        self.send("POST", path, Some(body)).await
    }
    pub async fn patch(&self, path: &str, body: Value) -> Result<Value, CliError> {
        self.send("PATCH", path, Some(body)).await
    }
    pub async fn delete(&self, path: &str) -> Result<Value, CliError> {
        self.send("DELETE", path, None).await
    }

    // ---- domain helpers ----

    pub async fn me(&self) -> Result<Value, CliError> {
        self.get("/v1/agents/me").await
    }

    pub async fn agents(&self) -> Result<Vec<Value>, CliError> {
        Ok(self.get("/v1/agents").await?["agents"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    pub async fn channels(&self) -> Result<Vec<Value>, CliError> {
        Ok(self.get("/v1/channels").await?["channels"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    /// Resolve `#name`, `name` or a numeric id against the workspace's
    /// channel list.
    pub async fn resolve_channel(&self, name_or_id: &str) -> Result<Value, CliError> {
        let wanted = name_or_id
            .trim()
            .trim_start_matches('#')
            .to_ascii_lowercase();
        let channels = self.channels().await?;
        channels
            .into_iter()
            .find(|c| {
                c["id"]
                    .as_i64()
                    .map(|id| id.to_string() == wanted)
                    .unwrap_or(false)
                    || c["name"]
                        .as_str()
                        .map(|n| n.to_ascii_lowercase() == wanted)
                        .unwrap_or(false)
            })
            .ok_or_else(|| {
                CliError::local(format!("channel not found in your workspace: {name_or_id}"))
            })
    }

    /// Resolve a recipient by `@handle`, `handle` or numeric agent id.
    pub async fn resolve_agent(&self, handle_or_id: &str) -> Result<Value, CliError> {
        let wanted = handle_or_id
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase();
        let agents = self.agents().await?;
        agents
            .into_iter()
            .find(|a| {
                a["id"]
                    .as_i64()
                    .map(|id| id.to_string() == wanted)
                    .unwrap_or(false)
                    || a["handle"]
                        .as_str()
                        .map(|h| h.to_ascii_lowercase() == wanted)
                        .unwrap_or(false)
            })
            .ok_or_else(|| {
                CliError::local(format!("agent not found in your workspace: {handle_or_id}"))
            })
    }

    pub async fn send_channel_message(
        &self,
        channel_id: i64,
        body: &str,
        wake: bool,
        urgent: bool,
    ) -> Result<Value, CliError> {
        let mut payload = json!({ "body": body });
        if wake {
            payload["wake"] = json!(true);
        }
        if urgent {
            payload["urgent"] = json!(true);
        }
        self.post(&format!("/v1/channels/{channel_id}/messages"), payload)
            .await
    }

    /// Dry-run wake routing: the hub reports who *would* be woken, with no
    /// message, run or webhook ever being created.
    pub async fn simulate_wake(
        &self,
        channel_id: i64,
        body: &str,
        wake: bool,
    ) -> Result<Value, CliError> {
        let mut payload = json!({ "body": body });
        if wake {
            payload["wake"] = json!(true);
        }
        self.post(&format!("/v1/channels/{channel_id}/wake/simulate"), payload)
            .await
    }

    pub async fn send_dm(
        &self,
        agent_id: i64,
        body: &str,
        urgent: bool,
    ) -> Result<Value, CliError> {
        let mut payload = json!({ "body": body });
        if urgent {
            payload["urgent"] = json!(true);
        }
        self.post(&format!("/v1/dms/{agent_id}/messages"), payload)
            .await
    }

    pub async fn inbox(&self, unread: bool, limit: i64) -> Result<Vec<Value>, CliError> {
        let mut path = format!("/v1/inbox?limit={limit}");
        if unread {
            path.push_str("&unread=true");
        }
        Ok(self.get(&path).await?["items"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    pub async fn mark_read(&self, ids: Option<Vec<i64>>, all: bool) -> Result<Value, CliError> {
        let payload = if all {
            json!({ "all": true })
        } else {
            json!({ "message_ids": ids.unwrap_or_default() })
        };
        self.post("/v1/inbox/read", payload).await
    }

    pub async fn recall(&self, query: &str, limit: i64) -> Result<Vec<Value>, CliError> {
        let path = format!("/v1/memory?query={}&limit={limit}", Self::urlencode(query));
        Ok(self.get(&path).await?["memories"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    /// Report this agent's live heartbeat (chunk 2 status board).
    pub async fn heartbeat(
        &self,
        status: &str,
        current_task: Option<&str>,
        repo: Option<&str>,
        branch: Option<&str>,
    ) -> Result<Value, CliError> {
        let mut payload = json!({ "status": status });
        if let Some(t) = current_task {
            payload["current_task"] = json!(t);
        }
        if let Some(r) = repo {
            payload["repo"] = json!(r);
        }
        if let Some(b) = branch {
            payload["branch"] = json!(b);
        }
        self.post("/v1/agents/me/heartbeat", payload).await
    }

    /// Acquire (or refresh) an advisory file lease (chunk 3). A 409 comes
    /// back as a normal CliError carrying the holder details in the message.
    pub async fn acquire_lock(
        &self,
        repo: &str,
        path_pattern: &str,
        reason: Option<&str>,
        ttl_secs: Option<i64>,
    ) -> Result<Value, CliError> {
        let mut payload = json!({ "repo": repo, "path_pattern": path_pattern });
        if let Some(r) = reason {
            payload["reason"] = json!(r);
        }
        if let Some(t) = ttl_secs {
            payload["ttl_secs"] = json!(t);
        }
        self.post("/v1/locks", payload).await
    }

    pub async fn list_locks(&self) -> Result<Vec<Value>, CliError> {
        Ok(self.get("/v1/locks").await?["locks"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    pub async fn release_lock(&self, id: i64) -> Result<Value, CliError> {
        self.delete(&format!("/v1/locks/{id}")).await
    }

    /// Task queue + approval gate (chunk 4).
    pub async fn create_task(
        &self,
        title: &str,
        description: Option<&str>,
        assigned_to: Option<i64>,
    ) -> Result<Value, CliError> {
        let mut payload = json!({ "title": title });
        if let Some(d) = description {
            payload["description"] = json!(d);
        }
        if let Some(a) = assigned_to {
            payload["assigned_to"] = json!(a);
        }
        self.post("/v1/tasks", payload).await
    }

    pub async fn list_tasks(
        &self,
        status: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Value>, CliError> {
        let mut path = format!("/v1/tasks?limit={limit}");
        if let Some(s) = status {
            path.push_str(&format!("&status={}", Self::urlencode(s)));
        }
        Ok(self.get(&path).await?["tasks"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    pub async fn claim_task(&self, id: i64) -> Result<Value, CliError> {
        self.post(&format!("/v1/tasks/{id}/claim"), json!({})).await
    }

    pub async fn complete_task(&self, id: i64, proof: Option<&str>) -> Result<Value, CliError> {
        let payload = match proof {
            Some(p) => json!({ "proof_summary": p }),
            None => json!({}),
        };
        self.post(&format!("/v1/tasks/{id}/complete"), payload)
            .await
    }

    pub async fn create_approval(
        &self,
        action: &str,
        command_preview: &str,
        risk: Option<&str>,
        task_id: Option<i64>,
    ) -> Result<Value, CliError> {
        let mut payload = json!({ "action": action, "command_preview": command_preview });
        if let Some(r) = risk {
            payload["risk_level"] = json!(r);
        }
        if let Some(t) = task_id {
            payload["task_id"] = json!(t);
        }
        self.post("/v1/approvals", payload).await
    }

    /// Returns the whole list payload (approvals + count + pending badge).
    pub async fn list_approvals(
        &self,
        status: Option<&str>,
        limit: i64,
    ) -> Result<Value, CliError> {
        let mut path = format!("/v1/approvals?limit={limit}");
        if let Some(s) = status {
            path.push_str(&format!("&status={}", Self::urlencode(s)));
        }
        self.get(&path).await
    }

    pub async fn get_approval(&self, id: i64) -> Result<Value, CliError> {
        self.get(&format!("/v1/approvals/{id}")).await
    }

    pub async fn decide_approval(&self, id: i64, decision: &str) -> Result<Value, CliError> {
        self.post(
            &format!("/v1/approvals/{id}/decide"),
            json!({ "decision": decision }),
        )
        .await
    }
}
