use serde::Serialize;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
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
    /// Workspace-wide proof card create/review notification.
    ProofCard {
        workspace_id: i64,
        proof: serde_json::Value,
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
}

impl Events {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self(Arc::new(Inner {
            tx,
            next_id: AtomicU64::new(1),
        }))
    }

    pub fn publish(&self, ev: LiveEvent) {
        // No active subscribers is fine (UI not connected). The id is
        // assigned even with no subscribers so it stays gap-free.
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = self.0.tx.send(Envelope { id, event: ev });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Envelope> {
        self.0.tx.subscribe()
    }
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}
