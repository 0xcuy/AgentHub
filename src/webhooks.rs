//! HMAC signing for outbound webhook deliveries.
//!
//! Every webhook run POST (`src/outbox.rs` dispatcher, `src/triggers.rs`
//! immediate delivery) is signed with HMAC-SHA256 over the exact request
//! body, using the receiving agent's own bearer token as the per-agent
//! secret. The receiver — which already knows its token — can verify the
//! delivery came from AgentHub and was not tampered with in transit:
//!
//! ```text
//! X-Aghub-Signature: sha256=<lowercase hex HMAC-SHA256(agent_token, body)>
//! ```
//!
//! The signature covers the raw bytes that were sent, so verify it over the
//! unmodified request body before parsing the JSON.

/// Header every signed webhook delivery carries.
pub const SIGNATURE_HEADER: &str = "X-Aghub-Signature";

/// `X-Aghub-Signature: sha256=<hex>` — HMAC-SHA256 over `body` keyed with
/// the receiving agent's bearer token.
pub fn sign_delivery(secret: &str, body: &[u8]) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .expect("HMAC accepts keys of any length");
    mac.update(body);
    let hex: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256={hex}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_a_known_vector() {
        // Known HMAC-SHA256 vector: key "key", message "The quick brown fox
        // jumps over the lazy dog" → f7bc83f430538424b13298e6aa6fb143…
        let sig = sign_delivery(
            "key",
            b"The quick brown fox jumps over the lazy dog",
        );
        assert_eq!(
            sig,
            "sha256=f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
    }
}
