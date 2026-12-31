//! Bounded output streams and adaptive progress commits. The TypeScript package gets these from
//! `@earendil-works/chord/output`; `pi-chord` does not have them, so they live here (a candidate to move into
//! `pi-chord`).

use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant};

use crate::error::{Error, Result};

/// Retention limits of one output stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputLimits {
    /// Most bytes retained.
    pub max_bytes: usize,
    /// Most lines retained.
    pub max_lines: usize,
    /// Keep the head or the tail.
    pub retain: Retain,
}

/// Which end of a stream is retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retain {
    /// The first lines.
    Head,
    /// The last lines.
    Tail,
}

/// Retained output and what the limits dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundedOutput {
    /// Retained, sanitized text.
    pub text: String,
    /// Bytes dropped.
    pub dropped_bytes: usize,
    /// Lines dropped.
    pub dropped_lines: usize,
}

/// Output a producer omitted before a chunk, measured on the decoded text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputSkip {
    /// UTF-8 byte length of the omitted text.
    pub bytes: usize,
    /// Newlines in the omitted text.
    pub newlines: usize,
    /// Whether the omitted text ends with a newline.
    pub ends_with_newline: bool,
}

/// A chunk pushed to an [`OutputBuffer`].
pub enum Chunk<'a> {
    /// Already decoded text.
    Text(&'a str),
    /// Raw bytes, decoded as a stream.
    Bytes(&'a [u8]),
}

/// Remove control characters that break display and transcripts; tabs and newlines stay.
pub fn sanitize_output(text: &str) -> String {
    text.chars()
        .filter(|c| {
            let code = *c as u32;
            !((0x00..=0x08).contains(&code)
                || (0x0b..=0x1f).contains(&code)
                || (0xfff9..=0xfffb).contains(&code))
        })
        .collect()
}

fn line_count(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    bytes.iter().filter(|b| **b == b'\n').count() + usize::from(bytes[bytes.len() - 1] != b'\n')
}

fn character_end(bytes: &[u8], index: usize) -> usize {
    let mut end = index.min(bytes.len());
    while end > 0 && end < bytes.len() && (bytes[end] & 0xc0) == 0x80 {
        end -= 1;
    }
    end
}

fn character_start(bytes: &[u8], index: usize) -> usize {
    let mut start = index;
    while start < bytes.len() && (bytes[start] & 0xc0) == 0x80 {
        start += 1;
    }
    start
}

fn head_range(bytes: &[u8], limits: OutputLimits) -> (usize, usize) {
    if limits.max_lines == 0 || limits.max_bytes == 0 {
        return (0, 0);
    }
    let mut end = bytes.len();
    let mut lines = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            lines += 1;
            if lines == limits.max_lines {
                end = index + 1;
                break;
            }
        }
    }
    if end > limits.max_bytes {
        let newline = bytes[..limits.max_bytes].iter().rposition(|b| *b == b'\n');
        end = match newline {
            Some(index) => index + 1,
            None => character_end(bytes, limits.max_bytes),
        };
    }
    (0, end)
}

fn tail_range(bytes: &[u8], limits: OutputLimits) -> (usize, usize) {
    let len = bytes.len();
    if limits.max_lines == 0 || limits.max_bytes == 0 {
        return (len, len);
    }
    let mut start = 0;
    let mut lines = 1;
    // A trailing newline ends the last line rather than starting another.
    let search_end = if len > 0 && bytes[len - 1] == b'\n' {
        len - 1
    } else {
        len
    };
    let mut cursor = bytes[..search_end].iter().rposition(|b| *b == b'\n');
    while let Some(index) = cursor {
        if lines == limits.max_lines {
            start = index + 1;
            break;
        }
        lines += 1;
        cursor = bytes[..index].iter().rposition(|b| *b == b'\n');
    }
    if len - start > limits.max_bytes {
        let from = len - limits.max_bytes;
        let newline = bytes[from.saturating_sub(1)..]
            .iter()
            .position(|b| *b == b'\n')
            .map(|p| p + from.saturating_sub(1));
        start = match newline {
            Some(index) if index + 1 < len => index + 1,
            _ => character_start(bytes, from),
        };
    }
    (start, len)
}

/// Result of [`bound_output`]: an exact slice of the input within the limits, and what it left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputSlice {
    /// The kept text.
    pub text: String,
    /// Its byte length.
    pub bytes: usize,
    /// Bytes left out.
    pub dropped_bytes: usize,
    /// Lines left out.
    pub dropped_lines: usize,
}

/// Bound `text` to whole lines within the limits: the first lines for `head`, the last lines for `tail`. A single line
/// longer than `max_bytes` is cut at the byte limit on a character boundary.
pub fn bound_output(text: &str, limits: OutputLimits) -> OutputSlice {
    let bytes = text.as_bytes();
    let (from, to) = match limits.retain {
        Retain::Head => head_range(bytes, limits),
        Retain::Tail => tail_range(bytes, limits),
    };
    let kept = &bytes[from..to];
    OutputSlice {
        text: if kept.len() == bytes.len() {
            text.to_owned()
        } else {
            String::from_utf8_lossy(kept).into_owned()
        },
        bytes: kept.len(),
        dropped_bytes: bytes.len() - kept.len(),
        dropped_lines: line_count(bytes) - line_count(kept),
    }
}

fn count_newlines(text: &str) -> usize {
    text.bytes().filter(|b| *b == b'\n').count()
}

fn lines_of(newlines: usize, terminated: bool) -> usize {
    newlines + usize::from(!terminated)
}

/// Decode a byte chunk of a stream: an incomplete character at the end waits for the next chunk.
fn decode_stream(pending: &mut Vec<u8>, chunk: &[u8], flush: bool) -> String {
    pending.extend_from_slice(chunk);
    let mut out = String::new();
    let mut offset = 0;
    loop {
        match std::str::from_utf8(&pending[offset..]) {
            Ok(valid) => {
                out.push_str(valid);
                offset = pending.len();
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                out.push_str(std::str::from_utf8(&pending[offset..offset + valid]).unwrap_or(""));
                offset += valid;
                match error.error_len() {
                    Some(len) => {
                        out.push('\u{fffd}');
                        offset += len;
                    }
                    None => {
                        if flush {
                            out.push('\u{fffd}');
                            offset = pending.len();
                        }
                        break;
                    }
                }
            }
        }
    }
    pending.drain(..offset);
    out
}

/// Bounded running output of one stream, such as a tool call's. Counts of the whole stream are kept so the dropped
/// totals stay exact.
pub struct OutputBuffer {
    limits: OutputLimits,
    pending: Vec<u8>,
    started: bool,
    stored: String,
    stored_newlines: usize,
    full: bool,
    total_bytes: usize,
    total_newlines: usize,
    ends_with_newline: bool,
}

impl OutputBuffer {
    /// An empty buffer.
    pub fn new(limits: OutputLimits) -> Self {
        OutputBuffer {
            limits,
            pending: Vec::new(),
            started: false,
            stored: String::new(),
            stored_newlines: 0,
            full: false,
            total_bytes: 0,
            total_newlines: 0,
            ends_with_newline: true,
        }
    }

    /// Bytes currently held.
    pub fn stored_bytes(&self) -> usize {
        self.stored.len()
    }

    /// Accept a chunk; returns whether anything was accepted. `skipped` is output omitted right before the chunk and
    /// needs tail retention.
    pub fn push(&mut self, chunk: Chunk<'_>, skipped: Option<OutputSkip>) -> Result<bool> {
        let is_text = matches!(chunk, Chunk::Text(_));
        let pending = if is_text || skipped.is_some() {
            decode_stream(&mut self.pending, &[], true)
        } else {
            String::new()
        };
        let mut text = match chunk {
            Chunk::Text(text) => text.to_owned(),
            Chunk::Bytes(bytes) => decode_stream(&mut self.pending, bytes, false),
        };
        let first = !self.started && pending.is_empty() && skipped.is_none();
        if !pending.is_empty() || !text.is_empty() || skipped.is_some() {
            self.started = true;
        }
        if first && !is_text && text.starts_with('\u{feff}') {
            text.remove(0);
        }
        let Some(skipped) = skipped else {
            return Ok(self.accept(&format!("{pending}{text}")));
        };
        if self.limits.retain != Retain::Tail {
            return Err(Error::msg("Skipped output requires tail retention"));
        }
        self.accept(&pending);
        if skipped.bytes != 0 {
            self.total_bytes += skipped.bytes;
            self.total_newlines += skipped.newlines;
            self.ends_with_newline = skipped.ends_with_newline;
            self.stored.clear();
            self.stored_newlines = 0;
        }
        self.accept(&text);
        Ok(true)
    }

    /// Flush an incomplete trailing character as a replacement character; call when the stream ends.
    pub fn end(&mut self) {
        let rest = decode_stream(&mut self.pending, &[], true);
        self.accept(&rest);
    }

    fn accept(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        let newlines = count_newlines(text);
        self.total_bytes += text.len();
        self.total_newlines += newlines;
        self.ends_with_newline = text.ends_with('\n');
        if self.full {
            return true;
        }
        self.stored.push_str(text);
        self.stored_newlines += newlines;
        if self.limits.retain == Retain::Head {
            self.full = self.stored.len() > self.limits.max_bytes
                || self.stored_newlines >= self.limits.max_lines;
        }
        true
    }

    /// Retained, sanitized output and what the limits dropped from the whole stream.
    pub fn snapshot(&mut self) -> BoundedOutput {
        let stored = std::mem::take(&mut self.stored);
        let kept = bound_output(&stored, self.limits);
        let stored_lines = lines_of(
            self.stored_newlines,
            stored.is_empty() || stored.ends_with('\n'),
        );
        let kept_lines = stored_lines.saturating_sub(kept.dropped_lines);
        if self.limits.retain == Retain::Tail {
            // Keep the shortest suffix longer than the window by a byte or a line, so a later window can be found.
            let margin = tail_margin(&stored, self.limits);
            self.stored_newlines = count_newlines(&margin);
            self.stored = margin;
        } else {
            self.stored = stored;
        }
        BoundedOutput {
            text: sanitize_output(&kept.text),
            dropped_bytes: self.total_bytes - kept.bytes,
            dropped_lines: lines_of(self.total_newlines, self.ends_with_newline)
                .saturating_sub(kept_lines),
        }
    }
}

fn tail_margin(text: &str, limits: OutputLimits) -> String {
    let bytes = text.as_bytes();
    let byte_start = if bytes.len() > limits.max_bytes {
        character_end(bytes, bytes.len() - limits.max_bytes - 1)
    } else {
        0
    };
    let mut line_start = 0;
    let mut newlines = 0;
    let mut cursor = bytes.iter().rposition(|b| *b == b'\n');
    while let Some(index) = cursor {
        newlines += 1;
        if newlines > limits.max_lines {
            line_start = index;
            break;
        }
        if index == 0 {
            break;
        }
        cursor = bytes[..index].iter().rposition(|b| *b == b'\n');
    }
    let start = byte_start.max(line_start);
    if start == 0 {
        text.to_owned()
    } else {
        String::from_utf8_lossy(&bytes[start..]).into_owned()
    }
}

/// Each progress commit also buys a pause proportional to what it wrote.
pub const PROGRESS_BYTES_PER_SECOND: u64 = 100 * 1024;

type WriteFn = dyn Fn() -> BoxFuture<'static, Result<u64>> + Send + Sync;
type ErrorFn = dyn Fn(&Error) + Send + Sync;

/// A waiter of a progress commit.
pub type ProgressWaiter = oneshot::Sender<Result<()>>;

struct ProgressState {
    waiters: Vec<ProgressWaiter>,
    timer: Option<JoinHandle<()>>,
    in_flight: Option<JoinHandle<()>>,
    next_at: Option<Instant>,
    dirty: bool,
    stopped: bool,
}

struct ProgressInner {
    write: Box<WriteFn>,
    on_error: Box<ErrorFn>,
    min_interval: Duration,
    state: Mutex<ProgressState>,
}

/// Adaptive progress commits: the first change after an idle period commits at once; each commit then delays the next
/// by at least `min_interval_ms` and by its written size at 100 KiB/s. At most one commit is in flight; changes made
/// meanwhile coalesce into the next one.
#[derive(Clone)]
pub struct Progress {
    inner: Arc<ProgressInner>,
}

impl Progress {
    /// A pacer over `write`, which returns the bytes it wrote.
    pub fn new(
        write: impl Fn() -> BoxFuture<'static, Result<u64>> + Send + Sync + 'static,
        on_error: impl Fn(&Error) + Send + Sync + 'static,
        min_interval_ms: u64,
    ) -> Self {
        Progress {
            inner: Arc::new(ProgressInner {
                write: Box::new(write),
                on_error: Box::new(on_error),
                min_interval: Duration::from_millis(min_interval_ms),
                state: Mutex::new(ProgressState {
                    waiters: Vec::new(),
                    timer: None,
                    in_flight: None,
                    next_at: None,
                    dirty: false,
                    stopped: false,
                }),
            }),
        }
    }

    /// Schedule a commit.
    pub fn mark(&self) {
        self.inner.state.lock().dirty = true;
        schedule(&self.inner);
    }

    /// Schedule a commit; the receiver settles with the commit that includes this change.
    pub fn mark_and_wait(&self) -> oneshot::Receiver<Result<()>> {
        let (sender, receiver) = oneshot::channel();
        self.inner.state.lock().waiters.push(sender);
        self.mark();
        receiver
    }

    /// Stop committing and wait for the commit in flight; returns the waiters the final commit must settle.
    pub async fn stop(&self) -> Vec<ProgressWaiter> {
        let in_flight = {
            let mut state = self.inner.state.lock();
            state.stopped = true;
            if let Some(timer) = state.timer.take() {
                timer.abort();
            }
            state.in_flight.take()
        };
        if let Some(handle) = in_flight {
            let _ = handle.await;
        }
        std::mem::take(&mut self.inner.state.lock().waiters)
    }
}

fn schedule(inner: &Arc<ProgressInner>) {
    let wait = {
        let state = inner.state.lock();
        if state.stopped
            || state.timer.is_some()
            || state
                .in_flight
                .as_ref()
                .is_some_and(|handle| !handle.is_finished())
        {
            return;
        }
        state
            .next_at
            .map(|at| at.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::ZERO)
    };
    if wait.is_zero() {
        flush(inner);
        return;
    }
    let task_inner = inner.clone();
    let handle = tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        task_inner.state.lock().timer = None;
        flush(&task_inner);
    });
    let mut state = inner.state.lock();
    if state.stopped {
        handle.abort();
    } else {
        state.timer = Some(handle);
    }
}

fn flush(inner: &Arc<ProgressInner>) {
    let waiters = {
        let mut state = inner.state.lock();
        if state.stopped || !state.dirty {
            return;
        }
        state.dirty = false;
        std::mem::take(&mut state.waiters)
    };
    let started = Instant::now();
    let future = (inner.write)();
    let task_inner = inner.clone();
    let handle = tokio::spawn(async move {
        let result = future.await;
        match result {
            Ok(bytes) => {
                let pause = Duration::from_millis(bytes * 1000 / PROGRESS_BYTES_PER_SECOND);
                task_inner.state.lock().next_at =
                    Some(started + task_inner.min_interval.max(pause));
                for waiter in waiters {
                    let _ = waiter.send(Ok(()));
                }
            }
            Err(error) => {
                task_inner.state.lock().next_at = Some(started + task_inner.min_interval);
                for waiter in waiters {
                    let _ = waiter.send(Err(error.clone()));
                }
                (task_inner.on_error)(&error);
            }
        }
        let dirty = {
            let mut state = task_inner.state.lock();
            state.in_flight = None;
            state.dirty
        };
        if dirty {
            schedule(&task_inner);
        }
    });
    let mut state = inner.state.lock();
    if !handle.is_finished() && state.in_flight.is_none() {
        state.in_flight = Some(handle);
    }
}
