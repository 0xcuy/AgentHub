-- Frozen context handoff packets and verification proof cards.
-- Both tables are workspace-scoped: every read/write in the API includes the
-- caller's workspace_id, so rows in another workspace are indistinguishable
-- from missing rows.
CREATE TABLE handoffs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  from_agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  to_agent_id INTEGER REFERENCES agents(id) ON DELETE SET NULL,
  claimed_by_agent_id INTEGER REFERENCES agents(id) ON DELETE SET NULL,
  status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'picked_up', 'completed')),
  title TEXT NOT NULL,
  goal TEXT NOT NULL,
  repo TEXT NOT NULL DEFAULT '',
  branch TEXT NOT NULL DEFAULT '',
  worktree_path TEXT NOT NULL DEFAULT '',
  files_changed TEXT NOT NULL DEFAULT '[]',
  tests_status TEXT NOT NULL DEFAULT '',
  blockers TEXT NOT NULL DEFAULT '',
  next_step TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL,
  picked_up_at TEXT
);
CREATE INDEX idx_handoffs_workspace_status_id ON handoffs(workspace_id, status, id);
CREATE INDEX idx_handoffs_workspace_created ON handoffs(workspace_id, created_at);

CREATE TABLE proof_cards (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  handoff_id INTEGER REFERENCES handoffs(id) ON DELETE SET NULL,
  title TEXT NOT NULL,
  repo TEXT NOT NULL DEFAULT '',
  branch TEXT NOT NULL DEFAULT '',
  commit_sha TEXT NOT NULL DEFAULT '',
  diff_stat TEXT NOT NULL DEFAULT '',
  files_touched TEXT NOT NULL DEFAULT '[]',
  test_command TEXT NOT NULL,
  test_passed INTEGER NOT NULL,
  test_output_excerpt TEXT NOT NULL DEFAULT '',
  review_status TEXT NOT NULL DEFAULT 'pending' CHECK (review_status IN ('pending', 'verified', 'needs_changes')),
  reviewed_by_agent_id INTEGER REFERENCES agents(id) ON DELETE SET NULL,
  review_note TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL,
  reviewed_at TEXT
);
CREATE INDEX idx_proof_cards_workspace_review_id ON proof_cards(workspace_id, review_status, id);
CREATE INDEX idx_proof_cards_workspace_created ON proof_cards(workspace_id, created_at);
CREATE INDEX idx_proof_cards_handoff ON proof_cards(handoff_id);
