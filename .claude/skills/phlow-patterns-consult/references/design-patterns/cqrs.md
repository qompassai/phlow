# Cell: CQRS (command / query separation)

- **Name:** CQRS
- **Forces:** A store that is written by rare, heavy, governed acts
  and read by frequent, light queries gets two different pressures:
  writers need provenance and gates, readers need speed and simple
  shapes. Serving both from one surface compromises both.
- **Solution (estate-authored):** Keep the write path narrow,
  gated, and append-shaped; derive the read surface from it
  mechanically, and let readers query the derivation freely. The
  derivation can always be rebuilt from the write record.
- **Estate instance:** Skill-trust: outcomes are appended to a JSONL
  log by a governed recording act, while ranking and audit read a
  computed view (Wilson trust, search weights) derived from that
  log. The log is never edited to fix the view; the view is
  recomputed.
- **Counter-instance:** A small config file read and written by one
  tool gains nothing from a derived read model — the derivation
  would be a second artefact to keep honest for no reader pressure.
- **Lead:** DovAmir/awesome-design-patterns, Databases / General
  sections. Lead only — see LICENCE-LEDGER.md.
