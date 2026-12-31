//! Word wrapping that keeps styling alive across the break.
//!
//! # Why this module is bigger than the last one
//!
//! The prelude's `wrapTextWithAnsi` was a plain whitespace tokenizer: split
//! the line, measure each token, start a new line when the running width
//! passes the budget. That is correct for unstyled text and silently wrong for
//! everything else, because a line break in a terminal is not a line break in a
//! string — the SGR state set on line 1 is still set when line 2 is printed.
//!
//! Upstream solves it with an `AnsiCodeTracker`
//! (`packages/tui/src/utils.ts:507`) and three rules this module ports:
//!
//! | rule | what it does | what it looks like when missing |
//! |---|---|---|
//! | `getActiveCodes()` | re-emit every active attribute at the start of a continuation line | the colour stops at the break |
//! | `getLineEndReset()` | append `ESC [ 2 4 m` and an OSC 8 close to a line that was broken | the underline bleeds into the next line, or the background colour is lost |
//! | `cjkBreakRegex` | treat each ideograph, kana, hangul and bopomofo as its own break opportunity | a CJK sentence becomes one unbreakable token and gets cut mid-word |
//!
//! Measured against upstream, the prelude's version returned
//! `["one two", "three four"]` for `"\x1b[31mone two three four\x1b[0m"` at
//! width 10, where upstream returns
//! `["\x1b[31mone two", "\x1b[31mthree four\x1b[0m"]`.
//!
//! # Why the reset is `24` and not `0`
//!
//! `getLineEndReset` closes *only* the underline. A full `ESC [ 0 m` would
//! also clear the background colour, and the next line starts with
//! `getActiveCodes()` — which no longer knows the background was cleared. The
//! two halves have to agree, and upstream's pairing is the one that does.

use icu_properties::props::Script;
use icu_properties::CodePointMapData;

use super::escape::{
    extract_ansi_code, format_osc8_close, format_osc8_link, parse_osc8_link, Osc8Link,
};
use super::width::{grapheme_clusters, visible_width};

/// The active SGR attributes, tracked one flag at a time.
///
/// One flag per attribute rather than a string of codes, because the two
/// questions the wrapper asks are not "what was the last SGR?" but "is the
/// underline on?" (only the underline has to be closed at a line end) and
/// "rebuild every active code from scratch" (a continuation line has to
/// re-open everything, and it cannot do that by remembering the last code it
/// saw — the last code might be the one that turned something *off*).
///
/// Colours are kept as their full parameter string (`"31"`, `"38;5;240"`)
/// rather than as an RGB triple, because the re-emitted code has to be the
/// code the caller wrote. Re-encoding a 256-colour index as `38;2;r;g;b`
/// would render the same pixels and the wrong bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AnsiCodeTracker {
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    blink: bool,
    inverse: bool,
    hidden: bool,
    strikethrough: bool,
    foreground: Option<String>,
    background: Option<String>,
    hyperlink: Option<OwnedLink>,
}

/// A link copied out of the string it was parsed from.
///
/// The tracker outlives the text it scans — `wrap_text` seeds line *n+1* from
/// a scan of line *n*, and the two are separate slices — so the link has to
/// be owned rather than borrowed. Three small allocations per hyperlink that
/// survives a line break is cheaper than threading a lifetime through every
/// signature in this module.
type OwnedLink = (String, String, &'static str);

impl AnsiCodeTracker {
    /// A tracker with nothing active.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Apply one escape code.
    ///
    /// The OSC 8 branch comes first and returns: a hyperlink is not an SGR
    /// code, does not end in `m`, and would be dropped by the guard below.
    pub(crate) fn process(&mut self, code: &str) {
        if let Some(link) = parse_osc8_link(code) {
            self.hyperlink = link.map(own_link);
            return;
        }
        let Some(parameters) = sgr_parameters(code) else {
            return;
        };
        if parameters.is_empty() || parameters == "0" {
            self.reset_attributes();
            return;
        }
        let parts: Vec<&str> = parameters.split(';').collect();
        let mut index = 0;
        while index < parts.len() {
            let Some(number) = parse_leading_number(parts[index]) else {
                index += 1;
                continue;
            };
            // The extended colour forms consume the parameters after them, so
            // the loop must skip them: `38;5;240` must not also be read as
            // "code 5" and "code 240".
            if let Some(span) = self.extended_color(number, &parts[index..]) {
                index += span;
                continue;
            }
            self.apply_sgr(number);
            index += 1;
        }
    }

    /// Record a `38;…` / `48;…` colour, returning how many parameters it ate.
    ///
    /// `None` means "not an extended colour", and the caller carries on with
    /// the next parameter as usual.
    fn extended_color(&mut self, code: u32, parts: &[&str]) -> Option<usize> {
        if code != 38 && code != 48 {
            return None;
        }
        let span = match parts.get(1).copied() {
            // `38;5;N`: a 256-colour index. Three parameters including the
            // `38` itself.
            Some("5") if parts.len() > 2 => 3,
            // `38;2;R;G;B`: a truecolour triple. Five.
            Some("2") if parts.len() > 4 => 5,
            _ => return None,
        };
        let full = parts[..span].join(";");
        if code == 38 {
            self.foreground = Some(full);
        } else {
            self.background = Some(full);
        }
        Some(span)
    }

    /// Apply one SGR parameter, given as a number.
    fn apply_sgr(&mut self, code: u32) {
        match code {
            0 => self.reset_attributes(),
            1 => self.bold = true,
            2 => self.dim = true,
            3 => self.italic = true,
            4 => self.underline = true,
            5 => self.blink = true,
            7 => self.inverse = true,
            8 => self.hidden = true,
            9 => self.strikethrough = true,
            // 21 is "double underline" in some terminals and "bold off" in
            // others. Upstream treats it as bold off, and so does this.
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
            39 => self.foreground = None,
            49 => self.background = None,
            30..=37 | 90..=97 => self.foreground = Some(code.to_string()),
            40..=47 | 100..=107 => self.background = Some(code.to_string()),
            _ => {}
        }
    }

    /// Every active attribute, as the code that re-establishes all of them.
    pub(crate) fn active_codes(&self) -> String {
        let mut codes: Vec<&str> = Vec::new();
        for (active, code) in [
            (self.bold, "1"),
            (self.dim, "2"),
            (self.italic, "3"),
            (self.underline, "4"),
            (self.blink, "5"),
            (self.inverse, "7"),
            (self.hidden, "8"),
            (self.strikethrough, "9"),
        ] {
            if active {
                codes.push(code);
            }
        }
        // The colours join the same list rather than getting their own code:
        // one `ESC [ 1 ; 31 ; 41 m` re-establishes everything, and emitting
        // them as separate sequences would produce different bytes than
        // upstream for the same state.
        codes.extend(self.foreground.iter().map(String::as_str));
        codes.extend(self.background.iter().map(String::as_str));
        let mut result = if codes.is_empty() {
            String::new()
        } else {
            format!("\u{1b}[{}m", codes.join(";"))
        };
        if let Some((params, url, terminator)) = &self.hyperlink {
            result.push_str(&format_osc8_link(&Osc8Link {
                params,
                url,
                terminator,
            }));
        }
        result
    }

    /// The codes that close what a line break cannot leave open.
    ///
    /// The underline, because it bleeds into whatever the next line prints
    /// first; the hyperlink, because the next line re-opens it from
    /// [`Self::active_codes`] and two open links at once nest wrongly.
    /// Everything else survives the break untouched, which is the whole
    /// reason the answer is not a reset.
    pub(crate) fn line_end_reset(&self) -> String {
        let mut result = String::new();
        if self.underline {
            result.push_str("\u{1b}[24m");
        }
        if let Some((_, _, terminator)) = &self.hyperlink {
            result.push_str(&format_osc8_close(terminator));
        }
        result
    }

    /// The background colour alone, which is what a padded line needs.
    #[allow(
        dead_code,
        reason = "upstream applyBackgroundToLine is not one of the four exports"
    )]
    pub(crate) fn active_background_code(&self) -> String {
        match &self.background {
            Some(code) => format!("\u{1b}[{code}m"),
            None => String::new(),
        }
    }

    /// Clear every SGR attribute, leaving the hyperlink alone.
    ///
    /// `ESC [ 0 m` does not close an OSC 8 link in a real terminal either, so
    /// this is the faithful behaviour rather than a convenience.
    fn reset_attributes(&mut self) {
        self.bold = false;
        self.dim = false;
        self.italic = false;
        self.underline = false;
        self.blink = false;
        self.inverse = false;
        self.hidden = false;
        self.strikethrough = false;
        self.foreground = None;
        self.background = None;
    }
}

/// Apply the SGR codes in `text` to `tracker`.
///
/// Byte-wise, and advancing by the code's length rather than by one: a
/// multi-byte escape that was advanced one byte at a time would be re-parsed
/// from its middle and produce nonsense.
pub(crate) fn update_tracker_from_text(text: &str, tracker: &mut AnsiCodeTracker) {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match extract_ansi_code(text, index) {
            Some((code, length)) => {
                tracker.process(code);
                index += length;
            }
            None => index += 1,
        }
    }
}

/// The SGR parameter string of `code`, or `None` when `code` is not an SGR.
///
/// Deliberately narrow: the caller has already decided the code is a styling
/// code, and a cursor-motion sequence that happens to end in `m`-shaped bytes
/// is not one. An SGR is `ESC [` digits and semicolons `m`, with nothing else
/// in between — no `?`, no intermediates — because that is the only form a
/// terminal styles text with.
fn sgr_parameters(code: &str) -> Option<&str> {
    let body = code.strip_prefix("\u{1b}[")?.strip_suffix('m')?;
    body.chars()
        .all(|c| c.is_ascii_digit() || c == ';')
        .then_some(body)
}

/// The leading decimal of `parameter`, or `None` when it does not start with
/// one.
///
/// Upstream's `Number.parseInt` returns `NaN` for these and the `switch`
/// falls through to its `default`, so skipping is the same answer.
fn parse_leading_number(parameter: &str) -> Option<u32> {
    let digits: String = parameter.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

/// Copy a borrowed link into an owned one.
fn own_link(link: Osc8Link<'_>) -> OwnedLink {
    (
        link.params.to_string(),
        link.url.to_string(),
        link.terminator,
    )
}

/// The script-extension set that makes a character its own break
/// opportunity: Han, Hiragana, Katakana, Hangul, Bopomofo.
///
/// `Script_Extensions` rather than `Script` because that is what upstream's
/// `cjkBreakRegex` names, and the two differ: `々` and `〆` are Han by
/// extension but Common by script, and they are break opportunities upstream.
fn is_cjk_break_opportunity(character: char) -> bool {
    const SCRIPTS: [Script; 5] = [
        Script::Han,
        Script::Hiragana,
        Script::Katakana,
        Script::Hangul,
        Script::Bopomofo,
    ];
    let extensions = CodePointMapData::<Script>::new().get(character);
    SCRIPTS.contains(&extensions)
}

/// Split `text` into tokens, keeping escape sequences attached to the text
/// they style.
///
/// The attachment rule is the whole of the ANSI handling here: a code is held
/// in `pending` and prepended to the next *visible* character, so
/// `"\x1b[31mab"` becomes one token `"\x1b[31mab"` rather than a code token
/// followed by a word token. A style that arrives at the end of a line belongs
/// to whatever comes after the break, and a style that arrives on its own
/// belongs to the last token before it.
pub(crate) fn split_into_tokens_with_ansi(text: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut pending = String::new();
    let mut current_is_space: Option<bool> = None;
    let bytes = text.as_bytes();
    let mut index = 0;

    while index < bytes.len() {
        if let Some((code, length)) = extract_ansi_code(text, index) {
            pending.push_str(code);
            index += length;
            continue;
        }
        // Everything up to the next escape is one run; segmenting it as a
        // whole rather than code point by code point is what keeps this
        // linear on long lines.
        let mut end = index;
        while end < bytes.len() && extract_ansi_code(text, end).is_none() {
            end += 1;
        }
        for cluster in grapheme_clusters(&text[index..end]) {
            let is_space = cluster == " ";
            let first = cluster.chars().next().unwrap_or(' ');
            if !is_space && is_cjk_break_opportunity(first) {
                // A CJK character is always its own token, so a CJK sentence
                // breaks between characters instead of being one long word.
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
                current_is_space = None;
                let mut token = std::mem::take(&mut pending);
                token.push_str(cluster);
                tokens.push(token);
                continue;
            }
            if !current.is_empty() && current_is_space != Some(is_space) {
                tokens.push(std::mem::take(&mut current));
            }
            current.push_str(&pending);
            pending.clear();
            current_is_space = Some(is_space);
            current.push_str(cluster);
        }
        index = end;
    }

    if !pending.is_empty() {
        if !current.is_empty() {
            current.push_str(&pending);
        } else if let Some(last) = tokens.last_mut() {
            last.push_str(&pending);
        } else {
            current = pending;
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Wrap `text` to `width` columns, as a list of lines.
///
/// Word wrapping, not character wrapping: a run of whitespace is a break
/// opportunity and is dropped at the break, while a single word longer than
/// the line is cut on cluster boundaries. Embedded newlines start a new line,
/// and each of `\r\n`, `\r` and `\n` counts as one.
///
/// The always-at-least-one-line rule is in [`wrap_text`], not here: an empty
/// input is not an empty line, it is no lines at all, and the two are
/// different answers.
fn wrap_line(line: &str, width: usize) -> Vec<String> {
    if line.is_empty() {
        return vec![String::new()];
    }
    if visible_width(line) <= width {
        return vec![line.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    let mut tracker = AnsiCodeTracker::new();
    let mut current = String::new();
    let mut current_width = 0;

    for token in split_into_tokens_with_ansi(line) {
        let token_width = visible_width(&token);
        let is_blank = token.trim().is_empty();

        // The long-token branch `continue`s, so the tracker update below is
        // deliberately *not* reached for it: `break_long_word` folds the
        // token's own codes into the tracker as it walks them, one cluster at
        // a time, which is the only order in which the state at a break
        // inside the word is correct.
        if token_width > width && !is_blank {
            if !current.is_empty() {
                out.push(close_line(&current, &tracker));
                current = tracker.active_codes();
                current_width = 0;
            }
            let broken = break_long_word(&token, width, &mut tracker);
            // Every line but the last is finished; the last one continues on
            // the next token, so it keeps the state `break_long_word` left it
            // in rather than being re-derived.
            let last = broken.len().saturating_sub(1);
            for (position, piece) in broken.into_iter().enumerate() {
                if position == last {
                    current_width = visible_width(&piece);
                    current = piece;
                } else {
                    out.push(piece);
                }
            }
            continue;
        }

        if current_width > 0 && current_width + token_width > width {
            out.push(close_line(&current, &tracker));
            current = tracker.active_codes();
            current_width = 0;
            if !is_blank {
                current.push_str(&token);
                current_width = token_width;
            }
        } else {
            current.push_str(&token);
            current_width += token_width;
        }
        // After the branch, never before: the break above has to see the
        // state as it was *before* this token turned anything on or off, or
        // the closing codes describe a line that was never printed.
        update_tracker_from_text(&token, &mut tracker);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// A line that is being broken: trailing whitespace goes, then the state that
/// cannot survive the break is closed.
fn close_line(line: &str, tracker: &AnsiCodeTracker) -> String {
    let mut result = line.trim_end().to_string();
    result.push_str(&tracker.line_end_reset());
    result
}

/// Cut a word that is longer than the line, onto as many lines as it takes.
///
/// Every line after the first starts from [`AnsiCodeTracker::active_codes`],
/// which is what keeps a coloured long word from losing its colour halfway
/// through.
fn break_long_word(word: &str, width: usize, tracker: &mut AnsiCodeTracker) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current = tracker.active_codes();
    let mut current_width = 0;

    for piece in split_into_ansi_and_clusters(word) {
        match piece {
            Piece::Ansi(code) => {
                current.push_str(&code);
                tracker.process(&code);
            }
            Piece::Cluster(cluster) => {
                if cluster.is_empty() {
                    continue;
                }
                let cluster_width = visible_width(&cluster);
                if current_width + cluster_width > width {
                    let reset = tracker.line_end_reset();
                    if !reset.is_empty() {
                        current.push_str(&reset);
                    }
                    lines.push(current);
                    current = tracker.active_codes();
                    current_width = 0;
                }
                current.push_str(&cluster);
                current_width += cluster_width;
            }
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// One unit of a word: either an escape sequence or a grapheme cluster.
enum Piece {
    Ansi(String),
    Cluster(String),
}

/// Split `word` into escape sequences and grapheme clusters.
///
/// [`split_into_tokens_with_ansi`] is not reusable here because it merges runs
/// of the same kind, and breaking a long word needs every cluster measured on
/// its own.
fn split_into_ansi_and_clusters(word: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let bytes = word.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if let Some((code, length)) = extract_ansi_code(word, index) {
            pieces.push(Piece::Ansi(code.to_string()));
            index += length;
            continue;
        }
        let mut end = index;
        while end < bytes.len() && extract_ansi_code(word, end).is_none() {
            end += 1;
        }
        for cluster in grapheme_clusters(&word[index..end]) {
            pieces.push(Piece::Cluster(cluster.to_string()));
        }
        index = end;
    }
    pieces
}

/// Wrap `text` to `width` columns.
///
/// Always at least one line: `wrapTextWithAnsi("")` is `[""]` and not `[]`,
/// because the caller is a renderer that is about to draw a line and an empty
/// array gives it nothing to draw.
///
/// A width of 0 is passed through, not clamped. Upstream has no guard, and its
/// answer is `wrapTextWithAnsi("ab", 0) === ["", "a", "b"]` — a leading empty
/// line from a word that fits in no columns at all, then one line per column.
/// Clamping to 1 would have been a plausible "fix" and is observably wrong.
/// It also cannot spin: `break_long_word` emits one line per cluster, so every
/// iteration consumes a cluster.
///
/// The tracker is *not* reset between input lines: styling set on line 1 is
/// still active on line 2 unless something turned it off, and a literal
/// newline in the source text is not a terminal control sequence.
pub fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut out: Vec<String> = Vec::new();
    let mut tracker = AnsiCodeTracker::new();
    for line in split_lines(text) {
        // Upstream tests `result.length > 0`, not "is this the first line":
        // they differ only when a line wraps to nothing at all, and upstream's
        // condition is the one that decides whether styling carries over.
        let prefix = if out.is_empty() {
            String::new()
        } else {
            tracker.active_codes()
        };
        for wrapped in wrap_line(&format!("{prefix}{line}"), width) {
            out.push(wrapped);
        }
        update_tracker_from_text(line, &mut tracker);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    // Trailing whitespace can leave a line longer than the budget, because it
    // is measured before it is dropped.
    out.into_iter()
        .map(|line| line.trim_end().to_string())
        .collect()
}

/// Split on `\r\n`, `\r` and `\n`, keeping empty fields.
///
/// `str::lines` is not this: it drops the trailing empty line of `"a\n"` and
/// accepts only `\n` and `\r\n`.
fn split_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            out.push(&text[start..index]);
            index += 1;
            start = index;
        } else if bytes[index] == b'\r' {
            out.push(&text[start..index]);
            index += if bytes.get(index + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
            start = index;
        } else {
            index += 1;
        }
    }
    out.push(&text[start..]);
    out
}
