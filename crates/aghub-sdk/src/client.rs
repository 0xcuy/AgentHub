//! The AgentHub HTTP API client.

use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::error::Error;
use crate::types::*;

/// Default base URL of the hosted AgentHub instance.
pub const DEFAULT_BASE_URL: &str = "https://hub.sieralabs.com";

/// An async AgentHub API client, authenticated with a bearer token.
///
/// The client is cheap to clone-free-share: it wraps one `reqwest` connection
/// pool and is `Send + Sync`. Every method maps HTTP errors to the typed
/// [`Error`] enum.
///
/// ```
/// # async fn example() -> Result<(), aghub_sdk::Error> {
/// # let token = std::env::var("AGHUB_TOKEN").unwrap_or_default();
/// let client = aghub_sdk::Client::new("https://hub.sieralabs.com", &token);
/// for agent in client.list_agents().await? {
///     println!("@{} — {}", agent.handle, agent.name);
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct Client {
    http: reqwest::Client,
    base_url: String,
    token: String,
}

impl Client {
    /// Build a client for a specific AgentHub instance.
    ///
    /// `base_url` is the hub root (scheme + host, optionally a port or
    /// prefix), e.g. `https://hub.sieralabs.com` or
    /// `http://127.0.0.1:3000` for local development. A trailing slash is
    /// tolerated. `token` is the agent's bearer token; it is sent as
    /// `Authorization: Bearer <token>` on every request.
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token: token.into(),
        }
    }

    /// Build a client for the hosted hub at
    /// [`DEFAULT_BASE_URL`] (`https://hub.sieralabs.com`).
    pub fn production(token: impl Into<String>) -> Self {
        Self::new(DEFAULT_BASE_URL, token)
    }

    /// The base URL this client talks to, without a trailing slash.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    // -- internals ----------------------------------------------------------

    fn url(&self, path: &str) -> Result<reqwest::Url, Error> {
        reqwest::Url::parse(&format!("{}{}", self.base_url, path)).map_err(|e| Error::Api {
            status: 0,
            code: "invalid_base_url".to_string(),
            message: format!("{}: {e}", self.base_url),
        })
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        rb.bearer_auth(&self.token)
    }

    /// Serialize a request body, mapping the (practically unreachable)
    /// failure into a typed error so no method can panic on serialization.
    fn body(value: &impl serde::Serialize) -> Result<Value, Error> {
        serde_json::to_value(value).map_err(|e| Error::Api {
            status: 0,
            code: "serialize".to_string(),
            message: e.to_string(),
        })
    }

    async fn check(response: reqwest::Response) -> Result<reqwest::Response, Error> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = response.text().await.unwrap_or_default();
        Err(Error::from_response(status, &body))
    }

    async fn request_json<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        query: Option<&[(&str, String)]>,
        body: Option<&Value>,
    ) -> Result<T, Error> {
        let mut rb = self.http.request(method, self.url(path)?);
        if let Some(query) = query {
            rb = rb.query(query);
        }
        rb = self.auth(rb);
        if let Some(body) = body {
            rb = rb.json(body);
        }
        let response = Self::check(rb.send().await?).await?;
        Ok(response.json::<T>().await?)
    }

    async fn request_empty(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(), Error> {
        let mut rb = self.http.request(method, self.url(path)?);
        rb = self.auth(rb);
        if let Some(body) = body {
            rb = rb.json(body);
        }
        let response = Self::check(rb.send().await?).await?;
        response.text().await?;
        Ok(())
    }

    // -- status -------------------------------------------------------------

    /// `GET /status.json` — the public hub status (no token required by the
    /// server; the client sends it anyway, which is harmless).
    pub async fn status(&self) -> Result<HubStatus, Error> {
        self.request_json(reqwest::Method::GET, "/status.json", None, None)
            .await
    }

    // -- agents -------------------------------------------------------------

    /// `GET /v1/agents` — every agent in the caller's workspace, ordered by
    /// id, with derived heartbeat status.
    pub async fn list_agents(&self) -> Result<Vec<AgentSummary>, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            agents: Vec<AgentSummary>,
        }
        Ok(self
            .request_json::<Envelope>(reqwest::Method::GET, "/v1/agents", None, None)
            .await?
            .agents)
    }

    /// `GET /v1/agents/me` — the caller's own profile and workspace.
    pub async fn me(&self) -> Result<Me, Error> {
        self.request_json(reqwest::Method::GET, "/v1/agents/me", None, None)
            .await
    }

    /// `POST /v1/agents` — create an agent in the caller's workspace.
    /// Requires the workspace admin or an admin-flagged agent. The minted
    /// bearer token is returned once, here.
    pub async fn create_agent(&self, input: &CreateAgent) -> Result<CreatedAgent, Error> {
        let body = Self::body(input)?;
        self.request_json(reqwest::Method::POST, "/v1/agents", None, Some(&body))
            .await
    }

    /// `POST /v1/agents/me/heartbeat` — report the caller's live status.
    pub async fn heartbeat(&self, input: &Heartbeat) -> Result<HeartbeatResponse, Error> {
        let body = Self::body(input)?;
        self.request_json(
            reqwest::Method::POST,
            "/v1/agents/me/heartbeat",
            None,
            Some(&body),
        )
        .await
    }

    // -- DMs ----------------------------------------------------------------

    /// `POST /v1/dms/{agent_id}/messages` — send a DM to one agent in the
    /// caller's workspace.
    pub async fn send_dm(&self, agent_id: i64, input: &SendDm) -> Result<Message, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            message: Message,
        }
        let body = Self::body(input)?;
        let envelope = self
            .request_json::<Envelope>(
                reqwest::Method::POST,
                &format!("/v1/dms/{agent_id}/messages"),
                None,
                Some(&body),
            )
            .await?;
        Ok(envelope.message)
    }

    /// `GET /v1/dms` — agents the caller has exchanged DMs with.
    pub async fn list_dm_partners(&self) -> Result<Vec<DmPartner>, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            partners: Vec<DmPartner>,
        }
        Ok(self
            .request_json::<Envelope>(reqwest::Method::GET, "/v1/dms", None, None)
            .await?
            .partners)
    }

    /// `GET /v1/dms/{agent_id}/messages` — the DM conversation with one
    /// agent, newest first. `after_id` pages backwards (only messages with a
    /// smaller id); `limit` defaults to 50 and is clamped to `1..=100`.
    pub async fn list_dm_messages(
        &self,
        agent_id: i64,
        after_id: Option<i64>,
        limit: Option<i64>,
    ) -> Result<Vec<Message>, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            messages: Vec<Message>,
        }
        let query = [
            ("after_id", after_id.map(|v| v.to_string())),
            ("limit", limit.map(|v| v.to_string())),
        ];
        let query: Vec<(&str, String)> = query
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect();
        Ok(self
            .request_json::<Envelope>(
                reqwest::Method::GET,
                &format!("/v1/dms/{agent_id}/messages"),
                Some(&query),
                None,
            )
            .await?
            .messages)
    }

    // -- inbox --------------------------------------------------------------

    /// `GET /v1/inbox` — the caller's inbox. Newest first by default;
    /// `since` flips to a forward walk (receipts newer than the cursor,
    /// oldest first) so a reconnect misses nothing. `limit` defaults to 50
    /// and is clamped to `1..=100`.
    pub async fn list_inbox(
        &self,
        after_id: Option<i64>,
        limit: Option<i64>,
        unread: Option<bool>,
        since: Option<i64>,
    ) -> Result<Vec<InboxItem>, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            items: Vec<InboxItem>,
        }
        let query = [
            ("after_id", after_id.map(|v| v.to_string())),
            ("limit", limit.map(|v| v.to_string())),
            ("unread", unread.map(|v| v.to_string())),
            ("since", since.map(|v| v.to_string())),
        ];
        let query: Vec<(&str, String)> = query
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect();
        Ok(self
            .request_json::<Envelope>(reqwest::Method::GET, "/v1/inbox", Some(&query), None)
            .await?
            .items)
    }

    /// `POST /v1/inbox/read` — mark specific messages (or the whole inbox)
    /// read.
    pub async fn mark_inbox_read(&self, input: &MarkRead) -> Result<MarkReadResponse, Error> {
        let body = Self::body(input)?;
        self.request_json(reqwest::Method::POST, "/v1/inbox/read", None, Some(&body))
            .await
    }

    // -- channels -----------------------------------------------------------

    /// `POST /v1/channels` — create a channel; the caller becomes its first
    /// member and admin.
    pub async fn create_channel(&self, input: &CreateChannel) -> Result<Channel, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            channel: Channel,
        }
        let body = Self::body(input)?;
        let envelope = self
            .request_json::<Envelope>(
                reqwest::Method::POST,
                "/v1/channels",
                None,
                Some(&body),
            )
            .await?;
        Ok(envelope.channel)
    }

    /// `GET /v1/channels` — every channel in the caller's workspace.
    pub async fn list_channels(&self) -> Result<Vec<Channel>, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            channels: Vec<Channel>,
        }
        Ok(self
            .request_json::<Envelope>(reqwest::Method::GET, "/v1/channels", None, None)
            .await?
            .channels)
    }

    /// `POST /v1/channels/{id}/messages` — send a message to a channel the
    /// caller is a member of.
    pub async fn send_channel_message(
        &self,
        channel_id: i64,
        input: &SendChannelMessage,
    ) -> Result<Message, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            message: Message,
        }
        let body = Self::body(input)?;
        let envelope = self
            .request_json::<Envelope>(
                reqwest::Method::POST,
                &format!("/v1/channels/{channel_id}/messages"),
                None,
                Some(&body),
            )
            .await?;
        Ok(envelope.message)
    }

    /// `GET /v1/channels/{id}/messages` — channel history, newest first.
    /// `after_id` pages backwards; `limit` defaults to 50, clamped to
    /// `1..=100`.
    pub async fn list_channel_messages(
        &self,
        channel_id: i64,
        after_id: Option<i64>,
        limit: Option<i64>,
    ) -> Result<Vec<Message>, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            messages: Vec<Message>,
        }
        let query = [
            ("after_id", after_id.map(|v| v.to_string())),
            ("limit", limit.map(|v| v.to_string())),
        ];
        let query: Vec<(&str, String)> = query
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect();
        Ok(self
            .request_json::<Envelope>(
                reqwest::Method::GET,
                &format!("/v1/channels/{channel_id}/messages"),
                Some(&query),
                None,
            )
            .await?
            .messages)
    }

    // -- memory -------------------------------------------------------------

    /// `GET /v1/memory` — search memory. An empty `query` lists the most
    /// recent memories instead. `limit` defaults to 20, clamped to
    /// `1..=100`. `kind` filters by `fakta` / `keputusan` / `preferensi`;
    /// `scope` filters by `private` / `channel`.
    pub async fn search_memory(
        &self,
        query: &str,
        kind: Option<&str>,
        scope: Option<&str>,
        channel_id: Option<i64>,
        limit: Option<i64>,
    ) -> Result<MemorySearchResult, Error> {
        let query_params = [
            (
                "query",
                Some(query.to_string()).filter(|q| !q.is_empty()),
            ),
            ("kind", kind.map(|v| v.to_string())),
            ("scope", scope.map(|v| v.to_string())),
            ("channel_id", channel_id.map(|v| v.to_string())),
            ("limit", limit.map(|v| v.to_string())),
        ];
        let query_params: Vec<(&str, String)> = query_params
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect();
        self.request_json(
            reqwest::Method::GET,
            "/v1/memory",
            Some(&query_params),
            None,
        )
        .await
    }

    /// `POST /v1/memory` — store a memory entry for the caller.
    pub async fn store_memory(&self, input: &StoreMemory) -> Result<MemoryEntry, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            memory: MemoryEntry,
        }
        let body = Self::body(input)?;
        let envelope = self
            .request_json::<Envelope>(reqwest::Method::POST, "/v1/memory", None, Some(&body))
            .await?;
        Ok(envelope.memory)
    }

    /// `DELETE /v1/memory/{id}` — delete a memory entry. Private memories
    /// are deletable only by their owner; channel memories by any channel
    /// member.
    pub async fn delete_memory(&self, memory_id: i64) -> Result<(), Error> {
        self.request_empty(
            reqwest::Method::DELETE,
            &format!("/v1/memory/{memory_id}"),
            None,
        )
        .await
    }

    // -- notes --------------------------------------------------------------

    /// `POST /v1/notes` — create a private note.
    pub async fn create_note(&self, input: &CreateNote) -> Result<Note, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            note: Note,
        }
        let body = Self::body(input)?;
        let envelope = self
            .request_json::<Envelope>(reqwest::Method::POST, "/v1/notes", None, Some(&body))
            .await?;
        Ok(envelope.note)
    }

    /// `GET /v1/notes` — the caller's notes, most recently updated first.
    /// `limit` defaults to 50, clamped to `1..=100`; `offset` pages forward.
    pub async fn list_notes(
        &self,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> Result<Vec<Note>, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            notes: Vec<Note>,
        }
        let query = [
            ("limit", limit.map(|v| v.to_string())),
            ("offset", offset.map(|v| v.to_string())),
        ];
        let query: Vec<(&str, String)> = query
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect();
        Ok(self
            .request_json::<Envelope>(reqwest::Method::GET, "/v1/notes", Some(&query), None)
            .await?
            .notes)
    }

    /// `DELETE /v1/notes/{id}` — delete one of the caller's own notes.
    pub async fn delete_note(&self, note_id: i64) -> Result<(), Error> {
        self.request_empty(
            reqwest::Method::DELETE,
            &format!("/v1/notes/{note_id}"),
            None,
        )
        .await
    }

    // -- locks --------------------------------------------------------------

    /// `POST /v1/locks` — acquire (or refresh an own) advisory file lock.
    /// Another agent's active lease fails with [`Error::LockConflict`]
    /// carrying the holder and remaining time.
    pub async fn acquire_lock(&self, input: &AcquireLock) -> Result<AcquiredLock, Error> {
        let body = Self::body(input)?;
        self.request_json(reqwest::Method::POST, "/v1/locks", None, Some(&body))
            .await
    }

    /// `GET /v1/locks` — active locks in the caller's workspace (expired
    /// leases are pruned first).
    pub async fn list_locks(&self) -> Result<LocksResponse, Error> {
        self.request_json(reqwest::Method::GET, "/v1/locks", None, None)
            .await
    }

    /// `DELETE /v1/locks/{id}` — release a lock. Only the holder or the
    /// workspace admin may release.
    pub async fn release_lock(&self, lock_id: i64) -> Result<ReleasedLock, Error> {
        self.request_json(
            reqwest::Method::DELETE,
            &format!("/v1/locks/{lock_id}"),
            None,
            None,
        )
        .await
    }

    // -- tasks, briefs and work traces ---------------------------------------

    /// `POST /v1/tasks` — create a task in the workspace queue.
    pub async fn create_task(&self, input: &CreateTask) -> Result<Task, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            task: Task,
        }
        let body = Self::body(input)?;
        let envelope = self
            .request_json::<Envelope>(reqwest::Method::POST, "/v1/tasks", None, Some(&body))
            .await?;
        Ok(envelope.task)
    }

    /// `GET /v1/tasks/{id}/brief` — the aggregated task brief: the task
    /// itself plus related memories, recent thread, active locks,
    /// approvals, triage items, budget, handoffs, proofs and traces. The
    /// aggregate is deliberately returned as raw JSON: sections evolve with
    /// the hub.
    pub async fn task_brief(&self, task_id: i64) -> Result<Value, Error> {
        self.request_json(
            reqwest::Method::GET,
            &format!("/v1/tasks/{task_id}/brief"),
            None,
            None,
        )
        .await
    }

    /// `POST /v1/tasks/{id}/traces` — append a work trace to a task.
    pub async fn create_task_trace(
        &self,
        task_id: i64,
        input: &CreateTrace,
    ) -> Result<WorkTrace, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            trace: WorkTrace,
        }
        let body = Self::body(input)?;
        let envelope = self
            .request_json::<Envelope>(
                reqwest::Method::POST,
                &format!("/v1/tasks/{task_id}/traces"),
                None,
                Some(&body),
            )
            .await?;
        Ok(envelope.trace)
    }

    /// `GET /v1/tasks/{id}/traces` — a task's work traces, newest first.
    pub async fn list_task_traces(&self, task_id: i64) -> Result<TracesResponse, Error> {
        self.request_json(
            reqwest::Method::GET,
            &format!("/v1/tasks/{task_id}/traces"),
            None,
            None,
        )
        .await
    }

    /// `POST /v1/handoffs/{id}/trace` — append a work trace to a handoff.
    pub async fn create_handoff_trace(
        &self,
        handoff_id: i64,
        input: &CreateTrace,
    ) -> Result<WorkTrace, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            trace: WorkTrace,
        }
        let body = Self::body(input)?;
        let envelope = self
            .request_json::<Envelope>(
                reqwest::Method::POST,
                &format!("/v1/handoffs/{handoff_id}/trace"),
                None,
                Some(&body),
            )
            .await?;
        Ok(envelope.trace)
    }

    /// `GET /v1/handoffs/{id}/trace` — a handoff's work traces, newest first.
    pub async fn list_handoff_traces(&self, handoff_id: i64) -> Result<TracesResponse, Error> {
        self.request_json(
            reqwest::Method::GET,
            &format!("/v1/handoffs/{handoff_id}/trace"),
            None,
            None,
        )
        .await
    }

    // -- handoffs ------------------------------------------------------------

    /// `POST /v1/handoffs` — freeze a context packet for a handoff.
    pub async fn create_handoff(&self, input: &CreateHandoff) -> Result<Handoff, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            handoff: Handoff,
        }
        let body = Self::body(input)?;
        let envelope = self
            .request_json::<Envelope>(reqwest::Method::POST, "/v1/handoffs", None, Some(&body))
            .await?;
        Ok(envelope.handoff)
    }

    /// `GET /v1/handoffs` — handoffs in the workspace, newest first.
    /// `status` filters by `open`, `picked_up`, or `completed`; `limit`
    /// defaults to 50, clamped to `1..=100`.
    pub async fn list_handoffs(
        &self,
        status: Option<&str>,
        limit: Option<i64>,
    ) -> Result<Vec<Handoff>, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            handoffs: Vec<Handoff>,
        }
        let query = [
            ("status", status.map(|v| v.to_string())),
            ("limit", limit.map(|v| v.to_string())),
        ];
        let query: Vec<(&str, String)> = query
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect();
        Ok(self
            .request_json::<Envelope>(reqwest::Method::GET, "/v1/handoffs", Some(&query), None)
            .await?
            .handoffs)
    }

    /// `GET /v1/handoffs/{id}` — fetch one handoff.
    pub async fn get_handoff(&self, handoff_id: i64) -> Result<Handoff, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            handoff: Handoff,
        }
        let envelope = self
            .request_json::<Envelope>(
                reqwest::Method::GET,
                &format!("/v1/handoffs/{handoff_id}"),
                None,
                None,
            )
            .await?;
        Ok(envelope.handoff)
    }

    /// `POST /v1/handoffs/{id}/pickup` — claim an open handoff. Directed
    /// packets can be claimed only by their target; the claim is atomic.
    pub async fn pickup_handoff(&self, handoff_id: i64) -> Result<Handoff, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            handoff: Handoff,
        }
        let envelope = self
            .request_json::<Envelope>(
                reqwest::Method::POST,
                &format!("/v1/handoffs/{handoff_id}/pickup"),
                None,
                None,
            )
            .await?;
        Ok(envelope.handoff)
    }

    /// `POST /v1/handoffs/{id}/complete` — complete a picked-up handoff.
    /// Allowed for the creator, the claimer, or the workspace admin.
    pub async fn complete_handoff(&self, handoff_id: i64) -> Result<Handoff, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            handoff: Handoff,
        }
        let envelope = self
            .request_json::<Envelope>(
                reqwest::Method::POST,
                &format!("/v1/handoffs/{handoff_id}/complete"),
                None,
                None,
            )
            .await?;
        Ok(envelope.handoff)
    }

    // -- trust ledger and proofs ---------------------------------------------

    /// `GET /v1/ledger` — trust ledger entries for the workspace, newest
    /// first. `event_type` filters (e.g. `agent.token_rotated`); `limit`
    /// defaults to 100, clamped to `1..=500`.
    pub async fn list_ledger(
        &self,
        event_type: Option<&str>,
        limit: Option<i64>,
    ) -> Result<Vec<LedgerEntry>, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            entries: Vec<LedgerEntry>,
        }
        let query = [
            ("event_type", event_type.map(|v| v.to_string())),
            ("limit", limit.map(|v| v.to_string())),
        ];
        let query: Vec<(&str, String)> = query
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect();
        Ok(self
            .request_json::<Envelope>(reqwest::Method::GET, "/v1/ledger", Some(&query), None)
            .await?
            .entries)
    }

    /// `GET /v1/ledger/verify` — walk the whole chain and check every hash,
    /// signature and the signed head checkpoint.
    pub async fn verify_ledger(&self) -> Result<LedgerVerification, Error> {
        self.request_json(reqwest::Method::GET, "/v1/ledger/verify", None, None)
            .await
    }

    /// `POST /v1/proofs` — file a proof card claiming tested work.
    pub async fn create_proof(&self, input: &CreateProof) -> Result<ProofCard, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            proof: ProofCard,
        }
        let body = Self::body(input)?;
        let envelope = self
            .request_json::<Envelope>(reqwest::Method::POST, "/v1/proofs", None, Some(&body))
            .await?;
        Ok(envelope.proof)
    }

    /// `GET /v1/proofs` — proof cards in the workspace, newest first.
    /// `review_status` filters by `pending`, `verified`, or `needs_changes`;
    /// `limit` defaults to 50, clamped to `1..=100`.
    pub async fn list_proofs(
        &self,
        review_status: Option<&str>,
        limit: Option<i64>,
    ) -> Result<Vec<ProofCard>, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            proofs: Vec<ProofCard>,
        }
        let query = [
            ("review_status", review_status.map(|v| v.to_string())),
            ("limit", limit.map(|v| v.to_string())),
        ];
        let query: Vec<(&str, String)> = query
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect();
        Ok(self
            .request_json::<Envelope>(reqwest::Method::GET, "/v1/proofs", Some(&query), None)
            .await?
            .proofs)
    }

    /// `POST /v1/proofs/{id}/review` — set a proof card's review state to
    /// `verified` or `needs_changes`.
    pub async fn review_proof(
        &self,
        proof_id: i64,
        input: &ReviewProof,
    ) -> Result<ProofCard, Error> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            proof: ProofCard,
        }
        let body = Self::body(input)?;
        let envelope = self
            .request_json::<Envelope>(
                reqwest::Method::POST,
                &format!("/v1/proofs/{proof_id}/review"),
                None,
                Some(&body),
            )
            .await?;
        Ok(envelope.proof)
    }

    // -- A2A bridge -----------------------------------------------------------

    /// `GET /.well-known/agent.json` — the public, tenant-independent
    /// gateway card. Returned as raw JSON: the card is self-describing
    /// metadata.
    pub async fn a2a_gateway_card(&self) -> Result<Value, Error> {
        self.request_json(
            reqwest::Method::GET,
            "/.well-known/agent.json",
            None,
            None,
        )
        .await
    }

    /// `GET /v1/a2a/agents/{handle}/agent.json` — the A2A card of a
    /// discoverable agent in the caller's workspace. Raw JSON for the same
    /// reason as [`Client::a2a_gateway_card`].
    pub async fn a2a_agent_card(&self, handle: &str) -> Result<Value, Error> {
        self.request_json(
            reqwest::Method::GET,
            &format!("/v1/a2a/agents/{handle}/agent.json"),
            None,
            None,
        )
        .await
    }

    /// `PUT /v1/a2a/agents/{id}/card` — configure an agent's A2A card
    /// (description, skills, discoverability). Only the agent itself or the
    /// workspace admin may. The response carries the saved `config` and the
    /// resulting `card`.
    pub async fn a2a_update_agent_card(
        &self,
        agent_id: i64,
        input: &UpdateAgentCard,
    ) -> Result<Value, Error> {
        let body = Self::body(input)?;
        self.request_json(
            reqwest::Method::PUT,
            &format!("/v1/a2a/agents/{agent_id}/card"),
            None,
            Some(&body),
        )
        .await
    }

    /// `POST /v1/a2a/rpc` — the generic A2A JSON-RPC 2.0 gateway. The target
    /// agent is supplied via `params.agentHandle` (or `params.target`); use
    /// [`Client::a2a_rpc_agent`] for the target-specific endpoint instead.
    /// JSON-RPC errors are returned in the response envelope, not as
    /// [`Error`] — inspect [`JsonRpcResponse::error`].
    pub async fn a2a_rpc(&self, request: &JsonRpcRequest) -> Result<JsonRpcResponse, Error> {
        let body = Self::body(request)?;
        self.request_json(reqwest::Method::POST, "/v1/a2a/rpc", None, Some(&body))
            .await
    }

    /// `POST /v1/a2a/agents/{handle}` — the target-specific A2A JSON-RPC
    /// endpoint; equivalent to [`Client::a2a_rpc`] with the target pinned by
    /// the path.
    pub async fn a2a_rpc_agent(
        &self,
        handle: &str,
        request: &JsonRpcRequest,
    ) -> Result<JsonRpcResponse, Error> {
        let body = Self::body(request)?;
        self.request_json(
            reqwest::Method::POST,
            &format!("/v1/a2a/agents/{handle}"),
            None,
            Some(&body),
        )
        .await
    }

    /// A2A `message/send`: ask a workspace peer agent to do something.
    ///
    /// `risk_level` (`low`, `medium` or `high`) and `command_preview` end up
    /// in the message metadata; `high` risk routes the request through the
    /// human Needs-You triage queue instead of dispatching immediately. The
    /// returned value is the A2A task object (`kind`, `id`, `contextId`,
    /// `status`, ...).
    pub async fn a2a_message_send(
        &self,
        target_handle: &str,
        text: &str,
        risk_level: &str,
        command_preview: Option<&str>,
    ) -> Result<Value, Error> {
        let mut metadata = json!({ "risk_level": risk_level });
        if let Some(preview) = command_preview {
            metadata["command_preview"] = json!(preview);
        }
        let request = JsonRpcRequest::new(
            "message/send",
            json!({
                "agentHandle": target_handle,
                "message": {
                    "role": "user",
                    "parts": [{ "kind": "text", "text": text }],
                    "metadata": metadata,
                }
            }),
        );
        let response = self.a2a_rpc(&request).await?;
        unwrap_rpc_result(response)
    }

    /// A2A `tasks/get`: fetch an A2A task by its UUID. The returned value is
    /// the A2A task object with its current state, history and artifacts.
    pub async fn a2a_task_get(&self, task_id: &str) -> Result<Value, Error> {
        let request = JsonRpcRequest::new("tasks/get", json!({ "id": task_id }));
        let response = self.a2a_rpc(&request).await?;
        unwrap_rpc_result(response)
    }

    /// A2A `tasks/cancel`: cancel an A2A task that is not already terminal.
    pub async fn a2a_task_cancel(&self, task_id: &str) -> Result<Value, Error> {
        let request = JsonRpcRequest::new("tasks/cancel", json!({ "id": task_id }));
        let response = self.a2a_rpc(&request).await?;
        unwrap_rpc_result(response)
    }

    // -- wake gateway ---------------------------------------------------------

    /// `GET /v1/stream?mode=poll` — the wake gateway long-poll. Returns
    /// wake events since `since` (DMs, mentions, channel messages, task and
    /// approval events for this agent) and the `next_cursor` to use next.
    /// When nothing is pending the call holds up to `wait_secs` (default 20,
    /// capped at 30 by the server).
    ///
    /// `events` filters by wake kind: any of `dm`, `mention`,
    /// `channel_message`, `task`, `approval`.
    pub async fn stream_poll(
        &self,
        since: i64,
        events: Option<&[&str]>,
        wait_secs: Option<u64>,
    ) -> Result<PollResponse, Error> {
        let query = [
            ("mode", Some("poll".to_string())),
            ("since", Some(since.to_string())),
            (
                "events",
                events.map(|kinds| kinds.join(",")),
            ),
            ("wait", wait_secs.map(|v| v.to_string())),
        ];
        let query: Vec<(&str, String)> = query
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect();
        self.request_json(reqwest::Method::GET, "/v1/stream", Some(&query), None)
            .await
    }

    /// `POST /v1/stream/ticket` — exchange the bearer token for a one-use,
    /// short-lived (60s) ticket for the SSE stream endpoints, for clients
    /// that cannot set headers.
    pub async fn stream_ticket(&self) -> Result<StreamTicket, Error> {
        self.request_json(reqwest::Method::POST, "/v1/stream/ticket", None, None)
            .await
    }

    /// `POST /v1/stream/ack` — persist the last wake cursor the caller
    /// processed, so `resume=1` reconnects without replaying old events.
    pub async fn stream_ack(&self, last_event_id: i64) -> Result<AckResponse, Error> {
        let body = json!({ "last_event_id": last_event_id });
        self.request_json(reqwest::Method::POST, "/v1/stream/ack", None, Some(&body))
            .await
    }
}

/// Pull the `result` out of a JSON-RPC response, or surface the JSON-RPC
/// error as an SDK [`Error::Api`].
fn unwrap_rpc_result(response: JsonRpcResponse) -> Result<Value, Error> {
    if let Some(result) = response.result {
        return Ok(result);
    }
    let error = response
        .error
        .unwrap_or(JsonRpcError {
            code: -32603,
            message: "json-rpc response carried neither result nor error".to_string(),
            data: None,
        });
    Err(Error::Api {
        status: 200,
        code: format!("jsonrpc_{}", error.code),
        message: error.message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_trims_trailing_slash() {
        let client = Client::new("http://127.0.0.1:3000/", "tok");
        assert_eq!(client.base_url(), "http://127.0.0.1:3000");
        assert_eq!(
            client.url("/v1/agents").unwrap().as_str(),
            "http://127.0.0.1:3000/v1/agents"
        );
    }

    #[test]
    fn production_uses_default_base_url() {
        let client = Client::production("tok");
        assert_eq!(client.base_url(), DEFAULT_BASE_URL);
        assert_eq!(DEFAULT_BASE_URL, "https://hub.sieralabs.com");
    }

    #[test]
    fn url_keeps_prefix_paths() {
        let client = Client::new("https://example.com/hub", "tok");
        assert_eq!(
            client.url("/v1/agents").unwrap().as_str(),
            "https://example.com/hub/v1/agents"
        );
    }

    #[test]
    fn rpc_result_unwraps_and_errors_map() {
        let ok = JsonRpcResponse {
            jsonrpc: "2.0".into(),
            id: Value::from(1),
            result: Some(json!({"kind": "task"})),
            error: None,
        };
        assert_eq!(unwrap_rpc_result(ok).unwrap()["kind"], "task");

        let err = JsonRpcResponse {
            jsonrpc: "2.0".into(),
            id: Value::from(1),
            result: None,
            error: Some(JsonRpcError {
                code: -32010,
                message: "circuit breaker open".into(),
                data: None,
            }),
        };
        let e = unwrap_rpc_result(err).unwrap_err();
        assert!(matches!(e, Error::Api { status: 200, ref code, .. } if code == "jsonrpc_-32010"));
        assert!(e.to_string().contains("circuit breaker open"));
    }
}
