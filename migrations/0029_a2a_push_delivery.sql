-- Delivery outcomes for A2A push notifications. Setup intentionally does not
-- prove reachability (receivers may start later), so callers need durable
-- visibility into the most recent delivery attempt instead of a server-only log.
ALTER TABLE a2a_tasks ADD COLUMN push_last_error TEXT;
ALTER TABLE a2a_tasks ADD COLUMN push_last_attempt_at INTEGER;
ALTER TABLE a2a_tasks ADD COLUMN push_last_outcome TEXT;
