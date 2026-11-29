-- Signed head checkpoint per workspace ledger. Updated in the same
-- transaction as every append so verification can detect a deleted suffix.
-- The legacy ledger_meta key table is dropped at startup by reseal_legacy
-- once its entries are re-signed with the external key.
CREATE TABLE IF NOT EXISTS ledger_heads (
  workspace_id INTEGER PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
  head_seq INTEGER NOT NULL,
  head_hash TEXT NOT NULL,
  head_sig TEXT NOT NULL
);
