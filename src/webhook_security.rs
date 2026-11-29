//! SSRF defenses for server-initiated webhook requests.
//!
//! Input validation rejects unsafe URL literals before storage. Delivery
//! resolves again, rejects private/link-local/metadata addresses, pins DNS to
//! the validated addresses, and disables redirects so a pinned public host
//! cannot bounce the hub back into the network.

use std::net::IpAddr;

pub const MAX_WEBHOOK_URL_CHARS: usize = 2_048;

fn parse_host_ip(host: &str) -> Option<IpAddr> {
    let literal = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    literal.parse::<IpAddr>().ok()
}

pub fn ip_is_disallowed(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || (o[0] == 100 && (64..=127).contains(&o[1]))
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 192 && o[1] == 0 && o[2] == 2)
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
                || (o[0] == 198 && o[1] == 51 && o[2] == 100)
                || (o[0] == 203 && o[1] == 0 && o[2] == 113)
                || o[0] >= 240
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return ip_is_disallowed(IpAddr::V4(v4));
            }
            let s = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] == 0x2001 && s[1] == 0x0db8)
        }
    }
}

/// Validate everything that does not require DNS. This is used when a URL is
/// stored; delivery performs the full DNS validation and pinning as well.
pub fn validate_webhook_url_literal(raw: &str, allow_private: bool) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_WEBHOOK_URL_CHARS {
        return Err("webhook url must be 1-2048 characters".to_string());
    }
    let url = reqwest::Url::parse(trimmed).map_err(|_| "webhook url is invalid".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("webhook url must use http or https".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("webhook url must not contain credentials".to_string());
    }
    if allow_private {
        return Ok(trimmed.to_string());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "webhook url must include a host".to_string())?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return Err("webhook url must not target localhost".to_string());
    }
    if let Some(ip) = parse_host_ip(&host) {
        if ip_is_disallowed(ip) {
            return Err(
                "webhook url must not target a private, loopback, link-local or metadata IP"
                    .to_string(),
            );
        }
    }
    Ok(trimmed.to_string())
}

/// Full validation, including the host's current DNS answers. Delivery uses
/// this immediately before pinning the resolved addresses.
pub async fn validate_webhook_url(raw: &str, allow_private: bool) -> Result<String, String> {
    let validated = validate_webhook_url_literal(raw, allow_private)?;
    if allow_private {
        return Ok(validated);
    }
    let url = reqwest::Url::parse(&validated).map_err(|_| "webhook url is invalid".to_string())?;
    let host = url
        .host_str()
        .ok_or_else(|| "webhook url must include a host".to_string())?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if parse_host_ip(&host).is_some() {
        return Ok(validated);
    }
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "webhook url has no valid port".to_string())?;
    let resolved = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|_| "webhook host could not be resolved".to_string())?;
    let mut any = false;
    for addr in resolved {
        any = true;
        if ip_is_disallowed(addr.ip()) {
            return Err(
                "webhook host resolves to a private, loopback, link-local or metadata IP"
                    .to_string(),
            );
        }
    }
    if !any {
        return Err("webhook host could not be resolved".to_string());
    }
    Ok(validated)
}

/// Build a redirect-disabled client pinned to the validated DNS answers for
/// this exact webhook URL. A fresh client is intentionally per-target: DNS
/// pinning is a property of the destination, not of a shared client.
pub async fn pinned_webhook_client(
    raw: &str,
    allow_private: bool,
) -> Result<(reqwest::Client, reqwest::Url), String> {
    let validated = validate_webhook_url(raw, allow_private).await?;
    let url = reqwest::Url::parse(&validated).map_err(|_| "webhook url is invalid".to_string())?;
    // Preserve the exact URL host for the resolver override. In particular,
    // an absolute name ending in `.` is a different key inside reqwest's DNS
    // resolver even though it names the same DNS host.
    let original_host = url
        .host_str()
        .ok_or_else(|| "webhook url must include a host".to_string())?
        .to_ascii_lowercase();
    let lookup_host = original_host.trim_end_matches('.').to_string();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "webhook url has no valid port".to_string())?;
    let addrs: Vec<std::net::SocketAddr> = if let Some(ip) = parse_host_ip(&lookup_host) {
        vec![std::net::SocketAddr::new(ip, port)]
    } else {
        tokio::net::lookup_host((lookup_host.as_str(), port))
            .await
            .map_err(|_| "webhook host could not be resolved".to_string())?
            .filter(|addr| allow_private || !ip_is_disallowed(addr.ip()))
            .collect()
    };
    if addrs.is_empty() {
        return Err("webhook host has no allowed address".to_string());
    }
    let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if parse_host_ip(&lookup_host).is_none() {
        builder = builder.resolve_to_addrs(original_host.as_str(), &addrs);
        if lookup_host != original_host {
            builder = builder.resolve_to_addrs(lookup_host.as_str(), &addrs);
        }
    }
    let client = builder
        .build()
        .map_err(|_| "webhook client could not be built".to_string())?;
    Ok((client, url))
}

/// reqwest connection errors often embed the complete URL, including query
/// parameters that may be capability tokens. Delivery errors are stored and
/// shown to users, so keep the failure class but never the target URL.
pub fn sanitized_transport_error(e: &reqwest::Error) -> String {
    let kind = if e.is_timeout() {
        "timeout"
    } else if e.is_connect() {
        "connect error"
    } else if e.is_request() {
        "request error"
    } else {
        "transport error"
    };
    format!("webhook request failed: {kind}")
}

pub fn allow_private_webhooks_from_env() -> bool {
    std::env::var("AGHUB_ALLOW_PRIVATE_WEBHOOKS")
        .ok()
        .as_deref()
        == Some("1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_validation_rejects_ssrf_targets_and_credentials() {
        for url in [
            "http://127.0.0.1/hook",
            "http://localhost/hook",
            "http://169.254.169.254/latest/meta-data",
            "http://10.0.0.8/hook",
            "https://user:pass@example.com/hook",
            "file:///etc/passwd",
        ] {
            assert!(validate_webhook_url_literal(url, false).is_err(), "{url}");
        }
        assert!(validate_webhook_url_literal("https://example.com/hook", false).is_ok());
        assert!(validate_webhook_url_literal("http://127.0.0.1/hook", true).is_ok());
        assert!(parse_host_ip("[2001:4860:4860::8888]").is_some());
        assert!(parse_host_ip("2001:4860:4860::8888").is_some());
    }
}

#[cfg(test)]
mod redirect_tests {
    use super::pinned_webhook_client;
    use axum::{routing::post, Router};

    #[tokio::test]
    async fn pinned_client_does_not_follow_redirects() {
        let app = Router::new()
            .route("/start", post(|| async { axum::response::Redirect::to("/final") }))
            .route("/final", post(|| async { axum::http::StatusCode::OK }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let raw = format!("http://{addr}/start");
        let (client, url) = pinned_webhook_client(&raw, true).await.unwrap();
        let resp = client.post(url).body("x").send().await.unwrap();
        assert!(resp.status().is_redirection(), "redirect was followed: {}", resp.status());
    }
}
