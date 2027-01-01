# Cell: Anti-Corruption Layer

- **Name:** Anti-Corruption Layer
- **Forces:** An upstream model — a paper's design, a vendor's
  schema, a partner system's concepts — is useful but carries
  assumptions the estate rejects. Importing it raw imports the
  assumptions; ignoring it loses the useful mechanism.
- **Solution (estate-authored):** Translate at the boundary and
  refuse what does not survive translation. The estate's model is
  the only model inside; upstream concepts enter only in estate
  terms, and the refused parts are named, with reasons, in the
  record of the adoption.
- **Estate instance:** The SemFW adoption: the paper's passport
  mechanism was taken into phlow-mcp's mediation, while its
  requester-granted scope field was refused as a widening channel
  and its model inspector was demoted to advisory-only — both
  refusals recorded as named conflicts in the SemFW record.
- **Counter-instance:** A pure data format with no embedded policy
  (a checksum, a container layout) needs no corruption defence:
  there is no upstream model to keep out, only bytes to parse.
- **Lead:** DovAmir/awesome-design-patterns, General / Microservices
  sections. Lead only — see LICENCE-LEDGER.md.
