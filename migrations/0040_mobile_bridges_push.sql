-- Mobile control bridges: Telegram bot configuration and browser/mobile Web
-- Push subscriptions. Telegram bot tokens are never stored raw; the backend
-- writes an AEAD box into bot_token_enc using a domain-separated key derived
-- from the external ledger master key (the key itself stays outside SQLite).
CREATE TABLE telegram_bridges (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL UNIQUE REFERENCES workspaces(id) ON DELETE CASCADE,
  bot_token_enc TEXT NOT NULL,
  bot_username TEXT NOT NULL DEFAULT '',
  webhook_secret_hash TEXT NOT NULL,
  -- JSON array of Telegram chat ids (and, for group control, administrator
  -- user ids). Kept as JSON so SQLite builds before 3.45 remain supported.
  allowed_chat_ids TEXT NOT NULL DEFAULT '[]',
  notify_needs_you INTEGER NOT NULL DEFAULT 1 CHECK (notify_needs_you IN (0, 1)),
  notify_urgent INTEGER NOT NULL DEFAULT 1 CHECK (notify_urgent IN (0, 1)),
  notify_circuit_open INTEGER NOT NULL DEFAULT 1 CHECK (notify_circuit_open IN (0, 1)),
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX idx_telegram_bridges_workspace ON telegram_bridges(workspace_id);

-- Browser/mobile push subscriptions. endpoint is unique because the browser
-- push service mints it as a capability URL for exactly one subscription;
-- p256dh/auth never leave the server API. endpoint must be HTTPS and pass
-- the webhook_security anti-SSRF literal checks before insertion.
CREATE TABLE push_subscriptions (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  endpoint TEXT NOT NULL UNIQUE,
  p256dh TEXT NOT NULL,
  auth TEXT NOT NULL,
  user_agent TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX idx_push_subscriptions_user ON push_subscriptions(user_id, id);
CREATE INDEX idx_push_subscriptions_workspace ON push_subscriptions(workspace_id, id);

-- Urgent mobile alerts reuse the personal notification inbox. SQLite cannot
-- alter a CHECK constraint, so rebuild that small table and widen the kind
-- whitelist while preserving ids, links and read state.
PRAGMA foreign_keys = OFF;
BEGIN;
CREATE TABLE user_notifications_new (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK (kind IN ('approval_requested', 'triage_action', 'completion', 'urgent_message', 'direct_message', 'circuit_open')),
  title TEXT NOT NULL,
  body TEXT NOT NULL DEFAULT '',
  approval_id INTEGER REFERENCES approvals(id) ON DELETE CASCADE,
  triage_item_id INTEGER,
  task_id INTEGER REFERENCES tasks(id) ON DELETE CASCADE,
  deep_link TEXT NOT NULL,
  read_at TEXT,
  created_at TEXT NOT NULL
);
INSERT INTO user_notifications_new
  (id, user_id, workspace_id, kind, title, body, approval_id, triage_item_id, task_id, deep_link, read_at, created_at)
SELECT id, user_id, workspace_id, kind, title, body, approval_id, triage_item_id, task_id, deep_link, read_at, created_at
FROM user_notifications;
DROP TABLE user_notifications;
ALTER TABLE user_notifications_new RENAME TO user_notifications;
CREATE INDEX idx_user_notifications_user ON user_notifications(user_id, id);
CREATE INDEX idx_user_notifications_workspace ON user_notifications(workspace_id, id);
COMMIT;
PRAGMA foreign_keys = ON;
