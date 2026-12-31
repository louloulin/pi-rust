//! Terminal escape sequences: where one starts, where it ends, and what it
//! means.
//!
//! Everything in the `pi-tui` text surface has to answer "is this byte
//! visible?" before it can answer "how wide is it?" or "where do I break?",
//! so this module is the bottom of the stack: [`width`], [`truncate`] and
//! [`wrap`] all come here, and nothing here knows about any of them.
//!
//! # One scanner, and it is upstream's narrow one
//!
//! [`extract_ansi_code`] is the only grammar in this module, and
//! [`strip_terminal_sequences`] is a loop over it. An earlier version kept a
//! second, wider scanner on the theory that stripping should drop everything a
//! terminal could act on. The differential gate killed that: upstream's
//! `stripTerminalSequences` (`packages/tui/src/utils.ts:298`) calls
//! `extractAnsiCode` (`utils.ts:406`) and nothing else, so its answer for
//! `"a\x1b[b"` is `"a\x1b[b"` — the narrow grammar does not recognise a CSI
//! without a final byte in `m G K H J`, and what it does not recognise stays
//! *visible*. Being more correct than upstream here is a compatibility bug,
//! because `visibleWidth` is a public SDK export and an extension can observe
//! the difference.
//!
//! The narrowness is load-bearing in three places, so it is stated rather than
//! left as an accident:
//!
//! | input | stripped to | because |
//! |---|---|---|
//! | `a ESC [ b` | `a ESC [ b` | `b` is not a final byte this grammar knows |
//! | `a ESC [ 1;2` | `a ESC [ 1;2` | unterminated, so not a sequence at all |
//! | `C1 9B 1 m bold` | unchanged | the 8-bit CSI is not a spelling upstream has |
//!
//! The one place that *is* wider is [`utf8_step`], and it is not a grammar: it
//! is how a byte-indexed scan advances over text it is keeping.

/// Remove ANSI, OSC and APC control sequences, preserving visible text.
///
/// The same loop upstream runs: at every position ask [`extract_ansi_code`]
/// whether a sequence starts here, skip it if so, and otherwise copy one code
/// point. Copying a whole code point rather than one byte is the only place
/// this differs textually from upstream, which copies one UTF-16 unit and gets
/// the same string back.
///
/// The early return is upstream's too (`if (!str.includes("\x1b")) return str`)
/// and is the common case for extension code measuring plain text.
pub fn strip_terminal_sequences(text: &str) -> String {
    if !text.contains('\u{1b}') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        match extract_ansi_code(text, index) {
            Some((_, length)) => index += length,
            None => {
                let step = utf8_step(text.as_bytes()[index]);
                out.push_str(&text[index..index + step]);
                index += step;
            }
        }
    }
    out
}

/// The byte length of the UTF-8 sequence starting with `byte`.
///
/// The table is the four cases UTF-8 actually has; the fifth (a lead byte
/// above `0xF4`) cannot occur in a `&str`, so treating it as one byte is a
/// decision about an unreachable input rather than a silent wrong answer.
pub(crate) fn utf8_step(byte: u8) -> usize {
    match byte {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

/// The escape sequence starting at `index`, as `(code, length)`.
///
/// The grammar, ported from `packages/tui/src/utils.ts:406` case for case.
///
/// A CSI counts only when it ends in `m`, `G`, `K`, `H` or `J`, so a sequence
/// the terminal would not act on is *not* swallowed and stays visible. It is
/// also the reason this returns `None` for an unterminated introducer — an
/// `ESC [` with no final byte is not a sequence, and treating it as one would
/// delete the rest of the line. `None` at a non-`ESC` position is the ordinary
/// "this is text" answer, not an error.
pub(crate) fn extract_ansi_code(text: &str, index: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(index) != Some(&0x1B) {
        return None;
    }
    match bytes.get(index + 1) {
        Some(b'[') => {
            let mut at = index + 2;
            while at < bytes.len() && !matches!(bytes[at], b'm' | b'G' | b'K' | b'H' | b'J') {
                at += 1;
            }
            (at < bytes.len()).then(|| (&text[index..at + 1], at + 1 - index))
        }
        // OSC and APC share a shape: a body ended by BEL or ST.
        Some(b']' | b'_') => {
            let mut at = index + 2;
            while at < bytes.len() {
                if bytes[at] == 0x07 {
                    return Some((&text[index..at + 1], at + 1 - index));
                }
                if bytes[at] == 0x1B && bytes.get(at + 1) == Some(&b'\\') {
                    return Some((&text[index..at + 2], at + 2 - index));
                }
                at += 1;
            }
            None
        }
        _ => None,
    }
}

/// An OSC 8 hyperlink, as [`parse_osc8_link`] returns it.
///
/// The `params` and the terminator are both kept because both are load-bearing
/// and neither is recoverable from the URL alone:
///
/// * the terminator decides how a continuation line re-opens the link. Some
///   terminals only make BEL-terminated links clickable, and pi's own OAuth
///   login URLs use BEL, so re-opening a wrapped line with `ESC \\` would make
///   only the first physical line clickable;
/// * `params` (`id=…`) is echoed back verbatim on re-open, which is what makes
///   the re-opened link the *same* link rather than a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Osc8Link<'a> {
    pub(crate) params: &'a str,
    pub(crate) url: &'a str,
    pub(crate) terminator: &'static str,
}

/// The OSC 8 hyperlink a code carries, as a three-way answer.
///
/// * `None` — not an OSC 8 at all, so the caller's state is left alone. This
///   is why the split is three-way and not `Option<Osc8Link>`: a window-title
///   OSC and a malformed OSC 8 must both be no-ops, not "close the link".
/// * `Some(None)` — a close (`ESC ] 8 ; ;`), which clears the state.
/// * `Some(Some(link))` — an open, which replaces the state.
pub(crate) fn parse_osc8_link(code: &str) -> Option<Option<Osc8Link<'_>>> {
    let body = code.strip_prefix("\u{1b}]8;")?;
    let (body, terminator) = if let Some(body) = body.strip_suffix('\u{7}') {
        (body, "\u{7}")
    } else if let Some(body) = body.strip_suffix("\u{1b}\\") {
        (body, "\u{1b}\\")
    } else {
        // No terminator: the code is a truncated OSC, not a hyperlink.
        return None;
    };
    let (params, url) = body.split_once(';')?;
    if url.is_empty() {
        return Some(None);
    }
    Some(Some(Osc8Link {
        params,
        url,
        terminator,
    }))
}

/// The code that re-opens `link`, byte for byte as it was written.
pub(crate) fn format_osc8_link(link: &Osc8Link<'_>) -> String {
    format!("\u{1b}]8;{};{}{}", link.params, link.url, link.terminator)
}

/// The code that closes a hyperlink with the terminator it was opened with.
pub(crate) fn format_osc8_close(terminator: &str) -> String {
    format!("\u{1b}]8;;{terminator}")
}
