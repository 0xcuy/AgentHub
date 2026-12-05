-- Workspace-wide memories: a third scope, 'shared', visible to every agent
-- in the owning workspace. SQLite cannot widen a CHECK constraint with
-- ALTER TABLE, so the table is rebuilt preserving every id. The rebuild is
-- atomic (BEGIN ... COMMIT) and mirrors 0006_workspaces.sql: Db::migrate
-- runs this file with execute_batch, and a crash between DROP TABLE and the
-- RENAME would leave the database unmigratable. PRAGMA foreign_keys stays
-- outside the transaction (inside one it is a no-op) so dropping the table
-- does not cascade into memory_embeddings.
PRAGMA foreign_keys = OFF;

BEGIN;

CREATE TABLE memories_new (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  scope TEXT NOT NULL DEFAULT 'private' CHECK (scope IN ('private', 'channel', 'shared')),
  channel_id INTEGER REFERENCES channels(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK (kind IN ('fakta', 'keputusan', 'preferensi')),
  content TEXT NOT NULL,
  tags TEXT NOT NULL DEFAULT '[]',
  source_message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
  source_channel_id INTEGER REFERENCES channels(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL,
  workspace_id INTEGER NOT NULL DEFAULT 1
);

INSERT INTO memories_new (
  id, agent_id, scope, channel_id, kind, content, tags,
  source_message_id, source_channel_id, created_at, workspace_id
)
SELECT
  id, agent_id, scope, channel_id, kind, content, tags,
  source_message_id, source_channel_id, created_at, workspace_id
FROM memories;

-- Keep the AUTOINCREMENT high-water mark even if the newest memories were
-- deleted: copying only live rows would reset sqlite_sequence to the
-- highest surviving ID, letting a new memory reuse a deleted ID (and a
-- retried delete by that ID would then remove the wrong memory).
INSERT INTO sqlite_sequence(name, seq)
SELECT 'memories_new', seq FROM sqlite_sequence WHERE name = 'memories'
  AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'memories_new');
UPDATE sqlite_sequence
SET seq = MAX(seq, COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'memories'), 0))
WHERE name = 'memories_new';

DROP TABLE memories;
ALTER TABLE memories_new RENAME TO memories;

CREATE INDEX idx_memories_agent ON memories(agent_id, id);
CREATE INDEX idx_memories_channel ON memories(channel_id) WHERE scope = 'channel';
CREATE INDEX idx_memories_shared ON memories(workspace_id) WHERE scope = 'shared';

COMMIT;

PRAGMA foreign_keys = ON;
