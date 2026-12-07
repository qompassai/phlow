//! Deployment-surface checks: auth proven by probe, mounts proven
//! against an allowlist.
//!
//! Plain words: the gate in [`crate::gate`] decides whether *data*
//! may move. This module decides whether an MCP *surface* — a
//! gateway or server deployment — may be trusted to stand between
//! callers and tools. It exists because of two failure shapes seen
//! in Docker MCP Gateway (CVE-2026-76092 and CVE-2026-76099, fixed
//! in gateway 0.43.1):
//!
//! - **Asserted auth.** The gateway's container mode never installed
//!   its auth middleware: the configuration said authentication was
//!   on, and nothing at runtime made that true. A configuration file
//!   is a claim, not evidence — so this check never reads one. The
//!   operator probes the running surface *unauthenticated* and feeds
//!   the outcome in as evidence, exactly as [`crate::decide`]
//!   consumes an event log it did not write.
//! - **Config-valued mounts.** The gateway's dynamic tools turned
//!   configuration values into bind mounts with no allowlist, which
//!   is host-root by another name. Here, every mount a surface
//!   declares is censused: a mount whose source is a literal path
//!   must sit under an allowlisted prefix, and a mount whose source
//!   arrives *from* a configuration value passes only when its
//!   resolved literal was recorded and is itself allowlisted.
//!
//! The check is a pure function of `(spec, allowlist)`: the same
//! evidence always produces the same verdict, which is what makes a
//! surface audit replayable. Gathering the evidence — running the
//! probe, censusing the configuration — is the operator's work and
//! happens outside this crate, as dispatch happens outside the gate.
//!
//! # Probe discipline
//!
//! Evidence distinguishes two probe levels, because they fail
//! differently. The *catalog* probe (`initialize`, `tools/list`)
//! shows what a surface discloses; the *dispatch* probe (one
//! harmless read-only `tools/call`) shows what it *does*. The
//! gateway failure was a dispatch failure, so dispatch is the level
//! this check gates on. A surface that refuses dispatch but answers
//! the catalog unauthenticated passes with a
//! [`SurfaceObservation::CatalogDisclosed`] observation — named, not
//! hidden: the verdict records both facts.
//!
//! A network-bound surface with no dispatch evidence does not pass.
//! Absence of evidence is the asserted-auth failure in a quieter
//! coat, so it fails closed. A unix-socket surface is the one
//! exception: it has no unauthenticated network caller, so its auth
//! boundary is the socket file's permissions, which the census
//! records; probe fields are not consulted for it.

use serde::{Deserialize, Serialize};

use crate::{ALLOWLIST_MAX, MOUNT_PATH_BYTES_MAX, MOUNTS_MAX, TOKEN_BYTES_MAX};

/// How a surface is bound, which decides what "unauthenticated
/// caller" can even mean for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceBind {
    /// Bound to a loopback address only. The caller set is local,
    /// but a local caller is still unauthenticated until the surface
    /// refuses one.
    Loopback,
    /// Bound to a non-loopback address. Any network peer is a
    /// potential caller.
    Wildcard,
    /// A unix socket. The filesystem is the auth boundary; there is
    /// no unauthenticated network probe to make.
    UnixSocket,
}

/// The outcome of one unauthenticated probe level, as observed by
/// the operator who ran the probe. The checker never probes; it
/// judges evidence.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeOutcome {
    /// The probe was not run. For a network-bound surface this is
    /// the absence the check fails closed on.
    #[default]
    NotProbed,
    /// The surface refused the unauthenticated request (an auth
    /// error, a 401/403, a JSON-RPC authorization denial).
    Refused,
    /// The surface answered the unauthenticated request.
    Accepted,
}

/// The probe evidence for one surface: one outcome per level.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeEvidence {
    /// `initialize` / `tools/list` without credentials.
    pub catalog: ProbeOutcome,
    /// One harmless read-only `tools/call` without credentials.
    pub dispatch: ProbeOutcome,
}

/// Where a mount's source path came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountOrigin {
    /// The source is a literal path written in the configuration.
    Literal,
    /// The source is interpolated or read from a configuration
    /// value (an environment variable, a `${...}` expansion, a
    /// field of a tool's arguments) — the dynamic-tools shape.
    ConfigValue,
}

/// One bind mount a surface declares, as censused by the operator.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MountFlow {
    /// The source as declared. For a [`MountOrigin::ConfigValue`]
    /// flow this is the raw expression (e.g. `${PWD}/data`).
    pub source: String,
    /// How the source was produced.
    pub origin: MountOrigin,
    /// For a [`MountOrigin::ConfigValue`] flow, the literal the
    /// value resolved to when the census recorded it. The flow
    /// passes only when this is present and allowlisted: a config
    /// value that was pinned and reviewed is a decision; one that
    /// was not is a hole.
    #[serde(default)]
    pub resolved: Option<String>,
    /// The mount's target inside the container or namespace.
    pub target: String,
}

/// One surface's claim and evidence: what its configuration asserts
/// and what the probes observed. The claim is input, never proof.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfaceSpec {
    /// The surface's name, as the census recorded it.
    pub name: String,
    /// How the surface is bound.
    pub bind: SurfaceBind,
    /// The configuration asserts an auth mechanism (a token, a
    /// middleware, a gateway profile). Recorded so the verdict can
    /// name the gap when the assertion has no evidence behind it;
    /// never itself evidence.
    pub auth_declared: bool,
    /// The unauthenticated probe outcomes.
    pub probe: ProbeEvidence,
    /// Every bind mount the surface declares.
    #[serde(default)]
    pub mounts: Vec<MountFlow>,
}

/// The checker's verdict on one surface.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SurfaceDecision {
    /// The surface's evidence holds up. Carries any observations
    /// the audit should keep.
    Pass(SurfacePass),
    /// The surface must not be trusted as deployed. Carries every
    /// failing check, not the first.
    Block(SurfaceBlock),
}

impl SurfaceDecision {
    /// Did the surface pass?
    pub fn is_pass(&self) -> bool {
        matches!(self, SurfaceDecision::Pass(_))
    }
}

/// A pass verdict.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SurfacePass {
    /// Facts the audit keeps even though the surface passed.
    pub observations: Vec<SurfaceObservation>,
}

/// A block verdict.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SurfaceBlock {
    /// Every failing check.
    pub reasons: Vec<SurfaceReason>,
    /// Facts the audit keeps alongside the failure.
    pub observations: Vec<SurfaceObservation>,
}

/// A fact recorded with either verdict: visible in the audit,
/// neither hidden nor inflated into a failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SurfaceObservation {
    /// The catalog probe was answered unauthenticated while
    /// dispatch was refused: the surface discloses its tool names
    /// and descriptions to any caller, but does not act for one.
    CatalogDisclosed,
}

/// One failing surface check.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SurfaceReason {
    /// The dispatch probe was *accepted* without credentials: the
    /// surface acts for unauthenticated callers. This is the Docker
    /// MCP Gateway failure, proven at runtime rather than inferred
    /// from configuration.
    AuthProbeAccepted,
    /// The configuration declares auth, but no probe evidence backs
    /// the declaration. The claim is exactly what failed in the
    /// gateway's container mode, so it is not accepted here either.
    AuthAssertedNotVerified,
    /// No auth is declared and no probe evidence exists: there is
    /// nothing to judge, so the surface does not pass.
    ProbeEvidenceMissing,
    /// A mount's source arrives from a configuration value and its
    /// recorded resolution is absent or not allowlisted.
    MountFromConfigValue {
        /// The declared source expression.
        source: String,
    },
    /// A literal mount source sits outside every allowlisted
    /// prefix.
    MountNotAllowlisted {
        /// The offending source path.
        source: String,
    },
    /// The spec or the allowlist exceeds a named bound or is
    /// otherwise malformed. Fail closed.
    SurfaceMalformed {
        /// What was malformed.
        detail: String,
    },
}

/// Check one surface against the mount allowlist. Pure: the same
/// spec and allowlist always produce the same verdict. The
/// allowlist is a list of absolute directory prefixes; a relative
/// entry allowlists nothing.
pub fn check_surface(spec: &SurfaceSpec, allowlist: &[String]) -> SurfaceDecision {
    let mut reasons = Vec::new();
    let mut observations = Vec::new();
    check_shape(spec, allowlist, &mut reasons);
    check_auth(spec, &mut reasons, &mut observations);
    check_mounts(spec, allowlist, &mut reasons);
    if reasons.is_empty() {
        SurfaceDecision::Pass(SurfacePass { observations })
    } else {
        SurfaceDecision::Block(SurfaceBlock {
            reasons,
            observations,
        })
    }
}

/// The bounds, checked before any judgement: oversized or empty
/// evidence is malformed, and malformed evidence fails closed.
fn check_shape(spec: &SurfaceSpec, allowlist: &[String], reasons: &mut Vec<SurfaceReason>) {
    if spec.name.is_empty() || spec.name.len() > TOKEN_BYTES_MAX {
        reasons.push(SurfaceReason::SurfaceMalformed {
            detail: format!("surface name is empty or over {TOKEN_BYTES_MAX} bytes"),
        });
    }
    if spec.mounts.len() > MOUNTS_MAX {
        reasons.push(SurfaceReason::SurfaceMalformed {
            detail: format!(
                "{} mounts exceed MOUNTS_MAX {MOUNTS_MAX}",
                spec.mounts.len()
            ),
        });
    }
    if allowlist.len() > ALLOWLIST_MAX {
        reasons.push(SurfaceReason::SurfaceMalformed {
            detail: format!(
                "allowlist of {} entries exceeds ALLOWLIST_MAX {ALLOWLIST_MAX}",
                allowlist.len()
            ),
        });
    }
    for mount in &spec.mounts {
        if mount.source.len() > MOUNT_PATH_BYTES_MAX || mount.target.len() > MOUNT_PATH_BYTES_MAX {
            reasons.push(SurfaceReason::SurfaceMalformed {
                detail: format!(
                    "mount {} -> {} exceeds MOUNT_PATH_BYTES_MAX {MOUNT_PATH_BYTES_MAX}",
                    mount.source, mount.target
                ),
            });
        }
    }
}

/// The auth checks. Dispatch is the gated level; the catalog level
/// only ever produces an observation.
fn check_auth(
    spec: &SurfaceSpec,
    reasons: &mut Vec<SurfaceReason>,
    observations: &mut Vec<SurfaceObservation>,
) {
    if spec.bind == SurfaceBind::UnixSocket {
        // The filesystem is the boundary; there is no
        // unauthenticated network caller to probe as.
        return;
    }
    match spec.probe.dispatch {
        ProbeOutcome::Accepted => reasons.push(SurfaceReason::AuthProbeAccepted),
        ProbeOutcome::NotProbed => {
            if spec.auth_declared {
                reasons.push(SurfaceReason::AuthAssertedNotVerified);
            } else {
                reasons.push(SurfaceReason::ProbeEvidenceMissing);
            }
        }
        ProbeOutcome::Refused => {}
    }
    if spec.probe.catalog == ProbeOutcome::Accepted && spec.probe.dispatch == ProbeOutcome::Refused
    {
        observations.push(SurfaceObservation::CatalogDisclosed);
    }
}

/// The mount checks. A literal must sit under an allowlisted
/// prefix; a config value must carry an allowlisted resolution.
fn check_mounts(spec: &SurfaceSpec, allowlist: &[String], reasons: &mut Vec<SurfaceReason>) {
    for mount in &spec.mounts {
        match mount.origin {
            MountOrigin::Literal => {
                if !allowlisted(&mount.source, allowlist) {
                    reasons.push(SurfaceReason::MountNotAllowlisted {
                        source: mount.source.clone(),
                    });
                }
            }
            MountOrigin::ConfigValue => {
                let cured = mount
                    .resolved
                    .as_ref()
                    .is_some_and(|resolved| allowlisted(resolved, allowlist));
                if !cured {
                    reasons.push(SurfaceReason::MountFromConfigValue {
                        source: mount.source.clone(),
                    });
                }
            }
        }
    }
}

/// Is `path` equal to an allowlist entry or beneath one? Entries
/// are directory prefixes and must be absolute; the prefix test is
/// on a path boundary, so `/srv` allowlists `/srv/media` but not
/// `/srvx`.
fn allowlisted(path: &str, allowlist: &[String]) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    allowlist.iter().any(|entry| {
        entry.starts_with('/') && (path == entry || path.starts_with(&format!("{entry}/")))
    })
}
