# phlowgard surface checks — Docker MCP Gateway CVE shapes

Date: 2026-12-07 (commissioned from the Qompass morning rollup, item 5).

## Discovery

Docker MCP Gateway CVE-2026-76092 (container mode: bearer-token auth
middleware never installed) and CVE-2026-76099 (dynamic tools
`mcp-add`/`mcp-config-set` ungated; catalog `Spec.Volumes` templates
expanded with tool-supplied config into `docker -v` bind mounts with
no host-path allowlist) are one lesson in two shapes: **a security
property asserted in configuration is not a property of the running
system, and a config value must never become a host mount without an
allowlist.**

phlowgard now carries the pattern as a pure check, in the same style
as `decide()`: `crates/phlow-phlowgard/src/surface.rs` —
`check_surface(spec, allowlist)`. The checker performs no I/O and
reads no config; the operator feeds it probe *evidence* (an
unauthenticated dispatch probe must have been refused) and a mount
census (literal sources allowlisted by prefix; config-valued
sources pass only with a recorded, allowlisted resolution). Probe
levels are distinguished: catalog disclosure (`initialize` /
`tools/list` answered unauthenticated) is an observation, dispatch
acceptance is the block. Absent evidence fails closed
(`AuthAssertedNotVerified` / `ProbeEvidenceMissing`).

## Estate evidence behind the design

- No Docker MCP Gateway deployment exists on primo or hatch
  (inventory in the commissioning record): no docker CLI/daemon, no
  cli-plugins, an empty `~/.docker/mcp/mcp-toolkit.db` (0 catalog
  servers, 0 working sets), no gateway references in any MCP config
  or compose file, empty podman storage.
- The estate's one network MCP surface (vongola staging gateway
  admin listener, loopback) matches the check's pass-with-observation
  shape exactly: config declares an operator token, an
  unauthenticated `tools/call` was refused at dispatch
  ("operator authorization required"), and `tools/list` was answered
  unauthenticated — hence the catalog/dispatch split.

## Affected paths

- `crates/phlow-phlowgard/src/surface.rs` (new)
- `crates/phlow-phlowgard/src/lib.rs` (module, re-exports, bounds
  `MOUNTS_MAX` / `ALLOWLIST_MAX` / `MOUNT_PATH_BYTES_MAX`)
- `crates/phlow-phlowgard/tests/surface_checks.rs` (new; half
  validation, half adversarial; planted controls trip
  `AuthProbeAccepted` and `MountFromConfigValue`)

Branch `pax/phlowgard-surface-checks-20261207`, commit `53dd9f2`.
Not pushed.

## Validation

- Baseline on main first: `cargo test -p phlow-phlowgard` green.
- After: `cargo test -p phlow-phlowgard` — 13 unit + 15 gate
  scenarios + 11 surface checks, all passing.
- `cargo clippy -p phlow-phlowgard --all-targets` — no warnings.
- `cargo fmt -p phlow-phlowgard` applied.
