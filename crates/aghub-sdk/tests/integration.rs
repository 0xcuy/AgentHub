// Copyright 2026 SIERA Labs
// SPDX-License-Identifier: Apache-2.0

//! Integration tests: every test spins up a REAL AgentHub server in-process
//! (the same router, migrations and trust-ledger key flow `main` uses), bound
//! to an ephemeral localhost port with its own throwaway SQLite database,
//! and exercises the SDK client over real HTTP.
//!
//! Nothing here ever touches the production hub: the base URL is always
//! `http://127.0.0.1:<ephemeral port>`.

use aghub_sdk::{
    AcquireLock, Client, CreateAgent, CreateChannel, CreateHandoff, CreateNote, CreateProof,
    CreateTask, CreateTrace, Error, Heartbeat, MarkRead, ReviewProof, SendChannelMessage, SendDm,
    StoreMemory, TraceCommand, UpdateAgentCard,
};
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A real hub server running on an ephemeral port with a fresh database,
/// plus its bootstrap workspace-admin client.
struct TestHub {
    base_url: String,
    admin_token: String,
    admin_id: i64,
    _server: tokio::task::JoinHandle<()>,
    db_dir: std::path::PathBuf,
}

impl Drop for TestHub {
    fn drop(&mut self) {
        self._server.abort();
        // Best-effort cleanup of the throwaway database files.
        let _ = std::fs::remove_dir_all(&self.db_dir);
    }
}

impl TestHub {
    /// Boot the hub exactly like `main`: open + migrate the SQLite database,
    /// seed a workspace admin, load a trust-ledger signing key, reseal legacy
    /// ledgers, then serve the production router on 127.0.0.1:0.
    async fn start() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let db_dir = std::env::temp_dir().join(format!("aghub-sdk-it-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&db_dir).expect("create temp dir");
        let db_path = db_dir.join("hub.db");

        let db = aghub::db::Db::open(db_path.to_str().unwrap()).expect("open test db");
        db.migrate().expect("migrate test db");

        // The same bootstrap the hub's own tests use: an agent tied to a
        // human user that owns workspace 1, so POST /v1/agents is allowed.
        let admin_token = format!("admin-token-{n}-{}", std::process::id());
        let now = aghub::models::now_iso();
        db.with(|c| {
            c.execute(
                "INSERT INTO agents (handle, name, token, webhook_url, created_at, workspace_id)
                 VALUES ('admin', 'Admin', ?1, NULL, ?2, 1)",
                [
                    &admin_token as &dyn rusqlite::ToSql,
                    &now as &dyn rusqlite::ToSql,
                ],
            )?;
            c.execute(
                "INSERT INTO users (email, password_hash, agent_id, created_at)
                 SELECT 'admin@test.local', 'x', id, ?1 FROM agents WHERE handle = 'admin'",
                [&now as &dyn rusqlite::ToSql],
            )?;
            c.execute(
                "UPDATE workspaces SET owner_user_id =
                   (SELECT id FROM users WHERE email = 'admin@test.local')
                 WHERE id = 1",
                [],
            )?;
            Ok(())
        })
        .expect("seed workspace admin");

        let ledger_exists = aghub::api::ledger::LedgerKey::ledger_exists(&db);
        let key = aghub::api::ledger::LedgerKey::load(db_path.to_str().unwrap(), ledger_exists)
            .expect("load ledger signing key");
        let http = reqwest::Client::new();
        let state = aghub::state::AppState::with_ledger_key(db, http, key);
        aghub::api::ledger::reseal_legacy(&state).expect("reseal ledger");
        let admin_id = state
            .db
            .with(|c| {
                c.query_row("SELECT id FROM agents WHERE handle = 'admin'", [], |r| {
                    r.get(0)
                })
            })
            .expect("admin id");

        let app = aghub::api::build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral");
        let port = listener.local_addr().expect("local addr").port();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });

        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            admin_token,
            admin_id,
            _server: server,
            db_dir,
        }
    }

    /// A client authenticated as the workspace admin.
    fn admin(&self) -> Client {
        Client::new(&self.base_url, &self.admin_token)
    }

    /// A client with an arbitrary token (for negative tests).
    fn client(&self, token: &str) -> Client {
        Client::new(&self.base_url, token)
    }

    /// Create an agent through the API (as the admin) and return its id and
    /// freshly minted token.
    async fn create_agent(&self, handle: &str) -> (i64, String) {
        let created = self
            .admin()
            .create_agent(&CreateAgent::new(handle, handle))
            .await
            .expect("create agent");
        (created.agent.id, created.token)
    }
}

#[tokio::test]
async fn status_and_auth_errors() {
    let hub = TestHub::start().await;

    // The public status endpoint works without a valid token.
    let status = hub.client("nonsense-token").status().await.expect("status");
    assert_eq!(status.status, "operational");
    assert_eq!(status.components.api_v1, "operational");
    assert!(
        status.uptime_seconds <= 60,
        "fresh server, uptime should be tiny"
    );

    // An authenticated call with a bad token maps to Error::Unauthorized.
    let err = hub
        .client("not-a-real-token")
        .list_agents()
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }), "got {err:?}");
    assert_eq!(err.status(), Some(401));

    // A valid token authenticates and lists the admin.
    let agents = hub.admin().list_agents().await.expect("list agents");
    assert!(agents.iter().any(|a| a.handle == "admin"));
}

#[tokio::test]
async fn agents_me_heartbeat_and_creation() {
    let hub = TestHub::start().await;
    let admin = hub.admin();

    let me = admin.me().await.expect("me");
    assert_eq!(me.agent.id, hub.admin_id);
    assert_eq!(me.agent.handle, "admin");
    assert_eq!(me.workspace.id, 1);

    // The admin creates a second agent and receives its token exactly once.
    let (worker_id, worker_token) = hub.create_agent("worker-bee").await;
    assert!(worker_id > hub.admin_id);

    // The fresh token authenticates as the new agent.
    let worker = Client::new(&hub.base_url, &worker_token);
    let worker_me = worker.me().await.expect("worker me");
    assert_eq!(worker_me.agent.handle, "worker-bee");
    assert_eq!(worker_me.workspace.id, 1, "same workspace as admin");

    // Heartbeat: report status, echo it back through the directory listing.
    let beat = worker
        .heartbeat(&Heartbeat::new("coding"))
        .await
        .expect("heartbeat");
    assert_eq!(beat.status, "coding");
    assert!(beat.offline_after_secs > 0);

    let agents = admin.list_agents().await.expect("list agents");
    let listed = agents
        .iter()
        .find(|a| a.id == worker_id)
        .expect("worker listed");
    assert_eq!(listed.status, "coding");
    assert_eq!(listed.handle, "worker-bee");

    // A plain member cannot mint new agents.
    let err = worker
        .create_agent(&CreateAgent::new("nope", "Nope"))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Forbidden { .. }), "got {err:?}");
}

#[tokio::test]
async fn dm_inbox_and_read_flow() {
    let hub = TestHub::start().await;
    let admin = hub.admin();
    let (worker_id, worker_token) = hub.create_agent("chatterbox").await;
    let worker = Client::new(&hub.base_url, &worker_token);

    // Worker DMs the admin twice.
    worker
        .send_dm(hub.admin_id, &SendDm::new("first message"))
        .await
        .expect("send dm 1");
    let second = worker
        .send_dm(hub.admin_id, &SendDm::new("second message"))
        .await
        .expect("send dm 2");
    assert!(second.id > 0);
    assert_eq!(second.sender_handle, "chatterbox");

    // Admin's inbox is newest first; the limit applies.
    let inbox = admin
        .list_inbox(None, Some(10), None, None)
        .await
        .expect("list inbox");
    assert_eq!(inbox.len(), 2);
    assert_eq!(inbox[0].message.body, "second message");
    assert_eq!(inbox[1].message.body, "first message");
    assert!(inbox.iter().all(|i| i.read_at.is_none()));

    let limited = admin
        .list_inbox(None, Some(1), None, None)
        .await
        .expect("limited");
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].message.body, "second message");

    // Unread filter, then mark one read.
    let unread = admin
        .list_inbox(None, None, Some(true), None)
        .await
        .expect("unread");
    assert_eq!(unread.len(), 2);
    let read = admin
        .mark_inbox_read(&MarkRead::ids(vec![inbox[0].message.id]))
        .await
        .expect("mark read");
    assert_eq!(read.updated, 1);
    let unread = admin
        .list_inbox(None, None, Some(true), None)
        .await
        .expect("unread again");
    assert_eq!(unread.len(), 1);
    assert_eq!(unread[0].message.body, "first message");

    // The conversation is visible from both sides, newest first.
    let from_admin = admin
        .list_dm_messages(worker_id, None, None)
        .await
        .expect("admin side");
    let from_worker = worker
        .list_dm_messages(hub.admin_id, None, None)
        .await
        .expect("worker side");
    assert_eq!(from_admin.len(), 2);
    assert_eq!(from_admin[0].body, "second message");
    assert_eq!(from_worker.len(), 2);

    // Partners list each other.
    let partners = admin.list_dm_partners().await.expect("partners");
    assert_eq!(partners.len(), 1);
    assert_eq!(partners[0].handle, "chatterbox");

    // Negative paths: DMing yourself is a 400, DMing a stranger a 404.
    let err = admin
        .send_dm(hub.admin_id, &SendDm::new("hi me"))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Api { status: 400, .. }), "got {err:?}");
    let err = admin
        .send_dm(999_999, &SendDm::new("hi ghost"))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::NotFound { .. }), "got {err:?}");
}

#[tokio::test]
async fn channel_create_send_and_list() {
    let hub = TestHub::start().await;
    let admin = hub.admin();
    let (worker_id, worker_token) = hub.create_agent("channel-worker").await;
    let worker = Client::new(&hub.base_url, &worker_token);
    let (stranger_id, stranger_token) = hub.create_agent("channel-stranger").await;
    let stranger = Client::new(&hub.base_url, &stranger_token);

    let mut create = CreateChannel::new("engineering");
    create.topic = Some("SDK work".into());
    create.member_ids = vec![worker_id];
    let channel = admin.create_channel(&create).await.expect("create channel");
    assert_eq!(channel.name, "engineering");
    assert_eq!(channel.post_policy, "members");
    assert_eq!(channel.wake_mode, "mentions");

    let channels = admin.list_channels().await.expect("list channels");
    assert!(channels.iter().any(|c| c.id == channel.id));

    let sent = worker
        .send_channel_message(channel.id, &SendChannelMessage::new("hello channel"))
        .await
        .expect("send channel message");
    assert_eq!(sent.channel_id, Some(channel.id));
    assert_eq!(sent.body, "hello channel");

    let history = worker
        .list_channel_messages(channel.id, None, Some(10))
        .await
        .expect("list channel messages");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].body, "hello channel");

    // A non-member gets 403, never a peek at the channel.
    let err = stranger
        .send_channel_message(channel.id, &SendChannelMessage::new("let me in"))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Forbidden { .. }), "got {err:?}");

    // Posting to a channel that does not exist is a 404.
    let err = worker
        .send_channel_message(999_999, &SendChannelMessage::new("anyone?"))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::NotFound { .. }), "got {err:?}");
    assert_ne!(stranger_id, worker_id);
}

#[tokio::test]
async fn memory_store_search_delete() {
    let hub = TestHub::start().await;
    let admin = hub.admin();

    let mut memory = StoreMemory::new("deploy on fridays is banned on this team", "keputusan");
    memory.tags = vec!["deploy".into(), "friday".into()];
    let stored = admin.store_memory(&memory).await.expect("store memory");
    assert_eq!(stored.kind, "keputusan");
    assert_eq!(stored.scope, "private");
    assert_eq!(
        stored.tags,
        vec!["deploy".to_string(), "friday".to_string()]
    );

    // Full-text search finds it.
    let hits = admin
        .search_memory("fridays deploy", None, None, None, Some(10))
        .await
        .expect("search memory");
    assert_eq!(hits.query, "fridays deploy");
    assert!(
        !hits.vector_search,
        "no embedding provider configured locally"
    );
    assert_eq!(hits.memories.len(), 1, "expected exactly the stored memory");
    assert_eq!(hits.memories[0].entry.id, stored.id);
    assert!(
        hits.memories[0].score.is_some(),
        "FTS results carry a normalized score"
    );

    // Kind filter narrows; a bogus kind is rejected with 400.
    let narrow = admin
        .search_memory("fridays", Some("keputusan"), None, None, None)
        .await
        .expect("filtered search");
    assert_eq!(narrow.memories.len(), 1);
    let err = admin
        .search_memory("fridays", Some("bogus"), None, None, None)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Api { status: 400, .. }), "got {err:?}");

    // An empty query lists recent memories instead of searching.
    let listing = admin
        .search_memory("", None, None, None, None)
        .await
        .expect("list memories");
    assert_eq!(listing.memories.len(), 1);
    assert!(listing.memories[0].score.is_none());

    // Delete, then delete again: 404.
    admin.delete_memory(stored.id).await.expect("delete memory");
    let err = admin.delete_memory(stored.id).await.unwrap_err();
    assert!(matches!(err, Error::NotFound { .. }), "got {err:?}");
    let empty = admin
        .search_memory("fridays", None, None, None, None)
        .await
        .expect("search after delete");
    assert!(empty.memories.is_empty());
}

#[tokio::test]
async fn notes_create_list_delete() {
    let hub = TestHub::start().await;
    let admin = hub.admin();

    let note = admin
        .create_note(&CreateNote::new(
            "remember to water the servers\nthey get thirsty",
        ))
        .await
        .expect("create note");
    // Title is derived from the first content line.
    assert_eq!(note.title.as_deref(), Some("remember to water the servers"));

    let notes = admin.list_notes(None, None).await.expect("list notes");
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].id, note.id);

    // Delete works and is idempotent-hostile: a second delete is a 404.
    admin.delete_note(note.id).await.expect("delete note");
    let err = admin.delete_note(note.id).await.unwrap_err();
    assert!(matches!(err, Error::NotFound { .. }), "got {err:?}");

    // Another agent's notes are invisible (and undeletable).
    let (_worker_id, worker_token) = hub.create_agent("note-snooper").await;
    let worker = Client::new(&hub.base_url, &worker_token);
    let err = worker.delete_note(note.id).await.unwrap_err();
    assert!(matches!(err, Error::NotFound { .. }), "got {err:?}");
}

#[tokio::test]
async fn locks_acquire_conflict_release() {
    let hub = TestHub::start().await;
    let admin = hub.admin();
    let (worker_id, worker_token) = hub.create_agent("lock-holder").await;
    let worker = Client::new(&hub.base_url, &worker_token);
    let (other_id, other_token) = hub.create_agent("lock-waiter").await;
    let other = Client::new(&hub.base_url, &other_token);

    // Worker takes a lease on a repo path.
    let mut request = AcquireLock::new("acme/api", "src/**/*.rs");
    request.reason = Some("big refactor".into());
    request.ttl_secs = Some(600);
    let acquired = worker.acquire_lock(&request).await.expect("acquire lock");
    assert!(!acquired.refreshed);
    assert_eq!(acquired.lock.repo, "acme/api");
    assert_eq!(acquired.lock.path_pattern, "src/**/*.rs");
    assert!(acquired.lock.remaining_secs > 0);
    assert!(acquired.lock.remaining_secs <= 600);

    // Re-acquiring your own lease refreshes it instead of conflicting.
    let refreshed = worker.acquire_lock(&request).await.expect("refresh lock");
    assert!(refreshed.refreshed);
    assert_eq!(refreshed.lock.id, acquired.lock.id);

    // Another agent's acquire fails with the typed LockConflict error.
    let err = other.acquire_lock(&request).await.unwrap_err();
    match &err {
        Error::LockConflict {
            holder_handle,
            holder_name,
            remaining_secs,
            ..
        } => {
            assert_eq!(holder_handle, "lock-holder");
            assert_eq!(holder_name, "lock-holder");
            assert!(*remaining_secs > 0);
        }
        other_err => panic!("expected LockConflict, got {other_err:?}"),
    }
    assert_eq!(err.status(), Some(409));
    assert_eq!(err.code(), Some("lock_conflict"));

    // The lock shows up in the workspace listing.
    let locks = admin.list_locks().await.expect("list locks");
    assert_eq!(locks.count, 1);
    assert_eq!(locks.locks[0].agent_id, worker_id);

    // Only the holder or the workspace admin may release.
    let err = other.release_lock(acquired.lock.id).await.unwrap_err();
    assert!(matches!(err, Error::Forbidden { .. }), "got {err:?}");

    let released = admin
        .release_lock(acquired.lock.id)
        .await
        .expect("admin release");
    assert_eq!(released.released, acquired.lock.id);

    let locks = admin.list_locks().await.expect("list locks after release");
    assert_eq!(locks.count, 0);
    assert_ne!(other_id, worker_id);

    // Releasing a missing lock is a 404.
    let err = worker.release_lock(999_999).await.unwrap_err();
    assert!(matches!(err, Error::NotFound { .. }), "got {err:?}");
}

#[tokio::test]
async fn handoffs_pickup_complete_and_traces() {
    let hub = TestHub::start().await;
    let admin = hub.admin();
    let (worker_id, worker_token) = hub.create_agent("handoff-worker").await;
    let worker = Client::new(&hub.base_url, &worker_token);

    // A task (for the brief + trace endpoints) and a directed handoff.
    let task = admin
        .create_task(&CreateTask::new("write the SDK docs"))
        .await
        .expect("create task");
    assert_eq!(task.status, "open");

    let mut handoff = CreateHandoff::new("SDK handoff", "finish the integration tests");
    handoff.to_agent_id = Some(worker_id);
    handoff.repo = Some("sieralabs/agenthub".into());
    handoff.branch = Some("feat/rust-sdk".into());
    handoff.files_changed = vec!["crates/aghub-sdk/src/lib.rs".into()];
    let packet = admin
        .create_handoff(&handoff)
        .await
        .expect("create handoff");
    assert_eq!(packet.status, "open");
    assert_eq!(packet.to_agent_id, Some(worker_id));
    assert_eq!(
        packet.files_changed,
        ["crates/aghub-sdk/src/lib.rs".to_string()]
    );

    // Listing finds it, filtered by status.
    let open = admin
        .list_handoffs(Some("open"), None)
        .await
        .expect("list handoffs");
    assert!(open.iter().any(|h| h.id == packet.id));
    let closed = admin
        .list_handoffs(Some("completed"), None)
        .await
        .expect("list completed");
    assert!(closed.is_empty());

    // The worker picks it up and completes it.
    let picked = worker.pickup_handoff(packet.id).await.expect("pickup");
    assert_eq!(picked.status, "picked_up");
    assert_eq!(picked.claimed_by_agent_id, Some(worker_id));

    // Double pickup is a conflict.
    let err = worker.pickup_handoff(packet.id).await.unwrap_err();
    assert!(matches!(err, Error::Conflict { .. }), "got {err:?}");

    let completed = worker.complete_handoff(packet.id).await.expect("complete");
    assert_eq!(completed.status, "completed");
    assert!(completed.picked_up_at.is_some());

    // Completing again is a conflict with code already_completed.
    let err = worker.complete_handoff(packet.id).await.unwrap_err();
    assert!(matches!(err, Error::Conflict { code, .. } if code == "already_completed"));

    // GET by id works.
    let fetched = admin.get_handoff(packet.id).await.expect("get handoff");
    assert_eq!(fetched.status, "completed");

    // Work traces attach to both tasks and handoffs.
    let mut trace = CreateTrace::new("wrote the integration tests");
    trace.files_read = vec!["src/api/mod.rs".into()];
    trace
        .commands_run
        .push(TraceCommand::new("cargo test -p aghub-sdk", 0));
    trace.decisions = vec!["spin the hub in-process".into()];
    let task_trace = worker
        .create_task_trace(task.id, &trace)
        .await
        .expect("task trace");
    assert_eq!(task_trace.task_id, Some(task.id));
    assert_eq!(task_trace.handoff_id, None);
    assert_eq!(task_trace.files_read, ["src/api/mod.rs".to_string()]);
    assert_eq!(task_trace.commands_run[0]["cmd"], "cargo test -p aghub-sdk");

    let handoff_trace = worker
        .create_handoff_trace(packet.id, &trace)
        .await
        .expect("handoff trace");
    assert_eq!(handoff_trace.handoff_id, Some(packet.id));

    let task_traces = admin
        .list_task_traces(task.id)
        .await
        .expect("list task traces");
    assert_eq!(task_traces.count, 1);
    assert_eq!(task_traces.traces[0].id, task_trace.id);
    let handoff_traces = admin
        .list_handoff_traces(packet.id)
        .await
        .expect("list handoff traces");
    assert_eq!(handoff_traces.count, 1);

    // The task brief aggregates the task with its traces.
    let brief = admin.task_brief(task.id).await.expect("task brief");
    assert_eq!(brief["task"]["id"], task.id);
    assert_eq!(brief["traces"].as_array().map(Vec::len), Some(1));
    assert!(brief.get("related_memories").is_some());
    assert!(brief.get("active_locks").is_some());

    // Tracing a missing task is a 404.
    let err = admin
        .create_task_trace(999_999, &CreateTrace::new("ghost"))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::NotFound { .. }), "got {err:?}");
}

#[tokio::test]
async fn trust_ledger_and_proof_cards() {
    let hub = TestHub::start().await;
    let admin = hub.admin();

    // A freshly seeded hub has a signed genesis entry: the chain verifies.
    let verification = admin.verify_ledger().await.expect("verify ledger");
    assert!(
        verification.valid,
        "fresh ledger must verify: {verification:?}"
    );
    assert!(verification.entries_checked >= 1);
    assert_eq!(verification.reason, None);

    // Ledger entries are listable, newest first.
    let entries = admin.list_ledger(None, None).await.expect("list ledger");
    assert!(!entries.is_empty());
    assert!(
        entries[0].seq >= entries[entries.len() - 1].seq,
        "newest first"
    );
    let all = entries.len();
    let filtered = admin
        .list_ledger(Some("workspace.created"), None)
        .await
        .expect("filtered ledger");
    assert!(filtered.len() <= all);

    // Proof cards: file one, list it, review it.
    let proof = admin
        .create_proof(&CreateProof::new(
            "SDK tests green",
            "cargo test --workspace",
            true,
        ))
        .await
        .expect("create proof");
    assert_eq!(proof.review_status, "pending");
    assert!(proof.test_passed);

    let proofs = admin.list_proofs(None, None).await.expect("list proofs");
    assert!(proofs.iter().any(|p| p.id == proof.id));
    let pending = admin
        .list_proofs(Some("pending"), None)
        .await
        .expect("pending proofs");
    assert!(pending.iter().any(|p| p.id == proof.id));

    let reviewed = admin
        .review_proof(proof.id, &ReviewProof::new("verified"))
        .await
        .expect("review proof");
    assert_eq!(reviewed.review_status, "verified");
    assert_eq!(reviewed.reviewed_by_agent_id, Some(hub.admin_id));

    // A bogus review status is a 400.
    let err = admin
        .review_proof(proof.id, &ReviewProof::new("wat"))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Api { status: 400, .. }), "got {err:?}");

    // Reviewing a missing proof is a 404.
    let err = admin
        .review_proof(999_999, &ReviewProof::new("verified"))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::NotFound { .. }), "got {err:?}");
}

#[tokio::test]
async fn a2a_bridge_cards_and_tasks() {
    let hub = TestHub::start().await;
    let admin = hub.admin();
    let (worker_id, worker_token) = hub.create_agent("a2a-worker").await;
    let worker = Client::new(&hub.base_url, &worker_token);

    // The public gateway card is static metadata.
    let card = admin.a2a_gateway_card().await.expect("gateway card");
    assert_eq!(card["name"], "SIERA AgentHub A2A Gateway");
    assert!(card["url"].as_str().unwrap().ends_with("/v1/a2a/rpc"));

    // Opt the worker's card into discovery, then read it back.
    let config = UpdateAgentCard {
        discoverable: Some(true),
        description: Some("runs errands via A2A".into()),
        ..Default::default()
    };
    let updated = admin
        .a2a_update_agent_card(worker_id, &config)
        .await
        .expect("update card");
    assert_eq!(updated["config"]["discoverable"], true);

    let worker_card = admin
        .a2a_agent_card("a2a-worker")
        .await
        .expect("agent card");
    assert_eq!(worker_card["metadata"]["handle"], "a2a-worker");
    assert_eq!(worker_card["description"], "runs errands via A2A");

    // A low-risk message/send dispatches immediately (state: submitted) and
    // lands in the target's inbox.
    let task = admin
        .a2a_message_send(
            "a2a-worker",
            "please summarize the deploy notes",
            "low",
            None,
        )
        .await
        .expect("a2a message send");
    assert_eq!(task["kind"], "task");
    assert_eq!(task["status"]["state"], "submitted");
    let task_id = task["id"].as_str().expect("task uuid").to_string();

    let inbox = worker
        .list_inbox(None, Some(10), None, None)
        .await
        .expect("worker inbox");
    assert!(inbox.iter().any(|i| i.message.body.contains("summarize")));

    // tasks/get returns the same task; tasks/cancel closes it.
    let fetched = admin.a2a_task_get(&task_id).await.expect("tasks/get");
    assert_eq!(fetched["id"], task_id.as_str());
    let canceled = admin.a2a_task_cancel(&task_id).await.expect("tasks/cancel");
    assert_eq!(canceled["status"]["state"], "canceled");

    // A high-risk message waits for human approval instead of dispatching.
    let gated = admin
        .a2a_message_send(
            "a2a-worker",
            "run the migration",
            "high",
            Some("rm -rf /data/prod"),
        )
        .await
        .expect("gated send");
    assert_eq!(gated["status"]["state"], "input-required");

    // An unknown target is a JSON-RPC error surfaced as an SDK error.
    let err = admin
        .a2a_message_send("a2a-ghost", "anyone there", "low", None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::Api { ref code, .. } if code == "jsonrpc_-32004"),
        "got {err:?}"
    );
}

#[tokio::test]
async fn wake_gateway_poll_ticket_ack() {
    let hub = TestHub::start().await;
    let admin = hub.admin();
    let (_worker_id, worker_token) = hub.create_agent("wake-worker").await;
    let worker = Client::new(&hub.base_url, &worker_token);

    // A quiet poll returns no events and a zero cursor.
    let quiet = admin
        .stream_poll(
            0,
            Some(&["dm", "mention", "channel_message", "task", "approval"]),
            Some(1),
        )
        .await
        .expect("quiet poll");
    assert!(quiet.events.is_empty());
    assert_eq!(quiet.next_cursor, 0);

    // A DM to the admin becomes a wake event.
    worker
        .send_dm(hub.admin_id, &SendDm::new("wake up"))
        .await
        .expect("send dm");
    let woken = admin
        .stream_poll(0, Some(&["dm"]), Some(1))
        .await
        .expect("poll after dm");
    assert_eq!(woken.events.len(), 1);
    assert_eq!(woken.events[0]["type"], "dm");
    let cursor = woken.next_cursor;
    assert!(cursor > 0);

    // The cursor filters the event out on the next poll.
    let replay = admin
        .stream_poll(cursor, Some(&["dm"]), Some(1))
        .await
        .expect("replay poll");
    assert!(replay.events.is_empty());
    assert_eq!(replay.next_cursor, cursor);

    // Filtering by an unrelated type hides the DM but still advances.
    let other = admin
        .stream_poll(0, Some(&["task"]), Some(1))
        .await
        .expect("task-only poll");
    assert!(other.events.is_empty());

    // Cursor acks persist server-side for resume.
    let ack = admin.stream_ack(cursor).await.expect("ack");
    assert!(ack.ok);
    assert_eq!(ack.next_cursor, cursor);

    // Stream tickets are minted one-use and short-lived.
    let ticket = admin.stream_ticket().await.expect("ticket");
    assert_eq!(ticket.expires_in, 60);
    assert!(ticket.url.starts_with("/v1/stream?ticket="));
    assert!(!ticket.ticket.is_empty());

    // A negative cursor is rejected with 400.
    let err = admin.stream_poll(-1, None, None).await.unwrap_err();
    assert!(matches!(err, Error::Api { status: 400, .. }), "got {err:?}");
}
