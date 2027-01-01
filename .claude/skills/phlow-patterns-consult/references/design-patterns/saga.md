# Cell: Saga

- **Name:** Saga
- **Forces:** Some estate acts span systems that share no
  transaction: a git push, a deployed binary refresh, and a record
  update cannot commit or roll back together. Doing them in the
  wrong order, or stopping halfway silently, leaves the world in a
  state nobody chose.
- **Solution (estate-authored):** Order the steps so each one is
  independently verifiable, verify each before the next begins, and
  name the compensating act for every step in advance — a revert, a
  redeploy of the prior build, a correction written into the record
  that carried the original claim.
- **Estate instance:** The fathom duo landing of 2026-12-06: two
  branches merged in a stated order, the full suite and clippy run
  on the merged tree, the deployed binary refreshed, and the remote
  tip read back — each stage checked before the next was treated as
  done.
- **Counter-instance:** A single atomic commit inside one repository
  needs no saga. Wrapping it in staged compensation theatre adds
  ceremony without adding a failure mode it can actually answer.
- **Lead:** DovAmir/awesome-design-patterns, Microservices section.
  Lead only — see LICENCE-LEDGER.md.
