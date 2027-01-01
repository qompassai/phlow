# Current Work

phlow: AI Flywheel

Rendered from the wannier `rmcp/mcp-app-repo` cell (the consolidated fleet-shape template) for the qompassai account, applied to this existing repo by the fleet repo-enablement sweep of 2026-12-22.
Registry name: `io.github.qompassai/phlow`.

## Status

- Enablement sweep 2026-12-22: MCP class B; .agents tree at the wannier cell shape (lane general, roadmap kind=mcp, baseline 0.1.0).
- SCIP: setup already present of record (script/justfile recipe/indexing doc); unchanged.
- Phase 1 of `.agents/roadmap.md` is the open work: make the baseline green, then curate what 1.0 means here.

<!-- Folded from .ai/memory/current.md at the 2027-01-01 .ai-to-.agents conversion (fleet residue census, Owner ruling 2027-01-01 14:04:40 PT); the text below is preserved verbatim from the .ai file. -->

# Current Work — phlow

Python agent runtime being ported to Rust. CLI/TUI/MCP share one safe runtime.

## Active (2026-10-04)

- **Rust port**: `main` is the port branch. tiger-style-rust. Phase 5 in
  progress. Nightly + rust-analyzer + clippy installed.
- **Standing push auth** (2026-09-28): Push to qompassai/phlow `main` ONLY
  when the exact tree pushed is build-green + tests-passing on primo.
  GitHub Git Data API (no HTTPS git auth on VM). Byte-identical,
  force=false. Verify origin/main == local after each push. Confirm via
  ls-remote (beware stale remote-tracking refs in shallow clone).
- **Pre-existing bugs**: none open. The three recorded 2026-10-04 are
  closed: package-linux.sh basename collision (fixed `37ebe94`,
  verified on main 2026-10-12); path-dep version requirements
  (completed `8cb5aab` — the last two, both on phlow-trainlab);
  task_244/245 subprocess-timing flakes (observations hardened to
  poll-until-state, `5e40406`).
- **Staged** (each needs one-time auth): (2) diver flip + push,
  (3) land rework + push, (4) delete flow/ + Python packaging (destructive,
  git-wip-guard). (1) smoke done.
- **Serve smoke**: MCP handshake byte-identical to Python flow serve
  (protocolVersion 2025-11-25). Tool-schema/error-semantics parity is
  follow-up.

## Standing rules

- ALL cargo on primo. Sandbox `~/workspace/repos/phlow` is stale/damaged —
  primo is source of truth.
- Probe the real Python for contract parity, not code-reading.
- Half adversarial / half validation testing. MITRE ATLAS gambit for
  feasible techniques.
