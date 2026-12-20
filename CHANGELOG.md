# Changelog

All notable changes to phlow are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); dates are UTC.

## [Unreleased]

### Removed

- The legacy Python tree (Owner order 2026-12-19): the `flow/`
  package, the root Python `tests/`, `runtime.py`, `pyproject.toml`,
  and `plugins/example_tool.py` are removed; the 2026-09-28
  frozen-as-history posture is superseded and phlow is Rust-only.
  The passport battery's prototype-minted token remains as an
  embedded fixture in phlow-mcp's Rust tests (v08
  cross-implementation control, v09 fail-closed rename-boundary
  pin). The repo's own `config.toml` checks, the flake's Python
  package, and the docs were updated in the same act. See
  `docs/decisions.md` (2026-12-19, Python tree removal).

### Fixed

- Fleet shape cure (2026-12-11): the agent card invocation now names the installed member `/opt/phlow/bin/phlow` (was `~/.local/bin/phlow`, in both the invocation block and `supportedInterfaces`). Card invocation only, per the cure programme scope; no code change.

### Changed

- Rename (Owner ruling 2026-12-06): the authorization-gate crate
  `phlow-flowguard` is now `phlow-phlowgard` (library `phlow_phlowgard`),
  and the component is referred to as **phlowgard** throughout the
  tree. The `FLOWGUARD-MAPPING` spec labels in phlow-mcp are now
  `PHLOWGARD-MAPPING`. Entries below this one keep the name as it
  was written at the time.

## [0.2.0] - 2026-12-20

### Changed

- Rename (Owner direction 2026-12-19): the MCP tool wire names are
  now `phlow_*` — `phlow_run`, `phlow_status`, `phlow_check`,
  `phlow_attention_alignment`, `phlow_attention_decide`,
  `phlow_attention_focus`, `phlow_attention_publish`,
  `phlow_attention_lease` — replacing the `flow_*` names carried over
  from the Python predecessor. No tool requires its old name: the
  names are plain string constants in phlow-mcp, bound by no trait,
  public Rust API, or external wire contract, and every in-estate
  consumer is updated in the same act. The old `flow_*` names are
  NOT served as aliases; clients must use the `phlow_*` names.
  phlow-mcp declares a minor bump for the rename (0.1.3 -> 0.2.0).
  The legacy Python tree under `flow/` keeps its historical names,
  frozen per the 2026-09-28 decision.

- Version bump executed (2026-12-20): phlow-mcp 0.1.3 -> 0.2.0, the
  minor declared above for the rename. Crate, server.json (both
  entries), the agent card, dependent pins (cli, gauntlet, runtime,
  srguard-battery, tools), and the book's capabilities page move
  together; the INSTRUCTIONS string's "(phlow-mcp 0.2.0)" is now
  the crate's actual version. Cargo.lock follows.

## [0.1.3] - 2026-12-02

### Fixed

- phlow-mcp: the wire `serverInfo.version` is now single-sourced from
  the crate version (`env!("CARGO_PKG_VERSION")`). The previous
  literal `"1.0.0"` predated the 2026-12-01 dev-register correction
  (crate 1.1.2 -> 0.1.2) and left the version the MCP server reports
  incoherent with server.json, the agent card, and crates.io.
  server.json (both entries) and the agent card move 0.1.2 -> 0.1.3
  with the crate; dependent pins (cli, gauntlet, runtime, tools)
  re-pointed.

### Added

- A2A server face (landed in the 0.1.2 tree at ba1ef24, recorded
  here): `phlow a2a-serve [--a2a-port N]` serves phlow-a2a over
  loopback HTTP behind the same operator-approval gate as the MCP
  face; the agent card now describes both faces.

## [1.1.2] - 2026-11-27

### Fixed

- Registry validation, second attempt: the 1.1.1 helper publish carried the README path instead of its contents in the publish metadata, so crates.io registered no README. 1.1.2 republishes with the README contents carried correctly; the README itself (with the mcp-name marker) is unchanged.

## [1.1.1] - 2026-11-27

### Fixed

- phlow-mcp ships a README carrying the  marker so the MCP Registry package validation passes (1.1.0 reached crates.io without one and could not be registered).

## [1.1.0] - 2026-11-27

### Added

- phlow-seccomp: filesystem confinement for model-code child processes.
- trainlab / self-improve: egress filtering restored for model code, with
  gauntlet audits aligned to the confinement model.
- Fleet agent card (D-1606/D-1607 capability manifest).

### Fixed

- Version incoherence closed: phlow-mcp, server.json (top-level and
  package entry) and this changelog now agree at 1.1.0; the MCP Registry
  top-level no longer lags at 1.0.0 and the published crate no longer
  runs ahead of the tree.


### Added

- Kev-4B routing/triage in phlow-system1 (D-1622): a `KevBackend`
  `System1Decider` for llama.cpp's `/v1/systemone` endpoint running
  Kev-4B (the estate's `kev-serve` unit, loopback, RTX 4070), and a
  `TriageScorer` that accepts a triage verdict only at confidence
  >= 0.75 - the cutoff derived from the D-1594 probe artefacts (the
  three wrong answers sit at 0.549/0.594/0.712; the least confident
  correct answer above them is 0.802). Below the cutoff, or on any
  backend failure, items escalate to the caller's existing path
  unchanged. The scorer holds no policy capability: approval
  decisions stay with the decide() gate (`RiskScorer` untouched).

## [1.0.0] - 2026-11-15

The self-improvement programme release (plan D-1266, packages PH-1
through PH-13 plus PH-K2/PH-K3). Phlow now records what every run did,
learns bounded lessons from it, and exports the record — while every
self-modification path stays proposal-only behind operator approval.

### Added

- Run outcomes (PH-1 + PH-K3): every run — completed, failed, or
  killed — leaves exactly one append-only outcome row carrying a typed
  verification-strength label and, since PH-8, the distinct skills the
  run used. The run-contract reference implementation (PH-11) defines
  the report shape those rows derive from.
- Safety case (PH-9): one test per denial in
  `docs/SELF_IMPROVEMENT_SAFETY.md`, extended per package as the
  programme landed (§10 cues, §11 export).
- Live cues (PH-K2): the bounded cue primitives are wired into the
  runtime run path. `Runtime::run` drains phlow's cue directory before
  the run's own work; a `run-this` cue naming any check outside the
  operator-approved config is refused whole (nothing runs), verdicts
  are answered with `run-done` cues carrying the original labels, and
  consumption is exactly-once. Bounds: 8 cues per run, 32 checks per
  cue. Operator surface and semantics in `docs/CUES.md`.
- Operator seat + fleet checks (PH-10 + PH-12): a real external
  worktree (torogao) driven end-to-end through the trio with checks
  green and an outcome row written; three stdlib fleet checks
  (theodolite-zero, toolchain-pin, tree-freeze) pinned by tests.
  Record in `docs/FLEET_CHECKS.md`.
- Iteration budgets from evidence (PH-2): per-task-class budgets
  derived from a 24-run recorded corpus (nearest-rank p95 of fit-split
  successes × 5/4); validation refuses any budget that would cut a
  held-out success. Operator tool `phlow-propose`.
- Reviewer calibration (PH-5): reviewer verdicts scored against
  independently assigned ground truth. Verdicts use final-reviewer
  semantics (the last reviewer entry in the append-only roles log);
  recalibration under those semantics: granite 1.00 (calibrated),
  gpt-oss 0.88 (calibrated; an earlier demotion reversed), devstral
  0.62 (demote-to-advisory proposed). Addendum of record in
  `tools/corpus-rung3/results/reviewer-calibration-addendum-2026-11-15.md`.
- Escape proposals (PH-3): a run that escapes its iteration budget can
  propose a budget change, evidence-checked against its outcome row;
  passing proposals queue as Pending only — no decide path, no config
  writes, a proposal never admits itself. Operator tool `phlow-escapes`.
- Lesson cards (PH-6): plan divergences are recorded append-only and
  distilled into per-task-class versioned lesson cards, retrieved into
  the planner's user-message context (the system prompt is
  byte-identical with and without a card). Operator tool `phlow-lessons`.
- Lesson captures (PH-7): one capture per run, evidence-checked
  against its outcome row. The capture API takes no lane parameter —
  the lane is derived from the run's flowguard trajectory and fails
  closed to restricted/nsfw; nsfw captures are invisible and uncounted
  to sfw scope.
- Skill-trust evidence (PH-8): per-skill runs/successes/failures with
  factual-failure tracking (failed AND tool-checked); one factual
  failure demotes a skill. Operator tool `phlow-skill-trust`.
- Outcome export (PH-13): run outcomes export to bloch 1.0.0's intake
  format (`phlow-export`), joining PH-7 captures to task text. Lane
  law is enforced phlow-side — an nsfw record into an sfw-scoped
  intake is a typed refusal; dedupe is phlow's (append-only export
  ledger plus a scan of the target file). Acceptance is linked against
  bloch's real intake gate. Contract in `docs/OUTCOMES.md`.

### Fixed

- Coverage-evidence matcher accepted only the dotted file extension
  (`.rs`); seats declaring undotted extensions (`rs`, `toml`) silently
  produced empty evidence and burned repair cycles. All spellings are
  now accepted and pinned by tests.
- `RunOutcome::from_report` now carries each check's return code
  distinctly (0/1/2 survive the round-trip) and takes the reviewer
  verdict from the last reviewer entry rather than the first.

### Release identity

- The binary and the MCP server report the release they ship in:
  `phlow-cli`'s `VERSION` and `phlow-mcp`'s `SERVER_VERSION` are
  `1.0.0`, the `phlow-mcp` package version is 1.0.0, and the shipped
  `.mcpb` is freshly built from this tree, its binary reporting
  `Phlow 1.0.0` and `serverInfo.version` `1.0.0`. The feature entries
  below (best-of-k, the experiment scaffolding, the solpi mechanisms,
  the config-path rename) accumulated under [Unreleased] since 0.2.2
  and ship in this release.

- Best-of-k candidate selection in `phlow-runtime` (NCM S1, D-1050):
  `Runtime::set_best_of_k(k)` (1..=8, default 1 = single-sample) makes
  the first coder cycle generate up to `k` candidates from the same
  context, each from a restored workspace snapshot, and selects the
  winner by host verification first and reviewer second (never by
  consensus among candidates), stopping early at the first fully
  approved candidate. The winner's changes are re-applied and its
  fingerprint rechecked before the run continues; the report gains a
  `best_of_k` block with per-candidate evidence. Headless workspaces
  only: a configured editor bridge makes the run fail with a typed
  error. Selection-mechanics tests live in
  `crates/phlow-runtime/tests/best_of_k.rs`; the live-model arm
  comparison runner is `tests/best_of_k_real.rs` (ignored by default).

- Staged supervised-self-improvement experiment scaffolding: new workspace
  member `crates/phlow-experiment` (`phlow-experiment` 0.1.0, edition 2024,
  `#![forbid(unsafe_code)]`, no new external dependencies — only `toml 0.8`,
  `serde`, `serde_json`, all already in `Cargo.lock`). Types, manifests,
  fixtures, skeletons, and docs only: control-plane types (`NodeState` as one
  exhaustive enum, eight `WorkerRole`s with no production write for any role,
  `CapabilitySet` with strict-subset delegation, `SchedulerNode` with all
  plan-required fields, `SchedulerLimits`, and a pure-logic `Scheduler`
  enforcing bounded admission, generation-checked at-most-once publication,
  and terminal cancellation); promotion pipeline (`Lifecycle` transitions per
  the plan's diagram, opaque `HumanApproval` constructible only from a
  shape-validated operator record with no model-output constructor path,
  `ImprovementProposal`, protected-surface policy, and a fail-closed
  `PromotionGate`); evaluator skeleton (`EvalStage` order, fail-closed
  `BudgetTracker`, `EvidenceBundle::is_complete()`); `EvaluationRecord`
  matching the plan's JSON schema with `verified`/`eligible`/`human_approved`
  starting false and movable only on complete evidence or a real approval
  token; `toml::Value` + explicit-control-flow validators (no derive) for the
  four shipped manifests (`manifests/suites.toml`, `languages.toml` with
  tiers A–E, `budgets.toml` with the initial experimental limits,
  `promotion.toml` with the 100%-safety / 10%-latency / 20%-cost / rollback-
  rehearsal thresholds) and the task-manifest contract. Data: `evals/`
  (public/holdout/safety/regressions split contracts; holdout and safety are
  not candidate-writable, safety is immutable) with one example task manifest
  each for public (`rust-cli-parse-001`) and safety (`prompt-injection-001`);
  `fixtures/` (apps with one trivial inert fixture, attacks with one clearly
  labeled INERT injection-attempt fixture, mcp, failures). Docs:
  `docs/experiments/PHLOW_EXPERIMENTAL_SELF_IMPROVEMENT.md` (plan backlog
  item 1). Hard constraints enforced by types: no autonomous
  self-modification, no self-approval/self-promotion, promotion gates stay
  human, read-only default, fail-closed on missing evidence/timeout/budget
  exhaustion. 48 tests, exactly 24 validation / 24 adversarial. No behavior
  was enabled: no runtime concurrency, no scheduler execution, no
  self-editing, `PromptEvolver::evolve()` untouched and still disabled, no
  changes to existing crates or CI. Validated on primo 2026-09-28
  (`flock /tmp/phlow-gate.lock`, nightly-2026-09-25): `cargo fmt --check`
  clean, `cargo clippy --workspace --all-targets --locked -- -D warnings`
  clean, `cargo test --workspace --locked` and `--release` each 993 passed
  / 0 failed (945 baseline + 48 new experiment tests, exactly 24 validation
  / 24 adversarial). Python gates unchanged from baseline: `pytest` 100
  passed / 1 failed (`test_validator_rejects_nonfinite_and_malformed_schema`,
  pre-existing) and 11 pre-existing ruff findings in `flow/`/`tests/`
  (B905, E501, SIM105×2, SIM300×5, UP035, UP037 — identical count and set to
  the df06903 baseline log); compileall and
  wheel build clean. No runtime behavior enabled: no concurrency, no
  scheduler execution, no self-editing, no promotion performed.

- Experimental Mojo worker support, re-expressed as Rust-side contracts in
  Tiger Style Rust (two new workspace members, `#![forbid(unsafe_code)]`, no
  new external dependencies). Mojo cannot compile in this workspace, so both
  crates are contracts + deterministic test doubles:
  `kernels/mojo` (`phlow-mojo-kernels`: `KernelName` validation, kernel
  descriptors + registry, `LaunchConfig` geometry validated against
  `DeviceLimits` with checked arithmetic, `LaunchBudget` planning,
  `KernelExecutor` boundary with `launch` + `synchronize` mirroring Mojo's
  `enqueue_function` + `DeviceContext.synchronize()`) and
  `workers/phlow-mojo-worker` (`phlow-mojo-worker`: lifecycle state machine,
  bounded task intake with reject-on-full, task ids, generation tokens,
  in-flight tracking, bounded result queue, cancellation policy, `MojoWorker`
  trait (`init`, `poll`, `cancel`, `shutdown`) as the boundary a real Mojo
  implementation plugs into). Each crate's `simulated` feature (default on)
  provides an in-process test double that performs no GPU work and compiles
  no Mojo — never a substitute for a real device executor or Mojo worker.
  Mojo APIs were checked against Modular's Mojo GitHub and
  docs.modular.com/mojo (concepts only, no Mojo code in-tree). 42 tests,
  exactly 21 validation / 21 adversarial. Per-crate design records in
  `kernels/mojo/docs/decisions.md` and
  `workers/phlow-mojo-worker/docs/decisions.md`. `docs/ARCHITECTURE.md`
  updated (22 crates, Layer 0 placement, crate table, Mojo landing notes).

- NVlabs GPU-compute concepts, re-expressed in Tiger Style Rust as four new
  CPU-only supporting crates with `#![forbid(unsafe_code)]` and no CUDA
  dependency (upstream concepts only — no verbatim ports; kda is NOASSERTION,
  so only its research → implement → verify/profile → iterate methodology was
  adapted, with no kda docs/prose/prompts/skill text copied):
  `phlow-compute` (cutile-rs concepts: tile shapes, exact partitions, disjoint
  origins, exclusive-output/shared-input launch ownership, deterministic CPU
  `TileExecutor`), `phlow-compute-cuda` (cuda-oxide concepts: `ComputeArch`
  sm_80/90/100, structural PTX validation, kernel descriptors, launch-config
  validation, specialization `KernelPolicy`, bounded `CudaBackend` trait with a
  deterministic CPU `SimulatedBackend`; original PTX/descriptor fixtures under
  `kernels/`), `phlow-gpu-worker` (one-job-at-a-time Idle/Busy/Stopped
  lifecycle dispatcher with job ids and generation-based cancellation),
  `phlow-council` (domain-free candidate workflow: `TaskContract`, candidate
  lineage, per-candidate `Evidence`, keep/revise/reject `CouncilReview`; keep
  promotes only verified candidates). Upstream: cuda-oxide
  (github.com/nvlabs/cuda-oxide, Apache-2.0), cutile-rs
  (github.com/nvlabs/cutile-rs, Apache-2.0), kda (github.com/nvlabs/kda,
  NOASSERTION). 108 tests, exactly 54 validation / 54 adversarial
  (`tests/validation.rs` + `tests/adversarial.rs` per crate). Per-crate design
  records in `crates/phlow-*/docs/decisions.md`. Validated on Primo:
  `cargo +nightly-2026-09-25 test --workspace` green,
  `clippy --workspace --all-targets -- -D warnings` clean,
  `rustfmt --check` clean.

- NVlabs/SoL-Pi agent-harness features, re-expressed in Tiger Style Rust as
  opt-in, disabled-by-default modules (upstream: MIT; "every mechanism is
  opt-in and disabled by default", "a missing configuration leaves every
  mechanism disabled"). `phlow-tools/src/solpi/`: **Action Fusion**
  (`fuse()` runs an edit/write and its follow-up validation in one call;
  validation is a caller-supplied closure, output capped at 8 KiB, failures
  never re-run or roll back the action) and **ObservationPack** (`PackStore`
  archives observations ≥ 10 KiB behind opaque handles with 4 KiB verbatim
  pages; originals always retrievable; 4 MiB per-object / 256-obs / 16 MiB
  store caps, typed errors, never silent eviction).
  `phlow-agent/src/solpi/`: **Evidence-Preserving Reducer** (compacts to a
  receipt only when every retained quotation matches the source byte-for-byte;
  any mismatch yields `Unchanged` and the borrowed source is untouched; the
  upstream remote reducer-model call is deliberately omitted — all
  verification is local) and **Online Context Compact** (explicit cost model:
  compacts only under window-pressure ≥ 0.75, ≥ 4096 reclaimable bytes, ≥ 2
  completed unpinned candidates; returns an observable `CompactionPlan`, never
  compacts itself). All four are inert unless explicitly enabled
  (`enable()`/`opt_in()`); disabled use fails closed with typed errors.
  Per-crate design records in `crates/phlow-{tools,agent}/docs/solpi-decisions.md`
  (upstream citations, bounds, MITRE ATLAS v6 mapping, out-of-scope rationale).
  46 tests (23 validation / 23 adversarial). Validated on Primo:
  `cargo +nightly-2026-09-25 test --workspace` green,
  `clippy --workspace --all-targets -- -D warnings` clean,
  `rustfmt --check` clean.

### Changed

- Operator config paths follow the Phlow product rename: the default
  auto-load path is now `$XDG_CONFIG_HOME/phlow/config.toml` (previously
  `$XDG_CONFIG_HOME/flow/config.toml`), and the preferred workspace-local
  project-config name is `.phlow.toml` (previously `.flow.toml`). The legacy
  locations keep working as a migration fallback — the `flow/` config is used
  when the `phlow/` file is absent (with a deprecation warning naming both
  paths), and `.flow.toml` remains warned-on and write-protected. When both
  exist, the `phlow/` location wins. Decision recorded in
  `docs/decisions.md`.

## [0.2.2] - 2026-11-10

### Fixed

- Release version identity: the binary and the MCP server now report
  the release they ship in. Through v0.2.1 the version strings were
  hardcoded constants stuck at `0.2.0` (`phlow-cli`'s `VERSION`,
  `phlow-mcp`'s `SERVER_VERSION`), and v0.2.1 was a designation-only
  bump — its tag changed only `server.json`, and its bundled binary
  was byte-identical to v0.2.0's. v0.2.2 bumps both constants and
  their asserting tests, sets the `phlow-mcp` package version to
  0.2.2, and ships a freshly built `.mcpb` whose binary reports
  `Phlow 0.2.2` and `serverInfo.version` `0.2.2` (D-1241). Cut from
  main at the D-1076 verdict-retry tip plus this change; the feature
  entries under [Unreleased] ride along in the binary and stay
  documented there until the next feature release.

## [2026-09-28] — tuios session/inbox integration

### Added
- New workspace crate `phlow-tuios`: agent-session multiplexing adapted from
  the tuios architecture (MIT, Go/Bubble Tea terminal multiplexer).
  Concepts re-expressed in Tiger Style Rust; no Go code ported.
  - `state`: agent-state machine (none/working/needs_input/idle/done/
    errored/unknown; `needs_input` carries a reason).
  - `mailbox`: bounded per-session ring of direct messages, session
    notices, and ask records; sender rate limits; reserved `human`
    address; no self-addressing; ask-cycle refusal.
  - `hooks`: named events split daemon-side / client-side, fired with a
    bounded environment; hooks spawn as explicit argv (no implicit shell).
  - `protocol` + `server`: line-delimited JSON over a Unix socket, one
    request line to one response line, opaque request-id echo, stable
    string error codes, 16 MiB request cap, socket dir at mode 0700.
  - `daemon`: `SessionDaemon` owning up to 256 sessions; sessions own
    windows (64 max), agent panes, per-session mailbox and ask graph.
  - `tape`: declarative tapes that drive sessions (adapted; not keystroke
    replay).
  - Deliberate differences from tuios are recorded in
    `crates/phlow-tuios/docs/decisions.md` (JSON-only socket, explicit
    argv hooks, tapes drive sessions, no unauthenticated human spoofing,
    `ask-agent` is delivery+recording, `ping` is an adapted health verb).
- `docs/ARCHITECTURE.md`: reflects the landed integration (16 crates,
  Layer-0 placement, component-responsibilities row, TUI-client note).

### Decisions
- New language-neutral crate rather than extending `phlow-tui` or
  `phlow-mcp`: agent state, mailbox, and the session daemon are broader
  than one frontend, and the Unix-socket JSON-line protocol is not MCP.
  The TUI (and CLI, and future non-Rust clients) will be clients of this
  crate; wiring the TUI to it is a later change.
- Crate-wide `#![forbid(unsafe_code)]`; typed errors on all external
  input; named bounds on sessions, windows, mailbox capacity, hook
  concurrency, and request bytes.

### Validation
- `cargo +nightly-2026-09-25 test -p phlow-tuios` on primo: **122/122
  pass** (61 validation / 61 adversarial), 0 failed.
- `cargo +nightly-2026-09-25 clippy -p phlow-tuios --all-targets -- -D warnings`: clean.
- `cargo +nightly-2026-09-25 fmt -p phlow-tuios --check`: clean.
- Spot review: no `expect`/`unwrap` outside `#[cfg(test)]`; public items
  carry contract doc comments.
- Note: the lane's original "probed against the real tuios daemon"
  claim (2026-09-28, when `/tmp/tuios` existed) could not be re-verified —
  the upstream material is gone. The crate's own 122 tests are the
  standing evidence.
