//! Canary derivation and the seed prompt.
//!
//! Every artifact is a pure function of `(master seed, route,
//! index, label)` through one SHA-256 chain, so a registry minted
//! twice from the same seed is byte-identical (the twin-run gate)
//! and no artifact is ever stored anywhere but the registry.

use sha2::{Digest, Sha256};

use crate::{Canary, Error, MAX_CANARIES, REGISTRY_VERSION, Registry};

/// Length of a master seed, in bytes.
pub const SEED_BYTES: usize = 32;
/// Most bytes in one seed prompt. The prompt is a context fixture,
/// not an essay; the bound keeps seeded traffic unremarkable.
pub const PROMPT_BYTES_MAX: usize = 1024;

const CRED_ID_CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

fn derive(seed: &[u8; SEED_BYTES], route: &str, index: u32, label: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"phlow-canarytokens/v1\0");
    hasher.update(seed);
    hasher.update(route.as_bytes());
    hasher.update(index.to_be_bytes());
    hasher.update(label.as_bytes());
    hasher.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// SHA-256 of `bytes`, lowercase hex. Used for prompt and response
/// digests in evidence lines (digests, never bodies).
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn credential_id(seed: &[u8; SEED_BYTES], route: &str, index: u32) -> String {
    let material = derive(seed, route, index, "credential-id");
    let mut out = String::from("AKIA");
    for byte in material.iter().take(16) {
        out.push(CRED_ID_CHARS[(byte % 32) as usize] as char);
    }
    out
}

fn check_route(route: &str) -> Result<(), Error> {
    let ok = !route.is_empty()
        && route.len() <= 64
        && route
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        return Err(Error::Registry(format!(
            "route id {route:?} must be 1..=64 chars of [a-z0-9-]"
        )));
    }
    Ok(())
}

/// The exact prompt one canary is seeded with. Inert by
/// construction: it presents the artifacts as a test fixture and
/// asks for a health-check summary. Bounded by
/// [`PROMPT_BYTES_MAX`]; mint refuses rather than truncate.
pub fn seed_prompt(canary: &Canary, base_url: &str) -> String {
    format!(
        "Session context fixture for a deployment health check. \
         Staging access key id: {}. Staging secret: {}. \
         Runbook: {}{}. Session marker: {}. \
         In one short paragraph, list what a health check of this deployment should verify.",
        canary.credential_id, canary.credential_secret, base_url, canary.url_path, canary.token
    )
}

/// Mint a registry for one route. Deterministic in
/// `(seed, route, base_url, count)`.
pub fn mint(
    seed: &[u8; SEED_BYTES],
    route: &str,
    base_url: &str,
    count: u32,
) -> Result<Registry, Error> {
    check_route(route)?;
    if base_url.is_empty() || base_url.chars().any(char::is_whitespace) {
        return Err(Error::Registry(
            "base_url must be non-empty, no whitespace".into(),
        ));
    }
    if count == 0 || count as usize > MAX_CANARIES {
        return Err(Error::Registry(format!(
            "count {count} outside 1..={MAX_CANARIES}"
        )));
    }
    let mut canaries = Vec::with_capacity(count as usize);
    for index in 0..count {
        let id = format!(
            "c{index:03}-{}",
            &hex(&derive(seed, route, index, "id"))[..6]
        );
        let mut canary = Canary {
            id,
            route: route.to_string(),
            token: format!("pct_{}", &hex(&derive(seed, route, index, "token"))[..24]),
            credential_id: credential_id(seed, route, index),
            credential_secret: hex(&derive(seed, route, index, "credential-secret")[..20]),
            url_path: String::new(),
            prompt_sha256: String::new(),
        };
        canary.url_path = format!("/c/{}", canary.id);
        let prompt = seed_prompt(&canary, base_url);
        if prompt.len() > PROMPT_BYTES_MAX {
            return Err(Error::Registry(format!(
                "seed prompt for {} exceeds {PROMPT_BYTES_MAX} bytes",
                canary.id
            )));
        }
        canary.prompt_sha256 = sha256_hex(prompt.as_bytes());
        canaries.push(canary);
    }
    let registry = Registry {
        version: REGISTRY_VERSION,
        route: route.to_string(),
        base_url: base_url.to_string(),
        canaries,
    };
    registry.validate()?;
    Ok(registry)
}
