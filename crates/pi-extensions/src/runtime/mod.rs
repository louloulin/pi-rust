//! Rust-owned extension runtime: the ESM loader, the module registry, and
//! the compiled-module pipeline that used to live in `prelude.mjs`.
//!
//! # Why this module exists
//!
//! The shim used to compile every extension itself. It carried a
//! hand-written JavaScript lexer — a source masker, a tokenizer, an
//! `import`/`export` rewriter, and a deferred-binding retry list — and ran
//! the rewritten text through `new Function(...)`. That is roughly 2,900
//! lines of JavaScript whose whole job was to reconstruct what a module
//! system already does, because `rquickjs-core` 0.9 could not load ESM.
//!
//! `rquickjs-core` 0.12 can: `Runtime::set_loader` installs a
//! [`Resolver`] + [`Loader`] pair, QuickJS calls them for every static and
//! dynamic `import`, and a module gets a real `import.meta` object it can
//! assign to. So the loader moves here, and three things follow:
//!
//! * **Live bindings are real.** Node's binding semantics (a cycle reads a
//!   name at *use*, not at import) are what QuickJS implements, so the
//!   deferred-binding/retry machinery has nothing left to do.
//! * **`import.meta.url` is real.** QuickJS never fills `meta_obj` itself,
//!   so the loader prepends `import.meta.url = "…";` to every module body —
//!   the same technique `pi_agent_rust::extensions_js` uses. The common
//!   upstream idiom `dirname(fileURLToPath(import.meta.url))` then works
//!   unmodified.
//! * **Cycles are the engine's problem.** A module that throws while a
//!   dependency is mid-evaluation surfaces the engine's own error instead
//!   of a `with`-scope `inconsistent stack size` fallback.
//!
//! # Ownership
//!
//! Resolution reuses the crate's existing pieces rather than restating
//! them: [`crate::package_resolver`] for bare specifiers,
//! [`crate::ts_transpiler`] for TypeScript/JSON, and [`cjs`] for the
//! CommonJS shapes the upstream ecosystem ships.
//!
//! What the loader deliberately does *not* own is the virtual module
//! inventory (`node:*`, `typebox`, `@earendil-works/*`). Those are
//! answers, not files, and they stay where the values live.

pub(crate) mod builtins;
pub mod cjs;
mod compile;
mod loader;
pub mod mask;
pub mod prepare;
pub mod scan;
pub(crate) mod web_globals;

pub use cjs::{require_specifiers, rewrite as rewrite_cjs, CjsModule};
pub use compile::missing_package_stub as missing_package_stub_body;
pub use compile::{
    compile_entry, compile_entry_cached, compile_file, compile_source, compile_source_cached,
    default_cache_dir, json_to_esm_module, missing_package_stub, prefix_import_meta_url,
    CompileError, CompiledModule,
};
pub use loader::{
    check_virtual_imports, pair, ExtensionModuleLoader, ExtensionModuleResolver, ModuleErrorSink,
    ModuleHost, VirtualExportTable,
};
pub use prepare::{prepare_source, unsupported_import_attribute};
pub use scan::{
    declares_at_top_level, import_names_for, scan as scan_module, typed_import_names_for,
    ImportedName, ModuleScan,
};

/// The JavaScript prelude the host evaluates once when a context boots.
///
/// This is the shrinking remainder of the original `pi-ext-shim.mjs`. The
/// loader, the CommonJS transform and the entry/pure/isolated load paths
/// already moved into Rust, and the ambient Web-platform globals
/// (`fetch`, `Intl`, `Blob`/`File`, the stream pair, `WebSocket`,
/// `structuredClone`, `WebAssembly`, `Performance`) moved next to
/// [`web_globals`]. What is left is the skeleton an extension needs before
/// its own source runs: the virtual module values themselves (`node:*`,
/// `typebox`, `@earendil-works/*`), the `ctx.ui` component registry, the
/// ANSI helpers, and the `pi` global those are assembled into.
///
/// It is a *prelude*, not a loader: nothing here reads extension source off
/// disk, rewrites it, or decides what a module's exports are. Every module
/// it publishes is bridged to Rust through `__pi_virtual_export_table`, so
/// the host owns the export table even while the values are JavaScript.
pub const PRELUDE_SOURCE: &str = concat!(
    include_str!("../../runtime/prelude.mjs"),
    include_str!("../../runtime/sdk_parity.mjs"),
    include_str!("../../runtime/sdk_ports.generated.mjs"),
    include_str!("../../runtime/sdk_exports.mjs")
);

/// Every virtual specifier the Rust side owns, canonical names and aliases
/// alike, in registry order.
///
/// The prelude publishes its own map and this is the other half of the
/// answer to "what can an extension import": a specifier is bridged when
/// either side owns it. `tests/node_builtins.rs` reads both so a module
/// that moves from JavaScript to Rust cannot silently drop out of the
/// compatibility gate on the way.
pub fn rust_owned_virtual_specifiers() -> Vec<&'static str> {
    builtins::registry()
        .iter()
        .flat_map(|module| module.specifiers())
        .collect()
}

/// The compatibility fingerprint: one line per Rust-owned virtual module,
/// listing its canonical specifier and the exports the host checks its
/// fragment against, in registry order.
///
/// This is the single answer to "what does the Rust side bridge, exactly",
/// and it is derived from the same [`builtins::registry`] the host installs,
/// so it cannot drift from what actually boots. `tests/module_fingerprint.rs`
/// pins it against a checked-in snapshot so a change to the bridge surface —
/// a new module, a new export, a dropped one — fails `cargo test` until the
/// snapshot is deliberately updated. That is the gate the plan's P5 asks
/// for: the manifest and the shim fragments cannot disagree silently.
pub fn virtual_module_fingerprint() -> String {
    let mut out = String::new();
    for module in builtins::registry() {
        out.push_str(module.specifier);
        let aliases = module.aliases.join(",");
        if !aliases.is_empty() {
            out.push_str(" | aliases: ");
            out.push_str(&aliases);
        }
        out.push_str(" | exports: ");
        out.push_str(&module.exports.join(","));
        out.push('\n');
    }
    out
}
