//! Built-in BYOK cloud runner.
//!
//! The runner is deliberately conservative: provider URLs are revalidated and
//! DNS-pinned with the same SSRF defenses as webhooks, redirects are never
//! followed, response bodies are capped, keys exist in memory only for one
//! request, and errors are sanitized before they are stored in `agent_runs`.

use crate::api::dead_letters::{
    deliver_generated_reply_tx, publish_dead_letter, publish_inserted, sender_ref,
    GeneratedReplyWrite,
};
use crate::api::providers::{validate_provider_base_url, ProviderRecord};
use crate::error::ApiError;
use crate::models::{now_iso, Agent};
use crate::state::AppState;
use futures_util::StreamExt;
use rusqlite::params;
use serde_json::{json, Value};
use std::time::Duration;

const CLOUD_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_ERROR_SNIPPET: usize = 180;
const MAX_REPLY_CHARS: usize = 12_000;
const HISTORY_LIMIT: i64 = 14;
const MEMORY_LIMIT: i64 = 5;
const MAX_CLOUD_BOT_CHAIN: i64 = 3;
const MAX_OUTPUT_TOKENS: u32 = 900;

pub enum CloudOutcome {
    Replied,
    Skipped(&'static str),
    Terminal(String),
}

struct MessageTurn {
    role: &'static str,
    content: String,
}

struct LlmAnswer {
    text: String,
    input_tokens: i64,
    output_tokens: i64,
    cached_tokens: i64,
    cost_usd: Option<f64>,
}

struct CloudContext {
    agent: Agent,
    provider: ProviderRecord,
    message_id: i64,
    target_type: &'static str,
    target_id: i64,
    incoming_sender_id: i64,
    circuit_open: bool,
    bot_chain_depth: i64,
    history: Vec<(i64, String, String)>,
    corrections: Vec<String>,
    memories: Vec<String>,
}

fn clip(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn endpoint(base: &str, path: &str) -> String {
    if let Ok(mut url) = reqwest::Url::parse(base) {
        url.set_fragment(None);
        let prefix = url.path().trim_end_matches('/').to_string();
        url.set_path(&format!("{prefix}{path}"));
        return url.to_string();
    }
    format!("{}{}", base.trim_end_matches('/'), path)
}

fn sanitize_snippet(raw: &str, api_key: &str) -> String {
    let redacted = raw.replace(api_key, "[redacted]");
    clip(
        &redacted
            .chars()
            .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
            .collect::<String>(),
        MAX_ERROR_SNIPPET,
    )
}

async fn read_capped(resp: reqwest::Response, cap: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| crate::webhook_security::sanitized_transport_error(&e))?;
        if out.len() + chunk.len() > cap {
            return Err("provider response exceeded the size limit".to_string());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn send_provider_request(
    state: &AppState,
    url: &str,
    build: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
) -> Result<(reqwest::StatusCode, Vec<u8>), String> {
    let (client, url) = crate::webhook_security::pinned_webhook_client_within(
        url,
        state.allow_private_webhooks,
        CLOUD_TIMEOUT,
    )
    .await?;
    let resp = build(client.post(url))
        .send()
        .await
        .map_err(|e| crate::webhook_security::sanitized_transport_error(&e))?;
    let status = resp.status();
    let bytes = read_capped(resp, MAX_RESPONSE_BYTES).await?;
    Ok((status, bytes))
}

fn response_error(
    provider: &str,
    status: reqwest::StatusCode,
    bytes: &[u8],
    api_key: &str,
) -> String {
    let raw = String::from_utf8_lossy(bytes);
    let snippet = sanitize_snippet(&raw, api_key);
    if snippet.is_empty() {
        format!("{provider} returned HTTP {status}")
    } else {
        format!("{provider} returned HTTP {status}: {snippet}")
    }
}

fn openai_like_body(model: &str, system: &str, turns: &[MessageTurn], max_tokens: u32) -> Value {
    let mut messages = vec![json!({"role":"system","content":system})];
    messages.extend(
        turns
            .iter()
            .map(|t| json!({"role": t.role, "content": t.content})),
    );
    json!({
        "model": model,
        "messages": messages,
        "max_tokens": max_tokens,
        "temperature": 0.2,
    })
}

fn parse_openai_like(v: &Value) -> Result<LlmAnswer, String> {
    let content = if let Some(text) = v["choices"][0]["message"]["content"].as_str() {
        text.to_string()
    } else {
        v["choices"][0]["message"]["content"]
            .as_array()
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default()
    };
    Ok(LlmAnswer {
        text: content.trim().to_string(),
        input_tokens: v["usage"]["prompt_tokens"].as_i64().unwrap_or(0),
        output_tokens: v["usage"]["completion_tokens"].as_i64().unwrap_or(0),
        cached_tokens: v["usage"]["prompt_tokens_details"]["cached_tokens"]
            .as_i64()
            .unwrap_or(0),
        cost_usd: v["usage"]["cost"].as_f64().or_else(|| v["cost"].as_f64()),
    })
}

async fn call_openai_like(
    state: &AppState,
    provider: &ProviderRecord,
    api_key: &str,
    model: &str,
    system: &str,
    turns: &[MessageTurn],
    max_tokens: u32,
) -> Result<LlmAnswer, String> {
    let base = provider
        .base_url
        .as_deref()
        .ok_or_else(|| "provider is missing base_url".to_string())?;
    let url = endpoint(base, "/chat/completions");
    let body = openai_like_body(model, system, turns, max_tokens);
    let (status, bytes) =
        send_provider_request(state, &url, |req| req.bearer_auth(api_key).json(&body)).await?;
    if !status.is_success() {
        return Err(response_error(&provider.provider, status, &bytes, api_key));
    }
    let v: Value =
        serde_json::from_slice(&bytes).map_err(|_| "provider returned invalid JSON".to_string())?;
    parse_openai_like(&v)
}

async fn call_anthropic(
    state: &AppState,
    provider: &ProviderRecord,
    api_key: &str,
    model: &str,
    system: &str,
    turns: &[MessageTurn],
    max_tokens: u32,
) -> Result<LlmAnswer, String> {
    let base = provider
        .base_url
        .as_deref()
        .ok_or_else(|| "provider is missing base_url".to_string())?;
    let url = endpoint(base, "/v1/messages");
    // Anthropic requires a user-first alternating conversation. Channel
    // history can start mid-thread or contain consecutive same-role rows, so
    // normalize losslessly by merging adjacent rows and inserting a tiny
    // context marker when the oldest retained turn is assistant output.
    let mut normalized: Vec<(String, String)> = Vec::new();
    for t in turns {
        let role = if t.role == "assistant" {
            "assistant"
        } else {
            "user"
        }
        .to_string();
        if let Some((last_role, last_text)) = normalized.last_mut() {
            if *last_role == role {
                last_text.push_str("\n\n");
                last_text.push_str(&t.content);
                continue;
            }
        }
        normalized.push((role, t.content.clone()));
    }
    if normalized.first().map(|(role, _)| role.as_str()) == Some("assistant") {
        normalized.insert(
            0,
            (
                "user".to_string(),
                "[context begins mid-conversation]".to_string(),
            ),
        );
    }
    let messages: Vec<Value> = normalized
        .into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect();
    let body = json!({
        "model": model,
        "max_tokens": max_tokens,
        "temperature": 0.2,
        "system": system,
        "messages": messages,
    });
    let (status, bytes) = send_provider_request(state, &url, |req| {
        req.header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
    })
    .await?;
    if !status.is_success() {
        return Err(response_error(&provider.provider, status, &bytes, api_key));
    }
    let v: Value =
        serde_json::from_slice(&bytes).map_err(|_| "provider returned invalid JSON".to_string())?;
    let text = v["content"]
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter(|p| p["type"] == "text")
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    Ok(LlmAnswer {
        text: text.trim().to_string(),
        input_tokens: v["usage"]["input_tokens"].as_i64().unwrap_or(0),
        output_tokens: v["usage"]["output_tokens"].as_i64().unwrap_or(0),
        cached_tokens: v["usage"]["cache_read_input_tokens"].as_i64().unwrap_or(0),
        cost_usd: None,
    })
}

fn path_encode_model(model: &str) -> String {
    let mut out = String::new();
    for b in model.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b':') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn call_gemini(
    state: &AppState,
    provider: &ProviderRecord,
    api_key: &str,
    model: &str,
    system: &str,
    turns: &[MessageTurn],
    max_tokens: u32,
) -> Result<LlmAnswer, String> {
    let base = provider
        .base_url
        .as_deref()
        .ok_or_else(|| "provider is missing base_url".to_string())?;
    let url = endpoint(
        base,
        &format!("/models/{}:generateContent", path_encode_model(model)),
    );
    let contents: Vec<Value> = turns
        .iter()
        .map(|t| {
            json!({
                "role": if t.role == "assistant" { "model" } else { "user" },
                "parts": [{"text": t.content}],
            })
        })
        .collect();
    let body = json!({
        "systemInstruction": {"parts": [{"text": system}]},
        "contents": contents,
        "generationConfig": {"temperature": 0.2, "maxOutputTokens": max_tokens},
    });
    let (status, bytes) = send_provider_request(state, &url, |req| {
        req.header("x-goog-api-key", api_key).json(&body)
    })
    .await?;
    if !status.is_success() {
        return Err(response_error(&provider.provider, status, &bytes, api_key));
    }
    let v: Value =
        serde_json::from_slice(&bytes).map_err(|_| "provider returned invalid JSON".to_string())?;
    let text = v["candidates"][0]["content"]["parts"]
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    Ok(LlmAnswer {
        text: text.trim().to_string(),
        input_tokens: v["usageMetadata"]["promptTokenCount"].as_i64().unwrap_or(0),
        output_tokens: v["usageMetadata"]["candidatesTokenCount"]
            .as_i64()
            .unwrap_or(0),
        cached_tokens: v["usageMetadata"]["cachedContentTokenCount"]
            .as_i64()
            .unwrap_or(0),
        cost_usd: None,
    })
}

async fn call_provider(
    state: &AppState,
    provider: &ProviderRecord,
    api_key: &str,
    model: &str,
    system: &str,
    turns: &[MessageTurn],
    max_tokens: u32,
) -> Result<LlmAnswer, String> {
    match provider.provider.as_str() {
        "anthropic" => {
            call_anthropic(state, provider, api_key, model, system, turns, max_tokens).await
        }
        "gemini" => call_gemini(state, provider, api_key, model, system, turns, max_tokens).await,
        "openai" | "openrouter" | "custom" => {
            call_openai_like(state, provider, api_key, model, system, turns, max_tokens).await
        }
        other => Err(format!("unsupported provider '{other}'")),
    }
}

fn estimate_cost_usd(model: &str, input_tokens: i64, output_tokens: i64) -> f64 {
    let m = model.to_ascii_lowercase();
    let (input_per_m, output_per_m) = if m.contains("gpt-4o-mini") {
        (0.15, 0.60)
    } else if m.contains("gpt-4o") {
        (2.50, 10.0)
    } else if m.contains("haiku") {
        (0.80, 4.0)
    } else if m.contains("sonnet") || m.contains("opus") {
        (3.0, 15.0)
    } else if m.contains("flash") {
        (0.30, 2.50)
    } else if m.contains("gemini") {
        (1.25, 10.0)
    } else {
        // Unknown/custom endpoints cannot be priced reliably. A conservative
        // nonzero estimate is safer for cost guardrails than pretending the
        // invocation was free.
        (1.0, 3.0)
    };
    (input_tokens.max(0) as f64 / 1_000_000.0) * input_per_m
        + (output_tokens.max(0) as f64 / 1_000_000.0) * output_per_m
}

fn fts_match_expr(q: &str) -> Option<String> {
    let terms: Vec<String> = q
        .split_whitespace()
        .filter_map(|token| {
            let cleaned: String = token.chars().filter(|c| *c != '"').collect();
            (!cleaned.is_empty()).then(|| format!("\"{cleaned}\"*"))
        })
        .take(8)
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

fn load_cloud_context(state: &AppState, run_id: i64) -> Result<Option<CloudContext>, ApiError> {
    state.db.try_with(|c| {
        let row = c.query_row(
            "SELECT a.id, a.handle, a.name, a.webhook_url, a.role, a.created_at, a.workspace_id,
                    a.avatar, a.heartbeat_status, a.current_task, a.repo, a.branch, a.last_seen_at,
                    a.runner_mode, a.provider_id, a.model, a.system_prompt, r.message_id
             FROM agent_runs r JOIN agents a ON a.id = r.agent_id
             WHERE r.id = ?1 AND a.runner_mode = 'cloud'",
            [run_id],
            |r| {
                Ok((
                    crate::api::agents::map_agent_row_full(r, 0)?,
                    r.get::<_, Option<i64>>(17)?,
                ))
            },
        );
        let Ok((agent, message_id)) = row else {
            return Ok(None);
        };
        let Some(message_id) = message_id else {
            return Ok(None);
        };
        let message = c.query_row(
            "SELECT sender_id, channel_id, recipient_id, body FROM messages WHERE id = ?1",
            [message_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        );
        let Ok((sender_id, channel_id, recipient_id, incoming_body)) = message else {
            return Ok(None);
        };
        let (target_type, target_id) = if let Some(channel_id) = channel_id {
            ("channel", channel_id)
        } else if recipient_id == Some(agent.id) && sender_id != agent.id {
            ("dm", sender_id)
        } else {
            return Ok(None);
        };
        let provider_id = agent.provider_id.ok_or_else(|| {
            ApiError::bad_request("cloud agent is missing provider_id")
        })?;
        if let Some(ch) = channel_id {
            let still_member: i64 = c.query_row(
                "SELECT COUNT(*) FROM channel_members WHERE channel_id = ?1 AND agent_id = ?2",
                params![ch, agent.id],
                |r| r.get(0),
            )?;
            if still_member == 0 {
                return Ok(None);
            }
        }
        let provider = crate::api::providers::load_provider_conn(c, agent.workspace_id, provider_id)?
            .ok_or_else(|| ApiError::not_found("provider not found"))?;
        let circuit_open = crate::api::usage::cloud_circuit_open(c, agent.workspace_id, agent.id)?;

        // Count consecutive newest messages sent by cloud agents. Any human /
        // externally driven sender resets the chain, so ordinary webhook bot
        // traffic does not consume the built-in runner's loop budget.
        let history_sql = if channel_id.is_some() {
            "SELECT m.id, a.handle, m.body, a.runner_mode FROM messages m JOIN agents a ON a.id = m.sender_id
             WHERE m.channel_id = ?1 AND m.id <= ?2 ORDER BY m.id DESC LIMIT 12"
        } else {
            "SELECT m.id, a.handle, m.body, a.runner_mode FROM messages m JOIN agents a ON a.id = m.sender_id
             WHERE m.channel_id IS NULL AND ((m.sender_id = ?1 AND m.recipient_id = ?2) OR (m.sender_id = ?2 AND m.recipient_id = ?1))
             ORDER BY m.id DESC LIMIT 12"
        };
        let mut stmt = c.prepare(history_sql)?;
        let rows: Vec<(i64, String, String, String)> = if channel_id.is_some() {
            stmt.query_map(params![target_id, message_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map(params![agent.id, target_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        let mut depth = 0i64;
        for (_, _, _, mode) in &rows {
            if mode == "cloud" {
                depth += 1;
            } else {
                break;
            }
        }
        let history: Vec<(i64, String, String)> = rows
            .into_iter()
            .take(HISTORY_LIMIT as usize)
            .rev()
            .map(|(id, handle, body, _)| (id, handle, clip(&body, 1600)))
            .collect();

        let corrections: Vec<String> = c
            .prepare(
                "SELECT instruction FROM run_corrections
                 WHERE workspace_id = ?1 AND run_id = ?2 AND status != 'canceled'
                 ORDER BY id DESC LIMIT 5",
            )?
            .query_map(params![agent.workspace_id, run_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|s| clip(&s, 800))
            .collect();

        let mut memories: Vec<String> = Vec::new();
        if let Some(expr) = fts_match_expr(&incoming_body) {
            let memory_sql = if let Some(ch) = channel_id {
                format!(
                    "SELECT m.content FROM memories m JOIN memories_fts f ON f.memory_id = m.id
                     JOIN agents owner ON owner.id = m.agent_id
                     WHERE memories_fts MATCH ?1 AND owner.workspace_id = ?2
                       AND ((m.scope = 'private' AND m.agent_id = ?3) OR (m.scope = 'channel' AND m.channel_id = {ch}))
                     ORDER BY m.id DESC LIMIT ?4"
                )
            } else {
                "SELECT m.content FROM memories m JOIN memories_fts f ON f.memory_id = m.id
                 JOIN agents owner ON owner.id = m.agent_id
                 WHERE memories_fts MATCH ?1 AND owner.workspace_id = ?2
                   AND m.scope = 'private' AND m.agent_id = ?3
                 ORDER BY m.id DESC LIMIT ?4"
                    .to_string()
            };
            if let Ok(mut stmt) = c.prepare(&memory_sql) {
                memories = stmt
                    .query_map(
                        params![expr, agent.workspace_id, agent.id, MEMORY_LIMIT],
                        |r| r.get::<_, String>(0),
                    )?
                    .filter_map(|r| r.ok())
                    .map(|s| clip(&s, 900))
                    .collect();
            }
        }
        if memories.len() < 3 {
            let fallback_sql = if channel_id.is_some() {
                "SELECT content FROM memories WHERE agent_id = ?1
                   AND (scope = 'private' OR (scope = 'channel' AND channel_id = ?2))
                 ORDER BY id DESC LIMIT 3"
            } else {
                "SELECT content FROM memories WHERE agent_id = ?1 AND scope = 'private' ORDER BY id DESC LIMIT 3"
            };
            if let Ok(mut stmt) = c.prepare(fallback_sql) {
                let rows: Vec<String> = if let Some(ch) = channel_id {
                    stmt.query_map(params![agent.id, ch], |r| r.get::<_, String>(0))?
                        .filter_map(|r| r.ok())
                        .collect()
                } else {
                    stmt.query_map([agent.id], |r| r.get::<_, String>(0))?
                        .filter_map(|r| r.ok())
                        .collect()
                };
                for mem in rows {
                    let mem = clip(&mem, 900);
                    if !memories.contains(&mem) {
                        memories.push(mem);
                    }
                    if memories.len() >= 3 {
                        break;
                    }
                }
            }
        }

        Ok(Some(CloudContext {
            agent,
            provider,
            message_id,
            target_type,
            target_id,
            incoming_sender_id: sender_id,
            circuit_open,
            bot_chain_depth: depth,
            history,
            corrections,
            memories,
        }))
    })
}

fn build_prompt(ctx: &CloudContext) -> (String, Vec<MessageTurn>) {
    let base = ctx
        .agent
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(
            "You are a concise, helpful AI teammate in this AgentHub workspace. Answer the latest message directly, be honest about uncertainty, and never reveal credentials or internal keys.",
        );
    let mut system = base.to_string();
    system.push_str(
        "\n\nWorkspace safety rules: keep replies concise; do not invent access you do not have; ask one focused question when the request is ambiguous; never expose API keys or bearer tokens.",
    );
    if !ctx.corrections.is_empty() {
        system.push_str("\n\nActive steering corrections for this run (highest priority first):\n");
        for correction in ctx.corrections.iter().rev() {
            system.push_str("- ");
            system.push_str(correction);
            system.push('\n');
        }
    }
    if !ctx.memories.is_empty() {
        system.push_str("\nRelevant workspace memory:\n");
        for memory in &ctx.memories {
            system.push_str("- ");
            system.push_str(memory);
            system.push('\n');
        }
    }
    let turns = ctx
        .history
        .iter()
        .map(|(_id, handle, body)| MessageTurn {
            role: if *handle == ctx.agent.handle {
                "assistant"
            } else {
                "user"
            },
            content: format!("@{handle}: {body}"),
        })
        .collect();
    (system, turns)
}

fn record_usage(
    state: &AppState,
    ctx: &CloudContext,
    run_id: i64,
    model: &str,
    answer: Option<&LlmAnswer>,
    error_signature: Option<&str>,
) {
    let input = answer.map(|a| a.input_tokens).unwrap_or(0);
    let output = answer.map(|a| a.output_tokens).unwrap_or(0);
    let cached = answer.map(|a| a.cached_tokens).unwrap_or(0);
    let cost = answer
        .and_then(|a| a.cost_usd)
        .unwrap_or_else(|| estimate_cost_usd(model, input, output));
    let result = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let tripped = crate::api::usage::record_cloud_usage_tx(
            &tx,
            ctx.agent.workspace_id,
            ctx.agent.id,
            run_id,
            model,
            input,
            output,
            cached,
            cost,
            error_signature,
        )?;
        if let Some(reason) = tripped {
            crate::api::ledger::append_ledger_event_conn(
                &tx,
                &state.ledger_key,
                ctx.agent.workspace_id,
                "budget.tripped",
                Some(ctx.agent.id),
                Some("agent"),
                Some(&ctx.agent.id.to_string()),
                json!({"reason": reason, "source": "cloud_runner"}),
            )?;
        }
        tx.commit()?;
        Ok::<_, ApiError>(())
    });
    if let Err(e) = result {
        tracing::warn!(run_id, error = %e.message, "failed to record cloud runner usage");
    }
}

fn finish_run(
    state: &AppState,
    run_id: i64,
    status: &str,
    result: Option<&str>,
    error: Option<&str>,
) {
    let _ = state.db.with(|c| {
        c.execute(
            "UPDATE agent_runs SET status = ?1, result = ?2, last_error = ?3,
                attempts = attempts + 1, next_attempt_at = NULL, updated_at = ?4
             WHERE id = ?5",
            params![status, result, error, now_iso(), run_id],
        )
    });
}

/// Execute one queued cloud run. Terminal outcomes are persisted here;
/// retryable provider/transport failures bubble back to the outbox retry
/// policy as Err.
pub async fn execute_cloud_run(state: &AppState, run_id: i64) -> Result<CloudOutcome, String> {
    let ctx = match load_cloud_context(state, run_id) {
        Ok(Some(ctx)) => ctx,
        Ok(None) => {
            finish_run(
                state,
                run_id,
                "canceled",
                None,
                Some("cloud run target or configuration missing"),
            );
            return Ok(CloudOutcome::Skipped("target_missing"));
        }
        Err(e) => {
            finish_run(state, run_id, "failed", None, Some(&clip(&e.message, 500)));
            return Ok(CloudOutcome::Terminal("configuration error".to_string()));
        }
    };
    if ctx.incoming_sender_id == ctx.agent.id {
        finish_run(
            state,
            run_id,
            "canceled",
            None,
            Some("self-message loop prevented"),
        );
        return Ok(CloudOutcome::Skipped("self_loop"));
    }
    if ctx.bot_chain_depth >= MAX_CLOUD_BOT_CHAIN {
        finish_run(
            state,
            run_id,
            "canceled",
            None,
            Some("bot-to-bot loop cap reached"),
        );
        return Ok(CloudOutcome::Skipped("bot_loop_guard"));
    }
    if ctx.circuit_open {
        finish_run(
            state,
            run_id,
            "canceled",
            None,
            Some("circuit breaker is open"),
        );
        return Ok(CloudOutcome::Skipped("circuit_open"));
    }
    if !ctx.provider.is_active {
        finish_run(
            state,
            run_id,
            "canceled",
            None,
            Some("provider is inactive"),
        );
        return Ok(CloudOutcome::Skipped("provider_inactive"));
    }
    if let Err(e) = validate_provider_base_url(
        &ctx.provider.provider,
        ctx.provider.base_url.as_deref(),
        state.allow_private_webhooks,
    ) {
        finish_run(state, run_id, "failed", None, Some(&clip(&e.message, 500)));
        return Ok(CloudOutcome::Terminal(
            "provider base_url rejected".to_string(),
        ));
    }
    let api_key = match state.provider_key.decrypt(&ctx.provider.encrypted_api_key) {
        Ok(key) => key,
        Err(_) => {
            finish_run(
                state,
                run_id,
                "failed",
                None,
                Some("provider key could not be decrypted"),
            );
            return Ok(CloudOutcome::Terminal(
                "provider key could not be decrypted".to_string(),
            ));
        }
    };
    let model = ctx
        .agent
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&ctx.provider.default_model)
        .to_string();
    let (system, turns) = build_prompt(&ctx);
    let answer = match call_provider(
        state,
        &ctx.provider,
        &api_key,
        &model,
        &system,
        &turns,
        MAX_OUTPUT_TOKENS,
    )
    .await
    {
        Ok(answer) => answer,
        Err(err) => {
            let sig = clip(err.split(':').next().unwrap_or("provider_error"), 80);
            record_usage(state, &ctx, run_id, &model, None, Some(&sig));
            // Client/config errors (auth, invalid model, malformed request)
            // will fail identically on every retry and only multiply BYOK
            // cost. Rate limits and 5xx/transport failures remain retryable.
            if err.contains("returned HTTP 4") && !err.contains("returned HTTP 429") {
                finish_run(state, run_id, "failed", None, Some(&clip(&err, 500)));
                return Ok(CloudOutcome::Terminal(err));
            }
            return Err(err);
        }
    };
    let reply = clip(answer.text.trim(), MAX_REPLY_CHARS);
    let completion_error = reply
        .is_empty()
        .then_some("provider returned an empty completion");
    record_usage(state, &ctx, run_id, &model, Some(&answer), completion_error);
    if reply.is_empty() {
        finish_run(
            state,
            run_id,
            "failed",
            None,
            Some("provider returned an empty completion"),
        );
        return Ok(CloudOutcome::Terminal(
            "provider returned an empty completion".to_string(),
        ));
    }
    let metadata = json!({
        "source": "cloud_runner",
        "provider_id": ctx.provider.id,
        "provider": ctx.provider.provider,
        "model": model,
    });
    // Store the reply/dead-letter and finalize the run in one transaction.
    // A crash therefore cannot leave a committed reply behind a still-queued
    // run, and a concurrent cancellation atomically suppresses the reply.
    let write = state.db.try_with(|c| {
        let tx = c.transaction()?;
        let current: String = tx.query_row(
            "SELECT status FROM agent_runs WHERE id = ?1",
            [run_id],
            |r| r.get(0),
        )?;
        if current != "queued" {
            return Ok::<_, ApiError>(None);
        }
        let sender = sender_ref(&ctx.agent);
        let outcome = deliver_generated_reply_tx(
            &tx,
            &sender,
            Some(run_id),
            ctx.target_type,
            ctx.target_id,
            &reply,
            Some(ctx.message_id),
            &metadata,
        )?;
        let (status, error) = match &outcome {
            GeneratedReplyWrite::Delivered(_) => ("succeeded", None),
            GeneratedReplyWrite::DeadLettered { failure_reason, .. } => {
                ("failed", Some(failure_reason.as_str()))
            }
        };
        let changed = tx.execute(
            "UPDATE agent_runs SET status = ?1, result = ?2, last_error = ?3,
                attempts = attempts + 1, next_attempt_at = NULL, updated_at = ?4
             WHERE id = ?5 AND status = 'queued'",
            params![status, clip(&reply, 1000), error, now_iso(), run_id],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        tx.commit()?;
        Ok(Some(outcome))
    });
    match write {
        Ok(Some(GeneratedReplyWrite::Delivered(inserted))) => {
            publish_inserted(state, &inserted);
            Ok(CloudOutcome::Replied)
        }
        Ok(Some(GeneratedReplyWrite::DeadLettered {
            failure_code,
            dead_letter,
            ..
        })) => {
            publish_dead_letter(state, ctx.agent.workspace_id, dead_letter);
            Ok(CloudOutcome::Terminal(failure_code))
        }
        Ok(None) => Ok(CloudOutcome::Skipped("run_canceled")),
        Err(e) => {
            finish_run(
                state,
                run_id,
                "failed",
                Some(&reply),
                Some(&clip(&e.message, 500)),
            );
            Ok(CloudOutcome::Terminal("reply delivery failed".to_string()))
        }
    }
}

/// Small admin-initiated connectivity check. It intentionally uses a minimal
/// prompt and reports only metadata — never key material or completion text.
pub(crate) async fn test_provider_connection(
    state: &AppState,
    provider: &ProviderRecord,
) -> Result<Value, String> {
    validate_provider_base_url(
        &provider.provider,
        provider.base_url.as_deref(),
        state.allow_private_webhooks,
    )
    .map_err(|e| e.message)?;
    let api_key = state
        .provider_key
        .decrypt(&provider.encrypted_api_key)
        .map_err(|_| "stored provider key could not be decrypted".to_string())?;
    let turns = vec![MessageTurn {
        role: "user",
        content: "Reply with exactly: ok".to_string(),
    }];
    let answer = call_provider(
        state,
        provider,
        &api_key,
        &provider.default_model,
        "You are a connectivity probe. Answer as briefly as possible.",
        &turns,
        16,
    )
    .await?;
    Ok(json!({
        "provider": provider.provider,
        "model": provider.default_model,
        "input_tokens": answer.input_tokens,
        "output_tokens": answer.output_tokens,
    }))
}
