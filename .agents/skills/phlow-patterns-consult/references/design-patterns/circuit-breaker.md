# Cell: Circuit Breaker

- **Name:** Circuit Breaker
- **Forces:** A failing downstream can be retried into a worse state:
  each new attempt costs quota, risks a lock, and produces noise that
  buries the original fault. Yet a blanket refusal to ever call again
  abandons recoverable work.
- **Solution (estate-authored):** Treat a hard refusal signal from a
  provider as a stop for the whole scope, not as a per-call error.
  The first hard stop opens the circuit; nothing else in that scope
  is attempted until a human or a fresh session re-arms it.
- **Estate instance:** The estate's connector discipline: a 429, or a
  403 that names rate limiting or automated access, ends all work
  against that provider scope for the task — no slower retry, no
  alternate endpoint, no second agent re-asking the same question.
- **Counter-instance:** A transient local failure — a cold GPG agent,
  a seat process that died — is not a provider refusal. Those are
  retried after their own cure, because no counterparty has asked
  us to stop.
- **Lead:** DovAmir/awesome-design-patterns, resilience patterns in
  its General / Cloud sections. Lead only — see LICENCE-LEDGER.md.
