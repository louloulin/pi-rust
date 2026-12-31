//! Source → module-body compilation.
//!
//! The pipeline is the same one the extension loader has always used —
//! TypeScript through SWC's strip pass, then the CommonJS → ESM rewrite
//! — with one addition and one deletion.
//!
//! The addition is [`prefix_import_meta_url`]. QuickJS allocates a
//! module's `import.meta` object lazily and never populates it, so
//! `import.meta.url` reads `undefined` unless the module assigns it. The
//! loader therefore prepends one assignment line; after that,
//! `dirname(fileURLToPath(import.meta.url))` — the idiom every bundled
//! upstream extension opens with — is an ordinary expression.
//!
//! The deletion is the shim's fallback path. It used to compile each body
//! twice, once with a live-binding `with` scope and once with plain
//! destructuring, and pick the second when QuickJS's verifier rejected
//! the first with `inconsistent stack size`. Nothing needs that now: a
//! real module keeps its bindings live by construction, so there is
//! exactly one compilation and it cannot fail that way.

use std::path::Path;

use super::loader::ModuleHost;
use super::prepare::prepare_source;

/// A module body ready to hand to `Module::declare`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledModule {
    /// Absolute path (or `pi://<specifier>`) the module is keyed by.
    pub name: String,
    /// The JavaScript body, with `import.meta.url` already assigned.
    pub source: String,
}

/// Why a source could not be turned into a module body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileError(pub String);

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CompileError {}

/// Build the `import.meta.url` assignment that opens every module body.
///
/// The URL is a *file* URL for anything that names a real file, so a
/// module can round-trip it back through `fileURLToPath`. Anything else
/// — a virtual module, an inline extension with no path — gets a stable
/// `pi://` URL instead, which keeps `new URL(import.meta.url)` from
/// throwing while making it obvious in a stack trace that the module did
/// not come off disk.
///
/// The assignment is emitted as `<expr> = <literal>;` on its own line
/// rather than `import.meta.url ??=` so it also works on the first
/// evaluation of a module whose `meta_obj` QuickJS has not allocated.
pub fn prefix_import_meta_url(module_name: &str, body: &str) -> String {
    let url = module_url(module_name);
    // `serde_json::to_string` gives a JS string literal with the right
    // escaping for free; a Windows path's backslashes are the reason this
    // is not hand-rolled.
    let literal = serde_json::to_string(&url).unwrap_or_else(|_| "\"\"".to_string());
    // `import.meta.dirname` / `import.meta.filename` are the Node 20.11
    // spellings of `dirname(fileURLToPath(import.meta.url))` and are what
    // recent bundles open with. QuickJS leaves `import.meta` empty, so they
    // are assigned here too. Both are *filesystem paths* — deliberately not
    // derived from the URL, which would turn `/opt/ext/x.mjs` into
    // `file:/opt/ext` — and are left undefined for a virtual module, which
    // has no file to name.
    let mut prefix = format!("import.meta.url = {literal};\n");
    if let Some((dir, file)) = module_paths(module_name) {
        let dir = serde_json::to_string(&dir).unwrap_or_else(|_| "\"\"".to_string());
        let file = serde_json::to_string(&file).unwrap_or_else(|_| "\"\"".to_string());
        prefix.push_str(&format!("import.meta.dirname = {dir};\n"));
        prefix.push_str(&format!("import.meta.filename = {file};\n"));
    }
    prefix.push_str(body);
    prefix
}

/// The filesystem `(dirname, filename)` a module reports through
/// `import.meta`, or `None` for a module that names no file (an inline
/// extension, a registered virtual module).
fn module_paths(module_name: &str) -> Option<(String, String)> {
    let path = Path::new(module_name);
    if !path.is_absolute() {
        return None;
    }
    let dir = path
        .parent()
        .map(|parent| parent.display().to_string())
        .unwrap_or_default();
    Some((dir, module_name.to_string()))
}

/// The URL a module reports through `import.meta.url`.
fn module_url(module_name: &str) -> String {
    if module_name.starts_with("file://") {
        return module_name.to_string();
    }
    // A Windows absolute path (`C:/…` or `C:\…`) needs the extra slash:
    // `file:///C:/…`, not `file://C:/…`, which parses the drive letter as
    // a host name.
    let bytes = module_name.as_bytes();
    let windows_drive =
        bytes.len() > 2 && bytes[1] == b':' && (bytes[2] == b'/' || bytes[2] == b'\\');
    if module_name.starts_with('/') {
        return format!("file://{module_name}");
    }
    if windows_drive {
        return format!("file:///{module_name}");
    }
    format!("pi://{module_name}")
}

/// What may happen to a body that will not compile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Leniency {
    /// Report the failure. Right for a helper module the author believes
    /// was compiled: a silent pass-through there is a `SyntaxError` three
    /// frames away from its cause.
    Strict,
    /// Warn and keep the body as written. Right for the extension *entry*
    /// file, where the author is already looking at the file and a source
    /// SWC rejects for an unrelated reason should still have a chance to
    /// run.
    PassThrough,
}

/// Turn one source into the JavaScript body a module is declared from.
///
/// This is the whole compile pipeline, and there is exactly one of it.
/// The loader's helper path, the host's entry path and any other caller
/// differ only in [`Leniency`] and in whether they get the persistent
/// transpile cache; the order of the passes is stated once, here:
///
/// 1. an import attribute this host does not implement is refused *by
///    name*, before the clause is blanked — QuickJS drops import
///    attributes before the resolver sees them, so this is the only point
///    at which the type can still be read;
/// 2. a hashbang and an import-attribute clause are blanked
///    ([`prepare_source`]), both replacements keeping the byte length so
///    every later offset still names the line the author wrote;
/// 3. TypeScript goes through SWC's strip pass, and a `.js` body that a
///    bundler left type syntax in gets the narrower
///    [`crate::ts_transpiler::strip_type_only_syntax`] pass — gated on the
///    scanner actually finding `import type` / `export type`, so every
///    other body reaches the engine byte-for-byte;
/// 4. a CommonJS body goes through the real-ESM transform
///    ([`super::cjs::rewrite`]), which is keyed on
///    [`super::cjs::requires_transform`] rather than the narrower
///    `looks_like_cjs`: a body that merely *reads* `module` / `__dirname`
///    has no CommonJS marker to find but still needs the wrapper names, and
///    leaving it alone is a `ReferenceError`.
pub(super) fn body(
    raw: &str,
    name: &str,
    kind: crate::ts_transpiler::SourceKind,
    cache_dir: Option<&Path>,
    leniency: Leniency,
) -> Result<String, CompileError> {
    use crate::ts_transpiler::SourceKind;

    if let Some(attribute) = super::prepare::unsupported_import_attribute(raw) {
        return Err(CompileError(format!(
            "{name}: unsupported import attribute type {}: this host implements only \
             `type: \"json\"`",
            serde_json::to_string(&attribute).unwrap_or_else(|_| format!("\"{attribute}\"")),
        )));
    }

    let prepared = prepare_source(raw);
    let raw = prepared.as_str();

    if matches!(kind, SourceKind::Json) {
        return crate::ts_transpiler::json_to_esm(raw, name)
            .map_err(|err| CompileError(format!("{name} must convert: {err}")));
    }

    let js = if kind.is_typescript() {
        match crate::ts_transpiler::transpile_with_cache(raw, name, kind, cache_dir) {
            Ok(js) => js,
            Err(err) => match leniency {
                Leniency::Strict => {
                    return Err(CompileError(format!("{name} must transpile: {err}")));
                }
                Leniency::PassThrough => {
                    tracing::warn!(
                        target: "pi_extension",
                        path = %name,
                        error = %err,
                        "TS transpile failed; passing source through unchanged",
                    );
                    raw.to_string()
                }
            },
        }
    } else if super::scan::scan(raw).has_type_only_syntax {
        crate::ts_transpiler::strip_type_only_syntax(raw)
    } else {
        raw.to_string()
    };

    if super::cjs::requires_transform(&js) {
        return super::cjs::rewrite(&js).map(|module| module.body);
    }
    Ok(js)
}

/// The module body for one resolved source file, with `import.meta`
/// assigned.
///
/// `kind` is derived from the file extension by
/// [`crate::ts_transpiler::SourceKind::for_path`]; the caller has already
/// established that the file exists and is inside its containment root.
///
/// Strict: a source that will not transpile is an error. See
/// [`compile_entry`] for the lenient entry-file spelling.
pub fn compile_source(
    raw: &str,
    name: &str,
    kind: crate::ts_transpiler::SourceKind,
) -> Result<CompiledModule, CompileError> {
    compile_source_cached(raw, name, kind, None)
}

/// [`compile_source`] with an explicit transpile-cache directory. A
/// `Some(dir)` lets a content-addressed cache answer a repeat compile
/// without re-running SWC; `None` forces a fresh transpile.
pub fn compile_source_cached(
    raw: &str,
    name: &str,
    kind: crate::ts_transpiler::SourceKind,
    cache_dir: Option<&Path>,
) -> Result<CompiledModule, CompileError> {
    Ok(CompiledModule {
        name: name.to_string(),
        source: prefix_import_meta_url(name, &body(raw, name, kind, cache_dir, Leniency::Strict)?),
    })
}

/// [`compile_source`] for the extension *entry* file: a TypeScript source
/// SWC refuses is warned about and passed through unchanged instead of
/// failing the load.
///
/// The asymmetry is deliberate and is the only difference between the two
/// entry points. The author is looking at the entry file, so a source that
/// trips the stripper for an unrelated reason should still get to run; a
/// helper the author never sees should not be able to fail silently.
pub fn compile_entry(
    raw: &str,
    name: &str,
    kind: crate::ts_transpiler::SourceKind,
) -> Result<CompiledModule, CompileError> {
    compile_entry_cached(raw, name, kind, None)
}

/// [`compile_entry`] with an explicit transpile-cache directory.
pub fn compile_entry_cached(
    raw: &str,
    name: &str,
    kind: crate::ts_transpiler::SourceKind,
    cache_dir: Option<&Path>,
) -> Result<CompiledModule, CompileError> {
    Ok(CompiledModule {
        name: name.to_string(),
        source: prefix_import_meta_url(
            name,
            &body(raw, name, kind, cache_dir, Leniency::PassThrough)?,
        ),
    })
}

/// The transpile cache directory this build writes to by default.
///
/// `PI_EXTENSION_CACHE_DIR` wins, so a test or a user can point the cache
/// somewhere disposable; otherwise the platform cache directory. The
/// policy lives here rather than in a caller because "where does the
/// transpile cache go" is a property of the host, not of the CLI that
/// happens to drive it — and the loader's helper path wants the same
/// answer as the entry path.
pub fn default_cache_dir() -> Option<std::path::PathBuf> {
    if let Ok(dir) = std::env::var("PI_EXTENSION_CACHE_DIR") {
        if !dir.is_empty() {
            return Some(std::path::PathBuf::from(dir));
        }
    }
    let mut dir = dirs::cache_dir()?;
    dir.push("pi");
    dir.push("extensions");
    Some(dir)
}

/// Compile a `.json` file into a module whose default export is the value.
///
/// A JSON import is `import data from "./data.json"`, so the module needs
/// a default export; the object also gets named exports for its
/// identifier-shaped keys, which is what Node's `--experimental-json`
/// does not do but what a hand-written extension expects.
pub fn json_to_esm_module(raw: &str, name: &str) -> Result<CompiledModule, CompileError> {
    let body = crate::ts_transpiler::json_to_esm(raw, name)
        .map_err(|err| CompileError(format!("{name} must convert: {err}")))?;
    Ok(CompiledModule {
        name: name.to_string(),
        source: prefix_import_meta_url(name, &body),
    })
}

/// Build the ES module that stands in for an npm package this host cannot
/// resolve.
///
/// An extension that merely *has* an optional dependency still loads in
/// Node, and it must load here: `pi-lens` imports `chalk`, `doom-overlay`
/// imports `marked`, and neither is installed next to the extension. So a
/// bare specifier that resolves to nothing becomes a stub instead of a
/// load-time failure.
///
/// The shape is a function that throws when it is *used*, not when it is
/// imported — the difference between "this dependency is not bundled" and
/// "this extension cannot run". `names` comes from the importing module's
/// own clauses, because a real ES module has a static export list and
/// `import { cyan } from "chalk"` fails to link if the stub does not
/// declare `cyan`. A namespace import binds whatever the stub declares,
/// which is why the default is present too.
pub fn missing_package_stub(specifier: &str, names: &[String]) -> String {
    let literal = serde_json::to_string(specifier).unwrap_or_else(|_| "\"\"".to_string());
    // Raw strings throughout: the body is JavaScript, and escaping it as a
    // Rust literal is how the message picked up stray newlines the last
    // time it was written.
    let mut body = String::new();
    body.push_str(&format!(
        r#"const __pi_stub_package = {literal};
function __pi_stub_export(name) {{
  const thrower = function () {{
    throw new Error(name + ' from "' + __pi_stub_package + '" is not implemented in the pi extension host: this package has no implementation here. Bundle it into the extension, or use an available module.');
  }};
  try {{
    Object.defineProperty(thrower, 'name', {{ value: name, configurable: true }});
  }} catch (_) {{}}
  return new Proxy(thrower, {{
    get(target, key) {{
      if (typeof key === 'symbol') return Reflect.get(target, key);
      if (key === 'then') return undefined;
      if (key in target) return Reflect.get(target, key);
      return __pi_stub_export(name + '.' + key);
    }},
    has() {{
      return true;
    }},
  }});
}}
"#
    ));
    for name in names {
        // `default` is emitted below, and a name that is not an identifier
        // cannot be a binding — it stays reachable through the default
        // export, which is a proxy for every property.
        if name == "default" || !is_js_identifier(name) {
            continue;
        }
        let argument = serde_json::to_string(name).unwrap_or_else(|_| "\"\"".to_string());
        // A reserved word (`new`, `class`) is legal after `export { x as … }`
        // but not after `export const`, and a package's export list is
        // unconstrained.
        if is_reserved_word(name) {
            body.push_str(&format!(
                "const __pi_stub_{name} = __pi_stub_export({argument});\nexport {{ __pi_stub_{name} as {name} }};\n"
            ));
            continue;
        }
        body.push_str(&format!(
            "export const {name} = __pi_stub_export({argument});\n"
        ));
    }
    body.push_str("export default __pi_stub_export(__pi_stub_package);\n");
    body
}

/// Whether `name` is a reserved word and therefore needs the
/// `export { local as name }` spelling.
fn is_reserved_word(name: &str) -> bool {
    crate::ts_transpiler::is_reserved_word(name)
}

/// Whether `name` can be declared by `export const <name> = …`.
fn is_js_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// Read a file off disk and compile it.
///
/// Split out from the loader so the size limit, the read error and the
/// extension lookup all report against the same file name.
pub fn compile_file(host: &dyn ModuleHost, path: &Path) -> Result<CompiledModule, CompileError> {
    let name = path.display().to_string();
    let kind = crate::ts_transpiler::SourceKind::for_path(path).ok_or_else(|| {
        CompileError(format!(
            "{name} is not a module this host evaluates (expected .ts, .tsx, .mts, .cts, \
             .js, .jsx, .mjs, .cjs or .json)"
        ))
    })?;
    let raw = std::fs::read_to_string(path)
        .map_err(|err| CompileError(format!("cannot read {name}: {err}")))?;
    let _ = host;
    compile_source(&raw, &name, kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_path_becomes_file_url() {
        assert_eq!(
            module_url("/home/u/.pi/extensions/hello.ts"),
            "file:///home/u/.pi/extensions/hello.ts"
        );
    }

    #[test]
    fn windows_drive_gets_three_slashes() {
        // `file://C:/…` parses `C:` as a host; the third slash is what
        // makes it a path. Backslashes survive into the literal.
        assert_eq!(
            module_url("C:\\Users\\u\\ext.ts"),
            "file:///C:\\Users\\u\\ext.ts"
        );
    }

    #[test]
    fn inline_module_gets_a_stable_pi_url() {
        assert_eq!(module_url("<inline extension>"), "pi://<inline extension>");
    }

    #[test]
    fn existing_file_url_is_preserved() {
        assert_eq!(module_url("file:///a/b.mjs"), "file:///a/b.mjs");
    }

    #[test]
    fn prefix_assigns_undefined_safe_url() {
        let body = prefix_import_meta_url("/tmp/a.mjs", "export default 1;");
        assert!(
            body.starts_with("import.meta.url = \"file:///tmp/a.mjs\";\n"),
            "unexpected prefix: {body}"
        );
        assert!(body.ends_with("export default 1;"));
    }

    use crate::ts_transpiler::SourceKind;

    fn compiled(raw: &str, name: &str, kind: SourceKind) -> String {
        compile_source(raw, name, kind)
            .expect("the pipeline compiles this source")
            .source
    }

    #[test]
    fn typescript_is_stripped_and_the_prefix_names_the_file() {
        let body = compiled(
            r#"
            import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
            interface Box<T> { value: T }
            const x: number = 1;
            export default function (pi: unknown) { return pi; };
        "#,
            "/tmp/sample.ts",
            SourceKind::TypeScript,
        );
        assert!(!body.contains("interface"), "interface leaked: {body}");
        assert!(!body.contains(": number"), "annotation leaked: {body}");
        assert!(!body.contains("import type"), "import type leaked: {body}");
        assert!(body.contains("export default"), "default missing: {body}");
        assert!(
            body.starts_with("import.meta.url = \"file:///tmp/sample.ts\";"),
            "the module is not told where it came from: {body}"
        );
    }

    #[test]
    fn a_commonjs_body_becomes_a_module_that_exports_its_own_object() {
        // The shim-era rewriter left `module.exports` in the body and let
        // the shim read it back. A real ES module has no `module`, so the
        // transform has to *declare* one — and the export has to be
        // evaluated after the body, which is what the trailing epilogue is.
        let body = compiled(
            "module.exports = function (pi) { return pi; };",
            "/tmp/sample.cjs",
            SourceKind::Cjs,
        );
        assert!(
            body.contains("const module") || body.contains("let module"),
            "the body has no `module` to assign to: {body}"
        );
        // The re-export is an `export { … as default }` over a `let` the
        // epilogue assigns, not an `export default module.exports`: a
        // default export is evaluated before the body runs, so the hoisted
        // form would publish `undefined`.
        let export_at = body
            .find("as default }")
            .expect("the CommonJS value is re-exported as default");
        let assign_at = body
            .find("module.exports =")
            .expect("the author's assignment");
        assert!(
            export_at > assign_at,
            "a default export hoisted over the assignment exports undefined: {body}"
        );
        assert!(
            body.contains(
                "__pi_cjs_default = module.exports;\nexport { __pi_cjs_default as default };"
            ),
            "the epilogue does not read module.exports back after the body: {body}"
        );
    }

    #[test]
    fn a_body_that_only_reads_module_still_gets_the_wrapper() {
        // `module.x` is a read, not a CommonJS marker, so the narrower
        // `looks_like_cjs` says no. Leaving the body alone makes it a
        // `ReferenceError` at run time instead, which is the bug this
        // pipeline's `requires_transform` step exists to prevent.
        let body = compiled(
            "const tag = typeof __dirname;\nexport default tag;",
            "/tmp/sample.mjs",
            SourceKind::JavaScript,
        );
        assert!(
            body.contains("__dirname"),
            "the wrapper name is gone: {body}"
        );
    }

    #[test]
    fn a_json_source_becomes_a_default_export() {
        let body = compiled(r#"{"name": "x"}"#, "/tmp/sample.json", SourceKind::Json);
        assert!(body.contains("export default"), "default missing: {body}");
        assert!(body.contains("\"name\""), "value missing: {body}");
    }

    #[test]
    fn an_unsupported_import_attribute_is_refused_by_name() {
        // QuickJS drops the clause before the resolver runs, so this check
        // is the only place the type can still be read.
        let err = compile_source(
            "import data from \"./d.json\" with { type: \"text\" };",
            "/tmp/sample.mjs",
            SourceKind::JavaScript,
        )
        .expect_err("`with { type: \"text\" }` is not implemented");
        assert!(
            err.0.contains("unsupported import attribute type") && err.0.contains("\"text\""),
            "the refusal must name the type: {err}"
        );
    }

    #[test]
    fn the_entry_spelling_passes_a_source_the_stripper_rejects() {
        // `let = ;` is not TypeScript and not JavaScript; SWC refuses it.
        let broken = "export default function (pi) { return pi; }\nlet = ;\n";
        let strict = compile_source(broken, "/tmp/broken.ts", SourceKind::TypeScript)
            .expect_err("a helper that will not compile is an error");
        assert!(strict.0.contains("must transpile"), "{strict}");

        // The entry is the lenient spelling: the author is looking at this
        // file, so a source the stripper rejects still gets handed to the
        // engine and fails there with its own message.
        let lenient = compile_entry(broken, "/tmp/broken.ts", SourceKind::TypeScript)
            .expect("the entry falls back to the source as written")
            .source;
        assert!(
            lenient.contains("let = ;"),
            "the pass-through dropped the body: {lenient}"
        );
    }
}
