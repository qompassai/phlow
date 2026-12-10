# SEP-2624 (Interceptors) — conformance note for the phlowgard shadow

Plain words: the Interceptors Working Group's draft (SEP-2624,
`experimental-ext-interceptors`) describes the shape this crate
already has — a deterministic gate on tool calls that validates, and
through sanitizers transforms, before dispatch. `src/interceptor.rs`
names that correspondence in the draft's own types so the estate can
re-check conformance if the draft reaches Beta. This note is the
record of what was shadowed, at which revision, and where the estate
deliberately diverges.

## Identifier and pinned revision

- **Extension identifier:** `io.modelcontextprotocol/interceptors`
  (the draft's capability-negotiation namespace; carried in code as
  `interceptor::INTERCEPTORS_EXTENSION_ID`).
- **Pinned draft revision:** `experimental-ext-interceptors` HEAD
  `b488d14e34564dbe4e325632bd73d5f29b25af78` ("C# SDK: SEP-2624
  invoker policy, rejection handling, and two samples (#52)"), read
  firsthand from `docs/sep.md` in that tree. Carried in code as
  `interceptor::SHADOWED_SPEC_REVISION`.
- **Status of the draft:** Experimental. It may change or disappear
  without notice. Nothing in this crate depends on the draft's code
  or repositories; the alignment lives entirely on our side.

## Mapping table

| Draft (SEP-2624) | Estate shape (`phlow-phlowgard`) |
| --- | --- |
| `Interceptor` descriptor | `interceptor::InterceptorDescriptor`, built by `gate_descriptor()` (the gate) and `sanitizer_descriptor()` (one per policy sanitizer) |
| `interceptors/list` (with optional `event` filter) | `interceptor::interceptors_list(policy, event)` — in-process shadow; the filter keeps descriptors hooking the named event or the `*` wildcard |
| Validator kind | `InterceptorKind::Validation` — the gate itself |
| Mutator kind | `InterceptorKind::Mutation` — each policy sanitizer |
| `hooks[]` (`events`, `phase`) | `interceptor::Hook`; the gate hooks `tools/call` and `phlow/message` at `request`; sanitizers hook `tools/call` at `request` |
| `mode` | `InterceptorMode` — descriptors always declare `active` |
| `failOpen` | Always `false`: the gate is fail-closed, which is also the draft's default |
| `ValidationResult` | `interceptor::validation_result(policy, action, decision)` mapped from `gate::Decision` |
| `ValidationResult.messages[]` | One message per block reason, in the gate's check order, at severity `error`, worded identically to the wire refusal |
| `ValidationResult.suggestions[]` | One suggestion per sanitize remedy: the corrected arguments (computed by `gate::apply_sanitizer`) at path `params.arguments` |
| `ValidationResult.info` | The draft's escape hatch: the decided action's digest, plus the remedy kinds the draft has no shape for (`request_approval:<authority>`, `isolate`) |
| `MutationResult` | `interceptor::mutation_result(policy, name, args)`; `modified` is computed by comparing the sanitizer's output to its input, never assumed |
| Severity vocabulary (`info`/`warn`/`error`) | `interceptor::Severity`, carried whole; the gate only ever produces `error` |

## Divergences (deliberate, recorded)

1. **No wire surface.** The draft's methods (`interceptors/list`,
   `interceptor/invoke`) are not implemented, no descriptor is
   advertised in any handshake, and no code path in `gate` consults
   the shadow module. This is an alignment record, not an
   integration: if the draft reaches Beta, this note is re-checked
   first and the wire question is decided then.
2. **No invocation model.** The draft invokes interceptors per
   operation, over a transport, with per-invocation `config` and
   `timeoutMs`. The gate is in-process and deterministic and reads
   no clock, so `durationMs` is omitted from both result shapes —
   any value would be fabricated.
3. **`signature` omitted.** The draft reserves the field for future
   use. The estate's signed decision evidence is a separate
   mechanism (the phlowgard receipt extension,
   `ai.qompass/phlowgard-receipt`), not a field on this shadow.
4. **No mutator chaining or `priorityHint`.** The draft orders
   mutators by `priorityHint` (default 0) and chains them in-flight.
   The estate arms sanitizers from policy and the trajectory log
   and applies at most one at re-decision; no hint is declared, so
   the draft's default applies.
5. **Severity has one tier in practice.** The gate has no warn/info
   tier — every failure it reports blocks, by design. The draft's
   graduated vocabulary is carried whole for forward conformance.
6. **Audit mode is vocabulary only.** `InterceptorMode::Audit`
   exists so the draft's mode space is complete; no descriptor
   declares it and no audit path exists in the gate.
7. **Descriptor omissions.** `compat` is omitted: protocol-version
   negotiation belongs to the wire surface this shadow does not
   have. `configSchema` is omitted, which the draft expressly reads
   as "no invoker-controlled settings" — true of the gate, whose
   configuration is policy, never invoker input. `priorityHint` is
   omitted per divergence 4.
8. **One custom event.** `phlow/message` names the estate's second
   intercepted operation (an inter-agent or external message
   presented to `gate::decide`). The draft's event list is not
   exhaustive and custom events follow the `namespace/operation`
   convention.
9. **Whole-payload suggestions.** A sanitize suggestion carries the
   entire corrected argument object at `params.arguments`, not
   per-field corrections: the whole corrected payload is what the
   gate can honestly offer, and the draft's shape permits any
   path/value pair.

## Re-check procedure

When the draft moves: diff the descriptor and result shapes in its
`docs/sep.md` against `src/interceptor.rs`, update this note first,
then the code, then `SHADOWED_SPEC_REVISION`. The alignment battery
(`tests/interceptor_alignment.rs`) is half validation, half
adversarial: it fails if the mapping ever invents a finding,
suggestion, or mutation the gate did not decide.
