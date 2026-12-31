//! Cutting a styled string to a column budget without breaking it.
//!
//! [`truncate_to_width`] is a port of upstream `truncateToWidth`
//! (`packages/tui/src/utils.ts:1064`), and the reason it needs its own module
//! rather than living in [`super::wrap`] is that its central idea is the
//! opposite of wrapping's. Wrapping asks "what is still active at this point?"
//! and re-opens it on the next line. Truncation asks "what was active before
//! the cut?" and *discards* everything after it, because a truncated string
//! with a hole in the middle is not a prefix of anything.
//!
//! That is why this module reaches for [`extract_ansi_code`]
//! and not for the tracker in [`super::wrap`]: the tracker's whole job is to
//! carry state forward, and here the state is being thrown away on purpose.

use super::escape::{extract_ansi_code, format_osc8_close, parse_osc8_link, utf8_step, Osc8Link};
use super::width::{
    grapheme_clusters, grapheme_width, is_printable_ascii, visible_width, TAB_WIDTH,
};

/// Cut `text` to `max_width` columns, marking the cut with `ellipsis`.
///
/// This is upstream `truncateToWidth` (`packages/tui/src/utils.ts`) rather
/// than the prelude's simplification of it, and the difference is visible
/// whenever the text carries styling:
///
/// * escape sequences are **held, not measured** — a colour set before the
///   cut point is re-emitted before the first kept glyph, and a colour set
///   after it is dropped, so the kept prefix does not inherit the styling of
///   the part that was cut away;
/// * a tab is kept as a tab and costs three columns, rather than being
///   re-expanded to spaces;
/// * the result is closed with `ESC [ 0 m` and, if the prefix opened an OSC 8
///   hyperlink, the matching `ESC ] 8 ; ;` close, because a truncated string
///   that leaves either open paints the rest of the terminal.
///
/// `max_width` is a cell count, so `truncate_to_width("中文", 3, "…", false)`
/// is `"中…"` where a character count would have kept both and overflowed.
pub fn truncate_to_width(text: &str, max_width: usize, ellipsis: &str, pad: bool) -> String {
    if max_width == 0 {
        return String::new();
    }
    if text.is_empty() {
        return pad_justify("", 0, max_width, pad);
    }

    let ellipsis_width = visible_width(ellipsis);
    if ellipsis_width >= max_width {
        let text_width = visible_width(text);
        if text_width <= max_width {
            return pad_justify(text, text_width, max_width, pad);
        }
        // The ellipsis cannot be shown whole, so the budget goes to a clipped
        // one instead of to text.
        let (clipped, clipped_width) = truncate_fragment(ellipsis, max_width);
        if clipped_width == 0 {
            return pad_justify("", 0, max_width, pad);
        }
        return finalize_truncated("", 0, &clipped, clipped_width, max_width, pad);
    }

    if is_printable_ascii(text) {
        let length = text.len().min(max_width);
        if length == text.len() {
            return pad_justify(text, text.len(), max_width, pad);
        }
        let target = max_width - ellipsis_width;
        return finalize_truncated(
            &text[..target],
            target,
            ellipsis,
            ellipsis_width,
            max_width,
            pad,
        );
    }

    let target = max_width - ellipsis_width;
    let mut result = String::new();
    let mut pending_ansi = String::new();
    let mut kept_width = 0;
    let mut visible_so_far = 0;
    // Once one cluster does not fit, nothing after it is kept: a truncated
    // string with a hole in the middle is not a prefix, and rendering one
    // would put the tail's text where the head's styling is still active.
    let mut keep_prefix = true;
    let mut overflowed = false;
    let has_ansi = text.as_bytes().contains(&0x1B);
    let has_tabs = text.contains('\t');
    // Whether the scan reached the end of the input. A string that fits needs
    // this rather than a width comparison, because the two answers differ for
    // text whose escapes are held: the escapes are not in `visible_so_far`,
    // so "it fits" is not the same question as "we looked at all of it".
    let mut exhausted;

    if !has_ansi && !has_tabs {
        exhausted = true;
        for cluster in grapheme_clusters(text) {
            let width = grapheme_width(cluster);
            if keep_prefix && kept_width + width <= target {
                result.push_str(cluster);
                kept_width += width;
            } else {
                keep_prefix = false;
            }
            visible_so_far += width;
            if visible_so_far > max_width {
                overflowed = true;
                exhausted = false;
                break;
            }
        }
    } else {
        let bytes = text.as_bytes();
        let mut index = 0;
        'outer: while index < bytes.len() {
            if let Some((code, length)) = extract_ansi_code(text, index) {
                pending_ansi.push_str(code);
                index += length;
                continue;
            }
            if bytes[index] == b'\t' {
                if keep_prefix && kept_width + TAB_WIDTH <= target {
                    result.push_str(&pending_ansi);
                    pending_ansi.clear();
                    result.push('\t');
                    kept_width += TAB_WIDTH;
                } else {
                    keep_prefix = false;
                    pending_ansi.clear();
                }
                visible_so_far += TAB_WIDTH;
                if visible_so_far > max_width {
                    overflowed = true;
                    break 'outer;
                }
                index += 1;
                continue;
            }
            // One run of ordinary text, so an escape inside the run is not
            // re-scanned per cluster.
            let mut end = index;
            while end < bytes.len() && bytes[end] != b'\t' {
                if extract_ansi_code(text, end).is_some() {
                    break;
                }
                end += utf8_step(bytes[end]);
            }
            for cluster in grapheme_clusters(&text[index..end]) {
                let width = grapheme_width(cluster);
                if keep_prefix && kept_width + width <= target {
                    result.push_str(&pending_ansi);
                    pending_ansi.clear();
                    result.push_str(cluster);
                    kept_width += width;
                } else {
                    keep_prefix = false;
                    pending_ansi.clear();
                }
                visible_so_far += width;
                if visible_so_far > max_width {
                    overflowed = true;
                    break 'outer;
                }
            }
            index = end;
        }
        exhausted = index >= bytes.len() && !overflowed;
    }

    // Nothing overflowed and the whole input was walked, so nothing was cut
    // and `pad` is the only difference between the input and the answer.
    if !overflowed && exhausted {
        return pad_justify(text, visible_so_far, max_width, pad);
    }
    finalize_truncated(
        &result,
        kept_width,
        ellipsis,
        ellipsis_width,
        max_width,
        pad,
    )
}

/// `pad ? text + padding : text`, with the padding left-aligned.
fn pad_justify(text: &str, width: usize, max_width: usize, pad: bool) -> String {
    if !pad || width >= max_width {
        return text.to_string();
    }
    format!("{text}{}", " ".repeat(max_width - width))
}

/// Close a truncated string: the hyperlink it left open, a reset, the
/// ellipsis, and a reset for the ellipsis itself.
fn finalize_truncated(
    prefix: &str,
    prefix_width: usize,
    ellipsis: &str,
    ellipsis_width: usize,
    max_width: usize,
    pad: bool,
) -> String {
    const RESET: &str = "\u{1b}[0m";
    let close = active_osc8_close(prefix);
    let mut result = if ellipsis.is_empty() {
        format!("{prefix}{close}{RESET}")
    } else {
        format!("{prefix}{close}{RESET}{ellipsis}{RESET}")
    };
    let used = prefix_width + ellipsis_width;
    if pad && used < max_width {
        result.push_str(&" ".repeat(max_width - used));
    }
    result
}

/// Cut one fragment to `max_width`, returning the text and the width it
/// actually reached.
///
/// The [`truncate_to_width`] ellipsis branches and the long-word branch of
/// the wrapper both go through here. A width of zero in the result means the
/// fragment could not show even one column, which is the caller's signal to
/// give up rather than to emit an empty-but-styled string.
fn truncate_fragment(text: &str, max_width: usize) -> (String, usize) {
    if max_width == 0 || text.is_empty() {
        return (String::new(), 0);
    }
    if is_printable_ascii(text) {
        let end = text.len().min(max_width);
        return (text[..end].to_string(), end);
    }
    if !text.as_bytes().contains(&0x1B) && !text.contains('\t') {
        let mut result = String::new();
        let mut width = 0;
        for cluster in grapheme_clusters(text) {
            let next = grapheme_width(cluster);
            if width + next > max_width {
                break;
            }
            result.push_str(cluster);
            width += next;
        }
        return (result, width);
    }
    let bytes = text.as_bytes();
    let mut result = String::new();
    let mut pending_ansi = String::new();
    let mut width = 0;
    let mut index = 0;
    while index < bytes.len() {
        if let Some((code, length)) = extract_ansi_code(text, index) {
            pending_ansi.push_str(code);
            index += length;
            continue;
        }
        if bytes[index] == b'\t' {
            if width + TAB_WIDTH > max_width {
                break;
            }
            result.push_str(&pending_ansi);
            pending_ansi.clear();
            result.push('\t');
            width += TAB_WIDTH;
            index += 1;
            continue;
        }
        let mut end = index;
        while end < bytes.len() && bytes[end] != b'\t' {
            if extract_ansi_code(text, end).is_some() {
                break;
            }
            end += utf8_step(bytes[end]);
        }
        for cluster in grapheme_clusters(&text[index..end]) {
            let next = grapheme_width(cluster);
            if width + next > max_width {
                return (result, width);
            }
            result.push_str(&pending_ansi);
            pending_ansi.clear();
            result.push_str(cluster);
            width += next;
        }
        index = end;
    }
    (result, width)
}

/// The OSC 8 close that `prefix` leaves open, or `""`.
///
/// A truncated string that leaves a hyperlink open turns the rest of the
/// terminal into a link, so this is not cosmetic. Which of the two close forms
/// to emit is not a free choice: some terminals only make BEL-terminated
/// links clickable, and pi's OAuth login URLs use BEL, so the close has to
/// match the open's terminator or the link stops being clickable.
pub(crate) fn active_osc8_close(prefix: &str) -> String {
    let bytes = prefix.as_bytes();
    let mut active: Option<Osc8Link<'_>> = None;
    let mut index = 0;
    while index < bytes.len() {
        match extract_ansi_code(prefix, index) {
            Some((code, length)) => {
                if let Some(link) = parse_osc8_link(code) {
                    active = link;
                }
                index += length;
            }
            None => index += 1,
        }
    }
    match active {
        Some(link) => format_osc8_close(link.terminator),
        None => String::new(),
    }
}
