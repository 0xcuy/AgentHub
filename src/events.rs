use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::broadcast;

/// Live event pushed to subscribers of `GET /v1/inbox/stream` and
/// `GET /v1/stream`.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveEvent {
    InboxMessage {
        agent_id: i64,
        receipt_id: i64,
        message: crate::models::Message,
    },
    Mail {
        agent_id: i64,
        mail: crate::models::MailMessage,
    },
    /// Workspace-scoped operational alert (for example a circuit breaker).
    /// The SSE stream filters it to agents in the same workspace.
    SystemAlert {
        workspace_id: i64,
        agent_id: i64,
        kind: String,
        message: String,
    },
    /// Workspace-wide handoff packet create/pickup/complete notification.
    Handoff {
        workspace_id: i64,
        handoff: serde_json::Value,
    },
    /// Workspace-wide handoff checklist item update notification.
    #[serde(rename = "handoff.item_updated")]
    HandoffItemUpdated {
        workspace_id: i64,
        handoff_id: i64,
        item: serde_json::Value,
        progress: serde_json::Value,
    },
    /// Workspace-wide proof card create/review notification.
    ProofCard {
        workspace_id: i64,
        proof: serde_json::Value,
    },
    /// A generated reply could not be delivered and was preserved for resend.
    #[serde(rename = "reply.delivery_failed")]
    ReplyDeliveryFailed {
        workspace_id: i64,
        dead_letter: serde_json::Value,
    },
    #[serde(rename = "triage.pending")]
    TriagePending {
        workspace_id: i64,
        item: crate::models::TriageItem,
    },
    #[serde(rename = "triage.decision")]
    TriageDecision {
        workspace_id: i64,
        item: crate::models::TriageItem,
    },
    /// Task queue activity: `action` is created | claimed | completed.
    /// Workspace-scoped: every agent in the workspace sees queue movement,
    /// the payload carries `assigned_to` for client-side targeting.
    Task {
        workspace_id: i64,
        task: serde_json::Value,
        action: String,
    },
    /// A risky action was filed for human approval (workspace-scoped).
    ApprovalRequested {
        workspace_id: i64,
        approval: serde_json::Value,
    },
    /// A pending approval was approved or rejected (workspace-scoped).
    ApprovalDecided {
        workspace_id: i64,
        approval: serde_json::Value,
    },
    /// A steering instruction was attached to an active run (workspace-scoped).
    #[serde(rename = "run.correction_queued")]
    RunCorrectionQueued {
        workspace_id: i64,
        correction: serde_json::Value,
    },
    /// The run worker reported a steering instruction applied (workspace-scoped).
    #[serde(rename = "run.correction_applied")]
    RunCorrectionApplied {
        workspace_id: i64,
        correction: serde_json::Value,
    },
    /// Per-agent queue movement or pause/resume (workspace-scoped).
    #[serde(rename = "agent.queue")]
    AgentQueue {
        workspace_id: i64,
        agent_id: i64,
        item: serde_json::Value,
        action: String,
    },
    /// An agent reported its context window usage (workspace-scoped).
    #[serde(rename = "agent.context")]
    AgentContext {
        workspace_id: i64,
        agent_id: i64,
        context: serde_json::Value,
    },
    /// A channel delegation moved: `action` is created | stopped | resumed |
    /// reassigned | archived. Wake-relevant to the owner, the actor and the
    /// workspace admin (see the projection in src/api/stream.rs).
    Delegation {
        workspace_id: i64,
        delegation: serde_json::Value,
        action: String,
    },
}

/// One bus message: a globally unique, monotonically increasing id plus the
/// event itself. The id is what `GET /v1/stream` puts on the wire so CLI
/// consumers can dedup events for the process lifetime.
#[derive(Clone, Debug)]
pub struct Envelope {
    pub id: u64,
    pub event: LiveEvent,
}

#[derive(Clone)]
pub struct Events(Arc<Inner>);

struct Inner {
    tx: broadcast::Sender<Envelope>,
    next_id: AtomicU64,
    /// Set when the bus is backed by SQLite: every id handed out is recorded
    /// so ids keep increasing across restarts instead of restarting at 1.
    db: Option<crate::db::Db>,
    history: std::sync::Mutex<std::collections::VecDeque<Envelope>>,
}

const HISTORY_CAPACITY: usize = 2048;

impl Events {
    pub fn new() -> Self {
        Self::build(None, 1)
    }

    /// Bus whose ids continue from the counter persisted in SQLite. Resume
    /// from `last_id + 1` so events published after a restart always sort
    /// after every cursor a client could have stored.
    pub fn with_db(db: crate::db::Db) -> Self {
        let last = db
            .with(|c| c.query_row("SELECT last_id FROM event_bus_seq WHERE id = 1", [], |r| r.get::<_, i64>(0)))
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "event bus counter unavailable; event ids restart from 1");
                0
            });
        let next = u64::try_from(last).unwrap_or(0).saturating_add(1);
        Self::build(Some(db), next)
    }

    fn build(db: Option<crate::db::Db>, next_id: u64) -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self(Arc::new(Inner {
            tx,
            next_id: AtomicU64::new(next_id),
            db,
            history: std::sync::Mutex::new(std::collections::VecDeque::new()),
        }))
    }

    pub fn publish(&self, ev: LiveEvent) {
        // No active subscribers is fine (UI not connected). The id is
        // assigned even with no subscribers so it stays gap-free.
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        // Persist the id before it is sent. Publish is never called while the
        // caller holds the Db lock, so this cannot deadlock on the connection.
        if let Some(db) = &self.0.db {
            let durable = i64::try_from(id).unwrap_or(i64::MAX);
            if let Err(e) = db.with(|c| {
                c.execute(
                    "UPDATE event_bus_seq SET last_id = ?1 WHERE id = 1 AND last_id < ?1",
                    [durable],
                )
            }) {
                tracing::warn!(event_id = id, error = %e, "event bus counter not persisted");
            }
        }
        let envelope = Envelope { id, event: ev };
        if let Ok(mut history) = self.0.history.lock() {
            history.push_back(envelope.clone());
            while history.len() > HISTORY_CAPACITY {
                history.pop_front();
            }
        }
        let _ = self.0.tx.send(envelope);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Envelope> {
        self.0.tx.subscribe()
    }

    /// Recent envelopes newer than `since`, oldest first. This bounded
    /// in-process replay buffer backs `GET /v1/stream?since=`; cursor rows
    /// are only client bookkeeping and never widen workspace visibility.
    pub fn since(&self, since: u64) -> Vec<Envelope> {
        let Ok(history) = self.0.history.lock() else {
            return Vec::new();
        };
        history.iter().filter(|e| e.id > since).cloned().collect()
    }
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}
