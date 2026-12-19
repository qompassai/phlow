# Tool-Prune — clean-room adaptation for phlow/lupin: DESIGN

- **Commissioned:** 2026-12-09 (Owner ruling 08:00 PT), as a clean-room adaptation of the method in arXiv:2612.12523.
- **Deliverable home:** `~/workspace/tool-prune-20261209/` (this file, the `tool-prune` crate, `fixtures/`, `eval/`, `RECORD.md`).
- **Image-taint class:** none.

## 0. Sources and licence status

| Source | Status |
|---|---|
| Paper, arXiv:2612.12523v1 (Hemanth HM, submitted 2026-12-08) | Read in full firsthand 2026-12-09 (HTML full text, §§1–8 + references). Paper licence: **CC BY 4.0** (arXiv licence icon on the record). |
| Reference code, github.com/hemanth/tool-prune (JS + Python, v0.4.0) | **MIT** per the paper's conclusion (§8). **Not read, not cloned, not consulted.** The adaptation stands on the paper's published method alone; that is what clean-room means here — the paper is a complete enough specification to re-author from, and §2 names every place it is not. |
| Estate pressure numbers | CCR benefit study (`~/workspace/ccr-benefit-study-20261208/STUDY.md`, measured 2026-12-08) and the gunsmith census figures it carries. |

**Trees read for the fit (named, per commission):** phlow at primo `~/.GH/Qompass/phlow`, branch **`pax/proof-bound-grants-20261208` @ `bffd2e1`** (two commits past main `464ca19`; a merge lane is in flight on this branch — this tranche reads it and does not touch it). Lupin at primo `~/.GH/Qompass/lupin`, branch `main` @ `5f05bc9` (read for shape only). Nothing in either tree was modified; the crate is standalone and the phlow integration is an adapter contract (§5), precisely so the merge lane is untouched.

## 1. The estate pressure, in the estate's own numbers

From the CCR study (est. tokens = ceil(chars/4), the estate estimator, used throughout this record too):

- fathom `--profile full`: **260 tools, 207,675 B ≈ 51,918 tok** resident per session that loads it — ≈26% of a 200K window, ≈40% of a 128K local-model window. (Re-measured by this lane 2026-12-09 from the live /opt install: 260 tools, 208,195 B — the fixture in `fixtures/fathom-full-tools.json`.)
- torogao `mcp`: 76 tools, 61,531 B ≈ 15,382 tok (re-measured: 61,683 B; `fixtures/torogao-tools.json`).
- The consumers who pay are phlow's planner→coder→reviewer sessions over rose/local models and primo lane sessions: exactly the compact-window, stateful-harness case the paper's Suite C warns about.
- phlow's own MCP face is 7 tools and lupin's is 6 (CCR §1.3) — neither needs pruning itself. The pressure is the catalogs a phlow session *attaches* (fathom-full above all). Lupin's exposure is the same shape when it acts as a client of fleet catalogs; the layer is therefore built catalog-generic, not phlow-shaped.

## 2. The method, extracted at re-authoring precision (paper §-refs)

### 2.1 Normalization (§2.1)
`normalizeTools()` separates retrieval metadata from the caller's objects: canonical name extracted, the **raw tool object stored untouched** in a registry, and a *rich criteria* text synthesized = description + up to 12 parameter names appended as `(params: k1, k2, ...)`. Pruning returns original objects from the registry — never rewritten schemas.

### 2.2 Feature extraction (§3.1)
`splitIdentifiers()`: expand contractions (`n't → not`), strip possessives, split camelCase / PascalCase / snake_case / dotted identifiers, drop stopwords and bare integers. Per retained token, `addTokenFeature()` emits:
- Porter-inspired stem — weight **1.0**
- raw surface form — **0.55**
- derivational root (strip -ization, -ation, -ition, -tion, -sion, -ment, -ist, -er, -yer) — **0.55**
- character prefixes of length 4 and 5 — **0.16** each
- adjacent stem bigrams — **0.65**

Domain cues:
- **Negation binding:** negation tokens (not, no, never, without) bind to the next content token → `s:un<stem>` at **1.6×**, `w:un<token>` at **1.2×** (separates `git_diff_unstaged` from `git_diff_staged`).
- **Literal detectors (regex):** URI scheme → `scheme` 1.4×, `url` 1.1×; ISO dates / month names → `date` 0.85×; lat/long → `coordinates` 0.9×, `location` 0.55×; currency codes → `currency` 0.85×.
- **Field weights:** name **2.8**, title **2.2**, criteria **1.8**, domain **1.6**, description **1.5**, summary **1.4**, parameter names **1.25**, string enum values (≤20 entries) **1.1**, parameter descriptions **0.7**.

### 2.3 Corpus-IDF Count-Sketch (§3.2)
For a catalog of N tools, per feature f with document frequency df(f):

    idf(f) = ln(1 + (N − df(f) + 0.5) / (df(f) + 0.5)) + 0.25        (1)
    idf₀   = ln(1 + (N + 0.5) / 0.5) + 0.25                            (default for df=0)

Term weight `w̃(f) = (1 + ln tf(f)) · idf(f)` accumulated into a fixed **d = 1024** vector via Count-Sketch with two independent 32-bit FNV-1a hashes: bucket `h₁(f) mod d`, sign `±1` from `h₂(f) mod 2`.

**Unseen-stem damping (queries only):** features absent from the catalog IDF table do not vanish; each contributes `(0.35·idf₀)²` to a norm-damping denominator, plus a baseline `0.15·idf₀²`:

    v̂q = vq / sqrt(‖vq‖² + Σ_unseen (0.35·idf₀)² + 0.15·idf₀²)         (2)

This shrinks out-of-domain queries toward zero norm with no separate classifier.

### 2.4 SRHT rotation, PolarQuant, QJL residual (§3.3)
Deterministic Rademacher sign flip D₁ (LCG, seed 42), then normalized FWHT — `(1/√d)·H_d·D₁·v̂` (3) — orthogonal, so inner products are preserved while coordinate energy spreads uniformly. Per tool vector x_j:

    Δ_j = ‖x_j‖∞ / 7;  q_j,i = clip(round(x_j,i / Δ_j), −7, 7);  r_j = x_j − q_j·Δ_j   (4)

QJL: residual sketched by a second Rademacher diagonal D₂ + FWHT → 1024-bit sign vector b_j packed into 32 u32 words, stored with ‖r_j‖₂. Score estimate for query x_q with its own QJL sketch b_q:

    ŝ_j = Δ_j·(x_q · q_j) + ‖r_j‖₂ · (π‖x_q‖₂ / 2d) · (d − 2·Hamming(b_q, b_j))        (5)

**Calibration:** `p̂_j = σ(13·(max(0, ŝ_j) − 0.21))`.
**Fallback promotion:** a registered fallback entry (e.g. `unsupported_or_none`) is promoted to score 0.32 when zero query stems match, or max ŝ < 0.10, or max ŝ < 0.16 with stem-match ratio ≤ 0.34.

### 2.5 Uncertainty-aware drop-off filter (§4) — `autoSelectCandidates`
Dynamic set size, `|S| ≤ k_max` (default **5**), candidates sorted by descending score:
- **Relevance floor / abstention:** if s₁ < 0.08 (or p₁ < 0.20), return `[]` when `allowEmpty` (else minK tools).
- **Ambiguous-regime widening:** if s₁ < 0.34 (or p₁ < 0.68), relax: relative threshold ρ_rel 0.68 → **0.48**, adjacent-cliff ρ_cliff 0.72 → **0.58**, score floor 0.08 → **0.05**.
- **Stopping rules**, iterating i = 2..min(m, k_max), retain c_i until any triggers:
  1. Floor: s_i < s_floor (or p_i < 0.20)
  2. Dominant margin: s₁ ≥ 0.38 ∧ (s₁ − s_i) > 0.14 (or p₁ ≥ 0.70 ∧ (p₁ − p_i) > 0.20)
  3. Relative ratio: s_i / max(1e-6, s₁) < ρ_rel
  4. Adjacent cliff: s_i / s_{i−1} < ρ_cliff

### 2.6 Confidence-gated dispatch (§4)
`dispatch()`: if the top tool's calibrated confidence ĉ ≥ **τ = 0.85** and a handler exists, invoke it directly — zero LLM turns. Otherwise the fallback path gets the pruned selection for the LLM. The paper is explicit about the boundary: dispatch selects a tool *name only*, it does not synthesize JSON arguments.

### 2.7 Measured trade-offs (paper §5–§6)
- **Retrieval (BFCL_v3_multiple, N=200, 443 tools):** offline TurboQuant Top-5 recall 99.0% @100 tools, 96.5–97.5% @443; identifier-split BM25 baseline 97.5% / 93.5%. Latency 0.040 ms (Rust SIMD) – 1.45 ms (pure Python) per query @100 tools.
- **Agent benchmark (60 tools, 79 queries, 7 LLMs):** TurboQuant Top-5 + LLM: **−87% tokens/turn** (2,026 → 270 on Haiku), accuracy 93.7% vs 97.5% full-context. Cloud Jev Top-3: −71% tokens at matched 97.5%. Gemma 3 1B: 15.2% full-context → 68.4% (TurboQuant) / 96.2% (direct dispatch).
- **Live harness (1,610 Claude Code sessions) — the finding that shapes this adaptation:** per-query *upfront* pruning inside a prefix-cached stateful harness **raises** cost 2.5–3.6× ($0.041 → $0.101/task on 60 tools) because mutating the tool prefix busts the cache. *Deferred* pruning (prune the catalog once, ahead of the deferred registry) on 443 tools **halves** warm-cache cost ($0.042 → $0.022/task) and cuts tokens 26% at matched accuracy. Paper §6 prescription, verbatim in substance: inside long-lived cached sessions, pruning should operate **at session/domain boundaries** or ahead of deferred tool registries.
- **Failure modes (§6):** (a) prefix-cache invalidation (above); (b) **irrecoverable offline retrieval misses** — once the target is outside the returned set the LLM cannot recover it; the paper's misses are pure paraphrases with no shared stems ("what files have I changed so far?" → `git_status`); mitigations named: synonym/domain hints in criteria, or escalating ambiguous queries (s₁ < 0.34) to a semantic tier; (c) direct-dispatch argument boundary; (d) near-duplicate schemas plateau any retriever.

## 3. What the adaptation takes, changes, and refuses

**Takes, re-authored:** normalization with lossless registry (§2.1); the full Tier-1 offline retriever (§§2.2–2.4 — feature weights, IDF sketch, SRHT, PolarQuant + QJL, calibration); the drop-off filter (§2.5) as the set-sizing rule. Tier 1 only: it is zero-dependency, deterministic, offline — the only tier compatible with phlow's local-first safe runtime.

**Refuses:**
- **Tier 3 (cloud Jev).** A per-request cloud classifier inside a local-first runtime is a non-starter, and its calibration is a proprietary model's, not a published constant set. Nothing in tranche 1 phones home.
- **Tier 2 (on-device decision model) — deferred, not refused.** It is the natural escalation tier for the ambiguous regime (the paper's own mitigation for paraphrase misses). Tranche 2 candidate; tranche 1 escalates to the full catalog instead (§4), which is always correct, merely more expensive.
- **Direct dispatch (§2.6).** Not adapted. phlow's runtime discipline is that every tool call is model-proposed, schema-validated, and dispatched through the registry/guard; a name-only fast path that bypasses argument synthesis and validation contradicts that discipline and the paper itself fences it to zero-argument tools and deterministic handlers. The confidence gate is adapted in a different role: as the **escalation** gate (§4).
- **Per-turn pruning.** Refused on the paper's own Suite C evidence. Pruning happens once per session (§4).

**Deviations the paper forces (its spec has gaps; each is recorded, none is silent):**
1. The stemmer is "Porter-inspired" with no rule list. Ours is a small documented suffix stemmer (DESIGN §6.1 of the crate docs); it is an approximation and is labelled one.
2. The LCG behind D₁/D₂ is specified only as "seeded via an LCG with seed=42". Constants are unspecified → bit-exact agreement with the reference implementation's vectors is **not claimed and not possible from the paper alone**. Ours uses the Numerical Recipes LCG constants, recorded in code. The method (seeded Rademacher + FWHT) is the paper's; the stream is ours.
3. FNV-1a is named but its two-hash construction ("two independent 32-bit FNV-1a hashes") is not parameterized. Ours: h₁ = FNV-1a(feature), h₂ = FNV-1a(feature with a domain separator byte) — recorded in code.
4. Field weights assume fields (title/domain/summary) that MCP tools/list entries do not all carry. Mapping for MCP shape: name → name (2.8); description → description (1.5); `title` annotation when present → title (2.2); inputSchema property names → parameter names (1.25); string enum values in the schema → enum values (1.1); property descriptions → parameter descriptions (0.7). The criteria field (1.8) is the synthesized rich-criteria text itself, which in this adaptation is the description + params suffix (the paper's own construction), so it is not double-counted as a separate field.
6. **tf squash.** §2.3 states the paper's term weight as (1 + ln tf)·idf over raw counts. The bag in this implementation stores a *weighted accumulator* a(f) = Σ (emission weight × field weight) rather than a raw count, so the implemented term weight is (1 + ln(1 + a(f)))·idf(f) — always ≥ 0 and monotone in a(f), where the paper's form over fractional accumulators could go negative. Same shape, adapted to what the bag actually holds.
5. **Tool-vector normalization (found during the build, 2026-12-09).** The paper never states a normalization step for tool vectors, but its calibration constants are only coherent on a bounded score scale: the sigmoid midpoint is ŝ = 0.21, the relevance floor 0.08, the ambiguous bound 0.34, the fallback promotion 0.32. Raw corpus-IDF Count-Sketch inner products are not on that scale — they grow with description length (on the fathom catalog, unnormalized scores ran to tens, the calibrated probability saturated at 1.0 for out-of-domain briefs, and the drop-off margin rule cut every session set to a singleton). The reference implementation must therefore normalize somewhere its text does not say. This adaptation L2-normalizes each tool's sketch vector to unit norm before rotation; the query side keeps the paper's eq. (2) damping, which already bounds the query sketch to ≤ 1. First evaluation run without the step vs with it is reported side by side in RECORD.md — the difference is the evidence for the deviation.

## 4. The estate layer: session pruning + confidence-gated escalation

Shape (all of it driven by paper §6's session-boundary prescription):

1. **Catalog ingest.** A session's full catalog is the `Vec<Value>` of tool schemas the host would otherwise hand to `phlow_llm::build_chat_payload` whole (OpenAI function shape or raw MCP `{name, description, inputSchema}` — both normalized per §2.1; originals returned untouched).
2. **Session prune (once).** At session start, the host supplies the session brief (task text; optionally role/domain hints appended as criteria text). The retriever scores the catalog against the brief; `autoSelectCandidates` sizes the set with **k_max raised for session scope** (default 12, configurable — a session needs its whole working set, not one query's Top-5; the drop-off rules still cut the tail). An **always-on core set** (host-configured names — phlow's session-control tools) is unioned in unconditionally: the estate analogue of the paper's fallback promotion, except these are real tools that must never be prunable.
3. **Confidence gate at prune time.** If the brief's top calibrated confidence p̂₁ < 0.20 (the paper's probability floor), the brief does not discriminate this catalog at all → the session starts on the **full catalog** (fail-open; a useless prune is worse than none) and the event is logged. In the ambiguous regime the paper's widened thresholds apply automatically inside the filter.
4. **Runtime escalation.** The pruned set is fixed for the session — *except* growth by escalation, which is append-only and one-directional:
   - When dispatch is asked for a tool **not in the active set**, that is a **wrong-prune incident**: recorded (session, tool, step) *before* any remedy. The remedy: the tool and its retrieval neighbourhood (its own Top-k under a query of its name+criteria) join the active set for the rest of the session.
   - A session accumulating **≥ 3 wrong-prune incidents** escalates wholesale to the full catalog (the prune was wrong about this session, not just unlucky) — also recorded.
   - Escalation is observable in the metrics stream (§5.3), never silent. A wrong-prune is the headline failure metric of this layer; the design goal is that it can never be anecdotal.
5. **What the model sees** is exactly the active set's original schema objects, in catalog order — the same `&[Value]` slice shape `build_chat_payload` already takes.

### 4.1 Why per-session and not per-query, in one paragraph
The paper measured both. Per-query pruning in a cached harness costs 2.5–3.6× *more* despite sending fewer schema tokens, because the tool list is part of the cached prefix. phlow sessions are long-lived planner→coder→reviewer loops over cache-friendly local serving (rose) — the exact harmed configuration. Per-session pruning pays the schema cost once, keeps the prefix stable, and bounds the blast radius of a retrieval miss to an observable, remediable incident instead of a per-turn tax.

## 5. Fit to phlow (and lupin)

**Tree of record:** phlow `pax/proof-bound-grants-20261208` @ `bffd2e1`, primo mirror.

- The payload seam: `phlow_llm::payload::build_chat_payload(&cfg, &messages, tools: &[Value], model)` (crates/phlow-llm/src/payload.rs), called from `phlow_llm::transport`. The tools slice is assembled by the caller from the session's attached servers (via `phlow_mcp::client` `tools/list`) plus `phlow_tools::registry::ToolSpec::to_openai_schema()` for builtins. **The pruner sits between assembly and that call**: `let active: Vec<Value> = session_pruner.active_tools(); build_chat_payload(cfg, msgs, &active, model)`. No payload, transport, or MCP code changes are needed for the integration; it is a caller-side change in the session loop, which is why tranche 1 can be built and evaluated without touching the in-flight merge branch.
- Builtins: phlow-tools' registry is a fixed 3-tool enum (web_search, shell_exec, lsp_check) — these are session-control surface and belong in the always-on core set when a session attaches MCP catalogs beside them.
- phlow's own MCP *server* face (the 8 `phlow_*` tools) is a catalog other clients attach; at 7 tools it is below any useful pruning threshold, and the layer correctly does nothing there (a catalog ≤ k_max + core passes through whole — stated as a rule in the crate).
- **Lupin:** lupin-mcp's own surface is 6 tools (same pass-through rule). Lupin's benefit is as a *consumer* attaching fleet catalogs in its revenue/research workflows; the crate's API is catalog-shape-generic (any `tools/list` JSON), so the same integration applies unchanged. No lupin-specific code in tranche 1 — recorded as a deliberate scope line, not an omission.
- **Style:** the crate follows phlow's Tiger Style conventions as observed in-tree (`#![forbid(unsafe_code)]`, plain-words doc headers with explicit Bounds sections, bounded inputs with named caps, typed errors, no panics on untrusted input) and pins phlow's toolchain (`nightly-2026-09-25`, per phlow's `rust-toolchain.toml`).

### 5.3 Metrics (the observability contract)
Every run of the layer emits typed events (JSONL-serializable):
- `SessionPruned { session_id, catalog_tools, active_tools, full_tokens, active_tokens, top_confidence, fell_back_to_full }` — token counts by the estate estimator over the exact serialized tools array.
- `WrongPrune { session_id, tool, step }` — a dispatch attempted against an absent tool. **Headline metric.**
- `Escalated { session_id, kind: ToolAdded | FullCatalog, incidents_so_far }`.
- `SessionEnd { session_id, steps, wrong_prunes, escalations, tokens_full_catalog_counterfactual, tokens_active_actual }` — the counterfactual is what the full catalog would have cost over the same step count; the difference is the measured saving, stated per session, never projected.

## 6. Evaluation design (run in RECORD.md)

- **Catalogs (fixtures, live-captured 2026-12-09 from the /opt installs on primo):** fathom-full (260 tools — the extreme case) primary; torogao (76) secondary.
- **Battery:** fixed sessions in `eval/battery.json`. A session = a brief (the prune-time text) + an ordered gold tool sequence (the tools a competent operator would call, in order) + a class tag (`direct`, `overlap` for confusable neighbours, `paraphrase` for stem-poor phrasings of the paper's §6 failure class, `ood` for out-of-domain briefs whose gold sequence is empty). Gold names are validated against the fixture catalogs by the harness — a battery entry naming a nonexistent tool fails the run loudly.
- **Arms:** (A) **full-catalog control** — every gold tool trivially callable; token cost = full catalog × steps. (B) **pruned, escalation disabled** — measures the raw irrecoverable-miss rate (the paper's failure mode, priced). (C) **pruned + escalation (the shipped configuration)** — a gold tool absent at its step is a wrong-prune incident; escalation restores it and the session continues; success is then *success-with-incidents*, reported separately from clean success.
- **Reported per arm and in total:** sessions clean / sessions completed-with-incidents / sessions failed; wrong-prune incidents; escalation count and rate; tokens (full-catalog counterfactual vs actual) and % saved; Top-5 recall of each session's *first* gold tool under the brief alone (the paper-comparable retrieval number).
- **Honesty rules:** gold sequences are one competent path, not the only one — set membership is the metric, and a session whose gold tool is absent but a sibling would have served is still counted as a wrong-prune (the layer promised the gold tool's presence, not a workaround). A token saving bought with failed sessions is reported as a negative result, in those words.

## 7. Tranche boundaries
Tranche 1 (this build): the retriever, the drop-off filter, the session pruner with escalation + metrics, the CLI, and the §6 evaluation. Not in tranche 1: wiring into phlow's session loop (adapter contract in §5 is the spec for that follow-on, gated on this evaluation), Tier-2 semantic escalation, per-domain criteria hint authoring for fathom's catalog (the paper's synonym-hint mitigation — the evaluation will show whether it is needed), any change to phlow or lupin trees.
