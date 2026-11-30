-- Required-item checklists for frozen context handoffs. Items are scoped to
-- the handoff's workspace and cascade away with the packet.
CREATE TABLE handoff_items (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  handoff_id INTEGER NOT NULL REFERENCES handoffs(id) ON DELETE CASCADE,
  item_key TEXT NOT NULL,
  position INTEGER NOT NULL,
  title TEXT NOT NULL,
  input_ref TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'in_progress', 'done', 'skipped', 'failed')),
  result_summary TEXT NOT NULL DEFAULT '',
  skip_reason TEXT NOT NULL DEFAULT '',
  updated_by_agent_id INTEGER REFERENCES agents(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  UNIQUE(handoff_id, item_key)
);
CREATE INDEX idx_handoff_items_workspace_handoff_position
  ON handoff_items(workspace_id, handoff_id, position);
