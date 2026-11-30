//! Advisory file reservations (`file_locks`, migration 0017): a workspace-
//! scoped lease on a `(repo, path_pattern)` pair with a TTL. Two CLI coding
//! agents sharing a VPS use these to avoid stomping the same files; the
//! enforcement is advisory (409 on conflict, optional pre-commit guard).
//!
//! Semantics:
//! - TTL default 1800s (30 min), clamp 1..=86400. `expires_at` is absolute.
//! - Expired rows are never listed and pruned opportunistically.
//! - Re-acquiring your own active lock refreshes the lease (no 409).
//! - A conflicting acquire answers 409 with the holder, expiry and the
//!   remaining seconds.
//! - Release: the owning agent or the workspace admin; everyone else 403,
//!   other workspaces a plain 404.

use super::agents::is_workspace_admin;
use super::require_agent;
use crate::error::ApiError;
use crate::models::now_iso;
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use chrono::DateTime;
use rusqlite::{params, OptionalExtension};

const MAX_REPO: usize = 200;
const MAX_PATH: usize = 512;
const MAX_REASON: usize = 500;
pub const DEFAULT_TTL_SECS: i64 = 1800;
pub const MIN_TTL_SECS: i64 = 1;
pub const MAX_TTL_SECS: i64 = 86_400;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcquireLock {
    pub repo: String,
    pub path_pattern: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub ttl_secs: Option<i64>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct FileLock {
    pub id: i64,
    pub workspace_id: i64,
    pub agent_id: i64,
    pub agent_handle: String,
    pub repo: String,
    pub path_pattern: String,
    pub reason: Option<String>,
    pub expires_at: String,
    pub created_at: String,
    pub remaining_secs: i64,
}

fn map_lock_row(r: &rusqlite::Row) -> rusqlite::Result<FileLock> {
    Ok(FileLock {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        agent_id: r.get(2)?,
        agent_handle: r.get(3)?,
        repo: r.get(4)?,
        path_pattern: r.get(5)?,
        reason: r.get(6)?,
        expires_at: r.get(7)?,
        created_at: r.get(8)?,
        remaining_secs: 0,
    })
}

const LOCK_COLS: &str = "l.id, l.workspace_id, l.agent_id, a.handle, l.repo, l.path_pattern, \
                         l.reason, l.expires_at, l.created_at";

/// RETURNING cannot reference joined tables, so INSERT/UPDATE return the
/// plain columns and the handle is filled from the calling agent (which is
/// always the holder in those paths).
const LOCK_PLAIN: &str = "id, workspace_id, agent_id, repo, path_pattern, \
                          reason, expires_at, created_at";

fn map_plain_row(r: &rusqlite::Row, handle: &str) -> rusqlite::Result<FileLock> {
    Ok(FileLock {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        agent_id: r.get(2)?,
        agent_handle: handle.to_string(),
        repo: r.get(3)?,
        path_pattern: r.get(4)?,
        reason: r.get(5)?,
        expires_at: r.get(6)?,
        created_at: r.get(7)?,
        remaining_secs: 0,
    })
}

fn with_remaining(mut lock: FileLock) -> FileLock {
    lock.remaining_secs = DateTime::parse_from_rfc3339(&lock.expires_at)
        .map(|t| (t.timestamp() - chrono::Utc::now().timestamp()).max(0))
        .unwrap_or(0);
    lock
}

fn opt_trim(v: &Option<String>, field: &str, max: usize) -> Result<Option<String>, ApiError> {
    match v {
        None => Ok(None),
        Some(s) => {
            let t = s.trim();
            if t.is_empty() {
                return Ok(None);
            }
            if t.chars().count() > max {
                return Err(ApiError::bad_request(format!(
                    "{field} must be at most {max} characters"
                )));
            }
            Ok(Some(t.to_string()))
        }
    }
}

fn trim_bounded(v: &str, field: &str, max: usize) -> Result<String, ApiError> {
    let t = v.trim();
    if t.is_empty() {
        return Err(ApiError::bad_request(format!("{field} must not be empty")));
    }
    if t.chars().count() > max {
        return Err(ApiError::bad_request(format!(
            "{field} must be at most {max} characters"
        )));
    }
    Ok(t.to_string())
}

/// Delete every expired lock (absolute expiry, so a single global sweep is
/// correct for all workspaces). Called opportunistically on acquire/list.
fn prune_expired(c: &mut rusqlite::Connection) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM file_locks WHERE julianday(expires_at) <= julianday('now')",
        [],
    )?;
    Ok(())
}

/// POST /v1/locks — acquire or refresh an advisory lease.
pub async fn acquire(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<AcquireLock>,
) -> Result<axum::response::Response, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let repo = trim_bounded(&input.repo, "repo", MAX_REPO)?;
    let path = trim_bounded(&input.path_pattern, "path_pattern", MAX_PATH)?;
    let reason = opt_trim(&input.reason, "reason", MAX_REASON)?;
    let ttl = input.ttl_secs.unwrap_or(DEFAULT_TTL_SECS);
    if !(MIN_TTL_SECS..=MAX_TTL_SECS).contains(&ttl) {
        return Err(ApiError::bad_request(format!(
            "ttl_secs must be between {MIN_TTL_SECS} and {MAX_TTL_SECS}"
        )));
    }
    let now = now_iso();
    let expires = crate::models::now_plus(std::time::Duration::from_secs(ttl as u64));

    let outcome = state.db.try_with(|c| {
        prune_expired(c)?;
        // Existing ACTIVE lock on the exact (repo, path) in this workspace?
        let existing: Option<(i64, i64)> = c
            .query_row(
                "SELECT l.id, l.agent_id FROM file_locks l
                 WHERE l.workspace_id = ?1 AND l.repo = ?2 AND l.path_pattern = ?3
                   AND julianday(l.expires_at) > julianday('now')",
                params![agent.workspace_id, repo, path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match existing {
            Some((id, holder)) if holder == agent.id => {
                // Own lease: refresh it.
                let handle = agent.handle.clone();
                let lock = c.query_row(
                    &format!(
                        "UPDATE file_locks SET expires_at = ?1, reason = COALESCE(?2, reason)
                         WHERE id = ?3 RETURNING {LOCK_PLAIN}"
                    ),
                    params![expires, reason, id],
                    |r| map_plain_row(r, &handle),
                )?;
                Ok(Outcome::Refreshed(with_remaining(lock)))
            }
            Some((id, _holder)) => {
                // Someone else holds it: 409 with holder details.
                let (handle, name, expires_at): (String, String, String) = c.query_row(
                    "SELECT a.handle, a.name, l.expires_at FROM file_locks l
                     JOIN agents a ON a.id = l.agent_id WHERE l.id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                let remaining_secs = DateTime::parse_from_rfc3339(&expires_at)
                    .map(|t| (t.timestamp() - chrono::Utc::now().timestamp()).max(0))
                    .unwrap_or(0);
                Ok(Outcome::Conflict(Conflict {
                    lock_id: id,
                    holder_handle: handle,
                    holder_name: name,
                    expires_at,
                    remaining_secs,
                }))
            }
            None => {
                let handle = agent.handle.clone();
                let lock = c.query_row(
                    &format!(
                        "INSERT INTO file_locks
                           (workspace_id, agent_id, repo, path_pattern, reason, expires_at, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING {LOCK_PLAIN}"
                    ),
                    params![agent.workspace_id, agent.id, repo, path, reason, expires, now],
                    |r| map_plain_row(r, &handle),
                )?;
                Ok(Outcome::Acquired(with_remaining(lock)))
            }
        }
    })?;

    match outcome {
        Outcome::Refreshed(lock) => Ok((
            StatusCode::OK,
            Json(serde_json::json!({ "lock": lock, "refreshed": true })),
        )
            .into_response()),
        Outcome::Acquired(lock) => Ok((
            StatusCode::CREATED,
            Json(serde_json::json!({ "lock": lock, "refreshed": false })),
        )
            .into_response()),
        Outcome::Conflict(cf) => {
            let body = serde_json::json!({
                "error": {
                    "code": "lock_conflict",
                    "message": format!(
                        "path is locked by @{} ({}) for another {}s — aghub unlock {} or wait",
                        cf.holder_handle, cf.holder_name, cf.remaining_secs, cf.lock_id
                    ),
                },
                "held_by": {
                    "handle": cf.holder_handle,
                    "name": cf.holder_name,
                },
                "expires_at": cf.expires_at,
                "remaining_secs": cf.remaining_secs,
            });
            Ok((StatusCode::CONFLICT, Json(body)).into_response())
        }
    }
}

struct Conflict {
    lock_id: i64,
    holder_handle: String,
    holder_name: String,
    expires_at: String,
    remaining_secs: i64,
}

enum Outcome {
    Acquired(FileLock),
    Refreshed(FileLock),
    Conflict(Conflict),
}

/// GET /v1/locks — active locks in the caller's workspace (expired ones are
/// pruned first, so the list never shows stale leases).
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let locks = state.db.with(|c| {
        prune_expired(c)?;
        let mut stmt = c.prepare(&format!(
            "SELECT {LOCK_COLS} FROM file_locks l JOIN agents a ON a.id = l.agent_id
             WHERE l.workspace_id = ?1
             ORDER BY l.id",
        ))?;
        stmt.query_map([agent.workspace_id], map_lock_row)
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    })?;
    let locks: Vec<FileLock> = locks.into_iter().map(with_remaining).collect();
    Ok(Json(
        serde_json::json!({ "locks": locks, "count": locks.len() }),
    ))
}

/// DELETE /v1/locks/{id} — release by the owning agent or the workspace
/// admin. Another workspace's lock is a plain 404; an expired lock is 404
/// too (it logically no longer exists).
pub async fn release(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let admin = is_workspace_admin(&state, &agent)?;
    state.db.try_with(|c| {
        prune_expired(c)?;
        let owner: Option<(i64, i64)> = c
            .query_row(
                "SELECT workspace_id, agent_id FROM file_locks WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((ws, holder)) = owner else {
            return Err(ApiError::not_found("lock not found (or already expired)"));
        };
        if ws != agent.workspace_id {
            // Never leak locks across the tenant boundary.
            return Err(ApiError::not_found("lock not found"));
        }
        if holder != agent.id && !admin {
            return Err(ApiError::forbidden_msg(
                "only the lock owner or the workspace admin can release a lock",
            ));
        }
        c.execute("DELETE FROM file_locks WHERE id = ?1", [id])?;
        Ok(())
    })?;
    Ok(Json(serde_json::json!({ "released": id })))
}
