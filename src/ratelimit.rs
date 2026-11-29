use axum::extract::ConnectInfo;
use axum::extract::{Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{Extensions, HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use sha2::{Digest, Sha256};

/// Per-IP limit for the unauthenticated POST endpoints (agent registration,
/// signup, logout). Applies in addition to the bearer-token limiter.
pub const IP_RATE_LIMIT: usize = 20;
pub const IP_RATE_WINDOW: Duration = Duration::from_secs(60);

/// Brute-force guard for /ui/login: after this many failed logins (401
/// responses) from one IP inside the window, further attempts get a 429
/// until the window rolls over. A successful login clears the slate.
pub const LOGIN_MAX_FAILURES: usize = 5;
pub const LOGIN_FAILURE_WINDOW: Duration = Duration::from_secs(15 * 60);

/// Fixed-window rate limiter keyed by bearer token. Unknown-token and
/// missing-token requests are counted under their own keys so brute-forcing
/// auth is also slowed down.
#[derive(Clone)]
pub struct RateLimiter {
    inner: std::sync::Arc<LimiterInner>,
    pub limit: usize,
    pub window: Duration,
}

struct LimiterInner {
    map: std::sync::Mutex<HashMap<String, Window>>,
    max_entries: usize,
}

struct Window {
    count: u64,
    reset_at: Instant,
    touched: Instant,
}

const DEFAULT_MAX_ENTRIES: usize = 10_000;

fn make_room(
    map: &mut HashMap<String, Window>,
    now: Instant,
    max_entries: usize,
) -> Result<(), Duration> {
    if map.len() < max_entries {
        return Ok(());
    }
    map.retain(|_, w| now < w.reset_at);
    if map.len() < max_entries {
        return Ok(());
    }
    // Never evict an unexpired window: churning attacker-chosen keys would
    // otherwise erase active quotas and reset them early. A new key is
    // rate-limited until the earliest existing window expires instead.
    let retry = map
        .values()
        .map(|w| w.reset_at.saturating_duration_since(now))
        .min()
        .unwrap_or_else(|| Duration::from_secs(1));
    Err(retry.max(Duration::from_secs(1)))
}

/// Key for the per-email login throttle. Hashing bounds attacker-controlled
/// key length and avoids retaining email addresses in the throttle map.
pub fn login_email_key(email: &str) -> String {
    let digest = Sha256::digest(email.as_bytes());
    format!("email:{digest:x}")
}

impl RateLimiter {
    pub fn new(limit: usize, window: Duration) -> Self {
        Self::with_max_entries(limit, window, DEFAULT_MAX_ENTRIES)
    }

    pub fn with_max_entries(limit: usize, window: Duration, max_entries: usize) -> Self {
        Self {
            inner: std::sync::Arc::new(LimiterInner {
                map: std::sync::Mutex::new(HashMap::new()),
                max_entries: max_entries.max(1),
            }),
            limit,
            window,
        }
    }

    pub fn from_env() -> Self {
        let limit = std::env::var("AGHUB_RATE_LIMIT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300);
        let window = Duration::from_secs(
            std::env::var("AGHUB_RATE_WINDOW_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(60),
        );
        Self::new(limit, window)
    }

    /// Ok(()) to allow, or Err(retry_after) when the limit is hit.
    pub fn check(&self, key: &str) -> Result<(), Duration> {
        let mut map = self.inner.map.lock().unwrap();
        let now = Instant::now();
        if !map.contains_key(key) {
            make_room(&mut map, now, self.inner.max_entries)?;
        }
        let entry = map.entry(key.to_string()).or_insert_with(|| Window {
            count: 0,
            reset_at: now + self.window,
            touched: now,
        });
        if now >= entry.reset_at {
            entry.count = 0;
            entry.reset_at = now + self.window;
        }
        entry.touched = now;
        entry.count += 1;
        if entry.count > self.limit as u64 {
            Err(entry.reset_at - now)
        } else {
            Ok(())
        }
    }
}

/// Counts failed logins in a fixed window. IP throttles and per-account
/// throttles use separate bounded maps so source-IP churn cannot evict or
/// crowd out the account lockout that stops distributed password guessing.
#[derive(Clone)]
pub struct LoginThrottle {
    ip_inner: std::sync::Arc<std::sync::Mutex<HashMap<String, Window>>>,
    email_inner: std::sync::Arc<std::sync::Mutex<HashMap<String, Window>>>,
    max_failures: usize,
    window: Duration,
    max_entries: usize,
}

impl LoginThrottle {
    pub fn new(max_failures: usize, window: Duration) -> Self {
        Self::with_max_entries(max_failures, window, DEFAULT_MAX_ENTRIES)
    }

    pub fn with_max_entries(max_failures: usize, window: Duration, max_entries: usize) -> Self {
        Self {
            ip_inner: std::sync::Arc::new(std::sync::Mutex::new(HashMap::new())),
            email_inner: std::sync::Arc::new(std::sync::Mutex::new(HashMap::new())),
            max_failures,
            window,
            max_entries: max_entries.max(1),
        }
    }

    fn entries(&self, key: &str) -> &std::sync::Mutex<HashMap<String, Window>> {
        if key.starts_with("email:") {
            &self.email_inner
        } else {
            &self.ip_inner
        }
    }

    /// How much longer this key is locked out, or None when it may try again.
    pub fn blocked_for(&self, ip: &str) -> Option<Duration> {
        let map = self.entries(ip).lock().unwrap();
        let now = Instant::now();
        match map.get(ip) {
            Some(w) if w.count >= self.max_failures as u64 && now < w.reset_at => {
                Some(w.reset_at - now)
            }
            _ => None,
        }
    }

    /// Record a failed login (401) for this key. The first failure starts a
    /// fresh window; an expired window restarts the count.
    pub fn record_failure(&self, ip: &str) {
        let mut map = self.entries(ip).lock().unwrap();
        let now = Instant::now();
        if !map.contains_key(ip) {
            if make_room(&mut map, now, self.max_entries).is_err() {
                return;
            }
        }
        let entry = map.entry(ip.to_string()).or_insert(Window {
            count: 0,
            reset_at: now + self.window,
            touched: now,
        });
        if now >= entry.reset_at {
            entry.count = 0;
            entry.reset_at = now + self.window;
        }
        entry.touched = now;
        entry.count += 1;
    }

    /// A successful login resets the failure counter for this key.
    pub fn reset(&self, ip: &str) {
        self.entries(ip).lock().unwrap().remove(ip);
    }
}

fn bearer_token<'a>(headers: &'a HeaderMap) -> Option<&'a str> {
    headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
}

const MAX_KNOWN_BEARER_HASHES: usize = 10_000;
const UNVERIFIED_BEARER_KEY: &str = "unverified-bearer";

fn bearer_digest(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

fn rate_limit_key(
    state: &crate::state::AppState,
    headers: &HeaderMap,
) -> Result<String, Duration> {
    let Some(token) = bearer_token(headers) else {
        return Ok("anonymous".to_string());
    };
    // Hash bearer strings before using them as map keys: the cap bounds entry
    // count, hashing bounds key memory, and the limiter retains no credential.
    let digest = bearer_digest(token);
    if state
        .known_bearer_hashes
        .lock()
        .unwrap()
        .contains(&digest)
    {
        return Ok(format!("bearer:{digest}"));
    }

    // A bearer token can only be classified after an indexed credential
    // lookup. Charge that pre-authentication work to one shared bucket first,
    // then cache positive results so ordinary signed-in traffic does not pay
    // it again. Negative results are not cached: attacker-controlled invalid
    // tokens must never become independent identities or fill the cache.
    state.limiter.check(UNVERIFIED_BEARER_KEY)?;
    let known = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM agents WHERE token = ?1",
                [token],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap_or(0)
        > 0;
    if !known {
        // Random bearer strings are unauthenticated traffic, not independent
        // identities. Collapse them so key churn cannot fill the bounded map.
        return Ok("invalid-bearer".to_string());
    }
    let mut cache = state.known_bearer_hashes.lock().unwrap();
    if cache.len() < MAX_KNOWN_BEARER_HASHES {
        cache.insert(digest.clone());
    }
    Ok(format!("bearer:{digest}"))
}

/// Client IP for per-IP rate limiting. X-Forwarded-For is caller-controlled
/// unless the deployment deliberately puts a sanitizing reverse proxy in
/// front, so it is only consulted when the operator enables
/// `AGHUB_TRUST_FORWARDED_FOR=1`. Otherwise the socket peer is authoritative;
/// in-process tests fall back to "unknown".
pub fn client_ip(
    headers: &HeaderMap,
    extensions: &Extensions,
    trust_forwarded_for: bool,
) -> String {
    if trust_forwarded_for {
        if let Some(first) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            if let Ok(ip) = first.parse::<std::net::IpAddr>() {
                return ip.to_string();
            }
        }
    }
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn rate_limited(retry_after: Duration) -> Response {
    let secs = retry_after.as_secs().max(1);
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(axum::http::header::RETRY_AFTER, secs.to_string())],
        axum::Json(serde_json::json!({
            "error": {
                "code": "rate_limited",
                "message": format!("too many requests, retry after {secs}s"),
            }
        })),
    )
        .into_response()
}

pub async fn middleware(
    State(state): State<crate::state::AppState>,
    req: Request,
    next: Next,
) -> Response {
    // Public status polling is intentionally unauthenticated and recurring.
    // Use one dedicated bucket instead of the shared "anonymous" quota so
    // open status tabs cannot throttle sign-in/health checks. Do not key it
    // by X-Forwarded-For: that public header is caller-controlled outside a
    // verified trusted-proxy boundary and would let clients mint unlimited
    // limiter entries while evading the quota.
    let key = if req.method() == Method::GET && req.uri().path() == "/status.json" {
        "status-json".to_string()
    } else {
        match rate_limit_key(&state, req.headers()) {
            Ok(key) => key,
            Err(retry_after) => return rate_limited(retry_after),
        }
    };
    match state.limiter.check(&key) {
        Ok(()) => next.run(req).await,
        Err(retry_after) => rate_limited(retry_after),
    }
}

/// POST endpoints reachable without any credentials, so they need their own
/// per-IP budget: registering an agent, creating an account, logging out.
fn is_unauthenticated_post(method: &Method, path: &str) -> bool {
    method == Method::POST && matches!(path, "/v1/agents" | "/ui/signup" | "/ui/logout")
}

/// Per-IP limiter for unauthenticated POST endpoints. Keyed by the socket
/// peer unless trusted-proxy mode explicitly permits X-Forwarded-For, so one
/// host cannot mass-register agents or churn signups. /ui/login is handled
/// separately by the login throttle, which counts failures only.
pub async fn unauth_post_middleware(
    State(state): State<crate::state::AppState>,
    req: Request,
    next: Next,
) -> Response {
    if is_unauthenticated_post(req.method(), req.uri().path()) {
        let ip = client_ip(req.headers(), req.extensions(), state.trust_forwarded_for);
        if let Err(retry_after) = state.ip_limiter.check(&ip) {
            return rate_limited(retry_after);
        }
    }
    next.run(req).await
}

/// Brute-force guard for POST /ui/login. Counts only failed attempts (401
/// responses) per IP; once the count reaches the maximum inside the window,
/// every further attempt is answered with 429 + Retry-After until the
/// window rolls over. A successful login clears the counter for that IP.
pub async fn login_throttle_middleware(
    State(state): State<crate::state::AppState>,
    req: Request,
    next: Next,
) -> Response {
    if req.method() != Method::POST || req.uri().path() != "/ui/login" {
        return next.run(req).await;
    }
    let ip = client_ip(req.headers(), req.extensions(), state.trust_forwarded_for);
    if let Some(retry_after) = state.login_throttle.blocked_for(&ip) {
        return rate_limited(retry_after);
    }
    let res = next.run(req).await;
    if res.status() == StatusCode::UNAUTHORIZED {
        state.login_throttle.record_failure(&ip);
    } else if res.status().is_success() {
        state.login_throttle.reset(&ip);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_entries_are_bounded_and_expired_entries_are_evicted() {
        let limiter = RateLimiter::with_max_entries(10, Duration::from_secs(60), 3);
        for key in ["a", "b", "c", "d", "e"] {
            let _ = limiter.check(key);
        }
        assert!(limiter.inner.map.lock().unwrap().len() <= 3);

        let strict = RateLimiter::with_max_entries(1, Duration::from_secs(60), 2);
        strict.check("active").unwrap();
        assert!(strict.check("active").is_err());
        strict.check("churn-1").unwrap();
        assert!(strict.check("churn-2").is_err(), "full map rejects new keys");
        assert!(
            strict.check("active").is_err(),
            "key churn must not erase the active quota"
        );
    }

    #[test]
    fn login_throttle_entries_are_bounded() {
        let throttle = LoginThrottle::with_max_entries(5, Duration::from_secs(60), 2);
        throttle.record_failure("a");
        throttle.record_failure("b");
        throttle.record_failure("c");
        assert!(throttle.ip_inner.lock().unwrap().len() <= 2);
        let email_a = login_email_key("a@example.com");
        let email_b = login_email_key("b@example.com");
        for _ in 0..5 {
            throttle.record_failure(&email_a);
        }
        for ip in 0..5 {
            throttle.record_failure(&format!("10.0.0.{ip}"));
        }
        assert!(throttle.blocked_for(&email_a).is_some());
        assert!(throttle.blocked_for(&email_b).is_none());
    }

    #[test]
    fn forwarded_for_is_ignored_unless_explicitly_trusted() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "198.51.100.8".parse().unwrap());
        let extensions = Extensions::new();
        assert_eq!(client_ip(&headers, &extensions, false), "unknown");
        assert_eq!(client_ip(&headers, &extensions, true), "198.51.100.8");
    }

    #[test]
    fn bearer_keys_are_hashed_and_invalid_forwarded_values_are_not_keys() {
        let mut headers = HeaderMap::new();
        let long_token = "x".repeat(16_384);
        headers.insert(
            AUTHORIZATION,
            format!("Bearer {long_token}").parse().unwrap(),
        );
        let db = crate::db::Db::open(":memory:").unwrap();
        db.migrate().unwrap();
        let state = crate::state::AppState::new(db, reqwest::Client::new());
        state.db.with(|c| {
            c.execute(
                "INSERT INTO workspaces (owner_user_id, slug, name, created_at) VALUES (NULL, 'rl', 'RL', 'now')",
                [],
            )?;
            c.execute(
                "INSERT INTO agents (handle, name, token, created_at, workspace_id) VALUES ('rl-agent', 'RL', ?1, 'now', 1)",
                [long_token.as_str()],
            )?;
            Ok(())
        }).unwrap();
        let key = rate_limit_key(&state, &headers).unwrap();
        assert!(key.starts_with("bearer:"));
        assert!(key.len() < 100, "attacker-controlled key was not bounded");
        assert_eq!(key, rate_limit_key(&state, &headers).unwrap());
        state.db.with(|c| c.execute("DELETE FROM agents", [])).unwrap();
        state.known_bearer_hashes.lock().unwrap().clear();
        assert_eq!(rate_limit_key(&state, &headers).unwrap(), "invalid-bearer");
        let long_email = format!("{}@example.com", "e".repeat(16_384));
        assert!(login_email_key(&long_email).len() < 100);
        assert_eq!(login_email_key("a@example.com"), login_email_key("a@example.com"));

        headers.insert("x-forwarded-for", "not-an-ip".parse().unwrap());
        let extensions = Extensions::new();
        assert_eq!(client_ip(&headers, &extensions, true), "unknown");
    }
}
