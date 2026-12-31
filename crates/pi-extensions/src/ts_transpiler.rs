//! TypeScript / TSX → JavaScript transpilation.
//!
//! The upstream pi TypeScript extensions (≈80 of them in
//! `packages/coding-agent/examples/`) are written for `tsc` / `tsx` /
//! `esbuild`. QuickJS — the JS engine embedded in `pi-extensions` —
//! speaks plain ESM JavaScript only. The previous `strip_simple_types`
//! pass only knew how to drop `import type` lines, which left every
//! extension that declared a typed variable, an `interface`, a generic
//! parameter, or a `export const X = …` un-loadable.
//!
//! This module ports the SWC-based transpile pipeline from
//! `pi_agent_rust/src/extensions_js.rs::transpile_typescript_module`, but
//! no longer drives `resolver` / `strip` / codegen by hand. The work is
//! delegated to `swc_ts_fast_strip` — the crates.io release of the pass SWC
//! ships as `@swc/wasm-typescript` and the one Node's own type stripping is
//! modelled on:
//!
//!   1. [`swc_ts_fast_strip::operate`] runs in `Mode::StripOnly`: it parses
//!      with `Syntax::Typescript` (decorators on, TSX on for `.tsx`/`.jsx`)
//!      and rewrites the source text through an edit plan, so the output is
//!      the author's own bytes with the type syntax blanked. Nothing is
//!      reformatted, which keeps every line number in a stack trace honest.
//!   2. A construct strip-only mode *reports* instead of rewriting — `enum`,
//!      `namespace`, a constructor parameter property, `export =` — is
//!      retried through the same crate's `Mode::Transform`, which emits the
//!      runtime object the author meant rather than erasing the declaration.
//!   3. Anything still unparseable is an error: `auto_repair` retries the
//!      source as plain JavaScript and the loader falls back to passing the
//!      original text through.
//!
//! The result is a vanilla ESM source string that the existing
//! shim's `_pi_load_extension` can compile via `new Function(...)`.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};

use swc_common::errors::{DiagnosticBuilder, Emitter as DiagnosticEmitter, Handler, HANDLER};
use swc_common::sync::Lrc;
use swc_common::{FileName, Globals, SourceMap, GLOBALS};
use swc_ecma_ast::{EsVersion, Module as SwcModule};
use swc_ecma_codegen::{text_writer::JsWriter, Emitter as CodegenEmitter};
use swc_ecma_parser::{EsSyntax, Parser as SwcParser, StringInput, Syntax, TsSyntax};
use swc_ts_fast_strip::{
    operate, ErrorCode, Mode, Options as StripOptions, TransformOutput, TsError,
};

use crate::module_cache;

// One SWC `Globals` is created per thread to avoid cross-thread
// pollution of SWC's thread-local state. The `Transform` fallback and the
// plain-JavaScript re-parse both create scope marks, which read it.
thread_local! {
    static SWC_GLOBALS: OnceLock<Globals> = const { OnceLock::new() };
}

/// What kind of source this file is, derived from its extension.
/// Drives both the SWC `Syntax` choice and the loader's CJS/ESM
/// dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// Plain TypeScript.
    TypeScript,
    /// TypeScript with JSX.
    TypeScriptJsx,
    /// Plain JavaScript.
    JavaScript,
    /// JavaScript with JSX.
    JavaScriptJsx,
    /// JSON module, loaded via an import attribute.
    Json,
    /// CommonJS module.
    Cjs,
}

impl SourceKind {
    /// Kind implied by `path`'s extension, or `None` when unrecognised.
    pub fn for_path(path: &Path) -> Option<Self> {
        let ext = path.extension().and_then(|s| s.to_str())?;
        Some(match ext {
            "ts" => Self::TypeScript,
            "tsx" => Self::TypeScriptJsx,
            "cts" => Self::TypeScript, // CJS-flavored TS
            "mts" => Self::TypeScript, // ESM-flavored TS
            "jsx" => Self::JavaScriptJsx,
            "js" => Self::JavaScript,
            "mjs" => Self::JavaScript, // ESM-flavored JS
            "cjs" => Self::Cjs,        // CJS-flavored JS
            "json" => Self::Json,
            _ => return None,
        })
    }

    /// Whether the source needs TypeScript syntax removed.
    pub fn is_typescript(self) -> bool {
        matches!(self, Self::TypeScript | Self::TypeScriptJsx)
    }

    /// Whether JSX syntax is allowed in this source.
    pub fn is_jsx(self) -> bool {
        matches!(self, Self::TypeScriptJsx | Self::JavaScriptJsx)
    }
}

/// Strip TypeScript-only syntax from `source` and return the ESM
/// JavaScript equivalent. Returns the input unchanged for non-TS
/// sources, so callers can pass any extension through the same
/// pipeline.
///
/// `name` is used as the SWC `FileName`; it shows up in error
/// messages and parser recovery output.
///
/// If `cache_dir` is `Some`, this function consults and updates the
/// persistent transpiled-source cache (`module_cache`). A cache hit
/// returns the previously-stored output without re-running SWC.
pub fn transpile(source: &str, name: &str, kind: SourceKind) -> Result<String, String> {
    if !kind.is_typescript() {
        return Ok(source.to_string());
    }
    transpile_with_cache(source, name, kind, None)
}

/// Same as [`transpile`] but with an explicit cache directory. A
/// `Some(dir)` enables the cache; `None` forces a fresh transpile.
pub fn transpile_with_cache(
    source: &str,
    name: &str,
    kind: SourceKind,
    cache_dir: Option<&Path>,
) -> Result<String, String> {
    if !kind.is_typescript() {
        return Ok(source.to_string());
    }
    match cache_dir {
        // The strict variant, not the lenient one: this function answers a
        // helper, and a helper that will not transpile has to fail the load
        // with the transpiler's own message. The lenient form is for the
        // entry file, where the author is looking at the reason.
        Some(dir) => {
            module_cache::try_get_or_insert_with(dir, source, name, || run_swc(source, name, kind))
        }
        None => run_swc(source, name, kind),
    }
}

fn run_swc(source: &str, name: &str, kind: SourceKind) -> Result<String, String> {
    match strip_only(source, name, kind) {
        Ok(code) => Ok(code),
        Err(rejected) if matches!(rejected.code, ErrorCode::UnsupportedSyntax) => {
            tracing::debug!(
                target: "pi_extension",
                path = %name,
                reason = %rejected.detail,
                "strip-only mode declined this construct; running the TypeScript transform",
            );
            transform(source, name, kind).map_err(|err| format!("transpile {name}: {err}"))
        }
        Err(rejected) => Err(format!("transpile {name}: {rejected}")),
    }
}

/// A run the strip-only pass declined. SWC reports these through a
/// diagnostic handler rather than the return value, so the reason comes
/// from the sink the handler was built on.
struct Rejected {
    code: ErrorCode,
    detail: String,
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.detail)
    }
}

/// Strip type-only syntax in place, leaving every other byte of the source
/// where the author put it.
///
/// `enum`, `namespace`, parameter properties and `export =` come back as
/// `UnsupportedSyntax` for [`run_swc`] to retry; everything else — type
/// annotations, interfaces, type aliases, generics, `import type`,
/// accessibility modifiers, `declare` — is rewritten without reprinting
/// the file, so line numbers survive into stack traces.
///
/// The library asserts its own edit plan is well formed; a panic on that
/// assert becomes a rejection rather than an abort of the whole load.
fn strip_only(source: &str, name: &str, kind: SourceKind) -> Result<String, Rejected> {
    match catch_unwind(AssertUnwindSafe(|| {
        run_pass(source, name, kind, Mode::StripOnly)
    })) {
        Ok((Ok(out), _)) => Ok(out.code),
        Ok((Err(err), detail)) => Err(Rejected {
            code: err.code,
            detail: if detail.is_empty() {
                err.message
            } else {
                detail
            },
        }),
        Err(_) => Err(Rejected {
            code: ErrorCode::Unknown,
            detail: "swc strip-only pass panicked".to_string(),
        }),
    }
}

/// The same pass in `Mode::Transform`, which emits runtime code for the
/// constructs strip-only mode refuses: an `enum` becomes the object `tsc`
/// and `tsx` build for it, and a constructor parameter property becomes the
/// assignment it stands for. Erasing them instead (as the previous
/// codegen-based fallback did) produced a file that parsed and then died on
/// `E is not defined`.
fn transform(source: &str, name: &str, kind: SourceKind) -> Result<String, TsError> {
    match catch_unwind(AssertUnwindSafe(|| {
        run_pass(source, name, kind, Mode::Transform)
    })) {
        Ok((Ok(out), _)) => Ok(out.code),
        Ok((Err(err), _)) => Err(err),
        Err(_) => Err(TsError {
            message: "swc TypeScript transform panicked".to_string(),
            code: ErrorCode::Unknown,
        }),
    }
}

/// One `swc_ts_fast_strip` pass, plus whatever it said about what it
/// declined. The diagnostics are collected instead of printed so a failing
/// extension cannot scribble over the interactive UI.
fn run_pass(
    source: &str,
    name: &str,
    kind: SourceKind,
    mode: Mode,
) -> (Result<TransformOutput, TsError>, String) {
    let cm: Lrc<SourceMap> = Lrc::default();
    let sink = DiagnosticSink::default();
    let handler = Handler::with_emitter(false, false, Box::new(sink.clone()));
    let options = StripOptions {
        filename: Some(name.to_string()),
        parser: TsSyntax {
            tsx: kind.is_jsx(),
            decorators: true,
            ..Default::default()
        },
        mode,
        ..Default::default()
    };
    let outcome = SWC_GLOBALS.with(|cell| {
        let globals = cell.get_or_init(Globals::new);
        GLOBALS.set(globals, || {
            // The strip visitor reports through SWC's thread-local `HANDLER`,
            // not through the handler argument. Without this scope it would
            // skip the report entirely and hand back a source that still has
            // the enum in it.
            HANDLER.set(&handler, || {
                operate(&cm, &handler, source.to_string(), options)
            })
        })
    });
    (outcome, sink.take())
}

/// Collects SWC diagnostics as plain text. `Handler::has_errors` is what
/// turns a reported construct into `Err`, but the text is what tells a
/// reader which construct it was.
#[derive(Clone, Default)]
struct DiagnosticSink(Arc<Mutex<Vec<String>>>);

impl DiagnosticSink {
    /// Drain the collected messages, oldest first, joined for one line.
    fn take(&self) -> String {
        match self.0.lock() {
            Ok(mut messages) => {
                let joined = messages.join("; ");
                messages.clear();
                joined
            }
            Err(_) => String::new(),
        }
    }
}

impl DiagnosticEmitter for DiagnosticSink {
    fn emit(&mut self, db: &mut DiagnosticBuilder<'_>) {
        let text = db
            .message
            .iter()
            .map(|message| message.0.as_str())
            .collect::<Vec<_>>()
            .join("");
        if let Ok(mut messages) = self.0.lock() {
            messages.push(text);
        }
    }
}

/// Blank TypeScript-only module syntax that QuickJS refuses to parse.
///
/// `import type { Foo } from "x"` and `export type X = …` reach this host
/// from files whose extension says JavaScript: a bundler emits them while
/// leaving the extension untyped, and a `.d.ts`-adjacent `.js` file is
/// common enough in the installed corpus to matter. QuickJS reads the
/// `type` token as the imported binding and then demands a `from` clause,
/// so the module dies with `from clause expected` and names no cause.
///
/// The clause is blanked rather than deleted, exactly like the hashbang in
/// [`crate::runtime::prepare`]: the replacement is spaces of the same
/// length, so every other offset in the file — and therefore every line
/// number in a stack trace — still names the line the author wrote.
///
/// Only whole statements are handled, and only the two `type` shapes the
/// scanner can prove: a value import that happens to mention `type` in its
/// clause is left alone, and deleting a *binding* named `type` would be a
/// behaviour change rather than an erasure.
pub fn strip_type_only_syntax(source: &str) -> String {
    let masked = crate::runtime::mask::mask_source(source);
    let bytes = masked.as_bytes();
    let mut out: Vec<u8> = source.as_bytes().to_vec();
    let mut i = 0;

    while i < bytes.len() {
        if !starts_statement(&masked, i) {
            i += 1;
            continue;
        }
        if !bytes[i..].starts_with(b"import") && !bytes[i..].starts_with(b"export") {
            i += 1;
            continue;
        }
        let after_keyword = i + 6;
        let mut cursor = after_keyword;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if !bytes[cursor..].starts_with(b"type") {
            i += 6;
            continue;
        }
        // A binding literally named `type` is not the modifier.
        let after_type = cursor + 4;
        let boundary = bytes
            .get(after_type)
            .map(|byte| !is_ident_byte(*byte))
            .unwrap_or(true);
        if !boundary {
            i += 6;
            continue;
        }
        let mut clause = after_type;
        while clause < bytes.len() && bytes[clause].is_ascii_whitespace() {
            clause += 1;
        }
        let is_bound_name = matches!(bytes.get(clause), Some(b'"') | Some(b'\'') | Some(b','))
            || bytes[clause..].starts_with(b"from");
        if is_bound_name {
            i += 6;
            continue;
        }
        // The statement runs to its terminating `;` at depth zero, or to
        // the end of the line when it has none. Everything between is
        // blanked, which erases the clause without moving a byte.
        let end = statement_end(bytes, after_keyword);
        for byte in out.iter_mut().take(end).skip(i) {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
        i = end;
    }

    String::from_utf8(out).unwrap_or_else(|_| source.to_string())
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Whether the byte at `i` starts a statement: preceded by nothing but
/// whitespace, `;`, `{`, `}` or a newline.
fn starts_statement(masked: &str, i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let bytes = masked.as_bytes();
    if is_ident_byte(bytes[i - 1]) || matches!(bytes[i - 1], b'.' | b'$') {
        return false;
    }
    true
}

/// The offset just past the statement that starts at `from`, honouring a
/// trailing `;` and stopping at a newline when there is none.
fn statement_end(bytes: &[u8], from: usize) -> usize {
    let mut depth = 0i32;
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => depth -= 1,
            b';' if depth <= 0 => return i + 1,
            b'\n' if depth <= 0 => return i,
            _ => {}
        }
        i += 1;
    }
    i
}

/// JSON module → ESM. JSON files export their parsed value as the
/// `default` export so they look like `import data from "./foo.json"`.
/// A JSON file, as the ESM module `import … with { type: "json" }` means.
///
/// The default export is the whole value, and each own top-level key that
/// is a usable identifier is *also* a named export — that is Node's
/// `import { version } from "./package.json" with { type: "json" }`, and
/// packages in the corpus write it that way. A key that is not an
/// identifier is reachable only through the default export, which is what
/// Node does too: an `export const` named after it would not compile.
///
/// Only a top-level object has named exports. An array or a bare scalar
/// becomes the default export alone.
///
/// Keys are emitted through `serde_json`, whose object is a `BTreeMap`, so
/// they come out alphabetised. That is invisible here — a JSON module's
/// key order is never observable, since nothing reads it as a program.
pub fn json_to_esm(raw: &str, name: &str) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|err| format!("json parse {name}: {err}"))?;
    let literal =
        serde_json::to_string(&value).map_err(|err| format!("json re-emit {name}: {err}"))?;
    let mut out = format!("export default {literal};\n");
    if let serde_json::Value::Object(fields) = &value {
        for (key, entry) in fields {
            if !is_js_identifier(key) {
                continue;
            }
            let item = serde_json::to_string(entry)
                .map_err(|err| format!("json re-emit {name}.{key}: {err}"))?;
            // A key that is a reserved word (`private`, `default`, `new`)
            // is legal in `export { x as private }` but not in
            // `export const private = …`, and manifest keys of that shape
            // are common (`private`, `default`). The alias form covers
            // both spellings with one binding shape.
            //
            // The alias also keeps the name *spellable through the
            // namespace* (`import * as ns; ns.private`) while leaving the
            // plain `export const` form for the ordinary keys, so a
            // dependency's own source is not churned by a key it never
            // imports by name.
            let local = format!("__pi_json_{key}");
            if is_reserved_word(key) {
                out.push_str(&format!("const {local} = {item};\n"));
                out.push_str(&format!("export {{ {local} as {key} }};\n"));
            } else {
                out.push_str(&format!("export const {key} = {item};\n"));
            }
        }
    }
    Ok(out)
}

/// Whether `name` can appear after `export const` without changing what it
/// names.
///
/// Deliberately stricter than JavaScript's identifier grammar: a name
/// containing `$` or `_` is legal but, in a package manifest, is a *data*
/// key far more often than an identifier, and emitting it as a binding
/// would claim a name the author never wrote. The corpus keys that matter
/// (`name`, `version`, `type`, `bin`, `main`, `exports`, …) are all plain
/// letters, so the narrow rule costs nothing and keeps a generated
/// `export const` from shadowing a real one.
/// Reserved words that cannot appear as a binding name.
///
/// A JSON key of this shape (`private`, `default`, `new`, `class`) is legal
/// in `export { x as private }` but is a `SyntaxError` in `export const
/// private = …`, and `package.json` files with a `private` key are common.
pub fn is_reserved_word(name: &str) -> bool {
    matches!(
        name,
        "await"
            | "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "implements"
            | "import"
            | "in"
            | "instanceof"
            | "interface"
            | "let"
            | "new"
            | "null"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "return"
            | "static"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
            | "yield"
    )
}

fn is_js_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Re-parse a TypeScript source as plain JavaScript, ignoring every
/// TS-only construct. Used by [`crate::auto_repair`] when SWC's strip
/// pass fails: a TypeScript source that SWC rejects is sometimes
/// still valid JavaScript after a few type annotations are dropped
/// by hand (or accepted as parse errors by QuickJS).
///
/// The returned source is *not* guaranteed to run — TS-only syntax
/// like `<T>` generics in JSX will leak through — but the auto-repair
/// caller accepts that: the goal is graceful degradation, not full
/// type erasure.
pub fn transpile_as_es(source: &str, name: &str, kind: SourceKind) -> Result<String, String> {
    if !kind.is_typescript() {
        return Err(format!(
            "transpile_as_es called with non-ts kind {kind:?} for {name}"
        ));
    }
    SWC_GLOBALS.with(|cell| {
        let globals = cell.get_or_init(Globals::new);
        GLOBALS.set(globals, || transpile_as_es_inner(source, name, kind))
    })
}

fn transpile_as_es_inner(source: &str, name: &str, kind: SourceKind) -> Result<String, String> {
    let cm: Lrc<SourceMap> = Lrc::default();
    let fm = cm.new_source_file(
        FileName::Custom(name.to_string()).into(),
        source.to_string(),
    );

    let syntax = Syntax::Es(EsSyntax {
        jsx: kind.is_jsx(),
        ..Default::default()
    });

    let mut parser = SwcParser::new(syntax, StringInput::from(&*fm), None);
    let module: SwcModule = parser
        .parse_module()
        .map_err(|err| format!("parse-as-es {name}: {err:?}"))?;

    let mut buf = Vec::new();
    {
        let mut emitter = CodegenEmitter {
            cfg: swc_ecma_codegen::Config::default()
                .with_minify(false)
                .with_target(EsVersion::Es2022),
            comments: None,
            cm: cm.clone(),
            wr: JsWriter::new(cm, "\n", &mut buf, None),
        };
        emitter
            .emit_module(&module)
            .map_err(|err| format!("emit-as-es {name}: {err}"))?;
    }
    String::from_utf8(buf).map_err(|err| format!("utf8-as-es {name}: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_type_only_import_is_erased_and_keeps_its_offsets() {
        let source = "import type { Foo } from \"@earendil-works/pi-coding-agent\";\nexport default function (pi) { pi.appendEntry(\"x\", {}); }\n";
        let out = strip_type_only_syntax(source);
        assert!(!out.contains("import type"), "clause survived: {out}");
        assert!(!out.contains("Foo"), "type name survived: {out}");
        assert_eq!(out.len(), source.len(), "length must be preserved");
        assert!(
            out.contains("export default function"),
            "body changed: {out}"
        );
        // The blanked run keeps the newline, so line numbers still line up.
        assert_eq!(out.lines().count(), source.lines().count());
    }

    #[test]
    fn a_type_only_export_is_erased_too() {
        let source = "export type { Foo } from \"./foo\";\nexport const x = 1;\n";
        let out = strip_type_only_syntax(source);
        assert!(!out.contains("Foo"), "type re-export survived: {out}");
        assert!(out.contains("export const x = 1;"), "body changed: {out}");
    }

    #[test]
    fn a_value_import_mentioning_type_is_untouched() {
        let source = "import { type, typeOnlyValue } from \"./m\";\n";
        assert_eq!(strip_type_only_syntax(source), source);
        let source = "import type from \"./m\";\n";
        assert_eq!(strip_type_only_syntax(source), source);
    }

    #[test]
    fn a_type_only_import_without_a_semicolon_stops_at_the_newline() {
        let source = "import type { A } from \"a\"\nexport const b = 1;\n";
        let out = strip_type_only_syntax(source);
        assert!(
            out.contains("export const b = 1;"),
            "next line eaten: {out}"
        );
    }

    #[test]
    fn source_kind_classifies_extensions() {
        assert_eq!(
            SourceKind::for_path(Path::new("/x/y.ts")),
            Some(SourceKind::TypeScript)
        );
        assert_eq!(
            SourceKind::for_path(Path::new("/x/y.tsx")),
            Some(SourceKind::TypeScriptJsx)
        );
        assert_eq!(
            SourceKind::for_path(Path::new("/x/y.cts")),
            Some(SourceKind::TypeScript)
        );
        assert_eq!(
            SourceKind::for_path(Path::new("/x/y.mts")),
            Some(SourceKind::TypeScript)
        );
        assert_eq!(
            SourceKind::for_path(Path::new("/x/y.js")),
            Some(SourceKind::JavaScript)
        );
        assert_eq!(
            SourceKind::for_path(Path::new("/x/y.mjs")),
            Some(SourceKind::JavaScript)
        );
        assert_eq!(
            SourceKind::for_path(Path::new("/x/y.cjs")),
            Some(SourceKind::Cjs)
        );
        assert_eq!(
            SourceKind::for_path(Path::new("/x/y.json")),
            Some(SourceKind::Json)
        );
        assert_eq!(SourceKind::for_path(Path::new("/x/y.txt")), None);
    }

    #[test]
    fn non_ts_source_passes_through() {
        let src = "const x = 1; export default x;";
        let out = transpile(src, "noop.js", SourceKind::JavaScript).unwrap();
        assert_eq!(out, src);
    }

    #[test]
    fn strips_simple_type_annotations() {
        let src = "const x: number = 1;\nexport default x;\n";
        let out = transpile(src, "a.ts", SourceKind::TypeScript).unwrap();
        assert!(!out.contains("number"), "type leaked: {out}");
        assert!(out.contains("const x"), "binding lost: {out}");
        assert!(out.contains("export default"), "default lost: {out}");
    }

    #[test]
    fn strips_generic_type_arguments() {
        let src = r#"
            const m: Record<string, number> = { a: 1 };
            function f<T extends string>(x: T): T { return x; }
            export default { m, f };
        "#;
        let out = transpile(src, "b.ts", SourceKind::TypeScript).unwrap();
        assert!(!out.contains("Record<string"), "type leaked: {out}");
        assert!(!out.contains("extends string"), "type leaked: {out}");
        assert!(!out.contains(": T"), "annotation leaked: {out}");
    }

    #[test]
    fn strips_interface_type_alias_and_declare_in_place() {
        let src = r#"
            interface Foo { x: number }
            type Bar = { y: string };
            declare const globalThing: unknown;
            const out = "ok";
            export default out;
        "#;
        let out = transpile(src, "c.ts", SourceKind::TypeScript).unwrap();
        assert!(!out.contains("interface"), "interface leaked: {out}");
        assert!(!out.contains("type Bar"), "type alias leaked: {out}");
        assert!(!out.contains("declare const"), "declare leaked: {out}");
        assert!(out.contains("const out"), "binding lost: {out}");
        // The strip pass blanks the type syntax in the author's own text
        // instead of reprinting the file, so nothing moves down a line.
        assert_eq!(
            out.lines().count(),
            src.lines().count(),
            "lines moved: {out}"
        );
    }

    #[test]
    fn an_enum_survives_as_the_object_the_author_meant() {
        // Strip-only mode reports `enum` instead of rewriting it, so the file
        // is retried through the transform pass. Erasing the declaration — what
        // the previous codegen fallback did — produced a module that parsed and
        // then threw `E is not defined`.
        let src = "enum E { A, B }\nconst e = E.A;\nexport default e;\n";
        let out = transpile(src, "enum.ts", SourceKind::TypeScript).unwrap();
        assert!(!out.contains("enum E"), "TS keyword survived: {out}");
        assert!(
            out.contains("E[") || out.contains("E = {}"),
            "enum value erased: {out}"
        );
        assert!(out.contains("export default e"), "default lost: {out}");
    }

    #[test]
    fn a_constructor_parameter_property_becomes_an_assignment() {
        // Same fallback path as the enum: `private x` is value-producing, and
        // erasing it silently dropped the field the constructor was meant to
        // create.
        let src = "class C { constructor(private x: number) {} }\nexport default C;\n";
        let out = transpile(src, "param.ts", SourceKind::TypeScript).unwrap();
        assert!(!out.contains("private x"), "modifier survived: {out}");
        assert!(out.contains("this.x = x"), "assignment lost: {out}");
    }

    #[test]
    fn the_fast_path_keeps_the_authors_line_numbers() {
        // A codegen round trip reprints the file, so a stack trace from a
        // transpiled extension named the wrong line. The edit-plan pass blanks
        // type syntax in place, so a marker keeps its index.
        let src = "interface Foo { x: number }\nconst a: number = 1;\nconst marker = \"here\";\nexport default marker;\n";
        let out = transpile(src, "lines.ts", SourceKind::TypeScript).unwrap();
        assert_eq!(out.lines().count(), src.lines().count());
        assert!(
            out.lines().nth(2).unwrap_or_default().contains("marker"),
            "line 3 moved: {out}"
        );
    }

    #[test]
    fn strips_import_type_and_type_only_specifiers() {
        let src = r#"
            import type { Foo } from "./foo";
            import { type Bar, baz } from "./bar";
            export default baz;
        "#;
        let out = transpile(src, "d.ts", SourceKind::TypeScript).unwrap();
        // `import type` whole line drops; mixed import keeps the value specifier.
        assert!(out.contains("baz"), "value specifier lost: {out}");
    }

    #[test]
    fn strips_type_assertions() {
        let src = r#"
            const v = (window as unknown as { hello: () => void }).hello();
            export default v;
        "#;
        let out = transpile(src, "e.ts", SourceKind::TypeScript).unwrap();
        assert!(!out.contains("as unknown"), "type assertion leaked: {out}");
    }

    #[test]
    fn strips_export_const_and_export_let() {
        let src = r#"
            export const FOO: number = 1;
            export let bar = "hi";
            export default function (pi: unknown) { return pi; }
        "#;
        let out = transpile(src, "f.ts", SourceKind::TypeScript).unwrap();
        assert!(out.contains("const FOO"), "FOO lost: {out}");
        assert!(out.contains("let bar"), "bar lost: {out}");
        assert!(!out.contains(": number"), "annotation leaked: {out}");
    }

    #[test]
    fn a_json_module_exposes_a_default_and_one_named_export_per_key() {
        // `import { version } from "./package.json" with { type: "json" }` is
        // what packages in the corpus write, so the named exports are the
        // contract, not a convenience. The key order is alphabetised because
        // `serde_json`'s object is a `BTreeMap`; that is invisible here,
        // since nothing reads a JSON module as a program.
        let out = json_to_esm(r#"{"name":"p","version":"1.2.3"}"#, "p.json").unwrap();
        assert_eq!(
            out,
            "export default {\"name\":\"p\",\"version\":\"1.2.3\"};\n\
             export const name = \"p\";\n\
             export const version = \"1.2.3\";\n"
        );
    }

    #[test]
    fn a_json_key_that_is_not_an_identifier_is_reachable_only_through_default() {
        // `export const` cannot be named after these, so such a key is data
        // and not a binding. Emitting one anyway is a file that does not
        // compile, which is a worse failure than the missing named export.
        let out = json_to_esm(r#"{"a-b":1,"$x":2,"3d":4,"ok":5}"#, "d.json").unwrap();
        assert!(out.contains("export const ok = 5;"), "{out}");
        assert!(!out.contains("export const a-b"), "{out}");
        assert!(!out.contains("export const $x"), "{out}");
        assert!(!out.contains("export const 3d"), "{out}");
        assert!(out.contains("\"a-b\":1"), "still in the default: {out}");
    }

    #[test]
    fn a_json_array_or_scalar_has_no_named_exports() {
        // Nothing to name: the loop above is over an object's keys, and a
        // bare array has none. Without that guard this would emit nothing
        // meaningful rather than nothing at all.
        assert_eq!(
            json_to_esm("[1,2,3]", "l.json").unwrap(),
            "export default [1,2,3];\n"
        );
        assert_eq!(
            json_to_esm("\"hi\"", "s.json").unwrap(),
            "export default \"hi\";\n"
        );
        assert_eq!(
            json_to_esm("null", "n.json").unwrap(),
            "export default null;\n"
        );
    }

    #[test]
    fn malformed_json_names_the_file() {
        let err = json_to_esm("{oops", "broken.json").unwrap_err();
        assert!(err.contains("broken.json"), "{err}");
    }
}
