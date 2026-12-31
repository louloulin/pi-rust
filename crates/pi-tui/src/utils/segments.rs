//! Column-accurate line segmenting for overlay compositing.
//!
//! Port of `extractAnsiCode` / `sliceWithWidth` / `extractSegments` /
//! `AnsiCodeTracker` from `packages/tui/src/utils.ts`. These are the
//! primitives [`crate::ts_compat::composite_tui_line`] needs to splice
//! an overlay line into a base line at a fixed column without losing
//! the base's SGR state or splitting a wide character.
//!
//! `util::slice_by_column` is deliberately *not* reused here: it
//! strips ANSI first and therefore cannot carry styling across the cut
//! the way overlay compositing requires.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// An escape sequence located at a byte offset: the code itself and
/// its total length in bytes (including the leading `ESC`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnsiCode<'a> {
    /// The sequence itself, including the leading `ESC`.
    pub code: &'a str,
    /// Total bytes consumed, so the caller can advance its cursor.
    pub length: usize,
}

/// Read the escape sequence starting at byte `pos`, or `None` if the
/// byte there is not `ESC` or the sequence is unterminated.
///
/// TS equivalent: `extractAnsiCode(str, pos)`.
pub fn extract_ansi_code(s: &str, pos: usize) -> Option<AnsiCode<'_>> {
    let bytes = s.as_bytes();
    if pos >= bytes.len() || bytes[pos] != 0x1b {
        return None;
    }
    let next = *bytes.get(pos + 1)?;

    let start = match next {
        // CSI: ESC [ ... <final byte in mGKHJ>
        b'[' => pos + 2,
        // OSC / APC: ESC ] or ESC _ ... BEL or ESC \
        b']' | b'_' => return osc_or_apc(s, pos),
        _ => return None,
    };

    let mut j = start;
    while j < bytes.len() && !CSI_FINALS.contains(&bytes[j]) {
        j += 1;
    }
    if j >= bytes.len() {
        return None;
    }
    Some(AnsiCode {
        code: &s[pos..j + 1],
        length: j + 1 - pos,
    })
}

const CSI_FINALS: &[u8] = b"mGKHJ";

fn osc_or_apc(s: &str, pos: usize) -> Option<AnsiCode<'_>> {
    let bytes = s.as_bytes();
    let mut j = pos + 2;
    while j < bytes.len() {
        if bytes[j] == 0x07 {
            return Some(AnsiCode {
                code: &s[pos..j + 1],
                length: j + 1 - pos,
            });
        }
        if bytes[j] == 0x1b && bytes.get(j + 1) == Some(&b'\\') {
            return Some(AnsiCode {
                code: &s[pos..j + 2],
                length: j + 2 - pos,
            });
        }
        j += 1;
    }
    None
}

/// An open OSC 8 hyperlink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveHyperlink {
    /// The `key=value` pairs before the url; kept so a replay is
    /// byte-identical to the original.
    pub params: String,
    /// The link target.
    pub url: String,
    /// `\x07` or `\x1b\\` — preserved verbatim because some terminals
    /// only make BEL-terminated links clickable.
    pub terminator: &'static str,
}

/// Parse an OSC 8 escape. Returns `None` when `code` is not OSC 8 at
/// all, and `Some(None)` when it is an OSC 8 *close* (empty url).
pub fn parse_osc8_hyperlink(code: &str) -> Option<Option<ActiveHyperlink>> {
    if !code.starts_with("\x1b]8;") {
        return None;
    }
    let body = if code.ends_with('\x07') {
        &code[4..code.len() - 1]
    } else {
        &code[4..code.len() - 2]
    };
    let (params, url) = body.split_once(';')?;
    if url.is_empty() {
        return Some(None);
    }
    Some(Some(ActiveHyperlink {
        params: params.to_string(),
        url: url.to_string(),
        terminator: if code.ends_with('\x07') {
            "\x07"
        } else {
            "\x1b\\"
        },
    }))
}

/// Render an open hyperlink back to its escape form.
pub fn format_osc8_hyperlink(h: &ActiveHyperlink) -> String {
    format!("\x1b]8;{};{}{}", h.params, h.url, h.terminator)
}

/// Tracks which SGR attributes and which hyperlink are in effect, so
/// styling from before an overlay can be re-opened on the text after
/// it.
///
/// TS equivalent: `AnsiCodeTracker`.
#[derive(Debug, Clone, Default)]
pub struct AnsiCodeTracker {
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    blink: bool,
    inverse: bool,
    hidden: bool,
    strikethrough: bool,
    fg_color: Option<String>,
    bg_color: Option<String>,
    hyperlink: Option<ActiveHyperlink>,
}

impl AnsiCodeTracker {
    /// A tracker with nothing active.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one escape sequence into the tracked state.
    pub fn process(&mut self, code: &str) {
        if let Some(link) = parse_osc8_hyperlink(code) {
            self.hyperlink = link;
            return;
        }
        let Some(params) = code
            .strip_prefix('\x1b')
            .and_then(|r| r.strip_prefix('['))
            .and_then(|r| r.strip_suffix('m'))
        else {
            return;
        };
        if params.is_empty() || params == "0" {
            self.reset_sgr();
            return;
        }
        let parts: Vec<&str> = params.split(';').collect();
        let mut i = 0;
        while i < parts.len() {
            let Ok(code) = parts[i].parse::<u16>() else {
                i += 1;
                continue;
            };
            // 38;5;N (256-colour) and 38;2;R;G;B (24-bit) consume more
            // than one parameter; store the whole group so it can be
            // replayed verbatim.
            if code == 38 || code == 48 {
                if parts.get(i + 1) == Some(&"5") && parts.get(i + 2).is_some() {
                    let color = format!("{};5;{}", parts[i], parts[i + 2]);
                    if code == 38 {
                        self.fg_color = Some(color);
                    } else {
                        self.bg_color = Some(color);
                    }
                    i += 3;
                    continue;
                }
                if parts.get(i + 1) == Some(&"2") && parts.get(i + 4).is_some() {
                    let color = format!(
                        "{};2;{};{};{}",
                        parts[i],
                        parts[i + 2],
                        parts[i + 3],
                        parts[i + 4]
                    );
                    if code == 38 {
                        self.fg_color = Some(color);
                    } else {
                        self.bg_color = Some(color);
                    }
                    i += 5;
                    continue;
                }
            }
            match code {
                1 => self.bold = true,
                2 => self.dim = true,
                3 => self.italic = true,
                4 => self.underline = true,
                5 => self.blink = true,
                7 => self.inverse = true,
                8 => self.hidden = true,
                9 => self.strikethrough = true,
                21 => self.bold = false,
                22 => {
                    self.bold = false;
                    self.dim = false;
                }
                23 => self.italic = false,
                24 => self.underline = false,
                25 => self.blink = false,
                27 => self.inverse = false,
                28 => self.hidden = false,
                29 => self.strikethrough = false,
                39 => self.fg_color = None,
                49 => self.bg_color = None,
                30..=37 | 90..=97 => self.fg_color = Some(code.to_string()),
                40..=47 | 100..=107 => self.bg_color = Some(code.to_string()),
                _ => {}
            }
            i += 1;
        }
    }

    /// SGR 0 clears attributes but leaves the hyperlink open, matching
    /// upstream: a reset in the middle of a link must not kill it.
    fn reset_sgr(&mut self) {
        self.bold = false;
        self.dim = false;
        self.italic = false;
        self.underline = false;
        self.blink = false;
        self.inverse = false;
        self.hidden = false;
        self.strikethrough = false;
        self.fg_color = None;
        self.bg_color = None;
    }

    /// Clear everything, hyperlink included, for reuse.
    pub fn clear(&mut self) {
        self.reset_sgr();
        self.hyperlink = None;
    }

    /// Replay the currently-active state as escape codes.
    pub fn active_codes(&self) -> String {
        let mut codes: Vec<String> = Vec::new();
        for (on, code) in [
            (self.bold, "1"),
            (self.dim, "2"),
            (self.italic, "3"),
            (self.underline, "4"),
            (self.blink, "5"),
            (self.inverse, "7"),
            (self.hidden, "8"),
            (self.strikethrough, "9"),
        ] {
            if on {
                codes.push(code.to_string());
            }
        }
        if let Some(fg) = &self.fg_color {
            codes.push(fg.clone());
        }
        if let Some(bg) = &self.bg_color {
            codes.push(bg.clone());
        }
        let mut out = if codes.is_empty() {
            String::new()
        } else {
            format!("\x1b[{}m", codes.join(";"))
        };
        if let Some(link) = &self.hyperlink {
            out.push_str(&format_osc8_hyperlink(link));
        }
        out
    }

    /// Whether any attribute or hyperlink is currently active.
    pub fn has_active_codes(&self) -> bool {
        self.bold
            || self.dim
            || self.italic
            || self.underline
            || self.blink
            || self.inverse
            || self.hidden
            || self.strikethrough
            || self.fg_color.is_some()
            || self.bg_color.is_some()
            || self.hyperlink.is_some()
    }
}

/// A slice of a line and the columns it actually occupies.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SlicedText {
    /// The extracted columns, with their escape codes.
    pub text: String,
    /// Columns `text` actually occupies — less than requested when a
    /// wide grapheme was dropped at the edge.
    pub width: usize,
}

/// Slice `[start_col, start_col + length)` of visible columns out of
/// `line`, keeping escape codes that fall inside the range and
/// re-emitting the ones that precede it so styling is not lost.
///
/// With `strict`, a wide grapheme that would straddle the right edge is
/// dropped rather than included.
///
/// TS equivalent: `sliceWithWidth`.
pub fn slice_with_width(line: &str, start_col: usize, length: usize, strict: bool) -> SlicedText {
    if length == 0 {
        return SlicedText::default();
    }
    let end_col = start_col + length;
    let mut result = String::new();
    let mut result_width = 0usize;
    let mut current_col = 0usize;
    let mut pending_ansi = String::new();
    let mut i = 0usize;

    while i < line.len() {
        if let Some(ansi) = extract_ansi_code(line, i) {
            if current_col >= start_col && current_col < end_col {
                result.push_str(ansi.code);
            } else if current_col < start_col {
                pending_ansi.push_str(ansi.code);
            }
            i += ansi.length;
            continue;
        }
        let text_end = run_end(line, i);
        for segment in line[i..text_end].graphemes(true) {
            let w = UnicodeWidthStr::width(segment);
            let in_range = current_col >= start_col && current_col < end_col;
            let fits = !strict || current_col + w <= end_col;
            if in_range && fits {
                result.push_str(&pending_ansi);
                pending_ansi.clear();
                result.push_str(segment);
                result_width += w;
            }
            current_col += w;
            if current_col >= end_col {
                break;
            }
        }
        i = text_end;
        if current_col >= end_col {
            break;
        }
    }
    SlicedText {
        text: result,
        width: result_width,
    }
}

/// The `before` and `after` halves of a line around a gap, extracted in
/// a single pass. `after` is prefixed with the styling that was active
/// at `after_start`, so it renders correctly in isolation.
///
/// TS equivalent: `extractSegments`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtractedSegments {
    /// Columns `[0, before_end)`, with their escape codes.
    pub before: String,
    /// Columns `before` occupies.
    pub before_width: usize,
    /// Columns `[after_start, after_start + after_len)`, prefixed with
    /// the styling that was active at `after_start`.
    pub after: String,
    /// Columns `after` occupies.
    pub after_width: usize,
}

/// Extract the columns before `before_end` and the columns in
/// `[after_start, after_start + after_len)` from one pass over `line`.
///
/// `strict_after` drops a wide grapheme that would straddle `after_end`.
pub fn extract_segments(
    line: &str,
    before_end: usize,
    after_start: usize,
    after_len: usize,
    strict_after: bool,
) -> ExtractedSegments {
    let mut out = ExtractedSegments::default();
    let mut current_col = 0usize;
    let mut pending_ansi_before = String::new();
    let mut after_started = false;
    let mut tracker = AnsiCodeTracker::new();
    let after_end = after_start + after_len;
    let stop_col = if after_len == 0 {
        before_end
    } else {
        after_end
    };

    let mut i = 0usize;
    while i < line.len() {
        if let Some(ansi) = extract_ansi_code(line, i) {
            tracker.process(ansi.code);
            if current_col < before_end {
                pending_ansi_before.push_str(ansi.code);
            } else if current_col >= after_start && current_col < after_end && after_started {
                out.after.push_str(ansi.code);
            }
            i += ansi.length;
            continue;
        }
        let text_end = run_end(line, i);
        for segment in line[i..text_end].graphemes(true) {
            let w = UnicodeWidthStr::width(segment);
            if current_col < before_end && current_col + w <= before_end {
                out.before.push_str(&pending_ansi_before);
                pending_ansi_before.clear();
                out.before.push_str(segment);
                out.before_width += w;
            } else if current_col >= after_start
                && current_col < after_end
                && (!strict_after || current_col + w <= after_end)
            {
                if !after_started {
                    out.after.push_str(&tracker.active_codes());
                    after_started = true;
                }
                out.after.push_str(segment);
                out.after_width += w;
            }
            current_col += w;
            if current_col >= stop_col {
                break;
            }
        }
        i = text_end;
        if current_col >= stop_col {
            break;
        }
    }
    out
}

/// End of the plain-text run starting at `i` (the next `ESC`, or EOF).
/// Guaranteed to be a char boundary because `ESC` is ASCII.
fn run_end(s: &str, i: usize) -> usize {
    let bytes = s.as_bytes();
    let mut j = i;
    while j < bytes.len() && bytes[j] != 0x1b {
        j += 1;
    }
    j
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_csi_osc_and_apc() {
        let s = "a\x1b[31mB\x1b]8;;http://x\x07C\x1b_Dpayload\x1b\\";
        let csi = extract_ansi_code(s, 1).unwrap();
        assert_eq!(csi.code, "\x1b[31m");
        assert_eq!(csi.length, 5);

        let osc = extract_ansi_code(s, s.find("\x1b]8;").unwrap()).unwrap();
        assert_eq!(osc.code, "\x1b]8;;http://x\x07");
        assert_eq!(osc.length, 14);

        // `ESC _ ... ESC \` (APC) is the cursor-marker carrier.
        let apc = extract_ansi_code(s, s.find("\x1b_").unwrap()).unwrap();
        assert_eq!(apc.code, "\x1b_Dpayload\x1b\\");
    }

    #[test]
    fn unterminated_sequences_are_not_escapes() {
        // A lone `ESC [` with no final byte, and an APC with neither
        // BEL nor ST, are both incomplete — consuming them would eat
        // printable text.
        assert!(extract_ansi_code("\x1b[", 0).is_none());
        assert!(extract_ansi_code("\x1b_Dpayload", 0).is_none());
        assert!(extract_ansi_code("plain", 0).is_none());
    }

    #[test]
    fn plain_byte_is_not_an_escape() {
        assert!(extract_ansi_code("hello", 1).is_none());
    }

    #[test]
    fn osc8_round_trips_its_terminator() {
        let link = parse_osc8_hyperlink("\x1b]8;;http://x\x07")
            .unwrap()
            .unwrap();
        assert_eq!(link.terminator, "\x07");
        assert_eq!(format_osc8_hyperlink(&link), "\x1b]8;;http://x\x07");
        assert!(parse_osc8_hyperlink("\x1b]8;;\x1b\\").unwrap().is_none());
    }

    #[test]
    fn tracker_replays_grouped_color_codes() {
        let mut t = AnsiCodeTracker::new();
        t.process("\x1b[1m");
        t.process("\x1b[38;5;240m");
        t.process("\x1b[48;2;1;2;3m");
        assert_eq!(t.active_codes(), "\x1b[1;38;5;240;48;2;1;2;3m");
        t.process("\x1b[22m");
        // Bold is gone; the colours are untouched. Asserting the exact
        // string avoids matching the `1` inside `48;2;1;2;3`.
        assert_eq!(t.active_codes(), "\x1b[38;5;240;48;2;1;2;3m");
    }

    #[test]
    fn sgr_reset_keeps_the_hyperlink_open() {
        let mut t = AnsiCodeTracker::new();
        t.process("\x1b[1m");
        t.process("\x1b]8;;http://x\x07");
        t.process("\x1b[0m");
        assert_eq!(t.active_codes(), "\x1b]8;;http://x\x07");
        t.clear();
        assert!(!t.has_active_codes());
    }

    #[test]
    fn slice_reports_the_width_it_actually_filled() {
        let s = "\x1b[31mhello\x1b[0m";
        let got = slice_with_width(s, 0, 3, true);
        assert_eq!(got.text, "\x1b[31mhel");
        assert_eq!(got.width, 3);
    }

    #[test]
    fn strict_slice_drops_a_wide_char_at_the_edge() {
        // Columns 0-1 are "日" (width 2); a length-1 strict slice has
        // no room for it.
        assert_eq!(slice_with_width("日x", 0, 1, true).text, "");
        assert_eq!(slice_with_width("日x", 0, 1, false).text, "日");
    }

    #[test]
    fn segments_reopen_styling_on_the_after_half() {
        let s = "\x1b[31mab\x1b[32mcd";
        let seg = extract_segments(s, 2, 2, 2, true);
        assert_eq!(seg.before, "\x1b[31mab");
        assert_eq!(seg.before_width, 2);
        // Foreground is one slot, so the 32 that lands at the boundary
        // replaces the 31 — exactly what the terminal would render.
        assert_eq!(seg.after, "\x1b[32mcd");
        assert_eq!(seg.after_width, 2);
    }

    #[test]
    fn after_inherits_attributes_the_overlay_does_not_overwrite() {
        // Bold survives the boundary; only the colour is replaced.
        let s = "\x1b[1;31mab\x1b[32mcd";
        let seg = extract_segments(s, 2, 2, 2, true);
        assert_eq!(seg.before, "\x1b[1;31mab");
        assert_eq!(seg.after, "\x1b[1;32mcd");
    }

    #[test]
    fn after_inherits_style_but_not_content() {
        let s = "\x1b[1mabcdef";
        let seg = extract_segments(s, 3, 3, 3, true);
        assert_eq!(seg.before, "\x1b[1mabc");
        assert_eq!(seg.after, "\x1b[1mdef");
    }
}
