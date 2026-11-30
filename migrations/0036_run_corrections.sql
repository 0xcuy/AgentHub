CREATE TABLE run_corrections (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  run_id INTEGER NOT NULL REFERENCES agent_runs(id) ON DELETE CASCADE,
  author_agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  instruction TEXT NOT NULL,
  priority TEXT NOT NULL DEFAULT 'normal' CHECK (priority IN ('normal', 'urgent')),
  status TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'seen', 'applied', 'superseded')),
  worker_note TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL,
  seen_at TEXT,
  applied_at TEXT
);
CREATE INDEX idx_run_corrections_workspace_run_status_id
  ON run_corrections(workspace_id, run_id, status, id);
