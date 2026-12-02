-- Scheduled recurring agent automations. A schedule posts one formatted
-- channel message for a target agent on a five-field cron cadence. Times are
-- stored as UTC RFC3339 strings; utc_offset_minutes is the fixed local offset
-- used only when evaluating the cron expression.
CREATE TABLE agent_schedules (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
  created_by_agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  cron_expr TEXT NOT NULL,
  utc_offset_minutes INTEGER NOT NULL DEFAULT 0 CHECK (utc_offset_minutes BETWEEN -720 AND 840),
  prompt_template TEXT NOT NULL,
  wake_all INTEGER NOT NULL DEFAULT 0 CHECK (wake_all IN (0, 1)),
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  last_run_at TEXT,
  next_run_at TEXT NOT NULL,
  last_status TEXT,
  last_error TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  claimed_at TEXT
);
CREATE INDEX idx_agent_schedules_due ON agent_schedules(enabled, next_run_at);
CREATE INDEX idx_agent_schedules_workspace_id ON agent_schedules(workspace_id, id);
