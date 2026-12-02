use axum::body::Body;
use axum::extract::Form;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tower::util::Oneshot;

async fn spawn_mock_oauth_server() -> (
    String,
    Arc<Mutex<Vec<Value>>>,
    Arc<Mutex<bool>>,
    Arc<Mutex<bool>>,
) {
    let emails_sent: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let google_verified = Arc::new(Mutex::new(true));
    let gh_verified = Arc::new(Mutex::new(true));

    let es = emails_sent.clone();
    let gv = google_verified.clone();
    let ghv = gh_verified.clone();

    let app = Router::new()
        .route(
            "/google/token",
            post(|Form(params): Form<HashMap<String, String>>| async move {
                assert!(params.get("code_verifier").is_some_and(|v| !v.is_empty()));
                Json(json!({ "access_token": "mock_google_tok" }))
            }),
        )
        .route(
            "/google/userinfo",
            get(move || {
                let gv = gv.clone();
                async move {
                    let verified = *gv.lock().unwrap();
                    Json(json!({
                        "sub": "google-sub-12345",
                        "email": "alice.oauth@example.com",
                        "email_verified": verified,
                        "name": "Alice OAuth"
                    }))
                }
            }),
        )
        .route(
            "/github/token",
            post(|Form(params): Form<HashMap<String, String>>| async move {
                assert!(params.get("code_verifier").is_some_and(|v| !v.is_empty()));
                Json(json!({ "access_token": "mock_gh_tok" }))
            }),
        )
        .route(
            "/github/user",
            get(|| async {
                Json(json!({
                    "id": 987654,
                    "login": "octo-builder",
                    "name": "Octo Builder"
                }))
            }),
        )
        .route(
            "/github/emails",
            get(move || {
                let ghv = ghv.clone();
                async move {
                    let verified = *ghv.lock().unwrap();
                    Json(json!([
                        { "email": "unverified@example.com", "primary": false, "verified": false },
                        { "email": "octo@example.com", "primary": true, "verified": verified }
                    ]))
                }
            }),
        )
        .route(
            "/resend/emails",
            post(move |Json(payload): Json<Value>| {
                let es = es.clone();
                async move {
                    es.lock().unwrap().push(payload);
                    Json(json!({ "id": "email_123" }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (
        format!("http://{addr}"),
        emails_sent,
        google_verified,
        gh_verified,
    )
}

fn setup_router(mock_base: Option<&str>, name: &str) -> (Router, aghub::state::AppState) {
    let db_path = format!("/tmp/aghub-oauth-test-{name}-{}.db", std::process::id());
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{db_path}{suffix}"));
    }
    let db = aghub::db::Db::open(&db_path).unwrap();
    db.migrate().unwrap();
    let mut state = aghub::state::AppState::new(db, reqwest::Client::new());
    state.allow_private_webhooks = true;
    if let Some(base) = mock_base {
        state.auth_providers.public_base_url = Some("https://hub.example.com".into());
        state.auth_providers.google_client_id = Some("g-cid".into());
        state.auth_providers.google_client_secret = Some("g-sec".into());
        state.auth_providers.google_auth_url = format!("{base}/google/auth");
        state.auth_providers.google_token_url = format!("{base}/google/token");
        state.auth_providers.google_userinfo_url = format!("{base}/google/userinfo");
        state.auth_providers.github_client_id = Some("gh-cid".into());
        state.auth_providers.github_client_secret = Some("gh-sec".into());
        state.auth_providers.github_auth_url = format!("{base}/github/auth");
        state.auth_providers.github_token_url = format!("{base}/github/token");
        state.auth_providers.github_user_url = format!("{base}/github/user");
        state.auth_providers.github_emails_url = format!("{base}/github/emails");
        state.auth_providers.resend_api_key = Some("re_test_key".into());
        state.auth_providers.resend_api_url = format!("{base}/resend/emails");
        state.auth_providers.mail_from = Some("AgentHub <noreply@example.com>".into());
    }
    (aghub::api::build_router(state.clone()), state)
}

async fn send(
    router: &Router,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    send_with_bearer(router, method, uri, cookie, None, body).await
}

async fn send_with_bearer(
    router: &Router,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    if let Some(b) = bearer {
        req = req.header(header::AUTHORIZATION, format!("Bearer {b}"));
    }
    let body = match body {
        Some(v) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let res = Oneshot::new(router.clone(), req.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, bytes)
}

fn extract_cookie_pair(headers: &HeaderMap, name: &str) -> Option<String> {
    let prefix = format!("{name}=");
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|raw| {
            let first = raw.split(';').next()?.trim();
            if first.starts_with(&prefix) && !first.ends_with('=') {
                Some(first.to_string())
            } else {
                None
            }
        })
}

fn extract_query_param(location: &str, key: &str) -> Option<String> {
    let u = reqwest::Url::parse(location).ok()?;
    u.query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

#[tokio::test]
async fn providers_endpoint_and_google_oauth_flow() {
    let (mock, _, google_verified, _) = spawn_mock_oauth_server().await;
    let (router, _) = setup_router(Some(&mock), "google");

    // 1. Providers discovery reflects config
    let (st, _, raw) = send(&router, "GET", "/ui/api/auth/providers", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let v: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        v,
        json!({ "google": true, "github": true, "password_reset": true })
    );

    // 2. Unverified email must be rejected cleanly without creating account
    *google_verified.lock().unwrap() = false;
    let (st, hdrs, _) = send(&router, "GET", "/auth/google", None, None).await;
    assert_eq!(st, StatusCode::FOUND);
    let oauth_cookie = extract_cookie_pair(&hdrs, "aghub_oauth_state").unwrap();
    let state_param = extract_query_param(
        hdrs.get(header::LOCATION).unwrap().to_str().unwrap(),
        "state",
    )
    .unwrap();

    let (st, hdrs, _) = send(
        &router,
        "GET",
        &format!("/auth/google/callback?code=c1&state={state_param}"),
        Some(&oauth_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(
        hdrs.get(header::LOCATION).unwrap().to_str().unwrap(),
        "/login?oauth_error=unverified_email"
    );
    assert!(extract_cookie_pair(&hdrs, "aghub_session").is_none());

    // 3. Verified email creates workspace + session + starter @guide
    *google_verified.lock().unwrap() = true;
    let (st, hdrs, _) = send(&router, "GET", "/auth/google", None, None).await;
    assert_eq!(st, StatusCode::FOUND);
    let oauth_cookie = extract_cookie_pair(&hdrs, "aghub_oauth_state").unwrap();
    let state_param = extract_query_param(
        hdrs.get(header::LOCATION).unwrap().to_str().unwrap(),
        "state",
    )
    .unwrap();

    let (st, hdrs, _) = send(
        &router,
        "GET",
        &format!("/auth/google/callback?code=c2&state={state_param}"),
        Some(&oauth_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(
        hdrs.get(header::LOCATION).unwrap().to_str().unwrap(),
        "/app"
    );
    let session = extract_cookie_pair(&hdrs, "aghub_session").expect("session cookie issued");

    let (st, _, raw) = send(&router, "GET", "/ui/api/me", Some(&session), None).await;
    assert_eq!(st, StatusCode::OK);
    let me: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(me["email"], "alice.oauth@example.com");
    assert_eq!(me["is_workspace_admin"], true);
}

#[tokio::test]
async fn github_oauth_verifies_state_and_links_existing_verified_account() {
    let (mock, _, _, gh_verified) = spawn_mock_oauth_server().await;
    let (router, _) = setup_router(Some(&mock), "github");

    // Pre-create human user with same unverified email as GitHub mock
    let (st, signup_hdrs, _) = send(
        &router,
        "POST",
        "/ui/signup",
        None,
        Some(json!({
            "email": "octo@example.com",
            "password": "OldPassword!123",
            "handle": "octo-owner",
            "name": "Octo Owner"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let old_signup_session = extract_cookie_pair(&signup_hdrs, "aghub_session").unwrap();

    // State mismatch CSRF check
    let (st, hdrs, _) = send(&router, "GET", "/auth/github", None, None).await;
    assert_eq!(st, StatusCode::FOUND);
    let oauth_cookie = extract_cookie_pair(&hdrs, "aghub_oauth_state").unwrap();
    let state_param = extract_query_param(
        hdrs.get(header::LOCATION).unwrap().to_str().unwrap(),
        "state",
    )
    .unwrap();
    let (st, hdrs, _) = send(
        &router,
        "GET",
        "/auth/github/callback?code=c1&state=tampered",
        Some(&oauth_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(
        hdrs.get(header::LOCATION).unwrap().to_str().unwrap(),
        "/login?oauth_error=invalid_state"
    );

    // Valid callback links to existing user without creating duplicate workspace,
    // and rotates out unverified password + revokes old unverified signup session.
    *gh_verified.lock().unwrap() = true;
    let (st, hdrs, _) = send(
        &router,
        "GET",
        &format!("/auth/github/callback?code=c1&state={state_param}"),
        Some(&oauth_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(
        hdrs.get(header::LOCATION).unwrap().to_str().unwrap(),
        "/app"
    );
    let session = extract_cookie_pair(&hdrs, "aghub_session").unwrap();
    let (st, _, raw) = send(&router, "GET", "/ui/api/me", Some(&session), None).await;
    assert_eq!(st, StatusCode::OK);
    let me: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(me["email"], "octo@example.com");
    assert_eq!(me["agent"]["handle"], "octo-owner");

    // Prior unverified signup session and unverified password are revoked
    let (st, _, _) = send(
        &router,
        "GET",
        "/ui/api/me",
        Some(&old_signup_session),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = send(
        &router,
        "POST",
        "/ui/login",
        None,
        Some(json!({ "email": "octo@example.com", "password": "OldPassword!123" })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn forgot_and_reset_password_revokes_sessions_and_is_single_use() {
    let (mock, emails_sent, _, _) = spawn_mock_oauth_server().await;
    let (router, _) = setup_router(Some(&mock), "reset");

    let (st, hdrs, _) = send(
        &router,
        "POST",
        "/ui/signup",
        None,
        Some(json!({
            "email": "bob@example.com",
            "password": "OldPassword!123",
            "handle": "bob-reset",
            "name": "Bob Reset"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let old_session = extract_cookie_pair(&hdrs, "aghub_session").unwrap();

    // Unknown email still returns generic 200 and sends zero emails
    let (st, _, _) = send(
        &router,
        "POST",
        "/ui/forgot-password",
        None,
        Some(json!({ "email": "nobody@example.com" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    assert!(emails_sent.lock().unwrap().is_empty());

    // Issue two reset links asynchronously; completing one must invalidate all unused links
    for expected in [1usize, 2usize] {
        let (st, _, _) = send(
            &router,
            "POST",
            "/ui/forgot-password",
            None,
            Some(json!({ "email": "bob@example.com" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        for _ in 0..50 {
            if emails_sent.lock().unwrap().len() >= expected {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
    let sent = emails_sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    let extract_tok = |idx: usize| -> String {
        sent[idx]["text"]
            .as_str()
            .unwrap()
            .split("token=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_string()
    };
    let token1 = extract_tok(0);
    let token2 = extract_tok(1);

    // Reset password atomically using 8-character Unicode password
    let unicode_pw = "密码测试一二三四";
    let (st, _, _) = send(
        &router,
        "POST",
        "/ui/reset-password",
        None,
        Some(json!({ "token": token2, "password": unicode_pw })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Reusing used token OR earlier unused token must both fail
    for tok in [&token2, &token1] {
        let (st, _, _) = send(
            &router,
            "POST",
            "/ui/reset-password",
            None,
            Some(json!({ "token": tok, "password": "ThirdPassword!789" })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    // Old session was revoked
    let (st, _, _) = send(&router, "GET", "/ui/api/me", Some(&old_session), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Old password fails; new Unicode password succeeds
    let (st, _, _) = send(
        &router,
        "POST",
        "/ui/login",
        None,
        Some(json!({ "email": "bob@example.com", "password": "OldPassword!123" })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = send(
        &router,
        "POST",
        "/ui/login",
        None,
        Some(json!({ "email": "bob@example.com", "password": unicode_pw })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn invite_oauth_preserves_invite_on_error_and_blocks_existing_account() {
    let (mock, _, google_verified, _) = spawn_mock_oauth_server().await;
    let (router, _) = setup_router(Some(&mock), "invite");

    // 1. Existing user signs up with alice.oauth@example.com
    let (st, _, _) = send(
        &router,
        "POST",
        "/ui/signup",
        None,
        Some(json!({
            "email": "alice.oauth@example.com",
            "password": "AlicePassword!123",
            "handle": "alice-owner",
            "name": "Alice Owner"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. Owner creates workspace invite
    let (st, _, owner_raw) = send(
        &router,
        "POST",
        "/ui/signup",
        None,
        Some(json!({
            "email": "ws-owner@example.com",
            "password": "OwnerPassword!123",
            "handle": "ws-owner",
            "name": "WS Owner"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let owner_json: Value = serde_json::from_slice(&owner_raw).unwrap();
    let owner_bearer = owner_json["agent"]["token"].as_str().unwrap();
    let (st, _, inv_raw) = send_with_bearer(
        &router,
        "POST",
        "/v1/workspaces/invites",
        None,
        Some(owner_bearer),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let inv_json: Value = serde_json::from_slice(&inv_raw).unwrap();
    let invite_tok = inv_json["invite"]["token"].as_str().unwrap();

    // 3. OAuth error on invite preserves /invite/{tok}?oauth_error=...
    *google_verified.lock().unwrap() = false;
    let (st, hdrs, _) = send(
        &router,
        "GET",
        &format!("/auth/google?invite={invite_tok}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FOUND);
    let oauth_cookie = extract_cookie_pair(&hdrs, "aghub_oauth_state").unwrap();
    let state_param = extract_query_param(
        hdrs.get(header::LOCATION).unwrap().to_str().unwrap(),
        "state",
    )
    .unwrap();
    let (st, hdrs, _) = send(
        &router,
        "GET",
        &format!("/auth/google/callback?code=c1&state={state_param}"),
        Some(&oauth_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(
        hdrs.get(header::LOCATION).unwrap().to_str().unwrap(),
        format!("/invite/{invite_tok}?oauth_error=unverified_email")
    );

    // 4. Existing account signing in via invite OAuth is refused explicitly
    *google_verified.lock().unwrap() = true;
    let (st, hdrs, _) = send(
        &router,
        "GET",
        &format!("/auth/google?invite={invite_tok}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FOUND);
    let oauth_cookie = extract_cookie_pair(&hdrs, "aghub_oauth_state").unwrap();
    let state_param = extract_query_param(
        hdrs.get(header::LOCATION).unwrap().to_str().unwrap(),
        "state",
    )
    .unwrap();
    let (st, hdrs, _) = send(
        &router,
        "GET",
        &format!("/auth/google/callback?code=c2&state={state_param}"),
        Some(&oauth_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(
        hdrs.get(header::LOCATION).unwrap().to_str().unwrap(),
        format!("/invite/{invite_tok}?oauth_error=invite_existing_account")
    );
    assert!(extract_cookie_pair(&hdrs, "aghub_session").is_none());
}
