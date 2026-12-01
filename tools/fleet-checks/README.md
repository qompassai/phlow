# tools/fleet-checks

The PH-12 fleet checks as approved named checks for phlow seats:
`theodolite_zero.py`, `toolchain_pin.py`, `tree_freeze.py`, and
`shader_gate.py` (added 2026-12-01, shader-tooling walk Item 5:
build-truth glslc compile of the torogao render3d shader set plus
a spirv-cross reflection diff against the canonical
`paramblocks.json` declaration (walk Items 2+3) consumed from the
workspace tree; no declaration in the tree means NOT RUN and
exit 2, never a pass).
Each is a standalone Python 3 program (stdlib only) with a
documented contract in its module docstring: exit 0 pass, 1 the
gate's condition is false, 2 unproven.

The document of record — the torogao seat (PH-10), the check
contracts, and the recorded gate evidence — is
`docs/FLEET_CHECKS.md`. Behaviour is pinned by
`crates/phlow-checks/tests/fleet_checks.rs`.
