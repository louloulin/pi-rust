//! Clipboard plumbing for the alternate-screen TUI.
//!
//! The [`App`](crate::App) owns no terminal handle: when copy-on-select
//! finishes a text selection it hands the text to the driver through
//! [`App::take_clipboard_request`](crate::App::take_clipboard_request),
//! and the driver decides how to put it on the system clipboard. This
//! module implements the default upstream uses — an OSC 52 write
//! (`packages/tui/src/tui-alt-screen.ts:1459`):
//!
//! ```text
//! ESC ] 52 ; c ; <base64 of the UTF-8 text> BEL
//! ```
//!
//! A host that has a native clipboard bridge can ignore this and copy the
//! text itself; upstream keeps the same seam through its injectable
//! `copySelection` callback
//! (`packages/tui/src/tui-alt-screen.ts:1449-1462`).
//!
//! OSC 52 is best-effort by design: terminals that route it to the system
//! clipboard (Kitty, iTerm2, Windows Terminal, WezTerm, tmux with
//! `set-clipboard on`, …) make it work, while others (notably macOS
//! Terminal.app) print "Copied!" but leave the clipboard untouched. That
//! is the same trade-off upstream documents, and why it lets hosts inject
//! their own implementation.

/// Base64 alphabet (RFC 4648 §4), the only encoding OSC 52 accepts.
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base64-encode `bytes` (RFC 4648, with `=` padding).
///
/// Hand-rolled rather than pulling in a base64 crate: the encoder is 15
/// lines, has no configuration surface, and avoids a dependency in a crate
/// whose other needs are all met by the standard library.
pub fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64[(triple >> 18) as usize & 0x3f] as char);
        out.push(BASE64[(triple >> 12) as usize & 0x3f] as char);
        if chunk.len() > 1 {
            out.push(BASE64[(triple >> 6) as usize & 0x3f] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64[triple as usize & 0x3f] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// The OSC 52 escape sequence that puts `text` on the system clipboard
/// (the `c` selection, i.e. the standard clipboard).
///
/// Non-ASCII text is UTF-8 encoded before base64, so emoji and CJK content
/// round-trips through terminals that support the sequence.
pub fn osc52_sequence(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes()))
}

/// Longest base64 payload an OSC 52 write will carry.
///
/// The limit is on the *encoded* length, matching upstream's
/// `MAX_OSC52_ENCODED_LENGTH` (`packages/coding-agent/src/utils/clipboard.ts:5`).
/// It is a payload limit rather than a text limit because the encoded form
/// is what crosses the wire: 100 KB of encoded text is ~75 KB of source.
pub const MAX_OSC52_ENCODED_LENGTH: usize = 100_000;

/// [`osc52_sequence`], but `None` when the payload is over
/// [`MAX_OSC52_ENCODED_LENGTH`].
///
/// The bounded form exists for the paths that have a fallback to fall back
/// *to* — `copyToClipboard` tries a platform tool first and only emits the
/// escape when that fails, so "too long to send" has to be a distinguishable
/// answer rather than a very large escape sequence. Terminals disagree about
/// how much they will buffer, and the ones that disagree badly tend to wedge
/// the whole TUI rather than drop the write.
///
/// [`osc52_sequence`] stays unbounded on purpose: it is what the App uses for
/// copy-on-select, where a truncated copy would be worse than a large one and
/// the selection is already in hand.
pub fn try_osc52_sequence(text: &str) -> Option<String> {
    if !osc52_fits(text) {
        return None;
    }
    Some(format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes())))
}

/// Whether [`try_osc52_sequence`] would accept `text`.
///
/// The check is arithmetic rather than an encode-and-measure: base64 emits
/// four characters per three input bytes, rounded up, so the length is known
/// from `text.len()` alone. That matters for the caller that has to *decide*
/// whether to offer the escape at all — it can rule a payload out without
/// allocating the megabyte it was about to rule out.
pub fn osc52_fits(text: &str) -> bool {
    text.len().div_ceil(3) * 4 <= MAX_OSC52_ENCODED_LENGTH
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        // RFC 4648 §10 test vectors, including all three padding cases.
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn base64_encodes_utf8_bytes_not_code_points() {
        // "你好" is 6 UTF-8 bytes → 8 base64 chars, no padding.
        assert_eq!(base64_encode("你好".as_bytes()), "5L2g5aW9");
        assert_eq!(base64_encode("🙂".as_bytes()), "8J+Zgg==");
    }

    #[test]
    fn osc52_wraps_the_base64_payload_in_the_escape_sequence() {
        assert_eq!(osc52_sequence("hi"), "\x1b]52;c;aGk=\x07");
    }

    #[test]
    fn the_bounded_form_agrees_with_the_unbounded_one_below_the_limit() {
        for text in ["", "hi", "\u{4f60}\u{597d}", &"a".repeat(1_000)] {
            assert_eq!(try_osc52_sequence(text), Some(osc52_sequence(text)));
        }
    }

    #[test]
    fn the_fit_check_agrees_with_the_bounded_form() {
        for text in ["", "a", "ab", "abc", "\u{4f60}\u{597d}"] {
            assert_eq!(osc52_fits(text), try_osc52_sequence(text).is_some());
        }
        for len in [0usize, 1, 2, 3, 4, 5, 74_997, 74_998, 75_000, 200_000] {
            let text = "a".repeat(len);
            assert_eq!(
                osc52_fits(&text),
                try_osc52_sequence(&text).is_some(),
                "disagreement at {len} bytes",
            );
        }
    }

    #[test]
    fn the_bounded_form_refuses_an_over_long_payload() {
        // 4 base64 chars per 3 bytes: this input encodes to well over the
        // limit, and "refused" has to be a distinguishable answer rather than
        // a very large escape sequence.
        let too_long = "a".repeat(MAX_OSC52_ENCODED_LENGTH);
        assert!(try_osc52_sequence(&too_long).is_none());
        // One character under the limit still goes through, so the boundary
        // is the limit itself and not something around it.
        let boundary = "a".repeat(MAX_OSC52_ENCODED_LENGTH / 4 * 3 - 3);
        assert!(try_osc52_sequence(&boundary).is_some());
    }
}
