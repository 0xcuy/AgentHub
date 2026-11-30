-- Dead-letter storage for generated replies whose original delivery target
-- failed. The reply body is the expensive artifact: it must survive target
-- lookup/policy failures so an operator can resend it without another run.
CREATE TABLE reply_dead_letters (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  source_agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  run_id INTEGER REFERENCES agent_runs(id) ON DELETE SET NULL,
  intended_target_type TEXT NOT NULL CHECK (intended_target_type IN ('dm', 'channel')),
  intended_target_raw TEXT NOT NULL,
  failure_code TEXT NOT NULL,
  failure_reason TEXT NOT NULL,
  reply_body TEXT NOT NULL,
  reply_to_id INTEGER,
  metadata_json TEXT NOT NULL DEFAULT '{}',
  status TEXT NOT NULL DEFAULT 'pending_resend' CHECK (status IN ('pending_resend', 'resent', 'discarded')),
  resent_target_type TEXT CHECK (resent_target_type IN ('dm', 'channel')),
  resent_target_id INTEGER,
  resent_message_id INTEGER,
  resent_by_agent_id INTEGER REFERENCES agents(id) ON DELETE SET NULL,
  resend_count INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  resent_at TEXT
);
CREATE INDEX idx_reply_dead_letters_ws_status ON reply_dead_letters(workspace_id, status, id);
