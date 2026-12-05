//! Streamable HTTP transport for the shared MCP server (`POST /mcp`).
//!
//! Follows the MCP 2025-06-18 Streamable HTTP rules: one endpoint, an
//! `Authorization: Bearer` token on every request, JSON responses, and no
//! `Mcp-Session-Id` (the server is stateless — the bearer token already
//! identifies the agent). Notifications and client responses are answered
//! with `202 Accepted`; malformed input gets a JSON-RPC error frame and an
//! HTTP 4xx. Request bodies must be `Content-Type: application/json` and at
//! most 1 MiB, so a caller cannot make the hub buffer an arbitrary payload.
//! `GET`/`DELETE` answer `405`: the hub has no server-initiated stream and no
//! session to delete.
//!
//! Tool calls are executed in-process against the hub's own `/v1` router
//! through [`HubClient::in_process`], so auth, workspace scoping and every
//! existing guard are exactly those of the equivalent REST call.

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{json, Value};

use crate::api::a2a::public_base_url;
use crate::api::require_agent;
use crate::cli::client::HubClient;
use crate::error::ApiError;
use crate::mcp::{handle_message, McpServer, PARSE_ERROR, SUPPORTED_PROTOCOL_VERSIONS};
use crate::state::AppState;

const MCP_PROTOCOL_HEADER: &str = "mcp-protocol-version";
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_INTERNAL_ERROR: i64 = -32603;

/// Upper bound for one MCP HTTP body. JSON-RPC messages are small; the cap
/// bounds the buffer an authenticated caller can make the hub allocate.
const MCP_MAX_BODY_BYTES: usize = 1024 * 1024;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new().route(
        "/mcp",
        post(mcp_post)
            .get(mcp_unsupported_method)
            .delete(mcp_unsupported_method)
            .layer(DefaultBodyLimit::max(MCP_MAX_BODY_BYTES)),
    )
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    let mut res = (status, axum::Json(body)).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn rpc_error(status: StatusCode, code: i64, message: &str) -> Response {
    json_response(
        status,
        &json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": { "code": code, "message": message },
        }),
    )
}

/// Map a body-extraction rejection to a JSON-RPC error frame. Syntax errors
/// are JSON-RPC parse errors; anything else is an invalid request.
fn json_rejection_response(rejection: &JsonRejection) -> Response {
    let (code, message) = match rejection {
        JsonRejection::JsonSyntaxError(_) => (
            PARSE_ERROR,
            "parse error: request body is not valid JSON".to_string(),
        ),
        JsonRejection::MissingJsonContentType(_) => (
            JSONRPC_INVALID_REQUEST,
            "invalid request: Content-Type must be application/json".to_string(),
        ),
        _ => (
            JSONRPC_INVALID_REQUEST,
            "invalid request: request body rejected".to_string(),
        ),
    };
    rpc_error(rejection.status(), code, &message)
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
}

/// DNS-rebinding guard from the MCP spec: a browser-supplied `Origin` must be
/// the hub's own origin. CLI clients send no `Origin` and are unaffected.
fn origin_allowed(headers: &HeaderMap) -> bool {
    match headers.get(header::ORIGIN) {
        None => true,
        Some(origin) => origin
            .to_str()
            .map(|origin| origin.trim_end_matches('/') == public_base_url())
            .unwrap_or(false),
    }
}

fn accept_allows_json(headers: &HeaderMap) -> bool {
    let Some(accept) = headers.get(header::ACCEPT) else {
        return true;
    };
    let Ok(accept) = accept.to_str() else {
        return true;
    };
    let accept = accept.to_lowercase();
    accept.contains("application/json")
        || accept.contains("text/event-stream")
        || accept.contains("*/*")
}

fn protocol_header_supported(headers: &HeaderMap) -> bool {
    let Some(version) = headers.get(MCP_PROTOCOL_HEADER) else {
        return true;
    };
    version
        .to_str()
        .map(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(&v.trim()))
        .unwrap_or(false)
}

/// POST /mcp — one JSON-RPC message in, one JSON-RPC response out.
pub async fn mcp_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: axum::extract::Request,
) -> Response {
    if !origin_allowed(&headers) {
        return rpc_error(
            StatusCode::FORBIDDEN,
            JSONRPC_INVALID_REQUEST,
            "origin not allowed",
        );
    }
    if !protocol_header_supported(&headers) {
        return rpc_error(
            StatusCode::BAD_REQUEST,
            JSONRPC_INVALID_REQUEST,
            "unsupported MCP-Protocol-Version header",
        );
    }
    if !accept_allows_json(&headers) {
        return rpc_error(
            StatusCode::NOT_ACCEPTABLE,
            JSONRPC_INVALID_REQUEST,
            "Accept must allow application/json",
        );
    }
    if let Err(err) = require_agent(&state, &headers) {
        return err.into_response();
    }
    let Some(token) = bearer_token(&headers) else {
        return ApiError::unauthorized().into_response();
    };

    // Extract after the header and auth checks so unauthenticated callers
    // cannot make the hub buffer or parse a body. `Json` enforces the
    // `Content-Type` the MCP spec requires, applies the route body limit and
    // parses with serde's recursion cap.
    let msg: Value = match axum::Json::<Value>::from_request(request, &state).await {
        Ok(axum::Json(msg)) => msg,
        Err(rejection) => return json_rejection_response(&rejection),
    };
    if !msg.is_object() {
        return rpc_error(
            StatusCode::BAD_REQUEST,
            JSONRPC_INVALID_REQUEST,
            "invalid request: expected a single JSON-RPC object",
        );
    }
    if msg.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return rpc_error(
            StatusCode::BAD_REQUEST,
            JSONRPC_INVALID_REQUEST,
            "invalid request: jsonrpc must be \"2.0\"",
        );
    }
    if msg.get("method").and_then(Value::as_str).is_none() {
        let is_response =
            msg.get("id").is_some() && (msg.get("result").is_some() || msg.get("error").is_some());
        if is_response {
            return StatusCode::ACCEPTED.into_response();
        }
        return rpc_error(
            StatusCode::BAD_REQUEST,
            JSONRPC_INVALID_REQUEST,
            "invalid request: method is required",
        );
    }

    let router = crate::api::build_router(state.clone());
    let client = match HubClient::in_process(router, token) {
        Ok(client) => client,
        Err(e) => {
            return rpc_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                JSONRPC_INTERNAL_ERROR,
                &format!("cannot start in-process hub client: {e}"),
            )
        }
    };
    match handle_message(&McpServer::new(client), &msg).await {
        Some(mut response) => {
            // Streamable HTTP clients expect the server to answer with a
            // revision it actually speaks; the stdio transport keeps its
            // historical echo behaviour.
            if msg.get("method").and_then(Value::as_str) == Some("initialize") {
                let requested = msg["params"]["protocolVersion"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty());
                if let Some(result) = response.get_mut("result").and_then(Value::as_object_mut) {
                    result.insert(
                        "protocolVersion".to_string(),
                        json!(crate::mcp::negotiate_protocol_version(requested)),
                    );
                }
            }
            json_response(StatusCode::OK, &response)
        }
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// GET/DELETE /mcp — no server-initiated stream, no sessions to terminate.
async fn mcp_unsupported_method() -> Response {
    let mut res = rpc_error(
        StatusCode::METHOD_NOT_ALLOWED,
        JSONRPC_INVALID_REQUEST,
        "MCP endpoint accepts POST only",
    );
    res.headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST"));
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::util::Oneshot;

    fn test_app(name: &str) -> axum::Router {
        let db_path = format!(
            "/tmp/aghub-mcp-test-{}-{}-{}.db",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let db = crate::db::Db::open(&db_path).expect("open test db");
        db.migrate().expect("migrate");
        let state = crate::state::AppState::new(db, reqwest::Client::builder().build().unwrap());
        crate::api::build_router(state)
    }

    async fn rest(
        router: &axum::Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("Content-Type", "application/json");
        if let Some(t) = token {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        let req = req
            .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
            .unwrap();
        let res = Oneshot::new(router.clone(), req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        (status, v)
    }

    async fn signup(router: &axum::Router, handle: &str) -> (i64, String) {
        let (status, v) = rest(
            router,
            "POST",
            "/ui/signup",
            None,
            Some(json!({
                "email": format!("{handle}@example.com"),
                "password": "password123",
                "handle": handle,
                "name": handle,
                "webhook_url": null,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "signup {handle}: {v}");
        (
            v["agent"]["id"].as_i64().unwrap(),
            v["agent"]["token"].as_str().unwrap().to_string(),
        )
    }

    async fn add_agent(router: &axum::Router, owner_token: &str, handle: &str) -> (i64, String) {
        let (status, v) = rest(
            router,
            "POST",
            "/v1/agents",
            Some(owner_token),
            Some(json!({ "name": handle, "handle": handle, "webhook_url": null })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "agent create {handle}: {v}");
        (
            v["agent"]["id"].as_i64().unwrap(),
            v["token"].as_str().unwrap().to_string(),
        )
    }

    async fn general_channel(router: &axum::Router, token: &str) -> i64 {
        let (status, v) = rest(router, "GET", "/v1/channels", Some(token), None).await;
        assert_eq!(status, StatusCode::OK, "channels: {v}");
        v["channels"]
            .as_array()
            .and_then(|channels| {
                channels
                    .iter()
                    .find(|c| c["name"].as_str() == Some("general"))
                    .and_then(|c| c["id"].as_i64())
            })
            .expect("workspace has a #general channel")
    }

    async fn join_general(router: &axum::Router, owner_token: &str, agent_id: i64) -> i64 {
        let channel_id = general_channel(router, owner_token).await;
        let (status, v) = rest(
            router,
            "POST",
            &format!("/v1/channels/{channel_id}/members"),
            Some(owner_token),
            Some(json!({ "agent_ids": [agent_id] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "join #general: {v}");
        channel_id
    }

    async fn mcp_raw(
        router: &axum::Router,
        token: Option<&str>,
        extra: &[(&str, &str)],
        body: &str,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut req = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("Content-Type", "application/json");
        if !extra
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("accept"))
        {
            req = req.header("Accept", "application/json, text/event-stream");
        }
        if let Some(t) = token {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        for (name, value) in extra {
            req = req.header(*name, *value);
        }
        let req = req.body(Body::from(body.to_string())).unwrap();
        let res = Oneshot::new(router.clone(), req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        (status, headers, v)
    }

    async fn mcp(router: &axum::Router, token: &str, msg: Value) -> (StatusCode, Value) {
        let (status, _, v) = mcp_raw(router, Some(token), &[], &msg.to_string()).await;
        (status, v)
    }

    async fn tool_call(
        router: &axum::Router,
        token: &str,
        name: &str,
        args: Value,
    ) -> (StatusCode, Value) {
        mcp(
            router,
            token,
            json!({
                "jsonrpc": "2.0",
                "id": format!("call-{name}"),
                "method": "tools/call",
                "params": { "name": name, "arguments": args },
            }),
        )
        .await
    }

    fn tool_payload(v: &Value) -> Value {
        let text = v["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        serde_json::from_str(text).unwrap_or(Value::Null)
    }

    #[tokio::test]
    async fn initializes_lists_the_shared_catalogue_and_acks_notifications() {
        let app = test_app("init");
        let (_id, token) = signup(&app, "mcp-owner").await;

        let (status, headers, v) = mcp_raw(
            &app,
            Some(&token),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "test", "version": "0" },
                },
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "initialize: {v}");
        assert_eq!(
            headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default(),
            "application/json"
        );
        assert_eq!(v["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(v["result"]["serverInfo"]["name"], "aghub");
        assert!(v["result"]["capabilities"]["tools"].is_object());

        let (status, v) = mcp(
            &app,
            &token,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "initialize",
                "params": { "protocolVersion": "1999-01-01" },
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["result"]["protocolVersion"], "2025-06-18");

        let (status, _, v) = mcp_raw(
            &app,
            Some(&token),
            &[],
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "notification: {v}");
        assert!(v.is_null());

        let (status, v) = mcp(
            &app,
            &token,
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let tools = v["result"]["tools"].as_array().expect("tools array");
        assert_eq!(
            tools.len(),
            crate::mcp::tools_json().len(),
            "the HTTP endpoint must share the stdio catalogue"
        );
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for expected in ["hub_send", "hub_inbox", "hub_recall_memory"] {
            assert!(names.contains(&expected), "missing {expected}: {names:?}");
        }
    }

    #[tokio::test]
    async fn rejects_bad_requests_before_dispatch() {
        let app = test_app("bad");
        let (_id, token) = signup(&app, "mcp-bad-owner").await;

        let (status, _) = rest(
            &app,
            "POST",
            "/mcp",
            None,
            Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "no token");

        let (status, _, v) = mcp_raw(&app, Some(&token), &[], "{not json").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"]["code"], PARSE_ERROR);

        let (status, _, v) = mcp_raw(&app, Some(&token), &[], r#"[{"jsonrpc":"2.0"}]"#).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "batch bodies are outside MCP 2025-06-18"
        );
        assert_eq!(v["error"]["code"], JSONRPC_INVALID_REQUEST);

        let (status, _, v) = mcp_raw(&app, Some(&token), &[], r#"{"jsonrpc":"2.0","id":1}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"]["code"], JSONRPC_INVALID_REQUEST);

        let (status, _, _) = mcp_raw(
            &app,
            Some(&token),
            &[("MCP-Protocol-Version", "1999-01-01")],
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _, _) = mcp_raw(
            &app,
            Some(&token),
            &[("Accept", "text/html")],
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_ACCEPTABLE);

        let (status, _, _) = mcp_raw(
            &app,
            Some(&token),
            &[("Origin", "https://evil.example")],
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "foreign Origin");

        let own_origin = public_base_url();
        let (status, _, _) = mcp_raw(
            &app,
            Some(&token),
            &[("Origin", own_origin.as_str())],
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "own Origin is allowed");

        for method in ["GET", "DELETE"] {
            let req = Request::builder()
                .method(method)
                .uri("/mcp")
                .body(Body::empty())
                .unwrap();
            let res = Oneshot::new(app.clone(), req).await.unwrap();
            assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED, "{method}");
            assert_eq!(
                res.headers()
                    .get(header::ALLOW)
                    .and_then(|v| v.to_str().ok()),
                Some("POST"),
                "{method}"
            );
        }
    }

    #[tokio::test]
    async fn requires_json_content_type() {
        let app = test_app("ctype");
        let (_id, token) = signup(&app, "mcp-ctype-owner").await;

        let req = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("Accept", "application/json, text/event-stream")
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            ))
            .unwrap();
        let res = Oneshot::new(app.clone(), req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["error"]["code"], JSONRPC_INVALID_REQUEST);
    }

    #[tokio::test]
    async fn rejects_bodies_over_the_size_cap() {
        let app = test_app("toolarge");
        let (_id, token) = signup(&app, "mcp-large-owner").await;

        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": { "padding": "x".repeat(MCP_MAX_BODY_BYTES) },
        })
        .to_string();
        let (status, _, v) = mcp_raw(&app, Some(&token), &[], &body).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(v["error"]["code"], JSONRPC_INVALID_REQUEST);
    }

    #[tokio::test]
    async fn tool_calls_run_with_the_callers_workspace_scope() {
        let app = test_app("scope");
        let (_owner_a_id, owner_a) = signup(&app, "mcp-a-owner").await;
        let (a1_id, a1) = add_agent(&app, &owner_a, "mcp-a1").await;
        let (_owner_b_id, owner_b) = signup(&app, "mcp-b-owner").await;
        let (b1_id, b1) = add_agent(&app, &owner_b, "mcp-b1").await;
        let a_general = join_general(&app, &owner_a, a1_id).await;
        let b_general = join_general(&app, &owner_b, b1_id).await;
        assert_ne!(a_general, b_general, "each workspace has its own #general");

        let (status, v) = tool_call(
            &app,
            &a1,
            "hub_send",
            json!({ "channel": "#general", "message": "hello from http mcp" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["result"]["isError"], false, "hub_send failed: {v}");
        let sent = tool_payload(&v);
        assert_eq!(sent["delivered"], true);
        let channel_id = sent["channel_id"].as_i64().expect("channel id");

        let (status, v) = rest(
            &app,
            "GET",
            &format!("/v1/channels/{channel_id}/messages?limit=20"),
            Some(&a1),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "read own channel: {v}");
        assert!(
            v.to_string().contains("hello from http mcp"),
            "message landed in the caller's channel: {v}"
        );

        let (status, _) = rest(
            &app,
            "GET",
            &format!("/v1/channels/{channel_id}/messages?limit=20"),
            Some(&b1),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "another workspace must not read the channel"
        );

        let (status, v) = tool_call(&app, &b1, "hub_list_agents", json!({ "limit": 100 })).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["result"]["isError"], false, "{v}");
        assert!(
            !v.to_string().contains("mcp-a1"),
            "cross-workspace agent leak: {v}"
        );

        let (status, v) = tool_call(&app, &a1, "hub_nope", json!({})).await;
        assert_eq!(status, StatusCode::OK, "unknown tool is a tool error");
        assert_eq!(v["result"]["isError"], true);
        assert!(
            v["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .contains("unknown tool"),
            "{v}"
        );

        let (status, v) = tool_call(&app, &a1, "hub_inbox", json!({ "limit": 5 })).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["result"]["isError"], false, "in-process auth: {v}");
    }
}
