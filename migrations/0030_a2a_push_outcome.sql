-- Coarse delivery outcome classes for A2A push notifications. The class is
-- needed because any HTTP response proves reachability even when the receiver
-- rejects the notification with 401/403.
ALTER TABLE a2a_tasks ADD COLUMN push_last_outcome TEXT;
