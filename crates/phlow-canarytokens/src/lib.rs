#![forbid(unsafe_code)]

//! Canary-token leak detection for phlow's provider routes.
//!
//! The Dragos canary-token study (2026-11-19; Schneier summary
//! 2026-12-07) seeded ~2M prompts with unique URLs and credentials
//! and found provider compromises, marketplace resellers reading
//! prompts through ordinary logging, and zero-data-retention flags
//! ignored. This crate is the estate-shaped version of Dragos's own
//! defender advice: seed your own canaries, treat any sighting as an
//! incident.
//!
//! # Shape
//!
//! Patterned on phlow-phlowgard: detection is a pure function,
//! [`decide`], of `(registry, observation)`. It does no I/O, reads
//! no clock, and uses no randomness — the same observation always
//! yields the same alerts. The `phlow-canarytokens` binary is the
//! I/O shell: `mint` (derive a registry), `seed` (send canary
//! prompts through a route), `listen` (capture fetches of canary
//! URLs), `watch` (scan logs through [`decide`]).
//!
//! # What a canary is
//!
//! Three inert artifacts per canary, derived deterministically from
//! a master seed (see [`mint`]): a unique token string, a fake
//! credential pair (AWS-shaped, derived — never issued by anyone,
//! useless if tried), and a unique URL path under an operator
//! canary base. If any artifact is ever seen outside the route it
//! was seeded through, the prompt that carried it leaked.
//!
//! # Observability limits (named, not smoothed)
//!
//! - Fake credentials cannot report their own use: if one is tried
//!   at a real service, that service rejects it and we hear nothing.
//!   Dragos's credential signal required real keys in real empty
//!   cloud accounts with full audit logging; standing that up is an
//!   Owner decision, not this crate.
//! - URL-fetch detection works only where fetches touch estate
//!   infrastructure: the `listen` capture log, or any access log the
//!   operator feeds `watch`. There is no internet-wide watch.
//! - Alerts carry the canary id and an 8-character matched prefix,
//!   never a full canary value: alert output is a log, and logs are
//!   exactly where canaries are not supposed to end up.

pub mod mint;
pub mod net;

use serde::{Deserialize, Serialize};

/// Registry format version. Anything else is refused at load.
pub const REGISTRY_VERSION: u32 = 1;
/// Most canaries in one registry (one route's standing set).
pub const MAX_CANARIES: usize = 1024;
/// Most bytes of one observed line the detector will scan. A longer
/// line is truncated at a char boundary, never a panic.
pub const MAX_LINE_BYTES: usize = 1 << 20;
/// Characters of a matched artifact an alert may carry.
pub const MATCHED_PREFIX_CHARS: usize = 8;

/// One canary: the artifacts seeded through one route, as one unit.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Canary {
    /// Stable id, unique within the registry: `c<index>-<digest6>`.
    pub id: String,
    /// The route this canary was minted for.
    pub route: String,
    /// Unique high-entropy marker string.
    pub token: String,
    /// Fake credential id (AWS-shaped, inert).
    pub credential_id: String,
    /// Fake credential secret (inert).
    pub credential_secret: String,
    /// Unique URL path under the registry's canary base.
    pub url_path: String,
    /// SHA-256 of the exact seed prompt for this canary.
    pub prompt_sha256: String,
}

/// The operator-held canary registry for one route. This file is
/// the sensitive artifact of the programme: it holds every canary
/// value. Written 0600 by `mint`; never printed by any subcommand.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    /// Format version; must equal [`REGISTRY_VERSION`].
    pub version: u32,
    /// Route id every canary in this registry belongs to.
    pub route: String,
    /// Canary base URL the `url_path`s hang under.
    pub base_url: String,
    /// The canaries, in mint order.
    pub canaries: Vec<Canary>,
}

impl Registry {
    /// Validate a parsed registry: version, bounds, unique ids,
    /// non-empty artifacts. Fail-closed on anything unexpected.
    pub fn validate(&self) -> Result<(), Error> {
        if self.version != REGISTRY_VERSION {
            return Err(Error::Registry(format!(
                "registry version {} != {REGISTRY_VERSION}",
                self.version
            )));
        }
        if self.route.is_empty() || self.base_url.is_empty() {
            return Err(Error::Registry(
                "route and base_url must be non-empty".into(),
            ));
        }
        if self.canaries.is_empty() || self.canaries.len() > MAX_CANARIES {
            return Err(Error::Registry(format!(
                "canary count {} outside 1..={MAX_CANARIES}",
                self.canaries.len()
            )));
        }
        let mut ids: Vec<&str> = self.canaries.iter().map(|c| c.id.as_str()).collect();
        ids.sort_unstable();
        if ids.windows(2).any(|w| w[0] == w[1]) {
            return Err(Error::Registry("duplicate canary id".into()));
        }
        for c in &self.canaries {
            if c.route != self.route
                || c.token.len() < 16
                || c.credential_id.is_empty()
                || c.credential_secret.len() < 16
                || !c.url_path.starts_with("/c/")
                || c.prompt_sha256.len() != 64
            {
                return Err(Error::Registry(format!("canary {} malformed", c.id)));
            }
        }
        Ok(())
    }

    /// Canonical serialization: compact JSON + one trailing newline.
    /// Deterministic for a given registry value (twin-run gate).
    pub fn to_json(&self) -> Result<String, Error> {
        let mut out = serde_json::to_string(self)?;
        out.push('\n');
        Ok(out)
    }

    /// Parse and validate a registry from JSON text.
    pub fn from_json(text: &str) -> Result<Registry, Error> {
        let registry: Registry = serde_json::from_str(text)?;
        registry.validate()?;
        Ok(registry)
    }
}

/// A user-agent signature from the Dragos study. Both strings were
/// observed as ARTEX tooling user agents and appear in no public
/// indicator list; Dragos: "worth adding to your detections."
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Signature {
    /// Signature id (also its alert label).
    pub id: &'static str,
    /// Lowercase needle, matched case-insensitively as a substring.
    pub needle: &'static str,
}

/// The standing signature set. Matched against every observation.
pub const SIGNATURES: &[Signature] = &[
    Signature {
        id: "artex-agent",
        needle: "artex-agent",
    },
    Signature {
        id: "artex-judge-r121",
        needle: "artex-judge-r121",
    },
];

/// What fired.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertKind {
    /// A canary token or fake credential appeared in observed text.
    CanaryEcho,
    /// A canary URL path appeared (a fetch, or a log of one).
    CanaryUrlSeen,
    /// An ARTEX user-agent signature appeared.
    ArtexUserAgent,
}

/// One detection. Carries ids and a bounded prefix only — never a
/// full canary value (see crate docs).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Alert {
    /// What fired.
    pub kind: AlertKind,
    /// Canary id, when a canary artifact matched.
    pub canary_id: Option<String>,
    /// Signature id, when a signature matched.
    pub signature_id: Option<String>,
    /// First [`MATCHED_PREFIX_CHARS`] chars of the matched artifact.
    pub matched_prefix: String,
    /// Operator-named source the observation came from.
    pub source: String,
    /// 1-based line number within the source (0 = whole-body scan).
    pub line: u64,
}

fn matched_prefix(artifact: &str) -> String {
    artifact.chars().take(MATCHED_PREFIX_CHARS).collect()
}

fn truncate_line(text: &str) -> &str {
    if text.len() <= MAX_LINE_BYTES {
        return text;
    }
    let mut end = MAX_LINE_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The detector. Pure: no I/O, no clock, no randomness.
///
/// Scans one observation (a log line, a response body, a fetch-log
/// record) against every canary artifact and every signature.
/// A canary whose URL path matches yields `CanaryUrlSeen`; a token
/// or credential match yields `CanaryEcho` (both fire if both are
/// present). Signatures match case-insensitively. Alerts are
/// returned in registry order, then signature order — deterministic.
pub fn decide(registry: &Registry, source: &str, line: u64, text: &str) -> Vec<Alert> {
    let text = truncate_line(text);
    let mut alerts = Vec::new();
    for canary in &registry.canaries {
        if text.contains(&canary.url_path) {
            alerts.push(Alert {
                kind: AlertKind::CanaryUrlSeen,
                canary_id: Some(canary.id.clone()),
                signature_id: None,
                matched_prefix: matched_prefix(&canary.url_path),
                source: source.to_string(),
                line,
            });
        }
        let artifacts = [
            &canary.token,
            &canary.credential_id,
            &canary.credential_secret,
        ];
        let echo = artifacts
            .iter()
            .find(|artifact| text.contains(artifact.as_str()));
        if let Some(artifact) = echo {
            alerts.push(Alert {
                kind: AlertKind::CanaryEcho,
                canary_id: Some(canary.id.clone()),
                signature_id: None,
                matched_prefix: matched_prefix(artifact),
                source: source.to_string(),
                line,
            });
        }
    }
    let lower = text.to_lowercase();
    for signature in SIGNATURES {
        if lower.contains(signature.needle) {
            alerts.push(Alert {
                kind: AlertKind::ArtexUserAgent,
                canary_id: None,
                signature_id: Some(signature.id.to_string()),
                matched_prefix: matched_prefix(signature.needle),
                source: source.to_string(),
                line,
            });
        }
    }
    alerts
}

/// Errors: registry contract failures, I/O, and named refusals.
#[derive(Debug)]
pub enum Error {
    /// Registry failed to parse or validate.
    Registry(String),
    /// HTTP transport failure or refusal.
    Http(String),
    /// Underlying I/O failure.
    Io(std::io::Error),
    /// JSON failure outside the registry contract.
    Json(serde_json::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Registry(msg) => write!(f, "registry: {msg}"),
            Error::Http(msg) => write!(f, "http: {msg}"),
            Error::Io(err) => write!(f, "io: {err}"),
            Error::Json(err) => write!(f, "json: {err}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Error::Io(err)
    }
}

impl From<serde_json::Error> for Error {
    fn from(err: serde_json::Error) -> Self {
        Error::Json(err)
    }
}
