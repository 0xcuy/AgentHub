-- Risk-tiered triage queue and stale-agent watchdog.
-- Every row is scoped by workspace_id; agents may only read or write rows in
-- their own workspace. Pattern matching is implemented in Rust as a bounded
-- substring/glob matcher (never as a user-supplied regex).
CREATE TABLE triage_rules (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  pattern TEXT NOT NULL,
  decision TEXT NOT NULL CHECK (decision IN ('auto_approve', 'require_human')),
  risk_level TEXT NOT NULL CHECK (risk_level IN ('low', 'medium', 'high')),
  description TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL
);
CREATE INDEX idx_triage_rules_workspace ON triage_rules(workspace_id, id);

CREATE TABLE triage_items (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK (kind IN ('action_approval', 'stale_agent', 'blocker_question')),
  risk_level TEXT NOT NULL CHECK (risk_level IN ('low', 'medium', 'high')),
  title TEXT NOT NULL,
  command_or_context TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL CHECK (status IN ('pending', 'auto_approved', 'approved', 'rejected', 'nudged')),
  decided_by_agent_id INTEGER REFERENCES agents(id) ON DELETE SET NULL,
  decision_note TEXT,
  created_at TEXT NOT NULL,
  decided_at TEXT
);
CREATE INDEX idx_triage_items_workspace_status ON triage_items(workspace_id, status, id);
CREATE INDEX idx_triage_items_agent ON triage_items(agent_id, id);

CREATE TABLE agent_watchdogs (
  agent_id INTEGER PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  state TEXT NOT NULL CHECK (state IN ('active', 'idle', 'stale')),
  current_task TEXT NOT NULL DEFAULT '',
  stale_after_secs INTEGER NOT NULL DEFAULT 600 CHECK (stale_after_secs BETWEEN 60 AND 86400),
  last_pulse_at TEXT NOT NULL,
  last_alerted_at TEXT
);
CREATE INDEX idx_agent_watchdogs_workspace ON agent_watchdogs(workspace_id, state);
