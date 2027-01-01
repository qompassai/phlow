---
name: phlow-patterns-consult
description: "Consult the estate's phlow pattern catalogue: a registry (cookbook-shaped YAML grammar, estate-authored) of phlow workflow, gate, and MCP tool-use patterns — bounded planner/coder/reviewer, operator-approved checks, phlowgard decide() fold, narrowing-only passports, era guard, single-sourced tool specs — each entry tagged, with a pattern statement, applicability, and its worked estate instance. Includes the design-patterns annex (wannier-shape cells: circuit breaker, saga, CQRS, adapter, bulkhead, and more, each with estate instance and counter-instance) and the rebuild-candidates annex (build-your-own-x categories filtered to estate correspondence, as clean-room brief seeds). Use when designing a phlow workflow, choosing a gate shape, declaring an MCP tool surface, or checking whether a pattern already has an estate instance before inventing one."
metadata:
  content_label: sfw
---

# Phlow Patterns — the estate pattern catalogue

## What this is

A registry of patterns the estate already runs, written down so a
lane designs from precedent instead of re-deriving it. The
registry is the document: `registry.yaml` in this directory, in a
grammar adapted in shape from the openai-cookbook's registry (MIT;
grammar only — no cookbook content, text, or code is carried
here). Every entry is estate-authored: title, slug, tags from a
fixed taxonomy, the pattern stated plainly, where it applies and
where it does not, and the worked estate instance it was distilled
from — or, for the rare speculative entry, the named consumer and
the reason it is banked.

Two annexes ride the catalogue:

- **Design patterns** (`references/design-patterns/`): general
  software patterns as wannier-shape cells — name, forces, estate
  instance, counter-instance — registered in that folder's
  `catalogue.yml`. Which patterns to author was led by
  DovAmir/awesome-design-patterns (no LICENSE file; its README
  asserts CC0 — recorded as asserted, in that folder's
  LICENCE-LEDGER.md). The list contains no pattern text and none
  was taken; every cell is estate-authored. This annex is **not**
  in boudoir: boudoir's Bloch label set is closed and SFW mechanism
  has no lawful label there.
- **Rebuild candidates** (`references/rebuild-candidates.yaml`):
  build-your-own-x categories filtered to verified estate
  correspondence, each an estate-written clean-room brief seed.
  BYOX entries are leads, never evidence; its README-asserted CC0
  covers the index only, and every linked tutorial keeps its own
  terms.

## The two surfaces (dual usability)

- **Through code:** `registry.yaml` and the annex YAML are
  machine-readable; `scripts/validate_registry.py validate`
  checks schema, taxonomy, slug uniqueness, and the
  consumer/speculative rules mechanically, and `prose-scan`
  checks the authored prose against the sources consulted.
- **By hand:** this file's table below is the browsable index;
  the design-pattern cells read as one-page pattern documents.

## Index (registry order)

| Slug | Pattern | Tags |
|---|---|---|
| bounded-planner-coder-reviewer | Bounded planner-coder-reviewer loop | workflow, agents |
| operator-approved-named-checks | Operator-approved named checks | workflow, gate, safety |
| read-only-defaults-explicit-escalation | Read-only defaults, explicit escalation | gate, safety |
| monotonic-attention-board | Monotonic attention board | workflow, mcp, state |
| seed-frozen-splits-sealed-confirmation | Seed-frozen splits, sealed confirmation set | eval, training |
| executable-rewards | Executable rewards | eval, gate |
| one-bounded-change-autoresearch | One bounded change per loop iteration | eval, workflow, training |
| deterministic-gate-fold | Deterministic gate fold (decide()) | gate, safety, authorization |
| narrowing-only-passport-layer | Narrowing-only passport layer | gate, authorization, mcp |
| era-guard-fail-closed | Era guard, fail-closed | mcp, gate, protocol |
| manifest-agreement-gate | Manifest agreement gate | gate, mcp |
| intake-gate-before-first-load | Intake gate before first load | gate, safety, serving |
| single-sourced-tool-specs | Single-sourced tool specs | mcp, protocol |
| identity-bound-publish | Identity-bound publish | mcp, safety, state |
| input-required-operator-approval | Input-required operator approval | workflow, gate, agents |
| declared-vs-live-contract-testing | Declared-vs-live contract testing | mcp, gate, eval |

## Rules

- A new estate pattern earns an entry when it has a worked
  instance; until then it enters as `status: speculative` with a
  named consumer and its reason in the statement, or it does not
  enter.
- No credentials, keys, or provider secrets ever appear in the
  registry or annexes — a pattern that mentions a key describes
  its custody, never its value.
- Bloch: this catalogue is SFW mechanism and lives Qompass-side.
  The registry *grammar* may cross to a separate NTRanch registry;
  this catalogue's content does not cross, and no NTRanch content
  is entered here.
- Amending an entry follows rule 13: a correction is written into
  the entry's record (the lane record that carried it), dated,
  pointing at the correcting evidence — entries are not silently
  rewritten.

## Provenance

Commissioned by the Owner 2026-12-06 (pattern catalogue +
design-patterns annex together; the rebuild-candidates annex rode
the same commission). Sources: the batch-1 review of
openai/openai-cookbook (ADAPT-SHAPE-ONLY), the batch-5 review of
DovAmir/awesome-design-patterns (ADAPT-SHAPE-ONLY, contingent),
and the build-your-own-x mapping review (ADAPT-SHAPE-ONLY banked,
contingent) — all in `~/workspace/repo-review-20261206/`. Lane
record: `~/workspace/pattern-catalogue-20261206/RECORD.md`.

## Outputs

- Artefacts: a consultation answer naming the pattern (or the finding that none fits), its registry entry, its applicability, and its worked estate instance; where a new pattern is proposed, a registry entry in the catalogue's grammar.
- Homes: answers land in the commissioning task's record; registry entries and annex changes land in this skill's registry.yaml and annexes, nowhere else.
- Formats: pattern names and entry ids as they stand in the registry — the machine-readable registry is the contract, prose quotes it.
- Verification: scripts/validate_registry.py validates the registry after any entry change; a cited pattern's estate instance is checked against the live tree before it is quoted.
- Failure output: an explicit no-pattern-fits finding with the reason — never an invented pattern presented as catalogued.
