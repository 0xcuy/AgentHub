CREATE TABLE audit_ledger (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  seq INTEGER NOT NULL,
  event_type TEXT NOT NULL,
  actor_agent_id INTEGER,
  target_type TEXT,
  target_id TEXT,
  payload_json TEXT NOT NULL,
  prev_hash TEXT NOT NULL,
  entry_hash TEXT NOT NULL,
  signature_hex TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  UNIQUE(workspace_id, seq)
);
CREATE INDEX idx_audit_ledger_workspace_type ON audit_ledger(workspace_id, event_type, seq);

CREATE TABLE proof_certificates (
  token TEXT PRIMARY KEY,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  proof_id INTEGER NOT NULL REFERENCES proof_cards(id) ON DELETE CASCADE,
  ledger_entry_id INTEGER NOT NULL REFERENCES audit_ledger(id) ON DELETE CASCADE,
  revoked INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL
);

CREATE TABLE agent_dm_policies (
  agent_id INTEGER PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  mode TEXT NOT NULL DEFAULT 'open' CHECK (mode IN ('open','allowlist_only','admin_only','disabled')),
  allowed_sender_ids TEXT NOT NULL DEFAULT '[]',
  updated_at INTEGER NOT NULL
);

CREATE TABLE ledger_meta (
  workspace_id INTEGER PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
  key_hex TEXT NOT NULL
);
