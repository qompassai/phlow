# Capability doc — phlow

- **Server:** phlow 0.1.3 (`ai.qompass/phlow`)
- **Implementation:** rmcp
- **Protocol era:** 2026-07-28
- **Transport:** stdio
- **Surface of record:**
  - The installed server at `/opt/phlow/bin/phlow` (invocation: `phlow serve`; gunsmith specs generated from source commit `bffd2e1`)
  - This repo's source (`crates/phlow-mcp`)
- **Evidence rule:** every claim below traces to a live probe of the installed server (2026-12-11) or to source in this tree — file named where it matters.
- **Scope:** this doc is descriptive and prescriptive only; it changes no code.
- **Naming note (deliberate, not a defect):**
  - The live wire name is `flow` (`serverInfo.name`, and the `flow_*` tool names), while the agent card and registry title say "Phlow MCP Server".
  - That split is a standing ruling: the `flow_*` wire names are not renamed.
  - In source, `crates/phlow-mcp/src/protocol.rs` states it directly: `serverInfo.name` is `"flow"` for compatibility with existing clients, even though the repository is now named `phlow`.

---

## Format spec — the fixed section set for every fleet capability doc

- Every fleet MCP server carries one capability doc in its repo's docs, following this exact section set, in this order:
  - **0. Header**
    - Server name, version, registry name, implementation, protocol era, transport
    - The surface of record (installed binary / card / specs) and the date of the probe the doc rests on
    - Example:
    ```markdown
    # Capability doc — phlow

    - **Server:** phlow 0.1.3 (`ai.qompass/phlow`)
    - **Implementation:** rmcp
    - **Protocol era:** 2026-07-28
    - **Transport:** stdio
    - **Surface of record:** the installed server at `/opt/phlow/bin/phlow` (probe date 2026-12-11)
    ```
  - **1. Instructions**
    - The server's `instructions` string, drafted to the surveyed pattern (see the fleet instructions survey)
    - First line ≤ 250 chars carrying the key rule (some clients show only the first 250 chars of a deferred server's first line)
    - Call rules paired with skip rules
    - Failure behaviour stated
    - Total ≤ 2,048 chars (the known client truncation ceiling)
    - The doc prints the string verbatim and its two counts
    - Example (excerpt — the string as entered, first and last lines shown):
    ```json
    "instructions": "Run work through phlow only as bounded, named operations: phlow_run for a task, phlow_check only for operator-configured named checks, phlow_status first when state is unknown — never ask phlow to run arbitrary commands.\n…\nRead every isError result and every refusal by name and stop: a refusal is the gate working, not an error to route around."
    ```
  - **2. Capability declarations**
    - Field by field, alphabetical (completions, experimental, extensions, logging, prompts, resources, tools)
    - Current declaration (from a live discover/probe or the code)
    - Recommended declaration
    - The behaviour that backs it — or why it stays undeclared
    - No recommended declaration without the behaviour that backs it
    - Example (one field, entered as phlow enters it):
    ```json
    "tools": {}
    ```
    - Example (the field's doc entry):
    ```markdown
    - **Current:** declared `{}`
    - **Recommended:** keep `{}`
    - **Why:** 7 tools served from the compiled-in catalog (`tool_specs()` in `crates/phlow-mcp/src/protocol.rs`); no `listChanged` (the list is static per build).
    ```
  - **3. Per-tool annotations**
    - A table over *every* tool from a live `tools/list`
    - The four hints (readOnly, destructive, idempotent, openWorld)
    - Current value (or "unset → spec default") and recommended value
    - Each justified by what the tool does in code
    - The meaning of each hint, with its spec citation
    - Example (one tool's row, and the profile it comes from):
    ```markdown
    | phlow_status | T | F | T | F | Pure read: local health, configured models/checks, editor capabilities. |
    ```
    ```json
    "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
    ```
  - **4. Completions candidates**
    - Which prompt arguments / resource-template variables should complete, and from which server-held set
    - If no surface exists where completions apply, the doc says so plainly, with the evidence
    - Example (the exchange a candidate would serve):
    ```json
    → { "method": "completion/complete",
        "params": {
          "ref": { "type": "ref/prompt", "name": "coordinate" },
          "argument": { "name": "agent", "value": "ro" } } }

    ← { "result": { "completion": {
          "values": ["rose"],
          "total": 1, "hasMore": false } } }
    ```
    - Example (the no-surface verdict, as this doc states it):
    ```markdown
    - **Verdict: none.** Live probes return `prompts: []`, `resources: []`, and `resourceTemplates: []` — there is no argument surface a `completion/complete` handler could serve.
    ```
  - **5. Structured-output candidates**
    - Which tools should declare `outputSchema` and return `structuredContent` (schema shape sketched for the top candidates)
    - Which stay text, and why
    - Example (one candidate's declaration):
    ```json
    "outputSchema": { "type": "object", "properties": { "status": { "type": "string" }, "busy": { "type": "boolean" } }, "required": ["status"] }
    ```
  - **6. Gaps summary**
    - The delta between current and recommended, ordered by value
    - The implementation backlog this doc creates
    - Example (one gap entry):
    ```markdown
    - **1. `instructions` is present but covers only one of the seven tools' rules.**
      - Fix: replace the 65-char string with the §1 draft in `INSTRUCTIONS` (`crates/phlow-mcp/src/protocol.rs`). One string, no surface change.
    ```

---

## 1. Instructions

- **Current state: present, but minimal — this corrects the fleet audit's premise.**
  - A live `server/discover` against the installed server returns an `instructions` field:
    - `"Trusted workspace named checks only. Missing checks never verify."` (65 chars, one line)
  - In source, `get_info` (`crates/phlow-mcp/src/handler.rs`) calls `.with_instructions(INSTRUCTIONS)`, and `INSTRUCTIONS` is the same string (`crates/phlow-mcp/src/protocol.rs`).
  - The gap is therefore not absence — it is coverage:
    - The string states the `phlow_check` rule only.
    - It says nothing about `phlow_run` (the destructive write), the attention board's identity and sequence rules, the skip rule, or failure behaviour.
- **Recommended replacement string (DRAFT ONLY — not entered anywhere):**
  - **Counts:** 1,382 chars total; first line 217 chars.
  - **Cite:** [MCP schema — `instructions` on the discover/initialize result](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **What you enter:**

```json
"instructions": "Run work through phlow only as bounded, named operations: phlow_run for a task, phlow_check only for operator-configured named checks, phlow_status first when state is unknown — never ask phlow to run arbitrary commands.\nphlow is the agent runtime's MCP face: phlow_run starts a bounded local planner/coder/reviewer run that can write inside the workspace, so call it only when the user has asked for that work to be done, and treat its report — not its start — as the result.\nphlow_check runs operator-configured named checks only, never arbitrary argv; a check that is not configured does not verify anything, and a missing check is never a pass.\nUse the phlow_attention_* tools to coordinate with concurrent agents: publish your focus with phlow_attention_publish before alignment or decide calls, keep seq advancing (a non-advancing seq is refused as a replay), and read a partner with phlow_attention_focus using the exact agent_id they published under.\nIf the task needs no agent run, no named check, and no coordination, do not call phlow at all.\nAttention calls fail closed when the request carries no client identity; if an attention call refuses for identity, publishing, or a stale snapshot, stop and report the refusal by name instead of retrying blindly.\nRead every isError result and every refusal by name and stop: a refusal is the gate working, not an error to route around."
```

- **Drafting notes** — every rule in the draft traces to the live surface:
  - Named-checks-only is the current string's own rule, kept and moved off the first line only in expanded form; the first line generalises it to all three call classes.
  - `phlow_run` writes: the tool's own annotation profile (§3) and the source comment in `protocol.rs` ("the run's coder phase writes inside the workspace").
  - Attention identity: `caller_name` in `handler.rs` reads the request `_meta` clientInfo; no clientInfo → no identity → attention calls fail closed in the domain dispatch (`crates/phlow-mcp/src/server.rs`).
  - Sequence rule: `protocol.rs` on `phlow_attention_publish` — the board refuses a non-advancing `seq` (replay protection).

## 2. Capability declarations

- **Source:** the live `server/discover` result (installed server, 2026-12-11).
- **Current declarations, as returned:**

```json
"capabilities": {
  "extensions": { "io.modelcontextprotocol/tasks": {} },
  "tools": {}
}
```

- **Net:**
  - The declared set is small and mostly honest.
  - One declaration needs its backing verified — the `tasks` extension (§6 gap 3).
  - The capability-class gap outside this object is the thin `instructions` (§1).

### completions

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - No surface exists for completions to attach to: live `prompts/list` returns `[]` and `resources/templates/list` returns `[]` (see §4).
  - Declaring it would promise a handler with nothing to complete.
- **Cite:** [MCP — Completion](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/completion)
- **What you enter** (only if a surface existed — phlow enters nothing):

```json
"completions": {}
```

### experimental

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - The server offers no experimental, non-standard capability in its discover result.
  - Everything it serves is in the era's core surface or the one declared extension.
- **Cite:** [MCP schema — `experimental` capability map](https://modelcontextprotocol.io/specification/2026-07-28/schema)
- **What you enter** (phlow enters nothing):

```json
"experimental": {}
```

### extensions

- **Current:** `io.modelcontextprotocol/tasks` with `{}`
- **Recommended:** keep only with its backing verified; otherwise drop the declaration (see §6 gap 3)
- **Why:**
  - The declaration is live in discover, but it does not come from phlow's own config: `get_info` (`crates/phlow-mcp/src/handler.rs`) builds capabilities with `enable_tools()` only — the extension is supplied by the rmcp layer.
  - No task-specific handler appears in `handler.rs`; the handler implements discover, list_tools, and call_tool only.
  - Until the rmcp-supplied task behaviour is verified end-to-end, the declaration's backing is unproven — a declaration without demonstrated behaviour is exactly what this doc series exists to catch.
- **Cite:** [MCP — Extensions overview](https://modelcontextprotocol.io/extensions/overview)
- **What you enter:**

```json
"extensions": { "io.modelcontextprotocol/tasks": {} }
```

### logging

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - The server emits no `notifications/message`; diagnostics go to stderr only (`handler.rs`: "stdout is the protocol channel — diagnostics go to stderr only").
  - Logging is also deprecated in the 2026-07-28 era.
  - Nothing to declare.
- **Cite:** [MCP — Logging](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/logging)
- **What you enter** (phlow enters nothing):

```json
"logging": {}
```

### prompts

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - The server defines no prompts (live `prompts/list` → `[]`).
  - Its guidance to callers belongs in `instructions` (§1), not in prompt templates it does not have.
- **Cite:** [MCP — Prompts](https://modelcontextprotocol.io/specification/2026-07-28/server/prompts)
- **What you enter** (phlow enters nothing):

```json
"prompts": { "listChanged": false }
```

### resources

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - Live `resources/list` returns `[]` and `resources/templates/list` returns `[]`.
  - The handler implements no resource surface; there is nothing to declare.
- **Cite:** [MCP — Resources](https://modelcontextprotocol.io/specification/2026-07-28/server/resources)
- **What you enter** (phlow enters nothing):

```json
"resources": {}
```

### tools

- **Current:** declared `{}`
- **Recommended:** keep `{}`
- **Why:**
  - Backed: 7 tools served from the compiled-in catalog (`tool_specs()` in `crates/phlow-mcp/src/protocol.rs`), verified live in `tools/list`.
  - No `listChanged` — the tool list cannot change within a build, so the flag's absence is accurate.
- **Cite:** [MCP — Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **What you enter:**

```json
"tools": {}
```

- **Client-surface context (not a server declaration):**
  - Elicitation is phlow's known client-side gap (fleet conventions audit §13): the server neither elicits nor declares any elicitation surface, and no elicitation code exists in `crates/phlow-mcp`.
  - Operator approval for phlow's runs happens at phlow's own surfaces (CLI/TUI and the A2A face's input-required state, per the agent card), not through MCP elicitation.
  - Nothing in §2 changes because of it; it is recorded so a reader does not mistake the absence for an oversight in this doc.

## 3. Per-tool annotations

- **Source:** live `tools/list` against the installed server — **7 tools**, and every one carries all four hints explicitly.
  - This corrects the fleet audit's premise for this server: phlow does **not** leave its tools unannotated.
  - In source (`crates/phlow-mcp/src/protocol.rs`): annotations are "declared from birth — the GAP-6 delta taken at the rmcp migration; the hand-rolled catalog carried no annotations", and the test `every_tool_carries_full_annotations` asserts all four hints are `Some` on every tool.
  - Three profiles exist:
    - `read_annotations()` = readOnly T / destructive F / idempotent T / openWorld F (status + board reads)
    - `phlow_run` = F / T / F / F
    - `phlow_check` = F / F / T / F, and `phlow_attention_publish` = F / F / F / F
- **Defaults:** "spec default" never applies, because nothing is unset.
- **Cite:** [MCP — Tools (annotations)](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **What you enter — the read profile:**

```json
"annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
```

- **What you enter — the `phlow_run` profile:**

```json
"annotations": { "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false }
```

- **What you enter — the `phlow_check` profile:**

```json
"annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
```

- **What you enter — the `phlow_attention_publish` profile:**

```json
"annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false }
```

- **What each hint means** (spec wording, [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)):
  - **`readOnlyHint`** — if true, the tool does not modify its environment.
    - Default when omitted: **false**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **`destructiveHint`** — if true, the tool may perform destructive updates to its environment; if false, the tool performs only additive updates.
    - Meaningful only when `readOnlyHint` is false.
    - Default when omitted: **true**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **`idempotentHint`** — if true, calling the tool repeatedly with the same arguments will have no additional effect on its environment.
    - Meaningful only when `readOnlyHint` is false.
    - Default when omitted: **false**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **`openWorldHint`** — if true, the tool may interact with an "open world" of external entities; if false, the tool's domain of interaction is closed.
    - The schema's own example: the world of a web search tool is open, whereas that of a memory tool is not.
    - Default when omitted: **true**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **Standing caveat (the schema's own note):** all annotation properties are *hints* — they are not guaranteed to faithfully describe tool behaviour, and clients should never make tool-use decisions based on annotations received from untrusted servers.
    - Cite: [MCP — Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)

### All seven tools

- **Verdict:** the current profile is correct for all seven; no change recommended.
- **Why:** each profile matches the dispatch behaviour in `crates/phlow-mcp/src/server.rs` and the per-tool comments in `protocol.rs`, as itemised in the table.

| Tool | readOnly | destructive | idempotent | openWorld | Justification (from the tool definitions and dispatch) |
|---|---|---|---|---|---|
| phlow_run | F | T | F | F | Bounded planner/coder/reviewer run; the coder phase writes inside the workspace, so destructive updates are possible; a repeat call does more work. Local workspace only. |
| phlow_status | T | F | T | F | Pure read: local health, configured models/checks, editor capabilities; the live call confirms it does not contact the model backend. |
| phlow_check | F | F | T | F | Executes operator-configured named checks (not a pure read — it runs programs), but its contract is verification: additive-only, safe to re-run, local only; never arbitrary argv. |
| phlow_attention_alignment | T | F | T | F | Board read: alignment between the caller's published focus and a partner's, same saliency snapshot only; changes nothing. |
| phlow_attention_decide | T | F | T | F | Board read in effect: computes parallel / serialize / reject against a partner's focus (a stale frame rejects); the decision is returned, not applied — no board state changes. |
| phlow_attention_focus | T | F | T | F | Board read: a partner agent's currently advertised focus. Live-called during the probe: returns `{status, focus}` and changes nothing. |
| phlow_attention_publish | F | F | F | F | Mutates the board, additively (publishes a focus). Not idempotent: the board refuses a non-advancing `seq` (replay protection), so a repeat is a refusal, not a no-op. |

- **openWorld F is correct for all 7:** phlow interacts only with its local workspace, its operator-configured checks and models, and its own coordination board — never with an external or open set of entities.

## 4. Completions candidates

- **Verdict: none — plainly, with the evidence.**
- **Why:**
  - Completions attach to prompt arguments and resource-template variables.
  - Live probes of the installed server return `prompts: []`, `resources: []`, and `resourceTemplates: []`.
  - There is no argument surface a `completion/complete` handler could serve, so the `completions` capability stays undeclared (§2).
- **The near-misses worth recording:**
  - `phlow_check`'s `name` argument is chosen from a server-held set (the operator-configured checks — visible in `phlow_status`'s `checks` list, empty in the probe environment).
  - The `phlow_attention_*` tools' `agent_id` argument is chosen from the set of agents that have published to the board.
  - Both *look* like completions candidates — but completions do not apply to tool arguments, only to prompt arguments and resource-template variables.
  - If phlow ever grows prompts (e.g. a "coordinate" prompt taking an agent argument), that argument becomes the first real candidate, completing from the board.
  - Until then: nothing to build.
- **Cite:** [MCP — Completion](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/completion)
- **What you enter** (the exchange shape, for when a surface exists — phlow serves none today):

```json
→ { "method": "completion/complete",
    "params": {
      "ref": { "type": "ref/prompt", "name": "coordinate" },
      "argument": { "name": "agent", "value": "ro" } } }

← { "result": { "completion": {
      "values": ["rose"],
      "total": 1, "hasMore": false } } }
```

## 5. Structured-output candidates

- **The finding inverts the usual gap:**
  - Every tool result the handler returns already carries `structuredContent`, on success and on tool-level failure alike.
  - None of the 7 tools declares an `outputSchema`.
- **In source:** `call_tool` (`crates/phlow-mcp/src/handler.rs`) sets `structured_content = Some(result)` on every `CallOutcome::Result`, alongside the ASCII-escaped JSON text; dispatch refusals (unknown tool, schema-invalid arguments) stay protocol errors instead.
- **Verified live:** `phlow_status` and `phlow_attention_focus` calls return `structuredContent` keys mirroring their text payloads; no tool in `tools/list` carries `outputSchema`.
- **Recommendation:** declare `outputSchema` for the stable shapes — the emission already exists; the declaration is what lets clients validate and consume the payload as data.
- **Cite:** [MCP — Tools (`outputSchema` / `structuredContent`)](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)

- **Candidate 1 — phlow_status** (the health surface every client reads first; shape observed live)
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "status": { "type": "string" }, "workspace": { "type": "string" }, "trusted": { "type": "boolean" }, "busy": { "type": "boolean" }, "models": { "type": "object" }, "checks": { "type": "array" }, "warnings": { "type": "array" }, "last_report": {} }, "required": ["status"] }
```

- **Candidate 2 — phlow_attention_focus / phlow_attention_alignment / phlow_attention_decide** (small, fixed envelopes observed in source and, for focus, live)
  - Focus returns `{status, focus}`; alignment returns `{status, alignment}`; decide returns `{status, decision}` (`crates/phlow-mcp/src/server.rs`, `execute_attention`).
  - **What you enter** (focus form; the other two substitute their own second key):

```json
"outputSchema": { "type": "object", "properties": { "status": { "type": "string" }, "focus": {} }, "required": ["status"] }
```

- **Candidate 3 — phlow_check** (the verdict is the receipt)
  - Shape per the runtime's check result (`{"status": "ok", "checks": [...]}` in the domain contract tests, `crates/phlow-mcp/src/server.rs`); pin the per-check fields at implementation time.
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "status": { "type": "string" }, "checks": { "type": "array" } }, "required": ["status"] }
```

- **What stays undeclared for now: `phlow_run` and `phlow_attention_publish`.**
  - `phlow_run`'s report shape is the runtime's run report — richer and more variable than the envelopes above (it surfaces through `phlow_status`'s `last_report`); pin it only after the report shape is frozen as a contract, not from one probe.
  - `phlow_attention_publish`'s receipt is small, but its callers are coordinating agents that already hold the focus they published; declaration value is low until a client needs to validate the receipt.
- **What stays text: protocol refusals, deliberately.**
  - Unknown tools and schema-invalid arguments are JSON-RPC errors with preserved codes and messages (`handler.rs`, `refusal_error`) — there is no result payload to schema.
  - Tool-level failures already carry the structured `{status: "error", error: string}` shape as `structuredContent`; the `isError` flag carries the machine-readable part.

## 6. Gaps summary — the backlog this doc creates, ordered by value

- **1. `instructions` is present but covers only one of the seven tools' rules.**
  - The current 65-char string states the `phlow_check` rule and nothing else: a client session learns nothing about `phlow_run` being a destructive workspace write, the attention board's fail-closed identity rule, the advancing-`seq` rule, the skip rule, or refusal semantics.
  - Fix: replace the string with the §1 draft in `INSTRUCTIONS` (`crates/phlow-mcp/src/protocol.rs`). One string, no surface change.
- **2. `outputSchema` declared on 0 of 7 tools while every returned result already carries `structuredContent`.**
  - The payload discipline exists; the declaration doesn't.
  - Fix: pin and declare the stable shapes, `phlow_status` and the attention envelopes first (§5).
  - Pure declaration work against an existing behaviour.
- **3. The `io.modelcontextprotocol/tasks` extension is declared in discover with no verified backing in phlow's own handler.**
  - `get_info` enables tools only; the declaration arrives via the rmcp layer, and `handler.rs` implements no task surface.
  - Fix: verify the rmcp-supplied task behaviour end-to-end and record it here — or stop declaring it. Either outcome closes the gap; an unverified declaration does not.
- **Everything else probed needs no work:**
  - All 7 tools' annotations (explicit, correct, and test-asserted in source)
  - The `tools` declaration
  - The absence of completions, prompts, resources, and logging
  - The `flow` wire name — deliberate under the standing ruling, not a gap
