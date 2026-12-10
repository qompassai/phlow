# The phlowgard decision-receipt extension

**Identifier:** `ai.qompass/phlowgard-receipt`
**Revision:** `"1"` (initial)
**Status:** estate vendor extension, implemented in `phlow-mcp`
(`crates/phlow-mcp/src/receipt.rs`), minted 2026-12-09 under the
minting discipline of the MCP extensions audit
(`~/workspace/mcp-extensions-audit-20261209/AUDIT.md` §9):
negotiation-only, a written settings schema, a `revision` string
from day one, graceful fallback to core behaviour.

This document is the specification. Another implementer — a
client that wants receipts, or a server that wants to issue
compatible ones — can build against it without reading the
reference implementation.

## 1. Purpose

phlow's MCP server gates tool calls through phlowgard's
`decide()`: a deterministic decision over (policy, session log,
proposed action). A client — or a third party the client shows
the transcript to — may need to know *under what decision a call
ran*, with evidence that does not require trusting the session
transcript. This extension carries that evidence: when
negotiated, every `decide()` outcome in the session is
accompanied by a signed **decision receipt**.

The extension is a carriage, never a gate. It cannot allow,
block, delay, or alter any call, and it defines no tools,
methods, or notifications of its own.

## 2. Negotiation

The extension follows the MCP extension framework (SEP-1724):

- The **server** advertises it in its capabilities (the
  `server/discover` result's `capabilities.extensions` map),
  under the identifier `ai.qompass/phlowgard-receipt`, only when
  the operator has configured a receipt signer. An unconfigured
  server does not advertise it.
- The **client** negotiates it per request, in
  `_meta["io.modelcontextprotocol/clientCapabilities"]`, by
  naming the identifier in the client's `extensions` map.
- Advertisement and negotiation are independent: an advertising
  server issues nothing to a client that does not negotiate, and
  a negotiating client receives nothing from a server that does
  not advertise.

### Settings schema

Both sides use the same settings object:

```json
{ "revision": "1" }
```

| Field      | Type   | Required | Meaning                                   |
|------------|--------|----------|-------------------------------------------|
| `revision` | string | no       | The extension revision the peer speaks.   |

An absent `revision` means the initial revision, `"1"` (the
framework's rule). A peer that receives a `revision` it does not
know **must not** enable the extension: the server treats an
unknown client revision as not negotiated, and a client should
treat an unknown server revision the same way.

## 3. Receipt carriage

Receipts ride the call they decide, in exactly two places:

- **Allowed call** (a normal or `isError` tool result): the
  receipt is the value of the `_meta` key
  `ai.qompass/phlowgard-receipt` in the `tools/call` result.
- **Blocked call** (a protocol refusal, JSON-RPC error
  `-32602`): the receipt is the value of the key
  `ai.qompass/phlowgard-receipt` in the error's `data` object.

No other message carries receipts. In particular there is no
receipt for a call no `decide()` decided: calls refused by an
earlier layer (unknown tool, schema-invalid arguments, passport
refusal, missing caller identity) and calls made with no
phlowgard gate configured produce **no** receipt. A receipt
attests a decision; where no decision happened, none is issued.

## 4. Receipt format

```json
{
  "extension": "ai.qompass/phlowgard-receipt",
  "revision": "1",
  "decision": "allow",
  "decider": "phlow-phlowgard",
  "gate": "trajectory",
  "policy_fingerprint": "<hex sha256>",
  "action_digest": "<hex sha256>",
  "inputs_hash": "<hex sha256>",
  "issued_at": 1765400000,
  "signer": "<hex sha256>",
  "signature_ed25519": "<hex, 64 bytes>",
  "signature_mldsa65": "<hex, 3309 bytes>"
}
```

| Field                | Meaning |
|----------------------|---------|
| `extension`          | The extension identifier. |
| `revision`           | The extension revision the receipt was issued under. |
| `decision`           | `"allow"` or `"block"` — the `decide()` outcome. |
| `decider`            | The deciding component: `phlow-phlowgard`. |
| `gate`               | The dispatch layer that produced the decision: `"trajectory"` or `"hybrid"`. |
| `policy_fingerprint` | The fingerprint of the policy the decision was made under (phlowgard's `Policy::fingerprint`). Identifies the exact policy without carrying it. |
| `action_digest`      | phlowgard's digest of the decided action: SHA-256 over the policy fingerprint and the action's canonical form. Binds the decision to the exact action — tool and arguments — by hash only. |
| `inputs_hash`        | SHA-256 over the canonical decision inputs: the policy fingerprint, the session's pre-decision event log, the action digest, and the caller's transport identity — each present only as hashes or hash inputs, never in clear (see §5). |
| `issued_at`          | Issue time, Unix seconds. |
| `signer`             | The signer's key fingerprint: SHA-256 over `ed25519_pk ‖ mldsa65_pk`. |
| `signature_ed25519`  | Ed25519 signature over the canonical receipt (§5). |
| `signature_mldsa65`  | ML-DSA-65 signature over `canonical ‖ signature_ed25519` (§5). |

The receipt deliberately contains **no** action, arguments, log,
caller name, or policy text. It is safe to forward, log, and
archive.

## 5. Canonical form and signatures

The **canonical receipt** is the JSON object of the ten unsigned
fields above, in the field order shown, serialized with
`serde_json`'s compact writer (insertion-ordered keys, no
whitespace). Verification rebuilds this object from a presented
receipt — extra fields are ignored and unsigned — and re-checks:

1. `signature_ed25519` verifies (strict) over the canonical
   bytes under the signer's Ed25519 public key.
2. `signature_mldsa65` verifies over
   `canonical_bytes ‖ signature_ed25519_bytes` under the
   signer's ML-DSA-65 public key.

Both must verify; the nesting is the estate's hybrid pattern
(an attacker must break both schemes). Both schemes are
deterministic, so the same decision at the same second under
the same keys yields the identical receipt.

`inputs_hash` is computed as
`sha256(trajectory_inputs_digest ‖ "\n" ‖ caller)`, where
`trajectory_inputs_digest` is SHA-256 over the canonical JSON of
`{policy, log, action_digest}` — the policy fingerprint, the
session's event log as serialized by phlowgard, and the action
digest — taken *before* the proposal and verdict events are
recorded (those are the decision's outputs, not its inputs).
A verifier who legitimately holds the inputs (the policy, the
log, the action, the caller identity) can recompute it; nobody
else learns anything from it.

## 6. Verification

A third party verifies a receipt with only the receipt and the
signer's public keys (Ed25519 32 bytes, ML-DSA-65 1952 bytes,
hex): check the `signer` field names the expected key
fingerprint, rebuild the canonical form, and run the two checks
of §5. The reference implementation is
`phlow_mcp::receipt::verify_receipt`. No session state, server
contact, or transcript is needed.

## 7. Fallback behaviour

Graceful degradation is total, in both directions:

- Client does not negotiate → the call's result and refusals are
  **byte-identical** to the pre-extension dispatch: no `_meta`
  key, no error `data`, no changed codes or messages.
- Server does not advertise (no signer configured) → nothing
  changes for any client.
- Negotiation names an unknown revision → treated as not
  negotiated.
- No phlowgard gate is configured → the extension may still be
  advertised and negotiated, but no receipts are issued, because
  no decisions occur.

Receipt issuance never fails a call: the signer is in-process
and deterministic, and issuance happens after the decision, on
the carriage path only.

## 8. Operator configuration

Receipts are signed by the server, so the signer is operator
custody, configured exactly like phlow's other operator layers:

- Environment: `PHLOW_PHLOWGARD_RECEIPT_KEY_FILE` names a JSON
  key file `{"ed25519_seed": "<64 hex>", "mldsa65_seed": "<64
  hex>"}` (the Ed25519 secret seed and the ML-DSA-65 key seed,
  32 bytes each). Unset → the extension is not offered. A
  malformed file is a startup error, never a silent disable.
- Key generation is an operator act, offline, e.g.:
  `head -c 32 /dev/urandom | xxd -p -c 64` per seed. The seeds
  never enter a client's hands; the public keys (derivable from
  the seeds) are what verifiers pin.
- Key rotation mints a new `signer` fingerprint; old receipts
  keep verifying under the old public keys. Rotation is a new
  key file, not a new revision — the wire format does not
  change.

## 9. Revision policy

Revision `"1"` is the initial revision. A breaking change to
the receipt format, the canonical form, or the settings schema
increments the revision string; old and new behaviour coexist
under negotiation (a peer enables only revisions it knows). A
merely additive change (a new optional receipt field) does not
increment it — but note that any new field joins the canonical
form only in a new revision, since the signatures cover the
field set exactly.
