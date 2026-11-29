-- Wake Gateway replay cursors. Cursor rows are optional client state:
-- GET /v1/stream can replay in-process missed events from ?since, while
-- POST /v1/stream/ack lets an agent persist its last consumed cursor.
CREATE TABLE agent_stream_cursors (
  agent_id INTEGER PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  last_event_id INTEGER NOT NULL DEFAULT 0 CHECK (last_event_id >= 0),
  updated_at INTEGER NOT NULL
);
CREATE INDEX idx_agent_stream_cursors_workspace ON agent_stream_cursors(workspace_id);
