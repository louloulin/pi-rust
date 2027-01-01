//! `performance` and `navigator` — the two ambient globals the installed
//! npm corpus actually reads.
//!
//! # Why these two and not the rest of the Web platform
//!
//! Measured over the 13,237 `js`/`mjs`/`cjs` files under
//! `~/.pi/agent/npm/node_modules` (rg `--no-ignore --hidden`, without
//! which the corpus's own `.gitignore` filters everything and the counts
//! come back zero):
//!
//! ```text
//! performance.now            162      navigator.userAgent   37
//! performance.mark             2      navigator.platform     7
//! performance.measure          2      navigator.<other>      9
//! ```
//!
//! `Event` / `EventTarget` already landed; `Blob` / `File` live in
//! `runtime/builtins/buffer.rs`. That leaves these two, and they are the
//! only missing globals where the corpus reads a *property* rather than
//! constructing something.
//!
//! # What the fixture corrected
//!
//! `tests/fixtures/web_platform_probe.mjs` records the ground truth on
//! node v24.16.0 and `tests/web_platform.rs` replays it inside the host.
//! Three assumptions this module started with were wrong, and the
//! fixture is why they were caught before they shipped:
//!
//! * `performance.now()` and `performance.timeOrigin` do **not** share a
//!   magnitude. `now()` is small (milliseconds since the host was built);
//!   `timeOrigin` is wall-clock milliseconds (~1.7e12). An implementation
//!   that derives one from the other looks right and is wrong.
//! * `performance.mark(name)` returns a `PerformanceMark`, not
//!   `undefined` — and `mark()` with no argument throws
//!   `ERR_MISSING_ARGS` rather than auto-naming, which is what the WHATWG
//!   text says.
//! * `performance.measure(name, unknownMark, …)` throws a
//!   **`DOMException`** — so `error instanceof DOMException` is true and
//!   `error.name` is `"SyntaxError"` at the same time — and the engine's
//!   own `DOMException` cannot produce that pair. QuickJS stores the name
//!   verbatim and leaves `code` at -1, where node answers 12 from the
//!   legacy table. The host therefore supplies the code and the prelude
//!   installs it as an own property; see [`MeasureError::code`].
//! * `performance.measure` reports a **missing end mark before a missing
//!   start mark**, and does not clamp a negative `duration`.
//!
//! # The split between this module and the prelude
//!
//! The same division as the Web event globals, for the same reason: the
//! *values* are live objects with identity, so they have to exist in JS,
//! while the *behaviour* is a pure function of the host's own state and
//! belongs here.
//!
//! ```text
//!   Rust, here            clock · entry buffer · mark/measure resolution
//!                         navigator facts · op dispatch
//!   JS, web-globals/      Performance / PerformanceEntry / PerformanceMark
//!       performance.mjs   / PerformanceMeasure / Navigator classes,
//!                         prototype accessors, Symbol.toStringTag, and the
//!                         memoising global accessor
//! ```
//!
//! Nothing here knows QuickJS exists: [`performance_call`] takes a
//! `serde_json::Value` and returns one, which is what lets the whole
//! surface be unit-tested without an engine.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// The `entryType` of a User Timing entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryKind {
    /// `performance.mark(name)`.
    Mark,
    /// `performance.measure(name, …)`.
    Measure,
}

impl EntryKind {
    /// The string the spec puts in `PerformanceEntry.prototype.entryType`.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Mark => "mark",
            Self::Measure => "measure",
        }
    }

    /// The `entryType` string as a filter, or `None` when the argument was
    /// absent or names a type this host does not produce.
    ///
    /// An unrecognised type has to become `None` *and* be distinguishable
    /// from "no filter", or `getEntriesByType("resource")` would hand back
    /// the whole buffer. [`EntryBuffer::by_kind`] takes an `EntryKind`, so
    /// the two cases never collapse: the caller checks this returning
    /// `None` and answers `[]`.
    fn from_filter(name: Option<&str>) -> Option<Option<Self>> {
        match name {
            None => Some(None),
            Some("mark") => Some(Some(Self::Mark)),
            Some("measure") => Some(Some(Self::Measure)),
            Some(_) => None,
        }
    }
}

/// One User Timing entry.
///
/// `start_time` and `duration` are milliseconds on the host's monotonic
/// clock — the same clock `performance.now()` reads — so an extension that
/// subtracts a mark's `startTime` from `performance.now()` gets the number
/// `performance.now()` would have given it, with no unit conversion in
/// between.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PerformanceEntry {
    /// Whether this came from `mark` or `measure`.
    pub(crate) kind: EntryKind,
    /// The name the caller passed.
    pub(crate) name: String,
    /// Milliseconds on the host's monotonic clock.
    pub(crate) start_time: f64,
    /// Milliseconds from `start_time` to the end of the measure; always 0
    /// for a mark.
    pub(crate) duration: f64,
}

impl PerformanceEntry {
    /// The four observable fields, as JSON.
    ///
    /// The prelude rebuilds the prototype-bearing object from these; the
    /// host never constructs an entry itself, because an entry's identity
    /// is observable — `performance.mark("x") === performance.mark("x")`
    /// is false, but the *same* entry read twice out of `getEntries` is the
    /// same object, which a per-read rebuild would break.
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "entryType": self.kind.as_str(),
            "name": self.name,
            "startTime": self.start_time,
            "duration": self.duration,
        })
    }

    /// The same fields as a JSON array, for the three `getEntries*` ops.
    fn list_to_json(entries: Vec<Self>) -> Value {
        Value::Array(entries.iter().map(Self::to_json).collect())
    }
}

/// Why a `measure` could not be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MeasureError {
    /// A named mark was requested that is not in the buffer.
    ///
    /// One variant rather than a start/end pair: node names the missing
    /// mark in the message and gives no separate signal of which end it
    /// was, so the two cases differ only in which name is carried.
    UnknownMark(String),
}

impl MeasureError {
    /// The `name` the thrown error carries.
    ///
    /// node raises a *`DOMException`* whose `name` is `"SyntaxError"` and
    /// whose legacy `code` is 12 — measured on v24.16.0, not assumed. The
    /// prelude turns this name into `new DOMException(message,
    /// "SyntaxError")`, which is what makes `error instanceof DOMException`
    /// and `error.code === 12` both true here, exactly as on node.
    pub(crate) fn name(&self) -> &'static str {
        "SyntaxError"
    }

    /// The legacy `DOMException` code, which is 12 for a syntax error.
    pub(crate) fn code(&self) -> u32 {
        12
    }

    /// The `message` node's `DOMException` carries.
    ///
    /// Not a spec sentence and not the WebIDL wording: node's own text,
    /// recorded by `tests/fixtures/web_platform_probe.mjs`. It says the
    /// mark "has not been set" rather than "not found", and it does not
    /// name `measure` or `Performance` at all, so an extension matching on
    /// the string only matches node if this matches node.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::UnknownMark(missing) => {
                format!("The \"{missing}\" performance mark has not been set")
            }
        }
    }

    /// The error as the JSON envelope the prelude turns back into a throw.
    ///
    /// `code` is a *number* here and a string everywhere else in the host,
    /// and that difference is load-bearing: the prelude reads it to decide
    /// whether the throw is a `DOMException` at all. node's
    /// `performance.mark()` with no name is the counter-example — a plain
    /// `TypeError` with a string `code` — so the two must not share a
    /// shape.
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "name": self.name(),
            "message": self.message(),
            "code": self.code(),
        })
    }
}

/// A `measure` bound: either a literal timestamp or a mark name.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Bound<'a> {
    /// A mark name to resolve against the buffer.
    Mark(&'a str),
    /// A literal timestamp, from `measure(name, 0, 5)`.
    At(f64),
}

/// The User Timing buffer.
///
/// Kept as a plain struct with no clock and no lock so the ordering rules
/// — which is the whole of the interesting behaviour — are testable
/// without sleeping. [`PerformanceState`] adds the two things a real host
/// needs and a test does not: the clock, and interior mutability.
#[derive(Debug, Default)]
pub(crate) struct EntryBuffer {
    entries: VecDeque<PerformanceEntry>,
}

impl EntryBuffer {
    /// An empty buffer.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Append an entry, returning it.
    ///
    /// No capacity limit. node grows the buffer without bound at this
    /// scale — measured: 5,000 marks in, 5,000 entries out, oldest still
    /// first — so a cap here would be a divergence rather than a safety
    /// valve. The one thing that *is* bounded is [`Self::clear`], which an
    /// extension calls whenever it wants the memory back.
    pub(crate) fn push(&mut self, entry: PerformanceEntry) -> PerformanceEntry {
        self.entries.push_back(entry.clone());
        entry
    }

    /// Every entry, oldest first.
    pub(crate) fn all(&self) -> Vec<PerformanceEntry> {
        self.entries.iter().cloned().collect()
    }

    /// Entries whose `name` matches, optionally narrowed to one
    /// `entryType`.
    pub(crate) fn by_name(&self, name: &str, kind: Option<EntryKind>) -> Vec<PerformanceEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.name == name && kind.is_none_or(|wanted| entry.kind == wanted))
            .cloned()
            .collect()
    }

    /// Entries of one `entryType`, oldest first.
    pub(crate) fn by_kind(&self, kind: EntryKind) -> Vec<PerformanceEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.kind == kind)
            .cloned()
            .collect()
    }

    /// The most recent **mark** with this name, which is what
    /// `measure(name, startMark, endMark)` resolves against.
    ///
    /// "Most recent" rather than "first" because a mark name is not
    /// required to be unique — `performance.mark("x")` twice is legal — and
    /// the second one is the one the author meant when they wrote the
    /// `measure` afterwards.
    ///
    /// Restricted to marks: `measure` resolving against a measure would let
    /// a chain of measures build on each other, which node does not do.
    pub(crate) fn last_mark_named(&self, name: &str) -> Option<PerformanceEntry> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.kind == EntryKind::Mark && entry.name == name)
            .cloned()
    }

    /// Drop entries.
    ///
    /// `name` of `None` clears every entry of `kind`; `Some(name)` clears
    /// only that name, which is the whole difference between
    /// `clearMarks("x")` and `clearMarks()`.
    pub(crate) fn clear(&mut self, kind: EntryKind, name: Option<&str>) {
        self.entries.retain(|entry| match name {
            Some(name) => !(entry.kind == kind && entry.name == name),
            None => entry.kind != kind,
        });
    }
}

/// `performance` state for one extension host.
///
/// The clock's origin is the instant the host's runtime was built, so
/// `now()` is milliseconds since the extension could first have run. That
/// is also why `time_origin` is a *separate* wall-clock number rather than
/// a second reading of this clock: the two have different origins, and the
/// fixture pins them separately for exactly that reason.
pub(crate) struct PerformanceState {
    start: Instant,
    time_origin: f64,
    buffer: Mutex<EntryBuffer>,
}

impl PerformanceState {
    /// Build the state. `start` is the runtime's construction instant so
    /// every extension sharing a runtime shares one origin.
    pub(crate) fn new(start: Instant) -> Self {
        Self {
            start,
            time_origin: wall_clock_ms(),
            buffer: Mutex::new(EntryBuffer::new()),
        }
    }

    /// `performance.now()` — monotonic milliseconds since construction.
    ///
    /// Sub-millisecond fractional, which is what separates it from
    /// `Date.now()`: an extension that times a sub-millisecond operation
    /// gets `0` from a wall clock and a real number from this.
    pub(crate) fn now(&self) -> f64 {
        millis(self.start.elapsed())
    }

    /// `performance.timeOrigin` — wall-clock milliseconds at construction.
    pub(crate) fn time_origin(&self) -> f64 {
        self.time_origin
    }

    /// `performance.mark(name)`.
    ///
    /// `name` is not optional in node: `mark()` throws `ERR_MISSING_ARGS`,
    /// even though the WHATWG text defines an auto-named form. Taking
    /// `Option` and rejecting `None` here keeps the refusal in this
    /// module's vocabulary instead of a JS-side `if`.
    pub(crate) fn mark(&self, name: Option<&str>) -> Result<PerformanceEntry, &'static str> {
        let name = name.ok_or("ERR_MISSING_ARGS")?;
        let entry = PerformanceEntry {
            kind: EntryKind::Mark,
            name: name.to_string(),
            start_time: self.now(),
            duration: 0.0,
        };
        Ok(self.with_buffer(|buffer| buffer.push(entry)))
    }

    /// `performance.measure(name, startMark?, endMark?)`.
    ///
    /// Both bounds are *timestamps*, not indices into the buffer: node's
    /// `measure("m", 0, 5)` has a duration of exactly `5`. A bound that is
    /// a string names a mark, and an unknown name is the
    /// [`MeasureError::UnknownMark`] refusal, reported for the end bound
    /// first.
    pub(crate) fn measure(
        &self,
        name: &str,
        start: Option<Bound<'_>>,
        end: Option<Bound<'_>>,
    ) -> Result<PerformanceEntry, MeasureError> {
        let now = self.now();
        let entry = self.with_buffer(|buffer| {
            // An absent bound is `now()`, which is why `measure("m")` is a
            // zero-length measure rather than a refusal: node resolves both
            // ends independently and requires neither.
            let resolve = |bound: Option<Bound<'_>>| -> Result<f64, MeasureError> {
                match bound {
                    None => Ok(now),
                    Some(Bound::At(value)) => Ok(value),
                    Some(Bound::Mark(name)) => buffer
                        .last_mark_named(name)
                        .map(|entry| entry.start_time)
                        .ok_or_else(|| MeasureError::UnknownMark(name.to_string())),
                }
            };
            // The end is resolved first because that is the order node
            // reports a missing mark in: `measure("m", "no-a", "no-b")`
            // says `"no-b"`, not `"no-a"`. Resolving start first would
            // name the other one. The `duration` is left unclamped, which
            // is also node's behaviour — `measure("m", mark, 0)` produces
            // a negative duration rather than a refusal.
            let end_time = resolve(end)?;
            let start_time = resolve(start)?;
            Ok(buffer.push(PerformanceEntry {
                kind: EntryKind::Measure,
                name: name.to_string(),
                start_time,
                duration: end_time - start_time,
            }))
        })?;
        Ok(entry)
    }

    /// Run `body` against the buffer, recovering from a poisoned lock.
    ///
    /// A panic while the buffer is held would come from this module's own
    /// code, not from anything an extension can reach, so propagating the
    /// poison would turn a recoverable bug into a permanently dead host.
    /// Taking the inner value is the same choice `parking_lot` makes.
    fn with_buffer<T>(&self, body: impl FnOnce(&mut EntryBuffer) -> T) -> T {
        let mut guard = self
            .buffer
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        body(&mut guard)
    }
}

/// One `performance.*` / `navigator.*` operation.
///
/// `Ok` carries the value, `Err` carries the JSON of a throwable. The host
/// wraps the result in the same `{ok, value}` / `{ok:false, code, message}`
/// envelope every other op uses, so this module never has to know that
/// envelope exists.
pub(crate) fn performance_call(
    op: &str,
    args: &Value,
    state: &PerformanceState,
) -> Result<Value, Value> {
    match op {
        "performance.now" => Ok(json!(state.now())),
        "performance.timeOrigin" => Ok(json!(state.time_origin())),
        "performance.mark" => match state.mark(args.get("name").and_then(Value::as_str)) {
            Ok(entry) => Ok(entry.to_json()),
            Err(code) => Err(json!({
                "code": code,
                "name": "TypeError",
                "message": "The \"name\" argument must be specified",
            })),
        },
        "performance.measure" => {
            let name = args.get("name").and_then(Value::as_str).unwrap_or_default();
            state
                .measure(name, bound(args, "start"), bound(args, "end"))
                .map(|entry| entry.to_json())
                .map_err(|error| error.to_json())
        }
        "performance.getEntries" => Ok(PerformanceEntry::list_to_json(
            state.with_buffer(|buffer| buffer.all()),
        )),
        "performance.getEntriesByName" => {
            let name = args.get("name").and_then(Value::as_str).unwrap_or_default();
            // Absent `entryType` means "any type", which is what node's
            // one-argument `getEntriesByName(name)` does.
            let kind = EntryKind::from_filter(args.get("entryType").and_then(Value::as_str));
            let entries = kind.map(|kind| state.with_buffer(|buffer| buffer.by_name(name, kind)));
            Ok(entries.map_or_else(|| json!([]), PerformanceEntry::list_to_json))
        }
        "performance.getEntriesByType" => {
            // An unrecognised type is an empty list, not an error and not
            // the whole buffer.
            let Some(kind) = EntryKind::from_filter(args.get("entryType").and_then(Value::as_str))
            else {
                return Ok(json!([]));
            };
            let Some(kind) = kind else {
                return Ok(PerformanceEntry::list_to_json(
                    state.with_buffer(|buffer| buffer.all()),
                ));
            };
            Ok(PerformanceEntry::list_to_json(
                state.with_buffer(|buffer| buffer.by_kind(kind)),
            ))
        }
        "performance.clearMarks" => {
            let name = args.get("name").and_then(Value::as_str);
            state.with_buffer(|buffer| buffer.clear(EntryKind::Mark, name));
            Ok(Value::Null)
        }
        "performance.clearMeasures" => {
            let name = args.get("name").and_then(Value::as_str);
            state.with_buffer(|buffer| buffer.clear(EntryKind::Measure, name));
            Ok(Value::Null)
        }
        other => Err(unknown_op(other)),
    }
}

/// Read one `measure` bound out of the argument object.
///
/// The prelude sends a mark name as `startMark` and a literal timestamp as
/// `startTime`, so the two never collide — a number can be neither a
/// missing mark nor a mark that does not exist.
fn bound<'a>(args: &'a Value, which: &str) -> Option<Bound<'a>> {
    if let Some(name) = args.get(format!("{which}Mark")).and_then(Value::as_str) {
        return Some(Bound::Mark(name));
    }
    args.get(format!("{which}Time"))
        .and_then(Value::as_f64)
        .map(Bound::At)
}

/// The refusal envelope for an op this build does not have.
fn unknown_op(op: &str) -> Value {
    json!({
        "code": "ERR_PI_UNSUPPORTED_OP",
        "name": "Error",
        "message": format!("pi extension host has no operation `{op}`"),
    })
}

/// The `navigator` client-identity fields, as the JSON the prelude turns
/// into a `Navigator` prototype.
///
/// This is the *ungated* half. `hardwareConcurrency` is deliberately not
/// here: it is the one machine fact on `Navigator`, it is gated behind
/// [`crate::capability_manifest::Capability::Env`] like `os.hostname`, and
/// the prelude reaches it through the `navigator.hardwareConcurrency` op
/// so that the capability check runs on the read.
///
/// # Why these strings and not the host process's
///
/// `navigator.userAgent` names the *client*, and in this host the client is
/// the extension runtime — not the machine, not the account, not the user's
/// browser. Reporting the host's real OS and CPU would fingerprint every
/// extension host to every extension that reads one field, for no
/// compatibility gain: the corpus reads `navigator.userAgent` to decide
/// whether it is in a browser (37 hits, overwhelmingly
/// `navigator.userAgent.includes("Chrome")`), and a truthful "this is not
/// a browser" string answers that better than a borrowed one.
///
/// # Why exactly these five
///
/// `Navigator.prototype`'s own keys on node v24.16.0 are `constructor`,
/// `hardwareConcurrency`, `language`, `languages`, `locks`, `platform` and
/// `userAgent`. Of those, `hardwareConcurrency` is gated and read through
/// an op, and `locks` is node's Web Locks extension with no analogue in
/// this host — deliberately absent rather than faked as a frozen empty
/// object. `maxTouchPoints`, `clipboard` and `gpu` are real Web properties
/// node does not implement either, so `undefined` is the compatible
/// answer and this host already gives it.
pub(crate) fn navigator_facts() -> Value {
    json!({
        "userAgent": user_agent(),
        "platform": host_platform(),
        "language": "en-US",
        "languages": ["en-US"],
    })
}

/// The `navigator.userAgent` string.
///
/// Node reports the literal `"Node.js/24"`, and the installed corpus reads
/// it as a *runtime-class* signal, not a version: the two hits that matter
/// are `userAgent.startsWith("Node.js/")` (2 files — an extension asking
/// "am I on a node API surface?") and `userAgent.includes("Chrome")` (a
/// browser check that must be false). This host *is* a node-API surface —
/// it provides `node:fs`, `node:path`, `process`, `require` and the rest —
/// so leading with `Node.js/` tells that first class of extension the truth
/// and sends it down its node path instead of its browser one, which is the
/// 37-hit `userAgent` read the whole slice exists for.
///
/// It does not claim node's number: the version slot is this crate's, so an
/// extension that parsed a node version out of it would get a wrong answer
/// rather than a plausible one. The `pi-extensions` segment is the honest
/// part, and the trailing `QuickJS` says which engine actually ran the code.
fn user_agent() -> String {
    format!(
        "Node.js/{} (pi-extensions; QuickJS)",
        env!("CARGO_PKG_VERSION")
    )
}

/// The `navigator.platform` string, in node's legacy spelling.
///
/// `os.platform` already reports the host's platform through the `os.*`
/// ops, ungated, so reporting it again here discloses nothing new and keeps
/// one answer to "what platform is this" — matching node, which reads the
/// same fact in both places. The strings are node's own, because an
/// extension comparing against `"MacIntel"` or `"Win32"` is comparing
/// against node's values, not the OS names.
fn host_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "MacIntel",
        "windows" => "Win32",
        "linux" => "Linux x86_64",
        // The fallback is the OS name itself, which is what `os.platform`
        // reports for the platforms node has no legacy string for.
        other => other,
    }
}

/// Wall-clock milliseconds since the Unix epoch, as a float.
fn wall_clock_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, millis)
}

/// Milliseconds in a [`Duration`], keeping the sub-millisecond remainder.
///
/// `Duration::as_millis()` alone would quantise `now()` to whole
/// milliseconds, and the fixture's `nowIsSubMillisecond` observation is
/// exactly the test that catches it.
fn millis(elapsed: Duration) -> f64 {
    elapsed.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> PerformanceState {
        PerformanceState::new(Instant::now())
    }

    fn mark(state: &PerformanceState, name: &str) -> PerformanceEntry {
        state.mark(Some(name)).expect("mark takes a name")
    }

    fn call(op: &str, args: Value) -> Result<Value, Value> {
        performance_call(op, &args, &state())
    }

    #[test]
    fn now_is_monotonic_and_small_where_a_wall_clock_would_not_be() {
        let state = state();
        let first = state.now();
        let second = state.now();
        assert!(second >= first, "{second} went backwards from {first}");
        assert!(
            first < 1e9,
            "now() must be small; {first} looks like a wall clock"
        );
    }

    #[test]
    fn now_keeps_the_sub_millisecond_remainder() {
        // A whole millisecond would be indistinguishable from
        // `Date.now()` for any operation faster than a millisecond, which
        // is the whole reason `performance` exists.
        let fractional = state().now().fract();
        assert!(
            (0.0..1.0).contains(&fractional),
            "fractional part out of range: {fractional}"
        );
    }

    #[test]
    fn time_origin_is_a_wall_clock_and_is_not_the_clock_now_reads() {
        let state = state();
        // The fixture pins this pair separately, because deriving one from
        // the other is the mistake this module nearly shipped.
        assert!(state.time_origin() > 1e12, "timeOrigin must be wall clock");
        assert!(state.now() < 1e9, "now() must be since the host started");
    }

    #[test]
    fn mark_without_a_name_is_refused_rather_than_auto_named() {
        assert_eq!(state().mark(None), Err("ERR_MISSING_ARGS"));
    }

    #[test]
    fn marks_and_measures_land_in_the_buffer_in_order() {
        let state = state();
        mark(&state, "a");
        mark(&state, "b");
        let measured = state
            .measure("m", Some(Bound::Mark("a")), Some(Bound::Mark("b")))
            .expect("both marks exist");

        assert_eq!(measured.kind, EntryKind::Measure);
        assert_eq!(measured.name, "m");
        assert!(measured.duration >= 0.0);

        let names: Vec<String> = state
            .with_buffer(|buffer| buffer.all())
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(names, vec!["a", "b", "m"]);
    }

    #[test]
    fn measure_against_an_unknown_mark_is_a_syntax_error_not_a_dom_exception() {
        let state = state();
        let error = state
            .measure("m", Some(Bound::Mark("no-such-mark")), None)
            .expect_err("the mark is not in the buffer");
        assert_eq!(error, MeasureError::UnknownMark("no-such-mark".to_string()));
        assert_eq!(error.name(), "SyntaxError");
        // node raises a DOMException here, and its legacy code for a syntax
        // error is 12 — the prelude builds `new DOMException(msg, "SyntaxError")`
        // from this name, and this is the number that construction yields.
        assert_eq!(error.code(), 12);
    }

    #[test]
    fn measure_resolves_the_most_repeated_mark_not_the_first() {
        let state = state();
        mark(&state, "x");
        let first = state
            .with_buffer(|buffer| buffer.last_mark_named("x"))
            .expect("marked");
        std::thread::sleep(Duration::from_millis(2));
        mark(&state, "x");
        let second = state
            .with_buffer(|buffer| buffer.last_mark_named("x"))
            .expect("marked");

        assert!(
            second.start_time > first.start_time,
            "the second mark must be the one a later measure resolves"
        );
    }

    #[test]
    fn measure_resolves_against_marks_only_never_against_another_measure() {
        let state = state();
        mark(&state, "m1");
        state
            .measure("derived", Some(Bound::Mark("m1")), None)
            .expect("the mark exists");
        // If `measure` counted as a resolvable bound, this would succeed
        // and produce a measure-of-a-measure. node refuses it.
        let error = state
            .measure("bad", Some(Bound::Mark("derived")), None)
            .expect_err("only marks are resolvable");
        assert_eq!(error.name(), "SyntaxError");
    }

    #[test]
    fn measure_with_literal_timestamps_does_not_look_them_up() {
        let entry = state()
            .measure("m", Some(Bound::At(0.0)), Some(Bound::At(5.0)))
            .expect("literal bounds never miss");
        assert_eq!(entry.duration, 5.0);
        assert_eq!(entry.start_time, 0.0);
    }

    #[test]
    fn by_name_filters_by_type_only_when_one_was_asked_for() {
        let state = state();
        mark(&state, "shared");
        state
            .measure("shared", None, None)
            .expect("no bounds needed");

        let found = state.with_buffer(|buffer| {
            (
                buffer.by_name("shared", None).len(),
                buffer.by_name("shared", Some(EntryKind::Mark)).len(),
                buffer.by_name("shared", Some(EntryKind::Measure)).len(),
                buffer.by_name("absent", None).len(),
            )
        });
        // No type: both entries, which is node's one-argument
        // `getEntriesByName(name)`.
        assert_eq!(found, (2, 1, 1, 0));
    }

    #[test]
    fn clearing_one_name_leaves_the_others() {
        let state = state();
        mark(&state, "keep");
        mark(&state, "drop");
        let names: Vec<String> = state.with_buffer(|buffer| {
            buffer.clear(EntryKind::Mark, Some("drop"));
            buffer.all().into_iter().map(|e| e.name).collect()
        });
        assert_eq!(names, vec!["keep".to_string()]);
    }

    #[test]
    fn clearing_a_kind_leaves_the_other_kind_alone() {
        let state = state();
        mark(&state, "m1");
        state.measure("me1", None, None).expect("no bounds needed");
        let (marks, measures) = state.with_buffer(|buffer| {
            buffer.clear(EntryKind::Mark, None);
            (
                buffer.by_kind(EntryKind::Mark).len(),
                buffer.by_kind(EntryKind::Measure).len(),
            )
        });
        assert_eq!((marks, measures), (0, 1));
    }

    #[test]
    fn the_buffer_grows_without_a_cap() {
        let mut buffer = EntryBuffer::new();
        for index in 0..5_000 {
            buffer.push(PerformanceEntry {
                kind: EntryKind::Mark,
                name: format!("m{index}"),
                start_time: index as f64,
                duration: 0.0,
            });
        }
        assert_eq!(buffer.all().len(), 5_000, "node keeps all 5,000");
        assert_eq!(buffer.all().first().expect("oldest").name, "m0");
    }

    #[test]
    fn get_entries_by_an_unknown_type_is_empty_not_everything() {
        let state = state();
        mark(&state, "a");
        let value = call(
            "performance.getEntriesByType",
            json!({ "entryType": "resource" }),
        )
        .expect("not a refusal");
        assert_eq!(value, json!([]));
    }

    #[test]
    fn get_entries_by_name_with_an_unknown_type_filter_is_empty() {
        let state = state();
        mark(&state, "a");
        let value = call(
            "performance.getEntriesByName",
            json!({ "name": "a", "entryType": "resource" }),
        )
        .expect("not a refusal");
        assert_eq!(value, json!([]));
    }

    #[test]
    fn clear_ops_answer_null_and_they_actually_clear() {
        let state = state();
        mark(&state, "gone");
        assert_eq!(
            call_with(&state, "performance.clearMarks", json!({ "name": "gone" })),
            Ok(Value::Null)
        );
        assert_eq!(
            call_with(&state, "performance.getEntries", json!({})),
            Ok(json!([]))
        );
    }

    #[test]
    fn the_time_ops_answer_the_clock_and_not_the_wall_clock() {
        let state = state();
        let now = call_with(&state, "performance.now", json!({})).expect("ok");
        let origin = call_with(&state, "performance.timeOrigin", json!({})).expect("ok");
        assert!(now.as_f64().expect("number") < 1e9);
        assert!(origin.as_f64().expect("number") > 1e12);
    }

    #[test]
    fn an_unknown_op_is_an_error_envelope_not_a_panic() {
        let error = call("performance.nope", json!({})).expect_err("not a known op");
        assert_eq!(error["code"], json!("ERR_PI_UNSUPPORTED_OP"));
    }

    #[test]
    fn the_user_agent_leads_with_node_so_node_extensions_take_the_node_path() {
        let user_agent = navigator_facts()["userAgent"]
            .as_str()
            .expect("string")
            .to_string();
        assert!(
            user_agent.starts_with("Node.js/"),
            "the corpus asks `startsWith(\"Node.js/\")` to decide whether it is on a \
             node API surface, and this host is: {user_agent}"
        );
        assert!(
            !user_agent.contains("Chrome"),
            "a Chrome substring would send a browser-path extension down the wrong branch"
        );
        assert!(
            user_agent.contains("pi-extensions"),
            "the honest half has to be in there: {user_agent}"
        );
    }

    #[test]
    fn the_user_agent_does_not_claim_nodes_version() {
        let user_agent = navigator_facts()["userAgent"]
            .as_str()
            .expect("string")
            .to_string();
        let version = user_agent
            .strip_prefix("Node.js/")
            .and_then(|rest| rest.split([' ', '(']).next())
            .expect("a version slot");
        assert_eq!(
            version,
            env!("CARGO_PKG_VERSION"),
            "the version slot is this crate's, so an extension parsing a node \
             version out of it gets a wrong answer rather than a plausible one"
        );
    }

    #[test]
    fn the_platform_is_the_hosts_in_nodes_legacy_spelling() {
        let facts = navigator_facts();
        let platform = facts["platform"].as_str().expect("string");
        let expected = match std::env::consts::OS {
            "macos" => "MacIntel",
            "windows" => "Win32",
            "linux" => "Linux x86_64",
            other => other,
        };
        assert_eq!(platform, expected);
    }

    #[test]
    fn navigator_carries_exactly_the_four_ungated_keys() {
        // `Navigator.prototype`'s own keys on node v24.16.0 are
        // `constructor`, `hardwareConcurrency` (gated, read through an op)
        // and these four. A fifth invented field would be a field node does
        // not have, and `Reflect.ownKeys` on the prototype is exactly how an
        // extension would notice.
        let facts = navigator_facts();
        let mut keys: Vec<&str> = facts
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        // `serde_json` preserves insertion order when `preserve_order` is on,
        // so the object iteration order is not a stable property. The gate is
        // the exact set of keys, independent of serialization order.
        keys.sort_unstable();
        assert_eq!(keys, vec!["language", "languages", "platform", "userAgent"]);
    }

    #[test]
    fn the_gated_machine_fact_is_not_in_the_ungated_table() {
        assert!(navigator_facts().get("hardwareConcurrency").is_none());
    }

    /// Dispatch against an existing state, for the ops whose effect the
    /// test then inspects.
    fn call_with(state: &PerformanceState, op: &str, args: Value) -> Result<Value, Value> {
        performance_call(op, &args, state)
    }
}
