# Cell: Strangler Fig

- **Name:** Strangler Fig
- **Forces:** A legacy implementation still carries real behaviour,
  but its shape blocks new work. A big-bang rewrite risks losing
  behaviours nobody wrote down; keeping the legacy shape forever
  taxes every new feature built on it.
- **Solution (estate-authored):** Grow the replacement alongside the
  legacy system, route real work to the new implementation surface
  by surface, and demote the legacy tree to history only when the
  new one carries the full load — with the parity evidence recorded
  before the demotion.
- **Estate instance:** Phlow's port from its legacy Python tree to
  the Rust workspace: the Rust crates are the runtime of record for
  CLI, TUI, MCP, and A2A, while the Python tree stands as history,
  explicitly not the whole and not a compatibility target for new
  seam work (ai-mcp-mcp-skill-async-develop-phlow skill).
- **Counter-instance:** A small tool with no live dependents should
  simply be rewritten or deleted in one act. Running two
  implementations in parallel for a tool nobody else calls is pure
  carrying cost.
- **Lead:** DovAmir/awesome-design-patterns, General / migration
  sections. Lead only — see LICENCE-LEDGER.md.
