//! JS extension loader — bridges `pi-coding-agent` to the embedded
//! QuickJS host in [`pi_extensions`].
//!
//! The agent already ships a JSON-descriptor loader (kept for backwards
//! compatibility with the original Stage 0 path); this module is the
//! newer JS path: it discovers extensions under the project's extension
//! directories (direct files, plus `index.*` / `package.json#pi.extensions`
//! entries of subdirectories, per upstream `loader.ts`) and asks the
//! [`JsExtensionHost`](pi_extensions::JsExtensionHost) to evaluate each.
//!
//! Both paths coexist. `--extensions-dir <dir>` accepts either file
//! shape; the file extension decides which loader runs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pi_extensions::{
    capability_manifest::{load_manifest, ValidatedManifest},
    extension_id,
    policy_snapshot::{ExtensionPolicy, PolicySnapshot},
    ExtensionBridge, ExtensionCapabilities, ExtensionEntry, ExtensionSearchPaths,
    JsExtensionBridge, JsExtensionHost, SourceKind,
};
use pi_protocol::ExtensionEvent;
use thiserror::Error;

use crate::extensions::required_api::{validate_required_api, RequiredApiReport};

/// Failure mode surfaced by the JS loader.
#[derive(Debug, Error)]
pub enum JsLoaderError {
    /// One of the candidate files could not be read.
    #[error("failed to read {path}: {source}")]
    Read {
        /// File path that failed to load.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The host rejected the extension source.
    #[error("failed to evaluate extension: {0}")]
    Eval(String),
    /// The host runtime itself failed.
    #[error("host error: {0}")]
    Host(#[from] pi_extensions::ExtensionError),
    /// The extension's `required_api` declared an entry this build
    /// does not implement. The loader refuses to register the
    /// extension so the author sees the gap at startup.
    #[error("extension {path} {report}")]
    RequiredApi {
        /// Path of the extension that declared the unmet entry.
        path: PathBuf,
        /// The capability report naming every unmet entry.
        report: RequiredApiReport,
    },
    /// The `required_api` header comment was present but not parseable.
    #[error("extension {path} has malformed @required_api header: {detail}")]
    RequiredApiParse {
        /// Path of the extension with the malformed header.
        path: PathBuf,
        /// What about the header could not be parsed.
        detail: String,
    },
}

/// Aggregated view of a single load operation: which extensions
/// landed, which ones failed, and the bridge to drive them.
pub struct JsLoadOutcome {
    /// Bridge the agent uses to dispatch events into the loaded
    /// extensions.
    pub bridge: JsExtensionBridge,
    /// Snapshot of every extension entry the host registered.
    pub entries: Vec<ExtensionEntry>,
    /// Per-file load failures (path + reason).
    pub errors: Vec<(PathBuf, JsLoaderError)>,
}

/// Outcome of a single candidate file: success carries the source
/// string and entry, failure carries the loader error.
#[allow(dead_code)]
enum CandidateResult {
    Ok {
        entry: ExtensionEntry,
        source: String,
    },
    Err {
        path: PathBuf,
        error: JsLoaderError,
    },
}

/// One file the loader will evaluate, plus the package it belongs to.
///
/// The package root travels with the path rather than being re-derived
/// from the filesystem at the point of use. Walking up looking for a
/// `package.json` is the obvious cheaper spelling and it is wrong here:
/// the root would then depend on ambient files the host does not own.
/// `~/.pi/agent/` already holds `auth.json` and `node_modules/`, so a
/// `package.json` appearing beside it — for reasons that have nothing to
/// do with extension containment — would silently widen every loose
/// extension's reach to the user's credentials. The loader already knows
/// which package each file came from; that is the fact worth carrying.
#[derive(Debug, Clone)]
pub struct ExtensionSource {
    /// The file to evaluate.
    pub path: PathBuf,
    /// The installed package root, when the file came from one.
    pub package_root: Option<PathBuf>,
}

impl ExtensionSource {
    /// A file with no package behind it: a search-path walk hit, or a path
    /// the user named with `-e`.
    pub fn loose(path: PathBuf) -> Self {
        Self {
            path,
            package_root: None,
        }
    }
}

/// One extension load pass: the default search paths plus any paths the
/// user named explicitly (`-e <file>` / `--extensions-dir <dir>`).
#[derive(Debug, Clone, Default)]
pub struct ExtensionLoadRequest {
    /// Default `~/.pi/agent/extensions` + `.pi/extensions` roots.
    pub search: ExtensionSearchPaths,
    /// Extra files or directories named on the command line, plus the
    /// extension files contributed by installed packages. Directories are
    /// walked with the same rules as [`ExtensionSearchPaths`].
    pub explicit: Vec<ExtensionSource>,
}

/// Enumerate JS / TS extension files under the search paths and
/// load each one through the host. Returns the bridge + summary.
pub async fn load_extensions(
    host: JsExtensionHost,
    paths: &ExtensionSearchPaths,
    mode: &str,
    has_ui: bool,
    cwd: &str,
) -> JsLoadOutcome {
    let candidates: Vec<ExtensionSource> = paths
        .candidates()
        .into_iter()
        .map(ExtensionSource::loose)
        .collect();
    load_candidates(host, candidates, mode, has_ui, cwd).await
}

/// Like [`load_extensions`], but also loads the files / directories the
/// user named on the command line. Explicit candidates are loaded first
/// and de-duplicated against the default search paths, so `-e` can point
/// at a file that also lives in `.pi/extensions/` without evaluating it
/// twice.
pub async fn load_configured_extensions(
    host: JsExtensionHost,
    request: &ExtensionLoadRequest,
    mode: &str,
    has_ui: bool,
    cwd: &str,
) -> JsLoadOutcome {
    load_candidates(host, configured_candidates(request), mode, has_ui, cwd).await
}

/// The files [`load_configured_extensions`] will evaluate, in load order.
///
/// Public because the capability policy has to be compiled from the *same*
/// set, and the host is built before the load pass runs. Deriving the
/// candidate list twice by hand would let the two disagree about which
/// extensions exist.
pub fn configured_candidates(request: &ExtensionLoadRequest) -> Vec<ExtensionSource> {
    let mut candidates = Vec::new();
    for source in &request.explicit {
        // `expand_explicit` returns the file itself for a file and walks a
        // directory, so the package root rides along onto every file either
        // shape produces. `-e` and `--extensions-dir` arrive with no root
        // and stay loose.
        candidates.extend(
            expand_explicit(&source.path)
                .into_iter()
                .map(|path| ExtensionSource {
                    path,
                    package_root: source.package_root.clone(),
                }),
        );
    }
    candidates.extend(
        request
            .search
            .candidates()
            .into_iter()
            .map(ExtensionSource::loose),
    );
    candidates
}

/// Read `<dir>/manifest.json` next to each candidate, keyed by the same id
/// the loader attributes calls to, so a per-extension policy row lines up
/// with the `pending_extension` the host records.
///
/// A missing manifest is not an error and does not reject the extension —
/// 69 of the upstream examples ship none; the entry is simply absent and the
/// extension resolves through the global layers. A manifest that exists but
/// does not parse is skipped too: reporting it is the loader's job, and a
/// broken manifest must not stop the host from starting.
pub fn collect_manifests(candidates: &[ExtensionSource]) -> HashMap<String, ValidatedManifest> {
    let mut manifests = HashMap::new();
    for candidate in candidates {
        let path = &candidate.path;
        let Some(dir) = path.parent() else { continue };
        let Ok(Some(manifest)) = load_manifest(dir) else {
            continue;
        };
        manifests.insert(extension_id(path), manifest);
    }
    manifests
}

/// Compile the capability policy for a set of extension candidates, under
/// [`ExtensionPolicy::default`].
///
/// The permissive default is the report-only posture of the staged rollout:
/// every hostcall decision becomes observable without anything being
/// refused, which is what the 69 manifest-less upstream examples need.
pub fn compile_policy(candidates: &[ExtensionSource]) -> PolicySnapshot {
    PolicySnapshot::compile(&ExtensionPolicy::default(), &collect_manifests(candidates))
}

/// The `fs` roots each candidate declared, keyed by the same id
/// [`collect_manifests`] uses, for the host's anti-nesting check
/// (see [`pi_extensions::fs_connector::path_is_in_owned_extension_root`]).
///
/// Derived from the manifests rather than declared separately so the roots
/// the ownership rule enforces and the roots the policy was compiled from
/// cannot come from two different reads of the same file. An extension
/// with no manifest, or with a manifest that declares no `fs` scope, is
/// absent — it has no root another extension could be kept out of.
pub fn collect_extension_fs_roots(candidates: &[ExtensionSource]) -> HashMap<String, Vec<PathBuf>> {
    let mut roots: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for (id, manifest) in collect_manifests(candidates) {
        let declared: Vec<PathBuf> = manifest
            .inner
            .capabilities
            .iter()
            .filter(|cap| cap.capability == "fs")
            .filter_map(|cap| cap.scope.as_ref())
            .flat_map(|scope| scope.roots.iter().cloned())
            .collect();
        if !declared.is_empty() {
            roots.insert(id, declared);
        }
    }
    roots
}

/// Resolve an explicit `-e` / `--extensions-dir` path. A file is taken as
/// is; a directory follows the upstream discovery rules (its own entry
/// points, otherwise one level of files and entry subdirectories).
fn expand_explicit(path: &Path) -> Vec<PathBuf> {
    if path.is_dir() {
        pi_extensions::discovery::discover_explicit_dir(path)
    } else {
        vec![path.to_path_buf()]
    }
}

/// Load every candidate that looks like a JS / TS extension. Candidates
/// whose extension is unknown are skipped silently; files that exist but
/// fail to read / evaluate land in [`JsLoadOutcome::errors`].
async fn load_candidates(
    host: JsExtensionHost,
    candidates: Vec<ExtensionSource>,
    mode: &str,
    has_ui: bool,
    cwd: &str,
) -> JsLoadOutcome {
    let bridge = JsExtensionBridge::new(host.clone(), mode.to_string(), has_ui, cwd.to_string());
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for candidate in candidates {
        let path = candidate.path;
        let package_root = candidate.package_root;
        // A file whose extension this host does not evaluate is not a
        // candidate at all.
        if SourceKind::for_path(&path).is_none() {
            continue;
        }
        if !seen.insert(std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone())) {
            continue;
        }
        let id = pi_extensions::extension_id(&path);
        let source = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(source) => {
                errors.push((
                    path.clone(),
                    JsLoaderError::Read {
                        path: path.clone(),
                        source,
                    },
                ));
                continue;
            }
        };
        // Enforce the `required_api` manifest contract before doing
        // any work. An extension that declares a dependency on an API
        // this build does not implement is refused at load time so the
        // gap is visible immediately, instead of crashing on the first
        // call to a missing method.
        match parse_required_api_header(&source) {
            Ok(Some(declared)) => {
                let report = validate_required_api(&declared);
                if !report.is_satisfied() {
                    errors.push((
                        path.clone(),
                        JsLoaderError::RequiredApi {
                            path: path.clone(),
                            report,
                        },
                    ));
                    continue;
                }
            }
            Ok(None) => { /* no header → no constraint */ }
            Err(detail) => {
                errors.push((
                    path.clone(),
                    JsLoaderError::RequiredApiParse {
                        path: path.clone(),
                        detail,
                    },
                ));
                continue;
            }
        }
        // Hand the file to the host as it was written. `JsExtensionHost::load`
        // owns the compile pipeline — TypeScript through SWC's strip pass, a
        // CommonJS body through the real-ESM transform, JSON into a default
        // export — and `entry.source` is the file name it compiles under, so
        // the same pipeline serves this entry and every module it imports.
        // Compiling here as well would run the CommonJS transform twice over
        // one body.
        let entry = ExtensionEntry {
            source: path.clone(),
            id: id.clone(),
            label: None,
            package_root,
        };
        // Per-extension wall time: the load is sequential, so this is also
        // the load's critical path — the number an operator needs when a
        // session takes seconds to start.
        let started = std::time::Instant::now();
        let loaded = host.load(entry.clone(), &source).await;
        tracing::debug!(
            target: "pi_extension",
            path = %path.display(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "extension loaded",
        );
        match loaded {
            Ok(()) => entries.push(entry),
            Err(err) => errors.push((path.clone(), JsLoaderError::Eval(format!("{err}")))),
        }
    }

    JsLoadOutcome {
        bridge,
        entries,
        errors,
    }
}

/// Bridge the host's already-loaded extensions into a wrapper the
/// agent's event loop can consume.
pub fn bridge_for(
    host: JsExtensionHost,
    mode: &str,
    has_ui: bool,
    cwd: &str,
) -> Arc<JsExtensionBridge> {
    Arc::new(JsExtensionBridge::new(
        host,
        mode.to_string(),
        has_ui,
        cwd.to_string(),
    ))
}

/// Build the canonical search paths for a given home / cwd.
pub fn search_paths(home: Option<&Path>, cwd: &Path) -> ExtensionSearchPaths {
    ExtensionSearchPaths::from_env(home, cwd)
}

/// Fan out a [`ExtensionEvent`] through every loaded extension via the
/// bridge. The bridge's [`deliver`](pi_extensions::ExtensionBridge)
/// returns `true` when at least one handler subscribed.
pub async fn dispatch(bridge: &JsExtensionBridge, event: &ExtensionEvent) -> bool {
    bridge.deliver(event).await
}

/// Flatten a [`JsLoadOutcome`] into the JSON-descriptor format the
/// JSON loader path already understands. Used by callers that want
/// to log the load results without depending on the JS host types.
pub fn outcome_to_json(outcome: &JsLoadOutcome) -> Vec<serde_json::Value> {
    outcome
        .entries
        .iter()
        .map(|e| {
            serde_json::json!({
                "source": e.source.display().to_string(),
                "id": e.id,
            })
        })
        .collect()
}

/// Suppress the unused-import warning when this module is included
/// without the JSON loader being wired in (e.g. in a smaller binary).
#[allow(dead_code)]
fn _caps_keepalive() -> ExtensionCapabilities {
    ExtensionCapabilities::default()
}

// ---------------------------------------------------------------------------
// Source compilation pipeline.
//
// The loader used to call a tiny `strip_simple_types` regex pass that
// only knew how to drop `import type` lines. That left every real
// upstream extension — which uses full TypeScript — un-loadable. We
// now route `.ts` / `.tsx` through SWC's `strip` transform (see
// `pi_extensions::ts_transpiler`) and `.cjs` through a CJS → ESM
// rewrite before handing the source to the QuickJS host.
// ---------------------------------------------------------------------------

/// Parse the `@required_api` header from a JS / TS extension source.
///
/// Recognised forms:
///
/// ```text
/// // @required_api ["turn_start", "ui.setWidget"]
/// //  @required_api  [ 'turn_start', 'ui.setWidget' ]
/// ```
///
/// The header is recognised only in the first 32 lines (above any
/// `import` / `module.exports` statements that are likely to appear in a
/// real extension) so a comment containing the substring `@required_api`
/// in a doc block does not get picked up.
///
/// Returns:
///
/// * `Ok(Some(vec))` — header present and parseable.
/// * `Ok(None)` — header absent, no constraint to enforce.
/// * `Err(detail)` — header present but malformed; the loader surfaces
///   the detail so the author can fix the manifest.
pub fn parse_required_api_header(source: &str) -> Result<Option<Vec<String>>, String> {
    for line in source.lines().take(32) {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("//") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix("@required_api") else {
            continue;
        };
        let rest = rest.trim_start();
        // Expect `[ ... ]` (square brackets required so a stray
        // comment like "// @required_api note: …" cannot sneak in).
        let Some(rest) = rest.strip_prefix('[') else {
            return Err("expected `[` after @required_api".to_string());
        };
        let Some(rest) = rest.strip_suffix(']') else {
            return Err("expected closing `]` for @required_api list".to_string());
        };
        let mut entries: Vec<String> = Vec::new();
        for raw in rest.split(',') {
            let token = raw
                .trim()
                .trim_start_matches('"')
                .trim_end_matches('"')
                .trim_start_matches('\'')
                .trim_end_matches('\'')
                .trim();
            if token.is_empty() {
                continue;
            }
            entries.push(token.to_string());
        }
        return Ok(Some(entries));
    }
    Ok(None)
}

/// Resolve the on-disk cache directory for transpiled module sources.
/// Reads `PI_EXTENSION_CACHE_DIR` first (lets operators redirect the
/// cache to a scratch volume), then falls back to
/// `$XDG_CACHE_HOME/pi/extensions` or `$HOME/.cache/pi/extensions`.
/// Returns `None` when no home directory is available — caching is a
/// best-effort optimisation, never a hard requirement.
#[cfg(test)]
mod tests {
    use super::*;
    use pi_extensions::policy_snapshot::{Capability, PolicyDecision, PolicyMode};

    /// An extension directory holding `ext.ts` plus a manifest declaring
    /// only read access. Returns the candidate path.
    fn write_extension_with_manifest(manifest_body: &str, name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pi_policy_{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ext.ts"), "export default () => {};").unwrap();
        std::fs::write(dir.join("manifest.json"), manifest_body).unwrap();
        dir.join("ext.ts")
    }

    #[test]
    fn a_manifest_lands_on_the_row_for_the_id_the_loader_uses() {
        let path = write_extension_with_manifest(
            r#"{"schema":"pi-extension/v1","capabilities":[
                {"capability":"fs","methods":["readFile"]},
                {"capability":"log"}
            ]}"#,
            "keys",
        );
        let manifests = collect_manifests(&[ExtensionSource::loose(path.clone())]);
        assert_eq!(manifests.len(), 1);

        // Keyed under the same `extension_id` the loader attributes calls to,
        // so a decision made for one extension is the one the host will look
        // up. The key is asserted against `extension_id` itself rather than
        // a literal: the id is the source path (see `extension_id`), and a
        // hardcoded stem here would re-assert the two-tier rule that was
        // explicitly rejected.
        let strict = PolicySnapshot::compile(&ExtensionPolicy::new(PolicyMode::Strict), &manifests);
        let actor = extension_id(&path);
        assert!(
            manifests.contains_key(&actor),
            "the manifest is keyed under {actor:?}, got {:?}",
            manifests.keys().collect::<Vec<_>>()
        );
        assert_eq!(
            strict.lookup(Capability::FsRead, Some(&actor)).reason(),
            "manifest_declared"
        );
        assert_eq!(
            strict.lookup(Capability::Log, Some(&actor)).reason(),
            "manifest_declared"
        );
        // The manifest declared one fs method, so the write axis stayed out.
        assert_eq!(
            strict.lookup(Capability::FsWrite, Some(&actor)).reason(),
            "mode_strict"
        );

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn an_extension_without_a_manifest_still_loads_and_still_resolves() {
        let dir = std::env::temp_dir().join("pi_policy_absent");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bare.ts");
        std::fs::write(&path, "export default () => {};").unwrap();

        let snapshot = compile_policy(std::slice::from_ref(&ExtensionSource::loose(path.clone())));
        assert_eq!(snapshot.extension_count(), 0, "no manifest, no row");
        // And the permissive table this build compiles still authorises it.
        assert_eq!(
            snapshot.decision(Capability::Exec, Some("bare")),
            PolicyDecision::Allow
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_malformed_manifest_is_skipped_rather_than_fatal() {
        let path = write_extension_with_manifest("{ not json", "broken");
        // The host must still start with a usable table.
        let snapshot = compile_policy(std::slice::from_ref(&ExtensionSource::loose(path.clone())));
        assert_eq!(snapshot.extension_count(), 0);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn kind_for_known_extensions() {
        assert_eq!(
            SourceKind::for_path(Path::new("/x/y.ts")),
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
            SourceKind::for_path(Path::new("/x/y.tsx")),
            Some(SourceKind::TypeScriptJsx)
        );
        assert_eq!(
            SourceKind::for_path(Path::new("/x/y.json")),
            Some(SourceKind::Json)
        );
    }

    #[test]
    fn id_uses_file_stem() {
        assert_eq!(extension_id(Path::new("/x/y/hello.ts")), "/x/y/hello.ts");
    }

    #[tokio::test]
    async fn load_extensions_finds_files_under_dir() {
        let dir = std::env::temp_dir().join("pi_extensions_loader_e2e");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("alpha.js"),
            r#"
                module.exports = function (pi) {
                    pi.registerTool({
                        name: "alpha",
                        label: "Alpha",
                        description: "alpha",
                        parameters: { type: "object" },
                        execute: function () {
                            return { content: [{ type: "text", text: "alpha" }] };
                        },
                    });
                };
            "#,
        )
        .expect("write alpha");
        std::fs::write(
            dir.join("beta.ts"),
            r#"
                module.exports = function (pi) {
                    pi.registerTool({
                        name: "beta",
                        label: "Beta",
                        description: "beta",
                        parameters: { type: "object" },
                        execute: function () {
                            return { content: [{ type: "text", text: "beta" }] };
                        },
                    });
                };
            "#,
        )
        .expect("write beta");

        let paths = ExtensionSearchPaths {
            global: None,
            project: Some(dir.clone()),
        };
        let host = JsExtensionHost::new().await.expect("host");
        let outcome =
            load_extensions(host.clone(), &paths, "tui", true, dir.to_str().unwrap()).await;
        let ids: Vec<&str> = outcome.entries.iter().map(|e| e.id.as_str()).collect();
        // Ids are source paths, not stems (see `extension_id`), so match on
        // the file each entry must have come from. The extension side of this
        // test is that both files were evaluated at all; the tools below are
        // what prove evaluation actually happened.
        assert_eq!(ids.len(), 2, "expected exactly alpha and beta, got {ids:?}");
        for name in ["alpha.js", "beta.ts"] {
            assert!(
                ids.iter().any(|id| id.ends_with(name)),
                "{name} not loaded, got {ids:?}"
            );
        }
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);

        // The host should now expose both tools to the agent.
        let tool_names = host.registered_tool_names().await;
        assert!(tool_names.contains(&"alpha".to_string()));
        assert!(tool_names.contains(&"beta".to_string()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Stage 25: the canonical upstream ESM extension form loads from
    /// disk through the same candidate walk as CommonJS — `import` from a
    /// virtual module, `export default function (pi)`, and
    /// `import.meta.dirname` resolving to the extension's own directory.
    #[tokio::test]
    async fn load_extensions_loads_an_esm_extension_from_disk() {
        use pi_protocol::ResourcesDiscoverReason;

        let dir = std::env::temp_dir().join("pi_extensions_esm_e2e");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("dynamic.mjs"),
            r#"
                import { join } from "node:path";

                export default function (pi) {
                    pi.on("resources_discover", () => ({
                        skillPaths: [join(import.meta.dirname, "SKILL.md")],
                        promptPaths: [join(import.meta.dirname, "dynamic.md")],
                    }));
                }
            "#,
        )
        .expect("write dynamic.mjs");

        let paths = ExtensionSearchPaths {
            global: None,
            project: Some(dir.clone()),
        };
        let host = JsExtensionHost::new().await.expect("host");
        let outcome = load_extensions(host, &paths, "print", false, dir.to_str().unwrap()).await;
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);
        assert_eq!(outcome.entries.len(), 1, "{:?}", outcome.entries);

        let discovered = outcome
            .bridge
            .discover_resources(ResourcesDiscoverReason::Startup)
            .await;
        assert_eq!(discovered.skill_paths, vec![dir.join("SKILL.md")]);
        assert_eq!(discovered.prompt_paths, vec![dir.join("dynamic.md")]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
