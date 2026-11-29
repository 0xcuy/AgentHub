-- Task queue + human approval gate (chunk 4).
--
-- tasks: workspace-scoped work items. Claiming is an atomic SQLite UPDATE
-- ... WHERE status = 'open' RETURNING, so two agents racing on one task
-- yield exactly one winner (the loser gets 409).
-- statuses: open | claimed | blocked | done
--
-- approvals: risky-action gate. Agents file an approval request (action +
-- command_preview + risk_level); only the workspace admin (the human
-- owner's agent) may approve/reject.
-- statuses: pending | approved | rejected
CREATE TABLE tasks (
    id INTEGER PRIMARY KEY,
    workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    description TEXT,
    status TEXT NOT NULL DEFAULT 'open',
    assigned_to INTEGER REFERENCES agents(id),
    created_by INTEGER NOT NULL REFERENCES agents(id),
    proof_summary TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX idx_tasks_ws_status ON tasks(workspace_id, status, id);

CREATE TABLE approvals (
    id INTEGER PRIMARY KEY,
    workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    agent_id INTEGER NOT NULL REFERENCES agents(id),
    task_id INTEGER REFERENCES tasks(id),
    action TEXT NOT NULL,
    command_preview TEXT NOT NULL,
    risk_level TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    decided_by INTEGER REFERENCES agents(id),
    decided_at TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_approvals_ws_status ON approvals(workspace_id, status, id);
