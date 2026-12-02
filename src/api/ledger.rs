//! Tamper-evident trust ledger, public proof certificates, and per-agent DM
//! permission policies.

use super::agents::is_workspace_admin;
use super::require_agent;
use crate::error::ApiError;
use crate::models::Agent;
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Html;
use axum::Json;
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

type HmacSha256 = Hmac<Sha256>;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn random_hex(bytes: usize) -> String {
    use rand::Rng;
    let mut buf = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut buf);
    hex(&buf)
}

fn zero_hash() -> String {
    "0".repeat(64)
}

fn hmac_raw(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(msg);
    mac.finalize().into_bytes().to_vec()
}

fn hmac_hex(key: &[u8], msg: &str) -> String {
    hex(&hmac_raw(key, msg.as_bytes()))
}

const MIN_KEY_LEN: usize = 32;

/// Master HMAC key for the trust ledger. It is never written to SQLite: it
/// comes from `AGHUB_LEDGER_KEY`, or from a 0600 key file outside the
/// database (`AGHUB_LEDGER_KEY_FILE`, default `<AGHUB_DB>.ledger.key`), so a
/// party that can only write the database cannot re-sign forged entries.
#[derive(Clone)]
pub struct LedgerKey {
    master: Arc<Vec<u8>>,
    source: &'static str,
}

impl LedgerKey {
    pub fn from_bytes(master: Vec<u8>, source: &'static str) -> Self {
        Self {
            master: Arc::new(master),
            source,
        }
    }

    /// Random in-process key; used when no key is configured (tests). A
    /// ledger signed with it cannot be verified after a restart.
    pub fn ephemeral() -> Self {
        Self::from_bytes(random_hex(32).into_bytes(), "ephemeral")
    }

    pub fn source(&self) -> &'static str {
        self.source
    }

    /// Internal key material for deriving separate installation-local keys.
    /// Never serialized, logged, or exposed through an API.
    pub(crate) fn master_bytes(&self) -> &[u8] {
        &self.master
    }

    fn env_key() -> Result<Option<Vec<u8>>, String> {
        match std::env::var("AGHUB_LEDGER_KEY") {
            Ok(raw) if !raw.trim().is_empty() => {
                if raw.trim().len() < MIN_KEY_LEN {
                    return Err(format!(
                        "AGHUB_LEDGER_KEY must be at least {MIN_KEY_LEN} characters"
                    ));
                }
                Ok(Some(raw.trim().as_bytes().to_vec()))
            }
            _ => Ok(None),
        }
    }

    /// `AGHUB_LEDGER_KEY` when set, otherwise an ephemeral key.
    pub fn from_env_or_ephemeral() -> Self {
        match Self::env_key() {
            Ok(Some(k)) => Self::from_bytes(k, "env"),
            Ok(None) => Self::ephemeral(),
            Err(e) => {
                tracing::warn!(error = %e, "ignoring invalid ledger key; using an ephemeral key");
                Self::ephemeral()
            }
        }
    }

    /// Key file `load` reads when `AGHUB_LEDGER_KEY` is unset.
    pub fn key_file_path(db_path: &str) -> String {
        std::env::var("AGHUB_LEDGER_KEY_FILE")
            .ok()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| format!("{db_path}.ledger.key"))
    }

    /// `aghub check-ledger-key --key-path`: where startup reads the key,
    /// or `env` when `AGHUB_LEDGER_KEY` overrides the file.
    pub fn key_location(db_path: &str) -> String {
        match Self::env_key() {
            Ok(Some(_)) => "env".into(),
            _ => format!("file:{}", Self::key_file_path(db_path)),
        }
    }

    /// Server startup: env key, else read or create the key file. When the
    /// database already holds a signed ledger (`ledger_exists`), a missing
    /// key is an error rather than a fresh key, e.g. after restoring an SQL
    /// backup without its key file.
    pub fn load(db_path: &str, ledger_exists: bool) -> Result<Self, String> {
        if let Some(k) = Self::env_key()? {
            return Ok(Self::from_bytes(k, "env"));
        }
        let path = Self::key_file_path(db_path);
        let path = std::path::Path::new(&path);
        if path.exists() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(path)
                    .map_err(|e| e.to_string())?
                    .permissions()
                    .mode();
                if mode & 0o077 != 0 {
                    tracing::warn!(path = %path.display(), "ledger key file is readable by group/other; chmod 600 it");
                }
            }
            let raw =
                std::fs::read_to_string(path).map_err(|e| format!("read ledger key file: {e}"))?;
            let key = raw.trim();
            if key.len() < MIN_KEY_LEN {
                return Err(format!(
                    "ledger key file must hold at least {MIN_KEY_LEN} characters"
                ));
            }
            return Ok(Self::from_bytes(key.as_bytes().to_vec(), "file"));
        }
        if ledger_exists {
            return Err(format!(
                "ledger signing key not found at {} but the database already has a signed ledger; restore the original key file (or set AGHUB_LEDGER_KEY) before starting",
                path.display()
            ));
        }
        let key = random_hex(32);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        use std::io::Write;
        let mut f = opts
            .open(path)
            .map_err(|e| format!("create ledger key file: {e}"))?;
        f.write_all(key.as_bytes())
            .map_err(|e| format!("write ledger key file: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("sync ledger key file: {e}"))?;
        tracing::info!(path = %path.display(), "created ledger signing key file");
        Ok(Self::from_bytes(key.into_bytes(), "file"))
    }

    /// Whether `db` holds entries signed with an external key (checkpoints
    /// only exist for ledgers written by this key scheme).
    pub fn ledger_exists(db: &crate::db::Db) -> bool {
        db.with(|c| {
            c.query_row("SELECT EXISTS(SELECT 1 FROM ledger_heads)", [], |r| {
                r.get::<_, bool>(0)
            })
        })
        .unwrap_or(false)
    }

    /// `(matching, total)` workspace checkpoints whose signature this key
    /// reproduces. A wrong key (e.g. another installation's) matches none.
    pub fn checkpoint_matches(&self, c: &Connection) -> rusqlite::Result<(usize, usize)> {
        let mut stmt =
            c.prepare("SELECT workspace_id, head_seq, head_hash, head_sig FROM ledger_heads")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let (mut ok, mut total) = (0, 0);
        for row in rows {
            let (ws, seq, hash, sig) = row?;
            total += 1;
            if head_signature(&self.workspace_key(ws), ws, seq, &hash) == sig {
                ok += 1;
            }
        }
        Ok((ok, total))
    }

    /// `aghub check-ledger-key <db>`: applies the same recovery rule as startup:
    /// the configured key must sign at least one checkpoint in `db`. Success
    /// output says whether it matched all checkpoints or only a damaged subset.
    /// Opens `db` read-only; never creates a key.
    pub fn check_cli(live_db: &str, db: &str) -> Result<String, String> {
        let c = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("open {db}: {e}"))?;
        let has_heads: bool = c
            .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ledger_heads')", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        let total: i64 = if has_heads {
            c.query_row("SELECT COUNT(*) FROM ledger_heads", [], |r| r.get(0))
                .map_err(|e| e.to_string())?
        } else {
            0
        };
        if total == 0 {
            return Ok(format!("{db} has no signed ledger; any key works"));
        }
        let key = Self::load(live_db, true)?;
        let (ok, total) = key.checkpoint_matches(&c).map_err(|e| e.to_string())?;
        if ok == 0 {
            Err(format!("ledger key matches none of the {total} workspace checkpoints in {db}; it is not this ledger's key"))
        } else if ok == total {
            Ok(format!(
                "ledger key matches all {total} workspace checkpoints in {db}"
            ))
        } else {
            Ok(format!("ledger key matches {ok} of {total} workspace checkpoints in {db}; startup accepts it, but damaged checkpoints need inspection"))
        }
    }

    /// Per-workspace signing key: HMAC(master, label). Not stored anywhere.
    fn workspace_key(&self, workspace_id: i64) -> Vec<u8> {
        hmac_raw(
            &self.master,
            format!("aghub-ledger-v2|workspace|{workspace_id}").as_bytes(),
        )
    }

    /// Domain-separated subkey for non-ledger secrets kept in SQLite. The
    /// master remains outside the database; every consumer uses its own
    /// label so ciphertext keys are never reuse of a signing key.
    pub(crate) fn scoped_key(&self, label: &str) -> Vec<u8> {
        hmac_raw(&self.master, format!("aghub-scoped-v1|{label}").as_bytes())
    }
}

/// Canonical signing input is the JSON encoding of this exact array:
/// `[workspace_id, seq, prev_hash, created_at, event_type, actor_agent_id,
/// target_type_or_empty, target_id_or_empty, payload_json]`. The target fields
/// are part of the signed bytes; empty strings represent absent targets.
#[allow(clippy::too_many_arguments)]
fn canonical_hash_input(
    workspace_id: i64,
    seq: i64,
    prev_hash: &str,
    created_at: i64,
    event_type: &str,
    actor_agent_id: Option<i64>,
    target_type: Option<&str>,
    target_id: Option<&str>,
    payload_json: &str,
) -> String {
    serde_json::to_string(&json!([
        workspace_id,
        seq,
        prev_hash,
        created_at,
        event_type,
        actor_agent_id,
        target_type.unwrap_or(""),
        target_id.unwrap_or(""),
        payload_json
    ]))
    .unwrap_or_default()
}

fn head_signature(key: &[u8], workspace_id: i64, seq: i64, hash: &str) -> String {
    hmac_hex(key, &json!(["head", workspace_id, seq, hash]).to_string())
}

fn ledger_integrity_error(workspace_id: i64, reason: &str) -> ApiError {
    tracing::error!(
        workspace_id,
        reason,
        "audit ledger failed its integrity check; refusing to append"
    );
    ApiError::with_code(
        StatusCode::CONFLICT,
        "ledger_integrity",
        "audit ledger failed its integrity check; audited actions are blocked until it is investigated",
    )
}

/// Walk the whole workspace chain before an append: every entry must be
/// gap-free, hash-linked and signed with the workspace key, and the last entry
/// must match the signed head checkpoint. Checking only the tail would let an
/// edited or deleted entry in the middle of the history be sealed over by the
/// next append. Returns the verified `(seq, entry_hash)` tail, or `None` for a
/// workspace that has no entries and no checkpoint at all.
fn verified_tail(
    c: &Connection,
    ws_key: &[u8],
    workspace_id: i64,
) -> Result<Option<(i64, String)>, ApiError> {
    let rows = ledger_rows(c, workspace_id)?;
    let head: Option<(i64, String, String)> = c
        .query_row(
            "SELECT head_seq, head_hash, head_sig FROM ledger_heads WHERE workspace_id=?1",
            [workspace_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let mut prev = zero_hash();
    let mut checked = 0i64;
    let mut tail: Option<(i64, String)> = None;
    for (
        _,
        seq,
        kind,
        actor,
        target_type,
        target_id,
        payload,
        prev_hash,
        entry_hash,
        signature,
        created,
    ) in rows
    {
        let input = canonical_hash_input(
            workspace_id,
            seq,
            &prev,
            created,
            &kind,
            actor,
            target_type.as_deref(),
            target_id.as_deref(),
            &payload,
        );
        let expect = hex(&Sha256::digest(input.as_bytes()));
        if seq != checked + 1
            || prev_hash != prev
            || expect != entry_hash
            || hmac_hex(ws_key, &entry_hash) != signature
        {
            return Err(ledger_integrity_error(workspace_id, "entry_mismatch"));
        }
        checked = seq;
        prev = entry_hash.clone();
        tail = Some((seq, entry_hash));
    }
    match (tail, head) {
        (None, None) => Ok(None),
        (None, Some(_)) => Err(ledger_integrity_error(workspace_id, "entries_missing")),
        (Some(_), None) => Err(ledger_integrity_error(
            workspace_id,
            "head_checkpoint_missing",
        )),
        (Some((seq, hash)), Some((head_seq, head_hash, head_sig))) => {
            if head_signature(ws_key, workspace_id, head_seq, &head_hash) != head_sig {
                return Err(ledger_integrity_error(
                    workspace_id,
                    "head_checkpoint_invalid",
                ));
            }
            if head_seq != seq || head_hash != hash {
                return Err(ledger_integrity_error(
                    workspace_id,
                    "head_checkpoint_mismatch",
                ));
            }
            Ok(Some((seq, hash)))
        }
    }
}

/// Append one event to the workspace hash chain on the caller's connection.
/// Callers run this inside the same transaction as the audited mutation, so
/// the action and its audit entry commit (or roll back) together. The signed
/// head checkpoint is updated in that transaction too.
#[allow(clippy::too_many_arguments)]
pub fn append_ledger_event_conn(
    c: &Connection,
    key: &LedgerKey,
    workspace_id: i64,
    event_type: &str,
    actor_agent_id: Option<i64>,
    target_type: Option<&str>,
    target_id: Option<&str>,
    payload: Value,
) -> Result<(i64, String), ApiError> {
    append_ledger_event_chained(
        c,
        key,
        workspace_id,
        event_type,
        actor_agent_id,
        target_type,
        target_id,
        payload,
        false,
    )
}

/// `allow_new_chain` is only set where a workspace legitimately starts its
/// ledger: the workspace-creation transaction and the documented startup
/// genesis backfill. Anywhere else an empty ledger with no signed checkpoint
/// can only mean the history was erased, so the append is refused until an
/// operator investigates instead of silently re-signing a fresh chain.
#[allow(clippy::too_many_arguments)]
fn append_ledger_event_chained(
    c: &Connection,
    key: &LedgerKey,
    workspace_id: i64,
    event_type: &str,
    actor_agent_id: Option<i64>,
    target_type: Option<&str>,
    target_id: Option<&str>,
    payload: Value,
    allow_new_chain: bool,
) -> Result<(i64, String), ApiError> {
    let ws_key = key.workspace_key(workspace_id);
    let payload_json = payload.to_string();
    let (seq, prev_hash) = match verified_tail(c, &ws_key, workspace_id)? {
        Some((seq, hash)) => (seq + 1, hash),
        None if allow_new_chain => (1, zero_hash()),
        None => return Err(ledger_integrity_error(workspace_id, "ledger_missing")),
    };
    let created_at = now_unix();
    let input = canonical_hash_input(
        workspace_id,
        seq,
        &prev_hash,
        created_at,
        event_type,
        actor_agent_id,
        target_type,
        target_id,
        &payload_json,
    );
    let entry_hash = hex(&Sha256::digest(input.as_bytes()));
    let signature_hex = hmac_hex(&ws_key, &entry_hash);
    let id: i64 = c.query_row(
        "INSERT INTO audit_ledger
         (workspace_id, seq, event_type, actor_agent_id, target_type, target_id, payload_json, prev_hash, entry_hash, signature_hex, created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11) RETURNING id",
        params![workspace_id, seq, event_type, actor_agent_id, target_type, target_id, payload_json, prev_hash, entry_hash, signature_hex, created_at],
        |r| r.get(0),
    )?;
    write_head(c, &ws_key, workspace_id, seq, &entry_hash)?;
    Ok((id, entry_hash))
}

/// First entry of a workspace ledger, written in the workspace-creation
/// transaction. Its signed checkpoint is what makes a fully erased ledger
/// distinguishable from one that was never written.
pub fn append_genesis(
    c: &Connection,
    key: &LedgerKey,
    workspace_id: i64,
) -> Result<(i64, String), ApiError> {
    append_ledger_event_chained(
        c,
        key,
        workspace_id,
        "workspace.created",
        None,
        Some("workspace"),
        Some(&workspace_id.to_string()),
        json!({"workspace_id":workspace_id}),
        true,
    )
}

fn write_head(
    c: &Connection,
    ws_key: &[u8],
    workspace_id: i64,
    seq: i64,
    hash: &str,
) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO ledger_heads (workspace_id, head_seq, head_hash, head_sig) VALUES (?1,?2,?3,?4)
         ON CONFLICT(workspace_id) DO UPDATE SET head_seq=excluded.head_seq, head_hash=excluded.head_hash, head_sig=excluded.head_sig",
        params![workspace_id, seq, hash, head_signature(ws_key, workspace_id, seq, hash)],
    )?;
    Ok(())
}

/// Append one event in its own transaction (for callers with no mutation of
/// their own to commit alongside it). The `Db` mutex serializes writers and
/// UNIQUE(workspace_id, seq) is a final race guard.
pub fn append_ledger_event(
    state: &AppState,
    workspace_id: i64,
    event_type: &str,
    actor_agent_id: Option<i64>,
    target_type: Option<&str>,
    target_id: Option<&str>,
    payload: Value,
) -> Result<(i64, String), ApiError> {
    let key = state.ledger_key.clone();
    state.db.try_with(|c| {
        let tx = c.transaction()?;
        let out = append_ledger_event_conn(
            &tx,
            &key,
            workspace_id,
            event_type,
            actor_agent_id,
            target_type,
            target_id,
            payload,
        )?;
        tx.commit()?;
        Ok(out)
    })
}

type LedgerRow = (
    i64,
    i64,
    String,
    Option<i64>,
    Option<String>,
    Option<String>,
    String,
    String,
    String,
    String,
    i64,
);

fn ledger_rows(c: &Connection, workspace_id: i64) -> rusqlite::Result<Vec<LedgerRow>> {
    let mut stmt = c.prepare(
        "SELECT id,seq,event_type,actor_agent_id,target_type,target_id,payload_json,prev_hash,entry_hash,signature_hex,created_at
         FROM audit_ledger WHERE workspace_id=?1 ORDER BY seq ASC",
    )?;
    let rows = stmt.query_map([workspace_id], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
            r.get(8)?,
            r.get(9)?,
            r.get(10)?,
        ))
    })?;
    rows.collect()
}

/// One-time upgrade for ledgers written by builds that kept the HMAC key in
/// SQLite (`ledger_meta`) and/or used older hash encodings. Each workspace
/// chain is checked against its legacy key and encodings; the intact prefix
/// is re-sealed with the external key and current encoding, a
/// `ledger.resealed` entry records the upgrade, and the stored keys are
/// destroyed. Entries after a legacy break are left untouched, so
/// verification still reports the original `broken_at`.
pub fn reseal_legacy(state: &AppState) -> Result<(), ApiError> {
    let key = state.ledger_key.clone();
    let env_raw = std::env::var("AGHUB_LEDGER_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty());
    state.db.try_with(|c| {
        let has_meta: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ledger_meta')",
            [],
            |r| r.get(0),
        )?;
        let tx = c.transaction()?;
        let workspaces: Vec<i64> = {
            let mut stmt = tx.prepare("SELECT DISTINCT workspace_id FROM audit_ledger")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        for ws in workspaces {
            let mut legacy_keys: Vec<Vec<u8>> = Vec::new();
            if has_meta {
                if let Some(k) = tx
                    .query_row("SELECT key_hex FROM ledger_meta WHERE workspace_id=?1", [ws], |r| r.get::<_, String>(0))
                    .optional()?
                {
                    legacy_keys.push(k.into_bytes());
                }
            }
            if let Some(k) = &env_raw {
                legacy_keys.push(k.clone().into_bytes());
                legacy_keys.push(k.trim().as_bytes().to_vec());
            }
            let rows = ledger_rows(&tx, ws)?;
            let mut prev = zero_hash();
            let mut sealed = 0usize;
            for (i, (_, seq, kind, actor, tt, tid, payload, prev_hash, entry_hash, sig, created)) in rows.iter().enumerate() {
                if *seq != i as i64 + 1 || *prev_hash != prev {
                    break;
                }
                let actor_s = actor.map(|v| v.to_string()).unwrap_or_default();
                let candidates = [
                    canonical_hash_input(ws, *seq, &prev, *created, kind, *actor, tt.as_deref(), tid.as_deref(), payload),
                    format!("{ws}|{seq}|{prev}|{created}|{kind}|{actor_s}|{}|{}|{payload}", tt.as_deref().unwrap_or(""), tid.as_deref().unwrap_or("")),
                    format!("{ws}|{seq}|{prev}|{created}|{kind}|{actor_s}|{payload}"),
                ];
                let hash_ok = candidates.iter().any(|inp| hex(&Sha256::digest(inp.as_bytes())) == *entry_hash);
                let sig_ok = legacy_keys.iter().any(|k| hmac_hex(k, entry_hash) == *sig);
                if !hash_ok || !sig_ok {
                    break;
                }
                prev = entry_hash.clone();
                sealed += 1;
            }
            let ws_key = key.workspace_key(ws);
            let mut new_prev = zero_hash();
            for (id, seq, kind, actor, tt, tid, payload, _, _, _, created) in rows.iter().take(sealed) {
                let input = canonical_hash_input(ws, *seq, &new_prev, *created, kind, *actor, tt.as_deref(), tid.as_deref(), payload);
                let h = hex(&Sha256::digest(input.as_bytes()));
                tx.execute(
                    "UPDATE audit_ledger SET prev_hash=?1, entry_hash=?2, signature_hex=?3 WHERE id=?4",
                    params![new_prev, h, hmac_hex(&ws_key, &h), id],
                )?;
                new_prev = h;
            }
            if sealed == rows.len() {
                // An empty chain has nothing to reseal; the genesis backfill
                // below records it instead of appending over a missing ledger.
                if sealed > 0 {
                    write_head(&tx, &ws_key, ws, sealed as i64, &new_prev)?;
                    append_ledger_event_conn(&tx, &key, ws, "ledger.resealed", None, None, None, json!({"legacy_entries": sealed}))?;
                }
            } else {
                tracing::warn!(workspace_id = ws, broken_at = sealed + 1, "legacy ledger chain is broken; leaving entries after the break unsealed");
            }
        }
        let unanchored: Vec<i64> = {
            let mut stmt = tx.prepare(
                "SELECT id FROM workspaces w WHERE NOT EXISTS (SELECT 1 FROM audit_ledger a WHERE a.workspace_id=w.id)
                 AND NOT EXISTS (SELECT 1 FROM ledger_heads h WHERE h.workspace_id=w.id)",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        for ws in unanchored {
            append_genesis(&tx, &key, ws)?;
        }
        tx.execute_batch("DROP TABLE IF EXISTS ledger_meta")?;
        tx.commit()?;
        Ok(())
    })
}

#[derive(serde::Deserialize)]
pub struct LedgerQuery {
    event_type: Option<String>,
    limit: Option<i64>,
}

fn row_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, i64>(0)?,
        "workspace_id": r.get::<_, i64>(1)?,
        "seq": r.get::<_, i64>(2)?,
        "event_type": r.get::<_, String>(3)?,
        "actor_agent_id": r.get::<_, Option<i64>>(4)?,
        "target_type": r.get::<_, Option<String>>(5)?,
        "target_id": r.get::<_, Option<String>>(6)?,
        "payload": serde_json::from_str::<Value>(&r.get::<_, String>(7)?).unwrap_or(Value::Null),
        "prev_hash": r.get::<_, String>(8)?,
        "entry_hash": r.get::<_, String>(9)?,
        "signature_hex": r.get::<_, String>(10)?,
        "created_at": r.get::<_, i64>(11)?,
    }))
}

const LEDGER_COLS: &str = "id,workspace_id,seq,event_type,actor_agent_id,target_type,target_id,payload_json,prev_hash,entry_hash,signature_hex,created_at";

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<LedgerQuery>,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let entries = state.db.with(|c| {
        if let Some(kind) = q.event_type.as_deref().filter(|s| !s.trim().is_empty()) {
            let sql = format!("SELECT {LEDGER_COLS} FROM audit_ledger WHERE workspace_id=?1 AND event_type=?2 ORDER BY seq DESC LIMIT ?3");
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params![agent.workspace_id, kind, limit], row_json)?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        } else {
            let sql = format!("SELECT {LEDGER_COLS} FROM audit_ledger WHERE workspace_id=?1 ORDER BY seq DESC LIMIT ?2");
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params![agent.workspace_id, limit], row_json)?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        }
    })?;
    Ok(Json(json!({ "entries": entries })))
}

pub fn verify_chain_conn(
    c: &Connection,
    key: &LedgerKey,
    workspace_id: i64,
) -> Result<Value, ApiError> {
    let ws_key = key.workspace_key(workspace_id);
    let rows = ledger_rows(c, workspace_id)?;
    let head: Option<(i64, String, String)> = c
        .query_row(
            "SELECT head_seq, head_hash, head_sig FROM ledger_heads WHERE workspace_id=?1",
            [workspace_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let mut prev = zero_hash();
    let mut checked = 0i64;
    let mut head_hash = Value::Null;
    let mut head_seq = 0i64;
    let result = |valid: bool,
                  checked: i64,
                  head_seq: i64,
                  head_hash: &Value,
                  broken_at: Option<i64>,
                  reason: Option<&str>| {
        json!({"valid":valid,"entries_checked":checked,"head_seq":head_seq,"head_hash":head_hash,"broken_at":broken_at,"reason":reason,"key_source":key.source()})
    };
    for (
        _,
        seq,
        kind,
        actor,
        target_type,
        target_id,
        payload,
        prev_hash,
        entry_hash,
        signature,
        created,
    ) in rows
    {
        let input = canonical_hash_input(
            workspace_id,
            seq,
            &prev,
            created,
            &kind,
            actor,
            target_type.as_deref(),
            target_id.as_deref(),
            &payload,
        );
        let expect = hex(&Sha256::digest(input.as_bytes()));
        let sig_ok = hmac_hex(&ws_key, &entry_hash) == signature;
        if seq != checked + 1 || prev_hash != prev || expect != entry_hash || !sig_ok {
            let broken = if seq > checked + 1 { checked + 1 } else { seq };
            return Ok(result(
                false,
                checked,
                head_seq,
                &head_hash,
                Some(broken),
                Some("entry_mismatch"),
            ));
        }
        checked += 1;
        head_seq = seq;
        head_hash = json!(entry_hash);
        prev = entry_hash;
    }
    // The chain alone cannot reveal a deleted suffix; the signed head
    // checkpoint (written with every append) must match the last entry.
    match head {
        // Every workspace gets a signed genesis entry at creation, so an
        // empty ledger with no checkpoint means the history was erased.
        None if checked == 0 => Ok(result(
            false,
            checked,
            head_seq,
            &head_hash,
            Some(1),
            Some("ledger_missing"),
        )),
        None => Ok(result(
            false,
            checked,
            head_seq,
            &head_hash,
            Some(head_seq),
            Some("head_checkpoint_missing"),
        )),
        Some((seq, hash, sig)) => {
            if head_signature(&ws_key, workspace_id, seq, &hash) != sig {
                return Ok(result(
                    false,
                    checked,
                    head_seq,
                    &head_hash,
                    Some(head_seq.max(1)),
                    Some("head_checkpoint_invalid"),
                ));
            }
            if seq > head_seq {
                return Ok(result(
                    false,
                    checked,
                    head_seq,
                    &head_hash,
                    Some(head_seq + 1),
                    Some("entries_missing"),
                ));
            }
            if seq != head_seq || head_hash.as_str() != Some(hash.as_str()) {
                return Ok(result(
                    false,
                    checked,
                    head_seq,
                    &head_hash,
                    Some(seq + 1),
                    Some("head_checkpoint_mismatch"),
                ));
            }
            Ok(result(true, checked, head_seq, &head_hash, None, None))
        }
    }
}

pub fn verify_chain(state: &AppState, workspace_id: i64) -> Result<Value, ApiError> {
    let key = state.ledger_key.clone();
    state
        .db
        .try_with(|c| verify_chain_conn(c, &key, workspace_id))
}

pub async fn verify(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    Ok(Json(verify_chain(&state, agent.workspace_id)?))
}

fn random_token() -> String {
    random_hex(24)
}

pub async fn publish_proof(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(proof_id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if !is_workspace_admin(&state, &agent)? {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin can publish proof certificates",
        ));
    }
    let proof = state.db.with(|c| {
        c.query_row(
            "SELECT review_status,title,repo,branch,commit_sha,diff_stat,test_command,test_passed FROM proof_cards WHERE id=?1 AND workspace_id=?2",
            params![proof_id, agent.workspace_id],
            |r| Ok((
                r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
                r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?,
                r.get::<_, String>(6)?, r.get::<_, i64>(7)?,
            )),
        )
    }).map_err(|_| ApiError::not_found("proof not found"))?;
    if proof.0 != "verified" {
        return Err(ApiError::conflict(
            "only verified proof cards can be published",
        ));
    }
    let token = random_token();
    let payload = json!({
        "certificate_token_hash":hex(&Sha256::digest(token.as_bytes())),
        "proof_id":proof_id,"title":proof.1,"repo":proof.2,"branch":proof.3,
        "commit_sha":proof.4,"diff_stat":proof.5,"test_command":proof.6,
        "test_passed":proof.7 != 0,"verified_status":proof.0
    });
    let key = state.ledger_key.clone();
    state.db.try_with(|c| {
        let tx = c.transaction()?;
        let (entry_id, _) = append_ledger_event_conn(&tx, &key, agent.workspace_id, "proof.published", Some(agent.id), Some("proof"), Some(&proof_id.to_string()), payload)?;
        tx.execute(
            "INSERT INTO proof_certificates (token,workspace_id,proof_id,ledger_entry_id,revoked,created_at) VALUES (?1,?2,?3,?4,0,?5)",
            params![token, agent.workspace_id, proof_id, entry_id, now_unix()],
        )?;
        tx.commit()?;
        Ok(())
    })?;
    Ok(Json(
        json!({"token":token,"url":format!("/verify/{token}")}),
    ))
}

/// Unknown or revoked tokens are a 404. A known token whose ledger entry no
/// longer binds to it (payload edited or entry swapped) is reported as
/// tampered rather than hidden behind the same 404.
fn certificate(state: &AppState, token: &str) -> Result<Value, ApiError> {
    let key = state.ledger_key.clone();
    state.db.try_with(|c| {
        let (ws, entry_id, proof_id): (i64, i64, i64) = c
            .query_row(
                "SELECT workspace_id, ledger_entry_id, proof_id FROM proof_certificates WHERE token=?1 AND revoked=0",
                [token],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| ApiError::not_found("certificate not found"))?;
        let entry: Option<(String, i64, String, String)> = c
            .query_row(
                "SELECT entry_hash, seq, payload_json, event_type FROM audit_ledger WHERE id=?1 AND workspace_id=?2",
                params![entry_id, ws],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let chain = verify_chain_conn(c, &key, ws)?;
        let token_hash = hex(&Sha256::digest(token.as_bytes()));
        let mut out = json!({
            "token":token,"ledger_entry_id":entry_id,"proof_id":proof_id,
            "title":null,"repo":null,"branch":null,"commit_sha":null,"diff_stat":null,"test_command":null,
            "test_passed":false,"verified_status":null,"entry_hash":null,"entry_seq":null,
        });
        let mut bound = false;
        if let Some((entry_hash, seq, payload_json, event_type)) = entry {
            let payload = serde_json::from_str::<Value>(&payload_json).unwrap_or_else(|_| json!({}));
            bound = event_type == "proof.published"
                && payload["certificate_token_hash"].as_str() == Some(token_hash.as_str())
                && payload["proof_id"].as_i64() == Some(proof_id);
            out["entry_hash"] = json!(entry_hash);
            out["entry_seq"] = json!(seq);
            if bound {
                for k in ["title", "repo", "branch", "commit_sha", "diff_stat", "test_command", "verified_status"] {
                    out[k] = payload[k].clone();
                }
                out["test_passed"] = json!(payload["test_passed"].as_bool().unwrap_or(false));
            }
        }
        out["certificate_bound"] = json!(bound);
        out["head_seq"] = chain["head_seq"].clone();
        out["head_hash"] = chain["head_hash"].clone();
        out["chain_valid"] = json!(bound && chain["valid"].as_bool() == Some(true));
        out["broken_at"] = chain["broken_at"].clone();
        Ok(out)
    })
}

pub async fn verify_certificate_json(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(certificate(&state, &token)?))
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub async fn verify_certificate_page(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Html<String>, ApiError> {
    let c = certificate(&state, &token)?;
    let ok = c["chain_valid"].as_bool().unwrap_or(false);
    let status = if ok {
        "CHAIN VERIFIED"
    } else {
        "TAMPER DETECTED"
    };
    let color = if ok { "#34d399" } else { "#f87171" };
    let field = |k: &str| esc(c[k].as_str().unwrap_or(""));
    let html = format!(
        r#"<!doctype html><html><head><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><title>Verified Proof Card</title><style>body{{margin:0;min-height:100vh;background:#07111f;color:#e5eefb;font-family:Inter,system-ui,sans-serif;display:grid;place-items:center;padding:24px;box-sizing:border-box}}.card{{width:min(760px,100%);background:rgba(15,23,42,.86);border:1px solid rgba(148,163,184,.25);border-radius:24px;padding:32px;box-shadow:0 24px 80px #0008;overflow-wrap:anywhere;box-sizing:border-box}}.badge{{color:{color};font-weight:800;letter-spacing:.12em}}dt{{color:#94a3b8;font-size:12px;text-transform:uppercase;margin-top:18px}}@media(max-width:520px){{body{{padding:14px}}.card{{padding:20px;border-radius:18px}}}}dd{{margin:4px 0 0}}.hash{{font-family:ui-monospace,monospace;font-size:12px}}</style></head><body><main class=card><div class=badge>{status}</div><h1>Verified Proof Card</h1><dl><dt>Title</dt><dd>{}</dd><dt>Repository</dt><dd>{}</dd><dt>Branch</dt><dd>{}</dd><dt>Commit</dt><dd class=hash>{}</dd><dt>Diff stat</dt><dd>{}</dd><dt>Test command</dt><dd>{}</dd><dt>Test passed</dt><dd>{}</dd><dt>Entry hash</dt><dd class=hash>{}</dd><dt>Head hash</dt><dd class=hash>{}</dd><dt>Status</dt><dd>{}</dd></dl></main></body></html>"#,
        field("title"),
        field("repo"),
        field("branch"),
        field("commit_sha"),
        field("diff_stat"),
        field("test_command"),
        c["test_passed"].as_bool().unwrap_or(false),
        field("entry_hash"),
        field("head_hash"),
        field("verified_status")
    );
    Ok(Html(html))
}

#[derive(serde::Deserialize)]
pub struct DmPolicyInput {
    mode: String,
    #[serde(default)]
    allowed_sender_ids: Vec<i64>,
}

fn policy_json(state: &AppState, agent_id: i64, workspace_id: i64) -> Result<Value, ApiError> {
    let row = state.db.with(|c| {
        c.query_row(
            "SELECT mode,allowed_sender_ids,updated_at FROM agent_dm_policies WHERE agent_id=?1 AND workspace_id=?2",
            params![agent_id, workspace_id],
            |r| Ok(json!({"agent_id":agent_id,"mode":r.get::<_,String>(0)?,"allowed_sender_ids":serde_json::from_str::<Value>(&r.get::<_,String>(1)?).unwrap_or(json!([])),"updated_at":r.get::<_,i64>(2)?,"configured":true})),
        )
        .optional()
    })?;
    Ok(row.unwrap_or_else(|| json!({"agent_id":agent_id,"mode":"open","allowed_sender_ids":[],"updated_at":0,"configured":false})))
}

async fn require_admin_and_target(
    state: &AppState,
    headers: &HeaderMap,
    target: i64,
) -> Result<Agent, ApiError> {
    let agent = require_agent(state, headers)?;
    if !is_workspace_admin(state, &agent)? {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin can manage DM policies",
        ));
    }
    let exists = state.db.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM agents WHERE id=?1 AND workspace_id=?2",
            params![target, agent.workspace_id],
            |r| r.get::<_, i64>(0),
        )
    })?;
    if exists == 0 {
        return Err(ApiError::not_found("agent not found"));
    }
    Ok(agent)
}

pub async fn get_dm_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let admin = require_admin_and_target(&state, &headers, id).await?;
    Ok(Json(policy_json(&state, id, admin.workspace_id)?))
}

pub async fn put_dm_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<DmPolicyInput>,
) -> Result<Json<Value>, ApiError> {
    let admin = require_admin_and_target(&state, &headers, id).await?;
    if !matches!(
        input.mode.as_str(),
        "open" | "allowlist_only" | "admin_only" | "disabled"
    ) {
        return Err(ApiError::bad_request("invalid dm policy mode"));
    }
    let allowed = serde_json::to_string(&input.allowed_sender_ids).unwrap_or_else(|_| "[]".into());
    let key = state.ledger_key.clone();
    state.db.try_with(|c| {
        let tx = c.transaction()?;
        tx.execute("INSERT INTO agent_dm_policies (agent_id,workspace_id,mode,allowed_sender_ids,updated_at) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(agent_id) DO UPDATE SET mode=excluded.mode,allowed_sender_ids=excluded.allowed_sender_ids,updated_at=excluded.updated_at", params![id,admin.workspace_id,input.mode,allowed,now_unix()])?;
        append_ledger_event_conn(&tx, &key, admin.workspace_id, "dm_policy.updated", Some(admin.id), Some("agent"), Some(&id.to_string()), json!({"mode":input.mode,"allowed_sender_ids":input.allowed_sender_ids}))?;
        tx.commit()?;
        Ok(())
    })?;
    Ok(Json(policy_json(&state, id, admin.workspace_id)?))
}

/// Whether `sender_id` may DM `recipient_id` under the recipient's policy.
/// Both must already be known to share `workspace_id`.
pub fn dm_allowed_conn(
    c: &Connection,
    workspace_id: i64,
    sender_id: i64,
    recipient_id: i64,
) -> rusqlite::Result<bool> {
    let (mode, allowed_json): (String, String) = c
        .query_row(
            "SELECT mode,allowed_sender_ids FROM agent_dm_policies WHERE agent_id=?1 AND workspace_id=?2",
            params![recipient_id, workspace_id], |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or_else(|| ("open".into(), "[]".into()));
    let admin: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspaces w JOIN users u ON u.id=w.owner_user_id WHERE w.id=?1 AND u.agent_id=?2)",
        params![workspace_id, sender_id], |r| r.get(0),
    )?;
    Ok(match mode.as_str() {
        "open" => true,
        "admin_only" => admin,
        "allowlist_only" => {
            admin
                || serde_json::from_str::<Vec<i64>>(&allowed_json)
                    .unwrap_or_default()
                    .contains(&sender_id)
        }
        _ => false,
    })
}

pub fn dm_policy_blocked() -> ApiError {
    ApiError::with_code(
        StatusCode::FORBIDDEN,
        "dm_policy_blocked",
        "direct messages to this agent are restricted by policy",
    )
}

/// Ok when sender may DM recipient; otherwise a uniform 403 policy error.
pub fn check_dm_permission_conn(
    c: &Connection,
    sender: &Agent,
    recipient_id: i64,
) -> Result<(), ApiError> {
    let recipient_ws = c
        .query_row(
            "SELECT workspace_id FROM agents WHERE id=?1",
            [recipient_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    if recipient_ws != Some(sender.workspace_id) {
        return Err(ApiError::not_found("recipient not found"));
    }
    if dm_allowed_conn(c, sender.workspace_id, sender.id, recipient_id)? {
        Ok(())
    } else {
        Err(dm_policy_blocked())
    }
}
