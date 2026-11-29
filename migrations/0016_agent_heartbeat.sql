-- Live agent heartbeat: agents POST /v1/agents/me/heartbeat periodically
-- (or via `aghub heartbeat` / the hub_heartbeat MCP tool) with a status of
-- idle | coding | blocked | waiting_approval plus the current task, repo and
-- branch. NULL columns mean "never reported" and derive to 'offline' at
-- read time together with stale last_seen_at (older than 300s), so no
-- sweeper job is needed.
ALTER TABLE agents ADD COLUMN heartbeat_status TEXT;
ALTER TABLE agents ADD COLUMN current_task TEXT;
ALTER TABLE agents ADD COLUMN repo TEXT;
ALTER TABLE agents ADD COLUMN branch TEXT;
ALTER TABLE agents ADD COLUMN last_seen_at TEXT;

CREATE INDEX idx_agents_heartbeat ON agents(workspace_id, last_seen_at);
