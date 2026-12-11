//! The task-progress payload convention: `ai.qompass/task-progress`,
//! revision `"1"` (estate convention, Owner ruling 2026-12-10;
//! design of record `PROGRESS-CONVENTION.md` in the extensions
//! audit). Phlow is the convention's first implementation, on its
//! SEP-2663 Tasks surface ([`crate::tasks`]).
//!
//! Plain words: a task's status transitions say `working`, then
//! what the run returned — nothing in between. This convention
//! carries the in-between: typed progress events (a log line, a
//! phase change, a coarse percent, a partial-result pointer)
//! emitted by a running task, retained in a bounded ring on the
//! task record, and carried two ways — live, in the `_meta` of
//! `notifications/tasks`, and as the floor, in the `_meta` of the
//! `DetailedTask` that `tasks/get` returns. Live delivery is an
//! enhancement, never the record: a client that reads no
//! notification loses nothing it could not recover by polling.
//!
//! Negotiation discipline (the receipt extension's posture,
//! applied to a second extension): the identifier is advertised
//! alongside `io.modelcontextprotocol/tasks` — never alone —
//! with the revision and the bound values as its settings, so
//! the contract's numbers are on the wire. A client that does
//! not declare it back observes byte-identical behaviour to
//! plain SEP-2663: no progress payload is emitted anywhere for
//! that session. Unknown settings fields are ignored.
//!
//! Three readings of the design, pinned here where the code
//! must choose:
//!
//! * Sequence numbers are assigned when an event is presented
//!   for retention, before the bounds policy runs. A dropped
//!   event therefore leaves a gap in the retained tail, and
//!   `droppedEvents` plus the gaps together make every loss
//!   visible — loss is counted, never silent.
//! * When the rate bound bites, the design's policy replaces
//!   (percent, same-name phase), drops (the incoming `note`),
//!   or retains anyway (`partial` — dropped only by the
//!   retention ring). The wording difference is the meaning:
//!   notes are shed, partials are not.
//! * The ring tracks the highest sequence offered on the live
//!   channel; "unsent" in the coalescing policy means a retained
//!   event past that cursor. Phlow's serve is one session per
//!   server, so the cursor is exact here; the floor channel is
//!   authoritative regardless.

use std::collections::{HashSet, VecDeque};
use std::time::Instant;

use rmcp::model::{ExtensionCapabilities, RequestMetaObject};
use serde_json::{Map, Value, json};

/// The extension identifier, advertised in the server's
/// capabilities and requested in the client's.
pub const EXTENSION_ID: &str = "ai.qompass/task-progress";

/// The convention revision this server speaks. A client that
/// negotiated a different revision gets nothing (the design's
/// §8 rule); an absent revision is this initial one (the
/// framework's rule, as the receipt extension reads it).
pub const EXTENSION_REVISION: &str = "1";

/// Hard bound: one event's serialized size, bytes.
pub const MAX_EVENT_BYTES: usize = 4_096;

/// Hard bound: sustained event rate per task (events/second).
pub const MAX_EVENTS_PER_SECOND: u32 = 4;

/// The rate bound's burst capacity, in events.
pub const RATE_BURST: usize = 16;

/// Hard bound: events retained per task.
pub const RETAINED_EVENTS: usize = 128;

/// Hard bound: serialized bytes retained per task.
pub const RETAINED_BYTES: usize = 262_144;

/// Hard bound: the live channel's `events` array per
/// notification, bytes. The remainder stays in the retained
/// tail for the floor channel.
pub const LIVE_PAYLOAD_MAX_BYTES: usize = 64 * 1024;

/// The server's own live-delivery floor, milliseconds: a
/// client's `minIntervalMs` may raise the coalescing interval
/// but never lowers it below this (the design's §3 rule).
pub const MIN_LIVE_INTERVAL_MS: u64 = 250;

/// The settings the server advertises for the extension in
/// `server/discover`: the revision on offer and the design's
/// §5 bound values, so the numbers are on the wire.
pub fn advertised_settings() -> Map<String, Value> {
    let mut settings = Map::new();
    settings.insert(
        "revision".to_string(),
        Value::String(EXTENSION_REVISION.to_string()),
    );
    settings.insert(
        "maxEventBytes".to_string(),
        Value::from(MAX_EVENT_BYTES as u64),
    );
    settings.insert(
        "maxEventsPerSecond".to_string(),
        Value::from(u64::from(MAX_EVENTS_PER_SECOND)),
    );
    settings.insert(
        "retainedEvents".to_string(),
        Value::from(RETAINED_EVENTS as u64),
    );
    settings.insert(
        "retainedBytes".to_string(),
        Value::from(RETAINED_BYTES as u64),
    );
    settings
}

/// The capability map `server/discover` carries for this
/// extension: the one identifier, at this revision, with the
/// bound values as settings.
pub fn advertised_extensions() -> ExtensionCapabilities {
    let mut extensions = ExtensionCapabilities::new();
    extensions.insert(EXTENSION_ID.to_string(), advertised_settings());
    extensions
}

/// What a client asked for when it declared the extension
/// (design §3): the event kinds it wants live (others are
/// retained but not sent live), and its live-delivery floor.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClientProgressSettings {
    /// Kinds to deliver live; `None` is all four kinds.
    pub kinds: Option<HashSet<String>>,
    /// The client's requested live-delivery floor (ms).
    pub min_interval_ms: u64,
}

impl ClientProgressSettings {
    /// The effective live-delivery floor: the client's request,
    /// raised to the server's own floor, never lowered.
    pub fn live_interval_ms(&self) -> u64 {
        self.min_interval_ms.max(MIN_LIVE_INTERVAL_MS)
    }

    /// Whether this kind passes the client's live filter.
    fn wants(&self, kind: &str) -> bool {
        self.kinds.as_ref().is_none_or(|kinds| kinds.contains(kind))
    }
}

/// Did the client negotiate the extension on this request, and
/// with what settings? The modern era carries client
/// capabilities per request in `_meta`. Negotiation requires
/// the Tasks extension beside it (the design's §2 rule: the
/// extension rides on Tasks, never alone) and a revision this
/// server knows.
pub fn negotiated(meta: &RequestMetaObject) -> Option<ClientProgressSettings> {
    let capabilities = meta.client_capabilities()?;
    if !capabilities.supports_tasks() {
        return None;
    }
    let extensions = capabilities.extensions?;
    let entry = extensions.get(EXTENSION_ID)?;
    match entry.get("revision") {
        None => {}
        Some(revision) if revision.as_str() == Some(EXTENSION_REVISION) => {}
        Some(_) => return None,
    }
    Some(parse_client_settings(entry.get("settings")))
}

/// Parse a client's `settings` object (design §3). Every field
/// is optional; unknown fields and malformed values are
/// ignored, falling back to the defaults — the
/// receipt/interceptors posture.
fn parse_client_settings(settings: Option<&Value>) -> ClientProgressSettings {
    let mut parsed = ClientProgressSettings::default();
    let Some(settings) = settings.and_then(Value::as_object) else {
        return parsed;
    };
    if let Some(kinds) = settings.get("kinds").and_then(Value::as_array) {
        parsed.kinds = Some(
            kinds
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        );
    }
    if let Some(interval) = settings.get("minIntervalMs").and_then(Value::as_u64) {
        parsed.min_interval_ms = interval;
    }
    parsed
}

/// One progress event as a producer presents it: the kind and
/// its kind fields. The ring assigns `seq` and `at` at
/// retention time (design §5).
#[derive(Debug, Clone, PartialEq)]
pub struct EventDraft {
    kind: &'static str,
    fields: Map<String, Value>,
}

impl EventDraft {
    /// A log line from the run.
    pub fn note(text: impl Into<String>) -> EventDraft {
        let mut fields = Map::new();
        fields.insert("text".to_string(), Value::String(text.into()));
        EventDraft {
            kind: "note",
            fields,
        }
    }

    /// The run entered a named phase; `index`/`of` (1-based)
    /// when the phase is one of a known sequence.
    pub fn phase(name: impl Into<String>, index: Option<u64>, of: Option<u64>) -> EventDraft {
        let mut fields = Map::new();
        fields.insert("name".to_string(), Value::String(name.into()));
        if let Some(index) = index {
            fields.insert("index".to_string(), Value::from(index));
        }
        if let Some(of) = of {
            fields.insert("of".to_string(), Value::from(of));
        }
        EventDraft {
            kind: "phase",
            fields,
        }
    }

    /// Coarse completion, 0–100. Producers emit on change, not
    /// on a timer (design §5).
    pub fn percent(value: u64) -> EventDraft {
        let mut fields = Map::new();
        fields.insert("value".to_string(), Value::from(value));
        EventDraft {
            kind: "percent",
            fields,
        }
    }

    /// A partial result exists somewhere addressable. The
    /// payload itself is never inlined in the event.
    pub fn partial(
        reference: impl Into<String>,
        media_type: Option<String>,
        bytes: Option<u64>,
    ) -> EventDraft {
        let mut fields = Map::new();
        fields.insert("ref".to_string(), Value::String(reference.into()));
        if let Some(media_type) = media_type {
            fields.insert("mediaType".to_string(), Value::String(media_type));
        }
        if let Some(bytes) = bytes {
            fields.insert("bytes".to_string(), Value::from(bytes));
        }
        EventDraft {
            kind: "partial",
            fields,
        }
    }

    /// The event's kind string.
    pub fn kind(&self) -> &'static str {
        self.kind
    }
}

/// One retained event: its assigned sequence, its serialized
/// size (the byte accounting's unit), and the wire object.
struct RetainedEvent {
    seq: u64,
    byte_len: usize,
    value: Value,
}

/// A live-channel delta: the payload object to send, the
/// sequence the session has now been offered up to, and how
/// many events the payload carries.
pub struct ProgressDelta {
    /// The §4 payload object (`revision`/`events`/
    /// `droppedEvents`/`latestSeq`).
    pub payload: Value,
    /// The highest sequence offered to the session, including
    /// events its kind filter excluded.
    pub offered_seq: u64,
    /// Events carried in this payload.
    pub included: usize,
}

/// The per-task progress ring: bounded retention, the rate
/// bound's token bucket, and the drop/coalesce policy (design
/// §5). The producer of progress is never blocked, slowed, or
/// failed by any bound — `push` always returns.
pub struct ProgressRing {
    events: VecDeque<RetainedEvent>,
    retained_bytes: usize,
    /// Next sequence to assign; `latest_seq` is this minus one.
    next_seq: u64,
    /// Cumulative events the bounds discarded, coalesce-aways
    /// included: loss is always visible, never silent.
    dropped: u64,
    /// Token bucket state (rate bound).
    tokens: f64,
    last_refill: Option<Instant>,
    /// Highest sequence offered on the live channel.
    live_sent_seq: u64,
}

impl ProgressRing {
    /// A new, empty ring.
    pub fn new() -> ProgressRing {
        ProgressRing {
            events: VecDeque::new(),
            retained_bytes: 0,
            next_seq: 1,
            dropped: 0,
            tokens: RATE_BURST as f64,
            last_refill: None,
            live_sent_seq: 0,
        }
    }

    /// The newest sequence ever assigned for the task (0 when
    /// nothing was ever presented).
    pub fn latest_seq(&self) -> u64 {
        self.next_seq - 1
    }

    /// Present one event for retention. `at` is the emission
    /// timestamp (the store's ISO-8601 discipline); `now` is
    /// the monotonic clock the rate bucket runs on.
    pub fn push(&mut self, draft: EventDraft, now: Instant, at: &str) {
        let seq = self.next_seq;
        self.next_seq += 1;
        let kind = draft.kind();
        let object = match sized_object(draft, seq, at) {
            Some(object) => object,
            None => {
                // Oversize and not a truncatable note: dropped
                // and counted.
                self.dropped += 1;
                return;
            }
        };
        let byte_len = serialized_len(&object);
        if self.take_token(now) {
            self.retain(seq, byte_len, Value::Object(object));
            return;
        }
        // The rate bound bites: the design's drop/coalesce
        // policy, in its stated order.
        match kind {
            "percent" => {
                if self.replace_unsent(|value| value["kind"] == "percent") {
                    self.retain(seq, byte_len, Value::Object(object));
                } else {
                    self.dropped += 1;
                }
            }
            "phase" => {
                let name = object["name"].clone();
                if self.replace_unsent(|value| value["kind"] == "phase" && value["name"] == name) {
                    self.retain(seq, byte_len, Value::Object(object));
                } else {
                    self.dropped += 1;
                }
            }
            // Partials are never coalesced and never dropped
            // by the rate bound — only by the retention ring.
            "partial" => self.retain(seq, byte_len, Value::Object(object)),
            // Notes are dropped and counted.
            _ => self.dropped += 1,
        }
    }

    /// The floor-channel payload: the full retained tail
    /// (design §4).
    pub fn tail_payload(&self) -> Value {
        payload_object(
            self.events
                .iter()
                .map(|event| event.value.clone())
                .collect(),
            self.dropped,
            self.latest_seq(),
        )
    }

    /// The live-channel delta for one session: retained events
    /// past `after_seq`, filtered to the kinds the client wants
    /// live, the array capped at [`LIVE_PAYLOAD_MAX_BYTES`]
    /// (the remainder stays in the tail for the floor channel).
    pub fn delta(&self, after_seq: u64, settings: &ClientProgressSettings) -> ProgressDelta {
        let mut included = Vec::new();
        let mut included_bytes = 0usize;
        let mut offered_seq = after_seq;
        for event in &self.events {
            if event.seq <= after_seq {
                continue;
            }
            let kind = event.value["kind"].as_str().unwrap_or_default();
            if !settings.wants(kind) {
                // Offered (the session never wants it live) but
                // not carried.
                offered_seq = event.seq;
                continue;
            }
            // +1 per event accounts the array's separators.
            if included_bytes + event.byte_len + 1 > LIVE_PAYLOAD_MAX_BYTES {
                break;
            }
            included_bytes += event.byte_len + 1;
            offered_seq = event.seq;
            included.push(event.value.clone());
        }
        let included_count = included.len();
        ProgressDelta {
            payload: payload_object(included, self.dropped, self.latest_seq()),
            offered_seq,
            included: included_count,
        }
    }

    /// Record that the live channel has been offered up to
    /// `seq` (the coalescing policy's "unsent" cursor).
    pub fn mark_live_sent(&mut self, seq: u64) {
        self.live_sent_seq = self.live_sent_seq.max(seq);
    }

    /// Refill and try to spend one rate token.
    fn take_token(&mut self, now: Instant) -> bool {
        if let Some(last) = self.last_refill {
            let elapsed = now.duration_since(last).as_secs_f64();
            self.tokens =
                (self.tokens + elapsed * f64::from(MAX_EVENTS_PER_SECOND)).min(RATE_BURST as f64);
        }
        self.last_refill = Some(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Remove the oldest unsent retained event matching
    /// `pred`, counting it as dropped; whether one was removed.
    fn replace_unsent(&mut self, pred: impl Fn(&Value) -> bool) -> bool {
        let Some(position) = self
            .events
            .iter()
            .position(|event| event.seq > self.live_sent_seq && pred(&event.value))
        else {
            return false;
        };
        let removed = self.events.remove(position).expect("position is in range");
        self.retained_bytes -= removed.byte_len;
        self.dropped += 1;
        true
    }

    /// Retain one event, then enforce the retention ring:
    /// oldest evicted first, every eviction counted.
    fn retain(&mut self, seq: u64, byte_len: usize, value: Value) {
        if byte_len > RETAINED_BYTES {
            self.dropped += 1;
            return;
        }
        self.events.push_back(RetainedEvent {
            seq,
            byte_len,
            value,
        });
        self.retained_bytes += byte_len;
        while self.events.len() > RETAINED_EVENTS || self.retained_bytes > RETAINED_BYTES {
            let evicted = self.events.pop_front().expect("the ring is non-empty");
            self.retained_bytes -= evicted.byte_len;
            self.dropped += 1;
        }
    }
}

impl Default for ProgressRing {
    fn default() -> ProgressRing {
        ProgressRing::new()
    }
}

/// The §4 payload object shared by both channels.
fn payload_object(events: Vec<Value>, dropped: u64, latest_seq: u64) -> Value {
    json!({
        "revision": EXTENSION_REVISION,
        "events": events,
        "droppedEvents": dropped,
        "latestSeq": latest_seq,
    })
}

/// Build the wire object for a draft with its assigned `seq`
/// and `at`, enforcing the per-event size bound: an oversize
/// `note` is truncated to fit and marked; any other oversize
/// event returns `None` (dropped and counted by the caller).
fn sized_object(draft: EventDraft, seq: u64, at: &str) -> Option<Map<String, Value>> {
    let kind = draft.kind();
    let mut object = draft.fields;
    object.insert("seq".to_string(), Value::from(seq));
    object.insert("at".to_string(), Value::String(at.to_string()));
    object.insert("kind".to_string(), Value::String(kind.to_string()));
    if serialized_len(&object) <= MAX_EVENT_BYTES {
        return Some(object);
    }
    if kind != "note" {
        return None;
    }
    let text = object["text"].as_str().unwrap_or_default().to_string();
    object.insert("truncated".to_string(), Value::Bool(true));
    object.insert("text".to_string(), Value::String(String::new()));
    let overhead = serialized_len(&object);
    let budget = MAX_EVENT_BYTES.saturating_sub(overhead);
    let truncated = truncate_to_json_budget(&text, budget);
    object.insert("text".to_string(), Value::String(truncated));
    debug_assert!(serialized_len(&object) <= MAX_EVENT_BYTES);
    Some(object)
}

/// The longest prefix of `text` whose JSON-escaped size fits
/// `budget` bytes. Escaping is accounted per char, so the
/// result is exact.
fn truncate_to_json_budget(text: &str, budget: usize) -> String {
    let mut used = 0usize;
    let mut out = String::new();
    for ch in text.chars() {
        let cost = match ch {
            '"' | '\\' => 2,
            ch if (ch as u32) < 0x20 => 6,
            ch => ch.len_utf8(),
        };
        if used + cost > budget {
            break;
        }
        used += cost;
        out.push(ch);
    }
    out
}

/// The serialized size of a JSON object, in bytes.
fn serialized_len(object: &Map<String, Value>) -> usize {
    serde_json::to_string(&Value::Object(object.clone()))
        .expect("a JSON object serializes")
        .len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const AT: &str = "2026-12-10T00:00:00Z";

    fn burst(ring: &mut ProgressRing, drafts: Vec<EventDraft>) {
        let now = Instant::now();
        for draft in drafts {
            ring.push(draft, now, AT);
        }
    }

    #[test]
    fn advertised_settings_carry_the_design_bounds() {
        let settings = advertised_settings();
        assert_eq!(settings["revision"], EXTENSION_REVISION);
        assert_eq!(settings["maxEventBytes"], MAX_EVENT_BYTES as u64);
        assert_eq!(settings["maxEventsPerSecond"], MAX_EVENTS_PER_SECOND as u64);
        assert_eq!(settings["retainedEvents"], RETAINED_EVENTS as u64);
        assert_eq!(settings["retainedBytes"], RETAINED_BYTES as u64);
        let extensions = advertised_extensions();
        assert_eq!(extensions[EXTENSION_ID], settings);
    }

    #[test]
    fn tail_payload_shape_and_sequence() {
        let mut ring = ProgressRing::new();
        assert_eq!(ring.tail_payload()["latestSeq"], 0);
        burst(
            &mut ring,
            vec![
                EventDraft::phase("run", None, None),
                EventDraft::percent(40),
            ],
        );
        let tail = ring.tail_payload();
        assert_eq!(tail["revision"], "1");
        assert_eq!(tail["droppedEvents"], 0);
        assert_eq!(tail["latestSeq"], 2);
        let events = tail["events"].as_array().expect("events array");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["seq"], 1);
        assert_eq!(events[0]["kind"], "phase");
        assert_eq!(events[0]["at"], AT);
        assert_eq!(events[1]["value"], 40);
    }

    #[test]
    fn oversize_note_is_truncated_to_fit_and_marked() {
        let mut ring = ProgressRing::new();
        ring.push(EventDraft::note("x".repeat(10_000)), Instant::now(), AT);
        let tail = ring.tail_payload();
        let events = tail["events"].as_array().expect("events array");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["truncated"], true);
        let serialized = serde_json::to_string(&events[0]).expect("serializes");
        assert!(serialized.len() <= MAX_EVENT_BYTES, "{}", serialized.len());
        assert_eq!(tail["droppedEvents"], 0);
    }

    #[test]
    fn oversize_non_note_is_dropped_and_counted() {
        let mut ring = ProgressRing::new();
        ring.push(
            EventDraft::phase("n".repeat(10_000), None, None),
            Instant::now(),
            AT,
        );
        let tail = ring.tail_payload();
        assert_eq!(tail["events"].as_array().expect("events array").len(), 0);
        assert_eq!(tail["droppedEvents"], 1);
        // The sequence was still assigned: the gap is the
        // visible loss.
        assert_eq!(tail["latestSeq"], 1);
    }

    #[test]
    fn rate_bound_drops_notes_and_counts_them() {
        let mut ring = ProgressRing::new();
        let drafts: Vec<EventDraft> = (0..RATE_BURST + 5)
            .map(|i| EventDraft::note(format!("line {i}")))
            .collect();
        burst(&mut ring, drafts);
        let tail = ring.tail_payload();
        assert_eq!(
            tail["events"].as_array().expect("events array").len(),
            RATE_BURST
        );
        assert_eq!(tail["droppedEvents"], 5);
    }

    #[test]
    fn rate_bound_replaces_unsent_percent_but_not_sent() {
        let mut ring = ProgressRing::new();
        let now = Instant::now();
        // Retain a percent while tokens last, then spend the
        // rest of the burst on notes so later percents contend
        // under the rate bound.
        ring.push(EventDraft::percent(10), now, AT);
        for i in 0..RATE_BURST - 1 {
            ring.push(EventDraft::note(format!("line {i}")), now, AT);
        }
        ring.push(EventDraft::percent(20), now, AT);
        let tail = ring.tail_payload();
        let percents: Vec<&Value> = tail["events"]
            .as_array()
            .expect("events array")
            .iter()
            .filter(|event| event["kind"] == "percent")
            .collect();
        assert_eq!(percents.len(), 1);
        assert_eq!(percents[0]["value"], 20);
        // Once the percent has been offered live it is history:
        // a further over-rate percent is dropped, not replaced.
        ring.mark_live_sent(ring.latest_seq());
        ring.push(EventDraft::percent(30), now, AT);
        let tail = ring.tail_payload();
        let percents: Vec<&Value> = tail["events"]
            .as_array()
            .expect("events array")
            .iter()
            .filter(|event| event["kind"] == "percent")
            .collect();
        assert_eq!(percents.len(), 1);
        assert_eq!(percents[0]["value"], 20);
    }

    #[test]
    fn rate_bound_replaces_same_name_phase_only() {
        let mut ring = ProgressRing::new();
        let now = Instant::now();
        // Retain a "code" phase while tokens last, then drain
        // the burst so later phases contend under the rate
        // bound (one further note is shed in the draining).
        ring.push(EventDraft::phase("code", Some(2), Some(3)), now, AT);
        for i in 0..RATE_BURST {
            ring.push(EventDraft::note(format!("line {i}")), now, AT);
        }
        // A different phase name has nothing to replace: it is
        // dropped. The same name replaces the unsent retained
        // phase.
        ring.push(EventDraft::phase("review", Some(3), Some(3)), now, AT);
        ring.push(EventDraft::phase("code", Some(2), Some(3)), now, AT);
        let tail = ring.tail_payload();
        let phases: Vec<&Value> = tail["events"]
            .as_array()
            .expect("events array")
            .iter()
            .filter(|event| event["kind"] == "phase")
            .collect();
        assert_eq!(phases.len(), 1);
        assert_eq!(phases[0]["name"], "code");
        // Shed note + dropped review phase + replaced code phase.
        assert_eq!(tail["droppedEvents"], 3);
    }

    #[test]
    fn partials_are_retained_past_the_rate_bound() {
        let mut ring = ProgressRing::new();
        let now = Instant::now();
        for i in 0..RATE_BURST {
            ring.push(EventDraft::note(format!("line {i}")), now, AT);
        }
        ring.push(EventDraft::partial("phlow://result/1", None, None), now, AT);
        let tail = ring.tail_payload();
        let partials: Vec<&Value> = tail["events"]
            .as_array()
            .expect("events array")
            .iter()
            .filter(|event| event["kind"] == "partial")
            .collect();
        assert_eq!(partials.len(), 1);
        assert_eq!(tail["droppedEvents"], 0);
    }

    #[test]
    fn token_bucket_refills_with_time() {
        let mut ring = ProgressRing::new();
        let start = Instant::now();
        for i in 0..RATE_BURST {
            ring.push(EventDraft::note(format!("line {i}")), start, AT);
        }
        ring.push(EventDraft::note("too soon"), start, AT);
        assert_eq!(ring.tail_payload()["droppedEvents"], 1);
        // One second refills four tokens.
        let later = start + Duration::from_secs(1);
        for i in 0..4 {
            ring.push(EventDraft::note(format!("refilled {i}")), later, AT);
        }
        assert_eq!(ring.tail_payload()["droppedEvents"], 1);
        ring.push(EventDraft::note("too soon again"), later, AT);
        assert_eq!(ring.tail_payload()["droppedEvents"], 2);
    }

    #[test]
    fn retention_ring_evicts_oldest_and_counts() {
        let mut ring = ProgressRing::new();
        let start = Instant::now();
        // Pace the pushes so the rate bound never bites: the
        // eviction under test is the retention ring's alone.
        for i in 0..(RETAINED_EVENTS + 10) {
            let at = start + Duration::from_millis(300 * i as u64);
            ring.push(EventDraft::note(format!("line {i}")), at, AT);
        }
        let tail = ring.tail_payload();
        let events = tail["events"].as_array().expect("events array");
        assert_eq!(events.len(), RETAINED_EVENTS);
        assert_eq!(tail["droppedEvents"], 10);
        assert_eq!(events[0]["text"], "line 10");
    }

    #[test]
    fn delta_filters_kinds_and_caps_bytes() {
        let mut ring = ProgressRing::new();
        burst(
            &mut ring,
            vec![
                EventDraft::phase("run", None, None),
                EventDraft::note("hello"),
                EventDraft::percent(50),
            ],
        );
        let mut kinds = HashSet::new();
        kinds.insert("phase".to_string());
        let settings = ClientProgressSettings {
            kinds: Some(kinds),
            min_interval_ms: 0,
        };
        let delta = ring.delta(0, &settings);
        assert_eq!(delta.included, 1);
        // The cursor passes the filtered events too: the
        // session has been offered everything up to seq 3.
        assert_eq!(delta.offered_seq, 3);
        assert_eq!(delta.payload["events"][0]["kind"], "phase");
        // A second delta from the cursor is empty.
        let delta = ring.delta(delta.offered_seq, &settings);
        assert_eq!(delta.included, 0);
    }

    #[test]
    fn settings_parse_ignores_unknown_fields_and_bad_values() {
        let parsed = parse_client_settings(Some(&json!({
            "kinds": ["note", 7, "phase"],
            "minIntervalMs": 500,
            "somethingElse": true,
        })));
        assert_eq!(parsed.min_interval_ms, 500);
        assert_eq!(parsed.live_interval_ms(), 500);
        let kinds = parsed.kinds.expect("kinds parsed");
        assert!(kinds.contains("note") && kinds.contains("phase"));
        assert_eq!(kinds.len(), 2);
        // The server floor raises a smaller request.
        let parsed = parse_client_settings(Some(&json!({"minIntervalMs": 0})));
        assert_eq!(parsed.live_interval_ms(), MIN_LIVE_INTERVAL_MS);
        // No settings object at all: the defaults.
        assert_eq!(
            parse_client_settings(None),
            ClientProgressSettings::default()
        );
        assert_eq!(
            parse_client_settings(Some(&json!("junk"))),
            ClientProgressSettings::default()
        );
    }
}
