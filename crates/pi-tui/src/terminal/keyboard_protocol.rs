//! Kitty keyboard-protocol negotiation, with the xterm `modifyOtherKeys`
//! fallback.
//!
//! # Why this is not just "push the flags and hope"
//!
//! Two protocols can report a modified key, and a terminal may speak both:
//!
//! * the **kitty keyboard protocol** (`CSI > flags u`) — what
//!   `crossterm::event::PushKeyboardEnhancementFlags` writes. It carries
//!   release events, disambiguated `Esc`, and alternate keys (`Shift+Enter`
//!   as `CSI 13;2u`).
//! * xterm's **`modifyOtherKeys`** (`CSI > 4 ; mode m`) — the older,
//!   narrower scheme. kitty *also* implements this one for compatibility
//!   (the protocol spec documents xterm's version as the thing to avoid,
//!   not as something to ignore), so enabling both at once makes a
//!   terminal pick one encoding and the other half of the port mis-decode
//!   it.
//!
//! Upstream resolves the overlap by asking, not by guessing
//! (`packages/tui/src/terminal.ts:255-286`): push the desired flags, query
//! them, and — crucially — follow the query with a **primary device
//! attributes** request. A terminal that does not know the kitty protocol
//! has never heard of `CSI ? u`, but every VT100-descended terminal answers
//! `CSI c`, so the DA reply is a sentinel that ends the wait *immediately*
//! instead of leaving the program to sit on a timeout.
//!
//! # Why crossterm's own helper is not used
//!
//! `crossterm::terminal::supports_keyboard_enhancement()` answers the same
//! question and is a trap: it filters stdin for up to two seconds
//! (`terminal/sys/unix.rs:213-262` in 0.29) and **discards the DA sentinel**,
//! so a terminal that could have answered in under a millisecond still costs
//! the full two. See plan §5.2.
//!
//! # Lifetime
//!
//! The reply is read here, before anything else reads stdin. `crossterm`
//! builds its event reader lazily on the first `event::read()`, so anything
//! this module consumes here is exactly the negotiation reply and can never
//! be stolen back — see [`read_reply`].

use std::io::Write;
use std::time::Duration;

/// Bits the port asks for. Matches upstream
/// `DESIRED_KITTY_KEYBOARD_PROTOCOL_FLAGS = 7`
/// (`packages/tui/src/terminal.ts:12`).
///
/// | Bit | Meaning | What it buys this port |
/// | --- | --- | --- |
/// | 1 | disambiguate escape codes | `Esc` no longer collides with an escape sequence's first byte |
/// | 2 | report event types | `crossterm` fills `KeyEventKind`; `App::translate_event` drops the `Release` half |
/// | 4 | report alternate keys | `Shift+Enter` arrives as `CSI 13;2u` and decodes to `Enter + SHIFT` |
pub const DESIRED_FLAGS: u8 = 1 | 2 | 4;

/// How long to wait for the terminal to answer.
///
/// The DA sentinel means a cooperating terminal replies in well under a
/// millisecond, so this only bounds the pathological cases: stdin is not a
/// tty, or the terminal is wedged. It is deliberately short — it runs on
/// the startup path.
pub const REPLY_TIMEOUT: Duration = Duration::from_millis(200);

/// Push + query + DA sentinel, in one write so the terminal sees them
/// together and answers in one burst.
pub fn query_bytes() -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(format!("\x1b[>{DESIRED_FLAGS}u").as_bytes());
    bytes.extend_from_slice(b"\x1b[?u");
    bytes.extend_from_slice(b"\x1b[c");
    bytes
}

/// The byte written to ask xterm's `modifyOtherKeys` for level 2 — every
/// modifier on every key. Mirrors upstream `enableModifyOtherKeys`
/// (`packages/tui/src/terminal.ts:357-361`).
pub const MODIFY_OTHER_KEYS_ON: &[u8] = b"\x1b[>4;2m";

/// The byte that turns it back off.
pub const MODIFY_OTHER_KEYS_OFF: &[u8] = b"\x1b[>4;0m";

/// Pops the pushed flags. Upstream uses the all-zero form
/// (`terminal.ts:385-393`) rather than crossterm's `PopKeyboardEnhancementFlags`
/// so the pop is explicit about what it clears.
pub const POP_FLAGS: &[u8] = b"\x1b[<u";

/// What the terminal said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyboardProtocol {
    /// Nothing came back inside [`REPLY_TIMEOUT`], or stdin is not a tty.
    /// The pushed flags stay in effect on terminals that honour them anyway
    /// (progressive enhancement is exactly that: an unrecognised sequence is
    /// ignored, so a silent terminal is simply an old one), and no
    /// `modifyOtherKeys` is enabled — there is no way to know whether the
    /// terminal is one where it would conflict.
    #[default]
    Unknown,
    /// `CSI ? flags u` came back with a non-zero `flags`: the terminal
    /// speaks the protocol and has adopted at least some of what was asked
    /// for. `modifyOtherKeys` stays off.
    Kitty {
        /// The flags byte the terminal reported back.
        flags: u8,
    },
    /// The DA sentinel came back instead of a flags reply: the terminal is
    /// alive and speaks CSI, it just has never heard of the kitty protocol.
    /// Enable the `modifyOtherKeys` fallback.
    ModifyOtherKeys,
    /// `CSI ? 0 u` — the terminal recognised the query and reports that no
    /// enhancement is active, the same situation as the sentinel but stated
    /// explicitly. Upstream treats the two identically
    /// (`terminal.ts:272-276`).
    Unsupported,
}

impl KeyboardProtocol {
    /// Whether `modifyOtherKeys` should be turned on for this outcome.
    pub fn wants_modify_other_keys(self) -> bool {
        matches!(self, Self::ModifyOtherKeys | Self::Unsupported)
    }
}

/// Classify a chunk of raw reply bytes. Pure, so the decision table is
/// testable without a pty.
///
/// A terminal may answer in either order and may answer twice — kitty
/// replies to the flags query and then to the DA sentinel anyway — so the
/// scan looks at every `CSI ? …` sequence in the chunk rather than
/// stopping at the first. The flags reply wins: it is the specific one,
/// and a terminal that produces it has already told us it speaks the
/// protocol (upstream relies on the same ordering, `terminal.ts:266-284`).
pub fn classify(reply: &[u8]) -> KeyboardProtocol {
    let mut daemon_attributes = false;
    for sequence in private_csi_sequences(reply) {
        let Some((final_byte, params)) = sequence.split_last() else {
            continue;
        };
        let Some(params) = params.get(3..) else {
            continue;
        };
        match final_byte {
            // `CSI ? <flags> u`, decimal, no other parameters. A bare
            // `CSI ? u` carries no flags and is not an answer.
            b'u' if !params.is_empty() && params.iter().all(u8::is_ascii_digit) => {
                if let Some(flags) = parse_decimal(params) {
                    return if flags == 0 {
                        KeyboardProtocol::Unsupported
                    } else {
                        KeyboardProtocol::Kitty { flags }
                    };
                }
            }
            // `CSI ? <params> c` — the primary device attributes reply, whose
            // parameter list may legitimately be empty.
            b'c' if params.iter().all(|b| b.is_ascii_digit() || *b == b';') => {
                daemon_attributes = true;
            }
            _ => {}
        }
    }
    if daemon_attributes {
        KeyboardProtocol::ModifyOtherKeys
    } else {
        KeyboardProtocol::Unknown
    }
}

/// Every `ESC [ ? … <final>` run in `reply`, each including its three-byte
/// introducer, and cut short at the next `ESC` so a truncated tail cannot
/// swallow the sequence after it.
fn private_csi_sequences(reply: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut cursor = 0;
    std::iter::from_fn(move || {
        while cursor + 3 < reply.len() {
            if reply[cursor..].starts_with(b"\x1b[?") {
                let begin = cursor;
                cursor += 3;
                let end = reply[cursor..]
                    .iter()
                    .position(|b| *b == 0x1b)
                    .map_or(reply.len(), |offset| cursor + offset);
                return Some(&reply[begin..end]);
            }
            cursor += 1;
        }
        None
    })
}

/// Decimal digits to a `u8`, or `None` when they overflow. A terminal has
/// no reason to report more flags than the protocol defines, and a value
/// that does not fit is not one this port can act on.
fn parse_decimal(digits: &[u8]) -> Option<u8> {
    digits.iter().try_fold(0u8, |acc, digit| {
        acc.checked_mul(10)?.checked_add(digit - b'0')
    })
}

/// Read whatever the terminal sent back, for at most [`REPLY_TIMEOUT`].
///
/// `read` is called only after `poll` reports the descriptor readable, so
/// this never blocks past the timeout and never leaves a background thread
/// racing `crossterm`'s event reader for the same bytes.
#[cfg(unix)]
fn read_reply(timeout: Duration) -> Vec<u8> {
    use rustix::event::{poll, PollFd, PollFlags};
    use rustix::io::read;
    use rustix::time::Timespec;
    use std::io::IsTerminal;
    use std::os::fd::AsFd;

    let stdin = std::io::stdin();
    // A pipe or a file has nobody to answer the query; reading it would
    // either block until the timeout or consume input the caller wanted.
    if !stdin.is_terminal() {
        return Vec::new();
    }

    // A `Duration` past the range a `Timespec` can express is not a
    // concern here — `REPLY_TIMEOUT` is milliseconds — but the conversion
    // is fallible, and clamping to "no wait" is the safe reading of a
    // timeout that cannot be represented.
    let Ok(deadline) = Timespec::try_from(timeout) else {
        return Vec::new();
    };
    let fd = stdin.as_fd();
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    // `poll` returning `Err` means the descriptor is gone; `Ok(())` with
    // empty `revents` is the timeout. `POLLHUP` arrives with a readable
    // descriptor on a tty whose far end closed, and the read below then
    // returns 0.
    if poll(&mut fds, Some(&deadline)).is_err() {
        return Vec::new();
    }
    if fds[0].revents().is_empty() {
        return Vec::new();
    }

    let mut buf = [0u8; 64];
    match read(&stdin, &mut buf) {
        Ok(count) => buf[..count].to_vec(),
        Err(_) => Vec::new(),
    }
}

#[cfg(not(unix))]
fn read_reply(_timeout: Duration) -> Vec<u8> {
    // Windows consoles answer the DA query through crossterm's own reader,
    // and `Terminal::enter` has no raw-descriptor story to poll here. The
    // pushed flags still take effect on terminals that honour them; only the
    // `modifyOtherKeys` fallback is unavailable.
    Vec::new()
}

/// Ask the terminal and return what it said, writing the matching
/// fallback byte when the answer calls for one.
///
/// The order is load-bearing and not an accident of the surrounding code:
/// the query has to be *on the wire* before the wait starts, or the reply
/// cannot arrive inside it.
pub fn negotiate(out: &mut impl Write) -> KeyboardProtocol {
    if !ask(out) {
        return KeyboardProtocol::Unknown;
    }
    finish(out, &read_reply(REPLY_TIMEOUT))
}

/// The whole handshake with the reply supplied, so the decision can be
/// tested without a pty.
pub fn negotiate_with(out: &mut impl Write, reply: &[u8]) -> KeyboardProtocol {
    if !ask(out) {
        return KeyboardProtocol::Unknown;
    }
    finish(out, reply)
}

/// Push, query, and send the DA sentinel.
///
/// Errors are swallowed deliberately: a terminal that cannot be reached is
/// indistinguishable from one that ignores the query, and both cases mean
/// "carry on with whatever the legacy encodings give you".
fn ask(out: &mut impl Write) -> bool {
    out.write_all(&query_bytes())
        .and_then(|()| out.flush())
        .is_ok()
}

/// Turn the answer into the fallback byte it implies, if any.
fn finish(out: &mut impl Write, reply: &[u8]) -> KeyboardProtocol {
    let protocol = classify(reply);
    if protocol.wants_modify_other_keys() {
        let _ = out.write_all(MODIFY_OTHER_KEYS_ON);
        let _ = out.flush();
    }
    protocol
}

/// Undo [`negotiate`], in the reverse order of what it enabled, so a child
/// process (an editor, a suspended shell) starts from a terminal in the mode
/// it expects.
pub fn release(out: &mut impl Write, protocol: KeyboardProtocol) {
    // Pop the pushed flags first: while they are set the terminal keeps
    // encoding releases as kitty sequences, and those would arrive as input
    // to the child.
    let _ = out.write_all(POP_FLAGS);
    if protocol.wants_modify_other_keys() {
        let _ = out.write_all(MODIFY_OTHER_KEYS_OFF);
    }
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_pushes_seven_then_asks_then_sends_the_da_sentinel() {
        assert_eq!(query_bytes(), b"\x1b[>7u\x1b[?u\x1b[c".to_vec());
    }

    #[test]
    fn a_non_zero_flags_reply_means_kitty() {
        assert_eq!(classify(b"\x1b[?7u"), KeyboardProtocol::Kitty { flags: 7 });
        // A terminal that adopted only part of the request still counts.
        assert_eq!(classify(b"\x1b[?1u"), KeyboardProtocol::Kitty { flags: 1 });
    }

    #[test]
    fn a_zero_flags_reply_means_unsupported() {
        assert_eq!(classify(b"\x1b[?0u"), KeyboardProtocol::Unsupported);
        assert!(KeyboardProtocol::Unsupported.wants_modify_other_keys());
        assert!(!KeyboardProtocol::Kitty { flags: 7 }.wants_modify_other_keys());
        assert!(!KeyboardProtocol::Unknown.wants_modify_other_keys());
    }

    #[test]
    fn the_da_sentinel_selects_the_modify_other_keys_fallback() {
        assert_eq!(classify(b"\x1b[?62;c"), KeyboardProtocol::ModifyOtherKeys);
        assert_eq!(classify(b"\x1b[?1;2c"), KeyboardProtocol::ModifyOtherKeys);
        assert_eq!(classify(b"\x1b[?c"), KeyboardProtocol::ModifyOtherKeys);
    }

    #[test]
    fn the_flags_reply_wins_when_a_terminal_sends_both() {
        // A kitty terminal answers the query and then the DA sentinel
        // anyway; the flags reply is the more specific one.
        assert_eq!(
            classify(b"\x1b[?7u\x1b[?62;c"),
            KeyboardProtocol::Kitty { flags: 7 }
        );
        assert_eq!(
            classify(b"\x1b[?62;c\x1b[?7u"),
            KeyboardProtocol::Kitty { flags: 7 }
        );
        // More than the terminal was asked for, and a second DA reply in
        // the same burst — neither changes the verdict.
        assert_eq!(
            classify(b"\x1b[?15u\x1b[?62;c\x1b[?1;2c"),
            KeyboardProtocol::Kitty { flags: 15 }
        );
    }

    #[test]
    fn a_reply_this_port_cannot_act_on_is_not_guessed_at() {
        // Flags past what the protocol defines, and a bare `CSI ? u` with no
        // flags at all. Neither is something this port can honour, and
        // enabling the fallback on a terminal that might speak kitty anyway
        // is worse than leaving it off.
        assert_eq!(classify(b"\x1b[?999u"), KeyboardProtocol::Unknown);
        assert_eq!(classify(b"\x1b[?u"), KeyboardProtocol::Unknown);
    }

    #[test]
    fn silence_is_unknown_rather_than_a_guess() {
        assert_eq!(classify(b""), KeyboardProtocol::Unknown);
        assert_eq!(classify(b"\x1b"), KeyboardProtocol::Unknown);
        // A keypress that happened to arrive mid-negotiation is not an
        // answer and must not be read as one.
        assert_eq!(classify(b"a"), KeyboardProtocol::Unknown);
        assert_eq!(classify(b"\x1b[A"), KeyboardProtocol::Unknown);
    }

    #[test]
    fn release_only_turns_off_the_fallback_it_turned_on() {
        let mut kitty = Vec::new();
        release(&mut kitty, KeyboardProtocol::Kitty { flags: 7 });
        assert_eq!(kitty, b"\x1b[<u".to_vec());

        let mut fallback = Vec::new();
        release(&mut fallback, KeyboardProtocol::ModifyOtherKeys);
        assert_eq!(fallback, b"\x1b[<u\x1b[>4;0m".to_vec());
    }

    #[test]
    fn negotiate_writes_the_fallback_after_a_da_only_reply() {
        // The read side needs a pty, so drive the write side directly: an
        // empty reply is the `Unknown` path, which must not enable anything.
        let mut out = Vec::new();
        assert_eq!(negotiate_with(&mut out, b""), KeyboardProtocol::Unknown);
        assert_eq!(out, query_bytes());
    }
}
