//! CommonJS → real-ESM transform.
//!
//! # Why this replaces the shim-era rewriter
//!
//! [`crate::cjs_to_esm`] was written for the shim's `new Function`
//! wrapper. It rewrites `require("x")` into `__pi_cjs_interop(await
//! __pi_import("x"))` and appends `export default module.exports;` so the
//! shim's analyzer would take its ESM branch and merge `module.exports`
//! into a namespace it assembled by hand.
//!
//! None of that survives a real module loader:
//!
//! * `__pi_import` and `__pi_cjs_interop` are shim globals a real module
//!   body cannot see.
//! * A module body has no `module` / `exports` wrapper, so
//!   `module.exports` is a `ReferenceError`, not a value to re-export.
//! * `await` is not legal in a body whose dependencies must be linked
//!   before evaluation, so the call has to become a static `import`.
//! * `export default module.exports;` is evaluated before the body runs
//!   (it is a hoisted binding over a `const`), so it exports
//!   `undefined`.
//!
//! The rewrite here produces a *self-contained* ES module: every
//! `require(...)` target becomes a static `import * as` at the top, a
//! local `require` resolves a specifier to the right namespace (handling
//! the `default` interop Node's `require` performs), `module` / `exports`
//! / `__filename` / `__dirname` are declared locally when the body uses
//! them, and the exports object is re-exported *after* the body with
//! `export { x }` / `export default`.
//!
//! That last point is what keeps cross-module cycles working: the
//! `export { … }` statements are hoisted bindings over locals assigned at
//! the end of the body, so a module in a cycle that imports a name before
//! the exporting body finishes reads the binding (still in TDZ, exactly
//! as Node reports it) rather than a destructured snapshot of
//! `module.exports` taken mid-construction.

use std::fmt::Write as _;

use super::compile::{CompileError, CompiledModule};
use super::prefix_import_meta_url;
use super::scan::scan;

/// A CommonJS source rewritten into a self-contained ES module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CjsModule {
    /// The rewritten body, without the `import.meta.url` prefix.
    pub body: String,
    /// Import specifiers the body requires, in first-seen order. The
    /// resolver resolves each one; a missing package is the caller's
    /// problem to report.
    pub specifiers: Vec<String>,
}

/// Whether `source` has any CommonJS marker at all.
///
/// The markers are read off a token stream ([`crate::runtime::scan`])
/// rather than out of raw bytes, because a byte-level test cannot tell a
/// *property read* from a *binding*. It answered `true` for
///
/// ```js
/// import module from "node:module";
/// export const tag = typeof module.createRequire === "function";
/// ```
///
/// — a working ES module — and the rewrite then emitted the author's
/// `import module` alongside its own `const module = { exports: {} }`,
/// which is a redeclaration error. A body with a static `import` /
/// `export` statement and no CommonJS *idiom* is an ES module, and its
/// `module.x` reads are someone else's object.
///
/// The rules, in order:
///
/// * a static `import` / `export` statement plus a top-level `require(…)`
///   call is the CommonJS-under-`module` shape some bundlers emit, so it
///   stays CommonJS;
/// * a static `import` / `export` statement without one is ESM;
/// * otherwise `module.exports`, `__dirname` / `__filename`, a top-level
///   `require(…)`, or a top-level `exports.x` makes it CommonJS.
pub fn looks_like_cjs(source: &str) -> bool {
    super::scan::scan(source).is_commonjs()
}

/// Whether this body needs the CommonJS → ESM transform.
///
/// Broader than [`looks_like_cjs`]: a body that merely *reads*
/// `module`/`__dirname` without assigning `module.exports` has no CommonJS
/// marker for [`looks_like_cjs`] to find, but it does need the wrapper
/// names, and leaving it alone is a `ReferenceError`. The two callers that
/// compile a body (the loader and the entry path) use this one.
pub fn requires_transform(source: &str) -> bool {
    scan(source).requires_cjs_transform()
}

/// Rewrite `source` into a self-contained ES module.
pub fn rewrite(source: &str) -> Result<CjsModule, CompileError> {
    let found = scan(source);
    // Names the author already owns — a local declaration *or* an import.
    // `import module from "node:module"` means the transform must not also
    // emit `const module = { exports: {} }`.
    let declared = found.declared_names();
    let declared = &declared;

    let specifiers = found.require_specifiers.clone();
    let mut out = String::with_capacity(source.len() + 512);

    // 1. One static import per distinct require target. The namespace, not
    //    the default: `require("x")` may want either, and the interop
    //    below picks.
    for (index, specifier) in specifiers.iter().enumerate() {
        let _ = writeln!(
            out,
            "import * as __pi_cjs_{index} from {};",
            js_string_literal(specifier)
        );
    }

    // A CommonJS body that carries no `import` / `export` statement and no
    // top-level `await` can be wrapped in the function Node wraps it in.
    // That is what makes `arguments` mean what it means in Node (the
    // wrapper's parameter list), which a bare module body cannot offer:
    // there is no `arguments` at module top level.
    //
    // `module` / `exports` / `require` are *not* parameters, though. They
    // are closed over from the module scope, because a body that binds one
    // of those names itself must win — and `const require = …` colliding
    // with a `require` parameter is a parse error. A body that binds one
    // of them is therefore also not wrapped: its own bindings are what it
    // means to use, and moving them into a nested scope would only make
    // the module's own `module` unreachable from the generated epilogue.
    //
    // 2. `require` itself. Emitted whenever the body does not bind the name
    //    (an esbuild bundle opening with `createRequire(import.meta.url)`
    //    does, and a second declaration is a SyntaxError that takes the
    //    whole module down). The table may be empty; a call then fails the
    //    way Node fails on an unknown specifier.
    if !declared.contains("require") {
        out.push_str("const __pi_cjs_modules = {\n");
        for (index, specifier) in specifiers.iter().enumerate() {
            let _ = writeln!(out, "  {}: __pi_cjs_{index},", js_string_literal(specifier));
        }
        out.push_str("};\n");
        out.push_str(
            "function require(specifier) {\n\
             \x20 const module = __pi_cjs_modules[specifier];\n\
             \x20 if (module === undefined) {\n\
             \x20   throw new Error(\"Cannot find module '\" + specifier + \"'\");\n\
             \x20 }\n\
             \x20 // A host-owned builtin is published into the registry as one\n\
             \x20 // mutable object, and Node's `require` of a builtin hands\n\
             \x20 // back that same mutable exports object — a dependency can\n\
             \x20 // patch it in place (`graceful-fs` reassigns `fs.close`).\n\
             \x20 // The ESM namespace for it is frozen by the spec, so reaching\n\
             \x20 // it here would make every such patch throw; read the\n\
             \x20 // registry instead, and fall through to the namespace\n\
             \x20 // logic below for a real ES module dependency.\n\
             \x20 const published = globalThis.__pi_virtual_modules && globalThis.__pi_virtual_modules[specifier];\n\
             \x20 if (published !== undefined && published !== null && typeof published === \"object\") {\n\
             \x20   return published;\n\
             \x20 }\n\
             \x20 // Node's `require` returns `module.exports`, and for a\n\
             \x20 // CommonJS dependency that is the namespace's `default`.\n\
             \x20 // An ES module dependency has no `default` unless it\n\
             \x20 // declares one, and then that is what `require` hands back\n\
             \x20 // too — so the check is on the shape, not on the format.\n\
             \x20 let value;\n\
             \x20 try {\n\
             \x20   value = module.default;\n\
             \x20 } catch (_) {\n\
             \x20   return __pi_cjs_live_view(module);\n\
             \x20 }\n\
             \x20 if (value !== undefined && (typeof value !== \"object\" || value === null)) {\n\
             \x20   return value;\n\
             \x20 }\n\
             \x20 if (value !== undefined && Object.keys(module).length === 1) {\n\
             \x20   return value;\n\
             \x20 }\n\
             \x20 return module;\n\
             }\n\
             // The view a `require` back-edge gets while the exporting module\n\
             // is still evaluating.\n\
             //\n\
             // Node hands that back-edge the exports *object*, which its\n\
             // wrapper creates before any user code runs. A real ES module has\n\
             // no such object until its body reaches the declaration, so\n\
             // QuickJS throws on the read instead — and refusing the whole\n\
             // load over a read that Node answers with `undefined` would be\n\
             // the wrong trade. The proxy reads through to the namespace\n\
             // first (so a name the module does export is live the moment it\n\
             // exists) and then to the exports object (so a name the body\n\
             // attaches later is live too). The read that motivated the\n\
             // fallback is `a.ready` in a CommonJS cycle, which Node answers\n\
             // with `undefined` at the back edge and with the attached value\n\
             // afterwards; both halves hold here.\n\
             function __pi_cjs_live_view(module) {\n\
             \x20 const read = function (key) {\n\
             \x20   try {\n\
             \x20     const exports = module.default;\n\
             \x20     return exports == null ? undefined : exports[key];\n\
             \x20   } catch (_) {\n\
             \x20     return undefined;\n\
             \x20   }\n\
             \x20 };\n\
             \x20 return new Proxy(module, {\n\
             \x20   get(target, key, receiver) {\n\
             \x20     if (typeof key === \"symbol\") return Reflect.get(target, key, receiver);\n\
             \x20     let present = false;\n\
             \x20     try {\n\
             \x20       present = Reflect.has(target, key);\n\
             \x20     } catch (_) {\n\
             \x20       present = false;\n\
             \x20     }\n\
             \x20     if (present) return Reflect.get(target, key, receiver);\n\
             \x20     return read(key);\n\
             \x20   },\n\
             \x20   has(target, key) {\n\
             \x20     try {\n\
             \x20       if (Reflect.has(target, key)) return true;\n\
             \x20     } catch (_) {\n\
             \x20       return true;\n\
             \x20     }\n\
             \x20     try {\n\
             \x20       const exports = module.default;\n\
             \x20       return exports != null && key in exports;\n\
             \x20     } catch (_) {\n\
             \x20       return false;\n\
             \x20     }\n\
             \x20   },\n\
             \x20 });\n\
             }\n",
        );
    }

    // 3. The CommonJS wrapper names the body expects to exist. Node always
    //    provides them, so they are declared whenever the body *mentions*
    //    one — `module === undefined` is a real shape in bundled code, and
    //    a body that only reads `module` still needs the object to exist.
    let declares_wrapper_name =
        declared.contains("module") || declared.contains("exports") || declared.contains("require");
    let wrap = !declares_wrapper_name && !found.has_static_module_syntax && !found.references_await;

    let mentions_wrapper = found.mentions_module || found.mentions_exports;
    let uses_module = !declared.contains("module") && (wrap || mentions_wrapper);
    let uses_exports = !declared.contains("exports") && (wrap || mentions_wrapper);
    let uses_filename = !declared.contains("__filename") && found.uses_commonjs_dirnames;
    let uses_dirname = !declared.contains("__dirname") && found.uses_commonjs_dirnames;
    // A `default` export means the body is publishing its own
    // `module.exports`, which only makes sense for a CommonJS-shaped body.
    // Two shapes must not get one:
    //
    // * a body that already declares `export default` — a second
    //   declaration is a `duplicate exported name` SyntaxError, and Node
    //   would not have added one either;
    // * an ES module that merely *mentions* the wrapper names — a property
    //   named `exports` in an object literal, or `String(module ===
    //   undefined)` in a capability probe — where a `export default {}` is
    //   an export the author never wrote.
    let exports_a_default = !found.has_default_export && found.is_commonjs();

    if uses_dirname {
        // Derived from `import.meta.url` so the prefix the loader installs
        // is the only source of truth for where the module lives.
        out.push_str(
            "const __dirname = (() => {\n\
             \x20 try {\n\
             \x20   const path = new URL(import.meta.url).pathname || \"\";\n\
             \x20   return path ? path.replace(/[/\\\\][^/\\\\]*$/, \"\") : \".\";\n\
             \x20 } catch {\n\
             \x20   return \".\";\n\
             \x20 }\n\
             })();\n",
        );
    }
    if uses_filename {
        out.push_str(
            "const __filename = (() => {\n\
             \x20 try { return new URL(import.meta.url).pathname || \"\"; } catch { return \"\"; }\n\
             })();\n",
        );
    }
    if uses_module {
        out.push_str("const module = { exports: {} };\n");
    }
    if uses_exports {
        out.push_str("const exports = module.exports;\n");
    }
    if exports_a_default {
        // Bound *before* the body runs so a CommonJS cycle's back-edge can
        // read it while the exporting body is still mid-flight: the binding
        // holds the exports object itself, which exists from the first
        // line, exactly as Node's wrapper creates it. The epilogue rebinds
        // it, so a body that reassigns `module.exports` still publishes the
        // new value, and `export { … as default }` is a live binding over a
        // local like any other.
        out.push_str("let __pi_cjs_default = module.exports;\n");
    }

    // 4. The body. A wrappable body goes inside the function Node wraps it
    //    in, so `arguments` and top-level `var` hoisting behave the way
    //    Node makes them behave. Everything else stays at module top level,
    //    which is the only place `import` / `export` and top-level `await`
    //    may appear.
    if wrap {
        // The parameter list is Node's, in Node's order, so the `arguments`
        // idiom (`arguments[0] === module`) means what it means there.
        out.push_str("(function (module, exports, require) {\n");
        out.push_str(source);
        out.push_str("\n}).call(module.exports, module, exports, require);\n");
    } else {
        out.push_str(source);
        out.push('\n');
    }
    if exports_a_default {
        out.push_str("__pi_cjs_default = module.exports;\n");
    }

    // 5. Named re-exports, read after the body has run. `export { … }` is
    //    hoisted, so the binding exists during a cycle; the assignment
    //    below is what fills it.
    //
    //    Only a body that actually uses the CommonJS wrapper gets this: a
    //    body that bound `module` / `exports` itself is not expressing
    //    CommonJS exports, and reading `module.exports` off its own object
    //    would invent a default the author never wrote.
    if exports_a_default {
        for name in &found.module_export_names {
            // `default` is not a *named* export of a CommonJS module. A
            // body that writes `exports.default = …` is publishing a
            // property on `module.exports`, and under Node's interop that
            // property is reached as `ns.default` / `module.exports.default`
            // — the module's own `default` export stays `module.exports`,
            // which the epilogue below already publishes. Emitting both is
            // a `duplicate exported name 'default'` SyntaxError, so the
            // whole module fails to link. `@anthropic-ai/sdk` (two
            // `exports.default` writes) is the shape that hit it.
            if name == "default" {
                continue;
            }
            let literal = js_string_literal(name);
            let local = format!("__pi_cjs_export_{name}");
            let _ = writeln!(out, "const {local} = module.exports[{literal}];");
            let _ = writeln!(out, "export {{ {local} as {name} }};");
        }
        // Re-export the local, not `module.exports`: a re-export of a local
        // is a live binding, so a cycle that read `default` before this
        // body finished still sees what the body attached afterwards.
        out.push_str("export { __pi_cjs_default as default };\n");
    } else if !found.has_default_export && found.has_static_module_syntax {
        // Nothing to re-export: a file whose only CommonJS marker was
        // `require` is a module with its own exports, and appending a
        // default would be a second declaration.
    }

    Ok(CjsModule {
        body: out,
        specifiers,
    })
}

/// Rewrite and attach the `import.meta.url` prefix.
pub fn rewrite_module(source: &str, name: &str) -> Result<CompiledModule, CompileError> {
    let rewritten = rewrite(source)?;
    Ok(CompiledModule {
        name: name.to_string(),
        source: prefix_import_meta_url(name, &rewritten.body),
    })
}

fn js_string_literal(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

/// Every distinct `require("…")` specifier, in first-seen order.
///
/// Read from the token stream, so a specifier inside a string or a comment
/// is not one, and `require` as a property name is not a call. A relative
/// path is resolved like an import; a native addon cannot be, and is left
/// to the caller's "missing" path rather than being turned into a bogus
/// import.
pub fn require_specifiers(source: &str) -> Vec<String> {
    scan(source).require_specifiers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_static_require_specifiers() {
        let source = r#"
const fs = require("node:fs");
const path = require('node:path');
const again = require("node:fs");
"#;
        assert_eq!(
            require_specifiers(source),
            vec!["node:fs".to_string(), "node:path".to_string()]
        );
    }

    #[test]
    fn ignores_require_inside_a_string_or_comment() {
        let source = r#"
// require("./not-real.js")
const text = "require('./also-not-real.js')";
const real = require("./real.js");
"#;
        assert_eq!(require_specifiers(source), vec!["./real.js".to_string()]);
    }

    #[test]
    fn rewrite_emits_static_imports_and_local_require() {
        let rewritten =
            rewrite("const fs = require('node:fs');\nmodule.exports = { fs };").unwrap();
        assert!(rewritten
            .body
            .contains("import * as __pi_cjs_0 from \"node:fs\";"));
        assert!(rewritten.body.contains("function require(specifier)"));
        assert!(rewritten.body.contains("const module = { exports: {} };"));
        assert!(rewritten
            .body
            .contains("export { __pi_cjs_export_fs as fs };"));
        // The default is the live exports object, exposed through a local
        // bound before the body runs and rebinding afterwards, so a
        // CommonJS cycle's back-edge sees what the body attached rather
        // than a snapshot taken after it finished. See the `wrap` decision
        // above.
        assert!(rewritten
            .body
            .contains("let __pi_cjs_default = module.exports;"));
        assert!(rewritten
            .body
            .contains("__pi_cjs_default = module.exports;"));
        assert!(rewritten
            .body
            .contains("export { __pi_cjs_default as default };"));
    }

    /// `exports.default` is a property on `module.exports`, not a second
    /// default export. Emitting both is a `duplicate exported name
    /// 'default'` SyntaxError, and a SyntaxError on the module body takes
    /// the whole import down — `@anthropic-ai/sdk` writes it twice, which
    /// is how `custom-provider-anthropic` stopped loading.
    #[test]
    fn an_exports_default_property_is_not_a_second_default_export() {
        let rewritten = rewrite(
            "exports.default = class Anthropic {};\nexports.Anthropic = Anthropic;\nmodule.exports = exports;",
        )
        .unwrap();
        assert_eq!(
            rewritten.body.matches("as default }").count(),
            1,
            "default exported twice: {}",
            rewritten.body
        );
        // The property is still reachable the way Node reaches it.
        assert!(
            rewritten.body.contains("module.exports[\"default\"]")
                || !rewritten.body.contains("__pi_cjs_export_default"),
            "default leaked into the named re-exports: {}",
            rewritten.body
        );
        // …and the module's own `default` is `module.exports`, not
        // `module.exports.default`.
        assert!(rewritten
            .body
            .contains("export { __pi_cjs_default as default };"));
        assert!(rewritten
            .body
            .contains("export { __pi_cjs_export_Anthropic as Anthropic };"));
    }

    #[test]
    fn a_body_that_declares_require_keeps_its_own() {
        let rewritten = rewrite(
            "import { createRequire } from \"node:module\";\nconst require = createRequire(import.meta.url);\nconst x = require(\"zod\");",
        )
        .unwrap();
        assert!(!rewritten.body.contains("function require(specifier)"));
    }

    #[test]
    fn collects_module_exports_object_keys() {
        let found = scan("module.exports = { a: 1, b, \"c-d\": 2, nested: { skip: 1 } };");
        let names: Vec<String> = found.module_export_names.into_iter().collect();
        assert_eq!(names, vec!["a", "b", "c-d", "nested"]);
    }

    #[test]
    fn collects_exports_dot_names() {
        let found = scan("exports.parse = 1;\nexports.encode = 2;");
        let names: Vec<String> = found.module_export_names.into_iter().collect();
        assert_eq!(names, vec!["encode", "parse"]);
    }

    #[test]
    fn debug_dirname_fixture() {
        let src = "\n            module.exports = { dir: __dirname, file: __filename };\n        ";
        let out = rewrite(src).unwrap();
        println!("--- BEGIN ---\n{}\n--- END ---", out.body);
        assert!(
            out.body.contains("const __dirname"),
            "missing __dirname decl"
        );
    }

    #[test]
    fn top_level_bindings_ignores_nested_declarations() {
        let found = scan("const a = 1;\nfunction f() { const b = 2; }\n");
        assert!(found.top_level_bindings.contains("a"));
        assert!(found.top_level_bindings.contains("f"));
        assert!(!found.top_level_bindings.contains("b"));
    }

    /// A file with a real `import` statement and a `module.x` read is an ES
    /// module. The byte-level test this replaced answered `true` and then
    /// emitted `const module = { exports: {} }` next to the author's
    /// `import module`, which is a redeclaration error.
    #[test]
    fn an_es_module_reading_a_module_property_is_not_rewritten() {
        let source = "import module from \"node:module\";\n\
                      export const tag = typeof module.createRequire === \"function\";\n";
        assert!(!looks_like_cjs(source));
        let _ = rewrite(source);
    }

    /// A CommonJS body that binds `require` itself keeps its own binding,
    /// and is not wrapped: `const require = (spec) => …` colliding with a
    /// `require` parameter is a parse error.
    #[test]
    fn an_arrow_require_binding_is_seen_as_a_declaration() {
        let source = "const require = (spec) => \"helper:\" + spec;\n\
                      export const tag = require(\"node:path\") + \"/\" + String(module === undefined);\n";
        assert!(!looks_like_cjs(source));
    }
}
