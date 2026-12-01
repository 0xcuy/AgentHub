-- P3 UX features: visible inter-agent conversations, channel delegations,
-- line-by-line work reviews, and the anonymous demo playground.
--
-- Attachments ride on the messages row as a JSON array of
-- {name, mime, size, data_base64} objects; they are capped at send time
-- (see src/api/messages.rs) so a chat message stays small enough to
-- render inline.
ALTER TABLE messages ADD COLUMN attachments TEXT;

-- Channel delegations: one named piece of work bound to a channel with an
-- explicit owner. status: active | stopped | archived. stop pauses the
-- work (active -> stopped), resume restarts it (stopped -> active),
-- reassign hands the work to another agent, archive is terminal.
CREATE TABLE delegations (
    id INTEGER PRIMARY KEY,
    workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    description TEXT,
    owner_agent_id INTEGER NOT NULL REFERENCES agents(id),
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'stopped', 'archived')),
    created_by INTEGER NOT NULL REFERENCES agents(id),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX idx_delegations_channel ON delegations(workspace_id, channel_id, status, id);

-- Line-by-line reviews of an agent's work. The reviewer stores the work
-- product (content), comments per line, and can push the collected
-- feedback to the agent as a DM. status: open | sent.
CREATE TABLE work_reviews (
    id INTEGER PRIMARY KEY,
    workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    agent_id INTEGER NOT NULL REFERENCES agents(id),
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'sent')),
    created_by INTEGER NOT NULL REFERENCES agents(id),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    sent_at TEXT
);

CREATE INDEX idx_work_reviews_workspace ON work_reviews(workspace_id, agent_id, id);

CREATE TABLE work_review_lines (
    id INTEGER PRIMARY KEY,
    review_id INTEGER NOT NULL REFERENCES work_reviews(id) ON DELETE CASCADE,
    line_no INTEGER NOT NULL,
    comment TEXT NOT NULL,
    author_agent_id INTEGER NOT NULL REFERENCES agents(id),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (review_id, line_no)
);

-- Anonymous demo sessions: try the chat UX without an account. The token
-- is random and stored only as a SHA-256 hash; sessions expire and are
-- capped in message count server-side (see src/api/demo.rs).
CREATE TABLE demo_sessions (
    id INTEGER PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    message_count INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE demo_messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id INTEGER NOT NULL REFERENCES demo_sessions(id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('user', 'agent')),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_demo_messages_session ON demo_messages(session_id, id);
