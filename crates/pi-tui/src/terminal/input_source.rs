//! Read the terminal's byte stream directly, so nothing the user typed is
//! ever only a decoded event.
//!
//! # Why not `crossterm::event::read`
//!
//! Every other path into the TUI goes through crossterm, and crossterm's
//! [`KeyEvent`](crossterm::event::KeyEvent) has already thrown the escape
//! sequence away by the time anyone sees it. That is survivable for a
//! keybinding comparison and wrong for upstream's `handleInput(data: string)`
//! contract (`packages/tui/src/tui.ts:120`) — see
//! [`crate::terminal::input_decoder`] for the concrete losses.
//!
//! Upstream never has the problem because it reads `process.stdin` itself
//! (`packages/tui/src/terminal.ts:238-258`). This is that reader.
//!
//! # Resize without SIGWINCH
//!
//! crossterm delivers `Event::Resize` by installing a `SIGWINCH` handler
//! through `signal-hook-mio`, wired into the *same* descriptor this module
//! reads. Keeping crossterm's reader alive for resize alone would let it
//! steal bytes — the failure this whole module exists to fix — so resize is
//! answered from `TIOCGWINSZ` instead: ask the tty for its size and compare
//! it with the last one seen.
//!
//! The cost is up to one frame of latency, which the render loop already
//! spends between redraws anyway, and the saving is a signal handler plus a
//! dependency. Upstream is not more eager: its resize handler is
//! `process.stdout.on("resize")`, driven off the same event loop tick
//! (`packages/tui/src/terminal.ts:188`).
//!
//! # Descriptor 0 has one owner
//!
//! The `read` here is a **blocking** read guarded by `poll`, which is safe
//! only because nothing else reads descriptor 0 while an [`InputSource`] is
//! live. That is a real invariant rather than an assumption: crossterm's
//! event reader pulls from the same descriptor, so a caller that keeps
//! calling `crossterm::event::read` would race this one and whichever lost
//! would block or lose bytes. Callers that switch to an `InputSource` must
//! stop using crossterm's reader entirely — keeping it for
//! [`Event::Resize`](crossterm::event::Event::Resize) is exactly the trap
//! this module's "Resize without SIGWINCH" section describes.
//!
//! # Portability
//!
//! Unix only, for the same reason as [`crate::terminal::keyboard_protocol`]:
//! the primitives are `poll(2)` and `ioctl(TIOCGWINSZ)`, and `std` has no
//! non-blocking stdin read. A caller on another platform keeps crossterm's
//! reader and loses the raw bytes, exactly as it did before.

use std::io;
use std::time::Duration;

use crate::terminal::input_decoder::{DecodedEvent, InputDecoder};

/// Largest single `read`. Big enough that a fast typist's whole burst
/// arrives in one syscall, small enough to stay off the allocator's
/// large-object path.
const READ_CHUNK: usize = 8 * 1024;

/// A terminal window size in character cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    /// Usable columns.
    pub cols: u16,
    /// Usable rows.
    pub rows: u16,
}

/// One wait's whole result.
///
/// A struct rather than an enum because the three things are not exclusive:
/// a window resize can land in the same `poll` wakeup as a keystroke, and
/// the caller has to apply both. Modelling that as an enum would mean
/// either dropping the input or adding a fourth "both" variant that every
/// caller then has to remember to match.
#[derive(Debug, Default)]
pub struct Batch {
    /// Every complete event the bytes carried, in order.
    pub events: Vec<DecodedEvent>,
    /// The new size, when it differs from the one seen last time.
    pub resized: Option<Size>,
    /// stdin reached end of file — the terminal went away, or input was a
    /// closed pipe. Distinct from "nothing arrived": the caller has to stop
    /// looping, not just skip a frame.
    pub eof: bool,
}

impl Batch {
    /// True when there is nothing to do.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.resized.is_none() && !self.eof
    }
}

/// The three syscalls this module needs, split out so the framing and
/// end-of-file logic can be tested without a pty.
///
/// Implemented by [`Stdin`] against descriptor 0.
pub trait ByteSource {
    /// Wait up to `timeout` for the descriptor to become readable.
    ///
    /// `Ok(false)` means the wait elapsed; it is not an error and must not
    /// stop the caller's loop.
    fn poll(&mut self, timeout: Duration) -> io::Result<bool>;

    /// Read whatever is there into `buf`.
    ///
    /// `Ok(0)` is end of file. `Ok(n)` with `n < buf.len()` means the
    /// descriptor has nothing more for now — the caller must not spin.
    ///
    /// Implementations may block; the caller has already established that
    /// the descriptor is readable, and the module docs make sole ownership
    /// of it a precondition.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;

    /// The current window size, when the descriptor has one.
    fn size(&mut self) -> io::Result<Size>;
}

/// stdin as a byte stream.
#[derive(Debug, Default)]
pub struct Stdin;

impl ByteSource for Stdin {
    fn poll(&mut self, timeout: Duration) -> io::Result<bool> {
        use rustix::event::{poll, PollFd, PollFlags};
        use rustix::io::Errno;
        use rustix::time::Timespec;

        // A `Duration` past what a `Timespec` can hold cannot be waited on,
        // and the safe reading of "cannot represent this timeout" is "do not
        // wait" — the caller is a render loop that comes straight back.
        let deadline = Timespec::try_from(timeout).ok();
        let stdin = std::io::stdin();
        let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
        loop {
            match poll(&mut fds, deadline.as_ref()) {
                // A signal landing mid-wait is not a failure: the caller
                // asked to wait a fixed span, and an unrelated signal is no
                // reason to shorten it.
                Err(Errno::INTR) => continue,
                Err(err) => return Err(io::Error::from(err)),
                Ok(_) => break,
            }
        }
        // Empty `revents` is the timeout. `POLLHUP` arrives alongside a
        // readable descriptor on a tty whose far end closed, and the read
        // then returns 0 — which is how end of file is spelled here.
        Ok(!fds[0].revents().is_empty())
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use rustix::io::{read, Errno};

        let stdin = std::io::stdin();
        // `rustix::io::read` consumes the slice reference to report how much
        // of it it filled, so the borrow is re-taken each pass rather than
        // moved into the loop.
        loop {
            match read(&stdin, &mut *buf) {
                Ok(count) => return Ok(count),
                Err(Errno::INTR) => continue,
                Err(err) => return Err(io::Error::from(err)),
            }
        }
    }

    fn size(&mut self) -> io::Result<Size> {
        use rustix::termios::tcgetwinsize;

        let size = tcgetwinsize(std::io::stdin()).map_err(io::Error::from)?;
        Ok(Size {
            cols: size.ws_col,
            rows: size.ws_row,
        })
    }
}

/// A terminal's input, decoded and kept as bytes.
#[derive(Debug)]
pub struct InputSource<S = Stdin> {
    decoder: InputDecoder,
    source: S,
    buf: Vec<u8>,
    /// The size last reported. Seeded on the first wait, so the startup
    /// frame is not mistaken for a resize the caller has to handle.
    size: Option<Size>,
    /// Latched once `read` returns 0: every later wait says so without
    /// touching the descriptor again.
    at_eof: bool,
}

impl InputSource<Stdin> {
    /// stdin, polled and read directly.
    pub fn new() -> Self {
        Self::with_source(Stdin)
    }
}

impl Default for InputSource<Stdin> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S: ByteSource> InputSource<S> {
    /// An input source over any [`ByteSource`].
    pub fn with_source(source: S) -> Self {
        Self {
            decoder: InputDecoder::new(),
            source,
            buf: vec![0; READ_CHUNK],
            size: None,
            at_eof: false,
        }
    }

    /// Wait up to `timeout` for input, and report a window resize that
    /// landed while waiting.
    ///
    /// Every complete event the bytes carried comes back in
    /// [`Batch::events`]; bytes that only form part of a sequence stay
    /// buffered for the next call, because a read from a terminal is not a
    /// key — it is whatever happened to arrive.
    pub fn wait(&mut self, timeout: Duration) -> io::Result<Batch> {
        if self.at_eof {
            return Ok(Batch {
                eof: true,
                ..Batch::default()
            });
        }

        let mut batch = Batch::default();
        let ready = self.source.poll(timeout)?;
        if ready {
            // Keep reading until the descriptor runs dry. A short read is
            // the signal to stop; looping on it would spin.
            loop {
                let count = self.source.read(&mut self.buf)?;
                if count == 0 {
                    self.at_eof = true;
                    batch.eof = true;
                    break;
                }
                let complete = self.decoder.feed(&self.buf[..count]);
                let short = count < self.buf.len();
                batch.events.extend(complete);
                if short {
                    break;
                }
            }
        }

        // A wait that elapsed with nothing in it is the one moment the
        // buffer can be resolved: had more bytes been coming for the
        // sequence it holds, `poll` would have said so. Without this a bare
        // `ESC` never becomes the Escape key — it waits for the next key and
        // merges into `Alt`-chord with it, so Escape appears dead and the
        // next keystroke is swallowed.
        if !ready {
            if let Some(escape) = self.decoder.flush_escape() {
                batch.events.push(escape);
            }
        }

        // The first size seen is the baseline, not a change: the App was
        // told the window size when it started, so reporting it again would
        // make every launch look like a resize the caller has to absorb.
        if let Some(size) = self.current_size() {
            match self.size {
                None => self.size = Some(size),
                Some(previous) if previous != size => {
                    self.size = Some(size);
                    batch.resized = Some(size);
                }
                Some(_) => {}
            }
        }

        Ok(batch)
    }

    /// True while bytes are buffered for want of more input.
    ///
    /// A driver about to block for a long time — waiting on a model
    /// response — wants to flush a lone `ESC` first, or Escape appears not
    /// to work until the next keystroke.
    pub fn has_pending(&self) -> bool {
        self.decoder.has_pending()
    }

    /// The size last seen, for a caller that wants it without waiting.
    pub fn size(&self) -> Option<Size> {
        self.size
    }

    /// The descriptor's current size, rejecting one that cannot be drawn.
    ///
    /// A descriptor with no window size is a pipe or a file: nothing to
    /// report and nothing to compare, so `None` every time rather than an
    /// error the caller handles per frame.
    fn current_size(&mut self) -> Option<Size> {
        let size = self.source.size().ok()?;
        // A suspended or not-yet-realised pty reports 0x0. Believing it
        // would resize the App to nothing.
        if size.cols == 0 || size.rows == 0 {
            return None;
        }
        Some(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::input_parse::{InputEvent, Key, KeyCode, KeyModifiers};
    use crate::terminal::input_decoder::{Decoded, KeyKind};

    /// A descriptor the test drives chunk by chunk.
    #[derive(Default)]
    struct Scripted {
        /// Bytes still to hand over, one entry per read.
        chunks: Vec<Vec<u8>>,
        /// Whether the far end has closed. `poll` keeps reporting readable
        /// and `read` answers 0, which is what `POLLHUP` does — and it is
        /// the only way end of file reaches a poll-based reader, because a
        /// drained-but-open descriptor simply stops being readable.
        hung_up: bool,
        size: Option<Size>,
        reads: usize,
    }

    impl Scripted {
        fn with(chunks: &[&[u8]]) -> Self {
            Self {
                chunks: chunks.iter().map(|chunk| chunk.to_vec()).collect(),
                hung_up: false,
                size: None,
                reads: 0,
            }
        }

        fn hung_up(mut self) -> Self {
            self.hung_up = true;
            self
        }

        fn sized(cols: u16, rows: u16) -> Self {
            Self {
                size: Some(Size { cols, rows }),
                ..Self::with(&[])
            }
        }
    }

    impl ByteSource for Scripted {
        fn poll(&mut self, _timeout: Duration) -> io::Result<bool> {
            Ok(!self.chunks.is_empty() || self.hung_up)
        }

        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            if self.chunks.is_empty() {
                // Only a hung-up descriptor answers 0; a drained one is not
                // readable, so this path is not reached for it.
                return Ok(0);
            }
            let count = self.chunks[0].len().min(buf.len());
            buf[..count].copy_from_slice(&self.chunks[0][..count]);
            if count == self.chunks[0].len() {
                self.chunks.remove(0);
            }
            Ok(count)
        }

        fn size(&mut self) -> io::Result<Size> {
            self.size
                .ok_or_else(|| io::Error::from(io::ErrorKind::Unsupported))
        }
    }

    fn keys(events: &[DecodedEvent]) -> Vec<Key> {
        events
            .iter()
            .filter_map(|event| match &event.decoded {
                Decoded::Event(InputEvent::Key(key)) => Some(*key),
                _ => None,
            })
            .collect()
    }

    fn plain(code: KeyCode) -> Key {
        Key::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn a_typed_line_comes_back_one_key_per_character() {
        // `\r`, not `\n`: a terminal in raw mode sends carriage return for
        // Enter, and a bare line feed is the Ctrl+J chord.
        let mut source = InputSource::with_source(Scripted::with(&[b"hi\r"]));
        let batch = source.wait(Duration::from_millis(0)).expect("wait");
        assert_eq!(
            keys(&batch.events),
            vec![
                plain(KeyCode::Char('h')),
                plain(KeyCode::Char('i')),
                plain(KeyCode::Enter),
            ]
        );
        assert!(!batch.eof);
    }

    #[test]
    fn a_sequence_split_across_two_waits_is_still_one_event() {
        // The case that makes a naive reader wrong: `read` returns whatever
        // is queued, which mid-escape-sequence is a fragment.
        let mut source = InputSource::with_source(Scripted::with(&[b"\x1b[1", b";5D"]));
        let first = source.wait(Duration::from_millis(0)).expect("wait");
        assert!(first.events.is_empty(), "half a sequence is not an event");
        let second = source.wait(Duration::from_millis(0)).expect("wait");
        // The reassembled bytes are `[1;5D`, so the modifier survives
        // the split — which is the point of buffering rather than decoding
        // each read on its own.
        assert_eq!(
            keys(&second.events),
            vec![Key::new(KeyCode::Left, KeyModifiers::CONTROL)]
        );
    }

    #[test]
    fn the_modifier_that_only_the_bytes_carry_survives_the_read() {
        let mut source = InputSource::with_source(Scripted::with(&[b"\x1b[1;5D"]));
        let batch = source.wait(Duration::from_millis(0)).expect("wait");
        assert_eq!(
            keys(&batch.events),
            vec![Key::new(KeyCode::Left, KeyModifiers::CONTROL)]
        );
        assert_eq!(batch.events[0].raw, "\x1b[1;5D");
    }

    #[test]
    fn a_release_arrives_as_a_release_rather_than_a_second_press() {
        let mut source = InputSource::with_source(Scripted::with(&[b"\x1b[97;1:1u\x1b[97;1:3u"]));
        let batch = source.wait(Duration::from_millis(0)).expect("wait");
        let kinds: Vec<KeyKind> = batch
            .events
            .iter()
            .map(|event| event.key_kind.expect("a key event"))
            .collect();
        assert_eq!(kinds, vec![KeyKind::Press, KeyKind::Release]);
        // Both decode to `Char('a')` — only the bytes separate them, which
        // is the whole reason `raw` rides along.
        assert_eq!(
            keys(&batch.events),
            vec![plain(KeyCode::Char('a')), plain(KeyCode::Char('a'))]
        );
    }

    #[test]
    fn a_paste_arrives_as_one_event_however_many_reads_it_took() {
        let mut source =
            InputSource::with_source(Scripted::with(&[b"\x1b[200~on", b"e line\n\x1b[201~"]));
        let mut pastes = Vec::new();
        for _ in 0..4 {
            let batch = source.wait(Duration::from_millis(0)).expect("wait");
            for event in &batch.events {
                if matches!(event.decoded, Decoded::Event(_)) {
                    panic!("a paste body must not decode as keys: {event:?}");
                }
                pastes.push(event.decoded.clone());
            }
            if !pastes.is_empty() {
                break;
            }
        }
        assert_eq!(pastes, vec![Decoded::Paste("one line\n".to_string())]);
    }

    #[test]
    fn end_of_file_is_reported_once_and_then_stays_reported() {
        let mut source = InputSource::with_source(Scripted::with(&[b"a"]).hung_up());
        let first = source.wait(Duration::from_millis(0)).expect("wait");
        assert_eq!(keys(&first.events), vec![plain(KeyCode::Char('a'))]);
        assert!(!first.eof, "the read that returned bytes did not hit EOF");

        // Drained and hung up, so the next wait's read answers 0.
        let second = source.wait(Duration::from_millis(0)).expect("wait");
        assert!(second.eof);

        // Latched: no further descriptor access, so a caller that keeps
        // looping cannot spin on a closed terminal.
        let reads = source.source.reads;
        let third = source.wait(Duration::from_millis(0)).expect("wait");
        assert!(third.eof);
        assert_eq!(source.source.reads, reads);
    }

    #[test]
    fn the_first_size_is_the_baseline_and_only_a_change_is_a_resize() {
        let mut source = InputSource::with_source(Scripted::sized(80, 24));
        let first = source.wait(Duration::from_millis(0)).expect("wait");
        assert!(first.resized.is_none(), "startup is not a resize");
        assert_eq!(source.size(), Some(Size { cols: 80, rows: 24 }));

        // Same size, still nothing to say.
        let second = source.wait(Duration::from_millis(0)).expect("wait");
        assert!(second.resized.is_none());

        source.source.size = Some(Size {
            cols: 100,
            rows: 30,
        });
        let third = source.wait(Duration::from_millis(0)).expect("wait");
        assert_eq!(
            third.resized,
            Some(Size {
                cols: 100,
                rows: 30
            })
        );
        assert_eq!(
            source.size(),
            Some(Size {
                cols: 100,
                rows: 30
            })
        );
    }

    #[test]
    fn a_resize_shares_the_wakeup_with_the_input_that_caused_it() {
        let mut source = InputSource::with_source(Scripted {
            chunks: vec![b"x".to_vec()],
            hung_up: false,
            size: Some(Size {
                cols: 120,
                rows: 40,
            }),
            reads: 0,
        });
        let batch = source.wait(Duration::from_millis(0)).expect("wait");
        assert_eq!(keys(&batch.events), vec![plain(KeyCode::Char('x'))]);
        // The first wait seeds the baseline, so this one is silent even
        // though the size was set from the start.
        assert!(batch.resized.is_none());

        source.source.size = Some(Size { cols: 60, rows: 20 });
        let resized = source.wait(Duration::from_millis(0)).expect("wait");
        assert_eq!(resized.resized, Some(Size { cols: 60, rows: 20 }));
    }

    #[test]
    fn a_zero_sized_pty_is_not_believed() {
        // A suspended or not-yet-realised pty reports 0x0. Resizing the App
        // to nothing on that would be worse than not noticing.
        let mut source = InputSource::with_source(Scripted::sized(0, 0));
        let batch = source.wait(Duration::from_millis(0)).expect("wait");
        assert!(batch.resized.is_none());
        assert_eq!(source.size(), None);
    }

    #[test]
    fn a_descriptor_with_no_window_size_reports_input_but_never_a_resize() {
        // A pipe or a redirected file: there is a stream and no window.
        let mut source = InputSource::with_source(Scripted::with(&[b"ok"]));
        let batch = source.wait(Duration::from_millis(0)).expect("wait");
        assert_eq!(
            keys(&batch.events),
            vec![plain(KeyCode::Char('o')), plain(KeyCode::Char('k'))]
        );
        assert!(batch.resized.is_none());
    }

    #[test]
    fn a_quiet_descriptor_is_idle_rather_than_an_error() {
        let mut source = InputSource::with_source(Scripted::default());
        let batch = source.wait(Duration::from_millis(0)).expect("wait");
        assert!(batch.is_empty(), "nothing arrived and that is fine");
        assert!(!batch.eof, "no data is not the same as no descriptor");
        assert_eq!(source.source.reads, 0, "an idle descriptor is not read");
    }

    #[test]
    fn a_bare_escape_becomes_the_escape_key_once_the_wait_elapses() {
        // The failure this exists for: a lone `ESC` sits in the buffer
        // waiting for the key it might modify, so Escape never fires and the
        // next keystroke is decoded as `Alt`-that-keystroke instead.
        let mut source = InputSource::with_source(Scripted::with(&[b"\x1b"]));
        let first = source.wait(Duration::from_millis(0)).expect("wait");
        assert!(first.events.is_empty(), "one byte is not yet a decision");
        assert!(source.has_pending(), "the buffer is holding it");

        // The descriptor now has nothing, so the next wait times out — and
        // that is exactly the information that resolves the byte.
        let second = source.wait(Duration::from_millis(0)).expect("wait");
        assert_eq!(keys(&second.events), vec![plain(KeyCode::Esc)]);
        assert_eq!(second.events[0].raw, "\x1b");
        assert!(!source.has_pending());
    }

    #[test]
    fn a_partial_sequence_survives_an_elapsed_wait() {
        // Two bytes is not a bare Escape, and the render loop shortens its
        // poll to about a millisecond while a paste burst accumulates. Left
        // alone here; chopping it would produce Escape plus a literal `[`.
        let mut source = InputSource::with_source(Scripted::with(&[b"\x1b[", b"A"]));
        let first = source.wait(Duration::from_millis(0)).expect("wait");
        assert!(first.events.is_empty());
        let second = source.wait(Duration::from_millis(0)).expect("wait");
        assert_eq!(keys(&second.events), vec![plain(KeyCode::Up)]);
    }

    #[test]
    fn a_read_that_fills_the_buffer_keeps_going_until_it_comes_up_short() {
        // A full buffer says nothing about whether more is queued, so the
        // drain loop must ask again; only a short read ends it. A key press
        // plus a paste in one burst is what produces the full read.
        let mut chunks = vec![vec![b'a'; READ_CHUNK]];
        chunks.push(b"b".to_vec());
        let mut source = InputSource::with_source(Scripted {
            chunks,
            hung_up: false,
            size: None,
            reads: 0,
        });
        let batch = source.wait(Duration::from_millis(0)).expect("wait");
        assert_eq!(
            keys(&batch.events).len(),
            READ_CHUNK + 1,
            "the byte queued behind a full buffer is not dropped"
        );
        assert_eq!(
            *keys(&batch.events).last().expect("last key"),
            plain(KeyCode::Char('b')),
            "the byte after a full buffer is not dropped"
        );
    }
}
