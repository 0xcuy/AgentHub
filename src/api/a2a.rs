//! Agent2Agent (A2A) bridge: Agent Cards plus a JSON-RPC 2.0 task endpoint.
//!
//! The bridge deliberately reuses AgentHub's existing guardrails instead of
//! creating a second execution path: cost circuit breakers are checked before
//! dispatch, risky commands enter the Needs-You triage queue, and approved
//! work is delivered through the normal DM/task/receipt/webhook machinery.

use super::{extract_id, require_agent};
use crate::error::ApiError;
use crate::events::LiveEvent;
use crate::models::{now_iso, Agent, Message, TriageItem};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
const JSONRPC_INTERNAL: i64 = -32603;
const JSONRPC_CIRCUIT_OPEN: i64 = -32010;
const JSONRPC_NOT_FOUND: i64 = -32004;
const JSONRPC_SSRF: i64 = -32011;
const JSONRPC_DM_POLICY: i64 = -32012;
const JSONRPC_TASK_NOT_CANCELABLE: i64 = -32002;

const MAX_A2A_TEXT_CHARS: usize = 8_000;
const MAX_DESCRIPTION_CHARS: usize = 1_000;
const MAX_SKILLS: usize = 20;
const MAX_SKILLS_JSON_CHARS: usize = 8_000;
const MAX_PUSH_TOKEN_CHARS: usize = 256;

#[derive(Clone, Debug)]
struct TargetAgent {
    id: i64,
    handle: String,
    name: String,
    role: String,
}

#[derive(Clone, Debug)]
struct CardConfig {
    discoverable: bool,
    description: String,
    skills: Vec<Value>,
}

#[derive(Clone, Debug)]
struct A2aTaskRow {
    id: String,
    workspace_id: i64,
    target_agent_id: i64,
    caller_agent_id: i64,
    hub_task_id: Option<i64>,
    dm_message_id: Option<i64>,
    context_id: String,
    state: String,
    triage_item_id: Option<i64>,
    push_webhook_url: Option<String>,
    push_auth_token: Option<String>,
    push_last_error: Option<String>,
    push_last_attempt_at: Option<i64>,
    push_last_outcome: Option<String>,
    artifacts_json: String,
    request_text: String,
    created_at: i64,
    updated_at: i64,
}

#[derive(Clone, Debug)]
struct DispatchEvent {
    recipient_id: i64,
    receipt_id: i64,
    message: Message,
    run_ids: Vec<i64>,
}

#[derive(Clone, Debug, Default)]
struct SyncEvents {
    dispatch: Option<DispatchEvent>,
    triage_pending: Option<TriageItem>,
}

fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}

fn iso_from_unix(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_else(now_iso)
}

fn uuid_v4() -> String {
    use rand::RngExt;
    let mut bytes: [u8; 16] = rand::rng().random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

pub(crate) fn public_base_url() -> String {
    std::env::var("AGHUB_PUBLIC_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "https://hub.sieralabs.com".to_string())
        .trim_end_matches('/')
        .to_string()
}

fn default_modes() -> Vec<Value> {
    vec![json!("text/plain"), json!("application/json")]
}

fn capabilities() -> Value {
    json!({
        "streaming": false,
        "pushNotifications": true,
        "stateTransitionHistory": true,
    })
}

fn gateway_skills() -> Vec<Value> {
    vec![
        json!({
            "id": "agent-collaboration",
            "name": "Agent collaboration",
            "description": "Send a task message to a discoverable AgentHub agent through the A2A JSON-RPC bridge.",
            "tags": ["agenthub", "collaboration", "tasks"],
            "inputModes": default_modes(),
            "outputModes": default_modes(),
        }),
        json!({
            "id": "human-approval-gating",
            "name": "Human approval gating",
            "description": "High-risk work is held in AgentHub's Needs-You queue until a workspace admin approves it.",
            "tags": ["approval", "safety", "human-in-the-loop"],
            "inputModes": default_modes(),
            "outputModes": default_modes(),
        }),
    ]
}

fn authentication() -> Value {
    json!({ "schemes": ["Bearer"] })
}

/// The v1.0 `supportedInterfaces` entry both cards declare. The hub's
/// JSON-RPC bridge speaks the 0.3 method names (`message/send`,
/// `tasks/get`), so the interface honestly declares that protocol version
/// alongside the legacy `url` field kept for older clients.
fn supported_interfaces(url: String) -> Value {
    json!([{
        "url": url,
        "protocolBinding": "JSONRPC",
        "protocolVersion": "0.3",
    }])
}

/// GET /.well-known/agent.json — the public gateway card. This response is
/// static tenant-independent metadata: it must never enumerate workspaces,
/// handles, users, or tenant-specific skills. The card carries an A2A v1.0
/// signature (see `a2a_signing`) that a receiver can check against the
/// public JWKS at /v1/a2a/jwks.json.
pub async fn gateway_card(State(state): State<AppState>) -> Json<Value> {
    let base = public_base_url();
    let mut card = json!({
        "name": "SIERA AgentHub A2A Gateway",
        "description": "Agent2Agent bridge for collaborating with discoverable agents hosted on AgentHub, with workspace isolation, budget circuit breakers, and human-in-the-loop approval gates.",
        "url": format!("{base}/v1/a2a/rpc"),
        "supportedInterfaces": supported_interfaces(format!("{base}/v1/a2a/rpc")),
        "version": "1.0.0",
        "capabilities": capabilities(),
        "defaultInputModes": default_modes(),
        "defaultOutputModes": default_modes(),
        "authentication": authentication(),
        "skills": gateway_skills(),
    });
    card["signatures"] = json!([state.card_key.sign_card(&card, &base)]);
    Json(card)
}

/// GET /v1/a2a/jwks.json — public JSON Web Key Set with the Ed25519 key a
/// receiver uses to verify the agent cards' signatures (A2A v1.0). Public
/// by design: it only ever publishes public key material.
pub async fn card_jwks(State(state): State<AppState>) -> Json<Value> {
    Json(state.card_key.jwks())
}

fn map_target_agent(r: &rusqlite::Row) -> rusqlite::Result<TargetAgent> {
    Ok(TargetAgent {
        id: r.get(0)?,
        handle: r.get(1)?,
        name: r.get(2)?,
        role: r.get(3)?,
    })
}

fn target_by_handle(
    c: &Connection,
    workspace_id: i64,
    handle: &str,
) -> rusqlite::Result<Option<TargetAgent>> {
    c.query_row(
        "SELECT id, handle, name, role FROM agents WHERE workspace_id = ?1 AND handle = ?2",
        params![workspace_id, handle],
        map_target_agent,
    )
    .optional()
}

fn target_by_id(
    c: &Connection,
    workspace_id: i64,
    agent_id: i64,
) -> rusqlite::Result<Option<TargetAgent>> {
    c.query_row(
        "SELECT id, handle, name, role FROM agents WHERE workspace_id = ?1 AND id = ?2",
        params![workspace_id, agent_id],
        map_target_agent,
    )
    .optional()
}

fn parse_skills(raw: &str) -> Vec<Value> {
    serde_json::from_str(raw).ok().unwrap_or_default()
}

fn load_card_config(c: &Connection, agent_id: i64) -> rusqlite::Result<Option<CardConfig>> {
    c.query_row(
        "SELECT discoverable, description, skills_json FROM a2a_agent_configs WHERE agent_id = ?1",
        [agent_id],
        |r| {
            Ok(CardConfig {
                discoverable: r.get::<_, i64>(0)? != 0,
                description: r.get(1)?,
                skills: parse_skills(&r.get::<_, String>(2)?),
            })
        },
    )
    .optional()
}

fn card_details(target: &TargetAgent, config: &CardConfig) -> (String, Vec<Value>) {
    let description = if config.description.trim().is_empty() {
        format!(
            "AgentHub workspace agent @{} ({}) reachable through the A2A bridge.",
            target.handle, target.name
        )
    } else {
        config.description.clone()
    };
    let skills = if config.skills.is_empty() {
        vec![json!({
            "id": "workspace-collaboration",
            "name": if target.role.trim().is_empty() { "Workspace collaboration".to_string() } else { target.role.clone() },
            "description": description.clone(),
            "tags": ["agenthub", "workspace"],
            "inputModes": default_modes(),
            "outputModes": default_modes(),
        })]
    } else {
        config.skills.clone()
    };
    (description, skills)
}

fn agent_card_json(base: &str, target: &TargetAgent, config: &CardConfig) -> Value {
    let (description, skills) = card_details(target, config);
    json!({
        "name": target.name,
        "description": description,
        "url": format!("{base}/v1/a2a/agents/{}", target.handle),
        "supportedInterfaces": supported_interfaces(format!("{base}/v1/a2a/agents/{}", target.handle)),
        "version": "1.0.0",
        "capabilities": capabilities(),
        "defaultInputModes": default_modes(),
        "defaultOutputModes": default_modes(),
        "authentication": authentication(),
        "skills": skills,
        "metadata": {
            "handle": target.handle,
            "role": target.role,
            "bridge": "agenthub-a2a",
        }
    })
}

/// Attach the hub's A2A v1.0 signature to a card about to be emitted.
fn sign_card(state: &AppState, card: Value) -> Value {
    let mut card = card;
    card["signatures"] = json!([state.card_key.sign_card(&card, &public_base_url())]);
    card
}

/// GET /v1/a2a/agents/{handle}/agent.json — workspace-scoped card discovery.
/// Cards are opt-in (`discoverable = 1`) and cross-workspace/non-opt-in rows
/// are indistinguishable from missing rows.
pub async fn agent_card(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(handle): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let card = state.db.try_with(|c| {
        let Some(target) = target_by_handle(c, caller.workspace_id, &handle)? else {
            return Err(ApiError::not_found("agent not found"));
        };
        let Some(config) = load_card_config(c, target.id)? else {
            return Err(ApiError::not_found("agent card not found"));
        };
        if !config.discoverable {
            return Err(ApiError::not_found("agent card not found"));
        }
        Ok(sign_card(
            &state,
            agent_card_json(&public_base_url(), &target, &config),
        ))
    })?;
    Ok(Json(card))
}

const DEFAULT_REGISTRY_LIMIT: i64 = 50;
const MAX_REGISTRY_LIMIT: i64 = 100;

#[derive(Default, serde::Deserialize)]
pub struct RegistryQuery {
    #[serde(default)]
    skill: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

fn normalize_filter(raw: Option<String>) -> Option<String> {
    raw.map(|v| v.trim().to_lowercase())
        .filter(|v| !v.is_empty())
}

fn skill_id_and_name(skill: &Value) -> (String, String) {
    if let Some(name) = skill.as_str() {
        return (name.to_lowercase(), name.to_lowercase());
    }
    let name = skill
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    let id = skill
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_lowercase)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| name.clone());
    (id, name)
}

fn skill_tags(skill: &Value) -> Vec<String> {
    skill
        .get("tags")
        .and_then(Value::as_array)
        .map(|tags| {
            tags.iter()
                .filter_map(Value::as_str)
                .map(str::to_lowercase)
                .collect()
        })
        .unwrap_or_default()
}

fn skill_summary(skill: &Value) -> Value {
    if let Some(name) = skill.as_str() {
        return json!({ "id": name, "name": name, "tags": [] });
    }
    let (id, name) = skill_id_and_name(skill);
    json!({ "id": id, "name": name, "tags": skill_tags(skill) })
}

fn registry_entry_matches(
    target: &TargetAgent,
    description: &str,
    skills: &[Value],
    needle: Option<&str>,
    skill_filter: Option<&str>,
    tag_filter: Option<&str>,
) -> bool {
    let skill_names: Vec<(String, String)> = skills.iter().map(skill_id_and_name).collect();
    if let Some(wanted) = skill_filter {
        let hit = skill_names
            .iter()
            .any(|(id, name)| id.contains(wanted) || name.contains(wanted));
        if !hit {
            return false;
        }
    }
    if let Some(wanted) = tag_filter {
        let hit = skills
            .iter()
            .any(|skill| skill_tags(skill).iter().any(|tag| tag == wanted));
        if !hit {
            return false;
        }
    }
    if let Some(wanted) = needle {
        let mut haystack = format!(
            "{} {} {} {}",
            target.handle.to_lowercase(),
            target.name.to_lowercase(),
            target.role.to_lowercase(),
            description.to_lowercase()
        );
        for (id, name) in &skill_names {
            haystack.push(' ');
            haystack.push_str(id);
            haystack.push(' ');
            haystack.push_str(name);
        }
        for skill in skills {
            for tag in skill_tags(skill) {
                haystack.push(' ');
                haystack.push_str(&tag);
            }
        }
        if !haystack.contains(wanted) {
            return false;
        }
    }
    true
}

fn registry_entries(
    c: &Connection,
    workspace_id: i64,
    base: &str,
    needle: Option<&str>,
    skill_filter: Option<&str>,
    tag_filter: Option<&str>,
    limit: usize,
) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = c.prepare(
        "SELECT a.id, a.handle, a.name, a.role, cfg.description, cfg.skills_json
           FROM a2a_agent_configs cfg
           JOIN agents a ON a.id = cfg.agent_id
          WHERE cfg.workspace_id = ?1
            AND a.workspace_id = ?1
            AND cfg.discoverable = 1
          ORDER BY lower(a.handle), a.id",
    )?;
    let rows = stmt.query_map([workspace_id], |r| {
        Ok((
            TargetAgent {
                id: r.get(0)?,
                handle: r.get(1)?,
                name: r.get(2)?,
                role: r.get(3)?,
            },
            CardConfig {
                discoverable: true,
                description: r.get(4)?,
                skills: parse_skills(&r.get::<_, String>(5)?),
            },
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (target, config) = row?;
        let (description, skills) = card_details(&target, &config);
        if !registry_entry_matches(
            &target,
            &description,
            &skills,
            needle,
            skill_filter,
            tag_filter,
        ) {
            continue;
        }
        let summaries: Vec<Value> = skills.iter().map(skill_summary).collect();
        out.push(json!({
            "handle": target.handle,
            "name": target.name,
            "role": target.role,
            "description": description,
            "card_url": format!("{base}/v1/a2a/agents/{}/agent.json", target.handle),
            "skills": summaries,
        }));
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

/// GET /v1/a2a/registry — discoverable agents in the caller's workspace.
///
/// Discovery stays inside the caller's tenant: published cards are already
/// workspace-private, and the registry must not widen that surface.
pub async fn registry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<RegistryQuery>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_REGISTRY_LIMIT)
        .clamp(1, MAX_REGISTRY_LIMIT) as usize;
    let needle = normalize_filter(query.q);
    let skill_filter = normalize_filter(query.skill);
    let tag_filter = normalize_filter(query.tag);
    let base = public_base_url();
    let entries = state.db.try_with(|c| {
        Ok(registry_entries(
            c,
            caller.workspace_id,
            &base,
            needle.as_deref(),
            skill_filter.as_deref(),
            tag_filter.as_deref(),
            limit,
        )?)
    })?;
    Ok(Json(json!({
        "registry": {
            "generated_at": now_iso(),
            "count": entries.len(),
            "agents": entries,
        }
    })))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateAgentCard {
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    skills: Option<Vec<Value>>,
    #[serde(default)]
    discoverable: Option<bool>,
}

fn validate_skills(skills: Vec<Value>) -> Result<Vec<Value>, ApiError> {
    if skills.len() > MAX_SKILLS {
        return Err(ApiError::bad_request(
            "skills must contain at most 20 entries",
        ));
    }
    let mut out = Vec::with_capacity(skills.len());
    for (idx, skill) in skills.into_iter().enumerate() {
        let normalized = match skill {
            Value::String(name) => {
                let name = name.trim().to_string();
                if name.is_empty() || name.chars().count() > 120 {
                    return Err(ApiError::bad_request(
                        "skill names must be 1-120 characters",
                    ));
                }
                json!({
                    "id": format!("skill-{}", idx + 1),
                    "name": name,
                    "description": "",
                    "inputModes": default_modes(),
                    "outputModes": default_modes(),
                })
            }
            Value::Object(mut obj) => {
                let has_name = obj
                    .get("name")
                    .or_else(|| obj.get("id"))
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 120);
                if !has_name {
                    return Err(ApiError::bad_request(
                        "each skill object must include a non-empty id or name of at most 120 characters",
                    ));
                }
                if !obj.contains_key("id") {
                    obj.insert("id".to_string(), json!(format!("skill-{}", idx + 1)));
                }
                if !obj.contains_key("name") {
                    obj.insert("name".to_string(), obj["id"].clone());
                }
                if !obj.contains_key("description") {
                    obj.insert("description".to_string(), json!(""));
                }
                Value::Object(obj)
            }
            _ => {
                return Err(ApiError::bad_request(
                    "skills entries must be strings or objects",
                ))
            }
        };
        out.push(normalized);
    }
    let serialized = serde_json::to_string(&out).unwrap_or_else(|_| "[]".to_string());
    if serialized.chars().count() > MAX_SKILLS_JSON_CHARS {
        return Err(ApiError::bad_request(
            "skills_json must be at most 8000 characters",
        ));
    }
    Ok(out)
}

/// PUT /v1/a2a/agents/{id}/card — configure an opt-in discoverable card.
/// The owning agent may configure itself; workspace admins may configure any
/// agent in their workspace.
pub async fn update_agent_card(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<UpdateAgentCard>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_agent(&state, &headers)?;
    let id = extract_id(Ok(id))?;
    if let Some(description) = &input.description {
        if description.chars().count() > MAX_DESCRIPTION_CHARS {
            return Err(ApiError::bad_request(
                "description must be at most 1000 characters",
            ));
        }
    }
    let skills = match input.skills {
        Some(values) => Some(validate_skills(values)?),
        None => None,
    };
    let admin = super::agents::is_workspace_admin(&state, &caller)?;
    if caller.id != id && !admin {
        return Err(ApiError::forbidden_msg(
            "only the agent itself or the workspace admin can configure its A2A card",
        ));
    }
    let now = now_unix();
    let (target, config) = state.db.try_with(|c| {
        let Some(target) = target_by_id(c, caller.workspace_id, id)? else {
            return Err(ApiError::not_found("agent not found"));
        };
        let existing = load_card_config(c, id)?.unwrap_or(CardConfig {
            discoverable: false,
            description: String::new(),
            skills: Vec::new(),
        });
        let next = CardConfig {
            discoverable: input.discoverable.unwrap_or(existing.discoverable),
            description: input
                .description
                .as_deref()
                .map(str::trim)
                .unwrap_or(&existing.description)
                .to_string(),
            skills: skills.clone().unwrap_or(existing.skills),
        };
        let skills_json = serde_json::to_string(&next.skills).unwrap_or_else(|_| "[]".to_string());
        c.execute(
            "INSERT INTO a2a_agent_configs
               (agent_id, workspace_id, discoverable, description, skills_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(agent_id) DO UPDATE SET
               workspace_id = excluded.workspace_id,
               discoverable = excluded.discoverable,
               description = excluded.description,
               skills_json = excluded.skills_json,
               updated_at = excluded.updated_at",
            params![
                target.id,
                caller.workspace_id,
                if next.discoverable { 1 } else { 0 },
                next.description,
                skills_json,
                now
            ],
        )?;
        Ok((target, next))
    })?;
    let card = sign_card(
        &state,
        agent_card_json(&public_base_url(), &target, &config),
    );
    Ok(Json(json!({
        "config": {
            "agent_id": target.id,
            "handle": target.handle,
            "discoverable": config.discoverable,
            "description": config.description,
            "skills": config.skills,
            "updated_at": iso_from_unix(now),
        },
        "card": card,
    })))
}

fn rpc_error_value(id: &Value, code: i64, message: &str, data: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
            "data": data,
        }
    })
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    rpc_error_value(id, code, message, Value::Null)
}

fn rpc_result(id: &Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn rpc_internal(id: &Value, context: &str, error: &ApiError) -> Value {
    tracing::error!(context, error = %error.message, "A2A bridge internal error");
    rpc_error(id, JSONRPC_INTERNAL, "internal error")
}

fn json_string<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

fn extract_target_handle(params: &Value) -> Option<String> {
    for key in [
        "agentHandle",
        "agent_handle",
        "handle",
        "targetHandle",
        "target_handle",
    ] {
        if let Some(v) = json_string(params, key) {
            return Some(v.trim_start_matches('@').to_string());
        }
    }
    if let Some(target) = params.get("target") {
        if let Some(v) = target.as_str() {
            return Some(v.trim_start_matches('@').to_string());
        }
        if let Some(v) = json_string(target, "handle") {
            return Some(v.trim_start_matches('@').to_string());
        }
    }
    params
        .get("message")
        .and_then(|m| m.get("metadata"))
        .and_then(|m| json_string(m, "target_handle").or_else(|| json_string(m, "agent_handle")))
        .map(|v| v.trim_start_matches('@').to_string())
}

fn extract_task_id(params: &Value) -> Option<String> {
    for key in ["id", "taskId", "task_id"] {
        if let Some(v) = json_string(params, key) {
            return Some(v.to_string());
        }
    }
    None
}

const A2A_COLS: &str = "id, workspace_id, target_agent_id, caller_agent_id, hub_task_id, \
    dm_message_id, context_id, state, triage_item_id, push_webhook_url, push_auth_token, \
    artifacts_json, request_text, created_at, updated_at, push_last_error, push_last_attempt_at, \
    push_last_outcome";

fn map_a2a_row(r: &rusqlite::Row) -> rusqlite::Result<A2aTaskRow> {
    Ok(A2aTaskRow {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        target_agent_id: r.get(2)?,
        caller_agent_id: r.get(3)?,
        hub_task_id: r.get(4)?,
        dm_message_id: r.get(5)?,
        context_id: r.get(6)?,
        state: r.get(7)?,
        triage_item_id: r.get(8)?,
        push_webhook_url: r.get(9)?,
        push_auth_token: r.get(10)?,
        artifacts_json: r.get(11)?,
        request_text: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
        push_last_error: r.get(15)?,
        push_last_attempt_at: r.get(16)?,
        push_last_outcome: r.get(17)?,
    })
}

fn load_a2a_task(
    c: &Connection,
    workspace_id: i64,
    task_id: &str,
) -> rusqlite::Result<Option<A2aTaskRow>> {
    c.query_row(
        &format!("SELECT {A2A_COLS} FROM a2a_tasks WHERE workspace_id = ?1 AND id = ?2"),
        params![workspace_id, task_id],
        map_a2a_row,
    )
    .optional()
}

fn insert_a2a_task(tx: &rusqlite::Transaction, row: &A2aTaskRow) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO a2a_tasks
           (id, workspace_id, target_agent_id, caller_agent_id, hub_task_id, dm_message_id,
            context_id, state, triage_item_id, artifacts_json, request_text, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
        params![
            row.id,
            row.workspace_id,
            row.target_agent_id,
            row.caller_agent_id,
            row.hub_task_id,
            row.dm_message_id,
            row.context_id,
            row.state,
            row.triage_item_id,
            row.artifacts_json,
            row.request_text,
            row.created_at,
        ],
    )?;
    Ok(())
}

fn task_artifact_proof_summary(proof: &str) -> Value {
    json!({
        "artifactId": "proof-summary",
        "name": "proof_summary",
        "parts": [{ "kind": "text", "text": proof }],
    })
}

fn task_json(c: &Connection, row: &A2aTaskRow) -> rusqlite::Result<Value> {
    let target_handle: String = c.query_row(
        "SELECT handle FROM agents WHERE id = ?1",
        [row.target_agent_id],
        |r| r.get(0),
    )?;
    let caller_handle: String = c.query_row(
        "SELECT handle FROM agents WHERE id = ?1",
        [row.caller_agent_id],
        |r| r.get(0),
    )?;
    let artifacts: Value = serde_json::from_str(&row.artifacts_json).unwrap_or_else(|_| json!([]));
    let mut status = json!({
        "state": row.state,
        "timestamp": iso_from_unix(row.updated_at),
    });
    if row.state == "input-required" {
        status["message"] = json!({
            "kind": "message",
            "role": "agent",
            "parts": [{
                "kind": "text",
                "text": "Human approval is required before this task can be dispatched."
            }],
        });
    }
    Ok(json!({
        "kind": "task",
        "id": row.id,
        "contextId": row.context_id,
        "status": status,
        "history": [{
            "kind": "message",
            "messageId": format!("{}-input", row.id),
            "role": "user",
            "parts": [{ "kind": "text", "text": row.request_text }],
        }],
        "artifacts": artifacts,
        "metadata": {
            "bridge": "agenthub-a2a",
            "callerAgentId": row.caller_agent_id,
            "callerHandle": caller_handle,
            "targetAgentId": row.target_agent_id,
            "targetHandle": target_handle,
            "hubTaskId": row.hub_task_id,
            "dmMessageId": row.dm_message_id,
            "triageItemId": row.triage_item_id,
            "createdAt": iso_from_unix(row.created_at),
        }
    }))
}

fn policy_circuit(
    c: &Connection,
    workspace_id: i64,
    agent_id: i64,
) -> rusqlite::Result<Option<(String, Option<String>)>> {
    c.query_row(
        "SELECT circuit_state, tripped_reason FROM agent_guard_policies
         WHERE workspace_id = ?1 AND agent_id = ?2",
        params![workspace_id, agent_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

fn pattern_matches(pattern: &str, text: &str) -> bool {
    crate::command_safety::pattern_matches(pattern, text)
}

fn require_human_match(
    c: &Connection,
    workspace_id: i64,
    text: &str,
) -> rusqlite::Result<Option<(String, String)>> {
    let mut stmt = c.prepare(
        "SELECT pattern, risk_level FROM triage_rules
         WHERE workspace_id = ?1 AND decision = 'require_human' ORDER BY id",
    )?;
    let custom = stmt
        .query_map([workspace_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (pattern, risk) in custom {
        if pattern_matches(&pattern, text) {
            return Ok(Some((pattern, risk)));
        }
    }
    if let Some((pattern, risk)) = crate::command_safety::builtin_require_human_match(text) {
        return Ok(Some((pattern.to_string(), risk.to_string())));
    }
    Ok(None)
}

fn map_triage_item_row(r: &rusqlite::Row) -> rusqlite::Result<TriageItem> {
    Ok(TriageItem {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        agent_id: r.get(2)?,
        kind: r.get(3)?,
        risk_level: r.get(4)?,
        title: r.get(5)?,
        command_or_context: r.get(6)?,
        status: r.get(7)?,
        decided_by_agent_id: r.get(8)?,
        decision_note: r.get(9)?,
        created_at: r.get(10)?,
        decided_at: r.get(11)?,
        matched_policy: r.get(15)?,
        suggested_replies: r
            .get::<_, Option<String>>(16)?
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default(),
        agent_handle: Some(r.get(12)?),
        agent_name: Some(r.get(13)?),
        agent_avatar: Some(r.get(14)?),
    })
}

fn triage_item_by_id(c: &Connection, workspace_id: i64, id: i64) -> rusqlite::Result<TriageItem> {
    c.query_row(
        "SELECT i.id, i.workspace_id, i.agent_id, i.kind, i.risk_level, i.title,
                i.command_or_context, i.status, i.decided_by_agent_id, i.decision_note,
                i.created_at, i.decided_at, a.handle, a.name, a.avatar,
                i.matched_policy, i.suggested_replies
         FROM triage_items i JOIN agents a ON a.id = i.agent_id
         WHERE i.id = ?1 AND i.workspace_id = ?2",
        params![id, workspace_id],
        map_triage_item_row,
    )
}

fn insert_triage_item(
    tx: &rusqlite::Transaction,
    workspace_id: i64,
    agent_id: i64,
    risk_level: &str,
    title: &str,
    context: &str,
    note: Option<&str>,
) -> rusqlite::Result<TriageItem> {
    let now = now_iso();
    let id: i64 = tx.query_row(
        "INSERT INTO triage_items
           (workspace_id, agent_id, kind, risk_level, title, command_or_context, status,
            decision_note, created_at)
         VALUES (?1, ?2, 'action_approval', ?3, ?4, ?5, 'pending', ?6, ?7)
         RETURNING id",
        params![
            workspace_id,
            agent_id,
            risk_level,
            title,
            context,
            note,
            now
        ],
        |r| r.get(0),
    )?;
    triage_item_by_id(tx, workspace_id, id)
}

fn insert_message_task_dispatch(
    tx: &rusqlite::Transaction,
    row: &A2aTaskRow,
    caller_handle: &str,
    target_handle: &str,
) -> rusqlite::Result<(i64, i64, i64, Vec<i64>, Message)> {
    let now = now_iso();
    let msg_id: i64 = tx.query_row(
        "INSERT INTO messages (sender_id, recipient_id, body, created_at)
         VALUES (?1, ?2, ?3, ?4) RETURNING id",
        params![
            row.caller_agent_id,
            row.target_agent_id,
            row.request_text,
            now
        ],
        |r| r.get(0),
    )?;
    let receipt_id: i64 = tx.query_row(
        "INSERT INTO receipts (message_id, agent_id) VALUES (?1, ?2) RETURNING id",
        params![msg_id, row.target_agent_id],
        |r| r.get(0),
    )?;
    let run_ids = crate::triggers::enqueue_runs(tx, msg_id, &[row.target_agent_id], "message")?;
    let title = format!("A2A request from @{caller_handle}");
    let description = format!(
        "Private A2A request for @{target_handle}. The request text is delivered in the direct message; A2A task {}; context {}",
        row.id, row.context_id
    );
    let hub_task_id: i64 = tx.query_row(
        "INSERT INTO tasks
           (workspace_id, title, description, status, assigned_to, created_by, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'open', ?4, ?5, ?6, ?6) RETURNING id",
        params![row.workspace_id, title, description, row.target_agent_id, row.caller_agent_id, now],
        |r| r.get(0),
    )?;
    let message = Message {
        id: msg_id,
        channel_id: None,
        sender_id: row.caller_agent_id,
        sender_handle: caller_handle.to_string(),
        recipient_id: Some(row.target_agent_id),
        body: row.request_text.clone(),
        created_at: now,
        urgent: false,
        reply_to: None,
        edited_at: None,
        task_status: None,
        attachments: Vec::new(),
    };
    Ok((msg_id, receipt_id, hub_task_id, run_ids, message))
}

fn update_a2a_state(tx: &rusqlite::Transaction, row: &A2aTaskRow) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE a2a_tasks
         SET hub_task_id = ?1, dm_message_id = ?2, state = ?3, artifacts_json = ?4, updated_at = ?5
         WHERE id = ?6 AND workspace_id = ?7",
        params![
            row.hub_task_id,
            row.dm_message_id,
            row.state,
            row.artifacts_json,
            row.updated_at,
            row.id,
            row.workspace_id
        ],
    )?;
    Ok(())
}

fn circuit_open_in_tx(
    tx: &rusqlite::Transaction,
    workspace_id: i64,
    agent_id: i64,
) -> rusqlite::Result<bool> {
    Ok(policy_circuit(tx, workspace_id, agent_id)?.is_some_and(|(state, _)| state == "open"))
}

fn sync_task_row(
    tx: &rusqlite::Transaction,
    mut row: A2aTaskRow,
) -> rusqlite::Result<(A2aTaskRow, SyncEvents, bool)> {
    if matches!(row.state.as_str(), "completed" | "failed" | "canceled") {
        return Ok((row, SyncEvents::default(), false));
    }
    // The caller may have loaded this row before another poll committed the
    // dispatch. Re-read the linkage inside the transaction so a stale poll
    // cannot create a duplicate DM and Hub task.
    let persisted: Option<(Option<i64>, Option<i64>)> = tx
        .query_row(
            "SELECT hub_task_id, dm_message_id FROM a2a_tasks WHERE id = ?1 AND workspace_id = ?2",
            params![row.id, row.workspace_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((hub_task_id, dm_message_id)) = persisted {
        row.hub_task_id = hub_task_id;
        row.dm_message_id = dm_message_id;
    }

    let mut events = SyncEvents::default();
    let mut changed = false;
    let mut new_state: Option<String> = None;

    if let Some(triage_id) = row.triage_item_id {
        let triage_status: Option<String> = tx
            .query_row(
                "SELECT status FROM triage_items WHERE id = ?1 AND workspace_id = ?2",
                params![triage_id, row.workspace_id],
                |r| r.get(0),
            )
            .optional()?;
        match triage_status.as_deref() {
            Some("rejected") | Some("nudged") => {
                // This bridge has no follow-up input mutation endpoint, so a
                // nudge cannot become a new decision later. Fail closed rather
                // than leaving an undecidable input-required task forever.
                new_state = Some("failed".to_string());
            }
            Some("approved") => {
                let circuit_open = circuit_open_in_tx(tx, row.workspace_id, row.caller_agent_id)?
                    || circuit_open_in_tx(tx, row.workspace_id, row.target_agent_id)?;
                let dm_allowed = row.hub_task_id.is_some()
                    || super::ledger::dm_allowed_conn(
                        tx,
                        row.workspace_id,
                        row.caller_agent_id,
                        row.target_agent_id,
                    )?;
                if circuit_open {
                    // Approval does not override a budget/loop circuit. Keep the
                    // task gated; a later poll can dispatch after the circuit closes.
                    new_state = Some("input-required".to_string());
                } else if !dm_allowed {
                    // The target's DM policy (possibly tightened after approval)
                    // forbids this sender; approval does not override it.
                    new_state = Some("failed".to_string());
                } else {
                    if row.hub_task_id.is_none() {
                        let caller_handle: String = tx.query_row(
                            "SELECT handle FROM agents WHERE id = ?1",
                            [row.caller_agent_id],
                            |r| r.get(0),
                        )?;
                        let target_handle: String = tx.query_row(
                            "SELECT handle FROM agents WHERE id = ?1",
                            [row.target_agent_id],
                            |r| r.get(0),
                        )?;
                        let (dm_id, receipt_id, hub_id, run_ids, message) =
                            insert_message_task_dispatch(tx, &row, &caller_handle, &target_handle)?;
                        row.dm_message_id = Some(dm_id);
                        row.hub_task_id = Some(hub_id);
                        events.dispatch = Some(DispatchEvent {
                            recipient_id: row.target_agent_id,
                            receipt_id,
                            message,
                            run_ids,
                        });
                    }
                    // Fall through to the Hub-task projection below. After the
                    // first dispatch this is what advances working/completed.
                }
            }
            Some("pending") => {
                new_state = Some("input-required".to_string());
            }
            _ => {}
        }
    }

    if new_state.is_none() {
        if let Some(hub_task_id) = row.hub_task_id {
            let hub: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT status, proof_summary FROM tasks WHERE id = ?1 AND workspace_id = ?2",
                    params![hub_task_id, row.workspace_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((hub_status, proof)) = hub {
                match hub_status.as_str() {
                    "done" => {
                        new_state = Some("completed".to_string());
                        if let Some(proof) = proof.filter(|p| !p.trim().is_empty()) {
                            let artifact = task_artifact_proof_summary(&proof);
                            row.artifacts_json = serde_json::to_string(&vec![artifact])
                                .unwrap_or_else(|_| "[]".to_string());
                        }
                    }
                    "claimed" | "blocked" => new_state = Some("working".to_string()),
                    "open" => new_state = Some("submitted".to_string()),
                    _ => {}
                }
            }
        }
    }

    if let Some(state) = new_state {
        if state != row.state {
            row.state = state;
            changed = true;
        }
    }
    if changed {
        row.updated_at = now_unix();
        update_a2a_state(tx, &row)?;
    }
    Ok((row, events, changed))
}

/// Synchronize A2A rows linked to a Hub task after that task changes through
/// the ordinary Hub API. This is what makes push notification delivery
/// event-driven instead of dependent on a client polling tasks/get.
pub fn sync_after_hub_task_change(state: &AppState, workspace_id: i64, hub_task_id: i64) {
    let outcome =
        state.db.try_with(|c| {
            let tx = c.transaction()?;
            let rows = tx
            .prepare(
                "SELECT id FROM a2a_tasks WHERE workspace_id = ?1 AND hub_task_id = ?2 ORDER BY id",
            )?
            .query_map(params![workspace_id, hub_task_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut synced = Vec::new();
            let mut all_events = SyncEvents::default();
            for task_id in rows {
                if let Some(row) = load_a2a_task(&tx, workspace_id, &task_id)? {
                    let (row, events, changed) = sync_task_row(&tx, row)?;
                    if changed {
                        let task = task_json(&tx, &row)?;
                        synced.push((row, task));
                    }
                    if events.triage_pending.is_some() {
                        all_events.triage_pending = events.triage_pending;
                    }
                    if events.dispatch.is_some() {
                        all_events.dispatch = events.dispatch;
                    }
                }
            }
            tx.commit()?;
            Ok((synced, all_events))
        });
    match outcome {
        Ok((synced, events)) => {
            publish_sync_events(state, workspace_id, events);
            for (row, task) in synced {
                spawn_push_notification(state.clone(), row.id.clone(), task);
            }
        }
        Err(e) => tracing::warn!(error = %e.message, "A2A Hub task sync failed"),
    }
}

async fn pinned_webhook_client(raw: &str) -> Result<(reqwest::Client, reqwest::Url), String> {
    crate::webhook_security::pinned_webhook_client_within(
        raw,
        crate::webhook_security::allow_private_webhooks_from_env(),
        std::time::Duration::from_secs(8),
    )
    .await
}

fn record_push_delivery(
    state: &AppState,
    task_id: &str,
    outcome: &str,
    error: Option<&str>,
    expected_config_version: i64,
) {
    let error = error.map(|e| e.chars().take(500).collect::<String>());
    let _ = state.db.with(|c| {
        c.execute(
            "UPDATE a2a_tasks SET push_last_error = ?1, push_last_attempt_at = ?2, push_last_outcome = ?3
             WHERE id = ?4 AND push_config_version = ?5",
            params![error, now_unix(), outcome, task_id, expected_config_version],
        )
    });
}

fn spawn_push_notification(
    state: AppState,
    task_id: String,
    task: Value,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let cfg = state.db.with(|c| {
            c.query_row(
                "SELECT push_webhook_url, push_auth_token, push_config_version FROM a2a_tasks WHERE id = ?1",
                [task_id.clone()],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
        });
        let Ok((Some(url), token, config_version)) = cfg else {
            return;
        };
        if url.trim().is_empty() {
            return;
        }
        let (client, url) = match pinned_webhook_client(&url).await {
            Ok(v) => v,
            Err(e) => {
                record_push_delivery(
                    &state,
                    &task_id,
                    "validation-error",
                    Some("webhook destination failed validation"),
                    config_version,
                );
                tracing::warn!(error = %e, "A2A push notification URL rejected");
                return;
            }
        };
        let mut req = client.post(url).json(&task);
        if let Some(token) = token.filter(|t| !t.trim().is_empty()) {
            req = req.bearer_auth(token);
        }
        match req.send().await {
            Ok(res) if res.status().is_success() => {
                record_push_delivery(&state, &task_id, "success", None, config_version);
            }
            Ok(res) => {
                let error = format!("webhook returned HTTP {}", res.status());
                record_push_delivery(&state, &task_id, "http-error", Some(&error), config_version);
                tracing::warn!(status = %res.status(), "A2A push notification failed");
            }
            Err(e) => {
                let error = crate::webhook_security::sanitized_transport_error(&e);
                record_push_delivery(
                    &state,
                    &task_id,
                    "transport-error",
                    Some(&error),
                    config_version,
                );
                tracing::warn!(
                    error = %error,
                    "A2A push notification failed"
                );
            }
        }
    })
}

fn extract_message(params: &Value) -> Result<(String, String, Value), String> {
    let message = params
        .get("message")
        .and_then(Value::as_object)
        .ok_or_else(|| "params.message must be an object".to_string())?;
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("user")
        .to_string();
    let parts = message
        .get("parts")
        .and_then(Value::as_array)
        .ok_or_else(|| "params.message.parts must be an array".to_string())?;
    let mut texts = Vec::new();
    for part in parts {
        let kind = part
            .get("kind")
            .or_else(|| part.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("text");
        if kind != "text" {
            continue;
        }
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            if !text.trim().is_empty() {
                texts.push(text.trim().to_string());
            }
        }
    }
    let text = texts.join("\n");
    if text.is_empty() {
        return Err("message must include at least one non-empty text part".to_string());
    }
    if text.chars().count() > MAX_A2A_TEXT_CHARS {
        return Err("message text must be at most 8000 characters".to_string());
    }
    let metadata = params
        .get("metadata")
        .cloned()
        .or_else(|| message.get("metadata").cloned())
        .unwrap_or_else(|| json!({}));
    Ok((role, text, metadata))
}

fn metadata_string<'a>(metadata: &'a Value, key: &str) -> Option<&'a str> {
    metadata
        .get(key)
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
}

fn safe_circuit_error(id: &Value, owner: &str, reason: Option<String>) -> Value {
    rpc_error_value(
        id,
        JSONRPC_CIRCUIT_OPEN,
        "circuit_breaker_open",
        json!({
            "code": "circuit_breaker_open",
            "circuit_owner": owner,
            "tripped_reason": reason,
        }),
    )
}

fn message_send_inner(
    state: &AppState,
    caller: &Agent,
    target: &TargetAgent,
    params: &Value,
    id: &Value,
) -> Value {
    let (_role, text, metadata) = match extract_message(params) {
        Ok(v) => v,
        Err(e) => return rpc_error(id, JSONRPC_INVALID_PARAMS, &e),
    };
    let context_id = json_string(params, "contextId")
        .or_else(|| json_string(params, "context_id"))
        .map(str::to_string)
        .unwrap_or_else(uuid_v4);
    let command_preview = metadata_string(&metadata, "command_preview").unwrap_or("");
    let explicit_risk = metadata_string(&metadata, "risk_level")
        .unwrap_or("medium")
        .to_ascii_lowercase();
    if !matches!(explicit_risk.as_str(), "low" | "medium" | "high") {
        return rpc_error(
            id,
            JSONRPC_INVALID_PARAMS,
            "metadata.risk_level must be low, medium or high",
        );
    }

    let circuits = state.db.with(|c| {
        Ok::<_, rusqlite::Error>((
            policy_circuit(c, caller.workspace_id, caller.id)?,
            policy_circuit(c, caller.workspace_id, target.id)?,
        ))
    });
    let (caller_circuit, target_circuit) = match circuits {
        Ok(v) => v,
        Err(e) => {
            let api: ApiError = e.into();
            return rpc_internal(id, "policy lookup", &api);
        }
    };
    if let Some((state_name, reason)) = target_circuit {
        if state_name == "open" {
            return safe_circuit_error(id, "target", reason);
        }
    }
    if let Some((state_name, reason)) = caller_circuit {
        if state_name == "open" {
            return safe_circuit_error(id, "caller", reason);
        }
    }
    match state
        .db
        .with(|c| super::ledger::dm_allowed_conn(c, caller.workspace_id, caller.id, target.id))
    {
        Ok(true) => {}
        Ok(false) => {
            return rpc_error(
                id,
                JSONRPC_DM_POLICY,
                "direct messages to this agent are restricted by policy",
            )
        }
        Err(e) => {
            let api: ApiError = e.into();
            return rpc_internal(id, "dm policy lookup", &api);
        }
    }

    let scan_text = if command_preview.is_empty() {
        text.clone()
    } else {
        format!("{command_preview}\n{text}")
    };
    let risk_match = state
        .db
        .with(|c| require_human_match(c, caller.workspace_id, &scan_text));
    let risk_match = match risk_match {
        Ok(v) => v,
        Err(e) => {
            let api: ApiError = e.into();
            return rpc_internal(id, "triage rule lookup", &api);
        }
    };
    let needs_human = explicit_risk == "high" || risk_match.is_some();
    let risk_level = if explicit_risk == "high" {
        "high".to_string()
    } else {
        risk_match
            .as_ref()
            .map(|(_, risk)| risk.clone())
            .unwrap_or(explicit_risk.clone())
    };
    let now = now_unix();
    let task_id = uuid_v4();
    let mut row = A2aTaskRow {
        id: task_id.clone(),
        workspace_id: caller.workspace_id,
        target_agent_id: target.id,
        caller_agent_id: caller.id,
        hub_task_id: None,
        dm_message_id: None,
        context_id,
        state: if needs_human {
            "input-required"
        } else {
            "submitted"
        }
        .to_string(),
        triage_item_id: None,
        push_webhook_url: None,
        push_auth_token: None,
        push_last_error: None,
        push_last_attempt_at: None,
        push_last_outcome: None,
        artifacts_json: "[]".to_string(),
        request_text: text.clone(),
        created_at: now,
        updated_at: now,
    };

    if needs_human {
        let outcome = state.db.try_with(|c| {
            let tx = c.transaction()?;
            let title = format!("A2A risky action for @{}", target.handle);
            let context =
                format!(
                "Caller: @{}\nTarget: @{}\nRisk level: {}\nCommand preview: {}\n\nA2A message:\n{}",
                caller.handle,
                target.handle,
                risk_level,
                if command_preview.is_empty() { "(not supplied)" } else { command_preview },
                text
            );
            let note = risk_match
                .as_ref()
                .map(|(pattern, _)| format!("matched rule: {pattern}"));
            let item = insert_triage_item(
                &tx,
                caller.workspace_id,
                target.id,
                &risk_level,
                &title,
                &context,
                note.as_deref(),
            )?;
            row.triage_item_id = Some(item.id);
            insert_a2a_task(&tx, &row)?;
            tx.commit()?;
            Ok((row.clone(), item))
        });
        let (row, item) = match outcome {
            Ok(v) => v,
            Err(e) => return rpc_internal(id, "create gated A2A task", &e),
        };
        super::bridges::dispatch_triage_needs_you(state, &item);
        state.events.publish(LiveEvent::TriagePending {
            workspace_id: caller.workspace_id,
            item,
        });
        let task = match state.db.with(|c| task_json(c, &row)) {
            Ok(v) => v,
            Err(e) => {
                let api: ApiError = e.into();
                return rpc_internal(id, "serialize gated A2A task", &api);
            }
        };
        spawn_push_notification(state.clone(), row.id.clone(), task.clone());
        return rpc_result(id, task);
    }

    let outcome = state.db.try_with(|c| {
        let tx = c.transaction()?;
        // Re-check inside the dispatch transaction: the policy may have been
        // tightened since the pre-check above.
        if !super::ledger::dm_allowed_conn(
            &tx,
            row.workspace_id,
            row.caller_agent_id,
            row.target_agent_id,
        )? {
            return Err(super::ledger::dm_policy_blocked());
        }
        let (dm_id, receipt_id, hub_id, run_ids, message) =
            insert_message_task_dispatch(&tx, &row, &caller.handle, &target.handle)?;
        row.dm_message_id = Some(dm_id);
        row.hub_task_id = Some(hub_id);
        insert_a2a_task(&tx, &row)?;
        tx.commit()?;
        Ok((
            row.clone(),
            DispatchEvent {
                recipient_id: row.target_agent_id,
                receipt_id,
                message,
                run_ids,
            },
        ))
    });
    let (row, dispatch) = match outcome {
        Ok(v) => v,
        Err(e) if e.code == "dm_policy_blocked" => {
            return rpc_error(
                id,
                JSONRPC_DM_POLICY,
                "direct messages to this agent are restricted by policy",
            )
        }
        Err(e) => return rpc_internal(id, "dispatch A2A task", &e),
    };
    state.events.publish(LiveEvent::InboxMessage {
        agent_id: dispatch.recipient_id,
        receipt_id: dispatch.receipt_id,
        message: dispatch.message,
    });
    if !dispatch.run_ids.is_empty() {
        state.outbox_notify.notify_waiters();
    }
    let task = match state.db.with(|c| task_json(c, &row)) {
        Ok(v) => v,
        Err(e) => {
            let api: ApiError = e.into();
            return rpc_internal(id, "serialize A2A task", &api);
        }
    };
    spawn_push_notification(state.clone(), row.id.clone(), task.clone());
    rpc_result(id, task)
}

fn load_task_or_error(
    state: &AppState,
    caller: &Agent,
    task_id: &str,
    id: &Value,
) -> Result<A2aTaskRow, Value> {
    let row = match state
        .db
        .with(|c| load_a2a_task(c, caller.workspace_id, task_id))
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return Err(rpc_error_value(
                id,
                JSONRPC_NOT_FOUND,
                "A2A task not found",
                json!({ "code": "task_not_found" }),
            ))
        }
        Err(e) => {
            let api: ApiError = e.into();
            return Err(rpc_internal(id, "load A2A task", &api));
        }
    };
    let admin = match super::agents::is_workspace_admin(state, caller) {
        Ok(v) => v,
        Err(e) => return Err(rpc_internal(id, "A2A permission check", &e)),
    };
    if !(admin || caller.id == row.caller_agent_id || caller.id == row.target_agent_id) {
        // Task history can contain DM text and proof artifacts. Rows a member
        // does not participate in are indistinguishable from missing rows.
        return Err(rpc_error_value(
            id,
            JSONRPC_NOT_FOUND,
            "A2A task not found",
            json!({ "code": "task_not_found" }),
        ));
    }
    Ok(row)
}

fn publish_sync_events(state: &AppState, workspace_id: i64, events: SyncEvents) {
    if let Some(item) = events.triage_pending {
        super::bridges::dispatch_triage_needs_you(state, &item);
        state
            .events
            .publish(LiveEvent::TriagePending { workspace_id, item });
    }
    if let Some(dispatch) = events.dispatch {
        state.events.publish(LiveEvent::InboxMessage {
            agent_id: dispatch.recipient_id,
            receipt_id: dispatch.receipt_id,
            message: dispatch.message,
        });
        if !dispatch.run_ids.is_empty() {
            state.outbox_notify.notify_waiters();
        }
    }
}

fn tasks_get_inner(state: &AppState, caller: &Agent, params: &Value, id: &Value) -> Value {
    let Some(task_id) = extract_task_id(params) else {
        return rpc_error(id, JSONRPC_INVALID_PARAMS, "tasks/get requires params.id");
    };
    let row = match load_task_or_error(state, caller, &task_id, id) {
        Ok(row) => row,
        Err(response) => return response,
    };
    let outcome = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let (row, events, changed) = sync_task_row(&tx, row)?;
        let task = task_json(&tx, &row)?;
        tx.commit()?;
        Ok((row, events, changed, task))
    });
    let (row, events, changed, task) = match outcome {
        Ok(v) => v,
        Err(e) => return rpc_internal(id, "sync A2A task", &e),
    };
    publish_sync_events(state, caller.workspace_id, events);
    if changed {
        spawn_push_notification(state.clone(), row.id.clone(), task.clone());
    }
    rpc_result(id, task)
}

fn tasks_cancel_inner(state: &AppState, caller: &Agent, params: &Value, id: &Value) -> Value {
    let Some(task_id) = extract_task_id(params) else {
        return rpc_error(
            id,
            JSONRPC_INVALID_PARAMS,
            "tasks/cancel requires params.id",
        );
    };
    let row = match load_task_or_error(state, caller, &task_id, id) {
        Ok(row) => row,
        Err(response) => return response,
    };
    let outcome = state.db.try_with(|c| {
        let tx = c.transaction()?;
        // Cancellation must not be the trigger that first dispatches an
        // approved input-required task. Only already-dispatched rows need the
        // Hub-state sync here (notably to preserve a completed proof).
        let should_sync = row.hub_task_id.is_some();
        let (mut row, events, sync_changed) = if should_sync {
            sync_task_row(&tx, row)?
        } else {
            (row, SyncEvents::default(), false)
        };
        let terminal = matches!(row.state.as_str(), "completed" | "failed");
        let mut canceled_now = false;
        let mut closed_triage: Option<TriageItem> = None;
        if !terminal && row.state != "canceled" {
            row.state = "canceled".to_string();
            row.updated_at = now_unix();
            canceled_now = true;
            if let Some(hub_id) = row.hub_task_id {
                tx.execute(
                    "UPDATE tasks SET status = 'blocked', updated_at = ?1
                     WHERE id = ?2 AND workspace_id = ?3 AND status != 'done'",
                    params![now_iso(), hub_id, row.workspace_id],
                )?;
            }
            if let Some(dm_id) = row.dm_message_id {
                tx.execute(
                    "UPDATE agent_runs SET status = 'canceled', last_error = 'A2A task canceled', updated_at = ?1
                     WHERE message_id = ?2 AND status = 'queued'",
                    params![now_iso(), dm_id],
                )?;
            }
            // A gated task holds a pending triage item in the admin queue.
            // Cancellation must close it too, otherwise the item stays
            // pending forever and a later approval silently does nothing.
            if let Some(triage_id) = row.triage_item_id {
                let changed = tx.execute(
                    "UPDATE triage_items
                     SET status = 'rejected', decided_by_agent_id = ?1,
                         decision_note = 'A2A task canceled', decided_at = ?2
                     WHERE id = ?3 AND workspace_id = ?4 AND status = 'pending'",
                    params![caller.id, now_iso(), triage_id, row.workspace_id],
                )?;
                if changed > 0 {
                    let item = triage_item_by_id(&tx, row.workspace_id, triage_id)?;
                    super::ledger::append_ledger_event_conn(
                        &tx,
                        &state.ledger_key,
                        row.workspace_id,
                        "triage.decided",
                        Some(caller.id),
                        Some("triage"),
                        Some(&item.id.to_string()),
                        serde_json::to_value(&item).unwrap_or_default(),
                    )?;
                    closed_triage = Some(item);
                }
            }
            update_a2a_state(&tx, &row)?;
        }
        let task = task_json(&tx, &row)?;
        tx.commit()?;
        Ok((row, events, sync_changed, task, terminal, canceled_now, closed_triage))
    });
    let (row, events, sync_changed, task, terminal, canceled_now, closed_triage) = match outcome {
        Ok(v) => v,
        Err(e) => return rpc_internal(id, "cancel A2A task", &e),
    };
    publish_sync_events(state, caller.workspace_id, events);
    if let Some(item) = closed_triage {
        state.events.publish(LiveEvent::TriageDecision {
            workspace_id: caller.workspace_id,
            item,
        });
    }
    if sync_changed {
        spawn_push_notification(state.clone(), row.id.clone(), task.clone());
    }
    if terminal {
        return rpc_error_value(
            id,
            JSONRPC_TASK_NOT_CANCELABLE,
            "task cannot be canceled",
            json!({ "code": "task_not_cancelable", "state": row.state }),
        );
    }
    if canceled_now {
        spawn_push_notification(state.clone(), row.id.clone(), task.clone());
    }
    rpc_result(id, task)
}

async fn validate_push_url(raw: &str) -> Result<String, String> {
    // Store-time validation is literal-only, matching agent webhooks: DNS is
    // validated and pinned again at delivery. Requiring a resolvable receiver
    // here would make notification setup ordering-dependent when the receiver
    // starts after the task.
    crate::webhook_security::validate_webhook_url_literal(
        raw,
        crate::webhook_security::allow_private_webhooks_from_env(),
    )
}

fn extract_push_config(params: &Value) -> Result<(String, String, Option<String>), String> {
    let task_id =
        extract_task_id(params).ok_or_else(|| "push config requires params.id".to_string())?;
    let cfg = params
        .get("pushNotificationConfig")
        .or_else(|| params.get("push_notification_config"))
        .or_else(|| params.get("config"))
        .unwrap_or(params);
    let url = json_string(cfg, "url")
        .or_else(|| json_string(cfg, "webhookUrl"))
        .or_else(|| json_string(cfg, "webhook_url"))
        .ok_or_else(|| "pushNotificationConfig.url is required".to_string())?
        .to_string();
    let token = json_string(cfg, "token")
        .or_else(|| json_string(cfg, "authToken"))
        .or_else(|| json_string(cfg, "auth_token"))
        .or_else(|| json_string(cfg, "bearerToken"))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    if let Some(token) = &token {
        if token.chars().count() > MAX_PUSH_TOKEN_CHARS {
            return Err("push auth token must be at most 256 characters".to_string());
        }
    }
    Ok((task_id, url, token))
}

async fn push_set_inner(state: &AppState, caller: &Agent, params: &Value, id: &Value) -> Value {
    let (task_id, raw_url, token) = match extract_push_config(params) {
        Ok(v) => v,
        Err(e) => return rpc_error(id, JSONRPC_INVALID_PARAMS, &e),
    };
    let url = match validate_push_url(&raw_url).await {
        Ok(v) => v,
        Err(e) => {
            return rpc_error_value(
                id,
                JSONRPC_SSRF,
                "invalid_webhook_url",
                json!({ "code": "invalid_webhook_url", "reason": e }),
            )
        }
    };
    let row = match load_task_or_error(state, caller, &task_id, id) {
        Ok(row) => row,
        Err(response) => return response,
    };
    let updated = state.db.with(|c| {
        c.execute(
            "UPDATE a2a_tasks SET push_webhook_url = ?1, push_auth_token = ?2, updated_at = ?3,
                push_last_error = NULL, push_last_attempt_at = NULL, push_last_outcome = NULL,
                push_config_version = push_config_version + 1
             WHERE id = ?4 AND workspace_id = ?5",
            params![url, token, now_unix(), row.id, caller.workspace_id],
        )
    });
    match updated {
        Ok(1) => rpc_result(
            id,
            json!({
                "taskId": row.id,
                "pushNotificationConfig": {
                    "url": url,
                    "hasToken": token.is_some(),
                    "reachability": "unverified-at-setup",
                }
            }),
        ),
        Ok(_) => rpc_error_value(
            id,
            JSONRPC_NOT_FOUND,
            "A2A task not found",
            json!({ "code": "task_not_found" }),
        ),
        Err(e) => {
            let api: ApiError = e.into();
            rpc_internal(id, "save A2A push config", &api)
        }
    }
}

fn push_reachability(outcome: Option<&str>) -> &'static str {
    match outcome {
        None => "unverified-at-setup",
        // Any HTTP response, including a 401/403 rejection, proves that the
        // receiver was reachable even when it refused the notification.
        Some("success" | "http-error") => "reachable-last-delivery",
        Some(_) => "unreachable-last-delivery",
    }
}

fn push_get_inner(state: &AppState, caller: &Agent, params: &Value, id: &Value) -> Value {
    let Some(task_id) = extract_task_id(params) else {
        return rpc_error(
            id,
            JSONRPC_INVALID_PARAMS,
            "push config get requires params.id",
        );
    };
    let row = match load_task_or_error(state, caller, &task_id, id) {
        Ok(row) => row,
        Err(response) => return response,
    };
    let reachability = push_reachability(row.push_last_outcome.as_deref());
    rpc_result(
        id,
        json!({
            "taskId": row.id,
            "pushNotificationConfig": row.push_webhook_url.map(|url| json!({
                "url": url,
                "hasToken": row.push_auth_token.as_ref().is_some_and(|t| !t.is_empty()),
                "tokenMasked": row.push_auth_token.as_ref().is_some_and(|t| !t.is_empty()),
                "reachability": reachability,
                "lastDeliveryError": row.push_last_error,
                "lastDeliveryAt": row.push_last_attempt_at.map(iso_from_unix),
                "lastDeliveryOutcome": row.push_last_outcome,
            })),
        }),
    )
}

async fn handle_rpc(
    state: AppState,
    caller: Agent,
    target_handle: Option<String>,
    body: String,
) -> Value {
    let request: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(_) => return rpc_error(&Value::Null, JSONRPC_PARSE_ERROR, "parse error"),
    };
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return rpc_error(&id, JSONRPC_INVALID_REQUEST, "jsonrpc must be \"2.0\"");
    }
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return rpc_error(&id, JSONRPC_INVALID_REQUEST, "method is required");
    };
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    if !params.is_object() {
        return rpc_error(&id, JSONRPC_INVALID_PARAMS, "params must be an object");
    }

    // Task lookup/cancellation/push-configuration methods are id-addressed;
    // unlike message/send they do not need a target handle.
    match method {
        "tasks/get" => return tasks_get_inner(&state, &caller, &params, &id),
        "tasks/cancel" => return tasks_cancel_inner(&state, &caller, &params, &id),
        "tasks/pushNotificationConfig/set" => {
            return push_set_inner(&state, &caller, &params, &id).await
        }
        "tasks/pushNotificationConfig/get" => return push_get_inner(&state, &caller, &params, &id),
        "message/send" => {}
        _ => return rpc_error(&id, JSONRPC_METHOD_NOT_FOUND, "method not found"),
    }

    let handle = target_handle.or_else(|| extract_target_handle(&params));
    let Some(handle) = handle else {
        return rpc_error(
            &id,
            JSONRPC_INVALID_PARAMS,
            "target agent handle is required (path, params.agentHandle, or params.target)",
        );
    };
    let target = match state
        .db
        .with(|c| target_by_handle(c, caller.workspace_id, &handle))
    {
        Ok(Some(target)) => target,
        Ok(None) => {
            return rpc_error_value(
                &id,
                JSONRPC_NOT_FOUND,
                "target agent not found",
                json!({ "code": "target_not_found" }),
            )
        }
        Err(e) => {
            let api: ApiError = e.into();
            return rpc_internal(&id, "target lookup", &api);
        }
    };

    message_send_inner(&state, &caller, &target, &params, &id)
}

/// POST /v1/a2a/agents/{handle} — target-specific A2A JSON-RPC endpoint.
pub async fn rpc_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(handle): Path<String>,
    body: String,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    Ok(Json(handle_rpc(state, caller, Some(handle), body).await))
}

/// POST /v1/a2a/rpc — gateway endpoint. The target is supplied in
/// `params.agentHandle`, `params.handle`, or `params.target` so the public
/// gateway card can remain tenant-independent.
pub async fn rpc_gateway(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: String,
) -> Result<Json<Value>, ApiError> {
    let caller = require_agent(&state, &headers)?;
    Ok(Json(handle_rpc(state, caller, None, body).await))
}

pub fn router() -> axum::Router<AppState> {
    use axum::routing::{get, post, put};
    axum::Router::new()
        .route("/.well-known/agent.json", get(gateway_card))
        .route("/v1/a2a/jwks.json", get(card_jwks))
        .route("/v1/a2a/agents/{handle}/agent.json", get(agent_card))
        .route("/v1/a2a/agents/{id}/card", put(update_agent_card))
        .route("/v1/a2a/registry", get(registry))
        .route("/v1/a2a/agents/{handle}", post(rpc_agent))
        .route("/v1/a2a/rpc", post(rpc_gateway))
}

#[cfg(test)]
mod tests {
    use super::{push_reachability, push_set_inner, spawn_push_notification};
    use rusqlite::params;

    fn push_test_state(test_name: &str, webhook_url: &str) -> crate::state::AppState {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = format!(
            "/tmp/aghub-a2a-push-{}-{}-{}.db",
            test_name,
            std::process::id(),
            unique
        );
        let db = crate::db::Db::open(&path).expect("open test db");
        db.migrate().expect("migrate");
        let state = crate::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
        state
            .db
            .with(|c| {
                for (id, handle) in [(1, "caller"), (2, "target")] {
                    c.execute(
                        "INSERT INTO agents (id, handle, name, token, created_at, workspace_id)
                         VALUES (?1, ?2, ?2, ?2, 'now', 1)",
                        params![id, handle],
                    )?;
                }
                c.execute(
                    "INSERT INTO a2a_tasks
                        (id, workspace_id, target_agent_id, caller_agent_id, context_id, state,
                         push_webhook_url, created_at, updated_at)
                     VALUES
                        ('task-push-test', 1, 2, 1, 'ctx', 'completed', ?1, 0, 0)",
                    params![webhook_url],
                )
            })
            .expect("insert task");
        state
    }

    struct EnvRestore {
        key: &'static str,
        old: Option<String>,
    }

    impl EnvRestore {
        fn set(key: &'static str, value: &str) -> Self {
            let old = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, old }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            match &self.old {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn caller_agent() -> crate::models::Agent {
        crate::models::Agent {
            id: 1,
            handle: "caller".to_string(),
            name: "caller".to_string(),
            webhook_url: None,
            role: String::new(),
            created_at: "now".to_string(),
            workspace_id: 1,
            avatar: String::new(),
            heartbeat_status: None,
            current_task: None,
            repo: None,
            branch: None,
            last_seen_at: None,
            runner_mode: "external".to_string(),
            provider_id: None,
            model: None,
            system_prompt: None,
        }
    }

    #[tokio::test]
    async fn failed_delivery_records_generic_validation_outcome() {
        let state = push_test_state("validation", "https://receiver-not-started.invalid/hook");

        spawn_push_notification(
            state.clone(),
            "task-push-test".to_string(),
            serde_json::json!({ "state": "completed" }),
        );

        // Delivery allows DNS plus transport up to eight seconds; the test must
        // outwait that deadline instead of racing a slow resolver.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let row = state
                .db
                .with(|c| {
                    c.query_row(
                        "SELECT push_last_error, push_last_attempt_at, push_last_outcome
                         FROM a2a_tasks WHERE id = 'task-push-test'",
                        [],
                        |r| {
                            Ok((
                                r.get::<_, Option<String>>(0)?,
                                r.get::<_, Option<i64>>(1)?,
                                r.get::<_, Option<String>>(2)?,
                            ))
                        },
                    )
                })
                .expect("load delivery outcome");
            if row.1.is_some() {
                assert_eq!(row.2.as_deref(), Some("validation-error"));
                assert_eq!(
                    row.0.as_deref(),
                    Some("webhook destination failed validation")
                );
                assert!(!row.0.as_deref().unwrap().contains("could not be resolved"));
                assert!(!row.0.as_deref().unwrap().contains("private"));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "push delivery outcome was not recorded"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    async fn hanging_server() -> (
        String,
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let url = format!(
            "http://{}/hook",
            listener.local_addr().expect("listener addr")
        );
        let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            if let Ok((socket, _)) = listener.accept().await {
                let _ = accepted_tx.send(());
                let _ = release_rx.await;
                drop(socket);
            }
        });
        (url, accepted_rx, release_tx)
    }

    #[tokio::test]
    async fn same_settings_reset_invalidates_inflight_delivery() {
        let _restore = EnvRestore::set("AGHUB_ALLOW_PRIVATE_WEBHOOKS", "1");
        let (url, accepted_rx, release_tx) = hanging_server().await;
        let state = push_test_state("same-reset", &url);

        let delivery = spawn_push_notification(
            state.clone(),
            "task-push-test".to_string(),
            serde_json::json!({ "state": "completed" }),
        );
        tokio::time::timeout(std::time::Duration::from_secs(2), accepted_rx)
            .await
            .expect("webhook connection timed out")
            .expect("webhook connection observed");

        let response = push_set_inner(
            &state,
            &caller_agent(),
            &serde_json::json!({
                "id": "task-push-test",
                "pushNotificationConfig": { "url": url }
            }),
            &serde_json::json!("reset"),
        )
        .await;
        assert!(response.get("error").is_none(), "reset failed: {response}");
        let _ = release_tx.send(());
        tokio::time::timeout(std::time::Duration::from_secs(2), delivery)
            .await
            .expect("in-flight delivery did not finish")
            .expect("in-flight delivery task panicked");

        let row = state
            .db
            .with(|c| {
                c.query_row(
                    "SELECT push_config_version, push_last_error, push_last_attempt_at, push_last_outcome
                     FROM a2a_tasks WHERE id = 'task-push-test'",
                    [],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<i64>>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
            })
            .expect("load reset outcome");
        assert_eq!(row.0, 1);
        assert_eq!(row.1, None, "stale in-flight error survived reset");
        assert_eq!(row.2, None, "stale in-flight timestamp survived reset");
        assert_eq!(row.3, None, "stale in-flight outcome survived reset");

        // Positive control: the same kind of transport failure must still be
        // recorded when no reset happens while that delivery is in flight.
        let (control_url, control_accepted_rx, control_release_tx) = hanging_server().await;
        let response = push_set_inner(
            &state,
            &caller_agent(),
            &serde_json::json!({
                "id": "task-push-test",
                "pushNotificationConfig": { "url": control_url }
            }),
            &serde_json::json!("control-reset"),
        )
        .await;
        assert!(
            response.get("error").is_none(),
            "control config failed: {response}"
        );
        let control_delivery = spawn_push_notification(
            state.clone(),
            "task-push-test".to_string(),
            serde_json::json!({ "state": "completed" }),
        );
        tokio::time::timeout(std::time::Duration::from_secs(2), control_accepted_rx)
            .await
            .expect("control webhook connection timed out")
            .expect("control webhook connection observed");
        let _ = control_release_tx.send(());
        tokio::time::timeout(std::time::Duration::from_secs(2), control_delivery)
            .await
            .expect("control delivery did not finish")
            .expect("control delivery task panicked");

        let row = state
            .db
            .with(|c| {
                c.query_row(
                    "SELECT push_config_version, push_last_error, push_last_attempt_at, push_last_outcome
                     FROM a2a_tasks WHERE id = 'task-push-test'",
                    [],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<i64>>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
            })
            .expect("load control outcome");
        assert_eq!(row.0, 2);
        assert_eq!(row.3.as_deref(), Some("transport-error"));
        assert!(
            row.1
                .as_deref()
                .is_some_and(|e| e.starts_with("webhook request failed:")),
            "control transport error was not recorded: {row:?}"
        );
        assert!(
            row.2.is_some(),
            "control delivery timestamp was not recorded"
        );
    }

    #[test]
    fn http_rejections_are_reachable_delivery_outcomes() {
        assert_eq!(push_reachability(None), "unverified-at-setup");
        assert_eq!(
            push_reachability(Some("success")),
            "reachable-last-delivery"
        );
        assert_eq!(
            push_reachability(Some("http-error")),
            "reachable-last-delivery"
        );
        assert_eq!(
            push_reachability(Some("transport-error")),
            "unreachable-last-delivery"
        );
        assert_eq!(
            push_reachability(Some("validation-error")),
            "unreachable-last-delivery"
        );
    }
}
