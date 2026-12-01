-- "Connect to a Hub" (onboarding P1): this workspace keeps a bearer token for
-- another AgentHub instance, so the light client page can list that hub's
-- channels and chat there without a second browser tab.
--
-- `token` is the remote agent's bearer token, stored the same way agents'
-- own tokens are stored (plaintext in the same database file). It is never
-- returned by the API: list responses carry metadata only.
CREATE TABLE hub_connections (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id),
  owner_agent_id INTEGER NOT NULL REFERENCES agents(id),
  url TEXT NOT NULL,
  token TEXT NOT NULL,
  label TEXT NOT NULL,
  remote_agent_handle TEXT NOT NULL,
  remote_agent_name TEXT NOT NULL,
  created_at TEXT NOT NULL,
  last_seen_at TEXT,
  last_error TEXT,
  UNIQUE(workspace_id, url, remote_agent_handle)
);

CREATE INDEX idx_hub_connections_workspace ON hub_connections(workspace_id);
