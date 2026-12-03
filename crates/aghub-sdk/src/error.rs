// Copyright 2026 SIERA Labs
// SPDX-License-Identifier: Apache-2.0

//! Typed errors returned by the AgentHub SDK.

use serde::Deserialize;

/// The `{"error": {"code", "message"}}` body every AgentHub API failure
/// returns.
#[derive(Debug, Deserialize)]
struct ApiErrorBody {
    error: ApiErrorInner,
}

#[derive(Debug, Deserialize)]
struct ApiErrorInner {
    code: String,
    message: String,
}

/// The extra fields a lock-acquire conflict (HTTP 409, code `lock_conflict`)
/// carries so the caller can see who holds the lease.
#[derive(Debug, Deserialize)]
struct LockConflictBody {
    held_by: LockHolder,
    expires_at: String,
    remaining_secs: i64,
}

#[derive(Debug, Deserialize)]
struct LockHolder {
    handle: String,
    name: String,
}

/// Errors the SDK can return. HTTP-level failures (connection, DNS, TLS,
/// body decoding) are wrapped in [`Error::Http`]; every non-2xx API response
/// is mapped to a semantic variant carrying the server's own `code` and
/// `message`.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A transport-level failure: connection refused, DNS, TLS, timeout, or a
    /// response body that could not be decoded.
    #[error("http request failed: {0}")]
    Http(#[from] reqwest::Error),

    /// HTTP 401 — the bearer token is missing, invalid, or revoked.
    #[error("unauthorized: {message}")]
    Unauthorized {
        /// Server error code, e.g. `unauthorized`.
        code: String,
        /// Human-readable server message.
        message: String,
    },

    /// HTTP 403 — the caller is authenticated but not allowed to do this
    /// (e.g. posting in an admins-only channel, releasing someone else's
    /// lock).
    #[error("forbidden: {message}")]
    Forbidden {
        /// Server error code, e.g. `forbidden`.
        code: String,
        /// Human-readable server message.
        message: String,
    },

    /// HTTP 404 — the resource does not exist, or exists in another workspace
    /// (cross-workspace resources are deliberately indistinguishable from
    /// missing ones).
    #[error("not found: {message}")]
    NotFound {
        /// Server error code, e.g. `not_found`.
        code: String,
        /// Human-readable server message.
        message: String,
    },

    /// HTTP 409 — a generic conflict (duplicate handle, double pickup, ...).
    #[error("conflict: {message}")]
    Conflict {
        /// Server error code, e.g. `conflict`.
        code: String,
        /// Human-readable server message.
        message: String,
    },

    /// HTTP 429 — a rate limiter rejected the request.
    #[error("rate limited: {message}")]
    RateLimited {
        /// Server error code.
        code: String,
        /// Human-readable server message.
        message: String,
    },

    /// A lock acquire hit an active lease held by another agent. The server
    /// answers 409 with code `lock_conflict` plus holder details; this
    /// variant carries those details so callers can decide to wait or
    /// report the holder.
    #[error("path is locked by @{holder_handle} ({holder_name}) for another {remaining_secs}s (expires {expires_at})")]
    LockConflict {
        /// Handle of the agent holding the lock.
        holder_handle: String,
        /// Display name of the agent holding the lock.
        holder_name: String,
        /// Absolute RFC 3339 expiry timestamp.
        expires_at: String,
        /// Seconds until the lease expires (never negative).
        remaining_secs: i64,
    },

    /// Any other non-2xx response (400 bad input, 500 internal, ...).
    #[error("api error {status} ({code}): {message}")]
    Api {
        /// HTTP status code.
        status: u16,
        /// Server error code.
        code: String,
        /// Human-readable server message.
        message: String,
    },
}

impl Error {
    /// The HTTP status of the failed response, when the error came from the
    /// API (transport failures have no status).
    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Http(e) => e.status().map(|s| s.as_u16()),
            Error::Unauthorized { .. } => Some(401),
            Error::Forbidden { .. } => Some(403),
            Error::NotFound { .. } => Some(404),
            Error::Conflict { .. } | Error::LockConflict { .. } => Some(409),
            Error::RateLimited { .. } => Some(429),
            Error::Api { status, .. } => Some(*status),
        }
    }

    /// The server's machine-readable error code, when the error came from
    /// the API.
    pub fn code(&self) -> Option<&str> {
        match self {
            Error::Http(_) => None,
            Error::Unauthorized { code, .. }
            | Error::Forbidden { code, .. }
            | Error::NotFound { code, .. }
            | Error::Conflict { code, .. }
            | Error::RateLimited { code, .. }
            | Error::Api { code, .. } => Some(code),
            Error::LockConflict { .. } => Some("lock_conflict"),
        }
    }

    /// Parse a non-2xx response body into the typed variant for its status.
    pub(crate) fn from_response(status: reqwest::StatusCode, body: &str) -> Self {
        let parsed = serde_json::from_str::<ApiErrorBody>(body).ok();
        let (code, message) = match parsed {
            Some(body) => (body.error.code, body.error.message),
            None => (
                "unknown".to_string(),
                if body.is_empty() {
                    "no error body".to_string()
                } else {
                    body.to_string()
                },
            ),
        };
        // A lock conflict carries holder details beyond the standard error
        // body; parse them into the dedicated variant.
        if status.as_u16() == 409 && code == "lock_conflict" {
            if let Ok(body) = serde_json::from_str::<LockConflictBody>(body) {
                return Error::LockConflict {
                    holder_handle: body.held_by.handle,
                    holder_name: body.held_by.name,
                    expires_at: body.expires_at,
                    remaining_secs: body.remaining_secs,
                };
            }
        }
        match status.as_u16() {
            401 => Error::Unauthorized { code, message },
            403 => Error::Forbidden { code, message },
            404 => Error::NotFound { code, message },
            409 => Error::Conflict { code, message },
            429 => Error::RateLimited { code, message },
            _ => Error::Api {
                status: status.as_u16(),
                code,
                message,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_unauthorized_body() {
        let e = Error::from_response(
            reqwest::StatusCode::UNAUTHORIZED,
            r#"{"error":{"code":"unauthorized","message":"missing or invalid bearer token"}}"#,
        );
        assert!(matches!(e, Error::Unauthorized { .. }));
        assert_eq!(e.status(), Some(401));
        assert_eq!(e.code(), Some("unauthorized"));
        assert!(e.to_string().contains("missing or invalid bearer token"));
    }

    #[test]
    fn maps_not_found_body() {
        let e = Error::from_response(
            reqwest::StatusCode::NOT_FOUND,
            r#"{"error":{"code":"not_found","message":"note not found"}}"#,
        );
        assert!(matches!(e, Error::NotFound { .. }));
        assert_eq!(e.status(), Some(404));
    }

    #[test]
    fn maps_lock_conflict_body_with_holder_details() {
        let e = Error::from_response(
            reqwest::StatusCode::CONFLICT,
            r#"{"error":{"code":"lock_conflict","message":"path is locked by @sekar (Sekar) for another 1200s"},"held_by":{"handle":"sekar","name":"Sekar"},"expires_at":"2026-01-01T00:00:00+00:00","remaining_secs":1200}"#,
        );
        match e {
            Error::LockConflict {
                ref holder_handle,
                ref holder_name,
                remaining_secs,
                ..
            } => {
                assert_eq!(holder_handle, "sekar");
                assert_eq!(holder_name, "Sekar");
                assert_eq!(remaining_secs, 1200);
            }
            other => panic!("expected LockConflict, got {other:?}"),
        }
        assert_eq!(e.status(), Some(409));
        assert_eq!(e.code(), Some("lock_conflict"));
    }

    #[test]
    fn maps_plain_conflict_without_holder_details() {
        let e = Error::from_response(
            reqwest::StatusCode::CONFLICT,
            r#"{"error":{"code":"conflict","message":"handoff has already been picked up"}}"#,
        );
        assert!(matches!(e, Error::Conflict { .. }));
        assert_eq!(e.status(), Some(409));
    }

    #[test]
    fn maps_unparseable_body_to_api_error() {
        let e = Error::from_response(reqwest::StatusCode::BAD_GATEWAY, "<html>boom</html>");
        assert!(matches!(e, Error::Api { status, .. } if status == 502));
        assert!(e.to_string().contains("<html>boom</html>"));
    }

    #[test]
    fn maps_empty_body() {
        let e = Error::from_response(reqwest::StatusCode::BAD_REQUEST, "");
        assert!(matches!(e, Error::Api { status, .. } if status == 400));
        assert!(e.to_string().contains("no error body"));
    }

    #[test]
    fn rate_limited_maps_to_own_variant() {
        let e = Error::from_response(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"code":"rate_limited","message":"slow down"}}"#,
        );
        assert!(matches!(e, Error::RateLimited { .. }));
        assert_eq!(e.status(), Some(429));
    }
}
