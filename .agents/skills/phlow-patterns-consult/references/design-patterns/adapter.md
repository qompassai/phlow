# Cell: Adapter

- **Name:** Adapter
- **Forces:** An external system's vocabulary never matches the
  estate's. Letting its terms leak inward means every consumer
  learns the foreign shape; rewriting the foreign system is not an
  option when it is someone else's standard.
- **Solution (estate-authored):** Put one translation layer at the
  boundary. Inside, everything speaks the estate's terms; the
  adapter alone knows both vocabularies, and it is tested against
  the foreign surface's actual behaviour, not its brochure.
- **Estate instance:** The WSTG checklist skill's RPC deltas: web
  testing categories written for browsers are translated, once, in
  the deltas document, into the call vocabulary of MCP and gRPC
  faces — testers downstream never re-derive the mapping per pass.
- **Counter-instance:** Where the foreign shape is the estate's own
  wire contract of record (phlow-mcp's protocol.rs), there is
  nothing to adapt: consumers speak it directly, and an adapter
  would only add a place for the contract to drift.
- **Lead:** DovAmir/awesome-design-patterns, General section (the
  structural-pattern family). Lead only — see LICENCE-LEDGER.md.
