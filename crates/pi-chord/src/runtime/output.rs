//! Bounded output streams and adaptive progress commits — port of
//! `packages/chord/src/output.ts`.
//!
//! [`OutputBuffer`] keeps a head or tail window of a stream at a cost
//! proportional to each chunk. [`Progress`] paces commits of a changing value
//! by their size.
//!
//! Deviations from upstream, all forced by the language:
//!
//! * Rust strings are valid UTF-8, so JavaScript's lone-surrogate cases
//!   (counted as U+FFFD, three bytes) cannot occur; [`utf8_byte_length`] is
//!   `str::len`.
//! * Upstream's `Progress` owns a timer and promises. Here it is a state
//!   machine driven by the caller's clock (`now_ms`), so the crate stays
//!   runtime-agnostic: the host sleeps until [`Progress::due_in`] and then
//!   calls [`Progress::start_commit`].

use std::collections::VecDeque;

/// Which end of the stream is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retain {
    /// The first lines.
    Head,
    /// The last lines.
    Tail,
}

/// Retention limits of one output stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputLimits {
    /// Byte budget.
    pub max_bytes: usize,
    /// Line budget.
    pub max_lines: usize,
    /// Head or tail window.
    pub retain: Retain,
}

/// Retained output and what the limits dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundedOutput {
    /// Retained, sanitized text.
    pub text: String,
    /// Bytes of the whole stream that are not in `text`.
    pub dropped_bytes: usize,
    /// Lines of the whole stream that are not in `text`.
    pub dropped_lines: usize,
}

/// An exact slice of the input within the limits, and what it left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputSlice {
    /// The slice.
    pub text: String,
    /// Its UTF-8 length.
    pub bytes: usize,
    /// Bytes left out.
    pub dropped_bytes: usize,
    /// Lines left out.
    pub dropped_lines: usize,
}

/// Output a producer omitted before a chunk, measured on the decoded text:
/// every U+FFFD counts as three bytes, and no sanitizing is applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputSkip {
    /// UTF-8 byte length of the omitted text.
    pub bytes: usize,
    /// Newlines (U+000A) in the omitted text.
    pub newlines: usize,
    /// Whether the omitted text ends with a newline.
    pub ends_with_newline: bool,
}

const NEWLINE: u8 = 0x0a;

/// Remove control characters that break display and transcripts; tabs and
/// newlines stay.
pub fn sanitize_output(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{0}'..='\u{8}' | '\u{b}'..='\u{1f}' | '\u{fff9}'..='\u{fffb}'))
        .collect()
}

fn decode(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn index_of(bytes: &[u8], from: usize) -> Option<usize> {
    bytes
        .get(from..)?
        .iter()
        .position(|b| *b == NEWLINE)
        .map(|i| i + from)
}

/// Last newline at or before `from`.
fn last_index_of(bytes: &[u8], from: usize) -> Option<usize> {
    let end = from.min(bytes.len().checked_sub(1)?);
    bytes[..=end].iter().rposition(|b| *b == NEWLINE)
}

/// Bound `text` to whole lines within the limits: the first lines for head,
/// the last lines for tail. The result is an exact slice, trailing newline
/// included. A single line longer than `max_bytes` is cut at the byte limit on
/// a character boundary.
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
            decode(kept)
        },
        bytes: kept.len(),
        dropped_bytes: bytes.len() - kept.len(),
        dropped_lines: line_count(bytes) - line_count(kept),
    }
}

fn head_range(bytes: &[u8], limits: OutputLimits) -> (usize, usize) {
    if limits.max_lines == 0 || limits.max_bytes == 0 {
        return (0, 0);
    }
    let mut end = bytes.len();
    let mut lines = 0;
    let mut cursor = index_of(bytes, 0);
    while let Some(index) = cursor {
        lines += 1;
        if lines == limits.max_lines {
            end = index + 1;
            break;
        }
        cursor = index_of(bytes, index + 1);
    }
    if end > limits.max_bytes {
        end = match last_index_of(bytes, limits.max_bytes - 1) {
            Some(newline) => newline + 1,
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
    // A trailing newline ends the last line rather than starting another.
    let last: isize = if bytes.last() == Some(&NEWLINE) {
        len as isize - 2
    } else {
        len as isize - 1
    };
    let mut start = 0;
    let mut lines = 1;
    let mut cursor = if last < 0 {
        None
    } else {
        last_index_of(bytes, last as usize)
    };
    while let Some(index) = cursor {
        if lines == limits.max_lines {
            start = index + 1;
            break;
        }
        lines += 1;
        cursor = if index == 0 {
            None
        } else {
            last_index_of(bytes, index - 1)
        };
    }
    if len - start > limits.max_bytes {
        let from = len - limits.max_bytes;
        // The first line starting inside the byte window, or a cut of the last
        // line when it alone is too long.
        start = match index_of(bytes, from - 1) {
            Some(newline) if newline + 1 < len => newline + 1,
            _ => character_start(bytes, from),
        };
    }
    (start, len)
}

/// The last character boundary at or before `index`.
pub fn character_end(bytes: &[u8], index: usize) -> usize {
    let mut end = index;
    while end > 0 && (bytes.get(end).copied().unwrap_or(0) & 0xc0) == 0x80 {
        end -= 1;
    }
    end
}

/// The first character boundary at or after `index`.
fn character_start(bytes: &[u8], index: usize) -> usize {
    let mut start = index;
    while start < bytes.len() && (bytes[start] & 0xc0) == 0x80 {
        start += 1;
    }
    start
}

fn line_count(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    let newlines = bytes.iter().filter(|b| **b == NEWLINE).count();
    newlines + usize::from(bytes.last() != Some(&NEWLINE))
}

/// UTF-8 byte length of `content`.
pub fn utf8_byte_length(content: &str) -> usize {
    content.len()
}

fn count_newlines(text: &str) -> usize {
    text.bytes().filter(|b| *b == NEWLINE).count()
}

/// Lines of text with `newlines` newlines; a final unterminated line counts.
fn lines(newlines: usize, terminated: bool) -> usize {
    newlines + usize::from(!terminated)
}

/// A chunk of a stream: decoded text, or bytes that may split a character.
#[derive(Clone, Copy, Debug)]
pub enum Chunk<'a> {
    /// Already decoded text.
    Text(&'a str),
    /// Raw bytes.
    Bytes(&'a [u8]),
}

/// Why a chunk was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OutputError {
    /// Skipped output requires tail retention.
    #[error("Skipped output requires tail retention")]
    SkipNeedsTail,
}

/// Streaming UTF-8 decoder with the WHATWG replacement behaviour and
/// `ignoreBOM`: an incomplete trailing character waits for the next chunk.
#[derive(Default)]
struct StreamDecoder {
    pending: Vec<u8>,
}

impl StreamDecoder {
    /// Decode `bytes`, holding back an incomplete trailing character.
    fn decode(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        let mut rest: &[u8] = &self.pending;
        loop {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    out.push_str(valid);
                    rest = &[];
                    break;
                }
                Err(error) => {
                    let (valid, after) = rest.split_at(error.valid_up_to());
                    out.push_str(std::str::from_utf8(valid).unwrap_or_default());
                    match error.error_len() {
                        Some(len) => {
                            out.push('\u{fffd}');
                            rest = &after[len..];
                        }
                        None => {
                            rest = after;
                            break;
                        }
                    }
                }
            }
        }
        let held = rest.to_vec();
        self.pending = held;
        out
    }

    /// Flush an incomplete character as U+FFFD.
    fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            String::new()
        } else {
            self.pending.clear();
            "\u{fffd}".to_owned()
        }
    }
}

struct Stored {
    text: String,
    bytes: usize,
    newlines: usize,
}

/// Bounded running output of one stream, such as a tool call's or a process's.
/// Accepting a chunk costs time proportional to the chunk: head retention
/// stops storing once the window is full, and tail retention drops stored text
/// the window no longer needs when it snapshots. Counts of the whole stream
/// are kept so the dropped totals stay exact.
pub struct OutputBuffer {
    limits: OutputLimits,
    decoder: StreamDecoder,
    started: bool,
    /// For head the start of the stream, for tail a suffix that still
    /// contains the next window.
    chunks: VecDeque<Stored>,
    stored_bytes: usize,
    stored_newlines: usize,
    full: bool,
    total_bytes: usize,
    total_newlines: usize,
    ends_with_newline: bool,
}

impl OutputBuffer {
    /// An empty buffer.
    pub fn new(limits: OutputLimits) -> Self {
        Self {
            limits,
            decoder: StreamDecoder::default(),
            started: false,
            chunks: VecDeque::new(),
            stored_bytes: 0,
            stored_newlines: 0,
            full: false,
            total_bytes: 0,
            total_newlines: 0,
            ends_with_newline: true,
        }
    }

    /// Bytes currently held; bounded by the limits plus one chunk.
    pub fn stored_bytes(&self) -> usize {
        self.stored_bytes
    }

    /// Accept a chunk; returns whether anything was accepted. `skipped` is
    /// output omitted right before the chunk, which must be more than the tail
    /// window by at least one byte or line; only tail retention accepts it.
    pub fn push(
        &mut self,
        chunk: Chunk<'_>,
        skipped: Option<OutputSkip>,
    ) -> Result<bool, OutputError> {
        // Bytes of an incomplete character from an earlier byte chunk come
        // first.
        let pending = if matches!(chunk, Chunk::Text(_)) || skipped.is_some() {
            self.decoder.finish()
        } else {
            String::new()
        };
        let mut text = match chunk {
            Chunk::Text(text) => text.to_owned(),
            Chunk::Bytes(bytes) => self.decoder.decode(bytes),
        };
        let first = !self.started && pending.is_empty() && skipped.is_none();
        if !pending.is_empty() || !text.is_empty() || skipped.is_some() {
            self.started = true;
        }
        if first && matches!(chunk, Chunk::Bytes(_)) {
            if let Some(stripped) = text.strip_prefix('\u{feff}') {
                text = stripped.to_owned();
            }
        }
        let Some(skipped) = skipped else {
            return Ok(self.accept(&(pending + &text)));
        };
        if self.limits.retain != Retain::Tail {
            return Err(OutputError::SkipNeedsTail);
        }
        self.accept(&pending);
        self.skip(skipped);
        self.accept(&text);
        Ok(true)
    }

    /// Count omitted output; nothing stored before it can be in the window
    /// once the text after it arrives.
    fn skip(&mut self, skipped: OutputSkip) {
        if skipped.bytes == 0 {
            return;
        }
        self.total_bytes += skipped.bytes;
        self.total_newlines += skipped.newlines;
        self.ends_with_newline = skipped.ends_with_newline;
        self.chunks.clear();
        self.stored_bytes = 0;
        self.stored_newlines = 0;
    }

    /// Flush an incomplete trailing character as a replacement character;
    /// call when the stream ends.
    pub fn end(&mut self) {
        let tail = self.decoder.finish();
        self.accept(&tail);
    }

    fn accept(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        let bytes = utf8_byte_length(text);
        let newlines = count_newlines(text);
        self.total_bytes += bytes;
        self.total_newlines += newlines;
        self.ends_with_newline = text.ends_with('\n');
        if self.full {
            return true;
        }
        self.chunks.push_back(Stored {
            text: text.to_owned(),
            bytes,
            newlines,
        });
        self.stored_bytes += bytes;
        self.stored_newlines += newlines;
        if self.limits.retain == Retain::Head {
            // Nothing past a full window is ever needed.
            self.full = self.stored_bytes > self.limits.max_bytes
                || self.stored_newlines >= self.limits.max_lines;
            return true;
        }
        // Drop leading chunks while the rest still holds more than a window:
        // more than `max_bytes` bytes or `max_lines` newlines, plus one, so the
        // window's line start can still be found. Each chunk is dropped once.
        while self.chunks.len() > 1 {
            let first = &self.chunks[0];
            let bytes_after = self.stored_bytes - first.bytes;
            let newlines_after = self.stored_newlines - first.newlines;
            if bytes_after <= self.limits.max_bytes + 1
                && newlines_after <= self.limits.max_lines + 1
            {
                break;
            }
            self.chunks.pop_front();
            self.stored_bytes = bytes_after;
            self.stored_newlines = newlines_after;
        }
        true
    }

    /// Retained, sanitized output and what the limits dropped from the whole
    /// stream.
    pub fn snapshot(&mut self) -> BoundedOutput {
        let stored: String = self
            .chunks
            .iter()
            .map(|chunk| chunk.text.as_str())
            .collect();
        let kept = bound_output(&stored, self.limits);
        let stored_lines = lines(
            self.stored_newlines,
            stored.is_empty() || stored.ends_with('\n'),
        );
        let kept_lines = stored_lines - kept.dropped_lines;
        // Tail windows never reach back before this one, but finding a later
        // window's first line needs what precedes it: keep the shortest suffix
        // longer than the window by a byte or a line, as `accept` does.
        if self.limits.retain == Retain::Tail || self.chunks.len() > 1 {
            let (text, bytes) = if self.limits.retain == Retain::Tail {
                let margin = tail_margin(&stored, self.limits);
                let bytes = utf8_byte_length(&margin);
                (margin, bytes)
            } else {
                (stored.clone(), self.stored_bytes)
            };
            self.chunks.clear();
            self.stored_newlines = 0;
            if !text.is_empty() {
                self.stored_newlines = count_newlines(&text);
                self.chunks.push_back(Stored {
                    newlines: self.stored_newlines,
                    text,
                    bytes,
                });
            }
            self.stored_bytes = bytes;
        }
        BoundedOutput {
            text: sanitize_output(&kept.text),
            dropped_bytes: self.total_bytes - kept.bytes,
            dropped_lines: lines(self.total_newlines, self.ends_with_newline) - kept_lines,
        }
    }
}

/// The shortest suffix of `text` with more than `max_bytes` bytes or more than
/// `max_lines` newlines, or all of it. The tail window of any text that ends
/// with this suffix, followed by anything, is the same as of `text` followed by
/// it.
fn tail_margin(text: &str, limits: OutputLimits) -> String {
    let bytes = text.as_bytes();
    let byte_start = if bytes.len() > limits.max_bytes {
        character_end(bytes, bytes.len() - limits.max_bytes - 1)
    } else {
        0
    };
    let mut line_start = 0;
    let mut newlines = 0;
    let mut cursor = last_index_of(bytes, bytes.len());
    while let Some(index) = cursor {
        newlines += 1;
        if newlines > limits.max_lines {
            line_start = index;
            break;
        }
        if index == 0 {
            break;
        }
        cursor = last_index_of(bytes, index - 1);
    }
    let start = byte_start.max(line_start);
    if start == 0 {
        text.to_owned()
    } else {
        decode(&bytes[start..])
    }
}

/// Each progress commit also buys a pause proportional to what it wrote.
pub const PROGRESS_BYTES_PER_SECOND: f64 = 100.0 * 1024.0;

/// Adaptive progress commits: the first change after an idle period commits at
/// once; each commit then delays the next by at least `min_interval_ms` and by
/// its written size at 100 KiB/s. At most one commit is in flight; changes made
/// meanwhile coalesce into the next one.
///
/// Time is the caller's: pass `now_ms` from any monotonic millisecond clock.
#[derive(Debug)]
pub struct Progress {
    min_interval_ms: f64,
    next_at: f64,
    dirty: bool,
    in_flight: Option<f64>,
    stopped: bool,
}

impl Progress {
    /// A pacer with the given minimum interval between commits.
    pub fn new(min_interval_ms: f64) -> Self {
        Self {
            min_interval_ms,
            next_at: 0.0,
            dirty: false,
            in_flight: None,
            stopped: false,
        }
    }

    /// Something changed: a commit is wanted.
    pub fn mark(&mut self) {
        self.dirty = true;
    }

    /// Milliseconds until the next commit may start, or `None` when none is
    /// wanted now (nothing changed, one is in flight, or the pacer stopped).
    /// `Some(0.0)` means start now.
    pub fn due_in(&self, now_ms: f64) -> Option<f64> {
        if self.stopped || !self.dirty || self.in_flight.is_some() {
            return None;
        }
        Some((self.next_at - now_ms).max(0.0))
    }

    /// Begin the commit if one is due; the caller then writes and reports the
    /// result with [`Progress::finish_commit`].
    pub fn start_commit(&mut self, now_ms: f64) -> bool {
        if self.due_in(now_ms) != Some(0.0) {
            return false;
        }
        self.dirty = false;
        self.in_flight = Some(now_ms);
        true
    }

    /// The commit in flight wrote `bytes` (`Ok`) or failed (`Err`). A failure
    /// only waits the minimum interval.
    pub fn finish_commit(&mut self, result: Result<usize, ()>) {
        let Some(started) = self.in_flight.take() else {
            return;
        };
        self.next_at = match result {
            Ok(bytes) => {
                started
                    + self
                        .min_interval_ms
                        .max(bytes as f64 * 1000.0 / PROGRESS_BYTES_PER_SECOND)
            }
            Err(()) => started + self.min_interval_ms,
        };
    }

    /// Stop committing. Returns whether a commit is still in flight; the
    /// caller waits for it and then writes the final commit itself.
    pub fn stop(&mut self) -> bool {
        self.stopped = true;
        self.in_flight.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn head(max_lines: usize, max_bytes: usize) -> OutputLimits {
        OutputLimits {
            max_bytes,
            max_lines,
            retain: Retain::Head,
        }
    }

    const fn tail(max_lines: usize, max_bytes: usize) -> OutputLimits {
        OutputLimits {
            max_bytes,
            max_lines,
            retain: Retain::Tail,
        }
    }

    fn bound(text: &str, limits: OutputLimits) -> (String, usize, usize) {
        let slice = bound_output(text, limits);
        (slice.text, slice.dropped_bytes, slice.dropped_lines)
    }

    fn expect(kept: &str, dropped_bytes: usize, dropped_lines: usize) -> (String, usize, usize) {
        (kept.to_owned(), dropped_bytes, dropped_lines)
    }

    fn snap(buffer: &mut OutputBuffer) -> (String, usize, usize) {
        let s = buffer.snapshot();
        (s.text, s.dropped_bytes, s.dropped_lines)
    }

    fn text(buffer: &mut OutputBuffer, chunk: &str) {
        buffer.push(Chunk::Text(chunk), None).unwrap();
    }

    fn bytes(buffer: &mut OutputBuffer, chunk: &[u8]) {
        buffer.push(Chunk::Bytes(chunk), None).unwrap();
    }

    #[test]
    fn sanitize_removes_control_characters_but_keeps_tabs_and_newlines() {
        assert_eq!(
            sanitize_output("a\0b\tc\nd\re\u{7}f\u{fff9}g\u{fffb}h😀"),
            "ab\tc\ndefgh😀"
        );
    }

    #[test]
    fn output_within_the_limits_is_unchanged() {
        assert_eq!(bound("a\nb\n", head(2, 1000)), expect("a\nb\n", 0, 0));
        assert_eq!(bound("a\nb", tail(2, 1000)), expect("a\nb", 0, 0));
        assert_eq!(bound("", tail(2, 1000)), expect("", 0, 0));
    }

    #[test]
    fn a_zero_limit_keeps_nothing() {
        assert_eq!(bound("ab\ncd\n", head(10, 0)), expect("", 6, 2));
        assert_eq!(bound("ab\ncd\n", tail(0, 1000)), expect("", 6, 2));
    }

    #[test]
    fn slices_are_exact_whole_lines_with_the_trailing_newline() {
        assert_eq!(bound("a\nb\nc\n", head(2, 1000)), expect("a\nb\n", 2, 1));
        assert_eq!(bound("a\nb\nc\n", tail(2, 1000)), expect("b\nc\n", 2, 1));
        assert_eq!(bound("a\nb\nc", tail(2, 1000)), expect("b\nc", 2, 1));
        assert_eq!(
            bound("a\nb\nc\n\n", tail(3, 1000)),
            expect("b\nc\n\n", 2, 1)
        );
    }

    #[test]
    fn the_byte_limit_cuts_on_whole_lines_when_possible() {
        assert_eq!(bound("aa\nbb\ncc\n", head(10, 7)), expect("aa\nbb\n", 3, 1));
        assert_eq!(bound("aa\nbb\ncc\n", tail(10, 7)), expect("bb\ncc\n", 3, 1));
    }

    #[test]
    fn a_single_long_line_is_cut_on_a_character_boundary() {
        assert_eq!(bound("ééé\n", head(10, 5)), expect("éé", 3, 0));
        assert_eq!(bound("x\néééé", tail(10, 5)), expect("éé", 6, 1));
    }

    #[test]
    fn a_bom_at_the_start_of_a_kept_slice_is_text() {
        assert_eq!(bound("x\u{feff}a", tail(10, 4)), expect("\u{feff}a", 1, 0));
    }

    /// The tail of `content` cut like a byte-buffer slice on a character
    /// boundary.
    fn buffer_tail(content: &str, max_bytes: usize) -> String {
        let bytes = content.as_bytes();
        if bytes.len() <= max_bytes {
            return content.to_owned();
        }
        let mut start = bytes.len() - max_bytes;
        while start < bytes.len() && (bytes[start] & 0xc0) == 0x80 {
            start += 1;
        }
        decode(&bytes[start..])
    }

    fn assert_matches_buffer_tail(input: &str, limits: &[usize]) {
        for &max_bytes in limits {
            let kept = bound_output(
                input,
                OutputLimits {
                    max_bytes,
                    max_lines: 10,
                    retain: Retain::Tail,
                },
            )
            .text;
            assert_eq!(kept, buffer_tail(input, max_bytes), "{input:?} {max_bytes}");
            assert!(kept.len() <= max_bytes);
        }
    }

    fn sampled_limits(input: &str) -> Vec<usize> {
        let total = input.len();
        let mut values = vec![
            0,
            1,
            2,
            3,
            4,
            5,
            8,
            total / 2,
            total.saturating_sub(4),
            total.saturating_sub(1),
            total,
            total + 1,
        ];
        values.sort_unstable();
        values.dedup();
        values
    }

    #[test]
    fn tails_match_a_byte_buffer_across_deterministic_fuzz_cases() {
        let alphabet = [
            "a", "\u{7f}", "\u{80}", "é", "\u{7ff}", "\u{800}", "中", "\u{d7ff}", "🙂", "\u{e000}",
            "\u{ffff}",
        ];
        fn walk(prefix: &str, depth: usize, alphabet: &[&str]) {
            assert_matches_buffer_tail(prefix, &sampled_limits(prefix));
            if depth == 0 {
                return;
            }
            for character in alphabet {
                walk(&format!("{prefix}{character}"), depth - 1, alphabet);
            }
        }
        walk("", 3, &alphabet);
        let mut seed: u32 = 0x1234_5678;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f64::from(seed) / 4_294_967_296.0
        };
        for _ in 0..1000 {
            let length = (random() * 80.0) as usize;
            let input: String = (0..length)
                .map(|_| alphabet[(random() * alphabet.len() as f64) as usize])
                .collect();
            assert_matches_buffer_tail(&input, &sampled_limits(&input));
        }
    }

    #[test]
    fn buffer_keeps_exact_totals_and_decodes_split_utf8() {
        let mut buffer = OutputBuffer::new(tail(2, 1000));
        let smile = "😀\n".as_bytes();
        text(&mut buffer, "a\nb\n");
        bytes(&mut buffer, &smile[..2]);
        bytes(&mut buffer, &smile[2..]);
        assert_eq!(snap(&mut buffer), expect("b\n😀\n", 2, 1));
    }

    #[test]
    fn buffer_sanitizes_retained_text_but_counts_the_raw_stream() {
        let mut buffer = OutputBuffer::new(tail(1, 1000));
        text(&mut buffer, "a\u{7}\n");
        assert_eq!(snap(&mut buffer), expect("a\n", 0, 0));
        text(&mut buffer, "b\u{1b}\n");
        assert_eq!(snap(&mut buffer), expect("b\n", 3, 1));
    }

    #[test]
    fn a_bom_is_dropped_only_at_the_start_of_the_output() {
        let bom = [0xef, 0xbb, 0xbf];
        let mut buffer = OutputBuffer::new(tail(10, 1000));
        bytes(&mut buffer, &bom[..1]);
        bytes(&mut buffer, &[0xbb, 0xbf, 0x61]);
        text(&mut buffer, "b");
        // A U+FEFF after a string chunk is text.
        bytes(&mut buffer, &[0xef, 0xbb, 0xbf, 0x63]);
        buffer.end();
        assert_eq!(buffer.snapshot().text, "ab\u{feff}c");
    }

    #[test]
    fn an_incomplete_character_is_flushed_before_a_string_chunk_and_at_the_end() {
        let mut buffer = OutputBuffer::new(tail(10, 1000));
        let euro = "€".as_bytes();
        bytes(&mut buffer, &euro[..1]);
        text(&mut buffer, "x");
        bytes(&mut buffer, &euro[..2]);
        buffer.end();
        assert_eq!(buffer.snapshot().text, "\u{fffd}x\u{fffd}");
    }

    #[test]
    fn several_chunks_between_snapshots_match_bounding_the_whole_stream() {
        for limits in [head(3, 40), tail(3, 40), head(50, 25), tail(50, 25)] {
            let mut buffer = OutputBuffer::new(limits);
            let mut stream = String::new();
            for index in 0..300 {
                let chunk = if index % 7 == 0 {
                    format!("{}\n", "é".repeat(index % 30))
                } else {
                    format!("line {index}\n")
                };
                stream.push_str(&chunk);
                text(&mut buffer, &chunk);
                if index % 5 != 4 {
                    continue;
                }
                let expected = bound_output(&stream, limits);
                assert_eq!(
                    snap(&mut buffer),
                    (
                        expected.text,
                        expected.dropped_bytes,
                        expected.dropped_lines
                    ),
                    "{limits:?} at {index}"
                );
            }
        }
    }

    #[test]
    fn head_retention_stops_storing_once_the_window_is_full() {
        let mut buffer = OutputBuffer::new(head(2, 1000));
        for index in 0..1000 {
            text(&mut buffer, &format!("line {index}\n"));
        }
        assert!(buffer.stored_bytes() < 20);
        assert_eq!(snap(&mut buffer), expect("line 0\nline 1\n", 8876, 998));
    }

    #[test]
    fn tail_retention_stores_only_the_window_after_each_snapshot() {
        let mut buffer = OutputBuffer::new(tail(3, 100));
        let mut stream = String::new();
        for index in 0..2000 {
            let chunk = format!("line {index}\n\n");
            stream.push_str(&chunk);
            text(&mut buffer, &chunk);
            let snapshot = buffer.snapshot();
            assert!(buffer.stored_bytes() <= 100);
            assert_eq!(snapshot.text, bound_output(&stream, tail(3, 100)).text);
        }
    }

    // mulberry32, so a failing seed reproduces.
    fn random(seed: u32) -> impl FnMut() -> f64 {
        let mut state = seed;
        move || {
            state = state.wrapping_add(0x6d2b_79f5);
            let mut t = state;
            t = (t ^ (t >> 15)).wrapping_mul(t | 1);
            t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
            f64::from(t ^ (t >> 14)) / 4_294_967_296.0
        }
    }

    const ALPHABET: [&str; 15] = [
        "a", "b", "z", " ", "\n", "\n", "\n", "\r\n", "\t", "é", "€", "😀", "\u{fffd}", "\x01",
        "\x1b",
    ];

    fn random_chunk(next: &mut impl FnMut() -> f64) -> String {
        let length = (next() * 12.0) as usize;
        (0..length)
            .map(|_| ALPHABET[(next() * ALPHABET.len() as f64) as usize])
            .collect()
    }

    fn measure(text: &str) -> OutputSkip {
        OutputSkip {
            bytes: text.len(),
            newlines: count_newlines(text),
            ends_with_newline: text.ends_with('\n'),
        }
    }

    fn exceeds_window(text: &str, limits: OutputLimits) -> bool {
        let skip = measure(text);
        skip.bytes > limits.max_bytes || skip.newlines > limits.max_lines
    }

    #[test]
    fn snapshots_at_any_moment_never_change_the_tail_window() {
        for seed in 1..=3000 {
            let mut next = random(seed);
            let limits = tail(1 + (next() * 5.0) as usize, 1 + (next() * 40.0) as usize);
            let mut plain = OutputBuffer::new(limits);
            let mut sampled = OutputBuffer::new(limits);
            let chunks = (next() * 30.0) as usize;
            for _ in 0..chunks {
                let chunk = random_chunk(&mut next);
                text(&mut plain, &chunk);
                text(&mut sampled, &chunk);
                if next() < 0.4 {
                    sampled.snapshot();
                }
            }
            assert_eq!(sampled.snapshot(), plain.snapshot(), "seed {seed}");
        }
    }

    fn check_seed(seed: u32) {
        let mut next = random(seed);
        let limits = tail(1 + (next() * 5.0) as usize, 1 + (next() * 40.0) as usize);
        let mut full = OutputBuffer::new(limits);
        let mut skipping = OutputBuffer::new(limits);
        let mut pending = String::new();
        let chunks = (next() * 40.0) as usize;
        let flush = |pending: &mut String,
                     skipping: &mut OutputBuffer,
                     full: &mut OutputBuffer,
                     next: &mut dyn FnMut() -> f64| {
            if pending.is_empty() {
                return;
            }
            let cuts: Vec<usize> = pending
                .char_indices()
                .map(|(i, _)| i)
                .skip(1)
                .chain(std::iter::once(pending.len()))
                .filter(|cut| exceeds_window(&pending[*cut..], limits))
                .collect();
            if !cuts.is_empty() && next() < 0.7 {
                let cut = cuts[(next() * cuts.len() as f64) as usize];
                skipping
                    .push(Chunk::Text(&pending[cut..]), Some(measure(&pending[..cut])))
                    .unwrap();
            } else {
                skipping.push(Chunk::Text(pending), None).unwrap();
            }
            pending.clear();
            if next() < 0.5 {
                skipping.snapshot();
            }
            assert_eq!(skipping.snapshot(), full.snapshot(), "seed {seed}");
        };
        for _ in 0..chunks {
            let chunk = random_chunk(&mut next);
            text(&mut full, &chunk);
            if next() < 0.3 {
                full.snapshot();
            }
            pending.push_str(&chunk);
            if next() < 0.3 {
                flush(&mut pending, &mut skipping, &mut full, &mut next);
            }
        }
        flush(&mut pending, &mut skipping, &mut full, &mut next);
        full.end();
        skipping.end();
        assert_eq!(skipping.snapshot(), full.snapshot(), "seed {seed}");
    }

    #[test]
    fn skipped_output_matches_the_full_stream_for_every_legal_pattern() {
        for seed in 1..=3000 {
            check_seed(seed);
        }
    }

    #[test]
    fn skips_count_bytes_lines_and_the_final_newline_exactly() {
        let limits = tail(2, 1000);
        let mut full = OutputBuffer::new(limits);
        let mut skipping = OutputBuffer::new(limits);
        // The skipped text ends without a newline, so its last line continues
        // in the delivered text.
        let omitted = "one\ntwo\nthr";
        let kept = "ee\nfour\nfive\nsix";
        text(&mut full, &format!("{omitted}{kept}"));
        skipping
            .push(Chunk::Text(kept), Some(measure(omitted)))
            .unwrap();
        assert_eq!(skipping.snapshot(), full.snapshot());
        assert_eq!(snap(&mut skipping), expect("five\nsix", 19, 4));
    }

    #[test]
    fn skips_are_refused_for_head_retention() {
        let mut buffer = OutputBuffer::new(head(2, 10));
        let error = buffer
            .push(
                Chunk::Text("x\ny\nz\n"),
                Some(OutputSkip {
                    bytes: 3,
                    newlines: 1,
                    ends_with_newline: true,
                }),
            )
            .unwrap_err();
        assert!(error.to_string().contains("tail retention"));
    }

    #[test]
    fn progress_commits_at_once_then_waits_minimum_and_size() {
        let mut progress = Progress::new(100.0);
        progress.mark();
        assert_eq!(progress.due_in(0.0), Some(0.0));
        assert!(progress.start_commit(0.0));
        // One in flight: nothing else is due, changes coalesce.
        progress.mark();
        assert_eq!(progress.due_in(0.0), None);
        progress.finish_commit(Ok(50 * 1024)); // buys 500 ms
        assert_eq!(progress.due_in(0.0), Some(500.0));
        assert!(!progress.start_commit(499.0));
        assert!(progress.start_commit(500.0));
        progress.finish_commit(Ok(10));
        progress.mark();
        assert_eq!(progress.due_in(500.0), Some(100.0));
        assert!(progress.start_commit(600.0));
    }

    #[test]
    fn progress_failure_only_waits_the_minimum_interval() {
        let mut progress = Progress::new(500.0);
        progress.mark();
        assert!(progress.start_commit(0.0));
        progress.finish_commit(Err(()));
        progress.mark();
        assert_eq!(progress.due_in(0.0), Some(500.0));
    }

    #[test]
    fn progress_stop_reports_a_commit_in_flight() {
        let mut progress = Progress::new(100.0);
        progress.mark();
        assert!(progress.start_commit(0.0));
        assert!(progress.stop());
        progress.mark();
        assert_eq!(progress.due_in(1000.0), None, "stopped pacers never commit");
        progress.finish_commit(Ok(0));
        assert!(!progress.stop());
    }
}
