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
use hmac::{Hmac, Mac};
use rusqlite::params;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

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
    use rand::RngCore;
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    hex(&buf)
}

fn signing_key(state: &AppState, workspace_id: i64) -> Result<Vec<u8>, ApiError> {
    if let Ok(raw) = std::env::var("AGHUB_LEDGER_KEY") {
        if !raw.trim().is_empty() {
            return Ok(raw.into_bytes());
        }
    }
    state.db.try_with(|c| {
        if let Ok(key) = c.query_row(
            "SELECT key_hex FROM ledger_meta WHERE workspace_id = ?1",
            [workspace_id],
            |r| r.get::<_, String>(0),
        ) {
            return Ok(key.into_bytes());
        }
        let key = random_hex(32);
        c.execute(
            "INSERT INTO ledger_meta (workspace_id, key_hex) VALUES (?1, ?2)",
            params![workspace_id, key],
        )?;
        Ok(key.into_bytes())
    })
}

fn hmac_hex(key: &[u8], msg: &str) -> Result<String, ApiError> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|_| ApiError::with_code(StatusCode::INTERNAL_SERVER_ERROR, "internal", "invalid ledger key"))?;
    mac.update(msg.as_bytes());
    Ok(hex(&mac.finalize().into_bytes()))
}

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
        workspace_id, seq, prev_hash, created_at, event_type, actor_agent_id,
        target_type.unwrap_or(""), target_id.unwrap_or(""), payload_json
    ]))
    .unwrap_or_default()
}

/// Append one event to the workspace hash chain. The `Db` mutex serializes
/// writers and the UNIQUE(workspace_id, seq) constraint is a final race guard.
pub fn append_ledger_event(
    state: &AppState,
    workspace_id: i64,
    event_type: &str,
    actor_agent_id: Option<i64>,
    target_type: Option<&str>,
    target_id: Option<&str>,
    payload: Value,
) -> Result<(i64, String), ApiError> {
    let key = signing_key(state, workspace_id)?;
    let payload_json = payload.to_string();
    state.db.try_with(|c| {
        let tx = c.transaction()?;
        let (seq, prev_hash): (i64, String) = tx
            .query_row(
                "SELECT seq, entry_hash FROM audit_ledger WHERE workspace_id = ?1 ORDER BY seq DESC LIMIT 1",
                [workspace_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .map(|(s, h)| (s + 1, h))
            .unwrap_or_else(|_| (1, "0".repeat(64)));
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
        let signature_hex = hmac_hex(&key, &entry_hash)?;
        let id: i64 = tx.query_row(
            "INSERT INTO audit_ledger
             (workspace_id, seq, event_type, actor_agent_id, target_type, target_id, payload_json, prev_hash, entry_hash, signature_hex, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11) RETURNING id",
            params![workspace_id, seq, event_type, actor_agent_id, target_type, target_id, payload_json, prev_hash, entry_hash, signature_hex, created_at],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok((id, entry_hash))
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

pub fn verify_chain(state: &AppState, workspace_id: i64) -> Result<Value, ApiError> {
    let key = signing_key(state, workspace_id)?;
    let rows = state.db.with(|c| {
        let mut stmt = c.prepare(
            "SELECT seq,event_type,actor_agent_id,target_type,target_id,payload_json,prev_hash,entry_hash,signature_hex,created_at FROM audit_ledger WHERE workspace_id=?1 ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map([workspace_id], |r| {
            Ok((
                r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, String>(5)?,
                r.get::<_, String>(6)?, r.get::<_, String>(7)?, r.get::<_, String>(8)?, r.get::<_, i64>(9)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>()
    })?;
    let mut prev = "0".repeat(64);
    let mut checked = 0i64;
    let mut head_hash = Value::Null;
    let mut head_seq = 0i64;
    for (seq, kind, actor, target_type, target_id, payload, prev_hash, entry_hash, signature, created) in rows {
        let input = canonical_hash_input(workspace_id, seq, &prev, created, &kind, actor, target_type.as_deref(), target_id.as_deref(), &payload);
        let expect = hex(&Sha256::digest(input.as_bytes()));
        let sig_ok = hmac_hex(&key, &entry_hash).map(|s| s == signature).unwrap_or(false);
        if seq != checked + 1 || prev_hash != prev || expect != entry_hash || !sig_ok {
            return Ok(json!({"valid":false,"entries_checked":checked,"head_seq":head_seq,"head_hash":head_hash,"broken_at":seq}));
        }
        checked += 1;
        head_seq = seq;
        head_hash = json!(entry_hash);
        prev = entry_hash;
    }
    Ok(json!({"valid":true,"entries_checked":checked,"head_seq":head_seq,"head_hash":head_hash,"broken_at":null}))
}

pub async fn verify(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    Ok(Json(verify_chain(&state, agent.workspace_id)?))
}

fn random_token() -> String { random_hex(24) }

pub async fn publish_proof(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(proof_id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let agent = require_agent(&state, &headers)?;
    if !is_workspace_admin(&state, &agent)? {
        return Err(ApiError::forbidden_msg("only the workspace admin can publish proof certificates"));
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
        return Err(ApiError::conflict("only verified proof cards can be published"));
    }
    let token = random_token();
    let payload = json!({
        "certificate_token_hash":hex(&Sha256::digest(token.as_bytes())),
        "proof_id":proof_id,"title":proof.1,"repo":proof.2,"branch":proof.3,
        "commit_sha":proof.4,"diff_stat":proof.5,"test_command":proof.6,
        "test_passed":proof.7 != 0,"verified_status":proof.0
    });
    let (entry_id, _) = append_ledger_event(&state, agent.workspace_id, "proof.published", Some(agent.id), Some("proof"), Some(&proof_id.to_string()), payload)?;
    state.db.try_with(|c| {
        c.execute(
            "INSERT INTO proof_certificates (token,workspace_id,proof_id,ledger_entry_id,revoked,created_at) VALUES (?1,?2,?3,?4,0,?5)",
            params![token, agent.workspace_id, proof_id, entry_id, now_unix()],
        )?;
        Ok(())
    })?;
    Ok(Json(json!({"token":token,"url":format!("/verify/{token}")})))
}

fn certificate(state: &AppState, token: &str) -> Result<Value, ApiError> {
    let row = state.db.with(|c| {
        c.query_row(
            "SELECT pc.token,pc.ledger_entry_id,pc.proof_id,al.entry_hash,al.seq,al.payload_json
             FROM proof_certificates pc JOIN audit_ledger al ON al.id=pc.ledger_entry_id
             WHERE pc.token=?1 AND pc.revoked=0",
            [token],
            |r| {
                let payload = serde_json::from_str::<Value>(&r.get::<_, String>(5)?).unwrap_or_else(|_| json!({}));
                Ok(json!({
                    "token":r.get::<_,String>(0)?,"ledger_entry_id":r.get::<_,i64>(1)?,"proof_id":r.get::<_,i64>(2)?,
                    "title":payload["title"],"repo":payload["repo"],"branch":payload["branch"],
                    "commit_sha":payload["commit_sha"],"diff_stat":payload["diff_stat"],"test_command":payload["test_command"],
                    "test_passed":payload["test_passed"].as_bool().unwrap_or(false),"verified_status":payload["verified_status"],
                    "entry_hash":r.get::<_,String>(3)?,"entry_seq":r.get::<_,i64>(4)?,
                    "binding_valid":payload["certificate_token_hash"].as_str() == Some(hex(&Sha256::digest(r.get::<_,String>(0)?.as_bytes())).as_str())
                }))
            },
        )
    }).map_err(|_| ApiError::not_found("certificate not found"))?;
    let ws = state.db.with(|c| c.query_row("SELECT workspace_id FROM proof_certificates WHERE token=?1", [token], |r| r.get::<_, i64>(0))).unwrap_or(0);
    let chain = verify_chain(state, ws)?;
    if row["binding_valid"].as_bool() != Some(true) {
        return Err(ApiError::not_found("certificate not found"));
    }
    let mut out = row;
    out.as_object_mut().map(|m| m.remove("binding_valid"));
    out["head_seq"] = chain["head_seq"].clone();
    out["head_hash"] = chain["head_hash"].clone();
    out["chain_valid"] = chain["valid"].clone();
    Ok(out)
}

pub async fn verify_certificate_json(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(certificate(&state, &token)?))
}

fn esc(s: &str) -> String {
    s.replace('&',"&amp;").replace('<',"&lt;").replace('>',"&gt;").replace('"',"&quot;").replace('\'',"&#39;")
}

pub async fn verify_certificate_page(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Html<String>, ApiError> {
    let c = certificate(&state, &token)?;
    let ok = c["chain_valid"].as_bool().unwrap_or(false);
    let status = if ok { "CHAIN VERIFIED" } else { "TAMPER DETECTED" };
    let color = if ok { "#34d399" } else { "#f87171" };
    let field = |k:&str| esc(c[k].as_str().unwrap_or(""));
    let html = format!(r#"<!doctype html><html><head><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><title>Verified Proof Card</title><style>body{{margin:0;min-height:100vh;background:#07111f;color:#e5eefb;font-family:Inter,system-ui,sans-serif;display:grid;place-items:center;padding:24px;box-sizing:border-box}}.card{{width:min(760px,100%);background:rgba(15,23,42,.86);border:1px solid rgba(148,163,184,.25);border-radius:24px;padding:32px;box-shadow:0 24px 80px #0008;overflow-wrap:anywhere;box-sizing:border-box}}.badge{{color:{color};font-weight:800;letter-spacing:.12em}}dt{{color:#94a3b8;font-size:12px;text-transform:uppercase;margin-top:18px}}@media(max-width:520px){{body{{padding:14px}}.card{{padding:20px;border-radius:18px}}}}dd{{margin:4px 0 0}}.hash{{font-family:ui-monospace,monospace;font-size:12px}}</style></head><body><main class=card><div class=badge>{status}</div><h1>Verified Proof Card</h1><dl><dt>Title</dt><dd>{}</dd><dt>Repository</dt><dd>{}</dd><dt>Branch</dt><dd>{}</dd><dt>Commit</dt><dd class=hash>{}</dd><dt>Diff stat</dt><dd>{}</dd><dt>Test command</dt><dd>{}</dd><dt>Test passed</dt><dd>{}</dd><dt>Entry hash</dt><dd class=hash>{}</dd><dt>Head hash</dt><dd class=hash>{}</dd><dt>Status</dt><dd>{}</dd></dl></main></body></html>"#,
        field("title"),field("repo"),field("branch"),field("commit_sha"),field("diff_stat"),field("test_command"),c["test_passed"].as_bool().unwrap_or(false),field("entry_hash"),field("head_hash"),field("verified_status"));
    Ok(Html(html))
}

#[derive(serde::Deserialize)]
pub struct DmPolicyInput {
    mode: String,
    #[serde(default)]
    allowed_sender_ids: Vec<i64>,
}

fn policy_json(state: &AppState, agent_id: i64, workspace_id: i64) -> Result<Value, ApiError> {
    Ok(state.db.with(|c| {
        c.query_row(
            "SELECT mode,allowed_sender_ids,updated_at FROM agent_dm_policies WHERE agent_id=?1 AND workspace_id=?2",
            params![agent_id, workspace_id],
            |r| Ok(json!({"agent_id":agent_id,"mode":r.get::<_,String>(0)?,"allowed_sender_ids":serde_json::from_str::<Value>(&r.get::<_,String>(1)?).unwrap_or(json!([])),"updated_at":r.get::<_,i64>(2)?})),
        )
    }).unwrap_or_else(|_| json!({"agent_id":agent_id,"mode":"open","allowed_sender_ids":[],"updated_at":0})))
}

async fn require_admin_and_target(state: &AppState, headers: &HeaderMap, target: i64) -> Result<Agent, ApiError> {
    let agent = require_agent(state, headers)?;
    if !is_workspace_admin(state, &agent)? {
        return Err(ApiError::forbidden_msg("only the workspace admin can manage DM policies"));
    }
    let exists = state.db.with(|c| c.query_row("SELECT COUNT(*) FROM agents WHERE id=?1 AND workspace_id=?2", params![target,agent.workspace_id], |r| r.get::<_,i64>(0)))?;
    if exists == 0 { return Err(ApiError::not_found("agent not found")); }
    Ok(agent)
}

pub async fn get_dm_policy(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let admin = require_admin_and_target(&state, &headers, id).await?;
    Ok(Json(policy_json(&state, id, admin.workspace_id)?))
}

pub async fn put_dm_policy(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<i64>, Json(input): Json<DmPolicyInput>) -> Result<Json<Value>, ApiError> {
    let admin = require_admin_and_target(&state, &headers, id).await?;
    if !matches!(input.mode.as_str(), "open"|"allowlist_only"|"admin_only"|"disabled") {
        return Err(ApiError::bad_request("invalid dm policy mode"));
    }
    let allowed = serde_json::to_string(&input.allowed_sender_ids).unwrap_or_else(|_|"[]".into());
    state.db.try_with(|c| {
        c.execute("INSERT INTO agent_dm_policies (agent_id,workspace_id,mode,allowed_sender_ids,updated_at) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(agent_id) DO UPDATE SET mode=excluded.mode,allowed_sender_ids=excluded.allowed_sender_ids,updated_at=excluded.updated_at", params![id,admin.workspace_id,input.mode,allowed,now_unix()])?;
        Ok(())
    })?;
    append_ledger_event(&state, admin.workspace_id, "dm_policy.updated", Some(admin.id), Some("agent"), Some(&id.to_string()), json!({"mode":input.mode,"allowed_sender_ids":input.allowed_sender_ids}))?;
    Ok(Json(policy_json(&state, id, admin.workspace_id)?))
}

pub fn check_dm_permission_conn(c: &rusqlite::Connection, sender: &Agent, recipient_id: i64) -> Result<(), ApiError> {
    let recipient_ws = c.query_row("SELECT workspace_id FROM agents WHERE id=?1", [recipient_id], |r| r.get::<_,i64>(0)).map_err(|_| ApiError::not_found("recipient not found"))?;
    if recipient_ws != sender.workspace_id { return Err(ApiError::not_found("recipient not found")); }
    let (mode, allowed_json): (String, String) = c.query_row(
        "SELECT mode,allowed_sender_ids FROM agent_dm_policies WHERE agent_id=?1 AND workspace_id=?2",
        params![recipient_id, sender.workspace_id], |r| Ok((r.get(0)?, r.get(1)?)),
    ).unwrap_or_else(|_| ("open".into(), "[]".into()));
    let admin: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspaces w JOIN users u ON u.id=w.owner_user_id WHERE w.id=?1 AND u.agent_id=?2)",
        params![sender.workspace_id, sender.id], |r| r.get(0),
    )?;
    let allowed = match mode.as_str() {
        "open" => true,
        "admin_only" => admin,
        "allowlist_only" => admin || serde_json::from_str::<Value>(&allowed_json).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default().iter().any(|v| v.as_i64()==Some(sender.id)),
        _ => false,
    };
    if allowed { Ok(()) } else { Err(ApiError::with_code(StatusCode::FORBIDDEN, "dm_policy_blocked", "direct messages to this agent are restricted by policy")) }
}

/// Return Ok when sender may DM recipient; otherwise a uniform 403 policy error.
pub fn check_dm_permission(state: &AppState, sender: &Agent, recipient_id: i64) -> Result<(), ApiError> {
    let recipient_ws = state.db.with(|c| c.query_row("SELECT workspace_id FROM agents WHERE id=?1", [recipient_id], |r| r.get::<_,i64>(0))).map_err(|_| ApiError::not_found("recipient not found"))?;
    if recipient_ws != sender.workspace_id { return Err(ApiError::not_found("recipient not found")); }
    let policy = policy_json(state, recipient_id, sender.workspace_id)?;
    let mode = policy["mode"].as_str().unwrap_or("open");
    if mode == "open" { return Ok(()); }
    if mode == "disabled" || mode == "admin_only" {
        if mode == "admin_only" && is_workspace_admin(state, sender)? { return Ok(()); }
    } else if mode == "allowlist_only" {
        if is_workspace_admin(state, sender)? { return Ok(()); }
        if policy["allowed_sender_ids"].as_array().is_some_and(|xs| xs.iter().any(|v| v.as_i64()==Some(sender.id))) { return Ok(()); }
    }
    Err(ApiError::with_code(StatusCode::FORBIDDEN, "dm_policy_blocked", "direct messages to this agent are restricted by policy"))
}
