-- Idempotent execution receipts for resumable agent runs.
--
-- A run worker records one durable receipt per logical step before and after
-- doing the work. Resume logic can therefore skip completed steps and, most
-- importantly, refuse to blindly repeat an external side effect whose outcome
-- is uncertain after a crash/pause.
CREATE TABLE run_step_receipts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  run_id INTEGER NOT NULL REFERENCES agent_runs(id) ON DELETE CASCADE,
  agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  step_key TEXT NOT NULL,
  step_order INTEGER NOT NULL,
  idempotency_key TEXT NOT NULL,
  has_external_effect INTEGER NOT NULL DEFAULT 0 CHECK (has_external_effect IN (0, 1)),
  status TEXT NOT NULL CHECK (status IN (
    'in_progress',
    'completed',
    'uncertain_needs_check',
    'failed',
    'verified_completed',
    'verified_safe_to_retry'
  )),
  output_ref TEXT NOT NULL DEFAULT '',
  output_summary TEXT NOT NULL DEFAULT '',
  external_check_hint TEXT NOT NULL DEFAULT '',
  error_detail TEXT NOT NULL DEFAULT '',
  attempt_count INTEGER NOT NULL DEFAULT 1,
  started_at TEXT NOT NULL,
  completed_at TEXT,
  updated_at TEXT NOT NULL,
  UNIQUE (run_id, step_key)
);

CREATE INDEX idx_run_step_receipts_ws_run_order
  ON run_step_receipts(workspace_id, run_id, step_order);
