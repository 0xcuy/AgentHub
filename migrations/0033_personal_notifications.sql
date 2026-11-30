-- Personal approval notifications (feature 6): optional, opt-in per human
-- user. The workspace admin should not have to poll the dashboard to learn
-- that an approval is waiting ("I have to keep checking it to know when to
-- come back" — ParadevAI/Paradev#9818).
--
-- user_notify_prefs: one row per user who has ever saved preferences. NO ROW
-- (the default) means every notification kind is OFF — new users get
-- nothing until they opt in.
--   approvals    — "your approval is needed" notifications (approval gate +
--                  pending action_approval triage items)
--   completions  — "task finished" notifications; a SEPARATE switch so it can
--                  be turned off alone without touching approval alerts.
CREATE TABLE user_notify_prefs (
  user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  approvals INTEGER NOT NULL DEFAULT 0 CHECK (approvals IN (0, 1)),
  completions INTEGER NOT NULL DEFAULT 0 CHECK (completions IN (0, 1)),
  updated_at TEXT NOT NULL
);

-- user_notifications: the personal inbox addressed to a human user. The
-- payload carries the ids of the subject it points at plus a deep link
-- (`/app?approval=<id>`, `/app?triage=<id>`, `/app?task=<id>`), so after
-- login the user lands on THAT approval instead of the general dashboard.
CREATE TABLE user_notifications (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK (kind IN ('approval_requested', 'triage_action', 'completion')),
  title TEXT NOT NULL,
  body TEXT NOT NULL DEFAULT '',
  approval_id INTEGER REFERENCES approvals(id) ON DELETE CASCADE,
  triage_item_id INTEGER,
  task_id INTEGER REFERENCES tasks(id) ON DELETE CASCADE,
  deep_link TEXT NOT NULL,
  read_at TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX idx_user_notifications_user ON user_notifications(user_id, id);
CREATE INDEX idx_user_notifications_workspace ON user_notifications(workspace_id, id);
