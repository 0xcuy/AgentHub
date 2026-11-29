-- Task brief work traces. A trace is structured evidence an agent can attach
-- to either a task or a frozen handoff packet, always scoped by workspace.
CREATE TABLE work_traces (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  task_id INTEGER REFERENCES tasks(id) ON DELETE CASCADE,
  handoff_id INTEGER REFERENCES handoffs(id) ON DELETE CASCADE,
  summary TEXT NOT NULL,
  files_read TEXT NOT NULL DEFAULT '[]',
  commands_run TEXT NOT NULL DEFAULT '[]',
  decisions TEXT NOT NULL DEFAULT '[]',
  failed_attempts TEXT NOT NULL DEFAULT '[]',
  next_hypothesis TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  CHECK (
    (task_id IS NOT NULL AND handoff_id IS NULL)
    OR (task_id IS NULL AND handoff_id IS NOT NULL)
  )
);
CREATE INDEX idx_work_traces_workspace_created ON work_traces(workspace_id, created_at, id);
CREATE INDEX idx_work_traces_task ON work_traces(task_id, id);
CREATE INDEX idx_work_traces_handoff ON work_traces(handoff_id, id);
CREATE INDEX idx_work_traces_agent ON work_traces(agent_id, id);
