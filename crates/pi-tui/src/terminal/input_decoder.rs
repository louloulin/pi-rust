//! Byte-level terminal input decoding that keeps the original bytes.
//!
//! # Why this exists
//!
//! Every other path into the TUI goes through crossterm's
//! [`KeyEvent`](crossterm::event::KeyEvent), which is a **parsed** event: the
//! escape sequence that produced it has already been consumed and discarded.
//! That is fine for a component that compares `KeyCode` against a
//! keybinding, and wrong for everything else upstream's `handleInput(data:
//! string)` contract covers:
//!
//! * a Kitty-protocol **release** event (`CSI 97;1:3u`) and a **press**
//!   (`CSI 97;1:1u`) both parse to `Char('a')`, so a rebuild emits the same
//!   legacy bytes for both and the component cannot tell them apart;
//! * `Ctrl+Left` (`CSI 1;5D`) and `Left` (`CSI D`) both parse to
//!   `KeyCode::Left`, differing only in a modifier that a rebuild drops;
//! * an escape sequence the parser does not model becomes
//!   `KeyCode::Other`, which has no bytes to rebuild from at all.
//!
//! Upstream never has this problem because its TUI reads stdin itself and
//! hands each component the raw string (`packages/tui/src/tui.ts:120`). This
//! module is the Rust equivalent of that reader: [`InputDecoder`] turns a
//! byte stream into [`DecodedEvent`]s that carry **both** the parsed event
//! and the exact bytes it came from.
//!
//! # Scope
//!
//! This is the decoder, not the driver. Nothing here touches a terminal — it
//! is fed bytes and returns events — so the whole surface is testable
//! without a pty. The driver is what decides to read stdin into it.
//!
//! Framing follows xterm: `ESC [` … final, `ESC O` x, or a single byte. The
//! CSI final byte is the first in `0x40..=0x7E`, so a Kitty `CSI 97;5:3u`
//! frames exactly like a legacy `CSI A` and needs no special case.

use crate::core::input_parse::{parse_mouse_sequence, InputEvent, Key, KeyCode, KeyModifiers};

/// What a run of bytes turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decoded {
    /// A component-level event.
    Event(InputEvent),
    /// A bracketed paste. The driver routes it to `App::step_paste` — the
    /// editor takes the whole string as one insert, which is the entire
    /// point of the mode.
    Paste(String),
    /// Bytes that matched nothing the TUI models (a focus report, a
    /// device-status report, a sequence from a newer terminal).
    ///
    /// Kept rather than dropped so a caller can log it, and so the byte
    /// count still balances. Upstream drops these silently
    /// (`packages/tui/src/stdin-buffer.ts`), so this is additive.
    Unknown,
}

/// Whether a key went down, is repeating, or came back up.
///
/// Only a terminal speaking the kitty protocol with the "report event
/// types" flag says which of the three it is; every other encoding means a
/// press, because a release is not reported at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyKind {
    /// The key went down.
    #[default]
    Press,
    /// The key is held and the terminal is auto-repeating it.
    Repeat,
    /// The key came back up.
    Release,
}

/// One decoded event and the bytes it arrived as.
///
/// `raw` is never synthesised. A caller that needs to hand a component
/// upstream's `handleInput(data)` string uses this field and gets exactly
/// what the terminal sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedEvent {
    /// What the bytes mean.
    pub decoded: Decoded,
    /// The bytes, verbatim.
    pub raw: String,
    /// Which kind of key this was, or `None` for anything that is not a
    /// key (a paste, a mouse gesture, bytes that matched nothing).
    ///
    /// A driver needs this to honour upstream's `wantsKeyRelease` contract:
    /// releases are *filtered out* unless a component asked for them
    /// (`packages/tui/src/tui.ts:124`), so delivering one to the composer
    /// would type the key a second time on the way back up.
    pub key_kind: Option<KeyKind>,
}

impl DecodedEvent {
    /// An event whose kind follows from its shape.
    ///
    /// Every encoding with no way to say otherwise lands here — legacy
    /// bytes, SS3, plain text, mouse, paste. "The bytes did not say" means
    /// press, not "unknown", or a legacy terminal would type nothing.
    pub fn of(decoded: Decoded, raw: String) -> Self {
        let key_kind = match decoded {
            Decoded::Event(InputEvent::Key(_)) => Some(KeyKind::Press),
            _ => None,
        };
        Self {
            decoded,
            raw,
            key_kind,
        }
    }

    /// A key event whose kind the bytes stated outright.
    pub fn key(decoded: Decoded, raw: String, key_kind: KeyKind) -> Self {
        Self {
            decoded,
            raw,
            key_kind: Some(key_kind),
        }
    }
}

/// Incremental decoder over a terminal's input stream.
///
/// A read from a terminal is not a key: it is whatever arrived between two
/// `read` calls, which may be half a UTF-8 character or a bracketed paste
/// still in flight. [`feed`](Self::feed) therefore buffers and returns only
/// the events it could **complete**, and [`flush`](Self::flush) is the
/// escape hatch for the one case where waiting is wrong — a lone `ESC` at
/// the end of an idle read is the Escape key, not half a sequence.
#[derive(Debug, Default)]
pub struct InputDecoder {
    /// Bytes that do not yet form a complete event.
    pending: Vec<u8>,
    /// True while inside a bracketed paste, where the terminator is
    /// `ESC [ 201 ~` rather than a CSI final byte.
    in_paste: bool,
    /// The `ESC [ 200 ~` that opened the current paste.
    ///
    /// Kept rather than dropped because `raw` is the input, and a paste
    /// event whose bytes start at the *body* is a rebuild rather than a
    /// transcript — which is the one thing this module exists not to do.
    paste_opener: Vec<u8>,
}

impl InputDecoder {
    /// An empty decoder.
    pub fn new() -> Self {
        Self::default()
    }

    /// True when bytes are buffered for want of more input.
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Append `bytes` and return every event they complete.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<DecodedEvent> {
        self.pending.extend_from_slice(bytes);
        self.drain()
    }

    /// Emit a buffered lone `ESC` as the Escape key, and nothing else.
    ///
    /// A terminal sends a bare `ESC` for the Escape key and then waits: the
    /// following byte, if any, is the start of `Alt`-chord, and holding the
    /// `ESC` until it arrives makes Escape unusable. A caller that has just
    /// waited and heard nothing has learned exactly this — the bytes it is
    /// holding did not grow — so this is the escape hatch for that one case.
    ///
    /// Deliberately narrower than [`InputDecoder::flush`], which also emits a
    /// truncated multi-byte sequence as [`Decoded::Unknown`]. Here that would
    /// be wrong: a caller waiting on a *short* interval (the render loop
    /// shortens its poll to about a millisecond while a paste burst is
    /// accumulating) would chop a slow `ESC [` in half. A partial sequence
    /// has at least two bytes, so requiring exactly one keeps it intact.
    pub fn flush_escape(&mut self) -> Option<DecodedEvent> {
        if self.pending != [0x1b] || self.in_paste {
            return None;
        }
        let raw = String::from_utf8_lossy(&self.take_exact(1)).into_owned();
        Some(DecodedEvent::of(
            Decoded::Event(InputEvent::Key(Key::new(KeyCode::Esc, KeyModifiers::NONE))),
            raw,
        ))
    }

    /// Emit whatever is buffered, treating a trailing partial sequence as
    /// the literal bytes it is.
    ///
    /// Only the Escape-key case normally reaches here — a terminal that
    /// sends a bare `ESC` and then waits for the key it modifies sends `ESC`
    /// alone, and holding it forever would make Escape unusable. A truncated
    /// multi-byte sequence is passed through as [`Decoded::Unknown`] rather
    /// than guessed at.
    pub fn flush(&mut self) -> Vec<DecodedEvent> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        // A bare ESC is the Escape key; anything else still incomplete is
        // not a key we can name.
        if self.pending == [0x1b] && !self.in_paste {
            let raw = String::from_utf8_lossy(&self.take_exact(1)).into_owned();
            return vec![DecodedEvent::of(
                Decoded::Event(InputEvent::Key(Key::new(KeyCode::Esc, KeyModifiers::NONE))),
                raw,
            )];
        }
        let raw = String::from_utf8_lossy(&self.take_exact(usize::MAX)).into_owned();
        self.in_paste = false;
        self.paste_opener.clear();
        vec![DecodedEvent::of(Decoded::Unknown, raw)]
    }

    /// Pull every complete event out of the buffer.
    ///
    /// Every pass must consume at least one byte, and that is enforced rather
    /// than assumed: a framing bug that returned an event without consuming
    /// anything would otherwise spin here forever, on the JS thread's
    /// terminal, with no output to show for it. The `debug_assert` documents
    /// the invariant for a debug build; the `break` is what makes a release
    /// build degrade into "this chunk produced nothing" instead of hanging.
    fn drain(&mut self) -> Vec<DecodedEvent> {
        let mut out = Vec::new();
        loop {
            let before = self.pending.len();
            if self.in_paste {
                match self.take_paste() {
                    PasteStep::Event(event) => out.push(event),
                    PasteStep::NeedMore | PasteStep::Done => return out,
                }
            } else {
                match self.take_one() {
                    Step::Event(event) => out.push(event),
                    Step::NeedMore => return out,
                    Step::Skip => {}
                }
            }
            debug_assert!(
                self.pending.len() < before,
                "a framing step consumed nothing; drain would spin",
            );
            if self.pending.len() >= before {
                return out;
            }
        }
    }

    /// Consume one bracketed-paste body, up to and including `ESC [ 201 ~`.
    fn take_paste(&mut self) -> PasteStep {
        const END: &[u8] = b"\x1b[201~";
        let Some(offset) = find_subsequence(&self.pending, END) else {
            // No terminator yet. Hold everything, but not indefinitely: a
            // runaway paste would otherwise grow this buffer without bound,
            // so a body past the limit is cut and the rest is treated as
            // ordinary input again.
            if self.pending.len() > MAX_PASTE_BYTES {
                let raw = String::from_utf8_lossy(&self.take_exact(usize::MAX)).into_owned();
                self.in_paste = false;
                self.paste_opener.clear();
                return PasteStep::Event(DecodedEvent::of(Decoded::Unknown, raw));
            }
            return PasteStep::NeedMore;
        };
        let body = String::from_utf8_lossy(&self.take_exact(offset)).into_owned();
        let terminator = String::from_utf8_lossy(&self.take_exact(END.len())).into_owned();
        self.in_paste = false;
        // Opener, body and terminator, in that order: the whole run the
        // terminal sent. `raw` is the input, so every byte the paste spanned
        // has to be in it — the body is not optional just because `decoded`
        // already carries it separately.
        let raw = format!(
            "{}{body}{terminator}",
            String::from_utf8_lossy(&std::mem::take(&mut self.paste_opener)),
        );
        PasteStep::Event(DecodedEvent::of(Decoded::Paste(body), raw))
    }

    /// Consume one event from the front of the buffer.
    fn take_one(&mut self) -> Step {
        let Some(&first) = self.pending.first() else {
            return Step::NeedMore;
        };
        match first {
            0x1b => self.take_escape(),
            b'\t' => Step::Event(self.finish_single(KeyCode::Tab, KeyModifiers::NONE)),
            b'\r' => Step::Event(self.finish_single(KeyCode::Enter, KeyModifiers::NONE)),
            // 0x0A is simultaneously a line feed and `Ctrl+J`. crossterm
            // folds it into the chord, and so does the keybinding table
            // (`tui.input.newLine` is `"ctrl+j"`), so match crossterm.
            b'\n' => Step::Event(self.finish_single(KeyCode::Char('j'), ctrl())),
            0x7f => Step::Event(self.finish_single(KeyCode::Backspace, KeyModifiers::NONE)),
            // C0 control byte: the chord is Ctrl + the letter 64 above it.
            // 0x01 is Ctrl+A and the letter is lowercase — the byte is the
            // ASCII control, not the shifted character.
            0x01..=0x1a => {
                let letter = char::from(b'@' + first).to_ascii_lowercase();
                Step::Event(self.finish_single(KeyCode::Char(letter), ctrl()))
            }
            _ => self.take_text(),
        }
    }

    /// Consume a run starting with `ESC`.
    fn take_escape(&mut self) -> Step {
        match self.pending.get(1) {
            // A lone ESC may be the key, or the prefix of one that is still
            // arriving. `flush` resolves it; until then, wait.
            None => Step::NeedMore,
            Some(b'[') => self.take_csi(),
            Some(b'O') => self.take_ss3(),
            // `ESC ESC x` is Escape followed by `ESC x`; the first ESC is a
            // key, not a prefix.
            Some(0x1b) => Step::Event(self.finish_single(KeyCode::Esc, KeyModifiers::NONE)),
            Some(&next) => {
                // `ESC` + a byte is Alt+that byte. The Alt prefix is a
                // modifier, not a separate key, so this is one event.
                let Some(event) = self.take_alt(next) else {
                    return Step::NeedMore;
                };
                Step::Event(event)
            }
        }
    }

    /// `ESC` followed by one byte: Alt, or Alt plus a key that needs no
    /// further framing.
    ///
    /// The Alt prefix is a modifier rather than a key of its own, so this is
    /// one event — and it is the case a rebuild from `Key` gets right only by
    /// accident, which is why the raw bytes matter.
    fn take_alt(&mut self, next: u8) -> Option<DecodedEvent> {
        let (code, modifiers) = match next {
            0x7f => (KeyCode::Backspace, alt()),
            b'\r' => (KeyCode::Enter, alt()),
            b'\t' => (KeyCode::Tab, alt()),
            0x01..=0x1a => (
                KeyCode::Char(char::from(b'@' + next).to_ascii_lowercase()),
                KeyModifiers {
                    control: true,
                    alt: true,
                    ..KeyModifiers::NONE
                },
            ),
            _ => {
                // Alt plus a printable character, which may be several bytes.
                let (ch, width) = self.take_char(1)?;
                let raw = self.take_exact(1 + width);
                return Some(DecodedEvent::of(
                    Decoded::Event(InputEvent::Key(Key::new(KeyCode::Char(ch), alt()))),
                    String::from_utf8_lossy(&raw).into_owned(),
                ));
            }
        };
        let raw = self.take_exact(2);
        Some(DecodedEvent::of(
            Decoded::Event(InputEvent::Key(Key::new(code, modifiers))),
            String::from_utf8_lossy(&raw).into_owned(),
        ))
    }

    /// `ESC [` … final byte.
    fn take_csi(&mut self) -> Step {
        // `200~` opens a bracketed paste; its body is framed by `201~`
        // rather than by a final byte, so it leaves the CSI path here.
        if self.pending.starts_with(b"\x1b[200~") {
            if self.pending.len() < 6 {
                return Step::NeedMore;
            }
            self.paste_opener = self.take_exact(6);
            self.in_paste = true;
            return Step::Skip;
        }
        match csi_final(&self.pending) {
            Some(end) => {
                let raw = self.take_exact(end);
                let body = String::from_utf8_lossy(&raw[2..raw.len() - 1]).into_owned();
                let final_byte = raw[raw.len() - 1];
                Step::Event(decode_csi(&body, final_byte, &raw))
            }
            // A second `ESC` before any final byte means the first sequence
            // will never complete. Emit what we have as unknown and let the
            // next iteration start fresh at the new `ESC`; waiting instead
            // would wedge the stream behind one stray byte.
            //
            // The search starts at index 1: index 0 is this sequence's *own*
            // opener, and cutting there would consume nothing and spin.
            None if self.pending.iter().skip(1).any(|&b| b == 0x1b) => {
                let cut = self
                    .pending
                    .iter()
                    .skip(1)
                    .position(|&b| b == 0x1b)
                    .unwrap_or(0)
                    + 1;
                let raw = self.take_exact(cut);
                Step::Event(DecodedEvent::of(
                    Decoded::Unknown,
                    String::from_utf8_lossy(&raw).into_owned(),
                ))
            }
            None => Step::NeedMore,
        }
    }

    /// `ESC O` x — the SS3 family (F1–F4, application-mode arrows).
    fn take_ss3(&mut self) -> Step {
        if self.pending.len() < 3 {
            return Step::NeedMore;
        }
        let raw = self.take_exact(3);
        let final_byte = raw[2];
        let event = match final_byte {
            b'P' => key(KeyCode::F(1), KeyModifiers::NONE),
            b'Q' => key(KeyCode::F(2), KeyModifiers::NONE),
            b'R' => key(KeyCode::F(3), KeyModifiers::NONE),
            b'S' => key(KeyCode::F(4), KeyModifiers::NONE),
            b'A' => key(KeyCode::Up, KeyModifiers::NONE),
            b'B' => key(KeyCode::Down, KeyModifiers::NONE),
            b'C' => key(KeyCode::Right, KeyModifiers::NONE),
            b'D' => key(KeyCode::Left, KeyModifiers::NONE),
            b'H' => key(KeyCode::Home, KeyModifiers::NONE),
            b'F' => key(KeyCode::End, KeyModifiers::NONE),
            // `ESC O H/F` is what xterm sends for Home/End in application
            // keypad mode; everything else is a sequence we do not model.
            _ => Decoded::Unknown,
        };
        Step::Event(DecodedEvent::of(
            event,
            String::from_utf8_lossy(&raw).into_owned(),
        ))
    }

    /// One printable character, which may be a multi-byte UTF-8 sequence.
    fn take_text(&mut self) -> Step {
        match self.take_char(0) {
            Some((ch, width)) => {
                let raw = self.take_exact(width);
                Step::Event(DecodedEvent::of(
                    Decoded::Event(InputEvent::Key(Key::new(
                        KeyCode::Char(ch),
                        KeyModifiers::NONE,
                    ))),
                    String::from_utf8_lossy(&raw).into_owned(),
                ))
            }
            None => Step::NeedMore,
        }
    }

    /// Decode the UTF-8 character starting `skip` bytes in, without removing
    /// it. `None` when the buffer does not hold the whole character yet.
    fn take_char(&self, skip: usize) -> Option<(char, usize)> {
        let rest = self.pending.get(skip..)?;
        let first = *rest.first()?;
        let width = utf8_width(first);
        if rest.len() < width {
            return None;
        }
        let text = std::str::from_utf8(&rest[..width]).ok()?;
        Some((text.chars().next()?, width))
    }

    /// Remove and return the first `count` bytes.
    fn take_exact(&mut self, count: usize) -> Vec<u8> {
        let count = count.min(self.pending.len());
        self.pending.drain(..count).collect()
    }

    /// Pop exactly the single byte this event came from.
    ///
    /// The byte is read back off the buffer rather than taken from the
    /// caller's match arm, so `raw` cannot drift from what was actually
    /// consumed — the whole point of carrying it.
    fn finish_single(&mut self, code: KeyCode, modifiers: KeyModifiers) -> DecodedEvent {
        let raw = self.take_exact(1);
        debug_assert_eq!(raw.len(), 1, "finish_single on a multi-byte buffer");
        DecodedEvent::of(
            Decoded::Event(InputEvent::Key(Key::new(code, modifiers))),
            String::from_utf8_lossy(&raw).into_owned(),
        )
    }
}

enum Step {
    Event(DecodedEvent),
    /// The buffer holds the start of something; wait for more bytes.
    NeedMore,
    /// Consumed framing bytes but produced no event (a paste opener).
    Skip,
}

enum PasteStep {
    Event(DecodedEvent),
    NeedMore,
    /// Unreachable today, kept so the loop reads as total.
    #[allow(dead_code)]
    Done,
}

/// Longest bracketed-paste body the decoder will buffer.
///
/// A paste is bounded by the terminal's own flow control in practice; this
/// exists so a stream that never sends `ESC [ 201 ~` cannot grow the buffer
/// without limit. 16 MiB is far past any real paste and well past what a
/// terminal will send in one go.
const MAX_PASTE_BYTES: usize = 16 * 1024 * 1024;

/// Byte offset just past the CSI final byte, or `None` when the sequence is
/// still incomplete.
///
/// The final byte is the first in `0x40..=0x7E`; everything before it is a
/// parameter (`0x30..=0x3F`) or an intermediate (`0x20..=0x2F`). A `0x1b`
/// before any final byte means a new sequence started, so the bytes so far
/// are not a complete event.
fn csi_final(bytes: &[u8]) -> Option<usize> {
    for (index, &byte) in bytes.iter().enumerate().skip(2) {
        match byte {
            0x1b => return None,
            0x40..=0x7e => return Some(index + 1),
            _ => {}
        }
    }
    None
}

fn utf8_width(first: u8) -> usize {
    match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        // A stray continuation or lead byte: one byte, so the stream cannot
        // wedge on it.
        _ => 1,
    }
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> Decoded {
    Decoded::Event(InputEvent::Key(Key::new(code, modifiers)))
}

fn ctrl() -> KeyModifiers {
    KeyModifiers {
        control: true,
        ..KeyModifiers::NONE
    }
}

fn alt() -> KeyModifiers {
    KeyModifiers {
        alt: true,
        ..KeyModifiers::NONE
    }
}

/// Split a CSI body on `;` into its parameters.
fn params(body: &str) -> Vec<&str> {
    body.split(';').collect()
}

/// Decode a `modifier` parameter: xterm encodes it as `1 + bitmask` with
/// shift=1, alt=2, ctrl=4, meta/super=8.
fn modifiers(value: Option<&str>) -> KeyModifiers {
    let bits = match value.and_then(|v| v.parse::<u32>().ok()) {
        // Absent means "no modifiers", and xterm encodes that as 1.
        Some(raw) => raw.saturating_sub(1),
        None => 0,
    };
    KeyModifiers {
        shift: bits & 1 != 0,
        alt: bits & 2 != 0,
        control: bits & 4 != 0,
        meta: bits & 8 != 0,
    }
}

/// Map a Kitty functional key code to a [`KeyCode`].
///
/// The functional range starts at 57344 because Kitty encodes the keys that
/// have no legacy byte as codepoints above the Unicode private range.
fn kitty_functional(code: u32) -> Option<KeyCode> {
    Some(match code {
        9 => KeyCode::Tab,
        13 => KeyCode::Enter,
        27 | 57344 => KeyCode::Esc,
        127 | 57347 => KeyCode::Backspace,
        57346 => KeyCode::Tab,
        57345 => KeyCode::Enter,
        57348 => KeyCode::Insert,
        57349 => KeyCode::Delete,
        57350 => KeyCode::Left,
        57351 => KeyCode::Right,
        57352 => KeyCode::Up,
        57353 => KeyCode::Down,
        57354 => KeyCode::PageUp,
        57355 => KeyCode::PageDown,
        57356 => KeyCode::Home,
        57357 => KeyCode::End,
        57364..=57375 => KeyCode::F((code - 57364 + 1) as u8),
        // Keypad. The ones with a non-keypad equivalent map to it; the rest
        // have no `KeyCode` and stay unresolved rather than being guessed
        // into something a keybinding would then match by accident.
        57409 => KeyCode::Enter,
        57414 => KeyCode::Enter,
        57417 => KeyCode::Left,
        57418 => KeyCode::Right,
        57419 => KeyCode::Up,
        57420 => KeyCode::Down,
        57421 => KeyCode::PageUp,
        57422 => KeyCode::PageDown,
        57423 => KeyCode::Home,
        57424 => KeyCode::End,
        57426 => KeyCode::Insert,
        57427 => KeyCode::Delete,
        _ => return None,
    })
}

/// Map an xterm `CSI <n> ~` functional code to a [`KeyCode`].
fn tilde_functional(code: u32) -> Option<KeyCode> {
    Some(match code {
        1 | 7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        4 | 8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        11..=15 => KeyCode::F((code - 11 + 1) as u8),
        17..=21 => KeyCode::F((code - 17 + 6) as u8),
        23..=26 => KeyCode::F((code - 23 + 11) as u8),
        _ => return None,
    })
}

/// Turn one framed CSI sequence into an event.
///
/// `body` is the text between `ESC [` and the final byte; `raw` is the whole
/// sequence including both.
fn decode_csi(body: &str, final_byte: u8, raw: &[u8]) -> DecodedEvent {
    let plain =
        |decoded: Decoded| DecodedEvent::of(decoded, String::from_utf8_lossy(raw).into_owned());

    // SGR mouse: the parser that already exists knows the button table and
    // the wheel codes, and re-deriving them here would be a second answer.
    if body.starts_with('<') {
        return plain(
            parse_mouse_sequence(raw)
                .map(Decoded::Event)
                .unwrap_or(Decoded::Unknown),
        );
    }

    let fields = params(body);

    // The modifier field may carry the event type after a `:` — kitty's
    // "report event types" flag appends it to the modifier rather than
    // giving it a parameter of its own: `CSI 97;2:3u` is Shift held, key
    // released. Splitting before parsing is not cosmetic: `"2:3"` is not a
    // number, so a released key read as *no modifiers* and Shift+a came
    // back as a bare `a`.
    let (modifier_field, event_field) = match fields.get(1).copied() {
        Some(field) => match field.split_once(':') {
            Some((modifiers, event)) => (Some(modifiers), Some(event)),
            None => (Some(field), None),
        },
        None => (None, None),
    };
    let modifiers = modifiers(modifier_field);
    // Only 1 (press), 2 (repeat) and 3 (release) are defined. Anything else
    // is treated as a press: dropping the event would lose a keystroke, and
    // keeping an unrecognised one as a release would swallow it.
    let key_kind = match event_field.and_then(|field| field.parse::<u32>().ok()) {
        Some(2) => KeyKind::Repeat,
        Some(3) => KeyKind::Release,
        _ => KeyKind::Press,
    };
    let as_key =
        |decoded| DecodedEvent::key(decoded, String::from_utf8_lossy(raw).into_owned(), key_kind);

    // Kitty's `CSI <code>[:alt[:shift[:ctrl[:super]]]] ; <mod>[:<event>] u`.
    if final_byte == b'u' {
        // The codepoint field may carry `:`-separated alternates; the base is
        // the first and is what identifies the key.
        let alternates: Vec<&str> = fields.first().copied().unwrap_or("").split(':').collect();
        let Ok(code) = alternates.first().copied().unwrap_or("").parse::<u32>() else {
            return plain(Decoded::Unknown);
        };
        if let Some(functional) = kitty_functional(code) {
            return as_key(key(functional, modifiers));
        }
        // A printable codepoint. Shift may be reported through an explicit
        // alternate (`97:65;2u`) rather than through the modifier bits, and
        // in that case the modifier says "shift" while the base is still
        // lowercase — upstream's `decodeKittyPrintable` prefers the
        // alternate, so prefer it here too.
        let effective = alternates
            .get(1)
            .and_then(|alt_code| alt_code.parse::<u32>().ok())
            .unwrap_or(code);
        let Some(ch) = char::from_u32(effective) else {
            return plain(Decoded::Unknown);
        };
        if ch.is_control() {
            return plain(Decoded::Unknown);
        }
        return as_key(key(KeyCode::Char(ch), modifiers));
    }

    let decoded = match final_byte {
        b'A' => key(KeyCode::Up, modifiers),
        b'B' => key(KeyCode::Down, modifiers),
        b'C' => key(KeyCode::Right, modifiers),
        b'D' => key(KeyCode::Left, modifiers),
        b'H' => key(KeyCode::Home, modifiers),
        b'F' => key(KeyCode::End, modifiers),
        // Backtab is Shift+Tab and arrives as a distinct final byte rather
        // than through the modifier bits, so it becomes the chord directly.
        b'Z' => key(
            KeyCode::Tab,
            KeyModifiers {
                shift: true,
                ..KeyModifiers::NONE
            },
        ),
        b'~' => {
            let Ok(code) = fields.first().copied().unwrap_or("").parse::<u32>() else {
                return plain(Decoded::Unknown);
            };
            match tilde_functional(code) {
                Some(code) => key(code, modifiers),
                None => return plain(Decoded::Unknown),
            }
        }
        // Focus in / out. Upstream drops them; so do we, but the bytes stay
        // on the event so a caller that wants them still has them.
        b'I' | b'O' => Decoded::Unknown,
        _ => Decoded::Unknown,
    };
    match decoded {
        // The event type rides on the modifier parameter, so it reaches the
        // legacy finals too — `CSI 1;5:3D` is a released Ctrl+Left.
        Decoded::Event(InputEvent::Key(_)) => as_key(decoded),
        other => plain(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::keys::{is_key_release, is_key_repeat};

    fn decode_all(bytes: &[u8]) -> Vec<DecodedEvent> {
        let mut decoder = InputDecoder::new();
        decoder.feed(bytes)
    }

    fn keys(bytes: &[u8]) -> Vec<Key> {
        decode_all(bytes)
            .into_iter()
            .filter_map(|event| match event.decoded {
                Decoded::Event(InputEvent::Key(key)) => Some(key),
                _ => None,
            })
            .collect()
    }

    fn kinds(bytes: &[u8]) -> Vec<KeyKind> {
        decode_all(bytes)
            .into_iter()
            .map(|event| event.key_kind.expect("a key event"))
            .collect()
    }

    fn raws(bytes: &[u8]) -> Vec<String> {
        decode_all(bytes)
            .into_iter()
            .map(|event| event.raw)
            .collect()
    }

    #[test]
    fn a_plain_character_round_trips_through_the_raw_bytes() {
        let events = decode_all(b"a");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].raw, "a");
        assert_eq!(
            keys(b"a"),
            vec![Key::new(KeyCode::Char('a'), KeyModifiers::NONE)]
        );
    }

    #[test]
    fn a_multi_byte_character_split_across_two_reads_is_one_event() {
        // "你" is three bytes. A read boundary in the middle must not produce
        // two replacement characters, and must not stall either.
        let mut decoder = InputDecoder::new();
        assert!(decoder.feed(&[0xe4]).is_empty());
        assert!(decoder.feed(&[0xbd]).is_empty());
        let events = decoder.feed(&[0xa0]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].raw, "你");
        assert_eq!(
            keys_from(events),
            vec![Key::new(KeyCode::Char('你'), KeyModifiers::NONE)],
        );
    }

    fn keys_from(events: Vec<DecodedEvent>) -> Vec<Key> {
        events
            .into_iter()
            .filter_map(|event| match event.decoded {
                Decoded::Event(InputEvent::Key(key)) => Some(key),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn control_bytes_become_the_ctrl_chord_crossterm_would_report() {
        // 0x01 is Ctrl+A; the chord is what the keybinding table matches,
        // and what `InputEvent::from(CtKeyEvent)` produces for the same byte.
        assert_eq!(
            keys(b"\x01"),
            vec![Key::new(
                KeyCode::Char('a'),
                KeyModifiers {
                    control: true,
                    ..KeyModifiers::NONE
                },
            )],
        );
        // 0x0A is a line feed *and* Ctrl+J; crossterm folds it into the
        // chord and so does `tui.input.newLine`, so match crossterm.
        assert_eq!(
            keys(b"\n"),
            vec![Key::new(
                KeyCode::Char('j'),
                KeyModifiers {
                    control: true,
                    ..KeyModifiers::NONE
                },
            )],
        );
        assert_eq!(
            keys(b"\r"),
            vec![Key::new(KeyCode::Enter, KeyModifiers::NONE)]
        );
        assert_eq!(
            keys(b"\t"),
            vec![Key::new(KeyCode::Tab, KeyModifiers::NONE)]
        );
        assert_eq!(
            keys(b"\x7f"),
            vec![Key::new(KeyCode::Backspace, KeyModifiers::NONE)],
        );
    }

    #[test]
    fn a_kitty_release_is_told_apart_from_a_press_by_its_raw_bytes() {
        // The whole reason this module exists. Both parse to `Char('a')`; only
        // the raw bytes carry the event type, and only a component that
        // receives them can implement `wantsKeyRelease`.
        let press = decode_all(b"\x1b[97;1:1u");
        let release = decode_all(b"\x1b[97;1:3u");
        let repeat = decode_all(b"\x1b[97;1:2u");

        assert_eq!(keys(b"\x1b[97;1:1u")[0], keys(b"\x1b[97;1:3u")[0]);
        assert!(!is_key_release(&press[0].raw));
        assert!(is_key_release(&release[0].raw));
        assert!(is_key_repeat(&repeat[0].raw));
    }

    #[test]
    fn a_kitty_modified_key_keeps_its_modifier_in_the_parsed_event() {
        // CSI 1;5D is Ctrl+Left; the legacy CSI D is Left. A rebuild from
        // `Key` alone collapses the two, which is the loss this fixes.
        assert_eq!(
            keys(b"\x1b[1;5D"),
            vec![Key::new(
                KeyCode::Left,
                KeyModifiers {
                    control: true,
                    ..KeyModifiers::NONE
                },
            )],
        );
        assert_eq!(
            keys(b"\x1b[D"),
            vec![Key::new(KeyCode::Left, KeyModifiers::NONE)]
        );
    }

    #[test]
    fn a_kitty_shift_alternate_wins_over_the_base_codepoint() {
        // `97:65;2u` is Shift+'a' with the shifted codepoint spelled out.
        // Upstream's `decodeKittyPrintable` prefers the alternate for the same
        // reason.
        assert_eq!(keys(b"\x1b[97:65;2u")[0].code, KeyCode::Char('A'));
    }

    #[test]
    fn kitty_functional_keys_map_to_their_key_codes() {
        for (bytes, expected) in [
            (&b"\x1b[13u"[..], KeyCode::Enter),
            (&b"\x1b[9u"[..], KeyCode::Tab),
            (&b"\x1b[27u"[..], KeyCode::Esc),
            (&b"\x1b[127u"[..], KeyCode::Backspace),
            (&b"\x1b[57349u"[..], KeyCode::Delete),
            (&b"\x1b[57350u"[..], KeyCode::Left),
            (&b"\x1b[57355u"[..], KeyCode::PageDown),
            (&b"\x1b[57357u"[..], KeyCode::End),
            (&b"\x1b[57364u"[..], KeyCode::F(1)),
            (&b"\x1b[57375u"[..], KeyCode::F(12)),
        ] {
            assert_eq!(
                keys(bytes),
                vec![Key::new(expected, KeyModifiers::NONE)],
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn the_legacy_functional_codes_map_to_the_same_key_codes() {
        for (bytes, expected) in [
            (&b"\x1b[2~"[..], KeyCode::Insert),
            (&b"\x1b[3~"[..], KeyCode::Delete),
            (&b"\x1b[5~"[..], KeyCode::PageUp),
            (&b"\x1b[6~"[..], KeyCode::PageDown),
            (&b"\x1b[15~"[..], KeyCode::F(5)),
            (&b"\x1b[24~"[..], KeyCode::F(12)),
            (&b"\x1b[H"[..], KeyCode::Home),
            (&b"\x1b[F"[..], KeyCode::End),
        ] {
            assert_eq!(
                keys(bytes),
                vec![Key::new(expected, KeyModifiers::NONE)],
                "{bytes:?}"
            );
        }
        // Backtab is the one legacy sequence whose shift is in the final byte
        // rather than the modifier bits, so it has to become the chord here.
        assert_eq!(
            keys(b"\x1b[Z")[0].modifiers,
            KeyModifiers {
                shift: true,
                ..KeyModifiers::NONE
            },
        );
    }

    #[test]
    fn a_release_is_reported_as_one_and_not_as_a_second_press() {
        // The reason `key_kind` exists. Upstream filters releases out unless
        // a component sets `wantsKeyRelease` (`packages/tui/src/tui.ts:124`),
        // so a driver that reported a release as an ordinary key would type
        // every character twice — once going down, once coming back up.
        assert_eq!(kinds(b"\x1b[97;1:1u"), vec![KeyKind::Press]);
        assert_eq!(kinds(b"\x1b[97;1:2u"), vec![KeyKind::Repeat]);
        assert_eq!(kinds(b"\x1b[97;1:3u"), vec![KeyKind::Release]);
        // The legacy final bytes carry no event type, and a terminal that
        // cannot say is reporting a press — treating "unknown" as anything
        // else would make a legacy terminal type nothing at all.
        assert_eq!(kinds(b"\x1b[D"), vec![KeyKind::Press]);
        assert_eq!(kinds(b"a"), vec![KeyKind::Press]);
        assert_eq!(kinds(b"\x1b[3~"), vec![KeyKind::Press]);
    }

    #[test]
    fn a_released_key_keeps_the_modifier_it_went_down_with() {
        // `CSI 97;2:3u` is Shift held, key released. Read as one number,
        // `"2:3"` is not a number at all and the modifier came back empty,
        // so Shift+a arrived as a bare `a`.
        let shift_release = decode_all(b"\x1b[97;2:3u");
        assert_eq!(shift_release[0].key_kind, Some(KeyKind::Release));
        assert_eq!(
            keys_from(vec![shift_release[0].clone()])[0].modifiers,
            KeyModifiers {
                shift: true,
                ..KeyModifiers::NONE
            }
        );

        // The same shape on a legacy final byte: a released Ctrl+Left.
        let ctrl_left = decode_all(b"\x1b[1;5:3D");
        assert_eq!(ctrl_left[0].key_kind, Some(KeyKind::Release));
        assert_eq!(
            keys_from(vec![ctrl_left[0].clone()])[0],
            Key::new(KeyCode::Left, KeyModifiers::CONTROL)
        );
    }

    #[test]
    fn an_undefined_event_type_is_a_press_rather_than_a_lost_key() {
        // Only 1/2/3 are defined. Reading an unknown one as a release would
        // swallow the keystroke; reading it as "no event" would lose the
        // modifier and make Shift+a arrive as `a`.
        let odd = decode_all(b"\x1b[97;2:9u");
        assert_eq!(odd[0].key_kind, Some(KeyKind::Press));
        assert_eq!(
            keys_from(vec![odd[0].clone()])[0].modifiers,
            KeyModifiers {
                shift: true,
                ..KeyModifiers::NONE
            }
        );
    }

    #[test]
    fn only_keys_carry_a_kind() {
        // A paste, a mouse gesture and unmodelled bytes are not keys, and
        // saying "press" for them would invite a driver to route a paste
        // through the key path.
        assert_eq!(
            decode_all(b"\x1b[200~hi\x1b[201~")[0].key_kind,
            None,
            "a paste is not a key"
        );
        assert_eq!(decode_all(b"\x1b[<0;10;20M")[0].key_kind, None);
        assert_eq!(decode_all(b"\x1b[I")[0].key_kind, None);
    }

    #[test]
    fn ss3_sequences_carry_the_function_keys_and_application_mode_arrows() {
        assert_eq!(
            keys(b"\x1bOP"),
            vec![Key::new(KeyCode::F(1), KeyModifiers::NONE)]
        );
        assert_eq!(
            keys(b"\x1bOS"),
            vec![Key::new(KeyCode::F(4), KeyModifiers::NONE)]
        );
        assert_eq!(
            keys(b"\x1bOA"),
            vec![Key::new(KeyCode::Up, KeyModifiers::NONE)]
        );
    }

    #[test]
    fn a_bracketed_paste_arrives_as_one_event_with_its_body() {
        let events = decode_all(b"\x1b[200~hello\nworld\x1b[201~");
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].decoded,
            Decoded::Paste("hello\nworld".to_string())
        );
        assert_eq!(events[0].raw, "\x1b[200~hello\nworld\x1b[201~");
    }

    #[test]
    fn a_paste_body_that_looks_like_a_key_sequence_is_still_paste() {
        // The body is framed by `201~`, not by CSI final bytes, so an escape
        // inside it cannot be mistaken for a key.
        let events = decode_all(b"\x1b[200~\x1b[A\x1b[200~\x1b[201~");
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].decoded,
            Decoded::Paste("\x1b[A\x1b[200~".to_string())
        );
    }

    #[test]
    fn a_paste_that_arrives_in_pieces_is_still_one_event() {
        let mut decoder = InputDecoder::new();
        assert!(decoder.feed(b"\x1b[200~partial").is_empty());
        assert!(decoder.has_pending());
        let events = decoder.feed(b" more\x1b[201~");
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].decoded,
            Decoded::Paste("partial more".to_string())
        );
        assert!(!decoder.has_pending());
    }

    #[test]
    fn an_sgr_mouse_sequence_goes_through_the_existing_mouse_parser() {
        // Press, release and wheel, so the decoder is proven to agree with
        // the parser the crossterm path already used rather than inventing a
        // second button table.
        let press = decode_all(b"\x1b[<0;10;5M");
        assert!(matches!(
            press[0].decoded,
            Decoded::Event(InputEvent::MouseGesture(_))
        ));
        let release = decode_all(b"\x1b[<0;10;5m");
        assert!(matches!(
            release[0].decoded,
            Decoded::Event(InputEvent::MouseGesture(_))
        ));
        let wheel = decode_all(b"\x1b[<64;10;5M");
        assert!(matches!(
            wheel[0].decoded,
            Decoded::Event(InputEvent::Mouse { .. })
        ));
    }

    #[test]
    fn focus_reports_are_unknown_but_their_bytes_are_kept() {
        let events = decode_all(b"\x1b[I");
        assert_eq!(events[0].decoded, Decoded::Unknown);
        assert_eq!(events[0].raw, "\x1b[I");
    }

    #[test]
    fn an_incomplete_sequence_waits_for_the_rest_of_its_bytes() {
        let mut decoder = InputDecoder::new();
        assert!(decoder.feed(b"\x1b[").is_empty());
        assert!(decoder.feed(b"97;5").is_empty());
        let events = decoder.feed(b":3u");
        assert_eq!(events.len(), 1);
        assert!(is_key_release(&events[0].raw));
    }

    #[test]
    fn a_lone_escape_is_the_escape_key_once_the_read_flushes() {
        // A terminal that sends a bare ESC and waits sends exactly one byte.
        // Holding it forever would make Escape unusable, so `flush` — which
        // the driver calls when a poll times out — resolves it.
        let mut decoder = InputDecoder::new();
        assert!(decoder.feed(b"\x1b").is_empty());
        let events = decoder.flush();
        assert_eq!(
            keys_from(events.clone()),
            vec![Key::new(KeyCode::Esc, KeyModifiers::NONE)]
        );
        assert_eq!(events[0].raw, "\x1b");
    }

    #[test]
    fn the_first_of_two_escapes_is_a_key_and_the_second_waits() {
        // The first ESC cannot be a prefix of anything that follows it in the
        // same buffer, so it is a key. The second is genuinely ambiguous —
        // it is either a second Escape or the prefix of `ESC O x` — so it is
        // held until `flush` resolves it. Guessing here would turn a fast
        // `ESC ESC`-style chord into a wrong key.
        let mut decoder = InputDecoder::new();
        let events = decoder.feed(b"\x1b\x1b");
        assert_eq!(
            keys_from(events),
            vec![Key::new(KeyCode::Esc, KeyModifiers::NONE)],
        );
        assert!(decoder.has_pending());
        assert_eq!(
            keys_from(decoder.flush()),
            vec![Key::new(KeyCode::Esc, KeyModifiers::NONE)],
        );
    }

    #[test]
    fn alt_prefixes_a_key_rather_than_being_one() {
        assert_eq!(
            keys(b"\x1bx"),
            vec![Key::new(
                KeyCode::Char('x'),
                KeyModifiers {
                    alt: true,
                    ..KeyModifiers::NONE
                },
            )],
        );
        assert_eq!(raws(b"\x1bx"), vec!["\u{1b}x"]);
        assert_eq!(
            keys(b"\x1b\x7f"),
            vec![Key::new(
                KeyCode::Backspace,
                KeyModifiers {
                    alt: true,
                    ..KeyModifiers::NONE
                },
            )],
        );
        // Alt plus a multi-byte character is one event, not two.
        assert_eq!(
            keys(b"\x1b\xe4\xbd\xa0"),
            vec![Key::new(
                KeyCode::Char('你'),
                KeyModifiers {
                    alt: true,
                    ..KeyModifiers::NONE
                },
            )]
        );
    }

    #[test]
    fn a_whole_typed_line_decodes_to_one_key_per_character_in_order() {
        let events = decode_all("hi there".as_bytes());
        assert_eq!(events.len(), 8);
        assert_eq!(
            raws("hi there".as_bytes()),
            "hi there"
                .chars()
                .map(|c| c.to_string())
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn a_lone_escape_is_flushed_but_a_partial_sequence_is_left_alone() {
        let mut decoder = InputDecoder::new();

        // The Escape key, sent on its own and followed by silence.
        assert!(
            decoder.feed(b"\x1b").is_empty(),
            "one byte is not yet a decision"
        );
        let escape = decoder
            .flush_escape()
            .expect("a lone ESC is the Escape key");
        assert_eq!(escape.decoded, key(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(escape.raw, "\x1b");
        assert!(decoder.flush_escape().is_none(), "and it is consumed once");

        // Half of a CSI: two bytes, so not a bare Escape. Chopping it here
        // would turn `\x1b [` into Escape followed by a literal `[`.
        decoder.feed(b"\x1b[");
        assert!(decoder.flush_escape().is_none());
        assert_eq!(
            decoder.feed(b"A"),
            vec![DecodedEvent::of(
                key(KeyCode::Up, KeyModifiers::NONE),
                "\x1b[A".to_string()
            )]
        );
    }

    #[test]
    fn a_lone_escape_inside_a_paste_is_not_the_escape_key() {
        // The body of a bracketed paste is not a key sequence, and an ESC in
        // it is content the user pasted.
        let mut decoder = InputDecoder::new();
        assert!(decoder.feed(b"\x1b[200~").is_empty());
        assert!(decoder.flush_escape().is_none());
    }

    #[test]
    fn a_second_escape_inside_an_unfinished_sequence_does_not_wedge_the_stream() {
        // One stray byte must not park everything behind it.
        let mut decoder = InputDecoder::new();
        let events = decoder.feed(b"\x1b[1;\x1b[A");
        assert!(events.len() >= 2, "got {events:?}");
        assert_eq!(
            keys_from(decoder.feed(b"")),
            Vec::<Key>::new(),
            "the arrow that followed was already consumed",
        );
        // The tail is still readable.
        let events = decoder.feed(b"q");
        assert_eq!(
            keys_from(events),
            vec![Key::new(KeyCode::Char('q'), KeyModifiers::NONE)]
        );
    }

    #[test]
    fn every_decoded_event_carries_bytes_that_re_encode_to_what_was_sent() {
        // The load-bearing invariant: `raw` is the input, never a rebuild of
        // it. A rebuild is exactly what this module exists to stop doing.
        for bytes in [
            &b"\x1b[97;1:3u"[..],
            &b"\x1b[1;5D"[..],
            &b"\x1bOA"[..],
            &b"\x1bx"[..],
            &b"\x1b[200~pasted\x1b[201~"[..],
            &b"\x1b[<0;3;4M"[..],
            &b"\x1b[I"[..],
            &b"a"[..],
        ] {
            let events = decode_all(bytes);
            let joined: String = events.iter().map(|event| event.raw.as_str()).collect();
            assert_eq!(
                joined.as_bytes(),
                bytes,
                "the raw bytes must reassemble into the input",
            );
        }
    }
}
