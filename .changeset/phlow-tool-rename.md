---
"phlow-mcp": minor
"phlow-runtime": minor
---

Rename the MCP tool wire names from `flow_*` to `phlow_*` (Owner direction 2026-12-19): `phlow_run`, `phlow_status`, `phlow_check`, `phlow_attention_alignment`, `phlow_attention_decide`, `phlow_attention_focus`, `phlow_attention_publish`, `phlow_attention_lease`. The old names are not served as aliases; clients must update. The runtime-internal check tool renames with them.
