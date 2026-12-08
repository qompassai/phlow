# phlow-pty

Bounded interactive PTY session management for the phlow MCP face:
five tool handlers (`spawn` / `write` / `read` / `list` / `kill`)
over a session table of pseudo-terminal child processes, each with
a bounded line ring buffer.

The crate is mechanism only. `phlow-mcp` serves the handlers as the
`pty_*` tools, authorises `pty_spawn` through phlowgard's
`decide()`, and enforces session ownership at the tool layer —
this crate knows no caller identity and no gate.

Clean-room build (2026-12-07 OpenCode plugin intake; adopted into
phlow the same day as proposal P1, Owner ruling 2026-12-07): the
tool shapes derive from the installed `opencode-pty` 0.4.0
package's type declarations; no plugin code was copied.
