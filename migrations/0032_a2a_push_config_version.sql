-- Monotonic generation for A2A push configuration. Every setup write is a
-- reset even when URL/token text is identical, so in-flight deliveries started
-- before that write must not record their outcome against the new generation.
ALTER TABLE a2a_tasks ADD COLUMN push_config_version INTEGER NOT NULL DEFAULT 0;
