-- Per-agent usage metering and circuit-breaker policy. Costs are workspace
-- scoped everywhere; the breaker state lives beside the owning agent so one
-- workspace can never inspect or trip another workspace's agent.
CREATE TABLE agent_usage_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id),
  agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  run_id INTEGER REFERENCES agent_runs(id) ON DELETE SET NULL,
  model TEXT NOT NULL,
  input_tokens INTEGER NOT NULL DEFAULT 0 CHECK (input_tokens >= 0),
  output_tokens INTEGER NOT NULL DEFAULT 0 CHECK (output_tokens >= 0),
  cached_tokens INTEGER NOT NULL DEFAULT 0 CHECK (cached_tokens >= 0),
  cost_usd REAL NOT NULL DEFAULT 0 CHECK (cost_usd >= 0),
  step_name TEXT NOT NULL DEFAULT '',
  error_signature TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX idx_usage_events_agent_time ON agent_usage_events(agent_id, id);
CREATE INDEX idx_usage_events_workspace_time ON agent_usage_events(workspace_id, created_at);
CREATE INDEX idx_usage_events_workspace_model ON agent_usage_events(workspace_id, model);

CREATE TABLE agent_guard_policies (
  agent_id INTEGER PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id),
  -- NULL means no daily dollar cap. A zero budget is valid and means any
  -- positive-cost report trips the breaker.
  daily_budget_usd REAL CHECK (daily_budget_usd IS NULL OR daily_budget_usd >= 0),
  max_repeated_errors INTEGER NOT NULL DEFAULT 3 CHECK (max_repeated_errors >= 1),
  circuit_state TEXT NOT NULL DEFAULT 'closed' CHECK (circuit_state IN ('closed', 'open')),
  tripped_reason TEXT CHECK (tripped_reason IS NULL OR tripped_reason IN ('budget_exceeded', 'repeated_error_loop')),
  tripped_at TEXT,
  -- Unblocking records reset_at. Consecutive-error counting starts after it
  -- so the first post-unblock failure cannot immediately re-trip the breaker.
  reset_at TEXT,
  updated_at TEXT NOT NULL
);
CREATE INDEX idx_guard_policies_workspace ON agent_guard_policies(workspace_id, circuit_state);
