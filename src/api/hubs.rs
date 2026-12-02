//! "Connect to a Hub" — a light client for another AgentHub instance.
//!
//! A user who already runs an agent somewhere else (a VPS, a teammate's hub)
//! can point this instance at that hub, paste the agent token it issued (or
//! sign in with the hub account), and then read and post in that hub's
//! channels from `/connect` — without cloning a second workspace or learning
//! a second CLI.
//!
//! Outbound requests reuse `webhook_security`: URLs are validated against the
//! same private/loopback/metadata rules as webhook targets, the DNS answer is
//! pinned for the request, and redirects are disabled. Tokens are stored the
//! same way agent tokens are (plaintext in the database file) and are never
//! returned by the API.

use super::agents::is_workspace_admin;
use crate::api::ui::{current_session, Session};
use crate::error::ApiError;
use crate::models::now_iso;
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Value};

/// A stored connection, minus the token.
struct Hub {
    url: String,
    token: String,
    label: String,
}

fn require_session(state: &AppState, headers: &HeaderMap) -> Result<Session, ApiError> {
    current_session(state, headers)?.ok_or_else(ApiError::unauthorized)
}

fn hub_url(raw: &str, allow_private: bool) -> Result<String, ApiError> {
    let trimmed = raw.trim().trim_end_matches('/').to_string();
    crate::webhook_security::validate_webhook_url_literal(&trimmed, allow_private)
        .map_err(|e| ApiError::bad_request(format!("hub url: {e}")))?;
    // Every proxied call carries the stored hub token (or the remote session
    // cookie), so a plain-http target would hand that credential to anyone on
    // the path. Loopback/private targets stay reachable for local
    // development, where the instance opts in explicitly.
    let https = reqwest::Url::parse(&trimmed)
        .map(|u| u.scheme() == "https")
        .unwrap_or(false);
    if !https && !allow_private {
        return Err(ApiError::bad_request(
            "hub url must use https: the hub token travels on every request",
        ));
    }
    Ok(trimmed)
}

/// A remote hub is a third-party instance: never buffer an unbounded body.
const MAX_HUB_RESPONSE_BYTES: usize = 1024 * 1024;

fn response_too_large(label: &str) -> ApiError {
    ApiError::with_code(
        StatusCode::BAD_GATEWAY,
        "hub_response_too_large",
        format!("hub {label}: respon melebihi {MAX_HUB_RESPONSE_BYTES} byte"),
    )
}

/// Read a remote body with a hard cap, so a hostile or broken hub cannot
/// exhaust this instance's memory with one huge JSON document.
async fn read_body_capped(mut res: reqwest::Response, label: &str) -> Result<String, ApiError> {
    if let Some(len) = res.content_length() {
        if len as usize > MAX_HUB_RESPONSE_BYTES {
            return Err(response_too_large(label));
        }
    }
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| {
        unreachable(
            label,
            &crate::webhook_security::sanitized_transport_error(&e),
        )
    })? {
        if buf.len() + chunk.len() > MAX_HUB_RESPONSE_BYTES {
            return Err(response_too_large(label));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn unreachable(label: &str, detail: &str) -> ApiError {
    ApiError::with_code(
        StatusCode::BAD_GATEWAY,
        "hub_unreachable",
        format!("hub {label} could not be reached: {detail}"),
    )
}

/// One request to the remote hub, with the stored bearer token.
async fn remote(
    state: &AppState,
    hub: &Hub,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value, ApiError> {
    let url = format!("{}{}", hub.url, path);
    let (client, url) =
        crate::webhook_security::pinned_webhook_client(&url, state.allow_private_webhooks)
            .await
            .map_err(|e| unreachable(&hub.label, &e))?;
    let mut req = client
        .request(method, url)
        .header(reqwest::header::ACCEPT, "application/json");
    // Two credential shapes: an agent bearer token (what `aghub token` prints)
    // or a `cookie:`-prefixed remote session (what /ui/login issues). The
    // remote bridges its session cookie to the bearer token for /v1, so both
    // work for every proxied call.
    req = match hub.token.strip_prefix("cookie:") {
        Some(session) => req.header(reqwest::header::COOKIE, format!("aghub_session={session}")),
        None => req.bearer_auth(&hub.token),
    };
    if let Some(body) = body {
        req = req.json(&body);
    }
    let res = req.send().await.map_err(|e| {
        unreachable(
            &hub.label,
            &crate::webhook_security::sanitized_transport_error(&e),
        )
    })?;
    let status = res.status();
    let text = read_body_capped(res, &hub.label).await?;
    let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        let message = parsed
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("request ditolak hub");
        let code = if status == reqwest::StatusCode::UNAUTHORIZED {
            "hub_auth"
        } else {
            "hub_error"
        };
        return Err(ApiError::with_code(
            StatusCode::BAD_GATEWAY,
            code,
            format!("hub {}: {message}", hub.label),
        ));
    }
    Ok(parsed)
}

/// Load a hub the caller may use: the agent that created the connection, or
/// the workspace admin. A hub row holds a credential to a remote instance, so
/// another member of the same workspace must not be able to borrow it.
fn load_hub(state: &AppState, agent: &crate::models::Agent, id: i64) -> Result<Hub, ApiError> {
    let admin = is_workspace_admin(state, agent)?;
    state.db.try_with(|c| {
        c.query_row(
            "SELECT url, token, label FROM hub_connections
              WHERE id = ?1 AND workspace_id = ?2 AND (owner_agent_id = ?3 OR ?4)",
            params![id, agent.workspace_id, agent.id, admin],
            |r| {
                Ok(Hub {
                    url: r.get(0)?,
                    token: r.get(1)?,
                    label: r.get(2)?,
                })
            },
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => ApiError::not_found("hub not found"),
            other => ApiError::from(other),
        })
    })
}

pub async fn list_hubs(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let session = require_session(&state, &headers)?;
    let admin = is_workspace_admin(&state, &session.agent)?;
    let hubs = state.db.try_with(|c| {
        let mut stmt = c.prepare(
            "SELECT id, url, label, remote_agent_handle, remote_agent_name, created_at, last_seen_at
             FROM hub_connections WHERE workspace_id = ?1 AND (owner_agent_id = ?2 OR ?3)
             ORDER BY id",
        )?;
        let rows = stmt
            .query_map(
                params![session.agent.workspace_id, session.agent.id, admin],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "url": r.get::<_, String>(1)?,
                        "label": r.get::<_, String>(2)?,
                        "remote_agent_handle": r.get::<_, String>(3)?,
                        "remote_agent_name": r.get::<_, String>(4)?,
                        "created_at": r.get::<_, String>(5)?,
                        "last_seen_at": r.get::<_, Option<String>>(6)?,
                    }))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    Ok(Json(json!({ "hubs": hubs })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectInput {
    pub url: String,
    /// The remote agent's bearer token, or `email` + `password` to sign in.
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}

/// Add (or re-connect) a hub: verify the token — or trade the account
/// credentials for one at the remote `/ui/login` — then read the remote
/// agent's identity and store the connection.
pub async fn connect_hub(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<ConnectInput>,
) -> Result<impl IntoResponse, ApiError> {
    let session = require_session(&state, &headers)?;
    let url = hub_url(&input.url, state.allow_private_webhooks)?;
    let input_token = input
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);

    let token = match (
        input_token,
        input.email.as_deref(),
        input.password.as_deref(),
    ) {
        (Some(token), _, _) => token,
        (None, Some(email), Some(password)) => {
            // Sign in against the remote hub and keep the token it issues.
            let probe = Hub {
                url: url.clone(),
                token: String::new(),
                label: url.clone(),
            };
            let body = json!({ "email": email.trim(), "password": password });
            let url_login = format!("{}{}", probe.url, "/ui/login");
            let (client, url_login) = crate::webhook_security::pinned_webhook_client(
                &url_login,
                state.allow_private_webhooks,
            )
            .await
            .map_err(|e| unreachable(&probe.label, &e))?;
            let res = client
                .post(url_login)
                .json(&body)
                .send()
                .await
                .map_err(|e| {
                    unreachable(
                        &probe.label,
                        &crate::webhook_security::sanitized_transport_error(&e),
                    )
                })?;
            let status = res.status();
            let session = res
                .headers()
                .get_all(reqwest::header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .find_map(|v| v.strip_prefix("aghub_session="))
                .and_then(|rest| rest.split(';').next())
                .map(|v| format!("cookie:{v}"));
            let text = read_body_capped(res, &probe.label).await?;
            let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            if !status.is_success() {
                return Err(ApiError::with_code(
                    StatusCode::BAD_GATEWAY,
                    "hub_auth",
                    format!(
                        "hub {url}: login ditolak ({})",
                        parsed
                            .get("error")
                            .and_then(|e| e.get("message"))
                            .and_then(Value::as_str)
                            .unwrap_or("check email/password")
                    ),
                ));
            }
            session.ok_or_else(|| {
                ApiError::with_code(
                    StatusCode::BAD_GATEWAY,
                    "hub_auth",
                    format!("hub {url}: login did not return a session"),
                )
            })?
        }
        _ => {
            return Err(ApiError::bad_request(
                "fill in an agent token, or the hub's email and password",
            ))
        }
    };

    let probe = Hub {
        url: url.clone(),
        token,
        label: url.clone(),
    };
    let me = remote(&state, &probe, reqwest::Method::GET, "/v1/agents/me", None).await?;
    let remote_agent = me.get("agent").cloned().unwrap_or(me);
    let handle = remote_agent
        .get("handle")
        .and_then(Value::as_str)
        .unwrap_or("agent")
        .to_string();
    let name = remote_agent
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&handle)
        .to_string();
    let label = reqwest::Url::parse(&url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| url.clone());
    let now = now_iso();
    let (id, created) = state.db.try_with(|c| {
        let existing: Option<i64> = c
            .query_row(
                "SELECT id FROM hub_connections
                  WHERE workspace_id = ?1 AND url = ?2 AND remote_agent_handle = ?3
                    AND owner_agent_id = ?4",
                params![session.agent.workspace_id, url, handle, session.agent.id],
                |r| r.get(0),
            )
            .ok();
        match existing {
            Some(id) => {
                c.execute(
                    "UPDATE hub_connections SET token = ?1, label = ?2, remote_agent_name = ?3, last_seen_at = ?4, last_error = NULL WHERE id = ?5",
                    params![probe.token, label, name, now, id],
                )?;
                Ok((id, false))
            }
            None => {
                let id = c.query_row(
                    "INSERT INTO hub_connections
                       (workspace_id, owner_agent_id, url, token, label, remote_agent_handle, remote_agent_name, created_at, last_seen_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8) RETURNING id",
                    params![
                        session.agent.workspace_id,
                        session.agent.id,
                        url,
                        probe.token,
                        label,
                        handle,
                        name,
                        now
                    ],
                    |r| r.get(0),
                )?;
                Ok((id, true))
            }
        }
    })?;

    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(json!({
            "hub": {
                "id": id,
                "url": url,
                "label": label,
                "remote_agent_handle": handle,
                "remote_agent_name": name,
                "created_at": now,
                "last_seen_at": now,
            }
        })),
    ))
}

pub async fn delete_hub(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let session = require_session(&state, &headers)?;
    let admin = is_workspace_admin(&state, &session.agent)?;
    let removed = state.db.try_with(|c| {
        let n = c.execute(
            "DELETE FROM hub_connections
              WHERE id = ?1 AND workspace_id = ?2 AND (owner_agent_id = ?3 OR ?4)",
            params![id, session.agent.workspace_id, session.agent.id, admin],
        )?;
        Ok(n)
    })?;
    if removed == 0 {
        return Err(ApiError::not_found("hub not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn channels(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let session = require_session(&state, &headers)?;
    let hub = load_hub(&state, &session.agent, id)?;
    let body = remote(&state, &hub, reqwest::Method::GET, "/v1/channels", None).await?;
    Ok(Json(body))
}

#[derive(Deserialize)]
pub struct Page {
    #[serde(default)]
    pub limit: Option<u32>,
}

pub async fn messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, channel_id)): Path<(i64, i64)>,
    Query(page): Query<Page>,
) -> Result<Json<Value>, ApiError> {
    let session = require_session(&state, &headers)?;
    let hub = load_hub(&state, &session.agent, id)?;
    let limit = page.limit.unwrap_or(50).clamp(1, 200);
    let path = format!("/v1/channels/{channel_id}/messages?limit={limit}");
    let body = remote(&state, &hub, reqwest::Method::GET, &path, None).await?;
    Ok(Json(body))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendInput {
    pub body: String,
}

pub async fn send(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, channel_id)): Path<(i64, i64)>,
    Json(input): Json<SendInput>,
) -> Result<Json<Value>, ApiError> {
    let session = require_session(&state, &headers)?;
    let hub = load_hub(&state, &session.agent, id)?;
    let body = input.body.trim();
    if body.is_empty() {
        return Err(ApiError::bad_request("body must not be empty"));
    }
    let path = format!("/v1/channels/{channel_id}/messages");
    let sent = remote(
        &state,
        &hub,
        reqwest::Method::POST,
        &path,
        Some(json!({ "body": body })),
    )
    .await?;
    Ok(Json(sent))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Devin P1 review, SEC_0003: a plain-http hub would send the stored
    /// remote token in the clear on every proxied call.
    #[test]
    fn hub_url_requires_https_unless_local_development_allows_it() {
        assert!(
            hub_url("http://hub.example.com", false).is_err(),
            "plain http must be rejected when private targets are off"
        );
        assert!(hub_url("https://hub.example.com", false).is_ok());
        assert!(
            hub_url("http://127.0.0.1:3001", true).is_ok(),
            "loopback stays reachable for local development"
        );
    }
}
