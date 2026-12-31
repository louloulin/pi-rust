//! Source preprocessing for syntax QuickJS 0.15 will not accept.
//!
//! Two constructs reach this host from real extensions and are rejected by
//! the engine before any of this crate's code can see the failure:
//!
//! * **A hashbang.** `#!/usr/bin/env node` is legal at the top of a Node
//!   module and a `SyntaxError` in QuickJS. 30 of the 13,235 files in a
//!   real installed extension tree open with one.
//! * **Import attributes.** `import data from "./x.json" with { type:
//!   "json" }` is stage 4 and shipped by every bundler; QuickJS parses the
//!   `with` as the start of a statement and reports "variable name
//!   expected". The pre-standard `assert { … }` spelling is still in the
//!   wild for the same reason.
//!
//! Both are removed here rather than worked around, because neither
//! carries information this host acts on: the extension lookup already
//! decides what a file is by its extension, so the attribute is a
//! restatement. What it *cannot* do is stay in the text — the engine
//! fails to parse the module, and a module that does not parse never
//! reaches the loader that would have honoured it.
//!
//! Removal is done on the *masked* source, so a `with {` inside a string or
//! a comment is left alone. The replacements are blanked runs of the same
//! length, which keeps every other offset in the file valid.

use crate::runtime::mask::mask_source;

/// The `type` of the first import-attribute clause whose type this host
/// does not implement.
///
/// QuickJS parses `with { … }` but never hands the attributes to the
/// resolver, so this is the only point at which the clause can still be
/// read. The clause is removed either way — the engine cannot act on it —
/// but a `type` this host does not implement is an error rather than a
/// silent no-op: `import data from "./x.json" with { type: "text" }` must
/// not load and hand the extension a JSON object the source did not ask
/// for.
pub fn unsupported_import_attribute(source: &str) -> Option<String> {
    let masked = mask_source(source);
    let bytes = masked.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let keyword = if bytes[i..].starts_with(b"with") {
            4
        } else if bytes[i..].starts_with(b"assert") {
            6
        } else {
            i += 1;
            continue;
        };

        let keyword_text = if keyword == 4 { "with" } else { "assert" };
        if !is_word_boundary(bytes, i, keyword) {
            i += keyword;
            continue;
        }
        let mut cursor = i + keyword;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if bytes.get(cursor) != Some(&b'{') || !preceded_by_specifier(bytes, i) {
            i += keyword;
            continue;
        }
        let _ = keyword_text;
        match find_matching_brace(bytes, cursor) {
            Some(end) => {
                // Structure comes from the mask; the attribute *value* only
                // exists in the original, because the mask blanked it.
                if let Some(kind) = attribute_type(&masked, source, cursor + 1, end) {
                    if kind != "json" {
                        return Some(kind);
                    }
                }
                i = end + 1;
            }
            None => break,
        }
    }
    None
}

/// The value of a `type` key inside one attribute-clause body, if present.
///
/// A small scan rather than a JSON parse: the body is JavaScript object
/// syntax, not JSON (`type: "json"` and `"type": "json"` both occur), and
/// the value is read from `original` because the mask blanks string bodies
/// to spaces. The two slices share offsets, so a position found in `masked`
/// addresses the same character of `original`.
fn attribute_type(masked: &str, original: &str, start: usize, end: usize) -> Option<String> {
    let masked_bytes = masked.as_bytes();
    let orig_bytes = original.as_bytes();
    let mut i = start;
    while i < end {
        let at_word = i == 0 || !is_ident_byte(masked_bytes[i - 1]);
        if at_word && masked_bytes[i..].starts_with(b"type") {
            let after = i + 4;
            if masked_bytes
                .get(after)
                .map(|b| !is_ident_byte(*b))
                .unwrap_or(true)
            {
                let mut cursor = after;
                while cursor < end && masked_bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                if masked_bytes.get(cursor) == Some(&b':') {
                    cursor += 1;
                    while cursor < end && masked_bytes[cursor].is_ascii_whitespace() {
                        cursor += 1;
                    }
                    if let Some(quote) = orig_bytes.get(cursor).copied() {
                        if quote == b'"' || quote == b'\'' {
                            let value_start = cursor + 1;
                            let mut value_end = value_start;
                            while value_end < end && orig_bytes[value_end] != quote {
                                value_end += 1;
                            }
                            return Some(original[value_start..value_end].to_string());
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// Blank the constructs QuickJS cannot parse.
pub fn prepare_source(source: &str) -> String {
    let mut out: Vec<u8> = source.as_bytes().to_vec();

    strip_hashbang(&mut out);

    for (start, end) in attribute_clauses(source) {
        for byte in out.iter_mut().take(end).skip(start) {
            // Newlines are kept so line numbers in a stack trace still
            // match the file the author wrote.
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    }

    // Only ASCII spaces were written, so the bytes are still UTF-8.
    String::from_utf8(out).unwrap_or_else(|_| source.to_string())
}

/// Blank a leading `#!` line.
fn strip_hashbang(bytes: &mut [u8]) {
    if bytes.starts_with(b"#!") {
        for byte in bytes.iter_mut() {
            if *byte == b'\n' {
                break;
            }
            *byte = b' ';
        }
    }
}

/// Byte ranges of every `with { … }` / `assert { … }` clause that follows
/// an import specifier.
///
/// The guard is that a keyword is only a clause when it sits directly after
/// a *string literal* that closed a statement — which is what
/// `import … from "x" with { … }` and `export … from "x" assert { … }`
/// look like once strings are masked. Without that guard, an ordinary
/// `const with_ = { … }` or a `with` statement in sloppy mode would be
/// blanked and the module would break in a new way.
fn attribute_clauses(source: &str) -> Vec<(usize, usize)> {
    let masked = mask_source(source);
    let bytes = masked.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let keyword = if bytes[i..].starts_with(b"with") {
            "with"
        } else if bytes[i..].starts_with(b"assert") {
            "assert"
        } else {
            i += 1;
            continue;
        };

        if !is_word_boundary(bytes, i, keyword.len()) {
            i += keyword.len();
            continue;
        }
        // The clause must come straight after a quoted specifier (now a
        // run of spaces ending in the closing quote) and be followed by
        // an opening brace.
        let mut cursor = i + keyword.len();
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if bytes.get(cursor) != Some(&b'{') || !preceded_by_specifier(bytes, i) {
            i += keyword.len();
            continue;
        }
        match find_matching_brace(bytes, cursor) {
            Some(end) => {
                out.push((i, end + 1));
                i = end + 1;
            }
            None => break,
        }
    }

    out
}

/// Whether the token before `at` is a closing quote.
fn preceded_by_specifier(bytes: &[u8], at: usize) -> bool {
    let mut cursor = at;
    while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
        cursor -= 1;
    }
    cursor > 0 && (bytes[cursor - 1] == b'\'' || bytes[cursor - 1] == b'"')
}

fn is_word_boundary(bytes: &[u8], start: usize, len: usize) -> bool {
    let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
    let after_ok = !bytes.get(start + len).is_some_and(|b| is_ident_byte(*b));
    before_ok && after_ok
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn find_matching_brace(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hashbang_is_blanked_but_its_newline_survives() {
        let out = prepare_source("#!/usr/bin/env node\nexport default 1;\n");
        assert!(out.starts_with("                   \n"));
        assert!(out.ends_with("export default 1;\n"));
        assert_eq!(out.len(), "#!/usr/bin/env node\nexport default 1;\n".len());
    }

    #[test]
    fn a_json_import_attribute_is_removed() {
        let source =
            "import data from \"./d.json\" with { type: \"json\" };\nexport default data;\n";
        let out = prepare_source(source);
        // The clause is blanked rather than deleted, so the assertion is
        // on what is *gone* (the attribute contents) and on the length
        // being unchanged, not on the text between the specifier and the
        // semicolon being exactly empty.
        assert!(!out.contains("with"), "clause survived: {out}");
        assert!(!out.contains("type"), "attribute survived: {out}");
        assert!(!out.contains("type:"), "attribute key survived: {out}");
        assert!(
            out.starts_with("import data from \"./d.json\""),
            "import lost: {out}"
        );
        assert!(
            out.trim_end().ends_with("export default data;"),
            "tail lost: {out}"
        );
        assert_eq!(out.len(), source.len());
    }

    #[test]
    fn the_pre_standard_assert_spelling_is_removed_too() {
        let source = "import data from \"./d.json\" assert { type: \"json\" };\n";
        let out = prepare_source(source);
        assert!(!out.contains("assert"), "attribute survived: {out}");
        assert_eq!(out.len(), source.len());
    }

    #[test]
    fn a_function_named_with_is_not_touched() {
        let source = "const with_ = { a: 1 };\nfunction withValue() { return with_; }\n";
        assert_eq!(prepare_source(source), source);
    }

    #[test]
    fn an_identifier_containing_with_is_not_touched() {
        let source = "const withdraw = { amount: 1 };\n";
        assert_eq!(prepare_source(source), source);
    }

    #[test]
    fn a_json_attribute_is_accepted() {
        let source = "import data from \"./d.json\" with { type: \"json\" };\n";
        assert_eq!(unsupported_import_attribute(source), None);
        let source = "import data from \"./d.json\" assert { \"type\": \"json\" };\n";
        assert_eq!(unsupported_import_attribute(source), None);
    }

    #[test]
    fn an_unimplemented_attribute_type_is_named() {
        let source = "import data from \"./d.json\" with { type: \"text\" };\n";
        assert_eq!(
            unsupported_import_attribute(source).as_deref(),
            Some("text")
        );
    }

    #[test]
    fn a_without_an_attribute_is_not_an_error() {
        assert_eq!(
            unsupported_import_attribute("import x from \"./x.json\";\n"),
            None
        );
    }

    #[test]
    fn a_with_clause_inside_a_string_is_not_touched() {
        let source = "const s = 'import x from \"y\" with { type: \"json\" }';\n";
        assert_eq!(prepare_source(source), source);
    }
}
