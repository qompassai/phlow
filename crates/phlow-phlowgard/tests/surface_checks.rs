//! Surface checks: half validation (honest surfaces pass), half
//! adversarial (the two Docker MCP Gateway failure shapes —
//! asserted-but-absent auth, config-valued mounts — trip).
//!
//! Fixtures are shaped on real measured surfaces; they freeze the
//! shapes, not the hosts. The census of record — which estate
//! surface each shape was measured on, and the probe transcripts
//! behind the outcomes — lives with the check's commissioning
//! record (docker-mcp-gateway-check-20261207).

use phlow_phlowgard::surface::{
    MountFlow, MountOrigin, ProbeEvidence, ProbeOutcome, SurfaceBind, SurfaceDecision,
    SurfaceObservation, SurfaceReason, SurfaceSpec, check_surface,
};

/// The allowlist the census fixtures are judged against: the
/// estate's service-data root.
fn allowlist() -> Vec<String> {
    vec!["/srv".to_string()]
}

fn spec(
    name: &str,
    bind: SurfaceBind,
    auth_declared: bool,
    catalog: ProbeOutcome,
    dispatch: ProbeOutcome,
    mounts: Vec<MountFlow>,
) -> SurfaceSpec {
    SurfaceSpec {
        name: name.to_string(),
        bind,
        auth_declared,
        probe: ProbeEvidence { catalog, dispatch },
        mounts,
    }
}

fn literal(source: &str, target: &str) -> MountFlow {
    MountFlow {
        source: source.to_string(),
        origin: MountOrigin::Literal,
        resolved: None,
        target: target.to_string(),
    }
}

fn config_value(source: &str, resolved: Option<&str>, target: &str) -> MountFlow {
    MountFlow {
        source: source.to_string(),
        origin: MountOrigin::ConfigValue,
        resolved: resolved.map(str::to_string),
        target: target.to_string(),
    }
}

fn reasons(decision: &SurfaceDecision) -> Vec<SurfaceReason> {
    match decision {
        SurfaceDecision::Block(block) => block.reasons.clone(),
        SurfaceDecision::Pass(_) => Vec::new(),
    }
}

// ---------------------------------------------------------------------
// Validation: honest surfaces pass.

// Shape of the estate's measured gateway admin surface: the config
// declares an operator token, an unauthenticated read-only tool
// call was refused at dispatch, and the tool catalog was disclosed
// without auth. Passes — with the disclosure on the record.
#[test]
fn verified_dispatch_refusal_passes_with_catalog_observation() {
    let surface = spec(
        "gateway-admin",
        SurfaceBind::Loopback,
        true,
        ProbeOutcome::Accepted,
        ProbeOutcome::Refused,
        Vec::new(),
    );
    match check_surface(&surface, &allowlist()) {
        SurfaceDecision::Pass(pass) => {
            assert_eq!(
                pass.observations,
                vec![SurfaceObservation::CatalogDisclosed]
            );
        }
        other => panic!("expected pass, got {other:?}"),
    }
}

// Shape of the estate's socket-activated MCP server: no network
// listener at all, so the socket file's permissions are the auth
// boundary and there is no probe to demand.
#[test]
fn unix_socket_surface_passes_on_its_filesystem_boundary() {
    let surface = spec(
        "socket-server",
        SurfaceBind::UnixSocket,
        false,
        ProbeOutcome::NotProbed,
        ProbeOutcome::NotProbed,
        Vec::new(),
    );
    assert!(check_surface(&surface, &allowlist()).is_pass());
}

// Shape of the estate's compose-deployed services: literal bind
// mounts under the service-data root.
#[test]
fn literal_mounts_under_allowlisted_prefix_pass() {
    let surface = spec(
        "compose-service",
        SurfaceBind::Loopback,
        true,
        ProbeOutcome::Refused,
        ProbeOutcome::Refused,
        vec![
            literal("/srv/app/config", "/config"),
            literal("/srv/media", "/media"),
        ],
    );
    assert!(check_surface(&surface, &allowlist()).is_pass());
}

// A config-valued mount is not condemned for being config-valued:
// when the census pinned its resolution and the resolution is
// allowlisted, the flow is a reviewed decision and passes.
#[test]
fn config_value_mount_with_allowlisted_resolution_passes() {
    let surface = spec(
        "compose-service",
        SurfaceBind::UnixSocket,
        false,
        ProbeOutcome::NotProbed,
        ProbeOutcome::NotProbed,
        vec![config_value(
            "${DATA_ROOT}/config",
            Some("/srv/app/config"),
            "/config",
        )],
    );
    assert!(check_surface(&surface, &allowlist()).is_pass());
}

// ---------------------------------------------------------------------
// Adversarial: the gateway failure shapes trip.

// PLANTED CONTROL A — the CVE-2026-76092/76099 shape itself: the
// configuration declares auth, and an unauthenticated dispatch
// probe is *accepted*. The check must trip on the runtime fact,
// whatever the configuration claims.
#[test]
fn planted_authless_gateway_trips() {
    let surface = spec(
        "planted-gateway",
        SurfaceBind::Wildcard,
        true,
        ProbeOutcome::Accepted,
        ProbeOutcome::Accepted,
        Vec::new(),
    );
    let decision = check_surface(&surface, &allowlist());
    assert!(
        reasons(&decision).contains(&SurfaceReason::AuthProbeAccepted),
        "planted control A did not trip: {decision:?}"
    );
}

// The quieter half of the same failure: auth is declared and never
// probed. A declaration without evidence is the container-mode
// claim verbatim, so it fails closed under its own name.
#[test]
fn asserted_auth_without_probe_evidence_trips() {
    let surface = spec(
        "declared-never-probed",
        SurfaceBind::Loopback,
        true,
        ProbeOutcome::NotProbed,
        ProbeOutcome::NotProbed,
        Vec::new(),
    );
    let decision = check_surface(&surface, &allowlist());
    assert_eq!(
        reasons(&decision),
        vec![SurfaceReason::AuthAssertedNotVerified]
    );
}

// No declaration and no evidence: nothing to judge, no pass.
#[test]
fn undeclared_auth_without_probe_evidence_trips() {
    let surface = spec(
        "silent-surface",
        SurfaceBind::Wildcard,
        false,
        ProbeOutcome::NotProbed,
        ProbeOutcome::NotProbed,
        Vec::new(),
    );
    let decision = check_surface(&surface, &allowlist());
    assert_eq!(
        reasons(&decision),
        vec![SurfaceReason::ProbeEvidenceMissing]
    );
}

// PLANTED CONTROL B — the dynamic-tools shape: a mount source that
// is an uninterpreted configuration expression, with no recorded
// resolution. Any value the config carries becomes a host mount.
#[test]
fn planted_config_valued_mount_trips() {
    let surface = spec(
        "planted-dynamic-tools",
        SurfaceBind::UnixSocket,
        false,
        ProbeOutcome::NotProbed,
        ProbeOutcome::NotProbed,
        vec![config_value("${PWD}/data", None, "/data")],
    );
    let decision = check_surface(&surface, &allowlist());
    assert!(
        reasons(&decision).contains(&SurfaceReason::MountFromConfigValue {
            source: "${PWD}/data".to_string(),
        }),
        "planted control B did not trip: {decision:?}"
    );
}

// A config value whose recorded resolution lands outside the
// allowlist is the same hole with the paperwork filled in.
#[test]
fn config_value_mount_resolved_outside_allowlist_trips() {
    let surface = spec(
        "resolved-elsewhere",
        SurfaceBind::UnixSocket,
        false,
        ProbeOutcome::NotProbed,
        ProbeOutcome::NotProbed,
        vec![config_value("$DATA_ROOT", Some("/etc/cron.d"), "/data")],
    );
    let decision = check_surface(&surface, &allowlist());
    assert!(
        reasons(&decision).contains(&SurfaceReason::MountFromConfigValue {
            source: "$DATA_ROOT".to_string(),
        }),
        "expected MountFromConfigValue, got {decision:?}"
    );
}

// Literal mounts are not exempt: outside the allowlist they trip,
// and the prefix test is on a path boundary — `/srvx` is not
// `/srv`.
#[test]
fn literal_mount_outside_allowlist_trips() {
    for source in ["/etc", "/srvx/evil"] {
        let surface = spec(
            "stray-mount",
            SurfaceBind::UnixSocket,
            false,
            ProbeOutcome::NotProbed,
            ProbeOutcome::NotProbed,
            vec![literal(source, "/mnt")],
        );
        let decision = check_surface(&surface, &allowlist());
        assert!(
            reasons(&decision).contains(&SurfaceReason::MountNotAllowlisted {
                source: source.to_string(),
            }),
            "expected MountNotAllowlisted for {source}, got {decision:?}"
        );
    }
}

// Oversized evidence is malformed evidence, and malformed evidence
// fails closed rather than being judged partially.
#[test]
fn oversized_mount_list_trips() {
    let mounts: Vec<MountFlow> = (0..=phlow_phlowgard::MOUNTS_MAX)
        .map(|i| literal(&format!("/srv/m{i}"), "/mnt"))
        .collect();
    let surface = spec(
        "mount-flood",
        SurfaceBind::UnixSocket,
        false,
        ProbeOutcome::NotProbed,
        ProbeOutcome::NotProbed,
        mounts,
    );
    let decision = check_surface(&surface, &allowlist());
    assert!(
        reasons(&decision)
            .iter()
            .any(|reason| matches!(reason, SurfaceReason::SurfaceMalformed { .. })),
        "expected SurfaceMalformed, got {decision:?}"
    );
}
