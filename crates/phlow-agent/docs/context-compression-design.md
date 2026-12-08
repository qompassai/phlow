# Reversible message-range compression — design (phlow programme item)

Status: DESIGN, written 2026-12-08 before any build code (decision
walk item #17, proposal P3). Build follows this design in the same
lane; Pax gates any merge to main.

## Canon pin

This design derives **only** from the behavioural description in the
intake census §4. The reference implementation is
AGPL-3.0-or-later: its code was never read for this design and none
may be used. Mechanism crosses; content never does (Bloch clause).

| source | sha256 |
|---|---|
| `opencode-plugin-intake-20261207/CENSUS.md` (§4 is the design source) | `be402cc0b3f4cb7368026b24ad106c3842b4e446d87b2a19feaa45b06ac7fb0b` |
| `opencode-plugin-intake-20261207/PROPOSALS.md` (P3 statement) | `8e2b18969f4d277023aff3f4663aa5a2fb218b1d3682260ca503393b687d1d16` |
| reference package manifest (pin recorded in CENSUS.md, not read here) | `9ae55cf9d28d0a0d55eb01092613b60fdce7b9b402cf99cedfc1b7381b40a592` |
| reference entry file (pin recorded in CENSUS.md, not read here) | `42ff5e133df5552779ce61cbe79e5dfe146f8494324f934b2231c042010844b1` |

Behavioural facts used from CENSUS.md §4, and nothing else:

1. Compression is model- or user-driven, over message **ranges** or a
   **single message** (`range` | `message` modes).
2. Originals are **persisted per session**, so a compressed range can
   be **decompressed** and **recompressed** — compression is
   reversible, never destructive.
3. A **compress permission tri-state** (`ask | allow | deny`) governs
   model-driven compression, synced with the host permission snapshot.
4. A **protection model**: protected tool names, protected file-path
   glob patterns, protected user messages, protected tagged content,
   and a turn-protection window over the most recent turns.
5. A **pressure model**: max/min context limits as absolute counts or
   a percentage of the model window, per-model overrides, and a
   **nudge cadence** that prompts the model to compress.
6. **Commands**: context (stats), sweep, manual, decompress,
   recompress, help.
7. Token counting exists in the reference; the estate shape (below)
   measures bytes itself and accepts host-recorded true token counts,
   following the existing `context_api` precedent — it does not adopt
   the reference's tokenizer dependency.

## Existing estate state (what this must not duplicate)

`phlow-agent::solpi::context_api` (Manuscript Phase 1) already gives
the harness an archive-backed `collapse / retrieve` over *events*,
with a pinned task, a tally no compaction can reach, and true-count
usage recording. That is the harness-driven arm.

This programme item is the **model-facing compression arm over the
live message transcript**, which `context_api` does not provide:

- compression targets transcript *messages* (user / assistant / tool
  output / reasoning), addressed by stable message id ranges;
- the model can request compression itself (a compress operation the
  model can call), subject to the permission tri-state;
- pressure accounting and nudges are first-class outputs, so the loop
  can prompt compression before the window forces it;
- decompress / recompress operate on the live transcript in place.

Where the two arms meet: both archive originals and never discard.
A later tranche may unify the archives; this design does not merge
them (surgical scope).

## Design

### Data model

- `CompressibleMessage`: id (stable, never reused), turn, kind
  (reusing `context_prune::ItemKind`), tool name, content, pinned
  flag, file refs, tagged flag. Same protection inputs as P2's
  `TranscriptItem`, deliberately — one protection vocabulary.
- `RangeId`: monotonic u64 per session store.
- `CompressedRange`: range id, the summary message id standing in the
  live transcript, the original message ids in order, the mode
  (`Range` | `Message`), and the summary byte size.
- `SessionArchive`: bounded map `RangeId -> Vec<CompressibleMessage>`
  holding the originals, persisted per session by the caller (the
  store is in-memory here; the caller owns durability, exactly as
  `ContextLedger`'s caller owns its snapshot seam).

### Operations (all fallible, all bounded)

- `compress(ids, mode, summary, approval)` — validates: feature
  enabled; permission (`Allow`, or `Ask` + explicit approval, `Deny`
  refuses); range non-empty, ids exist and are contiguous in the live
  transcript; no protected message inside (protection model shared
  with P2: pinned, protected tool, protected file glob, user messages
  when configured, tagged content, recent-turn window); summary
  within `SUMMARY_BYTES_MAX`. On success the originals move to the
  archive and one summary message takes their place.
- `decompress(range_id)` — removes the summary message and restores
  the archived originals at its position, byte-for-byte.
- `recompress(range_id, new_summary, approval)` — swaps the summary
  of an already-compressed range; originals stay archived. Same
  permission and summary bounds as `compress`.
- `stats()` — the `context` command shape: live bytes, archived
  bytes, compressed-range count, measured pressure.
- `nudge_due(current_turn)` — true when measured pressure is at or
  above the configured minimum limit **and** at least
  `nudge_cadence_turns` turns passed since the last nudge.

### Summariser path

This module makes **no model or network calls** (the solpi scope cut,
same as `reducer`): the summary is caller-supplied. The design seam
is a `Summariser` trait (`summarise(&[CompressibleMessage]) ->
Result<String, CompressError>`) so the loop can bind a phlow-llm
summariser later without changing the store. The build ships a
`CallerSummary` marker path (summary passed to `compress` directly);
wiring a live phlow-llm summariser is a named follow-on, not part of
this build's gates.

### Pressure model

- `PressureLimit`: `Bytes(usize)` or `PercentOfWindow(u32)` (1..=100,
  validated at construction), resolved against a configured window
  byte size.
- Per-model overrides: a map from model name to a `PressureConfig`;
  lookup falls back to the default config. (Build scope: the map and
  lookup land; populating per-model entries is operator config.)
- Sizes are **measured from message content by this module**, never
  trusted from caller claims (the estate rule from `context_compact`).

### Configuration

- New `SolpiFeature::RangeCompression`, **disabled by default**,
  enabled only through `SolpiAgentConfig::enable` — the same policy
  route as P2.
- `CompressPolicy`: permission (default `Ask`), min/max pressure
  limits, nudge cadence turns, protection config (reuses
  `context_prune::PruneConfig`'s protection fields via a shared
  `ProtectionConfig` view — build note: reuse `PruneConfig` directly
  to avoid a second protection vocabulary).

### Bounds (named, enforced)

`MESSAGES_MAX 4096`, `RANGES_MAX 256`, `SUMMARY_BYTES_MAX 64 KiB`,
`ARCHIVE_BYTES_MAX 16 MiB`, ids monotonic and never reused, range
span capped at `MESSAGES_MAX`.

### Non-goals

- No tokenizer dependency; no token-accurate counting in this build
  (host-recorded true counts remain `context_api`'s job).
- No persistence layer of its own; no model calls; no new MCP tools
  (the compress operation is an agent-loop API, not a wire surface).
- No change to `context_api` behaviour.

## Gates for the build

Every gate ships a positive control (verifier clause): a planted
message/range whose fate is known by construction.

1. Round-trip: compress a planted range, decompress, assert the live
   transcript equals the original byte-for-byte.
2. Recompress: summary swaps, originals unchanged in the archive.
3. Permission: `Deny` refuses a planted compress; `Ask` without
   approval refuses; `Ask` with approval and `Allow` succeed.
4. Protection: a planted protected message inside a range refuses
   the whole compress (no partial compression).
5. Disabled by default: default `SolpiAgentConfig` refuses compress.
6. Pressure/nudge: planted sizes cross the min limit exactly at the
   computed turn; cadence suppresses an early second nudge.
7. Bounds: oversize summary and archive-overflow attempts refuse.
