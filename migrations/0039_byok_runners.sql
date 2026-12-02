-- Built-in BYOK cloud runners. Workspace admins store their own LLM keys
-- here; application code encrypts `encrypted_api_key` before insertion and
-- never returns it (nor a plaintext key) through any API or export.
CREATE TABLE workspace_llm_providers (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  provider TEXT NOT NULL CHECK (provider IN ('openai', 'anthropic', 'gemini', 'openrouter', 'custom')),
  label TEXT NOT NULL,
  base_url TEXT,
  encrypted_api_key TEXT NOT NULL,
  key_hint TEXT NOT NULL,
  default_model TEXT NOT NULL,
  is_active INTEGER NOT NULL DEFAULT 1,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX idx_workspace_llm_providers_ws_active
  ON workspace_llm_providers(workspace_id, is_active, id);

ALTER TABLE agents ADD COLUMN runner_mode TEXT NOT NULL DEFAULT 'external';
ALTER TABLE agents ADD COLUMN provider_id INTEGER REFERENCES workspace_llm_providers(id) ON DELETE SET NULL;
ALTER TABLE agents ADD COLUMN model TEXT;
ALTER TABLE agents ADD COLUMN system_prompt TEXT;
CREATE INDEX idx_agents_runner_mode ON agents(workspace_id, runner_mode, provider_id);
