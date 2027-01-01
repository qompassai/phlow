# Cell: Idempotent Consumer

- **Name:** Idempotent Consumer
- **Forces:** Deliveries repeat. Scheduled jobs re-fire, messages
  re-arrive, a caller retries after a timeout it cannot distinguish
  from a failure. A consumer that applies the same delivery twice
  corrupts state in proportion to how reliable the transport is.
- **Solution (estate-authored):** Give each delivery an identity
  the consumer records, and make re-delivery a recognised no-op:
  a replayed token, nonce, or sequence number is refused or
  absorbed, never applied a second time.
- **Estate instance:** The SemFW passport layer in phlow-mcp:
  passport freshness is keyed on the (jti, nonce) pair, so a
  captured passport cannot be replayed to authorise a second call
  (SemFW record, hand-off H1).
- **Counter-instance:** A pure read — a status query, a census —
  needs no delivery identity. It changes nothing, so applying it
  twice is already harmless.
- **Lead:** DovAmir/awesome-design-patterns, Microservices /
  Messaging-adjacent sections. Lead only — see LICENCE-LEDGER.md.
