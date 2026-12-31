//! The Web Streams state machine — `ReadableStream`, `WritableStream` and
//! `TransformStream` (plan §5.40, the W7 row).
//!
//! # Why the state lives here and the callbacks do not
//!
//! A stream is two things. The **protocol** is a queue, a status, a lock, a
//! pair of counters and a set of rules about which transition is legal from
//! which state: `desiredSize` is `highWaterMark - queueSize`, a pull may not
//! start while one is in flight, a write to a closing stream is a refusal,
//! and a read on an errored stream rejects with *that* error. All of it is
//! arithmetic over numbers this module already holds, and every one of those
//! rules is a place a second implementation would drift.
//!
//! The **callbacks and the chunks** are the extension's own. They are
//! JavaScript values that only exist inside a live JS context, so they
//! cannot be moved here without the `JsLifetime` + `unsafe impl` route
//! [`crate::structured_clone`] already documents as blocked by
//! `#![forbid(unsafe_code)]`. The prelude keeps them and drives this
//! module through the `webStream.*` op table.
//!
//! # Why a chunk crosses as an integer
//!
//! The obvious alternative is a token codec: Rust walks the chunk, writes
//! a serialisable tree, and rebuilds the value on the way out. It is the
//! design a JSON transport suggests, and it is wrong here, because
//! **node does not clone a chunk**. Measured on v24.16.0:
//!
//! ```text
//! const o = { a: 1 }; controller.enqueue(o);
//! (await stream.getReader().read()).value === o   // true
//! ```
//!
//! Identity, cycles, symbols, `Map` / `Set` identity, class instances and
//! getters all survive a stream queue untouched. A codec answers `false`
//! to the identity case, breaks the cycle case outright, and turns a
//! symbol into a refusal — so every one of those is a divergence from
//! node that a *correct-looking* implementation introduces. Handing the
//! prelude a `u64` and having it keep the value in a table of its own
//! has none of those failure modes, costs nothing on the hot path (an
//! `enqueue` is one `node_call` carrying two integers, not a walk of the
//! whole chunk graph), and leaves this module owning exactly the part
//! that can actually be got wrong: the queue and its ordering, the
//! `queueSize` accumulation, the state machine, the pull-in-flight
//! bookkeeping, the lock, the writer's ticket lifecycle and the
//! transform's backpressure link.
//!
//! That split is the same one [`crate::web_binary`] draws for `Blob`
//! (bytes here, object identity there), and it is why `desiredSize` is a
//! number this module computed rather than one the prelude remembered to
//! pass in.
//!
//! # What the prelude does *not* do
//!
//! It does not reimplement the algorithm. Every legality question — may
//! this chunk be enqueued, is the reader locked, has the close already
//! been requested, should a pull start now — is answered here, and the
//! prelude turns the answer into a `Promise` because a `Promise` cannot be
//! built from Rust (`rquickjs` 0.14 has no `new_instance`; see
//! [`crate::structured_clone`]). Promises are the transport, not the logic.
//!
//! # `f64`, deliberately
//!
//! `desiredSize` is a double in the spec and `NaN` is a legal answer: a
//! queuing strategy whose `size()` returns a non-number makes the whole
//! quantity `NaN`, and node then reports `desiredSize === null` for a byte
//! strategy over a chunk with no `byteLength`. Modelling the counters as
//! integers would have to special-case that into a sentinel, and the
//! sentinel would be one more thing to keep in step with node.

use std::collections::{HashMap, VecDeque};

use parking_lot::Mutex;
use serde_json::{json, Value};

/// Where a stream half currently is. Mirrors the spec's three-state
/// `[[state]]`; there is no fourth state because "errored" carries the
/// error and "closed" carries nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    /// Accepting chunks.
    Open,
    /// `close()` was called and the sink has not finished yet. Only a
    /// writable half has this: a readable's `close()` does not change the
    /// state, it sets [[Readable::close_requested]] — see the note there.
    Closing,
    /// Finished cleanly.
    Closed,
    /// `error()` ran, or a sink write / close rejected. The half's `error`
    /// field holds the prelude-side value id of the reason.
    Errored,
}

impl Status {
    /// The wire spelling, so a test or a probe can assert on it directly
    /// instead of on a `Debug` rendering.
    fn name(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closing => "closing",
            Self::Closed => "closed",
            Self::Errored => "errored",
        }
    }

    /// Whether a chunk may still be accepted.
    fn accepts(self) -> bool {
        self == Self::Open
    }
}

/// One half of a stream: either the queue side or the sink side.
///
/// One enum rather than two maps because a handle is a handle: `release`
/// has to be able to drop either without the caller saying which, and a
/// mistyped `side` in the op payload would then be a silent leak rather
/// than a loud mistake.
#[derive(Debug)]
enum Half {
    /// The queue side — `ReadableStream`.
    Readable(Readable),
    /// The sink side — `WritableStream`.
    Writable(Writable),
}

/// The queue half.
#[derive(Debug)]
struct Readable {
    /// Chunks not yet read, each as the prelude's own value id plus the
    /// size the queuing strategy reported for it. The size travels with
    /// the chunk because `queueSize` has to come back off by exactly what
    /// went on, and a strategy's `size()` is not required to be a pure
    /// function of the chunk's identity.
    queue: VecDeque<(u64, f64)>,
    queue_size: f64,
    high_water_mark: f64,
    status: Status,
    /// The prelude's value id for the reason `error()` was given, so the
    /// very object the extension passed comes back out of the next
    /// `read()` — node rethrows the same `Error`, and a decoded copy
    /// would not be.
    error: Option<u64>,
    /// `controller.close()` has run.
    ///
    /// A field rather than a [`Status`] variant, and the reason is a
    /// measurement: `enqueue("a"); enqueue("b"); close()` still reads back
    /// `"a"` and `"b"` on node v24.16.0, and `desiredSize` afterwards is
    /// still `highWaterMark - queueSize`. A readable's close does not end
    /// it — it stops further chunks and lets the queue drain, after which
    /// reads report `done`. Collapsing that into "closed" would drop the
    /// queued chunks, which is the one reading everybody guesses wrong.
    close_requested: bool,
    /// Whether a read has happened. A stream that has been read is
    /// "disturbed" and can never be piped again, which is observable.
    disturbed: bool,
    locked: bool,
    /// Whether a `pull` is in flight.
    ///
    /// One flag rather than the spec's `[[pulling]]` / `[[pullAgain]]`
    /// pair, and the measurement is why: with two reads pending on a
    /// `highWaterMark` of 1 and a `pull` that resolves on demand, node
    /// calls `pull` **once** and does not re-enter it after the reads
    /// arrive (`["start", "pull"]`, measured, with 40ms to settle). So
    /// `[[pullAgain]]` has no observable effect here, and a second flag
    /// plus the recursion it would justify would be machinery for a
    /// behaviour the reference implementation does not have.
    pulling: bool,
}

impl Readable {
    fn new(high_water_mark: f64) -> Self {
        Self {
            queue: VecDeque::new(),
            queue_size: 0.0,
            high_water_mark,
            status: Status::Open,
            error: None,
            close_requested: false,
            disturbed: false,
            locked: false,
            pulling: false,
        }
    }

    /// `CalculateDesiredSize`, with the one special case the spec adds.
    ///
    /// `[[closeRequested]]` on an already-drained queue reports `0` rather
    /// than the high water mark — measured, and the reason a dialog that
    /// closed its stream does not advertise a full buffer forever after.
    /// Everywhere else it is the plain subtraction, and it is allowed to
    /// go negative: node reports `-4` for a `highWaterMark` of 1 and a
    /// strategy whose `size()` returns 5, so there is no `max(0, …)`.
    fn desired_size(&self) -> f64 {
        if self.close_requested && self.queue.is_empty() {
            return 0.0;
        }
        self.high_water_mark - self.queue_size
    }

    /// Whether a `read()` should now report `done`.
    ///
    /// The queue first, then the close request: that ordering is what
    /// makes the chunks enqueued before `close()` readable.
    fn drained(&self) -> bool {
        self.queue.is_empty() && self.close_requested
    }

    /// The status a probe should read, which is the state plus the two
    /// facts a reader would notice.
    fn reported_status(&self) -> &'static str {
        if self.status == Status::Errored {
            return "errored";
        }
        if self.close_requested {
            return if self.queue.is_empty() {
                "closed"
            } else {
                "closing"
            };
        }
        "open"
    }

    fn close(&mut self) {
        self.close_requested = true;
    }

    fn error(&mut self, reason: u64) {
        self.queue.clear();
        self.queue_size = 0.0;
        self.status = Status::Errored;
        self.error = Some(reason);
    }
}

/// The sink half.
#[derive(Debug)]
struct Writable {
    /// `queueSize` for a writable counts chunks the sink has not
    /// finished with, which is the same counter the readable's counts
    /// enqueued-but-unread chunks. Both are "how far ahead of the far
    /// end we are", which is why one `f64` field and one subtraction
    /// serve both.
    pending: f64,
    high_water_mark: f64,
    status: Status,
    error: Option<u64>,
    locked: bool,
    /// Monotonic ticket source for in-flight writes, and the set of the
    /// ones still outstanding.
    ///
    /// Both halves are needed and neither alone is enough. A counter
    /// would accept a `settle` for a ticket that was never issued, and
    /// would accept a *second* `settle` for one already done — each
    /// driving `pending` below its true value, which shows up as a
    /// `desiredSize` above the high water mark and a `ready` promise
    /// that resolves while the sink is still saturated. A set makes both
    /// mistakes no-ops, and a ticket is never reused so membership is
    /// unambiguous.
    next_ticket: u64,
    live: std::collections::HashSet<u64>,
}

impl Writable {
    fn new(high_water_mark: f64) -> Self {
        Self {
            pending: 0.0,
            high_water_mark,
            status: Status::Open,
            error: None,
            locked: false,
            next_ticket: 0,
            live: std::collections::HashSet::new(),
        }
    }
}

/// Handle table for every stream half this host has handed out.
///
/// Per host, for the same reason [`crate::web_binary::BinaryStore`] and
/// [`crate::web_socket::SocketStore`] are: a stream handle is a capability
/// over a queue another extension may be feeding, and sharing the table
/// across extensions would make one extension's `close()` land on
/// another's stream.
#[derive(Debug, Default)]
pub(crate) struct StreamStore {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    next: u64,
    halves: HashMap<u64, Half>,
}

impl StreamStore {
    /// An empty table.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Live half count. For tests and for the leak assertion in the
    /// differential gate; not on any hot path.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().halves.len()
    }

    /// Allocate a readable and return its handle.
    fn new_readable(inner: &mut Inner, high_water_mark: f64) -> u64 {
        inner.next += 1;
        let handle = inner.next;
        inner
            .halves
            .insert(handle, Half::Readable(Readable::new(high_water_mark)));
        handle
    }

    /// Allocate a writable and return its handle.
    fn new_writable(inner: &mut Inner, high_water_mark: f64) -> u64 {
        inner.next += 1;
        let handle = inner.next;
        inner
            .halves
            .insert(handle, Half::Writable(Writable::new(high_water_mark)));
        handle
    }
}

// ---------------------------------------------------------------------------
// Errors and the numbers that cannot cross JSON
// ---------------------------------------------------------------------------

/// A refusal, as the JSON of a throwable.
///
/// Same contract as [`crate::web_binary::BinaryError::to_json`]: the
/// module has no error type to hand back across the boundary, so the
/// shape is rebuilt here and the host folds it into the standard
/// envelope.
fn refusal(name: &str, message: impl Into<String>) -> Value {
    json!({ "name": name, "message": message.into() })
}

/// A handle the table does not have.
///
/// Two ways to get one: a `FinalizationRegistry` callback racing an
/// explicit `release`, and a handle smuggled in through
/// `__pi_node_call` by an extension reaching past the public surface.
/// `TypeError` on node, same as a detached blob handle.
fn unknown_handle() -> Value {
    refusal("TypeError", "The stream handle is not live in this host")
}

/// A handle that names the other kind of half.
fn wrong_side(want: &str) -> Value {
    refusal(
        "TypeError",
        format!("The stream handle does not name a {want} stream"),
    )
}

/// `NaN` and the infinities have no JSON spelling.
///
/// `serde_json` has no `NaN`, and a `json!(f64::NAN)` is silently
/// `null` — which is a *different* answer, not a lossy one: `null` is
/// what an errored stream's `desiredSize` is. So the three non-finite
/// doubles cross as their own string names and the prelude turns them
/// back with `Number`, which is the only conversion that reproduces all
/// three exactly.
fn number(value: f64) -> Value {
    if value.is_nan() {
        Value::String("NaN".to_string())
    } else if value == f64::INFINITY {
        Value::String("Infinity".to_string())
    } else if value == f64::NEG_INFINITY {
        Value::String("-Infinity".to_string())
    } else {
        json!(value)
    }
}

/// Read a double the way [`number`] wrote one.
fn read_number(args: &Value, key: &str) -> Option<f64> {
    match args.get(key) {
        Some(Value::String(text)) => match text.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            _ => text.parse().ok(),
        },
        Some(Value::Number(number)) => number.as_f64(),
        _ => None,
    }
}

/// The high-water-mark check, which is a refusal rather than a clamp.
///
/// Measured on node v24.16.0 and the WebIDL text agrees for once:
///
/// * `NaN` is a `RangeError` — `The property 'strategy.highWaterMark' is
///   invalid. Received NaN`
/// * a negative mark is the same `RangeError` with the value in the text
/// * `Infinity` is **accepted**; it is the "unbounded buffer" mark and
///   `new ReadableStream({...}, { highWaterMark: Infinity })` is the
///   documented way to ask for it
/// * a fraction is **kept**: `highWaterMark: 2.7` reports `desiredSize`
///   `2.7`, so there is no `ToInteger` anywhere on this path
///
/// `null` is not a synonym for "absent" here. WebIDL's dictionary default
/// fires on `undefined` only, and `ToNumber(null)` is `0`, so
/// `highWaterMark: null` really does ask for a zero-sized queue. The
/// prelude therefore does the coercion and sends an absent member for
/// `undefined`, which is what the `default` arm is for.
fn check_high_water_mark(raw: Option<&Value>, default: f64) -> Result<f64, Value> {
    let Some(raw) = raw.filter(|value| !value.is_null()) else {
        return Ok(default);
    };
    let value = match raw {
        Value::Number(number) => number.as_f64(),
        // The prelude sends a non-finite double as its name, because
        // `serde_json` has none of the three and `null` is already the
        // answer for an errored stream.
        Value::String(text) => match text.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            other => other.parse().ok(),
        },
        _ => None,
    };
    let Some(value) = value else {
        return Err(refusal(
            "TypeError",
            "The provided highWaterMark cannot be converted to a number.",
        ));
    };
    if value.is_nan() || value < 0.0 {
        return Err(refusal(
            "RangeError",
            format!(
                "The property 'strategy.highWaterMark' is invalid. Received {}",
                printable(value)
            ),
        ));
    }
    Ok(value)
}

/// A double as node puts it in a `RangeError` message: `-Infinity` and
/// `NaN` have names, everything else has its own shortest spelling.
fn printable(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value == f64::NEG_INFINITY {
        return "-Infinity".to_string();
    }
    if value == f64::INFINITY {
        return "Infinity".to_string();
    }
    // `{}` on an `f64` already gives the shortest round-tripping decimal,
    // which is what node's `Number::toString` gives for these magnitudes.
    format!("{value}")
}

// ---------------------------------------------------------------------------
// Handle access
// ---------------------------------------------------------------------------

/// Borrow the readable half, or say why not.
fn readable_of(inner: &mut Inner, handle: u64) -> Result<&mut Readable, Value> {
    match inner.halves.get_mut(&handle) {
        Some(Half::Readable(readable)) => Ok(readable),
        Some(Half::Writable(_)) => Err(wrong_side("readable")),
        None => Err(unknown_handle()),
    }
}

/// Borrow the writable half, or say why not.
fn writable_of(inner: &mut Inner, handle: u64) -> Result<&mut Writable, Value> {
    match inner.halves.get_mut(&handle) {
        Some(Half::Writable(writable)) => Ok(writable),
        Some(Half::Readable(_)) => Err(wrong_side("writable")),
        None => Err(unknown_handle()),
    }
}

/// `WritableStreamDefaultWriterGetDesiredSize`.
///
/// One subtraction, and **no** term for a `TransformStream`'s readable
/// half. That is a measurement, and it is the measurement that matters
/// most in this module because the intuitive answer is the wrong one: a
/// transform's writable half has a high water mark of 1 and its readable
/// half 0, so "a transform's writable is clamped by its readable" reads
/// as obviously true and reports `0` for a transform nobody has written
/// to. Node reports `1` — and `4` for `highWaterMark: 4` — because the
/// spec pauses the write *path* through `[[backpressure]]` and never
/// touches the writer's own `desiredSize`. The pause is a promise, and a
/// promise is the prelude's half of the split (see `waitForReadableRoom`).
fn writable_desired_size(inner: &Inner, handle: u64) -> Option<f64> {
    let Half::Writable(writable) = inner.halves.get(&handle)? else {
        return None;
    };
    if writable.status == Status::Errored {
        return None;
    }
    if writable.status == Status::Closed {
        return Some(0.0);
    }
    Some(writable.high_water_mark - writable.pending)
}

/// The handle an op payload named, defaulting to `0` so a missing member
/// produces the same `unknown_handle` a stale one does rather than
/// panicking on a `None` the caller forgot to handle.
fn handle_of(args: &Value) -> u64 {
    args.get("handle").and_then(Value::as_u64).unwrap_or(0)
}

/// The size a queuing strategy reported for one chunk. Absent means the
/// default `() => 1`.
fn size_of(args: &Value) -> f64 {
    read_number(args, "size").unwrap_or(1.0)
}

/// The prelude's id for the value a chunk carries.
///
/// The value itself never comes across — see the module doc for why — so
/// the payload is this integer and the prelude keeps the object. `0` is
/// the prelude's "no value", which is also what an absent member means,
/// so the two do not need distinguishing.
fn value_of(args: &Value) -> u64 {
    args.get("value").and_then(Value::as_u64).unwrap_or(0)
}

/// The refusal for a chunk offered to a readable whose `close()` has run,
/// and for a second `close()` on the same controller.
///
/// One message for both because node uses one for both, and the wording is
/// the counter-intuitive part: it names the *controller*, not the stream,
/// because `close()` and `enqueue()` are controller methods and that is
/// where the illegal transition happens.
fn readable_closed() -> Value {
    refusal("TypeError", "Invalid state: Controller is already closed")
}

/// The refusal for a write to a sink that is closing, closed or errored.
///
/// A different string from the readable's, again because node's is: the
/// sink half is reached through the stream rather than through a
/// controller, so its state is named as the stream's.
fn writable_closed() -> Value {
    refusal("TypeError", "Invalid state: WritableStream is closed")
}

/// One guard for `enqueue` and `close`, because they refuse on exactly
/// the same condition.
fn refuse_if_closed(status: Status, close_requested: bool) -> Result<(), Value> {
    if status.accepts() && !close_requested {
        return Ok(());
    }
    Err(readable_closed())
}

// ---------------------------------------------------------------------------
// The op table
// ---------------------------------------------------------------------------

/// Run one `webStream.*` op.
///
/// `Ok` carries the value, `Err` the JSON of a throwable — the contract
/// [`crate::web_binary::binary_call`] has, so both fold into one envelope
/// in the host.
pub(crate) fn stream_call(op: &str, args: &Value, store: &StreamStore) -> Result<Value, Value> {
    let mut inner = store.inner.lock();
    match op {
        // -- readable ------------------------------------------------------
        "webStream.readable.create" => {
            let mark = check_high_water_mark(args.get("highWaterMark"), 1.0)?;
            Ok(json!({ "handle": StreamStore::new_readable(&mut inner, mark) }))
        }
        "webStream.readable.enqueue" => {
            let handle = handle_of(args);
            let readable = readable_of(&mut inner, handle)?;
            refuse_if_closed(readable.status, readable.close_requested)?;
            let size = size_of(args);
            readable.queue.push_back((value_of(args), size));
            readable.queue_size += size;
            Ok(Value::Null)
        }
        "webStream.readable.close" => {
            let readable = readable_of(&mut inner, handle_of(args))?;
            refuse_if_closed(readable.status, readable.close_requested)?;
            readable.close();
            Ok(Value::Null)
        }
        // `error()` is legal in every state, including after `close()`:
        // node answers `"ok"` for `close(); error(new Error("x"))` rather
        // than refusing, so this op has no guard and the readable half
        // keeps the queue it had.
        "webStream.readable.error" => {
            let readable = readable_of(&mut inner, handle_of(args))?;
            readable.error(value_of(args));
            Ok(Value::Null)
        }
        "webStream.readable.tryRead" => {
            let readable = readable_of(&mut inner, handle_of(args))?;
            readable.disturbed = true;
            match readable.status {
                Status::Errored => Ok(json!({
                    "state": "errored",
                    "error": readable.error.unwrap_or(0),
                })),
                Status::Closed | Status::Closing => Ok(json!({ "state": "closed" })),
                Status::Open => match readable.queue.pop_front() {
                    Some((value, size)) => {
                        readable.queue_size -= size;
                        Ok(json!({ "state": "chunk", "value": value }))
                    }
                    // Drained *and* closed is `done`; drained and still
                    // open is "ask the producer", which is the whole
                    // difference between a finished stream and a slow one.
                    None if readable.drained() => Ok(json!({ "state": "closed" })),
                    None => Ok(json!({ "state": "empty" })),
                },
            }
        }
        "webStream.readable.desiredSize" => {
            let handle = handle_of(args);
            let readable = readable_of(&mut inner, handle)?;
            if readable.status == Status::Errored {
                return Ok(json!({ "value": Value::Null }));
            }
            Ok(json!({ "value": number(readable.desired_size()) }))
        }
        "webStream.readable.lock" => {
            let readable = readable_of(&mut inner, handle_of(args))?;
            if readable.locked {
                return Ok(json!({ "locked": false }));
            }
            readable.locked = true;
            Ok(json!({ "locked": true }))
        }
        "webStream.readable.release" => {
            let readable = readable_of(&mut inner, handle_of(args))?;
            readable.locked = false;
            Ok(Value::Null)
        }
        // A cancel does end the stream immediately, queue and all: node's
        // `await stream.cancel(); getReader().read()` answers
        // `{ done: true }` without ever offering the chunk that was
        // enqueued first, so unlike `close()` this one *does* discard.
        "webStream.readable.cancel" => {
            let readable = readable_of(&mut inner, handle_of(args))?;
            readable.disturbed = true;
            readable.queue.clear();
            readable.queue_size = 0.0;
            readable.close();
            Ok(Value::Null)
        }
        "webStream.readable.state" => {
            let readable = readable_of(&mut inner, handle_of(args))?;
            Ok(json!({
                "status": readable.reported_status(),
                "disturbed": readable.disturbed,
                "locked": readable.locked,
                "queued": readable.queue.len(),
                "error": readable.error.unwrap_or(0),
            }))
        }
        // The spec's `[[pulling]]` / `[[pullAgain]]` pair, as two ops
        // rather than one flag the prelude has to keep. The prelude asks
        // "may I pull now?" before every pull and reports "I'm done" after
        // each one; both answers come from here so a `pull` that resolves
        // out of order cannot start two overlapping pulls.
        "webStream.readable.pull" => {
            let readable = readable_of(&mut inner, handle_of(args))?;
            // The queue has to be empty, not merely under its mark: a
            // producer that has already handed over everything it is going
            // to hand over must not be asked for more. This is also what
            // makes a `highWaterMark` of 0 work — measured, a zero-mark
            // stream *does* pull, but only once a read has arrived to
            // consume, which is the prelude's half of the rule.
            let may_start = readable.status.accepts()
                && !readable.close_requested
                && !readable.pulling
                && readable.queue.is_empty();
            if !may_start {
                return Ok(json!({ "start": false }));
            }
            readable.pulling = true;
            Ok(json!({ "start": true }))
        }
        "webStream.readable.pullSettled" => {
            let readable = readable_of(&mut inner, handle_of(args))?;
            // Nothing is *decided* here. The prelude's next `pull` request
            // is the decision, and it asks again rather than being told —
            // which is the same answer, one round trip later, and it cannot
            // disagree with the state the request is answered from.
            readable.pulling = false;
            Ok(Value::Null)
        }

        // -- writable ------------------------------------------------------
        "webStream.writable.create" => {
            let mark = check_high_water_mark(args.get("highWaterMark"), 1.0)?;
            Ok(json!({ "handle": StreamStore::new_writable(&mut inner, mark) }))
        }
        "webStream.writable.write" => {
            let handle = handle_of(args);
            let size = size_of(args);
            let ticket = {
                let writable = writable_of(&mut inner, handle)?;
                // One message for all three closed-ish states, because
                // node uses one: a closing sink, a closed sink and an
                // errored sink all answer `Invalid state: WritableStream
                // is closed`. A "closing" variant would be a divergence in
                // the refusal text.
                if !writable.status.accepts() {
                    return Err(writable_closed());
                }
                writable.pending += size;
                let ticket = writable.next_ticket;
                writable.next_ticket += 1;
                writable.live.insert(ticket);
                ticket
            };
            let desired = writable_desired_size(&inner, handle).map(number);
            Ok(json!({ "ticket": ticket, "desiredSize": desired }))
        }
        "webStream.writable.settle" => {
            let handle = handle_of(args);
            let ticket = args.get("ticket").and_then(Value::as_u64).unwrap_or(0);
            let size = size_of(args);
            let settled = {
                let writable = writable_of(&mut inner, handle)?;
                // Unknown ticket: a `settle` the prelude invented, or one
                // it already sent. Either way there is nothing to take
                // off the counter, and saying so is what lets the caller
                // keep its own bookkeeping in step.
                if !writable.live.remove(&ticket) {
                    false
                } else {
                    writable.pending = (writable.pending - size).max(0.0);
                    true
                }
            };
            let desired = writable_desired_size(&inner, handle).map(number);
            Ok(json!({ "settled": settled, "desiredSize": desired }))
        }
        "webStream.writable.close" => {
            let writable = writable_of(&mut inner, handle_of(args))?;
            match writable.status {
                Status::Open => writable.status = Status::Closing,
                _ => return Err(writable_closed()),
            }
            Ok(Value::Null)
        }
        "webStream.writable.closeSettled" => {
            let writable = writable_of(&mut inner, handle_of(args))?;
            if writable.status == Status::Closing {
                writable.status = Status::Closed;
            }
            Ok(Value::Null)
        }
        "webStream.writable.abort" => {
            let writable = writable_of(&mut inner, handle_of(args))?;
            writable.status = Status::Errored;
            writable.error = Some(value_of(args));
            writable.pending = 0.0;
            Ok(Value::Null)
        }
        "webStream.writable.desiredSize" => {
            let handle = handle_of(args);
            // `writable_of` first so a bad handle is refused the same way
            // on every op rather than reading as a null `desiredSize`.
            writable_of(&mut inner, handle)?;
            Ok(json!({ "value": writable_desired_size(&inner, handle).map(number) }))
        }
        "webStream.writable.lock" => {
            let writable = writable_of(&mut inner, handle_of(args))?;
            if writable.locked {
                return Ok(json!({ "locked": false }));
            }
            writable.locked = true;
            Ok(json!({ "locked": true }))
        }
        "webStream.writable.release" => {
            let writable = writable_of(&mut inner, handle_of(args))?;
            writable.locked = false;
            Ok(Value::Null)
        }
        "webStream.writable.state" => {
            let writable = writable_of(&mut inner, handle_of(args))?;
            Ok(json!({
                "status": writable.status.name(),
                "locked": writable.locked,
                "error": writable.error.unwrap_or(0),
            }))
        }

        // -- transform -----------------------------------------------------
        // The pair is created in one op so it cannot be half-made: the
        // two handles are validated together, so a bad
        // `readableStrategy.highWaterMark` is refused before a
        // `writableStrategy` handle exists to leak, and a caller cannot
        // end up with a readable that no writable ever fed.
        "webStream.transform.create" => {
            let readable_mark = check_high_water_mark(args.get("readableHighWaterMark"), 0.0)?;
            let writable_mark = check_high_water_mark(args.get("writableHighWaterMark"), 1.0)?;
            let readable = StreamStore::new_readable(&mut inner, readable_mark);
            let writable = StreamStore::new_writable(&mut inner, writable_mark);
            Ok(json!({ "readable": readable, "writable": writable }))
        }

        // -- both ----------------------------------------------------------
        "webStream.release" => {
            inner.halves.remove(&handle_of(args));
            Ok(Value::Null)
        }
        other => Err(refusal(
            "TypeError",
            format!("unknown webStream op {other}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(store: &StreamStore, op: &str, args: Value) -> Value {
        stream_call(op, &args, store).unwrap_or_else(|error| panic!("{op} refused: {error}"))
    }

    fn refused(store: &StreamStore, op: &str, args: Value) -> Value {
        stream_call(op, &args, store).expect_err("expected a refusal")
    }

    fn create_readable(store: &StreamStore, mark: Value) -> u64 {
        call(
            store,
            "webStream.readable.create",
            json!({ "highWaterMark": mark }),
        )["handle"]
            .as_u64()
            .expect("a handle")
    }

    /// The rule a first reading gets wrong, pinned where it lives: closing
    /// a readable does not throw the queue away, it stops further chunks
    /// and lets what is already queued be read.
    #[test]
    fn close_lets_the_queue_drain_rather_than_discarding_it() {
        let store = StreamStore::new();
        let handle = create_readable(&store, json!(4.0));
        call(
            &store,
            "webStream.readable.enqueue",
            json!({ "handle": handle, "value": 1, "size": 1.0 }),
        );
        call(
            &store,
            "webStream.readable.enqueue",
            json!({ "handle": handle, "value": 2, "size": 1.0 }),
        );
        call(
            &store,
            "webStream.readable.close",
            json!({ "handle": handle }),
        );

        // Still two, and `desiredSize` is still the plain subtraction.
        let state = call(
            &store,
            "webStream.readable.state",
            json!({ "handle": handle }),
        );
        assert_eq!(state["queued"], json!(2));
        assert_eq!(state["status"], json!("closing"));
        let size = call(
            &store,
            "webStream.readable.desiredSize",
            json!({ "handle": handle }),
        );
        assert_eq!(size["value"], json!(2.0));

        // First read still gets a chunk, not `done`.
        let first = call(
            &store,
            "webStream.readable.tryRead",
            json!({ "handle": handle }),
        );
        assert_eq!(first["state"], json!("chunk"));
        assert_eq!(first["value"], json!(1));

        // Second drains the queue, third reports the end.
        let second = call(
            &store,
            "webStream.readable.tryRead",
            json!({ "handle": handle }),
        );
        assert_eq!(second["state"], json!("chunk"));
        let third = call(
            &store,
            "webStream.readable.tryRead",
            json!({ "handle": handle }),
        );
        assert_eq!(third["state"], json!("closed"));
    }

    /// `desiredSize` is `0` — not the high water mark — once a close has
    /// been requested and the queue has drained. Measured, and the reason a
    /// stream that finished does not advertise a full buffer forever.
    #[test]
    fn a_drained_closed_readable_reports_zero_desired_size() {
        let store = StreamStore::new();
        let handle = create_readable(&store, json!(1.0));
        call(
            &store,
            "webStream.readable.close",
            json!({ "handle": handle }),
        );
        let size = call(
            &store,
            "webStream.readable.desiredSize",
            json!({ "handle": handle }),
        );
        assert_eq!(size["value"], json!(0.0));
        assert_eq!(
            call(
                &store,
                "webStream.readable.state",
                json!({ "handle": handle })
            )["status"],
            json!("closed")
        );
    }

    /// `desiredSize` is allowed to be negative, and an errored stream's is
    /// `null`. Both measured: node reports `-4` for a mark of 1 and a
    /// `size()` of 5, and `null` rather than a number once `error()` ran.
    #[test]
    fn desired_size_may_be_negative_and_is_null_once_errored() {
        let store = StreamStore::new();
        let handle = create_readable(&store, json!(1.0));
        call(
            &store,
            "webStream.readable.enqueue",
            json!({ "handle": handle, "value": 1, "size": 5.0 }),
        );
        assert_eq!(
            call(
                &store,
                "webStream.readable.desiredSize",
                json!({ "handle": handle })
            )["value"],
            json!(-4.0)
        );
        call(
            &store,
            "webStream.readable.error",
            json!({ "handle": handle, "value": 7 }),
        );
        assert_eq!(
            call(
                &store,
                "webStream.readable.desiredSize",
                json!({ "handle": handle })
            )["value"],
            Value::Null
        );
    }

    /// A transform's writable half reports its *own* mark. The readable
    /// half it is paired with has a mark of 0, and clamping the writable by
    /// it would report 0 for a transform nobody has written to — which node
    /// reports as 1.
    #[test]
    fn a_transform_writable_reports_its_own_high_water_mark() {
        let store = StreamStore::new();
        let pair = call(
            &store,
            "webStream.transform.create",
            json!({ "readableHighWaterMark": 0.0, "writableHighWaterMark": 1.0 }),
        );
        let writable = pair["writable"].as_u64().expect("a writable handle");
        let readable = pair["readable"].as_u64().expect("a readable handle");
        assert_eq!(
            call(
                &store,
                "webStream.writable.desiredSize",
                json!({ "handle": writable })
            )["value"],
            json!(1.0)
        );
        // And the readable half's own mark is still 0, so a transform that
        // has enqueued one chunk is at its mark — which is what the
        // prelude's backpressure test reads.
        call(
            &store,
            "webStream.readable.enqueue",
            json!({ "handle": readable, "value": 1, "size": 1.0 }),
        );
        assert_eq!(
            call(
                &store,
                "webStream.readable.state",
                json!({ "handle": readable })
            )["queued"],
            json!(1)
        );
    }

    /// A `pull` may not start while one is in flight, and may not start
    /// with a non-empty queue. The second half is what makes a producer
    /// that has already handed over everything stop being asked for more.
    #[test]
    fn a_pull_needs_an_empty_queue_and_no_pull_in_flight() {
        let store = StreamStore::new();
        let handle = create_readable(&store, json!(4.0));
        assert_eq!(
            call(
                &store,
                "webStream.readable.pull",
                json!({ "handle": handle })
            )["start"],
            json!(true)
        );
        // Still in flight: a second request is refused rather than started.
        assert_eq!(
            call(
                &store,
                "webStream.readable.pull",
                json!({ "handle": handle })
            )["start"],
            json!(false)
        );
        call(
            &store,
            "webStream.readable.pullSettled",
            json!({ "handle": handle }),
        );
        call(
            &store,
            "webStream.readable.enqueue",
            json!({ "handle": handle, "value": 1, "size": 1.0 }),
        );
        assert_eq!(
            call(
                &store,
                "webStream.readable.pull",
                json!({ "handle": handle })
            )["start"],
            json!(false),
            "a non-empty queue must not ask the producer for more"
        );
    }

    /// A ticket is spent once. A `settle` for a ticket that was never
    /// issued, or one already spent, changes nothing — which is what keeps
    /// `pending` from drifting when a promise settles twice.
    #[test]
    fn a_write_ticket_settles_exactly_once() {
        let store = StreamStore::new();
        let handle = call(
            &store,
            "webStream.writable.create",
            json!({ "highWaterMark": 1.0 }),
        )["handle"]
            .as_u64()
            .expect("a handle");
        let ticket = call(
            &store,
            "webStream.writable.write",
            json!({ "handle": handle, "size": 1.0 }),
        )["ticket"]
            .as_u64()
            .expect("a ticket");
        assert_eq!(
            call(
                &store,
                "webStream.writable.desiredSize",
                json!({ "handle": handle })
            )["value"],
            json!(0.0)
        );

        let first = call(
            &store,
            "webStream.writable.settle",
            json!({ "handle": handle, "ticket": ticket, "size": 1.0 }),
        );
        assert_eq!(first["settled"], json!(true));
        assert_eq!(
            call(
                &store,
                "webStream.writable.desiredSize",
                json!({ "handle": handle })
            )["value"],
            json!(1.0)
        );

        let again = call(
            &store,
            "webStream.writable.settle",
            json!({ "handle": handle, "ticket": ticket, "size": 1.0 }),
        );
        assert_eq!(again["settled"], json!(false));
        assert_eq!(
            call(
                &store,
                "webStream.writable.desiredSize",
                json!({ "handle": handle })
            )["value"],
            json!(1.0),
            "a double settle must not push desiredSize above the mark"
        );

        let invented = call(
            &store,
            "webStream.writable.settle",
            json!({ "handle": handle, "ticket": 4242, "size": 1.0 }),
        );
        assert_eq!(invented["settled"], json!(false));
    }

    /// The two refusal vocabularies, kept apart because node keeps them
    /// apart: a controller says "Controller is already closed" and a sink
    /// says "WritableStream is closed".
    #[test]
    fn the_two_refusal_messages_are_not_one_message() {
        let store = StreamStore::new();
        let readable = create_readable(&store, json!(1.0));
        call(
            &store,
            "webStream.readable.close",
            json!({ "handle": readable }),
        );
        assert_eq!(
            refused(
                &store,
                "webStream.readable.enqueue",
                json!({ "handle": readable, "value": 1 })
            )["message"],
            json!("Invalid state: Controller is already closed")
        );
        assert_eq!(
            refused(
                &store,
                "webStream.readable.close",
                json!({ "handle": readable })
            )["message"],
            json!("Invalid state: Controller is already closed")
        );

        let writable = call(
            &store,
            "webStream.writable.create",
            json!({ "highWaterMark": 1.0 }),
        )["handle"]
            .as_u64()
            .expect("a handle");
        call(
            &store,
            "webStream.writable.close",
            json!({ "handle": writable }),
        );
        call(
            &store,
            "webStream.writable.closeSettled",
            json!({ "handle": writable }),
        );
        assert_eq!(
            refused(
                &store,
                "webStream.writable.write",
                json!({ "handle": writable })
            )["message"],
            json!("Invalid state: WritableStream is closed")
        );
    }

    /// `error()` is legal after `close()`, which node answers `"ok"` for.
    /// A guard modelled on the enqueue path would have refused it.
    #[test]
    fn error_is_legal_after_close() {
        let store = StreamStore::new();
        let handle = create_readable(&store, json!(1.0));
        call(
            &store,
            "webStream.readable.close",
            json!({ "handle": handle }),
        );
        call(
            &store,
            "webStream.readable.error",
            json!({ "handle": handle, "value": 9 }),
        );
        let state = call(
            &store,
            "webStream.readable.state",
            json!({ "handle": handle }),
        );
        assert_eq!(state["status"], json!("errored"));
        assert_eq!(state["error"], json!(9));
    }

    /// A cancel *does* end the stream immediately, queue and all — the one
    /// place the queue is thrown away rather than drained.
    #[test]
    fn cancel_discards_the_queue_where_close_drains_it() {
        let store = StreamStore::new();
        let handle = create_readable(&store, json!(4.0));
        call(
            &store,
            "webStream.readable.enqueue",
            json!({ "handle": handle, "value": 1, "size": 1.0 }),
        );
        call(
            &store,
            "webStream.readable.cancel",
            json!({ "handle": handle }),
        );
        assert_eq!(
            call(
                &store,
                "webStream.readable.tryRead",
                json!({ "handle": handle })
            )["state"],
            json!("closed")
        );
    }

    /// A handle is refused by liveness and by side, and the two are told
    /// apart because they send an extension looking for different bugs.
    #[test]
    fn a_handle_is_refused_by_liveness_and_by_side() {
        let store = StreamStore::new();
        assert_eq!(
            refused(
                &store,
                "webStream.readable.tryRead",
                json!({ "handle": 9999 })
            )["message"],
            json!("The stream handle is not live in this host")
        );
        let writable = call(
            &store,
            "webStream.writable.create",
            json!({ "highWaterMark": 1.0 }),
        )["handle"]
            .as_u64()
            .expect("a handle");
        assert_eq!(
            refused(
                &store,
                "webStream.readable.tryRead",
                json!({ "handle": writable })
            )["message"],
            json!("The stream handle does not name a readable stream")
        );
    }

    /// The mark is validated, not clamped: `NaN` and a negative are
    /// `RangeError`s, `Infinity` is legal, and a fraction survives because
    /// there is no `ToInteger` on this path.
    #[test]
    fn the_high_water_mark_is_a_checked_double() {
        let store = StreamStore::new();
        assert_eq!(create_readable(&store, json!(2.7)), 1, "a fraction is kept");
        let infinite = create_readable(&store, json!("Infinity"));
        let size = call(
            &store,
            "webStream.readable.desiredSize",
            json!({ "handle": infinite }),
        );
        assert_eq!(size["value"], json!("Infinity"));
        for bad in [json!("NaN"), json!(-1.0), json!("-Infinity")] {
            let error = refused(
                &store,
                "webStream.readable.create",
                json!({ "highWaterMark": bad.clone() }),
            );
            assert_eq!(
                error["name"],
                json!("RangeError"),
                "{bad} should be a RangeError"
            );
        }
    }

    /// The store does not grow without bound: a released handle leaves
    /// nothing behind, and a released handle is then refused.
    #[test]
    fn a_released_handle_leaves_nothing_behind() {
        let store = StreamStore::new();
        let handle = create_readable(&store, json!(1.0));
        assert_eq!(store.len(), 1);
        call(&store, "webStream.release", json!({ "handle": handle }));
        assert_eq!(store.len(), 0);
        assert!(stream_call(
            "webStream.readable.tryRead",
            &json!({ "handle": handle }),
            &store
        )
        .is_err());
    }

    /// `StreamStore` is `Sync` because `Inner` lives in the host, which
    /// `JsExtensionHost` is required to be `Send`. Without this the field
    /// would not compile on the host's own bounds, so the assertion is a
    /// compile-time statement about the split rather than a runtime check.
    #[test]
    fn the_store_is_shareable() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<StreamStore>();
    }
}
