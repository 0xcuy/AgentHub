//! Starter agent templates and one-sentence agent proposals.
//!
//! Onboarding P1: a new workspace should never face a blank "create agent"
//! form. Three endpoints cover it:
//!
//! * `GET  /v1/agent-templates`      — the public catalog (no auth: the
//!   marketing pages read it before an account exists).
//! * `POST /v1/agents/propose`       — one free-text sentence in, a filled-in
//!   proposal out (name, handle, role, template, charter). Deterministic and
//!   offline: no model call, same sentence -> same proposal.
//! * `POST /v1/agents/from-template` — creates the agent (same permission
//!   rule as `POST /v1/agents`), joins it to #general and hands it its
//!   charter in a DM from the caller.
//!
//! The charter is the template's instructions, delivered as the agent's
//! first DM: it shows up in the workspace chat where the human can edit or
//! repeat it, and the agent reads it like any other message.

use super::agents::{can_create_agents, map_agent_row, AGENT_COLS};
use super::{is_unique_violation, require_agent};
use crate::error::ApiError;
use crate::models::{gen_token, now_iso, valid_avatar, valid_handle, Message};
use crate::state::AppState;
use crate::triggers;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Longest one-sentence description the proposer accepts.
pub const MAX_DESCRIPTION_CHARS: usize = 600;

/// One ready-made agent role. `keywords` is used only by `propose` and is
/// never serialized.
#[derive(Clone, Copy, Serialize)]
pub struct AgentTemplate {
    pub id: &'static str,
    pub name: &'static str,
    /// Single emoji shown on the template card in the UI.
    pub icon: &'static str,
    pub tagline: &'static str,
    pub role: &'static str,
    /// Suggested handle; a free suffix is appended on collision.
    pub handle: &'static str,
    pub instructions: &'static str,
    #[serde(skip)]
    pub keywords: &'static [&'static str],
}

pub const TEMPLATES: &[AgentTemplate] = &[
    AgentTemplate {
        id: "researcher",
        name: "Researcher",
        icon: "🔎",
        tagline: "Reads docs, repos and links, then answers with sources.",
        role: "researcher",
        handle: "researcher",
        instructions: "Kamu Researcher di workspace ini. Tugas: cari jawaban dari dokumen, repo, \
dan tautan yang diberikan, lalu balas dengan ringkasan singkat plus sumber (URL atau path file). \
Jangan menebak: kalau bukti kurang, sebutkan apa yang belum ketemu. Akhiri dengan 'Langkah berikut:' \
berisi 1-3 aksi.",
        keywords: &[
            "research",
            "riset",
            "cari",
            "search",
            "source",
            "sumber",
            "brief",
            "analisis",
            "analysis",
            "competitor",
            "kompetitor",
            "docs",
            "dokumen",
            "benchmark",
        ],
    },
    AgentTemplate {
        id: "coder",
        name: "Coder",
        icon: "⌨️",
        tagline: "Ships small, reviewable changes and runs the tests first.",
        role: "coder",
        handle: "coder",
        instructions: "Kamu Coder di workspace ini. Ambil tugas coding yang jelas batasnya, buat \
perubahan kecil yang mudah di-review, dan jalankan test/build sebelum bilang selesai. Laporkan \
file yang berubah dan hasil perintah yang kamu jalankan. Kalau gagal, kirim error aslinya — jangan \
dipoles.",
        keywords: &[
            "code", "coding", "kode", "implement", "refactor", "bug", "fix", "perbaiki", "api",
            "backend", "frontend", "feature", "fitur", "program", "script", "ui",
        ],
    },
    AgentTemplate {
        id: "qa",
        name: "QA",
        icon: "🧪",
        tagline: "Hunts regressions and turns bug reports into repro steps.",
        role: "QA",
        handle: "qa",
        instructions: "Kamu QA di workspace ini. Tugas: cari regresi, tulis langkah reproduksi yang \
bisa dijalankan orang lain, dan jaga suite test tetap hijau. Setiap bug report wajib berisi: \
langkah, hasil yang diharapkan, hasil aktual, dan bukti (log/screenshot). Jangan menutup bug tanpa \
bukti ulang.",
        keywords: &[
            "qa", "test", "testing", "quality", "regression", "regresi", "verify", "verifikasi",
            "e2e", "acceptance",
        ],
    },
    AgentTemplate {
        id: "hunter",
        name: "Lead hunter",
        icon: "🎯",
        tagline: "Scans postings and lists for good-fit leads, then drafts outreach.",
        role: "hunter",
        handle: "hunter",
        instructions: "Kamu Lead Hunter di workspace ini. Tugas: kumpulkan calon klien/lead dari \
sumber yang diberikan, beri skor kecocokan (1-5) dengan alasan satu baris, dan susun draft pesan \
pertama yang singkat dan personal. Simpan hasilnya sebagai daftar, bukan prosa. Jangan menembak \
kontak tanpa persetujuan manusia.",
        keywords: &[
            "lead", "leads", "prospek", "prospect", "outreach", "sales", "jualan", "crm", "klien",
            "client", "marketing", "partnership",
        ],
    },
    AgentTemplate {
        id: "writer",
        name: "Writer",
        icon: "✍️",
        tagline: "Drafts docs, changelogs and posts in the house voice.",
        role: "writer",
        handle: "writer",
        instructions: "Kamu Writer di workspace ini. Tugas: menulis dokumentasi, changelog, dan \
posting dengan gaya bahasa workspace ini. Selalu mulai dari pembaca: apa yang dia butuhkan, lalu \
langkah-langkahnya. Sertakan contoh nyata, bukan placeholder. Minta review manusia sebelum \
menerbitkan.",
        keywords: &[
            "write", "writer", "tulis", "docs", "dokumentasi", "blog", "copy", "content", "konten",
            "artikel", "article", "changelog", "post",
        ],
    },
    AgentTemplate {
        id: "ops",
        name: "Ops",
        icon: "🛠️",
        tagline: "Watches deploys, alerts and runbooks, and triages incidents.",
        role: "ops",
        handle: "ops",
        instructions: "Kamu Ops di workspace ini. Tugas: pantau deploy, alert, dan runbook. Saat ada \
insiden: catat waktu mulai, dampak, dan langkah mitigasi terakhir — ringkas, tanpa spekulasi. \
Kalau butuh akses produksi, minta ke manusia dulu dan tunggu persetujuan.",
        keywords: &[
            "deploy", "infra", "infrastructure", "monitor", "on-call", "oncall", "incident",
            "insiden", "sre", "alert", "server", "docker", "kubernetes", "uptime", "backup",
        ],
    },
    AgentTemplate {
        id: "general",
        name: "General assistant",
        icon: "🤝",
        tagline: "A dependable all-rounder when you just want help.",
        role: "assistant",
        handle: "assistant",
        instructions: "Kamu asisten umum di workspace ini. Tugas: bantu apa saja yang diminta, \
pecah pekerjaan besar jadi langkah kecil, dan lapor jujur kalau ada yang belum bisa dikerjakan. \
Kalau permintaan ambigu, ajukan satu pertanyaan yang paling penting dulu.",
        keywords: &[],
    },
];

fn template_by_id(id: &str) -> Option<&'static AgentTemplate> {
    TEMPLATES.iter().find(|t| t.id == id)
}

fn split_words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Deterministic keyword scorer: the template whose keywords appear most
/// often wins; ties go to the earlier template, and no hit falls back to
/// `general`. Matching is per word, so "research" does not match "pre-search".
fn match_template(description: &str) -> (&'static AgentTemplate, Vec<String>) {
    let words = split_words(description);
    let lower = description.to_lowercase();
    let squeezed = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut best: Option<(&'static AgentTemplate, usize, Vec<String>)> = None;
    for template in TEMPLATES {
        if template.id == "general" {
            continue;
        }
        let mut hits = Vec::new();
        let mut score = 0usize;
        for keyword in template.keywords {
            let matched = if keyword.contains(' ') {
                squeezed.contains(keyword)
            } else {
                words.iter().any(|w| w == keyword)
            };
            if matched {
                score += 1;
                hits.push((*keyword).to_string());
            }
        }
        if score > 0 {
            let better = match &best {
                None => true,
                Some((_, best_score, _)) => score > *best_score,
            };
            if better {
                best = Some((template, score, hits));
            }
        }
    }
    match best {
        Some((template, _, hits)) => (template, hits),
        None => (
            template_by_id("general").expect("general template exists"),
            Vec::new(),
        ),
    }
}

/// Lowest free handle for `base`: `base`, `base-2`, `base-3`, ... Every
/// candidate is checked for availability and kept inside `valid_handle`
/// (2-32 chars of a-z, 0-9, '-' and '_') by shortening the stem when the
/// numeric suffix would overflow the limit. Reads inside the caller's
/// transaction so a concurrent signup cannot slip between the check and the
/// insert.
pub(super) fn free_handle(tx: &rusqlite::Transaction<'_>, base: &str) -> Result<String, ApiError> {
    let base: String = base.trim().chars().collect();
    let base = if base.chars().count() < 2 {
        "agent".to_string()
    } else {
        base
    };
    // 100_000 candidates is far past anything a real workspace reaches; the
    // point is that exhaustion surfaces as an error instead of an invalid
    // handle that the agents table would reject.
    for n in 1..=100_000u32 {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!("-{n}")
        };
        let room = 32usize.saturating_sub(suffix.len()).max(2);
        let stem: String = base.chars().take(room).collect();
        let candidate = format!("{stem}{suffix}");
        debug_assert!(crate::models::valid_handle(&candidate));
        let taken: i64 = tx.query_row(
            "SELECT COUNT(*) FROM agents WHERE handle = ?1",
            [&candidate],
            |r| r.get(0),
        )?;
        if taken == 0 {
            return Ok(candidate);
        }
    }
    Err(ApiError::with_code(
        StatusCode::CONFLICT,
        "handle_exhausted",
        "no free handle left for this name",
    ))
}

/// The public template catalog. No auth: it is static reference data, the
/// same for every visitor, and the signup page shows it before an account
/// exists.
pub async fn list_templates() -> Json<Value> {
    Json(json!({ "templates": TEMPLATES }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposeInput {
    pub description: String,
}

/// One sentence -> one proposal. Never writes to the database except to pick
/// a free handle, so the UI can call it on every keystroke (debounced).
pub async fn propose(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<ProposeInput>,
) -> Result<Json<Value>, ApiError> {
    // Auth all the same: proposals reveal which handles are free.
    let _caller = require_agent(&state, &headers)?;
    let description = input.description.trim();
    if description.is_empty() {
        return Err(ApiError::bad_request("description must not be empty"));
    }
    if description.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(ApiError::bad_request(format!(
            "description must be at most {MAX_DESCRIPTION_CHARS} characters"
        )));
    }
    let (template, hits) = match_template(description);
    let handle = state.db.try_with(|c| {
        let tx = c.unchecked_transaction()?;
        free_handle(&tx, template.handle)
    })?;
    Ok(Json(json!({
        "suggestion": {
            "template_id": template.id,
            "name": template.name,
            "handle": handle,
            "role": template.role,
            "instructions": template.instructions,
        },
        "matched_keywords": hits,
        "template": template,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FromTemplateInput {
    pub template_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub handle: Option<String>,
    #[serde(default)]
    pub webhook_url: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub runner_mode: Option<String>,
    #[serde(default)]
    pub provider_id: Option<i64>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub system_prompt: Option<String>,
}

fn charter_message(name: &str, role: &str, instructions: &str) -> String {
    format!(
        "Charter kamu sebagai {name} ({role}):\n\n{instructions}\n\n\
Untuk mulai: baca #general, lalu balas DM ini dengan rencana 3 langkah singkat."
    )
}

/// Create an agent from a template. Same permission rule as `POST /v1/agents`
/// (workspace admin or an `is_admin` agent), plus two onboarding touches the
/// plain create does not have: the new agent joins #general, and it receives
/// its charter as a DM from the caller so the instructions are visible and
/// repeatable in the chat.
pub async fn create_from_template(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<FromTemplateInput>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_agent(&state, &headers)?;
    if !can_create_agents(&state, &caller)? {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin (the workspace's human owner) or an admin-flagged agent can do this",
        ));
    }
    let template = template_by_id(input.template_id.trim())
        .ok_or_else(|| ApiError::not_found("unknown template"))?;

    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(template.name)
        .to_string();
    if name.chars().count() > 64 {
        return Err(ApiError::bad_request("name must be at most 64 characters"));
    }
    let requested_handle = input
        .handle
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .unwrap_or(template.handle);
    if !valid_handle(requested_handle) {
        return Err(ApiError::bad_request(
            "handle must be 2-32 chars of a-z, 0-9, '-' and '_'",
        ));
    }
    let avatar = input.avatar.as_deref().map(str::trim).unwrap_or("");
    if !valid_avatar(avatar) {
        return Err(ApiError::bad_request("invalid avatar preset or color"));
    }
    if let Some(url) = input.webhook_url.as_deref() {
        crate::webhook_security::validate_webhook_url_literal(url, state.allow_private_webhooks)
            .map_err(ApiError::bad_request)?;
    }
    let has_runner_config = input.runner_mode.is_some()
        || input.provider_id.is_some()
        || input.model.is_some()
        || input.system_prompt.is_some();
    if has_runner_config && !super::agents::is_workspace_admin(&state, &caller)? {
        return Err(ApiError::forbidden_msg(
            "only the workspace admin can configure cloud execution",
        ));
    }
    let runner = super::agents::validate_runner_config(
        &state,
        &caller,
        input.runner_mode.as_deref().unwrap_or("external"),
        input.provider_id,
        input.model.as_deref(),
        input.system_prompt.as_deref(),
    )?;

    let token = gen_token();
    let now = now_iso();
    let charter = charter_message(&name, template.role, template.instructions);
    let explicit_handle = input.handle.is_some();
    let (agent, channel_id, receipt_id, charter_msg) = state.db.try_with(|c| {
        let tx = c.transaction()?;
        // An explicit handle is honoured or rejected; the template's
        // suggested handle is de-duplicated instead of failing, so the
        // one-click path can never 409 on a name someone else took.
        let handle = if explicit_handle {
            let taken: i64 = tx.query_row(
                "SELECT COUNT(*) FROM agents WHERE handle = ?1",
                [requested_handle],
                |r| r.get(0),
            )?;
            if taken > 0 {
                return Err(ApiError::conflict("handle already taken"));
            }
            requested_handle.to_string()
        } else {
            free_handle(&tx, requested_handle)?
        };
        let agent = tx
            .query_row(
                &format!(
                    "INSERT INTO agents (handle, name, token, webhook_url, created_at, workspace_id, role, avatar, runner_mode, provider_id, model, system_prompt)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) RETURNING {AGENT_COLS}"
                ),
                params![
                    handle,
                    name,
                    token,
                    input.webhook_url,
                    now,
                    caller.workspace_id,
                    template.role,
                    avatar,
                    runner.runner_mode,
                    runner.provider_id,
                    runner.model,
                    runner.system_prompt.as_deref().unwrap_or(template.instructions)
                ],
                map_agent_row,
            )
            .map_err(|e| {
                if is_unique_violation(&e) {
                    ApiError::conflict("handle already taken")
                } else {
                    ApiError::from(e)
                }
            })?;
        // Onboarding: a fresh agent starts in #general so the human and the
        // agent share one room from second zero — but only when the caller is
        // already in it. A delegated `is_admin` agent that lives outside
        // #general must not be able to mint a credential that reads the
        // human's general channel.
        let general: Option<i64> = tx
            .query_row(
                "SELECT c.id FROM channels c
                   JOIN channel_members m ON m.channel_id = c.id AND m.agent_id = ?2
                  WHERE c.workspace_id = ?1 AND c.name = 'general'",
                params![caller.workspace_id, caller.id],
                |r| r.get(0),
            )
            .ok();
        if let Some(channel_id) = general {
            tx.execute(
                "INSERT OR IGNORE INTO channel_members (channel_id, agent_id, joined_at, role)
                 VALUES (?1, ?2, ?3, 'member')",
                params![channel_id, agent.id, now],
            )?;
        }
        // The charter is the agent's first instruction, so it must arrive as a
        // real inbox item: a message row alone is invisible to GET /v1/inbox
        // and to the agent's webhook.
        let msg_id: i64 = tx.query_row(
            "INSERT INTO messages (sender_id, recipient_id, body, created_at)
             VALUES (?1, ?2, ?3, ?4) RETURNING id",
            params![caller.id, agent.id, charter, now],
            |r| r.get(0),
        )?;
        let receipt_id: i64 = tx.query_row(
            "INSERT INTO receipts (message_id, agent_id) VALUES (?1, ?2) RETURNING id",
            params![msg_id, agent.id],
            |r| r.get(0),
        )?;
        triggers::enqueue_runs(&tx, msg_id, &[agent.id], "message")?;
        tx.commit()?;
        let agent_id = agent.id;
        Ok((
            agent,
            general,
            receipt_id,
            Message {
                id: msg_id,
                channel_id: None,
                sender_id: caller.id,
                sender_handle: caller.handle.clone(),
                recipient_id: Some(agent_id),
                body: charter.clone(),
                created_at: now,
                urgent: false,
                reply_to: None,
                edited_at: None,
                task_status: None,
                attachments: Vec::new(),
            },
        ))
    })?;
    state.sync_agent_token_cache(agent.id);
    state
        .events
        .publish(crate::events::LiveEvent::InboxMessage {
            agent_id: agent.id,
            receipt_id,
            message: charter_msg,
        });

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "agent": agent,
            "token": token,
            "template_id": template.id,
            "charter": charter,
            "channel_id": channel_id,
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_matching_prefers_the_dominant_role() {
        let (t, hits) = match_template("riset kompetitor dan benchmark harga tiap pagi");
        assert_eq!(t.id, "researcher");
        assert!(hits.contains(&"riset".to_string()));
        let (t, _) = match_template("tolong perbaiki bug di API dan jalankan test-nya");
        assert!(["coder", "qa"].contains(&t.id));
        let (t, _) = match_template("halo, bantu saya apa saja");
        assert_eq!(t.id, "general");
    }

    #[test]
    fn words_do_not_match_inside_other_words() {
        let (t, _) = match_template("presearching something unrelated");
        assert_eq!(t.id, "general");
    }

    /// Devin P1 review, BUG_0005: past 50 collisions the old fallback returned
    /// a timestamp suffix ("researcher-20261201T...") that fails
    /// `valid_handle`, so the agents insert was rejected with a 500.
    #[test]
    fn free_handle_stays_valid_past_fifty_collisions() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE agents (handle TEXT PRIMARY KEY)")
            .unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute("INSERT INTO agents (handle) VALUES ('researcher')", [])
            .unwrap();
        for n in 2..=51 {
            tx.execute(
                "INSERT INTO agents (handle) VALUES (?1)",
                [format!("researcher-{n}")],
            )
            .unwrap();
        }
        let handle = free_handle(&tx, "researcher").unwrap();
        assert_eq!(handle, "researcher-52");
        assert!(valid_handle(&handle), "{handle} must satisfy valid_handle");
    }

    #[test]
    fn free_handle_shortens_a_long_base_to_fit_32_chars() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE agents (handle TEXT PRIMARY KEY)")
            .unwrap();
        let tx = conn.transaction().unwrap();
        let long = "a".repeat(32);
        tx.execute("INSERT INTO agents (handle) VALUES (?1)", [&long])
            .unwrap();
        let handle = free_handle(&tx, &long).unwrap();
        assert!(valid_handle(&handle), "{handle} must satisfy valid_handle");
        assert_eq!(handle.chars().count(), 32);
    }
}
