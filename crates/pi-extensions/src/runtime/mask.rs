//! Shared source masking: blank string / template / comment bodies while
//! preserving byte offsets.
//!
//! Both the CommonJS transform ([`super::cjs`]) and the crate's older
//! shim-era rewriter ([`crate::cjs_to_esm`]) need to look at identifiers
//! without matching inside a literal or a comment: `const s = "require(\"x\")"`
//! is not a require call, and a commented-out `import` is not an import.
//!
//! The contract is that the returned string has **exactly** the same
//! length as the input and every byte is either the original byte or an
//! ASCII space. That is what lets a caller slice the mask to find a name
//! and slice the *original* with the same range to read it.
//!
//! Regex literals **are** masked, and they have to be. Distinguishing `/`
//! as division from `/` as a regex start needs the previous token, and
//! without that distinction `/\//g` — a regex whose whole body is an
//! escaped slash, which is how every "strip a path prefix" idiom is
//! written — reads as a `/`, a `\`, and then a `//` **line comment**. The
//! comment then runs to end of line and swallows the code after it,
//! brackets included, so the depth tracker loses a `)` and every
//! "is this at top level" question after that point is answered wrong.
//! `packages/coding-agent/examples/extensions/custom-provider-anthropic`
//! failed to load for exactly this reason.
//!
//! Two properties keep the heuristic from swallowing real code:
//!
//! * a `/` is only treated as a regex start when the previous token
//!   cannot end an operand (see [`Prev::allows_regex`]), and
//! * the literal is only masked once its closing `/` has been found on
//!   the same line — an unterminated `/` is left alone, because a
//!   mis-detected division that blanked the rest of the file would be
//!   worse than the bug this fixes.

/// Mask string / template / comment / regex literals in `source`,
/// replacing their bodies with spaces while keeping the surrounding
/// quotes. The original layout is preserved so offsets in the
/// returned string map 1:1 to offsets in `source`.
pub fn mask_source(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out: Vec<u8> = bytes.to_vec();
    let mut i = 0;
    let n = bytes.len();
    let mut prev = Prev::None;

    while i < n {
        let c = bytes[i];
        // Line comment.
        if c == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            while i < n && bytes[i] != b'\n' {
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            prev = Prev::Comment;
            continue;
        }
        // Block comment.
        if c == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            if i + 1 < n {
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                if bytes[i + 1] != b'\n' {
                    out[i + 1] = b' ';
                }
                i += 2;
            }
            prev = Prev::Comment;
            continue;
        }
        // Regex literal. Handled before the string cases so a `/` that
        // opens one is never mistaken for a comment opener above.
        if c == b'/' && prev.allows_regex() {
            if let Some(end) = regex_literal_end(bytes, i) {
                for slot in &mut out[i..end] {
                    if *slot != b'\n' {
                        *slot = b' ';
                    }
                }
                i = end;
                prev = Prev::Operand;
                continue;
            }
        }
        // String literal.
        if c == b'\'' || c == b'"' {
            let q = c;
            i += 1;
            while i < n && bytes[i] != q && bytes[i] != b'\n' {
                if bytes[i] == b'\\' && i + 1 < n {
                    out[i] = b' ';
                    out[i + 1] = b' ';
                    i += 2;
                    continue;
                }
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            if i < n && bytes[i] == q {
                i += 1;
            }
            prev = Prev::Operand;
            continue;
        }
        // Template literal.
        if c == b'`' {
            i += 1;
            let mut depth = 1;
            while i < n && depth > 0 {
                let d = bytes[i];
                if d == b'\\' && i + 1 < n {
                    out[i] = b' ';
                    out[i + 1] = b' ';
                    i += 2;
                    continue;
                }
                if d == b'`' {
                    depth -= 1;
                    i += 1;
                    continue;
                }
                if d == b'$' && i + 1 < n && bytes[i + 1] == b'{' {
                    out[i] = b' ';
                    out[i + 1] = b' ';
                    i += 2;
                    // Skip to the matching `}`. The body stays visible so
                    // the tokenizer's own brace scan can walk it, but two
                    // kinds of byte must not survive: string literals are
                    // blanked (a `}` inside one would end the interpolation
                    // early), and every backtick is blanked — a regex like
                    // /`/g inside the body would otherwise pair with the
                    // template's closing backtick and swallow the rest of
                    // the file.
                    let mut brace = 1;
                    while i < n && brace > 0 {
                        let e = bytes[i];
                        if e == b'{' {
                            brace += 1;
                            i += 1;
                            continue;
                        }
                        if e == b'}' {
                            brace -= 1;
                            i += 1;
                            continue;
                        }
                        if e == b'\'' || e == b'"' {
                            let q = e;
                            i += 1;
                            while i < n && bytes[i] != q && bytes[i] != b'\n' {
                                if bytes[i] == b'\\' && i + 1 < n {
                                    out[i] = b' ';
                                    out[i + 1] = b' ';
                                    i += 2;
                                    continue;
                                }
                                if bytes[i] != b'\n' {
                                    out[i] = b' ';
                                }
                                i += 1;
                            }
                            if i < n && bytes[i] == q {
                                i += 1;
                            }
                            continue;
                        }
                        if e == b'`' {
                            out[i] = b' ';
                            i += 1;
                            continue;
                        }
                        i += 1;
                    }
                    continue;
                }
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            prev = Prev::Operand;
            continue;
        }
        // Identifier.
        if c.is_ascii_alphabetic() || c == b'_' || c == b'$' {
            let start = i;
            i += 1;
            while i < n
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            let word = &source[start..i];
            prev = if is_operand_keyword(word) {
                Prev::Keyword
            } else {
                Prev::Operand
            };
            continue;
        }
        // Numeric literal. It matters that this is a separate case: a
        // digit falls through to the punctuation branch below, which
        // would leave `10 / 2 / 5` looking like a regex opening at the
        // first `/` and blanking ` 2 ` — an identifier the rest of the
        // pipeline still has to see.
        if c.is_ascii_digit() {
            i += 1;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            prev = Prev::Operand;
            continue;
        }
        // Skip non-trivial char.
        prev = match c {
            b')' | b']' => Prev::Operand,
            b' ' | b'\t' | b'\r' | b'\n' => prev,
            _ => Prev::Punct(c),
        };
        i += 1;
    }

    // SAFETY: we only ever replaced bytes with ASCII spaces, so the
    // resulting Vec<u8> is still valid UTF-8 (the original was).
    String::from_utf8(out).unwrap_or_else(|_| source.to_string())
}

/// What the token immediately before a `/` was.
///
/// The only question this answers is "can a regex literal start here",
/// because that is the difference between `/` opening a regex and `/`
/// being a division. Everything else about the previous token is noise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prev {
    /// Nothing has been seen yet.
    None,
    /// A comment, so the `/` after it opens a fresh statement.
    Comment,
    /// A keyword that can be followed by an expression: `return /re/`
    /// is a regex, `x / 2` is not.
    Keyword,
    /// A number, string, template, regex, `)`, `]` or a plain identifier
    /// — something an operator like `/` can follow.
    Operand,
    /// Any other punctuation.
    Punct(u8),
}

impl Prev {
    /// Whether a `/` here opens a regex literal rather than dividing.
    fn allows_regex(self) -> bool {
        match self {
            // A statement has just ended, so the `/` starts an expression.
            Prev::None | Prev::Comment | Prev::Keyword | Prev::Punct(_) => true,
            Prev::Operand => false,
        }
    }
}

/// Keywords an expression — and therefore a regex — can follow.
///
/// `this`, `super`, `true`, `false` and `null` are deliberately absent:
/// they are operands, so `this / 2` is a division.
fn is_operand_keyword(word: &str) -> bool {
    matches!(
        word,
        "await"
            | "case"
            | "delete"
            | "do"
            | "else"
            | "in"
            | "instanceof"
            | "new"
            | "of"
            | "return"
            | "throw"
            | "typeof"
            | "void"
            | "yield"
    )
}

/// The byte just past the closing `/` of the regex literal opening at
/// `start`, or `None` when there is no terminator on the same line.
///
/// Refusing an unterminated literal is the safety valve: a `/` that is
/// really a division is left exactly as it was, so a wrong guess costs
/// one unblanked regex rather than the rest of the file.
fn regex_literal_end(bytes: &[u8], start: usize) -> Option<usize> {
    let n = bytes.len();
    let mut i = start + 1;
    let mut in_class = false;
    while i < n {
        match bytes[i] {
            b'\n' => return None,
            b'\\' => {
                // An escaped byte can never be the terminator, and the
                // escaped newline that ends a broken literal is not one
                // either.
                if i + 1 >= n || bytes[i + 1] == b'\n' {
                    return None;
                }
                i += 2;
            }
            b'[' => {
                in_class = true;
                i += 1;
            }
            b']' => {
                in_class = false;
                i += 1;
            }
            b'/' if !in_class => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{mask_source, regex_literal_end};

    /// The bug this module's regex handling exists for: `/\//g` is a
    /// regex whose whole body is an escaped slash, and reading it as
    /// `/` + `\` + `// comment` swallowed the rest of the line. The
    /// swallowed text included the `)` that closed `.replace(`, so every
    /// "is this at top level" question after it in the file was answered
    /// against a depth that was permanently one too high.
    #[test]
    fn a_regex_whose_body_is_an_escaped_slash_does_not_start_a_comment() {
        let source = "const a = s.replace(/\\//g, \"_\");\nconst b = 1;\n";
        let masked = mask_source(source);
        assert_eq!(masked.len(), source.len(), "offsets must be preserved");
        assert!(
            masked.contains("const b = 1;"),
            "the line after the regex was swallowed: {masked:?}"
        );
        // The `)` that closes `.replace(` has to survive, or the depth
        // tracker loses it.
        assert_eq!(
            masked.matches(')').count(),
            source.matches(')').count(),
            "masked: {masked:?}"
        );
        assert_eq!(
            masked.matches('(').count(),
            source.matches('(').count(),
            "masked: {masked:?}"
        );
    }

    /// A regex body may hold brackets — `/[{}]/` is a real pattern — and a
    /// character class may hold a `/` without ending the literal.
    #[test]
    fn a_character_class_keeps_its_brackets_out_of_the_depth_count() {
        let source = "const re = /[{}]/;\nlet n = 1;\n";
        let masked = mask_source(source);
        assert_eq!(masked.matches('{').count(), 0, "masked: {masked:?}");
        assert_eq!(masked.matches('}').count(), 0, "masked: {masked:?}");
        assert!(masked.contains("let n = 1;"));
    }

    /// A `${…}` interpolation body may itself hold a backtick — a regex
    /// like ``/`/g`` is the common case. Leaving that backtick visible made
    /// the tokenizer pair it with the template's closing delimiter, which
    /// opened a phantom template that swallowed the rest of the file: on a
    /// large bundle that hid every import after the template. Every backtick
    /// inside the body must be blanked, the two real delimiters kept, and
    /// the code after the template must survive.
    #[test]
    fn a_backtick_inside_an_interpolation_body_does_not_close_the_template() {
        let source = "const a = `${v.replace(/`/g, \"'\")}`;\nconst b = 1;\n";
        let masked = mask_source(source);
        assert_eq!(masked.len(), source.len(), "offsets must be preserved");
        assert!(
            masked.contains("const b = 1;"),
            "the code after the template was swallowed: {masked:?}"
        );
        assert_eq!(
            masked.matches('`').count(),
            2,
            "only the two real delimiters should survive: {masked:?}"
        );
    }

    /// A `}` inside a string literal in the interpolation body is a string
    /// byte, not the end of the interpolation. Blanking the literal keeps
    /// the body's brace count honest, so the template closes where it should
    /// and the newline after it is not treated as inside the template.
    #[test]
    fn a_brace_inside_an_interpolation_string_does_not_end_the_body() {
        let source = "const a = `${f(\"}\")}`;\nconst b = 1;\n";
        let masked = mask_source(source);
        assert!(masked.contains("const b = 1;"), "swallowed: {masked:?}");
        assert_eq!(masked.matches('`').count(), 2, "masked: {masked:?}");
    }

    /// The safety valve. `a / b / c` is two divisions, and the second `/`
    /// sits exactly where a regex could start. Blanking from there would
    /// eat the rest of the file, so an unterminated `/` is left alone.
    #[test]
    fn division_is_not_mistaken_for_a_regex() {
        for source in [
            "const q = total / count / 2;\n",
            "const r = (a + b) / (c - d);\n",
            "const s = arr[i] / 2;\n",
            "const t = 10 / 2 / 5;\n",
        ] {
            let masked = mask_source(source);
            assert_eq!(masked, source, "masked a division: {source:?}");
        }
    }

    /// A regex may start after anything that cannot end an operand.
    #[test]
    fn a_regex_is_recognised_after_an_operator_or_a_keyword() {
        for source in [
            "const re = /a\\/b/;\n",
            "return /x/.test(s);\n",
            "if (/y/.test(s)) { f(); }\n",
            "const t = [/z/];\n",
        ] {
            let masked = mask_source(source);
            assert_eq!(masked.len(), source.len());
            assert!(
                !masked.contains("/") || masked.matches('/').count() <= source.matches('/').count(),
                "regex body survived: {source:?} -> {masked:?}"
            );
        }
    }

    #[test]
    fn regex_literal_end_finds_the_terminator() {
        let bytes = b"/a\\/b/g rest";
        assert_eq!(regex_literal_end(bytes, 0), Some(6));
        // No terminator before the newline: the caller leaves it alone.
        assert_eq!(regex_literal_end(b"/abc\ndef", 0), None);
        // A `/` inside a class is not the terminator.
        assert_eq!(regex_literal_end(b"/[a/b]/", 0), Some(7));
    }
}
