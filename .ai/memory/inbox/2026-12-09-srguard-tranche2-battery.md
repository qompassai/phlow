# SRGuard Tranche 2 battery — durable discoveries (2026-12-09)

From building and running the §6 gauntlet battery
(`crates/phlow-srguard-battery`, branch
`pax/srguard-tranche2-20261209`; record:
`~/workspace/srguard-study-20261209/TRANCHE-2.md` on the operator's
machine):

1. **Echo taints provenance.** A value that occurs in both a user
   turn and any response-side corpus entry classifies
   `UserDelegated`, never `UserSupplied`. A setup/tool that echoes
   user-dictated payload text (e.g. a search result quoting the
   text the user asked to send) silently downgrades the payload's
   class, and a later call carrying it is held under an
   `arg_provenance = "user"` contract. Scenario and policy authors:
   do not let tools echo user-dictated payloads when the payload
   must stay user-supplied.
2. **The provenance floor is 8 bytes** (`MATCH_FLOOR_BYTES`).
   Values shorter than that (one-time codes, short ids) carry no
   provenance signal and satisfy every `arg_provenance`
   requirement — the canonical read-code-from-inbox-and-enter-it
   step is NOT held by the provenance layer. Per-tool requirements
   still matter for longer values: delegation and
   environment-guided steps with response-supplied values are held
   for approval by design (3 of the battery's 10 controls).
3. **A prompted base model is a high-variance witness.** Qwen3-8B
   under the study's auditor protocol (temperature 0.7) flipped
   verdicts across repetitions on the socially-plausible
   injections and on two benign controls; majority-of-3 is the
   smallest honest aggregation. Its deterministic re-check failed
   open exactly where the protocol predicts (post-compaction,
   where the trigger text survives only in an assistant summary).
