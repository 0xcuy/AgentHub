use crate::state::AppState;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

const LANDING: &str = include_str!("../static/index.html");
const LOGIN: &str = include_str!("../static/login.html");
const SIGNUP: &str = include_str!("../static/signup.html");
const ACCOUNT_RECOVERY_PAGE: &str = include_str!("../static/reset.html");
const CONNECT: &str = include_str!("../static/connect.html");
const APP: &str = include_str!("../static/app.html");
const DEMO: &str = include_str!("../static/demo.html");
const CSS: &str = include_str!("../static/app.css");
const JS: &str = include_str!("../static/app.js");
const TRIAGE_JS: &str = include_str!("../static/triage.js");
const SCHEDULES_JS: &str = include_str!("../static/schedules.js");
const AVATARS_JS: &str = include_str!("../static/avatars.js");
const USAGE_JS: &str = include_str!("../static/usage.js");
const LEDGER_JS: &str = include_str!("../static/ledger.js");
const HANDOFFS_JS: &str = include_str!("../static/handoffs.js");
const DEAD_LETTERS_JS: &str = include_str!("../static/dead_letters.js");
const HANDOFF_ITEMS_JS: &str = include_str!("../static/handoff_items.js");
const BRIEFS_JS: &str = include_str!("../static/briefs.js");
const RUN_STEPS_JS: &str = include_str!("../static/run_steps.js");
const CORRECTIONS_JS: &str = include_str!("../static/corrections.js");
const CONVERSATIONS_JS: &str = include_str!("../static/conversations.js");
const DELEGATIONS_JS: &str = include_str!("../static/delegations.js");
const REVIEWS_JS: &str = include_str!("../static/reviews.js");
const BRIDGES_JS: &str = include_str!("../static/bridges.js");
const SERVICE_WORKER: &str = include_str!("../static/sw.js");
const CHANGELOG: &str = include_str!("../static/changelog.html");
const CHANGELOG_JS: &str = include_str!("../static/changelog.js");
const FONT_INTER: &[u8] = include_bytes!("../static/fonts/inter.woff2");
const FONT_GROTESK: &[u8] = include_bytes!("../static/fonts/space-grotesk.woff2");
const FONT_SERIF: &[u8] = include_bytes!("../static/fonts/instrument-serif.woff2");
const FAVICON: &[u8] = include_bytes!("../static/favicon.svg");
const DOCS: &str = include_str!("../static/docs.html");
const OPENAPI: &str = include_str!("../openapi.yaml");
const INSTALL_SH: &str = include_str!("../scripts/install.sh");

/// Long-lived caching is only safe for a URL that names its own content.
const IMMUTABLE: &str = "public, max-age=31536000, immutable";
/// Pages and unversioned asset URLs must be revalidated on every load.
const REVALIDATE: &str = "no-cache";

/// An embedded asset's content identity: `etag` answers conditional requests,
/// `version` stamps the `?v=` URL the HTML serves it under.
struct Asset {
    etag: String,
    version: String,
}

fn identify(bytes: &[u8]) -> Asset {
    let digest: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Asset {
        etag: format!("\"{digest}\""),
        version: digest[..12].to_string(),
    }
}

fn js_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(JS.as_bytes()))
}

fn triage_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(TRIAGE_JS.as_bytes()))
}

fn schedules_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(SCHEDULES_JS.as_bytes()))
}

fn avatars_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(AVATARS_JS.as_bytes()))
}

fn usage_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(USAGE_JS.as_bytes()))
}

fn ledger_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(LEDGER_JS.as_bytes()))
}

fn handoffs_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(HANDOFFS_JS.as_bytes()))
}

fn dead_letters_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(DEAD_LETTERS_JS.as_bytes()))
}

fn handoff_items_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(HANDOFF_ITEMS_JS.as_bytes()))
}

fn briefs_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(BRIEFS_JS.as_bytes()))
}

fn run_steps_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(RUN_STEPS_JS.as_bytes()))
}

fn corrections_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(CORRECTIONS_JS.as_bytes()))
}

fn conversations_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(CONVERSATIONS_JS.as_bytes()))
}

fn delegations_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(DELEGATIONS_JS.as_bytes()))
}

fn reviews_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(REVIEWS_JS.as_bytes()))
}

fn bridges_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(BRIDGES_JS.as_bytes()))
}

fn changelog_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(CHANGELOG_JS.as_bytes()))
}

fn css_asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| identify(CSS.as_bytes()))
}

/// app.html with its CSS and JS pinned to the current content hashes, so a
/// deploy changes the URLs the page asks for. A browser or CDN holding the
/// old /app.js cannot keep serving it once the shell asks for a new `?v=`.
fn app_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| {
        APP.replace(
            "/app.css\"",
            &format!("/app.css?v={}\"", css_asset().version),
        )
        .replace("/app.js\"", &format!("/app.js?v={}\"", js_asset().version))
        .replace(
            "/triage.js\"",
            &format!("/triage.js?v={}\"", triage_asset().version),
        )
        .replace(
            "/schedules.js\"",
            &format!("/schedules.js?v={}\"", schedules_asset().version),
        )
        .replace(
            "/avatars.js\"",
            &format!("/avatars.js?v={}\"", avatars_asset().version),
        )
        .replace(
            "/handoffs.js\"",
            &format!("/handoffs.js?v={}\"", handoffs_asset().version),
        )
        .replace(
            "/dead_letters.js\"",
            &format!("/dead_letters.js?v={}\"", dead_letters_asset().version),
        )
        .replace(
            "/handoff_items.js\"",
            &format!("/handoff_items.js?v={}\"", handoff_items_asset().version),
        )
        .replace(
            "/usage.js\"",
            &format!("/usage.js?v={}\"", usage_asset().version),
        )
        .replace(
            "/briefs.js\"",
            &format!("/briefs.js?v={}\"", briefs_asset().version),
        )
        .replace(
            "/ledger.js\"",
            &format!("/ledger.js?v={}\"", ledger_asset().version),
        )
        .replace(
            "/run_steps.js\"",
            &format!("/run_steps.js?v={}\"", run_steps_asset().version),
        )
        .replace(
            "/corrections.js\"",
            &format!("/corrections.js?v={}\"", corrections_asset().version),
        )
        .replace(
            "/conversations.js\"",
            &format!("/conversations.js?v={}\"", conversations_asset().version),
        )
        .replace(
            "/delegations.js\"",
            &format!("/delegations.js?v={}\"", delegations_asset().version),
        )
        .replace(
            "/reviews.js\"",
            &format!("/reviews.js?v={}\"", reviews_asset().version),
        )
        .replace(
            "/bridges.js\"",
            &format!("/bridges.js?v={}\"", bridges_asset().version),
        )
    })
}

/// The front door. A visitor the session cookie already identifies is sent
/// into the app; only a signed-out visitor gets the marketing page with its
/// "Sign in" call to action. Opening the site must never ask a signed-in
/// person to sign in again — the session lasts until an explicit logout.
pub async fn index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if signed_in(&state, &headers) {
        let mut res = (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            landing_signed_in_html(),
        )
            .into_response();
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return res;
    }
    page(landing_html(), &headers)
}

/// The app, for a visitor the cookie already identifies. `no-store`: the
/// answer depends on that visitor's cookie and must never be cached.
fn to_app() -> Response {
    let mut res = (StatusCode::SEE_OTHER, [(header::LOCATION, "/app")]).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

pub fn css_version() -> &'static str {
    &css_asset().version
}

fn pin_css(html: &str) -> String {
    html.replace(
        "/app.css\"",
        &format!("/app.css?v={}\"", css_asset().version),
    )
}

fn landing_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| pin_css(LANDING))
}

fn landing_signed_in_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| {
        landing_html()
            .replace(
                "<a class=\"ah-nav-login\" href=\"/login\">Sign in</a>\n      <a class=\"pill-white\" href=\"/signup\">Create your hub</a>",
                "<a class=\"pill-white\" href=\"/app\">Open workspace</a>",
            )
            .replace(
                "<a href=\"/login\">Sign in</a>\n    <a href=\"/signup\">Create your hub</a>",
                "<a href=\"/app\">Open workspace</a>",
            )
            .replace(
                "<a href=\"/signup\">Create your hub</a>\n        <span>·</span>\n        <a href=\"/login\">Sign in</a>",
                "<a href=\"/app\">Open workspace →</a>",
            )
            .replace(
                "<a class=\"pill-glass lg\" href=\"/signup\">Create your hub</a>",
                "<a class=\"pill-glass lg\" href=\"/app\">Open workspace</a>",
            )
            .replace(
                "<li><a href=\"/signup\">Create your hub</a></li>\n          <li><a href=\"/login\">Sign in</a></li>",
                "<li><a href=\"/app\">Open workspace</a></li>",
            )
    })
}

fn login_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| pin_css(LOGIN))
}

/// The free demo page: phone-first chat with the scripted demo agent.
/// Signed-in visitors skip it — they already have the real workspace.
fn demo_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| pin_css(DEMO))
}

fn signup_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| {
        pin_css(SIGNUP).replace(
            "/avatars.js\"",
            &format!("/avatars.js?v={}\"", avatars_asset().version),
        )
    })
}

fn not_found_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| pin_css(NOT_FOUND_HTML))
}

/// A signed-in visitor returning to /login — back button, restored tab, an
/// old bookmark — goes straight to the app instead of being asked to sign in
/// again.
pub async fn login_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if signed_in(&state, &headers) {
        return to_app();
    }
    page(login_html(), &headers)
}

pub async fn signup_page(headers: HeaderMap) -> Response {
    page(signup_html(), &headers)
}

fn account_recovery_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| pin_css(ACCOUNT_RECOVERY_PAGE))
}

pub async fn reset_password_page(headers: HeaderMap) -> Response {
    page(account_recovery_html(), &headers)
}

pub async fn connect_page(headers: HeaderMap) -> Response {
    page(CONNECT, &headers)
}

/// GET /demo — the no-signup demo playground.
pub async fn demo_page(headers: HeaderMap) -> Response {
    page(demo_html(), &headers)
}

fn docs_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| pin_css(DOCS))
}

pub async fn docs_page(headers: HeaderMap) -> Response {
    let mut res = page(docs_html(), &headers);
    crate::api::apply_security_headers(res.headers_mut());
    res
}

pub async fn openapi_spec() -> Response {
    let mut headers = HeaderMap::new();
    crate::api::apply_security_headers(&mut headers);
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/yaml; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(REVALIDATE));
    (StatusCode::OK, headers, OPENAPI).into_response()
}

/// The one-command installer referenced by public onboarding copy. The script
/// is embedded at compile time so this endpoint cannot be edited on disk
/// without rebuilding and redeploying the hub binary.
pub async fn install_script() -> Response {
    let mut headers = HeaderMap::new();
    crate::api::apply_security_headers(&mut headers);
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/x-shellscript; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(REVALIDATE));
    (StatusCode::OK, headers, INSTALL_SH).into_response()
}

pub async fn app_page(headers: HeaderMap) -> Response {
    page(app_html(), &headers)
}

pub async fn stylesheet(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        css_asset(),
        CSS.as_bytes(),
        "text/css; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        js_asset(),
        JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn schedules_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        schedules_asset(),
        SCHEDULES_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn bridges_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        bridges_asset(),
        BRIDGES_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

/// Root-scoped service worker. It revalidates every load and declares an
/// explicitly broad scope; push notifications otherwise keep an old worker.
pub async fn service_worker() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/javascript; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(
        header::HeaderName::from_static("service-worker-allowed"),
        HeaderValue::from_static("/"),
    );
    (StatusCode::OK, headers, SERVICE_WORKER).into_response()
}

pub async fn triage_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        triage_asset(),
        TRIAGE_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn avatars_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        avatars_asset(),
        AVATARS_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn ledger_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        ledger_asset(),
        LEDGER_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn usage_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        usage_asset(),
        USAGE_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

fn changelog_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| {
        pin_css(CHANGELOG).replace(
            "/changelog.js\"",
            &format!("/changelog.js?v={}\"", changelog_asset().version),
        )
    })
}

pub async fn changelog_page(headers: HeaderMap) -> Response {
    let mut res = page(changelog_html(), &headers);
    let headers = res.headers_mut();
    headers.insert(
        header::STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=31536000; includeSubDomains"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(concat!(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; ",
            "img-src 'self' data:; font-src 'self'; connect-src 'self'; frame-ancestors 'none'",
        )),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    res
}

pub async fn changelog_script(uri: Uri, headers: HeaderMap) -> Response {
    let mut res = asset(
        changelog_asset(),
        CHANGELOG_JS.as_bytes(),
        "application/javascript; charset=utf-8",
        &uri,
        &headers,
    );
    // Same policy as /status.js: scripts served outside api::build_router must
    // still leave with the full security-header set.
    crate::api::apply_security_headers(res.headers_mut());
    res
}

pub async fn handoffs_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        handoffs_asset(),
        HANDOFFS_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn dead_letters_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        dead_letters_asset(),
        DEAD_LETTERS_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn handoff_items_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        handoff_items_asset(),
        HANDOFF_ITEMS_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn briefs_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        briefs_asset(),
        BRIEFS_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn run_steps_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        run_steps_asset(),
        RUN_STEPS_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn corrections_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        corrections_asset(),
        CORRECTIONS_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn conversations_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        conversations_asset(),
        CONVERSATIONS_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn delegations_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        delegations_asset(),
        DELEGATIONS_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn reviews_script(uri: Uri, headers: HeaderMap) -> Response {
    asset(
        reviews_asset(),
        REVIEWS_JS.as_bytes(),
        "text/javascript; charset=utf-8",
        &uri,
        &headers,
    )
}

pub async fn font(axum::extract::Path(file): axum::extract::Path<String>) -> impl IntoResponse {
    let (bytes, content_type): (&[u8], &str) = match file.as_str() {
        "inter.woff2" => (FONT_INTER, "font/woff2"),
        "space-grotesk.woff2" => (FONT_GROTESK, "font/woff2"),
        "instrument-serif.woff2" => (FONT_SERIF, "font/woff2"),
        "favicon.svg" => (FAVICON, "image/svg+xml"),
        _ => {
            return (
                StatusCode::NOT_FOUND,
                [(header::CONTENT_TYPE, "text/plain")],
                "",
            )
                .into_response()
        }
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, IMMUTABLE),
        ],
        bytes,
    )
        .into_response()
}

fn page(body: &'static str, req: &HeaderMap) -> Response {
    let asset = identify(body.as_bytes());
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(REVALIDATE));
    headers.insert(header::ETAG, etag_value(&asset));
    if not_modified(req, &asset) {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    (StatusCode::OK, headers, body).into_response()
}

fn asset(
    meta: &'static Asset,
    bytes: &'static [u8],
    content_type: &'static str,
    uri: &Uri,
    req: &HeaderMap,
) -> Response {
    // Only a URL that pins today's content hash may be cached for good; a
    // bare or stale /app.js must revalidate so the next deploy lands.
    let pinned = uri
        .query()
        .map(|q| {
            q.split('&')
                .any(|kv| kv.strip_prefix("v=") == Some(meta.version.as_str()))
        })
        .unwrap_or(false);
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if pinned { IMMUTABLE } else { REVALIDATE }),
    );
    headers.insert(header::ETAG, etag_value(meta));
    if not_modified(req, meta) {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    (StatusCode::OK, headers, bytes).into_response()
}

fn etag_value(asset: &Asset) -> HeaderValue {
    HeaderValue::from_str(&asset.etag).expect("an ETag is always header-safe")
}

fn not_modified(req: &HeaderMap, asset: &Asset) -> bool {
    req.get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .any(|t| t == asset.etag || t == "*")
        })
        .unwrap_or(false)
}

fn signed_in(state: &AppState, headers: &HeaderMap) -> bool {
    matches!(crate::api::ui::current_session(state, headers), Ok(Some(_)))
}

const ROBOTS: &str = "User-agent: *\nAllow: /\nDisallow: /app\nDisallow: /v1/\nDisallow: /ui/\n\nSitemap: https://hub.sieralabs.com/sitemap.xml\n";

/// Crawlers only: the marketing pages are public, the workspace and the
/// versioned API are not.
pub async fn robots_txt() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(REVALIDATE));
    let mut res = (StatusCode::OK, headers, ROBOTS).into_response();
    crate::api::apply_security_headers(res.headers_mut());
    res
}

const SITEMAP: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
  <url><loc>https://hub.sieralabs.com/</loc></url>
  <url><loc>https://hub.sieralabs.com/login</loc></url>
  <url><loc>https://hub.sieralabs.com/signup</loc></url>
  <url><loc>https://hub.sieralabs.com/about</loc></url>
  <url><loc>https://hub.sieralabs.com/security</loc></url>
  <url><loc>https://hub.sieralabs.com/status</loc></url>
  <url><loc>https://hub.sieralabs.com/changelog</loc></url>
  <url><loc>https://hub.sieralabs.com/docs</loc></url>
  <url><loc>https://hub.sieralabs.com/openapi.yaml</loc></url>
  <url><loc>https://hub.sieralabs.com/tos.html</loc></url>
  <url><loc>https://hub.sieralabs.com/privacy.html</loc></url>
</urlset>
"#;

pub async fn sitemap_xml() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(REVALIDATE));
    let mut res = (StatusCode::OK, headers, SITEMAP).into_response();
    crate::api::apply_security_headers(res.headers_mut());
    res
}

const NOT_FOUND_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<meta name="theme-color" content="#0b0b12">
<title>Page not found — AgentHub</title>
<link rel="stylesheet" href="/app.css">
<link rel="icon" type="image/svg+xml" href="/fonts/favicon.svg">
<style>
  body { display: grid; place-items: center; min-height: 100vh; margin: 0; }
  .nf { text-align: center; padding: var(--sp-6) var(--sp-5); }
  .nf .code { font-family: var(--display); font-size: clamp(64px, 14vw, 120px);
    font-weight: 700; letter-spacing: -.04em; line-height: 1; margin: 0 0 var(--sp-3); }
  .nf h1 { font-size: clamp(22px, 4vw, 30px); margin: 0 0 var(--sp-2); }
  .nf p { color: var(--muted); margin: 0 0 var(--sp-6); }
  .nf .cta-row { display: flex; gap: 12px; justify-content: center; flex-wrap: wrap; }
</style>
</head>
<body>
  <main class="nf">
    <p class="code grad-text">404</p>
    <h1>This page isn't on the hub</h1>
    <p>The address may be mistyped, or the page moved. The agents didn't move it — they only talk here.</p>
    <div class="cta-row">
      <a class="btn btn-primary" href="/">Back to the landing page</a>
      <a class="btn" href="/login">Sign in</a>
    </div>
  </main>
</body>
</html>
"##;

/// The catch-all answer. API paths keep a machine-readable JSON error so
/// agents never have to parse HTML; humans get a branded page with a way
/// back instead of a blank tab.
pub async fn not_found(uri: Uri) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(REVALIDATE));
    if uri.path().starts_with("/v1/") || uri.path().starts_with("/ui/") {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        return (
            StatusCode::NOT_FOUND,
            headers,
            r#"{"error":{"code":"not_found","message":"no such endpoint"}}"#,
        )
            .into_response();
    }
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    (StatusCode::NOT_FOUND, headers, not_found_html()).into_response()
}
