//! The `Resolver` + `Loader` pair installed on the QuickJS runtime.
//!
//! # Why two objects and not one
//!
//! QuickJS calls the resolver for *every* `import` — static, dynamic, and
//! transitive — and it calls it with the specifier exactly as written.
//! It calls the loader only for the names the resolver returned, and it
//! caches their result. So the split the engine forces matches the split
//! the host wants: resolution is a pure name→name mapping that can be
//! done without touching the filesystem, and loading is the expensive
//! half (read, transpile, rewrite, prefix).
//!
//! # What the resolver answers
//!
//! * `.`-prefixed and `/`-prefixed specifiers — a path relative to the
//!   importing module's directory, *confined* to the owning extension or
//!   package. [`crate::package_resolver`] and the host's
//!   `relative_import_root` own that rule; this module calls them.
//! * bare specifiers — a package lookup through the real `node_modules`
//!   tree, via [`crate::package_resolver::resolve`].
//! * `node:*` / `typebox` / `@earendil-works/*` and friends — a *virtual*
//!   module name the shim registers. The loader's answer for these is
//!   empty: the name is already a module in the engine, and returning a
//!   module for it here would shadow it.
//!
//! # What the loader answers
//!
//! A declared module whose body came from disk, or — for a virtual name —
//! nothing at all, which is how the loader defers to the already-installed
//! module object.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use rquickjs_core::loader::{ImportAttributes, Loader, Resolver};
use rquickjs_core::{Ctx, Module, Result as JsResult};

use crate::ts_transpiler::SourceKind;

/// What the loader needs from the host to resolve a specifier.
///
/// Narrow on purpose: it is the intersection of "which files may this
/// extension reach" and "which module registry is live", and nothing
/// else. The host implements it; tests implement it with a temp
/// directory. Keeping it a trait rather than a `&Inner` is what keeps
/// this module unit-testable without a QuickJS runtime.
pub trait ModuleHost: Send + Sync {
    /// Directories the current extension may import from, in priority
    /// order. The first is its own root.
    ///
    /// Returns an empty vector when there is no extension in scope, which
    /// the resolver reports as an error naming the specifier.
    fn import_roots(&self) -> Vec<PathBuf>;

    /// Virtual specifiers the shim has installed a module object for.
    ///
    /// The resolver returns these unchanged and the loader declines to
    /// produce a body, so the engine's own module registration wins.
    fn is_virtual_specifier(&self, specifier: &str) -> bool;

    /// Read a module's source from a *registered* in-memory module, if
    /// the host has one. Today this covers the extension entry file that
    /// was handed to `load()` rather than read from disk, and the
    /// `pi://` inline modules tests use.
    ///
    /// `None` means "read it off disk".
    fn in_memory_source(&self, path: &Path) -> Option<String> {
        let _ = path;
        None
    }

    /// The export names one virtual module declares, split into the names
    /// it can answer and the ones it documents as a gap.
    ///
    /// A real ES module has a static export list, and QuickJS resolves a
    /// named import against it. The shim's modules are objects, so the
    /// host is the only place that list exists. It is consulted for the
    /// *link-time* questions: a named import of a gap has to fail with the
    /// module's own reason, and a named import of a name the module never
    /// declared has to fail the way any unknown export does.
    ///
    /// `None` means "not a virtual module this host can describe", and the
    /// import is left to the engine.
    fn virtual_export_table(&self, specifier: &str) -> Option<VirtualExportTable> {
        let _ = specifier;
        None
    }

    /// What to call the boundary this importer's relative imports are
    /// confined to, for the refusal message: `"package"` when the importer
    /// ships inside an installed package, `"extension"` otherwise.
    ///
    /// It exists because the same refusal is produced by two different
    /// rules — a dependency may not climb out of its own package, a loose
    /// extension may not climb out of its own directory — and an author
    /// reading the error needs to know which one they hit. The default
    /// answers from the `node_modules` shape alone, which is right for a
    /// host that has no package registry; the real host overrides it with
    /// the entry's own `package_root`.
    /// The reason an import of a *known* virtual name cannot be answered.
    ///
    /// `node:*` and `@earendil-works/*` name surfaces an extension is
    /// entitled to count on, so a missing one is an error rather than an
    /// optional dependency. The message names the specifier and the set
    /// this host does answer, which is the difference between "your
    /// dependency is not installed" and "this host has no implementation
    /// for it".
    ///
    /// `None` means "not a virtual name", and the import falls through to
    /// the ordinary package route.
    fn unsupported_virtual_error(&self, specifier: &str) -> Option<String> {
        let _ = specifier;
        None
    }

    /// What to call the boundary this importer's relative imports are
    /// confined to, for the refusal message: `"package"` when the importer
    /// ships inside an installed package, `"extension"` otherwise.
    ///
    /// It exists because the same refusal is produced by two different
    /// rules — a dependency may not climb out of its own package, a loose
    /// extension may not climb out of its own directory — and an author
    /// reading the error needs to know which one they hit. The default
    /// answers from the `node_modules` shape alone, which is right for a
    /// host that has no package registry; the real host overrides it with
    /// the entry's own `package_root`.
    fn boundary_label(&self, importer: &Path) -> &'static str {
        if crate::package_resolver::owning_package_dir(importer).is_some() {
            "package"
        } else {
            "extension"
        }
    }
}

/// The last untruncated resolver/loader failure, shared with the host.
///
/// QuickJS formats a thrown error into a fixed 255-byte buffer, so the
/// message it reports for a resolution failure stops right before the part
/// that says *why* — the containment tail ("…, which is outside the
/// extension directory …") is the first thing to go, and it is exactly
/// what an extension author needs. The full text is recorded here by the
/// resolver/loader and read back by the host, which folds it into the
/// `Load` error instead of the truncated engine copy.
#[derive(Default)]
pub struct ModuleErrorSink {
    last: Mutex<Option<String>>,
}

impl ModuleErrorSink {
    /// An empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the reason for the failure the engine is about to report.
    pub fn record(&self, message: String) {
        if let Ok(mut slot) = self.last.lock() {
            *slot = Some(message);
        }
    }

    /// Take the recorded reason, clearing it. The caller uses it once, at
    /// the point it turns the engine's error into its own.
    pub fn take(&self) -> Option<String> {
        self.last.lock().ok().and_then(|mut slot| slot.take())
    }
}

/// One virtual module's static export list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VirtualExportTable {
    /// Names the module answers.
    pub implemented: Vec<String>,
    /// Names the module declares but cannot answer, with the reason. A
    /// named import of one of these is a link-time failure that reports
    /// the reason, which is the difference between "this build has no
    /// PowerShell tool" and "no such export".
    pub gaps: Vec<(String, String)>,
}

impl VirtualExportTable {
    /// Whether `name` is either answered or a documented gap, i.e.
    /// whether a named import of it should link at all.
    pub fn declares(&self, name: &str) -> bool {
        self.implemented.iter().any(|known| known == name)
            || self.gaps.iter().any(|(known, _)| known == name)
    }

    /// The reason `name` is missing, when it is a documented gap.
    pub fn gap_reason(&self, name: &str) -> Option<&str> {
        self.gaps
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, reason)| reason.as_str())
    }
}

/// The shared cache and the host handle.
struct LoaderState {
    host: Arc<dyn ModuleHost>,
    /// Compiled bodies, keyed by the resolved name. A module is loaded
    /// once per runtime by the engine anyway; this is here so a *dynamic*
    /// import of a name the engine evicted, and the resolver's repeated
    /// calls, do not re-transpile a 5 MB bundle.
    cache: HashMap<String, String>,
}

/// Resolver handed to `Runtime::set_loader`.
pub struct ExtensionModuleResolver {
    state: Arc<Mutex<LoaderState>>,
    /// Shared with the loader and the host; see [`ModuleErrorSink`].
    errors: Arc<ModuleErrorSink>,
}

/// Loader handed to `Runtime::set_loader`.
pub struct ExtensionModuleLoader {
    state: Arc<Mutex<LoaderState>>,
    errors: Arc<ModuleErrorSink>,
}

/// The shared state, recovered from a poisoned lock.
///
/// A `Mutex` rather than an `RwLock`: the read side of the resolver calls
/// back into the host, and a read guard held across that call would be a
/// re-entrancy hazard for any future caller that loads a module while
/// resolving one. Poison tolerance is deliberate — the only critical
/// sections are a `host.clone()` and a cache lookup, neither of which can
/// leave a half-updated state behind, and a panic raised by unrelated JS
/// must not disable module loading for the rest of the process.
fn state_of(state: &Mutex<LoaderState>) -> MutexGuard<'_, LoaderState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Build the resolver + loader pair that share one cache.
///
/// The host passes the same [`ModuleErrorSink`] it keeps, so the reason a
/// resolution or load failed survives the engine's 255-byte truncation of
/// the thrown message.
///
/// The state is `Arc<Mutex<_>>` rather than `Rc<RefCell<_>>` because the
/// pair has to be `Send`: the engine keeps it for the whole runtime, and a
/// host that drives extensions from a multi-threaded async task cannot put
/// a `!Send` loader on a spawned future. Access is serialised regardless —
/// the engine drives the resolver and the loader from one runtime loop.
pub fn pair(
    host: Arc<dyn ModuleHost>,
    errors: Arc<ModuleErrorSink>,
) -> (ExtensionModuleResolver, ExtensionModuleLoader) {
    let state = Arc::new(Mutex::new(LoaderState {
        host,
        cache: HashMap::new(),
    }));
    (
        ExtensionModuleResolver {
            state: Arc::clone(&state),
            errors: Arc::clone(&errors),
        },
        ExtensionModuleLoader { state, errors },
    )
}

impl Resolver for ExtensionModuleResolver {
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> JsResult<String> {
        // A registered `resolve` hook answers *instead of* this resolver:
        // node consults registered hooks before the default loaders, and the
        // `Ctx` rquickjs hands this method is exactly what makes the call
        // possible — the hooks are JavaScript, and the loader was given the
        // context they live in.
        let mut effective = name.to_string();
        if let Some(answer) = crate::runtime::loader::call_resolve_hook(ctx, name, base) {
            if answer.get("__pi_chain").and_then(serde_json::Value::as_str) == Some("resolve") {
                // The hook called `nextResolve(specifier)`: node's chain
                // hands the request to the next link, and here the next —
                // and last — link is this host's own resolution, which is
                // what the fall-through below performs on the specifier
                // the hook named.
                if let Some(chained) = answer.get("specifier").and_then(serde_json::Value::as_str) {
                    effective = chained.to_string();
                }
            } else if let Some(url) = answer.get("url").and_then(serde_json::Value::as_str) {
                // A hook answers a URL (`pathToFileURL(alias).href` is the
                // shape node documents); this host names modules by path, so
                // a `file:` URL is decoded. The answer is *final* — node's
                // contract is that it is the resolved URL and resolution
                // does not continue — which is also why a URL naming a file
                // outside the extension's roots is not re-confined here: the
                // hook is the extension's own code, and narrowing what it
                // may name would be a policy this layer does not own.
                return Ok(local_module_name(url));
            }
        }
        let effective = local_module_name(&effective);
        let specifier = effective.trim();
        if specifier.is_empty() {
            return Err(rquickjs_core::Error::new_resolving(base, effective));
        }

        // Import attributes are deliberately not consulted here: QuickJS
        // parses `with { … }` but does not hand the attributes to the
        // resolver, so the clause is validated in
        // [`crate::runtime::unsupported_import_attribute`] while the source
        // is still text.
        let _ = _attributes;

        let host = state_of(&self.state).host.clone();

        match resolve_specifier(host.as_ref(), base, specifier) {
            Ok(resolved) => Ok(resolved),
            Err(reason) => {
                self.errors.record(reason.clone());
                Err(rquickjs_core::Error::new_resolving_message(
                    base, effective, reason,
                ))
            }
        }
    }
}

impl Loader for ExtensionModuleLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> JsResult<Module<'js, rquickjs_core::module::Declared>> {
        let source = {
            let mut state = state_of(&self.state);
            if let Some(cached) = state.cache.get(name) {
                cached.clone()
            } else {
                // A registered `load` hook answers *instead of* the disk:
                // node consults registered hooks before its default loaders,
                // and an extension that registered one did so to supply the
                // source itself. A hook that deferred with `nextLoad(url)`
                // gets the default loader for the URL it named, which is
                // what the rest of the chain does for the original name.
                let body = match call_load_hook(ctx, name) {
                    LoadHookOutcome::Source(source) => source,
                    LoadHookOutcome::Chain(chained) => {
                        let host = Arc::clone(&state.host);
                        load_body(host.as_ref(), &chained).inspect_err(|err| {
                            // The engine truncates the message it reports;
                            // keep the full one where the host can read it.
                            self.errors.record(err.to_string());
                        })?
                    }
                    LoadHookOutcome::None => {
                        let host = Arc::clone(&state.host);
                        load_body(host.as_ref(), name).inspect_err(|err| {
                            self.errors.record(err.to_string());
                        })?
                    }
                };
                state.cache.insert(name.to_string(), body.clone());
                body
            }
        };

        // The bytecode cache answers the biggest slice of a cold start:
        // the engine re-parsing the same dependency graph every process.
        // A hit restores the declared module without running the parser;
        // a miss declares from source and leaves the bytecode for the
        // next process. Every failure on either side — no cache dir, an
        // unreadable entry, bytes a different engine build wrote —
        // degrades to the source path, so the cache can only ever speed
        // a load up, never break one.
        if let Some(cache_dir) = crate::runtime::default_cache_dir() {
            let key = crate::module_cache::bytecode::cache_key(&source, name);
            if let Some(bytes) = crate::module_cache::bytecode::lookup(&cache_dir, &key) {
                if let Ok(module) = pi_extensions_ffi::module_from_bytecode(ctx, &bytes) {
                    return Ok(module);
                }
                // A stale entry (an engine build changed the format) or a
                // corrupted one: the source is still the truth.
            }
            let declared = Module::declare(ctx.clone(), name.to_string(), source)?;
            // `write` on the declared module costs one serializer pass
            // over the parse tree; against a parse that is an order of
            // magnitude more expensive it is the cheap half of the trade,
            // and it is paid once per body per machine, not per process.
            if let Ok(bytes) = declared.write(rquickjs_core::module::WriteOptions::default()) {
                crate::module_cache::bytecode::store(&cache_dir, &key, &bytes);
            }
            return Ok(declared);
        }

        Module::declare(ctx.clone(), name.to_string(), source)
    }
}

/// The `pi://` name the loader uses for a missing package's stub.
///
/// A scheme rather than a path, so it can never collide with a real file
/// and `Path::is_file` is never consulted for it.
const STUB_PREFIX: &str = "pi://stub/";

fn stub_name(specifier: &str, importer: &str) -> String {
    format!("{STUB_PREFIX}{specifier}?{importer}")
}

/// The specifier a stub module name stands for, or `None` for a real path.
fn stub_specifier(name: &str) -> Option<&str> {
    name.strip_prefix(STUB_PREFIX)?
        .split_once('?')
        .map(|(specifier, _)| specifier)
}

/// The importer a stub name was resolved for.
///
/// The engine hands the loader only the resolved name, so the importing
/// file has to travel in it. It is appended rather than hashed because the
/// only consumer is a lookup in the host's in-memory source table, and a
/// readable name is what makes a stack trace through a stub legible.
fn base_of(name: &str) -> &str {
    name.split_once('?')
        .map(|(_, importer)| importer)
        .unwrap_or(name)
}

/// Turn one specifier into the name the engine will look up.
fn resolve_specifier(host: &dyn ModuleHost, base: &str, specifier: &str) -> Result<String, String> {
    // A resolved name may already carry a scheme: the engine reads
    // `import.meta.url` back as the module name, and a module that
    // re-imports itself by URL should not be resolved twice.
    if specifier.starts_with("file://") {
        return Ok(specifier.to_string());
    }

    // A virtual module resolves to itself and gets its body from the
    // host's facade table, so this has to be decided before any filesystem
    // work — a specifier like `node:path` would otherwise be probed for as
    // a path (absolute) and reported as a missing file.
    if host.is_virtual_specifier(specifier) {
        // A bare builtin name (`assert`, `async_hooks`, `path`) is an alias
        // of the `node:`-prefixed one, and Node resolves both to the *same*
        // module object. Canonicalising to the prefixed spelling here is
        // what keeps that true across the facade boundary: two names for
        // one module have to reach one engine module, or
        // `import * as a from "assert"; import * as b from "node:assert"`
        // would hand out two objects and a class identity check fails.
        if !specifier.starts_with('@') && !specifier.starts_with("node:") {
            let prefixed = format!("node:{specifier}");
            if host.is_virtual_specifier(&prefixed) {
                return Ok(prefixed);
            }
        }
        return Ok(specifier.to_string());
    }

    let importer = Path::new(base);
    let roots = host.import_roots();
    if roots.is_empty() {
        return Err(format!(
            "import \"{specifier}\": no extension is in scope to resolve it against"
        ));
    }

    if !(specifier.starts_with('.') || specifier.starts_with('/')) {
        // A virtual name this host knows but does not implement keeps its
        // own error: it is a missing surface, not an unbundled dependency.
        if let Some(reason) = host.unsupported_virtual_error(specifier) {
            return Err(reason);
        }
        // A bare specifier: an npm package resolved against the real
        // `node_modules` tree. `crate::package_resolver` owns the
        // containment rule.
        let importer_path = if importer.is_file() {
            importer.to_path_buf()
        } else {
            roots
                .first()
                .cloned()
                .unwrap_or_else(|| PathBuf::from(base))
                .join("__entry__.mjs")
        };
        let resolved = if specifier.starts_with('#') {
            // `#internal` imports resolve through the importer's own
            // `package.json`, confined to the root it is allowed to read.
            let root = import_root_for(&roots, importer);
            crate::package_resolver::resolve_import(&importer_path, specifier, Some(&root))
        } else {
            crate::package_resolver::resolve(&importer_path, specifier)
        };
        return match resolved {
            Some(path) => Ok(path.display().to_string()),
            // A package that is not installed is an *optional* dependency,
            // not a broken extension: `pi-lens` imports `chalk`,
            // `doom-overlay` imports `marked`, and both have to load
            // anyway. The stub is a real module whose export list comes
            // from the importing file's own clauses, and whose every value
            // throws when it is used.
            None => Ok(stub_name(specifier, base)),
        };
    }

    // A path specifier, confined to the importing file's root.
    let root = import_root_for(&roots, importer);
    let base_dir = importer
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.clone());
    let joined = if specifier.starts_with('/') {
        PathBuf::from(specifier)
    } else {
        base_dir.join(specifier)
    };

    let canonical_root = root.canonicalize().map_err(|err| {
        format!(
            "relative import \"{specifier}\" cannot be resolved: the extension directory {} \
             does not exist or is unreadable: {err}",
            root.display()
        )
    })?;

    let mut tried = Vec::new();
    for candidate in candidates(&joined) {
        if !candidate.is_file() {
            tried.push(candidate.display().to_string());
            continue;
        }
        let real = candidate.canonicalize().map_err(|err| {
            format!(
                "relative import \"{specifier}\" cannot resolve {}: {err}",
                candidate.display()
            )
        })?;
        if !real.starts_with(&canonical_root) {
            // The boundary is named by which *kind* of root it is: a file
            // that lives inside an installed package is confined to that
            // package, everything else to the extension directory. The
            // distinction is what the containment tests assert on, and it
            // is the one thing that says which rule refused the import.
            let kind = host.boundary_label(importer);
            return Err(format!(
                "import \"{specifier}\" resolves to {}, which is outside the {kind} \
                 directory {}",
                real.display(),
                canonical_root.display()
            ));
        }
        return Ok(real.display().to_string());
    }

    Err(format!(
        "relative import \"{specifier}\" does not resolve to a file (tried {})",
        tried.join(", ")
    ))
}

/// The root one importer is confined to.
///
/// A file inside an installed package is confined to that package —
/// `@juicesharp/rpiv-config` importing `./config.js` must not resolve
/// against the extension that pulled it in. Everything else falls back to
/// the extension's own root, which is the first entry `import_roots`
/// reports.
fn import_root_for(roots: &[PathBuf], importer: &Path) -> PathBuf {
    if let Some(package) = crate::package_resolver::owning_package_dir(importer) {
        return package;
    }
    roots.first().cloned().unwrap_or_else(|| PathBuf::from("."))
}

/// The candidates one relative specifier is probed against, in order.
///
/// The first entry is always the specifier itself, so an import that names
/// a real file still reaches that file. The rest are the compatibility
/// rewrites a TypeScript author relies on:
///
/// * a specifier whose extension is *emitted* and not *source* — `.mjs` for
///   `.mts`, `.cjs` for `.cts`, `.js` for `.ts` / `.tsx` — is rewritten to
///   the source sibling, because that is what `NodeNext` resolution means
///   and what the file on disk is named. All four spellings are probed
///   because a `.js` specifier may legitimately name either a real `.js`
///   file or a `.ts` one;
/// * a specifier with no extension at all gets the whole list appended,
///   plus the `index.*` forms, which is Node's CommonJS behaviour and what
///   `import "./helper"` means in a bundled extension.
fn candidates(joined: &Path) -> Vec<PathBuf> {
    let mut out = vec![joined.to_path_buf()];
    match joined.extension().and_then(|ext| ext.to_str()) {
        Some("mjs") => out.push(joined.with_extension("mts")),
        Some("cjs") => out.push(joined.with_extension("cts")),
        Some("js") => {
            out.push(joined.with_extension("ts"));
            out.push(joined.with_extension("tsx"));
        }
        // `tsx` is JSX-flavoured TypeScript, so a `.tsx` import may name a
        // `.ts` sibling but never the reverse.
        Some("tsx") => out.push(joined.with_extension("ts")),
        None => {
            for ext in ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "json"] {
                out.push(joined.with_extension(ext));
            }
            for ext in ["ts", "tsx", "js", "mjs", "cjs"] {
                out.push(joined.join(format!("index.{ext}")));
            }
        }
        _ => {}
    }
    out
}

/// Largest module file the loader will read off disk.
///
/// The extension's own entry is sized by preflight; a helper reached
/// through `import "./big"` is not, so the loader needs a limit of its
/// own or an import becomes a way to make the host allocate whatever the
/// file happens to contain. Anything past this is a broken extension
/// either way.
const MAX_MODULE_SOURCE_BYTES: u64 = 8 * 1024 * 1024;

/// Read a resolved module and compile it into a body.
///
/// The order matters. TypeScript is stripped first, because the CommonJS
/// markers are looked for in what the engine will actually run: a `.ts`
/// file whose only `require` is inside an erased type position is an ES
/// module, and testing the raw text would route it down the CommonJS path
/// and give it a `module` object it never asked for.
/// Call the `resolve` hook a `module.registerHooks` call installed.
///
/// # Why this is possible at all
///
/// `Resolver::resolve` and `Loader::load` are **handed the engine's `Ctx`**
/// by rquickjs. That is the documented API — a loader is expected to evaluate
/// JavaScript, which is what a loader in Node does — so calling a hook from
/// here is not a re-entry into a locked engine; it is the call the trait was
/// designed for. (An earlier revision of this file's docs claimed the
/// opposite; the trait signature settles it.)
///
/// The hook is reached through `globalThis.__pi_module_hooks`, which the
/// module fragment installs, and the handshake is flattened to strings: this
/// side passes a JSON request and reads a JSON answer, and the fragment's
/// wrapper converts both ways so a hook sees node's own signature.
fn call_module_hook(
    ctx: &Ctx<'_>,
    which: &str,
    request: &serde_json::Value,
) -> Option<serde_json::Value> {
    let hooks: rquickjs_core::Value<'_> = ctx.globals().get("__pi_module_hooks").ok()?;
    let bridge = hooks
        .as_object()?
        .get::<_, rquickjs_core::Value<'_>>(which)
        .ok()?;
    if !bridge.is_function() {
        return None;
    }
    let function = bridge.into_function()?;
    let answer: Option<String> = function
        .call((request.to_string(), "{}".to_string()))
        .ok()
        .flatten();
    serde_json::from_str(&answer?).ok()
}

/// The `resolve` hook's answer for one specifier, if a hook answered.
pub(crate) fn call_resolve_hook(
    ctx: &Ctx<'_>,
    specifier: &str,
    parent_url: &str,
) -> Option<serde_json::Value> {
    call_module_hook(
        ctx,
        "resolve",
        &serde_json::json!({ "specifier": specifier, "context": { "parentURL": parent_url } }),
    )
}

/// What a registered `load` hook had to say about one URL.
pub(crate) enum LoadHookOutcome {
    /// The hook supplied the source itself, node's `{ source }` answer.
    Source(String),
    /// The hook deferred with `nextLoad(url)`: the default loader runs for
    /// the URL the hook named, which node's chain would have done next.
    Chain(String),
    /// No hook answered (none is registered, or this one declined).
    None,
}

/// The `load` hook's answer for one URL, if a hook had one.
pub(crate) fn call_load_hook(ctx: &Ctx<'_>, url: &str) -> LoadHookOutcome {
    let Some(answer) = call_module_hook(ctx, "load", &serde_json::json!({ "url": url })) else {
        return LoadHookOutcome::None;
    };
    if answer.get("__pi_chain").and_then(serde_json::Value::as_str) == Some("load") {
        return match answer.get("url").and_then(serde_json::Value::as_str) {
            Some(chained) => LoadHookOutcome::Chain(chained.to_string()),
            None => LoadHookOutcome::None,
        };
    }
    match answer.get("source").and_then(serde_json::Value::as_str) {
        Some(source) => LoadHookOutcome::Source(source.to_string()),
        None => LoadHookOutcome::None,
    }
}

/// The module name a `file://` URL stands for: the path it decodes to.
///
/// Module names in this host are plain paths — `resolve_specifier` answers
/// `path.display()` — while `import.meta.url` and every node-shaped module
/// API speak `file:///…`. Both spellings have to name one file, so a URL is
/// decoded on the way into resolution instead of being handed to
/// [`load_body`], which would look for a file *literally named*
/// `file:///…`. Decoding here is also what keeps one module from becoming
/// two: the engine's module table is keyed on the name this resolver
/// answers.
///
/// A URL this host cannot turn into a local path — a remote host, a
/// relative path, an encoded `/` — is left as it stands. `load_body` then
/// reports "is not a file", which is the same verdict one step later and
/// does not invent a path node itself would have refused.
///
/// A decoded path is canonicalised, because that is what the path branch of
/// [`resolve_specifier`] does: without it the URL spelling and the path
/// spelling of one file (a symlinked `/tmp` on macOS is the everyday case)
/// would be two names, and the engine's module table would hand out two
/// module objects for one file. Canonicalising here is safe on a relative
/// name only because the input was a URL — a `file:` URL is absolute by
/// construction, so this cannot depend on the process's working directory.
fn local_module_name(name: &str) -> String {
    match crate::fs_paths::file_url_to_path(name) {
        Some(Ok(path)) => std::fs::canonicalize(&path)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned(),
        Some(Err(_)) | None => name.to_string(),
    }
}

fn load_body(host: &dyn ModuleHost, name: &str) -> JsResult<String> {
    // A `file://` URL names the same file its decoded path does. The
    // resolver already decodes what it answers, so this catches the names
    // that reach `load` without passing through it — a `nextLoad(url)`
    // chain, and the entry module the host itself was handed.
    let decoded = local_module_name(name);
    let name: &str = &decoded;
    let path = Path::new(name);

    // The in-memory table comes first, and its answer is final: a body
    // deposited there has already been compiled and prefixed. That covers
    // a virtual specifier like `node:path` — which has no extension, so
    // `SourceKind::for_path` would refuse it — and the entry file the host
    // was handed rather than read from disk.
    if let Some(source) = host.in_memory_source(path) {
        // A body deposited here has already been compiled and prefixed, so
        // it is not recompiled — but the link-time import check still has
        // to run. The *entry* module is the one that goes through this
        // path, and `import { createAllTools } from "…"` is exactly the
        // import that must fail before the engine links it. A virtual
        // specifier's facade body has no static imports, so the check is a
        // no-op for it.
        if !host.is_virtual_specifier(name) {
            check_virtual_imports(host, &source)
                .map_err(|reason| rquickjs_core::Error::new_loading_message(name, reason))?;
        }
        return Ok(source);
    }

    if let Some(specifier) = stub_specifier(name) {
        // The names come from the *importing* module, and that module is
        // usually a file on disk: the in-memory table only ever holds the
        // entry module and the virtual facades, so a stub requested by a
        // transitively loaded file (`pi-mcp-adapter/index.ts` re-exporting
        // `./direct-tool-surface.ts`, whose first line imports
        // `{ Check, Errors } from "typebox/value"`) found an empty name list
        // and answered a stub that exported nothing. Reading the importer is
        // what makes the transitive case work; a module that is in neither
        // place still degrades to the empty list rather than failing the
        // load, because a stub with no names is still a linkable module and
        // its members raise a named error when they are called.
        // Two `typebox` subpaths are *implemented* here rather than stubbed:
        // the host answers them from this position — after package
        // resolution has already failed — so an installed `typebox` keeps its
        // own `value` / `compile`, and one that is missing gets working
        // validation instead of a stub that throws on first use.
        if let Some(body) = crate::runtime::builtins::typebox::stub_implementation(specifier) {
            return Ok(body.to_string());
        }
        let importer = base_of(name);
        let source = host
            .in_memory_source(Path::new(importer))
            .or_else(|| std::fs::read_to_string(importer).ok());
        let names = source
            .map(|source| crate::runtime::import_names_for(&source, specifier))
            .unwrap_or_default();
        return Ok(crate::runtime::missing_package_stub(specifier, &names));
    }

    if !path.is_file() {
        return Err(rquickjs_core::Error::new_loading_message(
            name,
            format!("{name} is not a file"),
        ));
    }

    let kind = SourceKind::for_path(path).ok_or_else(|| {
        rquickjs_core::Error::new_loading_message(
            name,
            format!("{name} is not a module this host evaluates"),
        )
    })?;

    // The size is checked before the read, because `read_to_string`
    // allocates the whole file first and the limit exists to stop that.
    let metadata = std::fs::metadata(path)
        .map_err(|err| rquickjs_core::Error::new_loading_message(name, format!("stat: {err}")))?;
    if metadata.len() > MAX_MODULE_SOURCE_BYTES {
        return Err(rquickjs_core::Error::new_loading_message(
            name,
            format!(
                "{name} is {} bytes, over the {MAX_MODULE_SOURCE_BYTES} byte limit for an \
                 imported module",
                metadata.len()
            ),
        ));
    }

    let raw = std::fs::read_to_string(path)
        .map_err(|err| rquickjs_core::Error::new_loading_message(name, format!("read: {err}")))?;

    // One pipeline, shared with the entry path: refuse an unsupported
    // import attribute by name, blank a hashbang, strip TypeScript, then
    // route a CommonJS body through the real-ESM transform. The body it
    // returns already carries its `import.meta` assignment.
    // The transpile cache is a content-addressed store of the SWC pass, and
    // the dependency path is where it pays: every module an extension
    // imports re-runs the stripper on every boot otherwise, which is a
    // measured 1.0 s for the largest package in the local corpus
    // (`pi-subagents`, a 790 kB bundle) and 2.0 s across 31 modules. A hit
    // is keyed on the file's own bytes, so a changed source can only ever
    // miss — the cache cannot serve a stale body.
    let compiled = crate::runtime::compile_source_cached(
        &raw,
        name,
        kind,
        crate::runtime::default_cache_dir().as_deref(),
    )
    .map_err(|err| rquickjs_core::Error::new_loading_message(name, err.0))?;
    check_virtual_imports(host, &compiled.source)
        .map_err(|reason| rquickjs_core::Error::new_loading_message(name, reason))?;
    Ok(compiled.source)
}

/// Whether every name a module imports from a virtual module is one that
/// module declares.
///
/// The check has to live here rather than in the engine. In the shim a
/// module namespace was a Proxy, so `coding.createAllTools` could throw the
/// SDK's own `ERR_PI_SDK_UNIMPLEMENTED` when the extension touched it; a
/// real ES module has a static namespace, so the read happens at import and
/// the only moment the name is known is before the engine links.
///
/// Two answers, and the difference matters to an author:
///
/// * a name the module *documents* as a gap fails with the module's own
///   reason, because "this build has no PowerShell tool" is actionable and
///   "no such export" is not;
/// * a name the module never declared fails the way any unknown export
///   does, which is what a real ESM import of a missing name does.
///
/// A namespace import binds whatever the module declares, so it is skipped.
pub fn check_virtual_imports(host: &dyn ModuleHost, source: &str) -> Result<(), String> {
    for imported in crate::runtime::typed_import_names_for(source) {
        if imported.namespace || imported.exported == "default" {
            continue;
        }
        // A `node:*` or `@earendil-works/*` specifier this build cannot
        // answer is missing for a different reason than an unknown export,
        // and the resolver would report it that way. The entry module never
        // passes through the resolver, so the same precedence is restated
        // here rather than lost.
        if let Some(reason) = host.unsupported_virtual_error(&imported.specifier) {
            return Err(reason);
        }
        let Some(table) = host.virtual_export_table(&imported.specifier) else {
            continue;
        };
        if let Some(reason) = table.gap_reason(&imported.exported) {
            return Err(format!(
                "Import \"{}\" from \"{}\" is not implemented by the pi extension \n\
                 host: {reason}. See docs/SDK_MODULES.md.",
                imported.exported, imported.specifier
            ));
        }
        if !table.declares(&imported.exported) {
            return Err(format!(
                "Module \"{}\" has no export \"{}\". See docs/SDK_MODULES.md.",
                imported.specifier, imported.exported
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestHost {
        roots: Vec<PathBuf>,
    }

    impl ModuleHost for TestHost {
        fn import_roots(&self) -> Vec<PathBuf> {
            self.roots.clone()
        }
        fn is_virtual_specifier(&self, specifier: &str) -> bool {
            specifier.starts_with("node:")
        }
    }

    #[test]
    fn virtual_specifiers_resolve_to_themselves() {
        let host = TestHost {
            roots: vec![PathBuf::from("/tmp")],
        };
        assert_eq!(
            resolve_specifier(&host, "/tmp/a.mjs", "node:fs").unwrap(),
            "node:fs"
        );
    }

    #[test]
    fn missing_roots_are_reported_with_the_specifier() {
        let host = TestHost { roots: Vec::new() };
        let error = resolve_specifier(&host, "/tmp/a.mjs", "./b.mjs").unwrap_err();
        assert!(error.contains("./b.mjs"), "unexpected error: {error}");
        assert!(error.contains("no extension is in scope"));
    }

    #[test]
    fn a_relative_import_escaping_the_root_is_refused() {
        let dir = std::env::temp_dir().join(format!("pi-runtime-test-{}", std::process::id()));
        let inner = dir.join("ext");
        std::fs::create_dir_all(&inner).unwrap();
        let outside = dir.join("outside.mjs");
        std::fs::write(&outside, "export default 1;").unwrap();

        let host = TestHost {
            roots: vec![inner.clone()],
        };
        let error = resolve_specifier(
            &host,
            &inner.join("a.mjs").display().to_string(),
            "../outside.mjs",
        )
        .unwrap_err();
        assert!(
            error.contains("outside the extension"),
            "unexpected: {error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn entry_without_a_file_extension_probes_the_module_kinds() {
        let dir = std::env::temp_dir().join(format!("pi-runtime-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("helper.ts"), "export const x = 1;").unwrap();

        let host = TestHost {
            roots: vec![dir.clone()],
        };
        let resolved = resolve_specifier(
            &host,
            &dir.join("entry.mjs").display().to_string(),
            "./helper",
        )
        .unwrap();
        assert!(resolved.ends_with("helper.ts"), "unexpected: {resolved}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_module_over_the_size_limit_is_refused_before_it_is_read() {
        let dir = std::env::temp_dir().join(format!("pi-runtime-size-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let big = dir.join("big.mjs");
        let file = std::fs::File::create(&big).unwrap();
        // Sparse, so the test costs no disk and no read: the limit has to
        // be enforced from the metadata, not from the bytes.
        file.set_len(MAX_MODULE_SOURCE_BYTES + 1).unwrap();
        drop(file);

        let host = TestHost {
            roots: vec![dir.clone()],
        };
        let error = load_body(&host, &big.display().to_string()).unwrap_err();
        let message = format!("{error:?}");
        assert!(
            message.contains("byte limit for an imported module"),
            "unexpected: {message}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
