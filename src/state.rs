use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct BearerTokenCache {
    by_digest: HashSet<String>,
    by_agent: HashMap<i64, String>,
}

impl BearerTokenCache {
    pub fn contains(&self, digest: &str) -> bool {
        self.by_digest.contains(digest)
    }

    pub fn insert(&mut self, agent_id: i64, digest: String) {
        if let Some(old) = self.by_agent.insert(agent_id, digest.clone()) {
            self.by_digest.remove(&old);
        }
        self.by_digest.insert(digest);
    }

    pub fn remove_agent(&mut self, agent_id: i64) {
        if let Some(old) = self.by_agent.remove(&agent_id) {
            self.by_digest.remove(&old);
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub db: crate::db::Db,
    pub http: reqwest::Client,
    pub events: crate::events::Events,
    pub limiter: crate::ratelimit::RateLimiter,
    /// Per-IP budget for unauthenticated POSTs (agent registration, signup).
    pub ip_limiter: crate::ratelimit::RateLimiter,
    /// Failed-login counter per IP for /ui/login brute-force protection.
    pub login_throttle: crate::ratelimit::LoginThrottle,
    /// Whether X-Forwarded-For comes from a sanitizing trusted reverse proxy.
    /// Default false: otherwise clients can spoof rate-limit keys at will.
    pub trust_forwarded_for: bool,
    /// Test/development escape hatch allowing webhook delivery to private and
    /// loopback addresses. Default false in production.
    pub allow_private_webhooks: bool,
    /// Wakes the outbox dispatcher as soon as a run is enqueued.
    pub outbox_notify: Arc<tokio::sync::Notify>,
    /// Max memories owned by one agent (private + channel combined);
    /// AGHUB_MEMORY_CAP_PER_AGENT, default 500.
    pub memory_cap: usize,
    /// Minimum recall score (0.0-1.0) for a memory to be returned when the
    /// vector layer is active; AGHUB_MEMORY_MIN_SCORE, default 0.2. Vector
    /// noise measures ~0.13 combined while genuine semantic-only matches
    /// measure ~0.25, so 0.2 (= cosine floor 0.40) separates them.
    pub memory_min_score: f64,
    /// Embedding provider for the optional vector layer. Noop (disabled)
    /// unless a key is configured via the environment.
    pub embeddings: Arc<dyn crate::embeddings::EmbeddingProvider>,
    /// GitHub transport for the channel GitHub integration. Noop (disabled)
    /// unless GITHUB_TOKEN is configured via the environment.
    pub github: Arc<dyn crate::github::GitHubTransport>,
    /// Seconds a cached GitHub pull-request list stays fresh.
    pub github_cache_ttl_secs: i64,
    /// Maximum linked repositories per channel.
    pub github_max_repos: i64,
    /// Operator-controlled GitHub repository entitlements by workspace slug.
    pub github_repo_grants: crate::github::GitHubRepoGrants,
    /// Positive cache of bearer-token hashes for agents present in SQLite.
    /// Invalid tokens are intentionally not cached, so attackers cannot fill it.
    pub known_bearer_hashes: Arc<Mutex<BearerTokenCache>>,
    /// Trust-ledger master key; held outside SQLite.
    pub ledger_key: crate::api::ledger::LedgerKey,
    /// A2A v1.0 agent card signing key (Ed25519); held outside SQLite.
    pub card_key: crate::api::a2a_signing::CardSigningKey,
    /// AEAD key for workspace BYOK provider secrets; derived outside SQLite.
    pub provider_key: crate::api::providers::ProviderKey,
    /// One-use, short-lived tickets that authenticate header-less SSE
    /// clients (see `POST /v1/stream/ticket` and `src/api/stream.rs`).
    pub sse_tickets: std::sync::Arc<crate::api::stream::Tickets>,
    pub auth_providers: AuthProvidersConfig,
    /// Last manual run-now trigger per schedule; memory-only because this is
    /// anti-spam protection, not durable audit state.
    pub schedule_run_now: Arc<Mutex<HashMap<i64, std::time::Instant>>>,
    /// Telegram Bot API base URL. Tests point this at a local mock; production
    /// uses the default public API origin.
    pub telegram_api_base: String,
}

/// OAuth 2.0 (Google / GitHub) & transactional email configuration for
/// human browser auth. Loaded cleanly from environment variables at startup;
/// tests construct custom instances pointing at local mock HTTP servers.
#[derive(Clone)]
pub struct AuthProvidersConfig {
    pub public_base_url: Option<String>,
    pub google_client_id: Option<String>,
    pub google_client_secret: Option<String>,
    pub google_auth_url: String,
    pub google_token_url: String,
    pub google_userinfo_url: String,
    pub github_client_id: Option<String>,
    pub github_client_secret: Option<String>,
    pub github_auth_url: String,
    pub github_token_url: String,
    pub github_user_url: String,
    pub github_emails_url: String,
    pub resend_api_key: Option<String>,
    pub resend_api_url: String,
    pub mail_from: Option<String>,
    pub oauth_state_secret: [u8; 32],
}

impl std::fmt::Debug for AuthProvidersConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthProvidersConfig")
            .field("public_base_url", &self.public_base_url)
            .field("google_enabled", &self.google_enabled())
            .field("github_enabled", &self.github_enabled())
            .field("password_reset_enabled", &self.password_reset_enabled())
            .finish()
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl Default for AuthProvidersConfig {
    fn default() -> Self {
        use sha2::{Digest, Sha256};
        let secret = if let Some(raw) = non_empty_env("AGHUB_OAUTH_SECRET") {
            let d = Sha256::digest(raw.as_bytes());
            let mut key = [0u8; 32];
            key.copy_from_slice(&d);
            key
        } else {
            let mut key = [0u8; 32];
            rand::fill(&mut key);
            key
        };
        Self {
            public_base_url: non_empty_env("PUBLIC_URL")
                .or_else(|| non_empty_env("AGHUB_PUBLIC_URL"))
                .map(|u| u.trim_end_matches('/').to_string()),
            google_client_id: None,
            google_client_secret: None,
            google_auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            google_token_url: "https://oauth2.googleapis.com/token".into(),
            google_userinfo_url: "https://openidconnect.googleapis.com/v1/userinfo".into(),
            github_client_id: None,
            github_client_secret: None,
            github_auth_url: "https://github.com/login/oauth/authorize".into(),
            github_token_url: "https://github.com/login/oauth/access_token".into(),
            github_user_url: "https://api.github.com/user".into(),
            github_emails_url: "https://api.github.com/user/emails".into(),
            resend_api_key: None,
            resend_api_url: "https://api.resend.com/emails".into(),
            mail_from: None,
            oauth_state_secret: secret,
        }
    }
}

impl AuthProvidersConfig {
    pub fn from_env() -> Self {
        let base = Self::default();
        Self {
            google_client_id: non_empty_env("GOOGLE_CLIENT_ID"),
            google_client_secret: non_empty_env("GOOGLE_CLIENT_SECRET"),
            github_client_id: non_empty_env("GITHUB_CLIENT_ID"),
            github_client_secret: non_empty_env("GITHUB_CLIENT_SECRET"),
            resend_api_key: non_empty_env("RESEND_API_KEY"),
            mail_from: non_empty_env("AGHUB_MAIL_FROM"),
            ..base
        }
    }

    pub fn google_enabled(&self) -> bool {
        self.google_client_id.is_some() && self.google_client_secret.is_some()
    }

    pub fn github_enabled(&self) -> bool {
        self.github_client_id.is_some() && self.github_client_secret.is_some()
    }

    pub fn password_reset_enabled(&self) -> bool {
        self.resend_api_key.is_some() && self.mail_from.is_some() && self.public_base_url.is_some()
    }
}

pub const DEFAULT_MEMORY_CAP: usize = 500;

pub fn trust_forwarded_for_from_env() -> bool {
    std::env::var("AGHUB_TRUST_FORWARDED_FOR").ok().as_deref() == Some("1")
}

pub fn parse_memory_cap(raw: &str) -> Result<usize, String> {
    let n: usize = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid AGHUB_MEMORY_CAP_PER_AGENT: {raw:?}"))?;
    if n == 0 {
        return Err("AGHUB_MEMORY_CAP_PER_AGENT must be >= 1".into());
    }
    Ok(n)
}

pub fn memory_cap_from_env() -> usize {
    std::env::var("AGHUB_MEMORY_CAP_PER_AGENT")
        .ok()
        .and_then(|raw| match parse_memory_cap(&raw) {
            Ok(n) => Some(n),
            Err(e) => {
                tracing::warn!(error = %e, "falling back to default memory cap");
                None
            }
        })
        .unwrap_or(DEFAULT_MEMORY_CAP)
}

pub const DEFAULT_MEMORY_MIN_SCORE: f64 = 0.2;

pub fn parse_memory_min_score(raw: &str) -> Result<f64, String> {
    let s: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid AGHUB_MEMORY_MIN_SCORE: {raw:?}"))?;
    if !(0.0..=1.0).contains(&s) {
        return Err("AGHUB_MEMORY_MIN_SCORE must be between 0.0 and 1.0".into());
    }
    Ok(s)
}

pub fn memory_min_score_from_env() -> f64 {
    std::env::var("AGHUB_MEMORY_MIN_SCORE")
        .ok()
        .and_then(|raw| match parse_memory_min_score(&raw) {
            Ok(n) => Some(n),
            Err(e) => {
                tracing::warn!(error = %e, "falling back to default memory min score");
                None
            }
        })
        .unwrap_or(DEFAULT_MEMORY_MIN_SCORE)
}

/// How long cached GitHub pull requests stay fresh before the next list
/// refreshes them from the transport.
pub const DEFAULT_GITHUB_CACHE_TTL_SECS: i64 = 300;

pub fn parse_github_cache_ttl(raw: &str) -> Result<i64, String> {
    let n: i64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid AGHUB_GITHUB_CACHE_TTL_SECS: {raw:?}"))?;
    if n < 0 {
        return Err("AGHUB_GITHUB_CACHE_TTL_SECS must be >= 0".into());
    }
    Ok(n)
}

pub fn github_cache_ttl_from_env() -> i64 {
    std::env::var("AGHUB_GITHUB_CACHE_TTL_SECS")
        .ok()
        .and_then(|raw| match parse_github_cache_ttl(&raw) {
            Ok(n) => Some(n),
            Err(e) => {
                tracing::warn!(error = %e, "falling back to default github cache ttl");
                None
            }
        })
        .unwrap_or(DEFAULT_GITHUB_CACHE_TTL_SECS)
}

pub const DEFAULT_GITHUB_MAX_REPOS: i64 = 10;

pub fn github_repo_grants_from_env() -> crate::github::GitHubRepoGrants {
    let raw = std::env::var("AGHUB_GITHUB_REPO_GRANTS").unwrap_or_default();
    match crate::github::GitHubRepoGrants::parse(&raw) {
        Ok(grants) => grants,
        Err(e) => {
            tracing::warn!(error = %e, "github repo grants disabled: invalid configuration");
            crate::github::GitHubRepoGrants::default()
        }
    }
}

pub fn parse_github_max_repos(raw: &str) -> Result<i64, String> {
    let n: i64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid AGHUB_GITHUB_MAX_REPOS_PER_CHANNEL: {raw:?}"))?;
    if n < 0 {
        return Err("AGHUB_GITHUB_MAX_REPOS_PER_CHANNEL must be >= 0".into());
    }
    Ok(n)
}

pub fn github_max_repos_from_env() -> i64 {
    std::env::var("AGHUB_GITHUB_MAX_REPOS_PER_CHANNEL")
        .ok()
        .and_then(|raw| match parse_github_max_repos(&raw) {
            Ok(n) => Some(n),
            Err(e) => {
                tracing::warn!(error = %e, "falling back to default github repo cap");
                None
            }
        })
        .unwrap_or(DEFAULT_GITHUB_MAX_REPOS)
}

fn bearer_digest(token: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(token.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn load_bearer_token_cache(db: &crate::db::Db) -> BearerTokenCache {
    let mut cache = BearerTokenCache::default();
    let rows = db.with(|c| {
        let mut stmt = c.prepare("SELECT id, token FROM agents")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    });
    if let Ok(rows) = rows {
        for (agent_id, token) in rows {
            cache.insert(agent_id, bearer_digest(&token));
        }
    }
    cache
}

impl AppState {
    /// Refresh the positive bearer-cache entry after credential creation or
    /// rotation. The row is read after its transaction commits, so concurrent
    /// rotations converge on the token currently stored in SQLite.
    pub fn sync_agent_token_cache(&self, agent_id: i64) {
        // Keep the cache mutex across the read-modify-write. This serializes
        // concurrent rotations for one agent so a stale post-commit read
        // cannot overwrite a newer token already inserted by another rotation.
        let mut cache = self.known_bearer_hashes.lock().unwrap();
        let token = self.db.with(|c| {
            c.query_row("SELECT token FROM agents WHERE id = ?1", [agent_id], |r| {
                r.get::<_, String>(0)
            })
        });
        if let Ok(token) = token {
            cache.insert(agent_id, bearer_digest(&token));
        } else {
            // Fail closed when the post-commit read itself fails: a credential
            // losing its individual quota is preferable to a revoked token
            // keeping one because its replacement could not be cached.
            cache.remove_agent(agent_id);
        }
    }

    pub fn new(db: crate::db::Db, http: reqwest::Client) -> Self {
        Self::with_ledger_key(
            db,
            http,
            crate::api::ledger::LedgerKey::from_env_or_ephemeral(),
        )
    }

    pub fn with_ledger_key(
        db: crate::db::Db,
        http: reqwest::Client,
        ledger_key: crate::api::ledger::LedgerKey,
    ) -> Self {
        Self::with_card_signing_key(
            db,
            http,
            ledger_key,
            crate::api::a2a_signing::CardSigningKey::from_env_or_ephemeral(),
        )
    }

    /// Server startup entry point: an explicit card signing key (loaded from
    /// the env or its 0600 key file) instead of an ephemeral one.
    pub fn with_card_signing_key(
        db: crate::db::Db,
        http: reqwest::Client,
        ledger_key: crate::api::ledger::LedgerKey,
        card_key: crate::api::a2a_signing::CardSigningKey,
    ) -> Self {
        let cap = memory_cap_from_env();
        let min_score = memory_min_score_from_env();
        let embeddings = crate::embeddings::from_env(http.clone());
        tracing::info!(
            cap,
            min_score,
            provider = embeddings.name(),
            "memory enabled"
        );
        let github = crate::github::from_env(http.clone());
        let github_cache_ttl_secs = github_cache_ttl_from_env();
        let github_max_repos = github_max_repos_from_env();
        let github_repo_grants = github_repo_grants_from_env();
        let provider_key = crate::api::providers::ProviderKey::from_env_or_ledger(&ledger_key);
        tracing::info!(
            provider = github.name(),
            enabled = github.enabled(),
            "github integration"
        );
        Self {
            events: crate::events::Events::with_db(db.clone()),
            db: db.clone(),
            http,
            limiter: crate::ratelimit::RateLimiter::from_env(),
            ip_limiter: crate::ratelimit::RateLimiter::new(
                crate::ratelimit::IP_RATE_LIMIT,
                crate::ratelimit::IP_RATE_WINDOW,
            ),
            login_throttle: crate::ratelimit::LoginThrottle::new(
                crate::ratelimit::LOGIN_MAX_FAILURES,
                crate::ratelimit::LOGIN_FAILURE_WINDOW,
            ),
            trust_forwarded_for: trust_forwarded_for_from_env(),
            allow_private_webhooks: crate::webhook_security::allow_private_webhooks_from_env(),
            outbox_notify: Arc::new(tokio::sync::Notify::new()),
            memory_cap: cap,
            memory_min_score: min_score,
            embeddings,
            github,
            github_cache_ttl_secs,
            github_max_repos,
            github_repo_grants,
            known_bearer_hashes: Arc::new(Mutex::new(load_bearer_token_cache(&db))),
            ledger_key,
            card_key,
            provider_key,
            sse_tickets: std::sync::Arc::new(crate::api::stream::Tickets::new()),
            auth_providers: AuthProvidersConfig::from_env(),
            schedule_run_now: Arc::new(Mutex::new(HashMap::new())),
            telegram_api_base: std::env::var("AGHUB_TELEGRAM_API_BASE")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "https://api.telegram.org".to_string()),
        }
    }
}
