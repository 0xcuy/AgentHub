-- Advisory file reservations: an agent leases a (repo, path_pattern) pair
-- for a TTL so two CLI coding agents on the same box don't stomp the same
-- files. Purely advisory — enforced only by convention and the optional
-- scripts/aghub-lock-guard.sh pre-commit hook. Expired rows are ignored on
-- read and pruned opportunistically on acquire/list.
CREATE TABLE file_locks (
    id INTEGER PRIMARY KEY,
    workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    repo TEXT NOT NULL,
    path_pattern TEXT NOT NULL,
    reason TEXT,
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_file_locks_active
    ON file_locks(workspace_id, repo, path_pattern, expires_at);
