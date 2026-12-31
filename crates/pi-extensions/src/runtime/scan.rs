//! One pass over a module body that answers the questions the compile
//! pipeline asks about it.
//!
//! # Why this exists
//!
//! The shim answered all of these with a JavaScript lexer
//! (`__pi_mask_source`, `__pi_tokenize`, `__pi_declared_locals`,
//! `__pi_analyze_module`) — about 1,900 lines whose whole job was to read
//! a module's *text* because QuickJS 0.9 could not load one as a module.
//! The loader can, so the only questions left are the ones a real module
//! system does not answer for you:
//!
//! * Is this body CommonJS-shaped at all? (`module.exports`, a top-level
//!   `require(…)`, `__dirname` …) A wrong answer here is the difference
//!   between a module that loads and one that dies with
//!   `Identifier 'module' has already been declared`.
//! * Which names does the body declare at top level? A body that binds
//!   `require` / `module` / `exports` itself must keep its own binding;
//!   one that does not needs the CommonJS wrapper names.
//! * Which specifiers does `require(…)` reach? Each becomes a static
//!   `import`, because a module's dependencies are linked before the body
//!   runs and `await` is not legal at module top level.
//!
//! Byte-offset string scanning cannot answer the first two honestly. The
//! old `looks_like_cjs` returned `true` for
//! `import module from "node:module"; module.createRequire(x)` — a real,
//! working ES module — and the rewrite then emitted both the author's
//! `import module` and its own `const module = { exports: {} }`. So the
//! markers are read off a small token stream instead, where `import` at
//! depth zero is unambiguous and `require` inside an arrow function is
//! visibly nested.
//!
//! # What it is not
//!
//! Not a parser. It never evaluates, never resolves names, and never
//! claims to know the shape of an expression. Every answer is deliberately
//! conservative in the direction that keeps a module loadable: an
//! unknown construct is read as "plain ES module", which is the branch
//! that leaves the author's text alone.

use std::collections::BTreeSet;

/// What one token is, as far as the three questions need to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// An identifier or a keyword.
    Identifier,
    /// A quoted string (contents are blanked in the mask).
    String,
    /// A template literal (contents are blanked in the mask).
    Template,
    /// Anything else: punctuation, operators, digits.
    Other,
}

#[derive(Debug, Clone, Copy)]
struct Token {
    kind: Kind,
    start: usize,
    end: usize,
    /// The byte the token starts with. Punctuation is one byte wide, and
    /// the token stream has to answer "is this `{`" without re-slicing the
    /// source, so the byte travels with the token.
    byte: u8,
}

/// Everything the pipeline needs from one pass over one body.
#[derive(Debug, Clone, Default)]
pub struct ModuleScan {
    /// Names bound by a top-level `const` / `let` / `var` / `function` /
    /// `class` declaration, including every name a destructuring pattern
    /// binds.
    pub top_level_bindings: BTreeSet<String>,
    /// Local names bound by a static `import` statement: the default
    /// binding, a namespace binding, and the local half of every named
    /// specifier. A body that imports `module` owns that name, so the
    /// CommonJS transform must not declare its own next to it.
    pub imported_locals: BTreeSet<String>,
    /// Specifiers reached through a `require("…")` call with a literal
    /// argument, in first-seen order.
    pub require_specifiers: Vec<String>,
    /// A `require(…)` *call* or an `exports.x = …` *reference* at depth
    /// zero — the two shapes that only a CommonJS body has.
    pub has_top_level_cjs_call: bool,
    /// The body reads or writes a property of `module` at any depth.
    pub refers_to_module_member: bool,
    /// The body mentions `__dirname` or `__filename` as a whole word.
    pub uses_commonjs_dirnames: bool,
    /// The body contains a static `import` / `export` statement at depth
    /// zero. `import.meta`, `import(…)` and a method named `import` are
    /// not statements and do not count.
    pub has_static_module_syntax: bool,
    /// The body exports a default at depth zero (`export default`).
    pub has_default_export: bool,
    /// The body carries TypeScript-only module syntax that is a
    /// `SyntaxError` in the engine: `import type { … } from "…"` or
    /// `export type …`. The corpus ships both in files whose extension
    /// says JavaScript (a bundler emitted them while leaving the extension
    /// untyped), and QuickJS reads the `type` as the imported binding and
    /// then demands a `from` clause. Detecting it here means the strip
    /// pass only runs for the files that need it, so every other body
    /// reaches the engine byte-for-byte and its stack traces keep their
    /// line numbers.
    pub has_type_only_syntax: bool,
    /// The body contains `await` as a whole word at any depth. Used to
    /// decide whether the CommonJS wrapper (a non-async function) is
    /// legal — a top-level `await` cannot be moved inside it.
    pub references_await: bool,
    /// The body mentions the name `module` as a whole word.
    pub mentions_module: bool,
    /// The body mentions the name `exports` as a whole word.
    pub mentions_exports: bool,
    /// Property names of `module.exports = { … }` object literals and of
    /// `exports.name = …` assignments, in sorted order. Best-effort by
    /// design: a body that fills exports in a loop still gets its default
    /// export and its `require` interop, it just does not get per-name
    /// bindings — which is the same thing Node's `cjs-module-lexer`
    /// refuses to promise.
    pub module_export_names: BTreeSet<String>,
}

/// Read a body once and answer every question above.
pub fn scan(source: &str) -> ModuleScan {
    let masked = crate::runtime::mask::mask_source(source);
    let tokens = tokenize(&masked);

    let mut out = ModuleScan::default();
    // Both depth vectors are needed by more than one pass, and computing
    // them here keeps the two passes reading the same numbers.
    let hoist = hoist_depth(&masked, &tokens);

    // First pass: the flags that depend only on the token *shape*.
    for (index, token) in tokens.iter().enumerate() {
        if token.kind == Kind::Identifier {
            let word = word_of(&masked, token);
            match word {
                "module" => out.mentions_module = true,
                "exports" => out.mentions_exports = true,
                "await" => out.references_await = true,
                "__dirname" | "__filename" => out.uses_commonjs_dirnames = true,
                "import" => {
                    let next = tokens.get(index + 1);
                    let after = next.and_then(|token| char_at(&masked, token));
                    match after {
                        // `import.meta` and `import(…)` are expressions and
                        // may appear at any depth; a method named `import`
                        // is preceded by a dot.
                        Some('.') | Some('(') => {}
                        _ if preceded_by_dot(&masked, token.start) => {}
                        _ => out.has_static_module_syntax = true,
                    }
                }
                "type" => {
                    // `import type { … }` / `import type * as ns` /
                    // `export type { … }` / `export type X = …`. The one
                    // spelling that is *not* the modifier is a binding
                    // named `type`: `import type from "x"` and
                    // `import type, { A } from "x"` are legal JavaScript
                    // the engine handles on its own.
                    if let Some(previous) = index.checked_sub(1).and_then(|i| tokens.get(i)) {
                        if matches!(word_of(&masked, previous), "import" | "export") {
                            let is_bound_name = tokens.get(index + 1).is_some_and(|next| {
                                next.kind == Kind::String
                                    || word_of(&masked, next) == "from"
                                    || char_at(&masked, next) == Some(',')
                            });
                            if !is_bound_name {
                                out.has_type_only_syntax = true;
                            }
                        }
                    }
                }
                "export" if depth_before(&tokens, index) == 0 => {
                    out.has_static_module_syntax = true;
                    if tokens
                        .get(index + 1)
                        .is_some_and(|token| word_of(&masked, token) == "default")
                    {
                        out.has_default_export = true;
                    }
                }
                _ => {}
            }
        }
        // `module.exports` / `module["exports"]` — any depth: an ES module
        // has no reason to read an `exports` property off a binding named
        // `module`, and the CommonJS idiom is written inside an IIFE often
        // enough that a depth-zero-only test would miss it.
        if token.kind == Kind::Identifier && word_of(&masked, token) == "module" {
            if let Some(next) = tokens.get(index + 1) {
                if matches!(char_at(&masked, next), Some('.') | Some('[')) {
                    out.refers_to_module_member = true;
                }
            }
        }
        // A `require("./x")` the module always runs is the only one the
        // transform can hoist. A call that may never run must stay where
        // it is: hoisting it would resolve a specifier the author
        // guarded with `try` / `catch` precisely because it may not exist
        // (`require("./nope.js")` is how an optional dependency is
        // probed), and it would move the call to before the code that
        // decides whether to make it.
        //
        // "May never run" is [`hoist_depth`] == 0, not bracket depth
        // == 0. `tslib_1.__importStar(require("./core/error.js"))` sits
        // at bracket depth 1 because it is a call argument, and it is the
        // shape every TypeScript-compiled CommonJS package uses — depth
        // 0 alone drops all six of them from `@anthropic-ai/sdk`'s
        // `client.js`, and the module then fails at run time with
        // `Cannot find module` from the generated `require` shim.
        if token.kind == Kind::Identifier
            && word_of(&masked, token) == "require"
            && hoist[index] == 0
            && !preceded_by_dot(&masked, token.start)
        {
            let open = tokens.get(index + 1);
            let literal = tokens.get(index + 2);
            if open.is_some_and(|token| char_at(&masked, token) == Some('('))
                && literal.is_some_and(|token| token.kind == Kind::String)
            {
                if let Some(value) = literal.and_then(|token| string_literal(source, token)) {
                    push_unique(&mut out.require_specifiers, value);
                }
            }
        }
    }

    // Second pass: the depth-zero `require(…)` / `exports.…` idioms, and
    // the declared names, which need the statement context the token
    // stream alone does not carry.
    let depth = depths(&tokens);
    for (index, token) in tokens.iter().enumerate() {
        if token.kind != Kind::Identifier {
            continue;
        }
        let word = word_of(&masked, token);
        if word == "require" && hoist[index] == 0 {
            if let Some(next) = tokens.get(index + 1) {
                if char_at(&masked, next) == Some('(') && !preceded_by_dot(&masked, token.start) {
                    out.has_top_level_cjs_call = true;
                }
            }
        }
        if word == "exports" && depth[index] == 0 {
            if let Some(next) = tokens.get(index + 1) {
                if matches!(char_at(&masked, next), Some('.') | Some('[')) {
                    out.has_top_level_cjs_call = true;
                }
            }
        }
    }

    out.top_level_bindings = declared_names(&masked, &tokens, &depth);
    out.imported_locals = imported_locals(&masked, &tokens, &depth);
    out.module_export_names = export_names(source, &masked, &tokens, &depth);
    out
}

impl ModuleScan {
    /// Whether this body is CommonJS-shaped and therefore needs the
    /// CommonJS → ESM transform.
    ///
    /// The one judgement the whole pipeline turns on, so it lives here
    /// rather than at the call site: a wrong answer either leaves a
    /// `module.exports`-using body to die on `module is not defined`, or
    /// rewrites a working ES module into one that redeclares the author's
    /// own binding.
    ///
    /// * a static `import` / `export` statement is ESM *unless* the body
    ///   also calls `require(…)` at top level, which is the shape a
    ///   bundler emits for a module that is still CommonJS underneath;
    /// * a body that binds `require` itself is using its own function, so
    ///   its calls are not evidence — `const require = createRequire(...)`
    ///   is the standard ESM spelling of a require;
    /// * otherwise `module.exports`, `__dirname` / `__filename`, or a
    ///   top-level `require(…)` call makes it CommonJS.
    pub fn is_commonjs(&self) -> bool {
        let cjs_require_call =
            self.has_top_level_cjs_call && !self.top_level_bindings.contains("require");
        if self.has_static_module_syntax {
            return cjs_require_call;
        }
        cjs_require_call || self.refers_to_module_member || self.uses_commonjs_dirnames
    }
}

/// Whether a body declares `name` as a top-level binding.
pub fn declares_at_top_level(scan: &ModuleScan, name: &str) -> bool {
    scan.top_level_bindings.contains(name)
}

impl ModuleScan {
    /// Every name the body binds at top level *or* imports. A name in this
    /// set belongs to the author, so the CommonJS transform must never
    /// declare a second binding for it.
    pub fn declared_names(&self) -> BTreeSet<String> {
        let mut out = self.top_level_bindings.clone();
        out.extend(self.imported_locals.iter().cloned());
        out
    }

    /// Whether the body *reads* a CommonJS wrapper name it does not
    /// provide itself.
    ///
    /// Node gives every CommonJS module `module`, `exports`, `require`,
    /// `__dirname` and `__filename`, and a bundled extension reads them
    /// without ever assigning `module.exports` — `String(module ===
    /// undefined)` in a capability probe, `__dirname` in a path join. Those
    /// bodies have no CommonJS *marker* for [`ModuleScan::is_commonjs`] to
    /// find, so without this the names are `ReferenceError`s.
    ///
    /// The answer is per name, not all-or-nothing: a body that imports
    /// `module` from `node:module` owns that name and keeps its own
    /// binding, while `require` is still injected.
    pub fn needs_commonjs_names(&self) -> bool {
        let declared = self.declared_names();
        let wants_module = self.mentions_module && !declared.contains("module");
        let wants_exports = self.mentions_exports && !declared.contains("exports");
        // Only a call the transform will actually rewrite needs the
        // injected `require`. A `require(…)` inside a function is reached
        // through the table the transform emits, and one in an ES module
        // that binds its own `require` is somebody else's function.
        let wants_require = self.has_top_level_cjs_call && !declared.contains("require");
        wants_module || wants_exports || wants_require || self.uses_commonjs_dirnames
    }

    /// Whether the body needs the CommonJS → ESM transform at all — either
    /// because it is CommonJS-shaped or because it reads the wrapper names.
    pub fn requires_cjs_transform(&self) -> bool {
        self.is_commonjs() || self.needs_commonjs_names()
    }
}

fn word_of<'a>(masked: &'a str, token: &Token) -> &'a str {
    if token.kind != Kind::Identifier {
        return "";
    }
    masked.get(token.start..token.end).unwrap_or("")
}

fn char_at(masked: &str, token: &Token) -> Option<char> {
    masked.get(token.start..token.end)?.chars().next()
}

/// Whether the byte before `start` is a `.`, i.e. the identifier is a
/// property access rather than a keyword.
fn preceded_by_dot(masked: &str, start: usize) -> bool {
    let bytes = masked.as_bytes();
    let mut cursor = start;
    while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
        cursor -= 1;
    }
    cursor > 0 && bytes[cursor - 1] == b'.'
}

/// The bracket depth *before* `index` is consumed, so a `{` at index `i`
/// reports the depth it opens from.
fn depth_before(tokens: &[Token], index: usize) -> i32 {
    let mut depth = 0i32;
    for token in &tokens[..index] {
        match char_at_raw(token) {
            Some('{') | Some('(') | Some('[') => depth += 1,
            Some('}') | Some(')') | Some(']') => depth = (depth - 1).max(0),
            _ => {}
        }
    }
    depth
}

/// The bracket depth at every token index, with `{` reporting the depth it
/// opens from and `}` the depth it closes to.
fn depths(tokens: &[Token]) -> Vec<i32> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut depth = 0i32;
    for token in tokens {
        match char_at_raw(token) {
            Some('{') | Some('(') | Some('[') => {
                out.push(depth);
                depth += 1;
            }
            Some('}') | Some(')') | Some(']') => {
                out.push(depth);
                depth = (depth - 1).max(0);
            }
            _ => out.push(depth),
        }
    }
    out
}

/// The bracket character a token *is*, for punctuation only.
fn char_at_raw(token: &Token) -> Option<char> {
    if token.kind == Kind::Other && token.end == token.start + 1 {
        return Some(token.byte as char);
    }
    None
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !list.contains(&value) {
        list.push(value);
    }
}

/// Read a string token's value from the *original* source: the mask blanks
/// string bodies, so only the unmasked text still holds the characters.
fn string_literal(source: &str, token: &Token) -> Option<String> {
    let bytes = source.as_bytes();
    let quote = *bytes.get(token.start)?;
    if quote != b'\'' && quote != b'"' {
        return None;
    }
    let mut out = String::new();
    let mut cursor = token.start + 1;
    while cursor < token.end {
        let byte = bytes[cursor];
        if byte == b'\\' && cursor + 1 < token.end {
            let escaped = bytes[cursor + 1];
            out.push(match escaped {
                b'n' => '\n',
                b't' => '\t',
                b'r' => '\r',
                other => char::from_u32(u32::from(other)).unwrap_or(other as char),
            });
            cursor += 2;
            continue;
        }
        if byte == quote {
            break;
        }
        // Multi-byte UTF-8 characters survive as themselves.
        let rest = &source[cursor..token.end];
        let ch = rest.chars().next()?;
        out.push(ch);
        cursor += ch.len_utf8();
    }
    Some(out)
}

/// Names bound by a top-level declaration, including destructuring.
fn declared_names(masked: &str, tokens: &[Token], depth: &[i32]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        if depth[index] != 0 || token.kind != Kind::Identifier {
            index += 1;
            continue;
        }
        let word = word_of(masked, &token);
        match word {
            "function" | "class" => {
                if let Some(name) = tokens.get(index + 1) {
                    if name.kind == Kind::Identifier {
                        insert_word(masked, name, &mut out);
                    }
                }
                index += 1;
            }
            "const" | "let" | "var" => {
                // `const { a, b: { c } } = …`, `const [a, , b] = …`, and
                // the plain `const name = …`. All of them bind names that
                // a nested scope must not clobber, so all of them are read.
                let mut cursor = index + 1;
                let mut nesting = 0i32;
                while cursor < tokens.len() {
                    let current = tokens[cursor];
                    match char_at_raw(&current) {
                        Some('{') | Some('[') => nesting += 1,
                        Some('}') | Some(']') => nesting -= 1,
                        Some('=') if nesting == 0 => break,
                        Some(',') if nesting == 0 => break,
                        Some(';') if nesting == 0 => break,
                        _ => {}
                    }
                    if current.kind == Kind::Identifier && !is_keyword(word_of(masked, &current)) {
                        // `{ a: b }` binds `b`, not `a`; `{ a, b }` binds
                        // both. A colon inside the pattern flips the next
                        // identifier from a key to a binding.
                        let previous = cursor.checked_sub(1).and_then(|i| tokens.get(i));
                        let was_key = previous
                            .is_some_and(|token| char_at_raw(token) == Some(':') && nesting > 0);
                        if !was_key {
                            insert_word(masked, &current, &mut out);
                        }
                    }
                    if nesting < 0 {
                        break;
                    }
                    cursor += 1;
                }
                index = cursor;
            }
            _ => index += 1,
        }
    }
    out
}

/// Local names bound by every static `import` statement.
///
/// Handles the four clause shapes a real package ships: a default binding,
/// a namespace binding, a named list (with `as` renames), and a default
/// followed by either. A `type`-only clause binds nothing, and a
/// side-effect import (`import "x"`) has no clause at all.
fn imported_locals(masked: &str, tokens: &[Token], depth: &[i32]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut index = 0;
    while index < tokens.len() {
        if depth[index] != 0 || word_of(masked, &tokens[index]) != "import" {
            index += 1;
            continue;
        }
        index += 1;
        let Some(first) = tokens.get(index) else {
            break;
        };
        // `import "x"` — nothing bound.
        if first.kind == Kind::String {
            continue;
        }
        if first.kind == Kind::Template {
            continue;
        }
        if word_of(masked, first) == "type" {
            // `import type { A } from "x"` erases; `import type, { A }`
            // binds `type` as the default and is not a type-only clause.
            if tokens
                .get(index + 1)
                .is_none_or(|next| char_at(masked, next) != Some(','))
            {
                continue;
            }
        }
        // Read the clause up to the `from` string.
        let mut nesting = 0i32;
        let mut expect_default = true;
        while index < tokens.len() {
            let token = tokens[index];
            match char_at(masked, &token) {
                Some('{') => {
                    nesting += 1;
                    index += 1;
                    continue;
                }
                Some('}') => {
                    nesting -= 1;
                    index += 1;
                    continue;
                }
                Some(',') if nesting == 0 => {
                    expect_default = false;
                    index += 1;
                    continue;
                }
                _ => {}
            }
            if token.kind == Kind::String && nesting == 0 {
                break;
            }
            if token.kind == Kind::Identifier {
                let word = word_of(masked, &token);
                let as_name = index > 0 && word_of(masked, &tokens[index - 1]) == "as";
                if word == "as" || word == "from" {
                    index += 1;
                    continue;
                }
                if word == "*" {
                    index += 1;
                    continue;
                }
                if as_name {
                    out.insert(word.to_string());
                    index += 1;
                    continue;
                }
                if nesting > 0 {
                    // `{ a, b }` — the name itself is the binding. A
                    // following `as` renames it, and the rename wins.
                    let renamed = tokens
                        .get(index + 1)
                        .is_some_and(|next| word_of(masked, next) == "as");
                    if !renamed {
                        out.insert(word.to_string());
                    }
                    index += 1;
                    continue;
                }
                // The default binding, or the name after `* as`. It is the
                // only thing bound outside the braces, and the loop below
                // sees at most two of them (`a, * as ns`).
                if expect_default || index > 0 {
                    out.insert(word.to_string());
                }
                index += 1;
                continue;
            }
            index += 1;
        }
    }
    out
}

/// The names one module binds from one specifier.
///
/// Used to build the stub module for an *optional* dependency: a real ES
/// module has a static export list, so `import { cyan } from "chalk"`
/// fails to link when `chalk` is not there unless the stub declares
/// `cyan`. The only place that name exists is the importing module's own
/// clause, which is what this reads.
///
/// Returns the names in source order, de-duplicated. A side-effect import
/// (`import "x"`) binds nothing, and the default binding is reported as
/// `"default"`.
pub fn import_names_for(source: &str, specifier: &str) -> Vec<String> {
    let masked = crate::runtime::mask::mask_source(source);
    let tokens = tokenize(&masked);
    let mut out: Vec<String> = Vec::new();
    let mut index = 0;

    while index < tokens.len() {
        if word_of(&masked, &tokens[index]) != "import"
            || preceded_by_dot(&masked, tokens[index].start)
        {
            index += 1;
            continue;
        }
        // Find the specifier string that ends this statement.
        let mut cursor = index + 1;
        let mut specifier_token = None;
        while cursor < tokens.len() {
            let token = tokens[cursor];
            if token.kind == Kind::Identifier {
                let word = word_of(&masked, &token);
                if word == "from" {
                    if let Some(next) = tokens.get(cursor + 1) {
                        if next.kind == Kind::String {
                            specifier_token = Some(*next);
                        }
                    }
                    break;
                }
            }
            if token.kind == Kind::String {
                specifier_token = Some(token);
                break;
            }
            if token.kind == Kind::Identifier && word_of(&masked, &token) == "export" {
                break;
            }
            // A statement boundary: a new `import` / `export`, or a
            // declaration keyword, means this clause never named a
            // specifier.
            if matches!(char_at(&masked, &token), Some(';')) {
                break;
            }
            cursor += 1;
        }
        let Some(found_specifier) = specifier_token else {
            index += 1;
            continue;
        };
        let matched =
            string_literal(source, &found_specifier).is_some_and(|value| value == specifier);
        if matched {
            collect_import_names(&masked, &tokens, index + 1, found_specifier.start, &mut out);
        }
        index = cursor + 1;
    }
    out
}

/// One name a static import binds, with the specifier it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedName {
    /// The module the name is imported from, exactly as written.
    pub specifier: String,
    /// The *exported* name — the one the module has to declare. An `as`
    /// rename reports the original, because that is the name the module
    /// namespace is keyed by.
    pub exported: String,
    /// Whether the clause is a namespace import (`import * as ns`), which
    /// binds whatever the module declares rather than one name.
    pub namespace: bool,
}

/// Every name every static `import` in `source` binds, in source order.
///
/// The link-time check uses this: a named import of a name the target
/// module does not declare is a link-time error in real ESM, and the only
/// place the imported name is known is here, before the engine links.
///
/// **Value positions only.** A `type`-only clause binds nothing at
/// run time — `import type { Model } from "@earendil-works/pi-ai"` is
/// erased before the engine sees the module, and `Model` is an
/// interface, so the module has nothing to answer. Reporting it would
/// make the linker reject exactly the file shape every extension uses.
/// The pipeline does not depend on this today, because
/// `check_virtual_imports` runs on the *compiled* body and SWC has
/// already erased the clause by then; it is stated here because the
/// function is also the corpus gate's extractor
/// (`tests/sdk_corpus_imports.rs`), which reads raw `.ts` sources where
/// the clause is still present.
pub fn typed_import_names_for(source: &str) -> Vec<ImportedName> {
    let masked = crate::runtime::mask::mask_source(source);
    let tokens = tokenize(&masked);
    let mut out = Vec::new();
    let mut index = 0;

    while index < tokens.len() {
        if word_of(&masked, &tokens[index]) != "import"
            || preceded_by_dot(&masked, tokens[index].start)
        {
            index += 1;
            continue;
        }
        // `import.meta.url` and `import(…)` are expressions, not
        // statements. Left alone, the search below runs forward from one
        // to the next string literal in the file and reports every
        // identifier in between as an import of *that* specifier — so
        // `createJiti(import.meta.url, { tryNative: false, … })` reads
        // as an import of `tryNative`, `false` and the rest from
        // whatever string comes next. The same guard is in `scan`'s
        // first pass; it has to be here too, because this is what the
        // linker and the corpus gate both read.
        if tokens
            .get(index + 1)
            .is_some_and(|next| matches!(char_at(&masked, next), Some('.') | Some('(')))
        {
            index += 1;
            continue;
        }
        // Find this statement's specifier string.
        let mut cursor = index + 1;
        let mut specifier_token = None;
        while cursor < tokens.len() {
            let token = tokens[cursor];
            if token.kind == Kind::Identifier && word_of(&masked, &token) == "from" {
                if let Some(next) = tokens.get(cursor + 1) {
                    if next.kind == Kind::String {
                        specifier_token = Some(*next);
                    }
                }
                break;
            }
            if token.kind == Kind::String {
                specifier_token = Some(token);
                break;
            }
            if matches!(char_at(&masked, &token), Some(';')) {
                break;
            }
            cursor += 1;
        }
        let Some(found) = specifier_token else {
            index += 1;
            continue;
        };
        let Some(specifier) = string_literal(source, &found) else {
            index = cursor + 1;
            continue;
        };
        let mut names = Vec::new();
        collect_import_names(&masked, &tokens, index + 1, found.start, &mut names);
        let namespace = tokens[index + 1..]
            .iter()
            .take_while(|token| token.start < found.start)
            .any(|token| char_at(&masked, token) == Some('*'));
        for name in names {
            out.push(ImportedName {
                specifier: specifier.clone(),
                exported: name,
                namespace,
            });
        }
        index = cursor + 1;
    }
    out
}

/// Names bound by the clause that ends at `end`.
fn collect_import_names(
    masked: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
    out: &mut Vec<String>,
) {
    let mut names: Vec<String> = Vec::new();
    let mut index = start;
    let mut nesting = 0i32;
    let mut default_seen = false;
    // `import { type A, B }` — the `type` marks the *one* name that
    // follows it, not the rest of the clause.
    let mut type_only_next = false;
    while index < tokens.len() && tokens[index].start < end {
        let token = tokens[index];
        if token.kind == Kind::String {
            break;
        }
        match char_at(masked, &token) {
            Some('{') => {
                nesting += 1;
                index += 1;
                continue;
            }
            Some('}') => {
                nesting -= 1;
                index += 1;
                continue;
            }
            Some(',') if nesting == 0 => {
                default_seen = true;
                index += 1;
                continue;
            }
            _ => {}
        }
        if token.kind == Kind::Identifier {
            let word = word_of(masked, &token);
            if word == "type" {
                // Outside the braces, `import type X from "…"` is a
                // type-only *clause*: nothing in it survives to runtime,
                // and reporting a name for it would make the linker
                // reject a `.ts` file that imports a type from a package
                // which does not export it as a value — the commonest
                // possible false failure, because `import type { Model }
                // from "@earendil-works/pi-ai"` is what every extension
                // writes and `Model` is an interface.
                if nesting == 0 {
                    return;
                }
                type_only_next = true;
                index += 1;
                continue;
            }
            if matches!(word, "from" | "as" | "*") {
                index += 1;
                continue;
            }
            let after_as = index > 0 && word_of(masked, &tokens[index - 1]) == "as";
            if after_as {
                if nesting == 0 {
                    // Outside the braces `as` only ever follows `*`, so this
                    // name is a namespace binding and is reported as itself.
                    names.push(word.to_string());
                }
                // Inside the braces it is a rename: `{ a as b }` exports
                // `a`, and `b` is the importing module's own spelling.
                index += 1;
                continue;
            }
            if nesting > 0 {
                if type_only_next {
                    type_only_next = false;
                } else {
                    names.push(word.to_string());
                }
                index += 1;
                continue;
            }
            // Outside the braces: the default binding, or the name after
            // `* as`. The default is reported as `default` because that is
            // the export a stub has to declare for it.
            let namespace = index > start
                && tokens
                    .get(index.wrapping_sub(1))
                    .is_some_and(|previous| word_of(masked, previous) == "as");
            if namespace {
                names.push(word.to_string());
            } else if !default_seen {
                names.push("default".to_string());
            } else {
                names.push(word.to_string());
            }
            index += 1;
            continue;
        }
        index += 1;
    }
    for name in names {
        if !out.contains(&name) {
            out.push(name);
        }
    }
}

fn insert_word(masked: &str, token: &Token, out: &mut BTreeSet<String>) {
    let word = word_of(masked, token);
    if !word.is_empty() {
        out.insert(word.to_string());
    }
}

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "const"
            | "let"
            | "var"
            | "function"
            | "class"
            | "return"
            | "typeof"
            | "new"
            | "delete"
            | "void"
            | "in"
            | "of"
            | "instanceof"
            | "this"
            | "super"
            | "await"
            | "yield"
            | "async"
            | "static"
            | "get"
            | "set"
    )
}

/// Property names of `module.exports = { … }` and `exports.name = …`.
fn export_names(source: &str, masked: &str, tokens: &[Token], depth: &[i32]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (index, token) in tokens.iter().enumerate() {
        if token.kind != Kind::Identifier {
            continue;
        }
        let word = word_of(masked, token);
        if word == "exports" {
            if let Some(next) = tokens.get(index + 1) {
                if char_at(masked, next) == Some('.') {
                    if let Some(name) = tokens.get(index + 2) {
                        if name.kind == Kind::Identifier {
                            insert_word(masked, name, &mut out);
                        }
                    }
                }
            }
        }
        if word == "module" {
            // `module.exports = { … }`
            let is_exports = tokens
                .get(index + 1)
                .is_some_and(|next| char_at(masked, next) == Some('.'))
                && tokens
                    .get(index + 2)
                    .is_some_and(|name| word_of(masked, name) == "exports");
            if !is_exports {
                continue;
            }
            let mut cursor = index + 3;
            if tokens
                .get(cursor)
                .is_none_or(|t| char_at(masked, t) != Some('='))
            {
                continue;
            }
            cursor += 1;
            if tokens
                .get(cursor)
                .is_none_or(|t| char_at(masked, t) != Some('{'))
            {
                continue;
            }
            let open = tokens[cursor].start;
            let Some(close) = matching_brace(masked, open) else {
                continue;
            };
            collect_object_keys(&masked[open + 1..close], &source[open + 1..close], &mut out);
            let _ = depth;
        }
    }
    out
}

fn matching_brace(masked: &str, open: usize) -> Option<usize> {
    let bytes = masked.as_bytes();
    let mut depth = 0i32;
    let mut index = open;
    while index < bytes.len() {
        match bytes[index] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// Top-level keys of one object-literal body, reading structure from the
/// mask and a quoted key's characters from the original.
fn collect_object_keys(body: &str, text: &str, out: &mut BTreeSet<String>) {
    let bytes = body.as_bytes();
    let text_bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    let mut expect_key = true;

    while i < bytes.len() {
        let byte = bytes[i];
        match byte {
            b'{' | b'(' | b'[' => {
                depth += 1;
                i += 1;
                continue;
            }
            b'}' | b')' | b']' => {
                depth -= 1;
                i += 1;
                continue;
            }
            b',' if depth == 0 => {
                expect_key = true;
                i += 1;
                continue;
            }
            _ => {}
        }
        if depth != 0 || !expect_key {
            i += 1;
            continue;
        }
        if byte.is_ascii_whitespace() || byte == b'*' {
            i += 1;
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            let quote = byte;
            let start = i + 1;
            let mut cursor = start;
            while cursor < text_bytes.len() && text_bytes[cursor] != quote {
                if text_bytes[cursor] == b'\\' {
                    cursor += 1;
                }
                cursor += 1;
            }
            if cursor < text_bytes.len() {
                out.insert(unescape(&text[start..cursor]));
                i = cursor + 1;
                expect_key = false;
                continue;
            }
            break;
        }
        let start = i;
        let mut cursor = start;
        while cursor < bytes.len() && is_ident_byte(bytes[cursor]) {
            cursor += 1;
        }
        if cursor > start {
            out.insert(body[start..cursor].to_string());
            i = cursor;
            expect_key = false;
            continue;
        }
        i += 1;
    }
}

fn unescape(literal: &str) -> String {
    let mut out = String::with_capacity(literal.len());
    let mut chars = literal.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some('\'') => out.push('\''),
            Some('"') => out.push('"'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Split a masked body into tokens. `masked` must be what
/// [`crate::runtime::mask::mask_source`] returned, which is what lets a
/// string's *quotes* be visible while its body is spaces.
fn tokenize(masked: &str) -> Vec<Token> {
    let bytes = masked.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            out.push(Token {
                kind: Kind::Identifier,
                start,
                end: i,
                byte,
            });
            continue;
        }
        if byte == b'\'' || byte == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != byte {
                i += 1;
            }
            i = (i + 1).min(bytes.len());
            out.push(Token {
                kind: Kind::String,
                start,
                end: i,
                byte,
            });
            continue;
        }
        if byte == b'`' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'`' {
                    i += 1;
                    break;
                }
                // `${ … }` was left visible by the masker, so a backtick
                // inside an interpolation must not end the literal.
                if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
                    i += 2;
                    let mut depth = 1;
                    while i < bytes.len() && depth > 0 {
                        match bytes[i] {
                            b'{' => depth += 1,
                            b'}' => depth -= 1,
                            _ => {}
                        }
                        i += 1;
                    }
                    continue;
                }
                i += 1;
            }
            out.push(Token {
                kind: Kind::Template,
                start,
                end: i.min(bytes.len()),
                byte,
            });
            continue;
        }
        // Any other ASCII byte is punctuation or an operator. Non-ASCII
        // bytes cannot start an identifier here (the masker left them
        // alone only inside strings and comments, both blanked), so they
        // are folded into `Other` one byte at a time.
        let mut end = i + 1;
        while end < bytes.len() && (bytes[end] & 0x80) != 0 {
            end += 1;
        }
        out.push(Token {
            kind: Kind::Other,
            start: i,
            end,
            byte,
        });
        i = end;
    }
    out
}

/// How many enclosing blocks at each token can *skip* the code inside.
///
/// This is the question a hoisting transform actually asks, and bracket
/// depth is the wrong proxy for it. A `require` at bracket depth 0 is
/// always run when the module body runs — but so is one at depth 1,
/// 2 or 3, as long as it is only an argument list or an object literal
/// on the way to a call. The disqualifying construct is a **block that
/// defers**: a function body, an `if` / `for` / `while` / `switch` /
/// `catch` / `try` block, or an arrow body. Those are the places where
/// `require("./maybe")` is written to be conditional.
///
/// Each token reports the count as it stands *before* the token, so a
/// `{` reports the depth it opens from — the same convention
/// [`depths`] uses.
fn hoist_depth(masked: &str, tokens: &[Token]) -> Vec<i32> {
    let mut out = vec![0i32; tokens.len()];
    let mut open: Vec<bool> = Vec::new();
    let mut current = 0i32;
    for (index, token) in tokens.iter().enumerate() {
        out[index] = current;
        match char_at_raw(token) {
            Some('{') => {
                let defers = opens_deferred_block(masked, tokens, index);
                open.push(defers);
                if defers {
                    current += 1;
                }
            }
            Some('}') if open.pop() == Some(true) => current -= 1,
            _ => {}
        }
    }
    out
}

/// Whether the `{` at `brace` opens a block whose body may not run.
///
/// The token before a `{` says which of the four shapes this is:
///
/// * `)` — a function / method / arrow-parameter body, or the block of
///   `if` / `for` / `while` / `switch` / `catch`. Every one of them
///   defers, so the `)` case needs no further discrimination.
/// * `=` preceded by `>` — an arrow body.
/// * the keyword `try` / `else` / `finally` / `do` — a block that runs
///   at most once and may not run at all.
/// * anything else — an object literal, a class body, a bare block. A
///   `return { … }` is eager: the object is built on every run.
fn opens_deferred_block(masked: &str, tokens: &[Token], brace: usize) -> bool {
    let Some(prev) = brace.checked_sub(1).and_then(|i| tokens.get(i)) else {
        return false;
    };
    match char_at(masked, prev) {
        Some(')') => true,
        Some('>') => brace
            .checked_sub(2)
            .and_then(|i| tokens.get(i))
            .is_some_and(|arrow| char_at(masked, arrow) == Some('=')),
        _ => {
            prev.kind == Kind::Identifier
                && matches!(word_of(masked, prev), "try" | "else" | "finally" | "do")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_es_module_that_reads_a_module_property_is_not_commonjs() {
        let source = "import module from \"node:module\";\n\
                      export const tag = typeof module.createRequire === \"function\";\n";
        let found = scan(source);
        assert!(
            found.has_static_module_syntax,
            "a real import statement must be seen as ESM"
        );
        assert!(
            found.refers_to_module_member,
            "the marker is still reported; the decision is the caller's"
        );
        assert!(!declares_at_top_level(&found, "module"));
        assert!(declares_at_top_level(&found, "tag"));
    }

    #[test]
    fn a_top_level_arrow_binding_is_declared() {
        let source = "const require = (spec) => \"helper:\" + spec;\nconst module = { tag: 1 };\n";
        let found = scan(source);
        assert!(declares_at_top_level(&found, "require"));
        assert!(declares_at_top_level(&found, "module"));
        assert!(
            !found.has_top_level_cjs_call,
            "a locally bound require is not the CommonJS idiom"
        );
    }

    #[test]
    fn a_nested_arrow_does_not_declare_at_top_level() {
        let found = scan("function f() { const require = (x) => x; }\n");
        assert!(!declares_at_top_level(&found, "require"));
        assert!(declares_at_top_level(&found, "f"));
    }

    #[test]
    fn destructuring_binds_every_name() {
        let found = scan("const { a, b: { c } } = source;\nconst [x, , y] = list;\n");
        for name in ["a", "b", "c", "x", "y"] {
            assert!(declares_at_top_level(&found, name), "missing {name}");
        }
    }

    #[test]
    fn import_type_is_still_a_static_import_signal() {
        let found = scan("import type { Foo } from \"./foo\";\nexport default 1;\n");
        assert!(found.has_static_module_syntax);
        assert!(found.has_default_export);
        assert!(found.has_type_only_syntax);
    }

    #[test]
    fn a_plain_import_is_not_type_only_syntax() {
        assert!(!scan("import { a } from \"./a\";\n").has_type_only_syntax);
        assert!(!scan("import a from \"./a\";\n").has_type_only_syntax);
    }

    #[test]
    fn an_imported_name_counts_as_declared() {
        let found = scan("import module from \"node:module\";\nmodule.createRequire(x);\n");
        assert!(found.imported_locals.contains("module"));
        assert!(found.declared_names().contains("module"));
        assert!(!found.needs_commonjs_names());
    }

    #[test]
    fn reading_module_without_declaring_it_needs_the_wrapper_names() {
        let found = scan(
            "const require = (spec) => \"helper:\" + spec;\n\
             export const tag = require(\"node:path\") + String(module === undefined);\n",
        );
        assert!(found.imported_locals.is_empty());
        assert!(found.needs_commonjs_names());
        assert!(found.requires_cjs_transform());
        // The name the body *does* provide is not injected a second time.
        assert!(!found.is_commonjs());
    }

    #[test]
    fn a_body_with_no_wrapper_names_needs_nothing() {
        let found = scan("export const x = 1;\n");
        assert!(!found.needs_commonjs_names());
        assert!(!found.requires_cjs_transform());
    }

    #[test]
    fn imported_locals_cover_every_clause_shape() {
        let cases = [
            ("import a from \"x\";", vec!["a"]),
            ("import * as ns from \"x\";", vec!["ns"]),
            ("import { a, b as c } from \"x\";", vec!["a", "c"]),
            ("import a, { b } from \"x\";", vec!["a", "b"]),
            ("import a, * as ns from \"x\";", vec!["a", "ns"]),
            ("import \"x\";", vec![]),
        ];
        for (source, expected) in cases {
            let found = scan(source);
            let actual: Vec<String> = found.imported_locals.into_iter().collect();
            assert_eq!(actual, expected, "for {source}");
        }
    }

    #[test]
    fn typed_import_names_report_the_exported_name() {
        let source = "import { join as aliased } from \"node:path\";\n\
                      import chalk from \"chalk\";\n\
                      import * as ns from \"pkg\";\n";
        let found = typed_import_names_for(source);
        let pairs: Vec<(String, String, bool)> = found
            .into_iter()
            .map(|name| (name.specifier, name.exported, name.namespace))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("node:path".to_string(), "join".to_string(), false),
                ("chalk".to_string(), "default".to_string(), false),
                ("pkg".to_string(), "ns".to_string(), true),
            ]
        );
    }

    /// The scanner is only as good as the masker it walks. A template whose
    /// interpolation holds a regex backtick (`` `${x.replace(/`/g, "")}` ``)
    /// used to confuse the tokenizer into opening a phantom template that
    /// swallowed everything after it — so on a real bundle the SDK import,
    /// thousands of lines down, was never seen and never checked. This pins
    /// the whole path: the import after the template must be reported.
    #[test]
    fn imports_after_a_template_with_a_regex_backtick_are_still_found() {
        let source = "const a = `${v.replace(/`/g, \"'\")}`;\n\
                      import { buildSessionContext } from \"@earendil-works/pi-coding-agent\";\n";
        let found = typed_import_names_for(source);
        let pairs: Vec<(String, String)> = found
            .into_iter()
            .map(|name| (name.specifier, name.exported))
            .collect();
        assert_eq!(
            pairs,
            vec![(
                "@earendil-works/pi-coding-agent".to_string(),
                "buildSessionContext".to_string(),
            )],
            "the import after the template was swallowed"
        );
    }

    #[test]
    fn import_names_for_one_specifier() {
        let source = "import chalk from \"some-unbundled-pkg\";\n\
                      import { cyan, bold } from \"some-unbundled-pkg\";\n\
                      import * as everything from \"some-unbundled-pkg\";\n\
                      import { join as aliased } from \"@acme/never-shipped\";\n\
                      import other from \"elsewhere\";\n";
        let names = import_names_for(source, "some-unbundled-pkg");
        assert_eq!(names, vec!["default", "cyan", "bold", "everything"]);
        // A `* as` namespace is not a name the stub can declare, but the
        // clause's own shape still has to be read without picking up the
        // next statement.
        assert_eq!(
            import_names_for(source, "@acme/never-shipped"),
            vec!["join".to_string()]
        );
        assert!(import_names_for(source, "not-imported").is_empty());
    }

    #[test]
    fn a_side_effect_import_binds_nothing() {
        assert!(import_names_for("import \"optional-pkg\";\n", "optional-pkg").is_empty());
    }

    #[test]
    fn a_binding_named_type_is_not_the_modifier() {
        // `import type from "x"` (no clause) imports a binding called
        // `type`. It is legal JavaScript and the engine handles it, so the
        // strip pass must not be asked to rescue it.
        assert!(!scan("import type from \"./x\";\n").has_type_only_syntax);
    }

    #[test]
    fn import_meta_and_dynamic_import_are_not_statements() {
        let found = scan("const u = import.meta.url;\nconst d = import(\"./x.mjs\");\n");
        assert!(!found.has_static_module_syntax);
    }

    #[test]
    fn a_method_named_import_is_not_a_statement() {
        let found = scan("registry.import(\"x\");\n");
        assert!(!found.has_static_module_syntax);
    }

    #[test]
    fn require_specifiers_come_from_literal_calls_only() {
        let found = scan("const a = require(\"./a.cjs\");\nconst b = require(name);\n");
        assert_eq!(found.require_specifiers, vec!["./a.cjs".to_string()]);
        assert!(found.has_top_level_cjs_call);
    }

    /// Only a top-level `require` can be hoisted into a static import. A
    /// nested one is often *deliberately* unresolvable — `try {
    /// require("./optional") } catch {}` is how an optional dependency is
    /// probed — so hoisting it would fail the load on a module the author
    /// was ready to do without.
    #[test]
    fn a_require_inside_a_function_is_not_hoisted() {
        let found = scan("export function f() { return require(\"./x\"); }\n");
        assert!(!found.has_top_level_cjs_call);
        assert!(
            found.require_specifiers.is_empty(),
            "got {:?}",
            found.require_specifiers
        );
    }

    #[test]
    fn module_exports_object_literal_reports_its_keys() {
        let found = scan("module.exports = { parse, stringify: 1, \"quoted-key\": 2 };\n");
        let names: Vec<String> = found.module_export_names.into_iter().collect();
        assert_eq!(names, vec!["parse", "quoted-key", "stringify"]);
    }

    #[test]
    fn exports_dot_assignments_report_their_names() {
        let found = scan("exports.alpha = 1;\nexports[\"beta\"] = 2;\n");
        let names: Vec<String> = found.module_export_names.into_iter().collect();
        assert_eq!(names, vec!["alpha"]);
    }

    #[test]
    fn dirname_and_await_are_reported() {
        let found = scan("const p = __dirname + __filename;\nasync function f() { await g(); }\n");
        assert!(found.uses_commonjs_dirnames);
        assert!(found.references_await);
    }

    #[test]
    fn a_string_mentioning_require_is_not_a_call() {
        let found = scan("const prose = \"require('x')\";\n");
        assert!(!found.has_top_level_cjs_call);
        assert!(found.require_specifiers.is_empty());
    }

    /// The shape every TypeScript-compiled CommonJS package uses. A
    /// `require` that is a call *argument* still runs when the module
    /// body runs, so it must be hoisted; bracket depth alone put it at 1
    /// and dropped six specifiers from `@anthropic-ai/sdk`'s `client.js`.
    #[test]
    fn a_require_passed_as_a_call_argument_is_still_top_level() {
        let source = "const E = tslib_1.__importStar(require(\"./core/error.js\"));\n\
                      const A = tslib_1.__importStar(require(\"./core/api.js\"));\n";
        let found = scan(source);
        assert_eq!(
            found.require_specifiers,
            vec!["./core/error.js".to_string(), "./core/api.js".to_string()],
            "got {:?}",
            found.require_specifiers
        );
        assert!(found.has_top_level_cjs_call);
    }

    /// The rule the hoist depth encodes: a block that may not run still
    /// blocks the hoist. `try { require("./maybe") } catch {}` is how an
    /// optional dependency is probed, and a static import would fail the
    /// whole module at link time.
    #[test]
    fn a_require_in_a_deferred_block_is_not_hoisted() {
        for source in [
            "try { require(\"./optional\"); } catch (e) {}\n",
            "function load() { return require(\"./lazy\"); }\n",
            "if (flag) { require(\"./conditional\"); }\n",
            "for (const x of xs) { require(\"./each\"); }\n",
            "const f = () => { require(\"./arrow\"); };\n",
        ] {
            let found = scan(source);
            assert!(
                found.require_specifiers.is_empty(),
                "hoisted out of a deferred block: {source:?} -> {:?}",
                found.require_specifiers
            );
        }
    }

    /// The counterpart: an object literal and a `return { … }` are eager.
    /// A `require` inside one is on the path to a value the module is
    /// building right now, not behind a decision.
    #[test]
    fn a_require_in_an_object_literal_is_top_level() {
        let found = scan("const config = { client: require(\"./client\") };\n");
        assert_eq!(found.require_specifiers, vec!["./client".to_string()]);
    }

    /// A `type` clause binds nothing at run time. `Model` is an
    /// interface, `import type { Model } from "@earendil-works/pi-ai"`
    /// is erased before the engine links, and reporting the name made
    /// the linker — and the corpus gate — reject the commonest import
    /// shape an extension has.
    #[test]
    fn a_type_only_clause_reports_no_names() {
        let found = typed_import_names_for(
            "import type { Model } from \"@earendil-works/pi-ai\";\nimport type Default from \"x\";\n",
        );
        assert!(found.is_empty(), "got {found:?}");

        // The mixed form: `type` marks the one name it precedes, not the
        // rest of the clause.
        let found = typed_import_names_for(
            "import { type Model, calculateCost } from \"@earendil-works/pi-ai\";\n",
        );
        let names: Vec<&str> = found.iter().map(|i| i.exported.as_str()).collect();
        assert_eq!(names, vec!["calculateCost"], "got {found:?}");
    }

    /// `import.meta.url` is an expression. Read as a statement, the search
    /// for the specifier runs to the next string literal in the file and
    /// reports every identifier in between as an import of it — so
    /// `createJiti(import.meta.url, { tryNative: false })` claimed to
    /// import `tryNative` and `false` from whatever string followed.
    #[test]
    fn import_meta_is_not_an_import_statement() {
        let found = typed_import_names_for(
            "const jiti = createJiti(import.meta.url, { tryNative: false });\n\
             const label = \"@earendil-works/pi-agent-core\";\n",
        );
        assert!(found.is_empty(), "got {found:?}");
    }

    /// A dynamic `import(…)` names its specifier at run time, so it is
    /// the loader's business and not the static check's.
    #[test]
    fn a_dynamic_import_is_not_a_static_one() {
        let found = typed_import_names_for("const m = await import(\"@earendil-works/pi-ai\");\n");
        assert!(found.is_empty(), "got {found:?}");
    }

    #[test]
    fn a_template_interpolation_does_not_end_the_literal() {
        let found = scan("const s = `a${`b`}c`;\nconst x = 1;\n");
        assert!(declares_at_top_level(&found, "s"));
        assert!(declares_at_top_level(&found, "x"));
    }
}
