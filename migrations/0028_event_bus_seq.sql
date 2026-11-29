-- Persisted high-water mark for live event ids. Ids used to restart at 1 on
-- every boot, so a client that had already seen (or acked) cursor N never got
-- the events published after a restart while ids counted back up through N.
-- The server reads this row at startup and keeps it current as it publishes.
CREATE TABLE event_bus_seq (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  last_id INTEGER NOT NULL DEFAULT 0 CHECK (last_id >= 0)
);
INSERT INTO event_bus_seq (id, last_id)
SELECT 1, COALESCE((SELECT MAX(last_event_id) FROM agent_stream_cursors), 0);
