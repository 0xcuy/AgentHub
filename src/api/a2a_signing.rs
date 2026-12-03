//! A2A v1.0 signed Agent Cards.
//!
//! A2A specification sections 8.4.1-8.4.3: an Agent Card MAY carry a
//! `signatures` array of `AgentCardSignature` objects, each a flattened JSON
//! Web Signature (RFC 7515) whose payload is the card canonicalized with the
//! JSON Canonicalization Scheme (RFC 8785) after Protocol Buffer field
//! presence rules are applied. A receiver verifies a card by recomputing
//! that canonical form and checking the signature against the public key
//! named by the `kid` header (discoverable via the `jku` JWKS URL).
//!
//! The hub signs with Ed25519 (JOSE `alg: EdDSA`) using `ring`; the key never
//! leaves the process: the 32-byte seed comes from `AGHUB_CARD_SIGNING_KEY`,
//! or from a 0600 key file outside the database
//! (`AGHUB_CARD_SIGNING_KEY_FILE`, default `<AGHUB_DB>.a2a-card.key`),
//! mirroring the trust-ledger key scheme. The public key is published as a
//! JWKS at `GET /v1/a2a/jwks.json` so any A2A receiver can verify cards.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// Path of the public JWKS endpoint, relative to the public base URL.
pub const JWKS_PATH: &str = "/v1/a2a/jwks.json";

/// JOSE algorithm identifier for Ed25519 signatures (RFC 8037).
const ALG_EDDSA: &str = "EdDSA";
const SEED_HEX_LEN: usize = 64;
/// Maximum object or array nesting accepted while canonicalizing a card,
/// so the recursive walk cannot exhaust the stack on hostile input.
const MAX_CANON_DEPTH: usize = 128;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn b64url_encode(bytes: &[u8]) -> String {
    B64URL.encode(bytes)
}

fn b64url_decode(raw: &str) -> Result<Vec<u8>, String> {
    B64URL
        .decode(raw)
        .map_err(|e| format!("invalid base64url: {e}"))
}

/// Stable key id for the JWKS `kid` header: a fingerprint of the public key.
fn kid_of_public_key(public: &[u8]) -> String {
    let digest = Sha256::digest(public);
    format!("a2a-{}", hex(&digest[..8]))
}

/// Hub signing key for A2A agent cards. Cheap to clone; the 32-byte seed and
/// the derived public key are shared through `Arc`s and never serialized,
/// logged, or exposed through an API.
#[derive(Clone)]
pub struct CardSigningKey {
    seed: Arc<[u8; 32]>,
    public: Arc<[u8; 32]>,
    source: &'static str,
}

impl CardSigningKey {
    fn from_seed(seed: [u8; 32], source: &'static str) -> Self {
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed).expect("valid Ed25519 seed");
        let public: [u8; 32] = pair
            .public_key()
            .as_ref()
            .try_into()
            .expect("Ed25519 public key");
        Self {
            seed: Arc::new(seed),
            public: Arc::new(public),
            source,
        }
    }

    /// Random in-process key; used when no key is configured (tests).
    pub fn ephemeral() -> Self {
        Self::from_seed(random_seed(), "ephemeral")
    }

    pub fn source(&self) -> &'static str {
        self.source
    }

    /// Stable `kid` for this key's JWKS entry and JWS headers.
    pub fn key_id(&self) -> String {
        kid_of_public_key(&self.public[..])
    }

    fn sign_raw(&self, message: &[u8]) -> Vec<u8> {
        let pair = Ed25519KeyPair::from_seed_unchecked(&self.seed[..]).expect("valid Ed25519 seed");
        pair.sign(message).as_ref().to_vec()
    }

    fn env_seed() -> Result<Option<[u8; 32]>, String> {
        match std::env::var("AGHUB_CARD_SIGNING_KEY") {
            Ok(raw) if !raw.trim().is_empty() => {
                let raw = raw.trim();
                if raw.len() != SEED_HEX_LEN || !raw.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(format!(
                        "AGHUB_CARD_SIGNING_KEY must be exactly {SEED_HEX_LEN} hex characters"
                    ));
                }
                let mut seed = [0u8; 32];
                for (i, byte) in seed.iter_mut().enumerate() {
                    *byte = u8::from_str_radix(&raw[i * 2..i * 2 + 2], 16)
                        .expect("length and hex digits checked above");
                }
                Ok(Some(seed))
            }
            _ => Ok(None),
        }
    }

    /// Key file `load` reads when `AGHUB_CARD_SIGNING_KEY` is unset.
    pub fn key_file_path(db_path: &str) -> String {
        std::env::var("AGHUB_CARD_SIGNING_KEY_FILE")
            .ok()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| format!("{db_path}.a2a-card.key"))
    }

    /// `AGHUB_CARD_SIGNING_KEY` when set, otherwise an ephemeral key.
    pub fn from_env_or_ephemeral() -> Self {
        match Self::env_seed() {
            Ok(Some(seed)) => Self::from_seed(seed, "env"),
            Ok(None) => Self::ephemeral(),
            Err(e) => {
                tracing::warn!(error = %e, "ignoring invalid card signing key; using an ephemeral key");
                Self::ephemeral()
            }
        }
    }

    /// Server startup: env key, else read or create the key file. A missing
    /// file is not an error (unlike the ledger key): card signatures are
    /// computed on the fly and no persisted signature depends on the old
    /// key, so a fresh key merely rotates the published `kid`.
    pub fn load(db_path: &str) -> Result<Self, String> {
        if let Some(seed) = Self::env_seed()? {
            return Ok(Self::from_seed(seed, "env"));
        }
        let path_buf = Self::key_file_path(db_path);
        let path = std::path::Path::new(&path_buf);
        if path.exists() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(path)
                    .map_err(|e| e.to_string())?
                    .permissions()
                    .mode();
                if mode & 0o077 != 0 {
                    tracing::warn!(path = %path.display(), "card signing key file is readable by group/other; chmod 600 it");
                }
            }
            let raw = std::fs::read_to_string(path)
                .map_err(|e| format!("read card signing key file: {e}"))?;
            let seed = parse_seed_hex(raw.trim())?;
            return Ok(Self::from_seed(seed, "file"));
        }
        let seed = random_seed();
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        use std::io::Write;
        let mut f = opts
            .open(path)
            .map_err(|e| format!("create card signing key file: {e}"))?;
        f.write_all(hex(&seed).as_bytes())
            .map_err(|e| format!("write card signing key file: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("sync card signing key file: {e}"))?;
        tracing::info!(path = %path.display(), "created A2A card signing key file");
        Ok(Self::from_seed(seed, "file"))
    }

    /// The public JWKS document served at `JWKS_PATH`. Publishes only the
    /// Ed25519 verification key, its `kid`, and the JOSE algorithm.
    pub fn jwks(&self) -> Value {
        json!({
            "keys": [{
                "kty": "OKP",
                "crv": "Ed25519",
                "x": b64url_encode(&self.public[..]),
                "kid": self.key_id(),
                "alg": ALG_EDDSA,
                "use": "sig",
            }]
        })
    }

    /// Sign a card and return the `AgentCardSignature` object (A2A spec
    /// section 8.4.2): a flattened JWS over the card's canonical payload,
    /// with the protected header carrying `alg`, `typ`, `kid`, and the `jku`
    /// JWKS URL a receiver uses to fetch the public key.
    pub fn sign_card(&self, card: &Value, base_url: &str) -> Value {
        let payload_b64 = b64url_encode(&canonical_card_payload(card));
        let protected = json!({
            "alg": ALG_EDDSA,
            "typ": "JOSE",
            "kid": self.key_id(),
            "jku": format!("{base_url}{JWKS_PATH}"),
        });
        let protected_b64 = b64url_encode(
            serde_json::to_string(&protected)
                .expect("JWS protected header serializes")
                .as_bytes(),
        );
        let signature = self.sign_raw(format!("{protected_b64}.{payload_b64}").as_bytes());
        json!({
            "protected": protected_b64,
            "signature": b64url_encode(&signature),
        })
    }
}

fn random_seed() -> [u8; 32] {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut seed = [0u8; 32];
    SystemRandom::new()
        .fill(&mut seed)
        .expect("system entropy is available");
    seed
}

fn parse_seed_hex(raw: &str) -> Result<[u8; 32], String> {
    if raw.len() != SEED_HEX_LEN || !raw.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "card signing key file must hold exactly {SEED_HEX_LEN} hex characters"
        ));
    }
    let mut seed = [0u8; 32];
    for (i, byte) in seed.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&raw[i * 2..i * 2 + 2], 16).map_err(|e| e.to_string())?;
    }
    Ok(seed)
}

/// Verify a card's `signatures` against a raw 32-byte Ed25519 public key
/// (A2A spec section 8.4.3). Recomputes the canonical payload from the card
/// as received, so any tampering with a signed field breaks verification.
/// Succeeds when at least one signature entry verifies.
pub fn verify_card_signature(card: &Value, public_key: &[u8]) -> Result<(), String> {
    let signatures = card
        .get("signatures")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "card has no signatures".to_string())?;
    let payload_b64 = b64url_encode(&canonical_card_payload(card));
    let expected_kid = kid_of_public_key(public_key);
    let mut last_error = String::new();
    for entry in signatures {
        match verify_signature_entry(entry, &payload_b64, public_key, &expected_kid) {
            Ok(()) => return Ok(()),
            Err(e) => last_error = e,
        }
    }
    Err(format!("no valid agent card signature: {last_error}"))
}

fn verify_signature_entry(
    entry: &Value,
    payload_b64: &str,
    public_key: &[u8],
    expected_kid: &str,
) -> Result<(), String> {
    let protected = entry
        .get("protected")
        .and_then(Value::as_str)
        .ok_or_else(|| "signature entry has no protected header".to_string())?;
    let signature = b64url_decode(
        entry
            .get("signature")
            .and_then(Value::as_str)
            .ok_or_else(|| "signature entry has no signature".to_string())?,
    )?;
    let header: Value = serde_json::from_slice(&b64url_decode(protected)?)
        .map_err(|e| format!("protected header is not valid JSON: {e}"))?;
    if header.get("alg").and_then(Value::as_str) != Some(ALG_EDDSA) {
        return Err("unsupported signature algorithm".to_string());
    }
    if header.get("kid").and_then(Value::as_str) != Some(expected_kid) {
        return Err("signature kid does not match the verification key".to_string());
    }
    let verifier = UnparsedPublicKey::new(&ring::signature::ED25519, public_key);
    verifier
        .verify(format!("{protected}.{payload_b64}").as_bytes(), &signature)
        .map_err(|_| "signature mismatch".to_string())
}

/// Canonical signed payload of a card (A2A spec section 8.4.1): the card is
/// projected onto the A2A v1.0 AgentCard fields, the `signatures` field is
/// excluded, empty values are stripped per Protocol Buffer presence
/// semantics, and the result is serialized with JCS (RFC 8785).
///
/// The projection mirrors the official A2A SDKs, which round-trip a received
/// card through the v1.0 schema before verifying: fields outside the schema
/// (this hub's legacy `url`, `authentication`, and `metadata` card fields)
/// and schema fields left at their Protocol Buffer defaults are not part of
/// the signed form. The signature therefore covers exactly the standardized
/// card fields a cross-implementation receiver reconstructs.
pub fn canonical_card_payload(card: &Value) -> Vec<u8> {
    let projected = project_card(card);
    match strip_empty(&projected, 0) {
        Some(value) => jcs_serialize(&value, 0).into_bytes(),
        None => b"{}".to_vec(),
    }
}

fn string_of(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(ecmascript_number(n)),
        _ => None,
    }
}

fn copy_string(out: &mut Map<String, Value>, card: &Value, key: &str) {
    if let Some(s) = card.get(key).and_then(string_of) {
        if !s.is_empty() {
            out.insert(key.to_string(), Value::String(s));
        }
    }
}

fn copy_bool(out: &mut Map<String, Value>, card: &Value, key: &str) {
    if let Some(b) = card.get(key).and_then(Value::as_bool) {
        out.insert(key.to_string(), Value::Bool(b));
    }
}

fn string_array(value: &Value) -> Value {
    match value
        .as_array()
        .map(|entries| entries.iter().filter_map(string_of).collect::<Vec<_>>())
    {
        Some(list) => Value::Array(list.into_iter().map(Value::String).collect()),
        None => Value::Array(Vec::new()),
    }
}

fn copy_string_array(out: &mut Map<String, Value>, card: &Value, key: &str) {
    if let Some(list) = card.get(key) {
        out.insert(key.to_string(), string_array(list));
    }
}

/// Projection of an AgentSkill: the schema's string and string-array fields
/// survive; unknown fields are dropped exactly as a schema-aware receiver
/// drops them when reconstructing the canonical form. `securityRequirements`
/// (a plain repeated field in the v1.0 proto) passes through verbatim when
/// present so a verifier that retains it reconstructs the same bytes.
fn project_skill(skill: &Value) -> Value {
    let mut out = Map::new();
    for key in ["id", "name", "description"] {
        copy_string(&mut out, skill, key);
    }
    for key in ["tags", "examples", "inputModes", "outputModes"] {
        copy_string_array(&mut out, skill, key);
    }
    if let Some(reqs) = skill
        .get("securityRequirements")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        out.insert(
            "securityRequirements".to_string(),
            Value::Array(reqs.clone()),
        );
    }
    Value::Object(out)
}

/// Projection of AgentCapabilities: the schema's optional booleans survive
/// even when `false` (they were explicitly set), while `extensions` and any
/// fields outside the schema (this hub's `stateTransitionHistory`) do not.
fn project_capabilities(caps: &Value) -> Value {
    let mut out = Map::new();
    for key in ["streaming", "pushNotifications", "extendedAgentCard"] {
        copy_bool(&mut out, caps, key);
    }
    if let Some(extensions) = caps.get("extensions").and_then(Value::as_array) {
        let projected: Vec<Value> = extensions
            .iter()
            .filter_map(|ext| ext.as_object().map(|_| ext))
            .map(|ext| {
                let mut e = Map::new();
                for key in ["uri", "description"] {
                    copy_string(&mut e, ext, key);
                }
                if ext.get("required").and_then(Value::as_bool) == Some(true) {
                    e.insert("required".to_string(), Value::Bool(true));
                }
                if let Some(params) = ext.get("params").filter(|p| p.is_object()) {
                    e.insert("params".to_string(), params.clone());
                }
                Value::Object(e)
            })
            .collect();
        out.insert("extensions".to_string(), Value::Array(projected));
    }
    Value::Object(out)
}

/// Projection of an AgentCard onto the A2A v1.0 schema. The `signatures`
/// field is intentionally not copied, and fields the hub does not emit
/// (`securitySchemes`, `securityRequirements`) are not part of the signed
/// form. Fields with simple schema shapes (`supportedInterfaces`,
/// `provider`, `capabilities`, `skills`) pass through the same projection
/// rules when present.
fn project_card(card: &Value) -> Value {
    let mut out = Map::new();
    for key in [
        "name",
        "description",
        "version",
        "documentationUrl",
        "iconUrl",
    ] {
        copy_string(&mut out, card, key);
    }
    if let Some(interfaces) = card.get("supportedInterfaces").and_then(Value::as_array) {
        let projected: Vec<Value> = interfaces
            .iter()
            .map(|iface| {
                let mut i = Map::new();
                for key in ["url", "protocolBinding", "tenant", "protocolVersion"] {
                    copy_string(&mut i, iface, key);
                }
                Value::Object(i)
            })
            .collect();
        out.insert("supportedInterfaces".to_string(), Value::Array(projected));
    }
    if let Some(provider) = card.get("provider").filter(|p| p.is_object()) {
        let mut p = Map::new();
        for key in ["organization", "url"] {
            copy_string(&mut p, provider, key);
        }
        out.insert("provider".to_string(), Value::Object(p));
    }
    if let Some(caps) = card.get("capabilities").filter(|c| c.is_object()) {
        out.insert("capabilities".to_string(), project_capabilities(caps));
    }
    for key in ["defaultInputModes", "defaultOutputModes"] {
        copy_string_array(&mut out, card, key);
    }
    if let Some(skills) = card.get("skills").and_then(Value::as_array) {
        let projected: Vec<Value> = skills
            .iter()
            .filter_map(|skill| skill.as_object().map(|_| skill))
            .map(project_skill)
            .collect();
        out.insert("skills".to_string(), Value::Array(projected));
    }
    // Plain (implicit-presence) security fields pass through verbatim when
    // set, the same way a schema-aware receiver retains them.
    if let Some(schemes) = card
        .get("securitySchemes")
        .filter(|s| s.as_object().is_some_and(|m| !m.is_empty()))
    {
        out.insert("securitySchemes".to_string(), schemes.clone());
    }
    if let Some(reqs) = card
        .get("securityRequirements")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        out.insert(
            "securityRequirements".to_string(),
            Value::Array(reqs.clone()),
        );
    }
    Value::Object(out)
}

/// Recursively strip values a canonical card omits: nulls, empty strings,
/// empty arrays, and empty objects (mirroring the official SDK's
/// canonicalizer). Scalars — including `false` and `0` — survive.
fn strip_empty(value: &Value, depth: usize) -> Option<Value> {
    if depth > MAX_CANON_DEPTH {
        return None;
    }
    match value {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::Array(entries) => {
            let kept: Vec<Value> = entries
                .iter()
                .filter_map(|v| strip_empty(v, depth + 1))
                .collect();
            if kept.is_empty() {
                None
            } else {
                Some(Value::Array(kept))
            }
        }
        Value::Object(entries) => {
            let kept: Map<String, Value> = entries
                .iter()
                .filter_map(|(k, v)| strip_empty(v, depth + 1).map(|v| (k.clone(), v)))
                .collect();
            if kept.is_empty() {
                None
            } else {
                Some(Value::Object(kept))
            }
        }
        other => Some(other.clone()),
    }
}

/// JCS (RFC 8785) serialization: object properties sorted by their UTF-16
/// code units, no insignificant whitespace, numbers in ECMAScript
/// `Number::toString` form, strings escaped per JSON with non-ASCII
/// characters emitted as-is.
fn jcs_serialize(value: &Value, depth: usize) -> String {
    if depth > MAX_CANON_DEPTH {
        return String::new();
    }
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        Value::Number(n) => ecmascript_number(n),
        Value::String(s) => serde_json::to_string(s).expect("string serializes"),
        Value::Array(entries) => {
            let items: Vec<String> = entries
                .iter()
                .map(|v| jcs_serialize(v, depth + 1))
                .collect();
            format!("[{}]", items.join(","))
        }
        Value::Object(entries) => {
            let mut keys: Vec<&String> = entries.keys().collect();
            keys.sort_by(|a, b| utf16_cmp(a, b));
            let items: Vec<String> = keys
                .iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k.as_str()).expect("key serializes"),
                        jcs_serialize(&entries[k.as_str()], depth + 1)
                    )
                })
                .collect();
            format!("{{{}}}", items.join(","))
        }
    }
}

/// Lexicographic ordering of strings by UTF-16 code units (RFC 8785
/// section 3.2.3), which differs from Rust's byte-wise `str` ordering for
/// keys containing non-BMP characters.
fn utf16_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut a = a.encode_utf16();
    let mut b = b.encode_utf16();
    loop {
        match (a.next(), b.next()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) if x == y => continue,
            (Some(x), Some(y)) => return x.cmp(&y),
        }
    }
}

/// ECMAScript `Number::toString` for a JSON number (RFC 8785 section
/// 3.2.2.3): integers print without a fraction part, values with magnitude
/// `>= 1e21` or `< 1e-6` use exponent notation, and values beyond the f64
/// precision JS parsers see are printed as their closest double.
fn ecmascript_number(n: &serde_json::Number) -> String {
    // Every JSON number a JS implementation parses becomes an f64, so the
    // canonical form follows the double even for oversized integers.
    let x = n.as_f64().unwrap_or(0.0);
    if x == 0.0 {
        return "0".to_string();
    }
    let negative = x < 0.0;
    let mut buf = ryu::Buffer::new();
    let printed = buf.format(x.abs());
    let (mantissa, exp10) = match printed.split_once('e') {
        Some((m, e)) => (m, e.parse::<i32>().unwrap_or(0)),
        None => (printed, 0),
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let after_dot = mantissa
        .find('.')
        .map(|i| mantissa.len() - i - 1)
        .unwrap_or(0) as i32;
    // Shortest round-trip digits with trailing zeros removed, positioned per
    // the ECMAScript algorithm: value = s * 10^(n - k), k = digit count.
    let trimmed = digits.trim_end_matches('0');
    let k = trimmed.len() as i32;
    let trailing = (digits.len() - trimmed.len()) as i32;
    let n = exp10 - after_dot + trailing + k;
    let body = if k <= n && n <= 21 {
        format!("{trimmed}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &trimmed[..n as usize], &trimmed[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{trimmed}", "0".repeat((-n) as usize))
    } else {
        let significand = if k == 1 {
            trimmed.to_string()
        } else {
            format!("{}.{}", &trimmed[..1], &trimmed[1..])
        };
        let e = n - 1;
        format!(
            "{significand}e{}{}",
            if e >= 0 { "+" } else { "-" },
            e.abs()
        )
    };
    if negative {
        format!("-{body}")
    } else {
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn signed_card(key: &CardSigningKey, card: Value) -> Value {
        let mut card = card;
        let signature = key.sign_card(&card, "https://hub.example.com");
        card["signatures"] = json!([signature]);
        card
    }

    #[test]
    fn jcs_sorts_keys_by_utf16_code_units() {
        // U+10000 (UTF-16 D800 DC00) sorts before U+E000 (UTF-16 E000),
        // while UTF-8 byte order would put them the other way around.
        let value = json!({ "\u{10000}": 1, "\u{e000}": 2 });
        assert_eq!(jcs_serialize(&value, 0), "{\"\u{10000}\":1,\"\u{e000}\":2}");
    }

    #[test]
    fn jcs_formats_numbers_like_ecmascript() {
        let cases: &[(Value, &str)] = &[
            (json!(1), "1"),
            (json!(-1), "-1"),
            (json!(1.0), "1"),
            (json!(100.0), "100"),
            (json!(2.5), "2.5"),
            (json!(0.1), "0.1"),
            (json!(1e21), "1e+21"),
            (json!(1e20), "100000000000000000000"),
            (json!(1e-7), "1e-7"),
            (json!(1e-6), "0.000001"),
            (json!(1.2345678901234568e20), "123456789012345680000"),
            (json!(9007199254740992i64), "9007199254740992"),
            (json!(3.14e300), "3.14e+300"),
            (json!(5e-324), "5e-324"),
        ];
        for (value, expected) in cases {
            assert_eq!(&jcs_serialize(value, 0), expected, "case {value}");
        }
    }

    #[test]
    fn canonical_payload_matches_the_a2a_v10_schema_projection() {
        let card = json!({
            "name": "Example Agent",
            "description": "An example agent.",
            "url": "https://hub.example.com/v1/a2a/rpc",
            "supportedInterfaces": [{
                "url": "https://hub.example.com/v1/a2a/rpc",
                "protocolBinding": "JSONRPC",
                "protocolVersion": "0.3"
            }],
            "version": "1.0.0",
            "capabilities": {
                "streaming": false,
                "pushNotifications": true,
                "stateTransitionHistory": true
            },
            "defaultInputModes": ["text/plain", "application/json"],
            "defaultOutputModes": ["text/plain", "application/json"],
            "authentication": { "schemes": ["Bearer"] },
            "securityRequirements": [{ "schemes": { "bearer": { "list": ["cards"] } } }],
            "skills": [{
                "id": "echo",
                "name": "Echo",
                "description": "",
                "tags": ["echo"],
                "inputModes": ["text/plain"],
                "securityRequirements": [{ "schemes": { "bearer": { "list": ["tasks"] } } }],
                "unknownField": "dropped"
            }],
            "metadata": { "handle": "example", "role": "", "extra": [] },
            "signatures": [{ "protected": "x", "signature": "y" }]
        });
        // Only v1.0 schema fields survive: url, authentication, metadata and
        // stateTransitionHistory drop out, empty values strip, the skill's
        // unknown field drops, and the signatures field is excluded. The
        // declared interface and the card/skill security requirements are
        // part of the signed form.
        assert_eq!(
            String::from_utf8(canonical_card_payload(&card)).unwrap(),
            "{\"capabilities\":{\"pushNotifications\":true,\"streaming\":false},\
             \"defaultInputModes\":[\"text/plain\",\"application/json\"],\
             \"defaultOutputModes\":[\"text/plain\",\"application/json\"],\
             \"description\":\"An example agent.\",\"name\":\"Example Agent\",\
             \"securityRequirements\":[{\"schemes\":{\"bearer\":{\"list\":[\"cards\"]}}}],\
             \"skills\":[{\"id\":\"echo\",\"inputModes\":[\"text/plain\"],\"name\":\"Echo\",\
             \"securityRequirements\":[{\"schemes\":{\"bearer\":{\"list\":[\"tasks\"]}}}],\"tags\":[\"echo\"]}],\
             \"supportedInterfaces\":[{\"protocolBinding\":\"JSONRPC\",\"protocolVersion\":\"0.3\",\
             \"url\":\"https://hub.example.com/v1/a2a/rpc\"}],\"version\":\"1.0.0\"}"
        );
    }

    /// Vector S0-001 of the a2a-card-sign-v01 cross-SDK corpus (published by
    /// the official Python SDK's test suite): the canonical bytes every
    /// reference canonicalizer agrees on for this served card.
    #[test]
    fn canonical_payload_matches_the_cross_sdk_interop_vector() {
        let card = json!({
            "name": "Interop Probe",
            "description": "Probe card for cross-SDK signature checks",
            "version": "1.0.0",
            "supportedInterfaces": [{
                "url": "https://example.com/a2a/v1",
                "protocolBinding": "JSONRPC",
                "protocolVersion": "1.0"
            }],
            "capabilities": { "streaming": true, "pushNotifications": false },
            "defaultInputModes": ["text/plain"],
            "defaultOutputModes": ["text/plain"],
            "skills": [{
                "id": "probe",
                "name": "Probe",
                "description": "Answers a probe",
                "tags": ["probe"]
            }],
            "signatures": [{
                "protected": "eyJhbGciOiJFUzI1NiIsimprdSI6Imh0dHBzOi8vZXhhbXBsZS5jb20vYTJhLWNhcmQtc2lnbi12MDEvdGVzdGtleV9qd2tzLmpzb24iLCJraWQiOiJocy1pbnRlcm9wLXRlc3QtdjEiLCJ0eXAiOiJKT1NFIn0",
                "signature": "jkAX98oJc4IUm6400xBQWnk5_dN33PH6KSz3KYVh6mA6gvdaroVnSVxSkzT5NoNLVIN3IoAaxvHK4etXsDMelQ"
            }]
        });
        let expected = "{\"capabilities\":{\"pushNotifications\":false,\"streaming\":true},\
             \"defaultInputModes\":[\"text/plain\"],\
             \"defaultOutputModes\":[\"text/plain\"],\
             \"description\":\"Probe card for cross-SDK signature checks\",\
             \"name\":\"Interop Probe\",\
             \"skills\":[{\"description\":\"Answers a probe\",\"id\":\"probe\",\"name\":\"Probe\",\"tags\":[\"probe\"]}],\
             \"supportedInterfaces\":[{\"protocolBinding\":\"JSONRPC\",\"protocolVersion\":\"1.0\",\"url\":\"https://example.com/a2a/v1\"}],\
             \"version\":\"1.0.0\"}";
        assert_eq!(
            String::from_utf8(canonical_card_payload(&card)).unwrap(),
            expected
        );
    }

    #[test]
    fn sign_and_verify_roundtrip() {
        let key = CardSigningKey::ephemeral();
        let card = signed_card(
            &key,
            json!({ "name": "Agent", "description": "d", "version": "1.0.0" }),
        );
        verify_card_signature(&card, &public_of(&key)).expect("freshly signed card verifies");
    }

    #[test]
    fn tampered_card_fails_verification() {
        let key = CardSigningKey::ephemeral();
        let mut card = signed_card(
            &key,
            json!({ "name": "Agent", "description": "honest description" }),
        );
        card["description"] = json!("tampered description");
        let err = verify_card_signature(&card, &public_of(&key)).unwrap_err();
        assert!(err.contains("signature mismatch"), "{err}");
    }

    #[test]
    fn tampered_signature_fails_verification() {
        let key = CardSigningKey::ephemeral();
        let mut card = signed_card(&key, json!({ "name": "Agent" }));
        let mut sig = b64url_decode(card["signatures"][0]["signature"].as_str().unwrap()).unwrap();
        sig[0] ^= 0x01;
        card["signatures"][0]["signature"] = json!(b64url_encode(&sig));
        assert!(verify_card_signature(&card, &public_of(&key)).is_err());
    }

    #[test]
    fn wrong_key_fails_verification() {
        let signer = CardSigningKey::ephemeral();
        let other = CardSigningKey::ephemeral();
        let card = signed_card(&signer, json!({ "name": "Agent" }));
        let err = verify_card_signature(&card, &public_of(&other)).unwrap_err();
        assert!(err.contains("kid does not match"), "{err}");
    }

    #[test]
    fn unsigned_card_fails_verification() {
        let err = verify_card_signature(&json!({ "name": "Agent" }), &[0u8; 32]).unwrap_err();
        assert!(err.contains("no signatures"), "{err}");
    }

    #[test]
    fn key_persists_via_seed_and_reports_a_stable_kid() {
        let seed = random_seed();
        let a = CardSigningKey::from_seed(seed, "test");
        let b = CardSigningKey::from_seed(seed, "test");
        assert_eq!(a.key_id(), b.key_id());
        let card = signed_card(&a, json!({ "name": "Agent" }));
        verify_card_signature(&card, &public_of(&b)).expect("same seed verifies");
    }

    #[test]
    fn jwks_exposes_only_public_material() {
        let key = CardSigningKey::ephemeral();
        let jwks = key.jwks();
        let entry = &jwks["keys"][0];
        assert_eq!(entry["kty"], "OKP");
        assert_eq!(entry["crv"], "Ed25519");
        assert_eq!(entry["alg"], "EdDSA");
        assert_eq!(entry["use"], "sig");
        assert_eq!(entry["kid"], json!(key.key_id()));
        let public = b64url_decode(entry["x"].as_str().unwrap()).unwrap();
        assert_eq!(public, public_of(&key));
        assert!(!jwks.to_string().contains(&hex(&key_seed(&key))));
    }

    #[test]
    fn seed_hex_roundtrips_and_rejects_bad_input() {
        let seed = random_seed();
        assert_eq!(parse_seed_hex(&hex(&seed)).unwrap(), seed);
        assert!(parse_seed_hex("zz").is_err());
        assert!(parse_seed_hex(&hex(&seed)[..62]).is_err());
    }

    fn public_of(key: &CardSigningKey) -> [u8; 32] {
        *key.public
    }

    fn key_seed(key: &CardSigningKey) -> [u8; 32] {
        *key.seed
    }
}
