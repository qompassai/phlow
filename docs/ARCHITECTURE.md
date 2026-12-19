# Phlow Architecture

A map of the Rust workspace as it actually is: every node and edge below is
derived from the tree — the `Cargo.toml` workspace member list, each crate's
`path` dependencies, and the real module layout under `crates/*/src`. Nothing
here is aspirational: the CS1 (contrastive System-1) scoring and tuios session/inbox integrations have
landed and are reflected below. Remaining planned work (Mojo workers, SoL-Pi
harness features, NVlabs GPU-compute adaptations) is tracked separately and
this file will be updated as those integrations land, with a final accuracy
pass at the end of the program.

Derivation (re-run to check drift):

```sh
# workspace members
grep -A40 'members' Cargo.toml
# intra-workspace edges (path = "../..." deps)
grep -rn 'path = "\.\./' crates/*/Cargo.toml
# module layout
ls crates/*/src
```

The workspace is 22 crates: the 14 port crates plus `phlow-inference`,
`phlow-tuios`, `phlow-compute`, `phlow-compute-cuda`, `phlow-gpu-worker`,
`phlow-council`, `phlow-mojo-kernels`, and `phlow-mojo-worker`, supporting
crates that are not part of the port and are not covered by the
Python-parity gates.

## System architecture

Top-to-bottom: entry surfaces, the runtime core, the agent loop, the
capability crates it drives, the foundation everything stands on, and the
processes outside the trust boundary.

```mermaid
graph TB
    classDef entry fill:#1d3557,stroke:#a8dadc,stroke-width:2px,color:#ffffff
    classDef core fill:#2d6a4f,stroke:#d8f3dc,stroke-width:2px,color:#ffffff
    classDef agent fill:#7b2cbf,stroke:#e0aaff,stroke-width:2px,color:#ffffff
    classDef cap fill:#9c6644,stroke:#ffdcb8,stroke-width:2px,color:#ffffff
    classDef base fill:#495057,stroke:#dee2e6,stroke-width:2px,color:#ffffff
    classDef support fill:#3a506b,stroke:#a8dadc,stroke-width:2px,color:#ffffff
    classDef ext fill:#0b525b,stroke:#90e0ef,stroke-width:2px,stroke-dasharray:5 5,color:#ffffff

    subgraph ENTRY["Entry surfaces"]
        CLI["phlow binary<br/>run · serve · check · status · tui"]
        MCPIN["MCP clients<br/>JSON-RPC frames over stdio"]
        NVIM["Neovim<br/>reverse requests over private socket"]
        TERM["Terminal<br/>TTY"]
    end

    subgraph RUNTIME["Runtime core"]
        RT["phlow-runtime · Runtime<br/>owns config, agents, tools, reports, shutdown"]
        TRANS["transport<br/>http via reqwest · msgpack via rmpv"]
    end

    subgraph AGENTLOOP["Agent loop"]
        ORCH["phlow-agent · Orchestrator<br/>planner → coder → verification → reviewer<br/>bounded iterations<br/>contrastive System-1 scoring · best-of-N verifier"]
        CTX["context · memory<br/>rusqlite-backed"]
    end

    subgraph CAPS["Capabilities"]
        TOOLS["phlow-tools<br/>file_ops · shell · lsp_check · web_search · registry"]
        CHECKS["phlow-checks<br/>operator-approved named checks, exact argv"]
        LLM["phlow-llm<br/>Ollama backend · loopback only"]
        MCPSRV["phlow-mcp · server<br/>tools: phlow_run · phlow_check · phlow_status"]
        EDITOR["phlow-editor<br/>bridge · contract · socket"]
        CODEGEN["phlow-codegen<br/>app profiles · validator · 256-file cap"]
        SELFIMP["phlow-self-improve<br/>feedback · prompt evolution<br/>disabled by default"]
    end

    subgraph FOUNDATION["Foundation"]
        CFG["phlow-config<br/>validated operator config"]
        WS["phlow-workspace<br/>contained, descriptor-relative file ops"]
        JSON["phlow-json<br/>checked JSON at untrusted boundaries"]
    end

    subgraph SUPPORT["Supporting"]
        INF["phlow-inference<br/>kv_policy · speculative · tiered_cache · two_stage<br/>projection heads · vector-arena embedding cache<br/>used by phlow-agent for System-1 scoring"]
    end

    subgraph TUI["Terminal frontend"]
        TUIF["phlow-tui<br/>ratatui app · line-mode fallback without TTY"]
    end

    subgraph OUTSIDE["Outside the process"]
        OLLAMA["Ollama<br/>127.0.0.1 only"]
        HOST["host shell<br/>named checks only"]
    end

    CLI --> RT
    MCPIN --> MCPSRV
    MCPSRV --> RT
    NVIM --> EDITOR
    EDITOR --> RT
    TERM --> TUIF
    TUIF --> RT
    RT --> ORCH
    RT --> TRANS
    ORCH --> CTX
    ORCH --> LLM
    ORCH --> TOOLS
    ORCH --> CHECKS
    ORCH --> INF
    LLM --> OLLAMA
    TOOLS --> WS
    TOOLS --> HOST
    CHECKS --> HOST
    CODEGEN --> RT
    SELFIMP --> WS
    RT --> CFG
    RT --> WS
    RT --> JSON
    TOOLS --> JSON
    MCPSRV --> JSON
    EDITOR --> JSON

    class CLI,MCPIN,NVIM,TERM entry
    class RT,TRANS core
    class ORCH,CTX agent
    class TOOLS,CHECKS,LLM,MCPSRV,EDITOR,CODEGEN,SELFIMP cap
    class CFG,WS,JSON base
    class INF support
    class TUIF entry
    class OLLAMA,HOST ext
```

Notes:

- The `flow` compatibility binary alias is gone; the only binary is `phlow`
  (`crates/phlow-cli/src/bin/phlow.rs`).
- The MCP tool names `phlow_run`, `phlow_check`, `phlow_status` are deliberately
  **not** renamed: they are the wire contract existing clients speak. Renaming
  them would silently break clients; any rename needs a versioned migration.
- `phlow-inference` is a pre-existing crate (not part of the port) that now
  also hosts the CS1-adapted embedding cache and projection-head trait;
  `phlow-agent` depends on it for System-1 scoring.

## Crate dependency layers

Direct `path` dependencies only, bottom-up. An edge `A → B` means "A lists B
under `[dependencies]` with `path = ...`". Transitive edges are real and
shown; nothing is elided.

```mermaid
graph TB
    classDef l0 fill:#495057,stroke:#dee2e6,stroke-width:2px,color:#ffffff
    classDef l1 fill:#3a506b,stroke:#a8dadc,stroke-width:2px,color:#ffffff
    classDef l2 fill:#0b525b,stroke:#90e0ef,stroke-width:2px,color:#ffffff
    classDef l3 fill:#2d6a4f,stroke:#d8f3dc,stroke-width:2px,color:#ffffff
    classDef l4 fill:#7b2cbf,stroke:#e0aaff,stroke-width:2px,color:#ffffff
    classDef l5 fill:#1d3557,stroke:#a8dadc,stroke-width:3px,color:#ffffff

    subgraph L0["Layer 0 — no workspace deps"]
        cfg["phlow-config"]
        jsn["phlow-json"]
        wsp["phlow-workspace"]
        inf["phlow-inference"]
        tui["phlow-tui"]
        tio["phlow-tuios"]
        cmp["phlow-compute"]
        cda["phlow-compute-cuda"]
        cnc["phlow-council"]
        mkj["phlow-mojo-kernels"]
        mwr["phlow-mojo-worker"]
    end

    subgraph L1["Layer 1 — foundation only"]
        chk["phlow-checks"]
        llm["phlow-llm"]
        mcp["phlow-mcp"]
        edt["phlow-editor"]
        sim["phlow-self-improve"]
        gpw["phlow-gpu-worker"]
    end

    subgraph L2["Layer 2 — composed capabilities"]
        tls["phlow-tools"]
    end

    subgraph L3["Layer 3 — the foreman"]
        rt["phlow-runtime"]
    end

    subgraph L4["Layer 4 — agent workflows"]
        agt["phlow-agent"]
        cgen["phlow-codegen"]
    end

    subgraph L5["Layer 5 — the product surface"]
        cli["phlow-cli"]
    end

    chk --> cfg
    chk --> wsp
    llm --> cfg
    llm --> jsn
    mcp --> jsn
    edt --> jsn

    tls --> chk
    tls --> mcp
    tls --> wsp
    sim --> wsp
    gpw --> cda

    rt --> chk
    rt --> cfg
    rt --> edt
    rt --> jsn
    rt --> llm
    rt --> mcp
    rt --> wsp

    agt --> cfg
    agt --> edt
    agt --> llm
    agt --> rt
    agt --> inf
    cgen --> cfg
    cgen --> edt
    cgen --> llm
    cgen --> rt
    cgen --> tls

    cli --> cfg
    cli --> edt
    cli --> mcp
    cli --> rt
    cli --> tls
    cli --> tui

    class cfg,jsn,wsp,inf,tui,tio,cmp,cda,cnc,mkj,mwr l0
    class chk,llm,mcp,edt,sim,gpw l1
    class tls l2
    class rt l3
    class agt,cgen l4
    class cli l5
```

Reading the layers:

- **Layer 0** is the bedrock: validated config, checked JSON, the contained
  workspace. `phlow-tui` and `phlow-inference` sit here because nothing in the
  workspace depends on their internals — the TUI is driven through its facade
  by `phlow-cli`, inference is standalone. `phlow-compute`,
  `phlow-compute-cuda`, `phlow-council`, `phlow-mojo-kernels`, and
  `phlow-mojo-worker` are also dependency-free; `phlow-tuios` likewise has no
  workspace dependents.
- **Layer 1** holds the crates whose only path dependencies are foundation:
  checks, the LLM backend, the MCP server, the editor bridge — and
  `phlow-self-improve`, whose single path dependency is `phlow-workspace`.
- **Layer 3 has exactly one crate.** `phlow-runtime` is the only crate allowed
  to own everything at once (config, agents, tools, reports, shutdown) — the
  one-owner rule made structural.
- **Layer 5 has exactly one crate.** All product surface goes through
  `phlow-cli`; there is no second way to build a `Runtime`.

## Data flow: `phlow run`

```mermaid
sequenceDiagram
    autonumber
    participant U as user / script
    participant C as phlow CLI (clap)
    participant R as Runtime (phlow-runtime)
    participant O as Orchestrator (phlow-agent)
    participant T as tools (phlow-tools)
    participant L as phlow-llm
    participant M as Ollama (loopback)

    U->>C: phlow run "fix the typo"
    C->>C: parse flags (before or after subcommand)
    C->>C: load config (--config explicit, else auto-load
    C->>C: $XDG_CONFIG_HOME/phlow/config.toml, legacy flow/ fallback,
    C->>C: project config ignored unless explicit)
    Note over C: invalid config → "Phlow: reason", exit 2
    C->>R: build Runtime (config, workspace, transports)
    R->>O: run task, bounded iterations
    loop planner → coder → verification → reviewer
        O->>L: planner prompt
        L->>M: POST /v1/chat/completions
        M-->>L: draft plan
        O->>T: coder tool calls (workspace-contained, atomic writes)
        T-->>O: results
        O->>O: verification (operator-approved named checks)
        O->>L: reviewer prompt
        L->>M: POST /v1/chat/completions
        M-->>L: verdict
    end
    O-->>R: report
    R-->>C: exit 0 iff status == ok, else 1
    C-->>U: one ASCII-escaped JSON line on stdout
```

`status` and `check` skip the model entirely; `check` runs named checks
directly through `phlow-checks`.

## Data flow: `phlow serve` (MCP over stdio)

```mermaid
sequenceDiagram
    autonumber
    participant K as MCP client
    participant S as McpServer (phlow-mcp)
    participant R as Runtime (phlow-runtime)

    K->>S: {"jsonrpc":"2.0","id":1,"method":"initialize",...} (stdin line)
    S-->>K: {"jsonrpc":"2.0","id":1,"result":{...}} (stdout line)
    K->>S: {"jsonrpc":"2.0","id":2,"method":"tools/list",...}
    S-->>K: {"jsonrpc":"2.0","id":2,"result":{"tools":[...]}} (phlow_run, phlow_check, phlow_status)
    K->>S: {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"phlow_run","arguments":{"task":"..."}}}
    S->>R: dispatch to Runtime (same path as CLI run)
    R-->>S: report
    S-->>K: {"jsonrpc":"2.0","id":3,"result":{...}}
    Note over K,S: EOF on stdin ends the session, and the Runtime closes on every exit path
```

One request line → one response line; frames are newline-delimited JSON-RPC.
`phlow-json` enforces input byte caps and depth limits at this boundary.

## TUI component stack

```mermaid
graph TB
    classDef ui fill:#1d3557,stroke:#a8dadc,stroke-width:2px,color:#ffffff
    classDef mid fill:#2d6a4f,stroke:#d8f3dc,stroke-width:2px,color:#ffffff
    classDef lib fill:#495057,stroke:#dee2e6,stroke-width:2px,color:#ffffff

    APP["app.rs<br/>chat loop · startup banner<br/>ratatui on TTY, line mode without"]
    FAC["facade.rs<br/>RuntimeFacade: the narrow surface<br/>the commands program against"]
    CMD["commands.rs<br/>FlowApp: app state + command dispatch"]
    PAN["panels.rs<br/>result panels, styled output"]
    RAT["ratatui + crossterm<br/>widgets, terminal control"]
    TTY["terminal<br/>or line-mode stdout fallback"]

    APP --> FAC
    APP --> CMD
    CMD --> PAN
    FAC --> PAN
    PAN --> RAT
    RAT --> TTY

    class APP,FAC ui
    class CMD,PAN mid
    class RAT,TTY lib
```

`phlow tui` renders the ratatui app (`app::run`, inline panels) when stdout is
a TTY; without one `phlow-cli` runs `app::run_line_mode` instead — the same
`read_line`/`classify_line` loop with a plain-text banner — so scripts never
hang waiting for a terminal. The slash commands program against the
`RuntimeFacade` trait in `facade.rs`, so tests drive them through
`FakeRuntime` without a live backend.

## Component responsibilities

Derived from each crate's `src/` module list.

| Crate | Modules | Responsibility |
|---|---|---|
| `phlow-cli` | `cli`, `signal`, `wiring`, `bin/phlow.rs` | The `phlow` binary: flags, exit codes, SIGTERM→130, wiring the Runtime |
| `phlow-runtime` | `runtime`, `prompt`, `report`, `tools`, `error`, `transport/{http,msgpack}` | The foreman: owns config, agents, tools, reports, shutdown; one owner per handle |
| `phlow-agent` | `orchestrator`, `context`, `memory`, `system1`, `best_of_n`, `solpi` | The conveyor belt: bounded planner → coder → verification → reviewer; rusqlite memory; contrastive System-1 scoring; best-of-N verifier; opt-in SoL-Pi harness features (evidence-preserving reducer, online context compact) |
| `phlow-llm` | `transport`, `payload`, `prompts`, `error` | Ollama backend: local model calls, loopback only |
| `phlow-tools` | `registry`, `file_ops`, `shell`, `lsp_check`, `web_search`, `json_compat`, `error`, `solpi` | Tool implementations + Python-compatible JSON serialization; opt-in SoL-Pi harness features (action fusion, observation pack) |
| `phlow-mcp` | `server`, `protocol`, `schema`, `json_ascii`, `error` | The MCP window: newline JSON-RPC frames over stdin/stdout |
| `phlow-editor` | `bridge`, `contract`, `socket`, `fake`, `error` | The private Neovim socket: reverse requests into the editor |
| `phlow-tui` | `app`, `facade`, `commands`, `panels` | The terminal frontend: ratatui with TTY, line mode without |
| `phlow-config` | `model`, `load`, `error` | Validated operator configuration: every struct is born checked |
| `phlow-workspace` | `workspace`, `error` | The channel bed: contained, descriptor-relative file operations |
| `phlow-json` | `lib` (single module) | Checked JSON narrowing at untrusted boundaries; hard caps |
| `phlow-checks` | `runner`, `disabled` | Operator-approved named checks, exact argv, run on the host |
| `phlow-codegen` | `app_generator`, `profiles`, `validator`, `error` | Code generation profiles (8 effective), 256-file cap |
| `phlow-self-improve` | `feedback`, `prompt_evolver`, `skill_store`, `error` | Feedback records and prompt evolution; disabled by default |
| `phlow-inference` | `kv_policy`, `speculative`, `tiered_cache`, `two_stage`, `projection`, `vector_arena` | Inference-serving primitives (DeepSeek-V4.1-Flash ideas); projection-head trait + bounded vector-arena embedding cache (CS1-adapted); supporting crate |
| `phlow-tuios` | `state`, `mailbox`, `hooks`, `protocol`, `server`, `daemon`, `tape`, `error` | Session multiplexing for agents: agent-state machine, bounded per-session inbox ring with ask graph, daemon/client hook split, JSON-line Unix-socket control protocol, declarative tapes; supporting crate (tuios concepts adapted, no tuios code ported) |
| `phlow-compute` | `tile`, `partition`, `program`, `error` | Host-side tile ownership: tile shapes, exact partitions, disjoint origins, exclusive-output/shared-input launch ownership, deterministic CPU tile executor; supporting crate (cutile-rs concepts adapted) |
| `phlow-compute-cuda` | `arch`, `backend`, `descriptor_file`, `error` | CUDA kernel-target model: `ComputeArch` (sm_80/90/100), structural PTX validation, kernel descriptors, launch-config validation, specialization `KernelPolicy`, bounded `CudaBackend` trait + deterministic CPU simulator; no CUDA driver binding; supporting crate (cuda-oxide concepts adapted) |
| `phlow-gpu-worker` | `worker`, `job`, `error` | One-job-at-a-time lifecycle dispatcher over `CudaBackend`: Idle/Busy/Stopped state machine, job ids, generation-based cancellation; supporting crate |
| `phlow-council` | `contract`, `candidate`, `evidence`, `review`, `workflow`, `error` | Domain-free candidate workflow: task contract, candidate lineage, per-candidate evidence, keep/revise/reject council review; keep promotes only verified candidates; supporting crate (kda methodology adapted; kda is NOASSERTION — no kda material copied) |
| `phlow-mojo-kernels` | `budget`, `descriptor`, `error`, `executor`, `launch` | Mojo kernel contracts, host-side: kernel names/descriptors/registry, launch geometry + `DeviceLimits` validation (checked arithmetic), `LaunchBudget` planning, `KernelExecutor` boundary (`launch` + `synchronize`, mirroring Mojo's `enqueue_function` + `DeviceContext.synchronize()`); `simulated` feature (default) provides a deterministic in-process test double — compiles no Mojo, touches no GPU; supporting crate |
| `phlow-mojo-worker` | `boundary`, `error`, `harness`, `simulated`, `types` | Experimental Mojo worker harness: Rust owns the lifecycle state machine, bounded task intake (reject-on-full), task ids, generation tokens, in-flight tracking, bounded result queue, cancellation policy; `MojoWorker` trait (`init`, `poll`, `cancel`, `shutdown`) is the boundary a real Mojo implementation plugs into; `simulated` feature (default) provides an in-process test double — runs ordinary Rust, not Mojo; supporting crate |

## Trust boundaries

1. **Stdin/stdout framing** (`phlow-mcp`, `phlow-json`): JSON-RPC lines from
   clients are untrusted input — byte caps, depth limits, typed errors, never
   panics.
2. **Tool arguments** (`phlow-tools`, `phlow-json`): model-supplied arguments
   are narrowed to the shapes each tool needs before anything acts on them.
3. **Workspace containment** (`phlow-workspace`): file tools operate
   descriptor-relative inside the workspace root; nothing escapes.
4. **Checks on the host** (`phlow-checks`): only operator-approved names with
   exact argv run outside containment.
5. **Editor socket** (`phlow-editor`): reverse requests into Neovim go over a
   private socket; `Rose/Phlow workspace mismatch` fails closed.
6. **Network** (`phlow-llm`, `transport/http`): the only network peer is the
   local model server on loopback.

## Keeping this document truthful

- Re-run the derivation commands at the top after any structural change and
  diff the result against the diagrams.
- The CS1 integration (contrastive System-1 scoring, bounded vector-arena
  cache, best-of-N verifier) has landed in `phlow-agent` + `phlow-inference`;
  the diagrams above already reflect it.
- The tuios integration has landed as `phlow-tuios` (agent states, bounded
  inbox ring, JSON-line control protocol, daemon/client hooks, session daemon,
  declarative tapes); the TUI section above is extended, and the TUI itself
  will become a client of the crate in a later change.
- The SoL-Pi harness features have landed as `solpi` modules in `phlow-tools`
  (action fusion, observation pack) and `phlow-agent` (evidence-preserving
  reducer, online context compact); all four are opt-in and disabled by
  default, per the upstream rule "a missing configuration leaves every
  mechanism disabled".
- The NVlabs GPU-compute adaptations have landed as four supporting crates:
  `phlow-compute` (cutile-rs tile/partition concepts), `phlow-compute-cuda`
  (cuda-oxide kernel-target model + bounded backend trait + deterministic CPU
  simulator; no CUDA driver binding), `phlow-gpu-worker` (lifecycle
  dispatcher), and `phlow-council` (kda candidate-workflow methodology;
  kda is NOASSERTION — methodology only, no kda material copied).
- The experimental Mojo worker support has landed as Rust-side contracts
  only: `kernels/mojo` (`phlow-mojo-kernels`: kernel descriptors, launch
  validation, budgets, `KernelExecutor` boundary) and
  `workers/phlow-mojo-worker` (`phlow-mojo-worker`: harness contract +
  `MojoWorker` trait boundary). Mojo cannot compile in this workspace, so
  each crate ships a `simulated` test double (default feature) that performs
  no GPU work and compiles no Mojo; a real Mojo implementation plugs in
  behind the same traits. All Mojo APIs were checked against Modular's Mojo
  GitHub and docs.modular.com/mojo.
- Remaining planned work: none at this level; the port crates are complete
  and the supporting crates above cover the requested external adaptations.
- The mdbook chapter `docs/book/src/architecture.md` is the ELI5 companion;
  keep the two consistent on crate roles and product naming.
