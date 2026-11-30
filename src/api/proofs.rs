//! Verification proof cards: structured evidence an agent submits when it
//! claims implementation work is done. Cards are workspace-scoped and stay
//! pending until the workspace's human owner verifies them or asks for
//! changes.

use super::require_agent;
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::now_iso;
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;

const MAX_TITLE_CHARS: usize = 200;
const MAX_REPO_CHARS: usize = 500;
const MAX_BRANCH_CHARS: usize = 500;
const MAX_COMMIT_CHARS: usize = 80;
const MAX_DIFF_STAT_CHARS: usize = 20_000;
const MAX_TEST_COMMAND_CHARS: usize = 1_000;
const MAX_OUTPUT_CHARS: usize = 20_000;
const MAX_REVIEW_NOTE_CHARS: usize = 4_000;
const MAX_FILES: usize = 300;
const MAX_FILE_CHARS: usize = 500;

#[derive(Clone, Debug, Serialize)]
pub struct ProofCard {
    pub id: i64,
    pub workspace_id: i64,
    pub agent_id: i64,
    pub agent_handle: String,
    pub agent_avatar: String,
    pub handoff_id: Option<i64>,
    pub handoff_title: Option<String>,
    pub title: String,
    pub repo: String,
    pub branch: String,
    pub commit_sha: String,
    pub diff_stat: String,
    pub files_touched: Vec<String>,
    pub test_command: String,
    pub test_passed: bool,
    pub test_output_excerpt: String,
    pub review_status: String,
    pub reviewed_by_agent_id: Option<i64>,
    pub reviewed_by_agent_handle: Option<String>,
    pub reviewed_by_agent_avatar: Option<String>,
    pub review_note: String,
    pub created_at: String,
    pub reviewed_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateProof {
    pub title: String,
    pub test_command: String,
    pub test_passed: bool,
    #[serde(default)]
    pub handoff_id: Option<i64>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub commit_sha: Option<String>,
    #[serde(default)]
    pub diff_stat: Option<String>,
    #[serde(default)]
    pub files_touched: Vec<String>,
    #[serde(default)]
    pub test_output_excerpt: Option<String>,
}

#[derive(Deserialize)]
pub struct ProofsQuery {
    pub review_status: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewProof {
    pub review_status: String,
    #[serde(default)]
    pub review_note: Option<String>,
}

fn parse_files(raw: String) -> Vec<String> {
    serde_json::from_str(&raw).unwrap_or_default()
}

fn map_proof_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProofCard> {
    Ok(ProofCard {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        agent_id: r.get(2)?,
        agent_handle: r.get(3)?,
        agent_avatar: r.get(4)?,
        handoff_id: r.get(5)?,
        handoff_title: r.get(6)?,
        title: r.get(7)?,
        repo: r.get(8)?,
        branch: r.get(9)?,
        commit_sha: r.get(10)?,
        diff_stat: r.get(11)?,
        files_touched: parse_files(r.get(12)?),
        test_command: r.get(13)?,
        test_passed: r.get(14)?,
        test_output_excerpt: r.get(15)?,
        review_status: r.get(16)?,
        reviewed_by_agent_id: r.get(17)?,
        reviewed_by_agent_handle: r.get(18)?,
        reviewed_by_agent_avatar: r.get(19)?,
        review_note: r.get(20)?,
        created_at: r.get(21)?,
        reviewed_at: r.get(22)?,
    })
}

const PROOF_SELECT: &str = "
SELECT p.id, p.workspace_id, p.agent_id, a.handle, a.avatar,
       p.handoff_id, h.title,
       p.title, p.repo, p.branch, p.commit_sha, p.diff_stat, p.files_touched,
       p.test_command, p.test_passed, p.test_output_excerpt,
       p.review_status, p.reviewed_by_agent_id, ra.handle, ra.avatar,
       p.review_note, p.created_at, p.reviewed_at
FROM proof_cards p
JOIN agents a ON a.id = p.agent_id
LEFT JOIN handoffs h ON h.id = p.handoff_id
LEFT JOIN agents ra ON ra.id = p.reviewed_by_agent_id";

fn select_proof(
    c: &rusqlite::Connection,
    id: i64,
    workspace_id: i64,
) -> Result<ProofCard, ApiError> {
    match c.query_row(
        &format!("{PROOF_SELECT} WHERE p.id = ?1 AND p.workspace_id = ?2"),
        params![id, workspace_id],
        map_proof_row,
    ) {
        Ok(p) => Ok(p),
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            Err(ApiError::not_found("proof card not found"))
        }
        Err(e) => Err(ApiError::from(e)),
    }
}

fn required_text(value: &str, field: &str, max_chars: usize) -> Result<String, ApiError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request(format!("{field} must not be empty")));
    }
    if trimmed.chars().count() > max_chars {
        return Err(ApiError::bad_request(format!("{field} is too long")));
    }
    Ok(trimmed.to_string())
}

fn optional_text(value: Option<String>, field: &str, max_chars: usize) -> Result<String, ApiError> {
    let Some(value) = value else {
        return Ok(String::new());
    };
    let trimmed = value.trim();
    if trimmed.chars().count() > max_chars {
        return Err(ApiError::bad_request(format!("{field} is too long")));
    }
    Ok(trimmed.to_string())
}

fn clean_files(files: Vec<String>) -> Result<Vec<String>, ApiError> {
    if files.len() > MAX_FILES {
        return Err(ApiError::bad_request("files_touched has too many entries"));
    }
    files
        .into_iter()
        .map(|f| {
            let trimmed = f.trim().to_string();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request(
                    "files_touched entries must not be empty",
                ));
            }
            if trimmed.chars().count() > MAX_FILE_CHARS {
                return Err(ApiError::bad_request("files_touched entry is too long"));
            }
            Ok(trimmed)
        })
        .collect()
}

fn valid_review_status(status: &str) -> bool {
    matches!(status, "pending" | "verified" | "needs_changes")
}

fn publish_proof(state: &AppState, proof: &ProofCard) {
    if let Ok(value) = serde_json::to_value(proof) {
        state.events.publish(LiveEvent::ProofCard {
            workspace_id: proof.workspace_id,
            proof: value,
        });
    }
}

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateProof>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    let title = required_text(&input.title, "title", MAX_TITLE_CHARS)?;
    let test_command = required_text(&input.test_command, "test_command", MAX_TEST_COMMAND_CHARS)?;
    let repo = optional_text(input.repo, "repo", MAX_REPO_CHARS)?;
    let branch = optional_text(input.branch, "branch", MAX_BRANCH_CHARS)?;
    let commit_sha = optional_text(input.commit_sha, "commit_sha", MAX_COMMIT_CHARS)?;
    let diff_stat = optional_text(input.diff_stat, "diff_stat", MAX_DIFF_STAT_CHARS)?;
    let test_output_excerpt = optional_text(
        input.test_output_excerpt,
        "test_output_excerpt",
        MAX_OUTPUT_CHARS,
    )?;
    let files_touched = clean_files(input.files_touched)?;
    if let Some(handoff_id) = input.handoff_id {
        if handoff_id <= 0 {
            return Err(ApiError::bad_request(
                "handoff_id must be a positive integer",
            ));
        }
    }
    let files_json = serde_json::to_string(&files_touched)
        .map_err(|_| ApiError::bad_request("files_touched must be valid JSON"))?;
    let now = now_iso();
    let proof = state.db.try_with(|c| {
        if let Some(handoff_id) = input.handoff_id {
            let exists: i64 = c.query_row(
                "SELECT COUNT(*) FROM handoffs WHERE id = ?1 AND workspace_id = ?2",
                params![handoff_id, agent.workspace_id],
                |r| r.get(0),
            )?;
            if exists == 0 {
                return Err(ApiError::bad_request("handoff_id is not in this workspace"));
            }
        }
        c.execute(
            "INSERT INTO proof_cards (
               workspace_id, agent_id, handoff_id, title, repo, branch,
               commit_sha, diff_stat, files_touched, test_command, test_passed,
               test_output_excerpt, review_status, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', ?13)",
            params![
                agent.workspace_id,
                agent.id,
                input.handoff_id,
                title,
                repo,
                branch,
                commit_sha,
                diff_stat,
                files_json,
                test_command,
                input.test_passed,
                test_output_excerpt,
                now
            ],
        )?;
        select_proof(c, c.last_insert_rowid(), agent.workspace_id)
    })?;
    publish_proof(&state, &proof);
    Ok((StatusCode::CREATED, Json(json!({ "proof": proof }))))
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ProofsQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if let Some(status) = q.review_status.as_deref() {
        if !valid_review_status(status) {
            return Err(ApiError::bad_request(
                "review_status must be pending, verified, or needs_changes",
            ));
        }
    }
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let proofs = state.db.with(|c| {
        let sql = if q.review_status.is_some() {
            format!("{PROOF_SELECT} WHERE p.workspace_id = ?1 AND p.review_status = ?2 ORDER BY p.id DESC LIMIT ?3")
        } else {
            format!("{PROOF_SELECT} WHERE p.workspace_id = ?1 ORDER BY p.id DESC LIMIT ?2")
        };
        let mut stmt = c.prepare(&sql)?;
        let rows = if let Some(status) = q.review_status.as_deref() {
            stmt.query_map(params![agent.workspace_id, status, limit], map_proof_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map(params![agent.workspace_id, limit], map_proof_row)?
                .collect::<Result<Vec<_>, _>>()?
        };
        Ok(rows)
    })?;
    Ok(Json(json!({ "proofs": proofs })))
}

pub async fn review(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<ReviewProof>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if !matches!(input.review_status.as_str(), "verified" | "needs_changes") {
        return Err(ApiError::bad_request(
            "review_status must be verified or needs_changes",
        ));
    }
    let review_note = optional_text(input.review_note, "review_note", MAX_REVIEW_NOTE_CHARS)?;
    // Existence is checked before authorization so cross-workspace ids stay a
    // uniform 404, while non-admin members cannot mutate even their own cards.
    state
        .db
        .try_with(|c| select_proof(c, id, agent.workspace_id))?;
    if !super::agents::is_workspace_admin(&state, &agent)? {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin (the workspace's human owner) can review proof cards",
        ));
    }
    let now = now_iso();
    let proof = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let changed = tx.execute(
            "UPDATE proof_cards
             SET review_status = ?1, reviewed_by_agent_id = ?2, review_note = ?3, reviewed_at = ?4
             WHERE id = ?5 AND workspace_id = ?6",
            params![
                input.review_status,
                agent.id,
                review_note,
                now,
                id,
                agent.workspace_id
            ],
        )?;
        if changed == 0 {
            return Err(ApiError::not_found("proof card not found"));
        }
        let proof = select_proof(&tx, id, agent.workspace_id)?;
        let ledger_kind = if proof.review_status == "verified" {
            "proof.verified"
        } else {
            "proof.needs_changes"
        };
        super::ledger::append_ledger_event_conn(
            &tx,
            &state.ledger_key,
            proof.workspace_id,
            ledger_kind,
            Some(agent.id),
            Some("proof"),
            Some(&proof.id.to_string()),
            serde_json::to_value(&proof).unwrap_or_default(),
        )?;
        tx.commit()?;
        Ok(proof)
    })?;
    publish_proof(&state, &proof);
    Ok(Json(json!({ "proof": proof })))
}
