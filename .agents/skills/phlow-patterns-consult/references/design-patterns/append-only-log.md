# Cell: Append-Only Log (event record)

- **Name:** Append-Only Log
- **Forces:** State that is edited in place loses its own history:
  when a verdict changes, the old verdict vanishes, and with it any
  chance of auditing why the current state was ever believed.
  Mutable records also invite quiet fixes that nobody recorded.
- **Solution (estate-authored):** Record events, not states. A
  correction is a new entry that names and supersedes the old one;
  the old entry stays, struck through in effect, pointing at the
  evidence that replaced it. Current state is always a fold over
  the log.
- **Estate instance:** Two working examples: phlowgard's
  authorization, a fold over the trajectory event log; and the
  estate's record discipline (rule 13) — every invalidation is
  written into the record that carried the original verdict, dated,
  pointing at the correcting evidence.
- **Counter-instance:** Scratch state with no audit value — a build
  cache, a seat's temp directory — should stay mutable and
  disposable. Logging it forever preserves noise, not evidence.
- **Lead:** DovAmir/awesome-design-patterns, Databases / General
  sections. Lead only — see LICENCE-LEDGER.md.
