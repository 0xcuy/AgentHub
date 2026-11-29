-- Agent2Agent (A2A) bridge discovery configuration and task state.
-- Both tables are workspace-scoped. A2A uses integer Unix timestamps here
-- because the bridge's state machine is machine-facing; API responses format
-- them as RFC3339 timestamps.
CREATE TABLE a2a_agent_configs (
    agent_id INTEGER PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
    workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    discoverable INTEGER NOT NULL DEFAULT 0 CHECK (discoverable IN (0, 1)),
    description TEXT NOT NULL DEFAULT '',
    skills_json TEXT NOT NULL DEFAULT '[]',
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_a2a_agent_configs_workspace ON a2a_agent_configs(workspace_id, discoverable);

CREATE TABLE a2a_tasks (
    id TEXT PRIMARY KEY,
    workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    target_agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    caller_agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    hub_task_id INTEGER REFERENCES tasks(id) ON DELETE SET NULL,
    dm_message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
    context_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('submitted', 'working', 'input-required', 'completed', 'failed', 'canceled')),
    triage_item_id INTEGER REFERENCES triage_items(id) ON DELETE SET NULL,
    push_webhook_url TEXT,
    push_auth_token TEXT,
    artifacts_json TEXT NOT NULL DEFAULT '[]',
    -- Original A2A text input. Needed so a human-approved input-required task
    -- can be dispatched later without changing the caller's message.
    request_text TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_a2a_tasks_workspace_state ON a2a_tasks(workspace_id, state, updated_at);
CREATE INDEX idx_a2a_tasks_caller ON a2a_tasks(caller_agent_id, updated_at);
CREATE INDEX idx_a2a_tasks_target ON a2a_tasks(target_agent_id, updated_at);
CREATE INDEX idx_a2a_tasks_hub_task ON a2a_tasks(hub_task_id);
CREATE INDEX idx_a2a_tasks_triage ON a2a_tasks(triage_item_id);
