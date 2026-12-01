-- P2: interface & transparency (needs-you queue, reasons, agent queue,
-- context status, editable memory file).
--
-- 1) Approvals and triage items now carry the policy that put an action in
--    front of the human, the human's own note, and the replies the agent
--    suggests so a decision is one tap away.
ALTER TABLE approvals ADD COLUMN matched_policy TEXT;
ALTER TABLE approvals ADD COLUMN decision_note TEXT;
ALTER TABLE approvals ADD COLUMN suggested_replies TEXT NOT NULL DEFAULT '[]';

ALTER TABLE triage_items ADD COLUMN matched_policy TEXT;
ALTER TABLE triage_items ADD COLUMN suggested_replies TEXT NOT NULL DEFAULT '[]';

-- 2) Per-agent work queue with visible states. Items move queued ->
--    processing -> done|failed|cancelled; a paused agent cannot claim.
CREATE TABLE agent_queue (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  created_by_agent_id INTEGER REFERENCES agents(id) ON DELETE SET NULL,
  kind TEXT NOT NULL CHECK (kind IN ('pesan', 'tugas', 'pertanyaan')),
  title TEXT NOT NULL,
  body TEXT NOT NULL DEFAULT '',
  priority INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL CHECK (status IN ('queued', 'processing', 'done', 'failed', 'cancelled')) DEFAULT 'queued',
  attempts INTEGER NOT NULL DEFAULT 0,
  outcome TEXT,
  claimed_at TEXT,
  finished_at TEXT,
  last_error TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX idx_agent_queue_agent_status ON agent_queue(agent_id, status, priority DESC, id);
CREATE INDEX idx_agent_queue_ws_status ON agent_queue(workspace_id, status, id);

CREATE TABLE agent_queue_controls (
  agent_id INTEGER PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  paused INTEGER NOT NULL DEFAULT 0,
  paused_reason TEXT,
  paused_by INTEGER REFERENCES agents(id) ON DELETE SET NULL,
  updated_at TEXT NOT NULL
);

-- 3) Agents report their context window so the hub never guesses: the
--    percentage, the compaction threshold and the last compaction come from
--    the agent itself.
CREATE TABLE agent_context (
  agent_id INTEGER PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  used_tokens INTEGER NOT NULL,
  max_tokens INTEGER NOT NULL,
  compact_at_pct INTEGER NOT NULL DEFAULT 80,
  compactions INTEGER NOT NULL DEFAULT 0,
  last_compacted_at TEXT,
  reported_at TEXT NOT NULL
);
