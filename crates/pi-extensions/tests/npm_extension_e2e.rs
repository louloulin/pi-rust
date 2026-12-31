//! End-to-end load of **real installed npm extensions**.
//!
//! The staged plan's P5 exit criteria name the real ecosystem, not just the
//! upstream examples: "新增真实 npm 包扩展（`~/.pi/agent/npm/node_modules`
//! 下，如 `pi-lens`）端到端用例". These packages are what users actually
//! run — esbuild bundles megabytes large, `createRequire` interop, scoped
//! names, dependencies — and they stress the loader in ways hand-written
//! fixtures never do.
//!
//! Discovery mirrors what the real loader does: every direct child of the
//! npm tree (bare and `@scope/` names) whose `package.json` carries a
//! `pi.extensions` array is an extension package; each entry is expanded
//! with the **production** resolver
//! ([`pi_extensions::extension_resolution::package_extension_files`]) and
//! loads with the package root as its confinement boundary. Sharing the
//! resolver with the loader is the point: a directory-valued entry
//! (`@plannotator/pi-extension` declares `"./"`) means the same thing to
//! both, so this gate cannot pass while the loader silently drops the
//! package. The test is skipped when the npm tree is absent (the crate must
//! test standalone); when it is present, **every discovered extension must
//! load, except the documented boundaries below** — those carry a stated
//! reason and the reference implementation does not bridge them either, so
//! they are reported as accepted rather than counted as host regressions.

use std::path::{Path, PathBuf};

use pi_extensions::{
    package_extension_files, ts_transpiler, ExtensionEntry, JsExtensionHost, SourceKind,
};

/// Exports an installed extension reaches for that this host deliberately
/// does not bridge, each with the reason, so a load failure is reported as an
/// accepted boundary rather than a host regression.
///
/// One family remains, and it is a scope decision rather than an accident.
///
/// * **`node:crypto` asymmetric / cipher names** (`createSign`,
///   `createDecipheriv`, …) — the reference implementation *does* have these;
///   the host has not built that slice. The crate ships the symmetric and
///   derivation half (hashes, MACs, KDFs, entropy), and the asymmetric +
///   cipher half (key objects, PEM parsing, RSA/ECDSA signing, ciphers) is
///   pinned as a gap in `tests/crypto_surface.rs`, where a reviewer sees every
///   name added or removed on purpose. `pi-web-access` is the real consumer
///   that reaches it (its `gemini-adc` path signs a JWT with
///   `createSign("RSA-SHA256")`).
///
/// The SDK agent loop was the other family and stopped when the session stack
/// landed: `AgentSession` / `createAgentSession` in `runtime/prelude.mjs` run
/// the real loop over `pi_agent_core::Agent` and the real tools over the
/// `host_builtin_tool` bridge, so `pi-goal-x` and
/// `@quintinshaw/pi-dynamic-workflows` load whole rather than as accepted
/// boundaries.
const DOCUMENTED_BOUNDARIES: &[(&str, &str)] = &[
    (
        "createSign",
        "RSA/ECDSA signing needs an asymmetric backend (key objects, PEM parsing); pinned in tests/crypto_surface.rs",
    ),
    (
        "createDecipheriv",
        "the cipher family needs a cipher backend (key/IV handling, AES); pinned in tests/crypto_surface.rs",
    ),
];

/// The npm extension tree, if this machine has one.
fn npm_extensions_root() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let root = Path::new(&home).join(".pi/agent/npm/node_modules");
    root.is_dir().then_some(root)
}

/// One discovered entry: `<package>#<relative entry>`.
#[derive(Debug)]
struct NpmEntry {
    package: String,
    entry: PathBuf,
    package_root: PathBuf,
}

/// Read `pi.extensions` out of a package.json: the array of relative
/// entry specifiers the package declares.
fn declared_entries(package_json: &str) -> Vec<String> {
    let value: serde_json::Value =
        serde_json::from_str(package_json).unwrap_or(serde_json::Value::Null);
    value
        .get("pi")
        .and_then(|pi| pi.get("extensions"))
        .and_then(|entries| entries.as_array())
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Discover every installed extension package: bare names and one `@scope/`
/// level below the npm tree.
///
/// A package is an extension package iff its `package.json` declares a
/// `pi.extensions` array — the npm tree is mostly plain dependencies
/// (`express`, `ajv`, …), and the conventional `extensions/` fallback must
/// not silently promote one of those into the corpus. Once a package is
/// identified, its entries are expanded with the *production* resolver
/// ([`package_extension_files`]), not read as written: a declared entry may
/// name a directory (`@plannotator/pi-extension` declares `"./"`,
/// `@izhimu/pi-codegraph` declares `"./extensions"`), and upstream resolves
/// those through `package.json` `main`/`module` and `index.*` the way Node
/// does. Reading the entry as-is and rejecting the directory as "not a file"
/// under-reported compatibility: three installed packages were reported as
/// packaging bugs when the real loader — which shares this resolver — loads
/// them fine.
fn discover(root: &Path) -> Vec<NpmEntry> {
    let mut found = Vec::new();
    let mut queue: Vec<(PathBuf, String)> = Vec::new();
    for child in std::fs::read_dir(root)
        .expect("read the npm tree")
        .flatten()
    {
        let path = child.path();
        let name = path
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        if name.starts_with('@') {
            if let Ok(scoped) = std::fs::read_dir(&path) {
                for sub in scoped.flatten() {
                    let sub_path = sub.path();
                    let sub_name = sub_path
                        .file_name()
                        .expect("name")
                        .to_string_lossy()
                        .into_owned();
                    queue.push((sub_path, format!("{name}/{sub_name}")));
                }
            }
        } else {
            queue.push((path, name));
        }
    }

    queue.sort();
    for (package_dir, package) in queue {
        let package_json = package_dir.join("package.json");
        let Ok(text) = std::fs::read_to_string(&package_json) else {
            continue;
        };
        if declared_entries(&text).is_empty() {
            continue;
        }
        for entry in package_extension_files(&package_dir) {
            found.push(NpmEntry {
                package: package.clone(),
                entry,
                package_root: package_dir.clone(),
            });
        }
    }
    found
}

/// SourceKind from the entry extension, matching what the real loader picks.
fn source_kind(path: &Path) -> SourceKind {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
    {
        "mts" | "mjs" => SourceKind::JavaScript,
        "jsx" => SourceKind::JavaScriptJsx,
        "tsx" => SourceKind::TypeScriptJsx,
        "ts" => SourceKind::TypeScript,
        _ => SourceKind::JavaScript,
    }
}

/// What an extension registered, printed per package as evidence.
#[derive(Debug, Default)]
struct RegisteredSurface {
    tools: Vec<String>,
    commands: Vec<String>,
}

#[test]
fn real_installed_npm_extensions_load_end_to_end() {
    let Some(root) = npm_extensions_root() else {
        eprintln!("skipping: no ~/.pi/agent/npm/node_modules on this machine");
        return;
    };

    let entries = discover(&root);
    assert!(
        !entries.is_empty(),
        "the npm tree exists but no pi extension packages were discovered in it"
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    let mut failures: Vec<String> = Vec::new();
    let mut accepted: Vec<String> = Vec::new();
    let mut loaded: Vec<(String, RegisteredSurface)> = Vec::new();

    for npm in &entries {
        let result: Result<RegisteredSurface, String> = rt.block_on(async {
            let host = JsExtensionHost::new()
                .await
                .map_err(|err| format!("host boot: {err}"))?;
            let source =
                std::fs::read_to_string(&npm.entry).map_err(|err| format!("read: {err}"))?;
            let kind = source_kind(&npm.entry);
            let js = ts_transpiler::transpile(&source, &npm.entry.to_string_lossy(), kind)
                .map_err(|err| format!("transpile: {err}"))?;
            host.load(
                ExtensionEntry {
                    source: npm.entry.clone(),
                    id: npm.package.clone(),
                    label: None,
                    package_root: Some(npm.package_root.clone()),
                },
                &js,
            )
            .await
            .map_err(|err| format!("load: {err}"))?;
            Ok(RegisteredSurface {
                tools: host
                    .registered_tools()
                    .into_iter()
                    .map(|tool| tool.name)
                    .collect(),
                commands: host
                    .registered_commands()
                    .await
                    .into_iter()
                    .map(|command| command.name)
                    .collect(),
            })
        });
        match result {
            Ok(surface) => loaded.push((npm.package.clone(), surface)),
            Err(err) => {
                // A load that fails solely because the extension reaches for
                // an export this host deliberately does not bridge — an SDK
                // agent-loop / session-store API, or a `node:crypto`
                // asymmetric / cipher name — is a documented boundary, not a
                // host regression. Anything else — a missing builtin the host
                // *does* claim to ship, a loader bug — is a real failure.
                match DOCUMENTED_BOUNDARIES
                    .iter()
                    .find(|(name, _)| err.contains(&format!("\"{name}\"")))
                {
                    Some((name, why)) => accepted.push(format!(
                        "{}: reaches unbridged export {name:?} — {why}",
                        npm.package
                    )),
                    None => failures.push(format!("{}: {err}", npm.package)),
                }
            }
        }
    }

    for (package, surface) in &loaded {
        eprintln!(
            "NPM-LOADED {package}: tools={:?} commands={:?}",
            surface.tools, surface.commands
        );
    }
    for note in &accepted {
        eprintln!("NPM-ACCEPTED {note}");
    }

    assert!(
        failures.is_empty(),
        "{} of {} installed npm extensions failed to load:\n{}\n\
         ({} accepted boundary/boundaries are documented above and do not \
         count as failures)",
        failures.len(),
        entries.len(),
        failures.join("\n"),
        accepted.len()
    );
}

/// The user's **own** extension directory loads whole.
///
/// The npm sweep above covers packages; this covers `~/.pi/agent/extensions`,
/// which is where a user's hand-written extensions live and what the real
/// launch loads first. It was the half of the corpus never verified: the
/// loader reaches it, the TUI runs it, and nothing asserted it.
///
/// Discovery mirrors the loader's: top-level `.ts` / `.js` files are entries,
/// and a subdirectory that declares `pi.extensions` in its `package.json` is
/// expanded with the **production** resolver
/// ([`package_extension_files`]), so a directory-valued entry means the same
/// thing to the test and to the loader. `node_modules` is never walked.
#[test]
fn the_users_own_extensions_load() {
    let Some(home) = std::env::var("HOME").ok() else {
        eprintln!("skipping: no HOME");
        return;
    };
    let root = Path::new(&home).join(".pi/agent/extensions");
    if !root.is_dir() {
        eprintln!("skipping: no ~/.pi/agent/extensions on this machine");
        return;
    }

    let mut entries: Vec<NpmEntry> = Vec::new();
    for child in std::fs::read_dir(&root)
        .expect("read the extensions dir")
        .flatten()
    {
        let path = child.path();
        let name = path
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        if path.is_file() {
            if matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("ts" | "js" | "mjs")
            ) {
                entries.push(NpmEntry {
                    package: name.clone(),
                    entry: path,
                    package_root: root.clone(),
                });
            }
            continue;
        }
        // A directory is a package only when it says so.
        let manifest = path.join("package.json");
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            continue;
        };
        if declared_entries(&text).is_empty() {
            continue;
        }
        for entry in package_extension_files(&path) {
            entries.push(NpmEntry {
                package: name.clone(),
                entry,
                package_root: path.clone(),
            });
        }
    }
    entries.sort_by(|left, right| left.package.cmp(&right.package));
    if entries.is_empty() {
        eprintln!("no user extensions installed; nothing to load");
        return;
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");
    let mut failures: Vec<String> = Vec::new();
    for npm in &entries {
        let result: Result<RegisteredSurface, String> = rt.block_on(async {
            let host = JsExtensionHost::new()
                .await
                .map_err(|err| format!("host boot: {err}"))?;
            let source =
                std::fs::read_to_string(&npm.entry).map_err(|err| format!("read: {err}"))?;
            let js = ts_transpiler::transpile(
                &source,
                &npm.entry.to_string_lossy(),
                source_kind(&npm.entry),
            )
            .map_err(|err| format!("transpile: {err}"))?;
            host.load(
                ExtensionEntry {
                    source: npm.entry.clone(),
                    id: npm.package.clone(),
                    label: None,
                    package_root: Some(npm.package_root.clone()),
                },
                &js,
            )
            .await
            .map_err(|err| format!("load: {err}"))?;
            Ok(RegisteredSurface {
                tools: host
                    .registered_tools()
                    .into_iter()
                    .map(|tool| tool.name)
                    .collect(),
                commands: host
                    .registered_commands()
                    .await
                    .into_iter()
                    .map(|command| command.name)
                    .collect(),
            })
        });
        match result {
            Ok(surface) => eprintln!(
                "USER-LOADED {}: tools={:?} commands={:?}",
                npm.package, surface.tools, surface.commands
            ),
            Err(err) => failures.push(format!("{}: {err}", npm.package)),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} user extensions failed to load:\n{}",
        failures.len(),
        entries.len(),
        failures.join("\n")
    );
}

/// `pi-lens` is the plan's named exemplar: beyond loading, it must actually
/// register its surface (it ships lint/format/ast tooling commands), so the
/// e2e cannot pass on an empty-but-successful load.
#[test]
fn pi_lens_registers_its_surface() {
    let Some(root) = npm_extensions_root() else {
        eprintln!("skipping: no ~/.pi/agent/npm/node_modules on this machine");
        return;
    };
    let package = root.join("pi-lens");
    if !package.is_dir() {
        eprintln!("skipping: pi-lens is not installed on this machine");
        return;
    }

    let entry = package_extension_files(&package)
        .into_iter()
        .next()
        .expect("pi-lens contributes at least one extension file");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");
    rt.block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        let source = std::fs::read_to_string(&entry).expect("read pi-lens entry");
        let js =
            ts_transpiler::transpile(&source, &entry.to_string_lossy(), SourceKind::JavaScript)
                .expect("pi-lens entry transpiles");
        host.load(
            ExtensionEntry {
                source: entry,
                id: "pi-lens".into(),
                label: None,
                package_root: Some(package),
            },
            &js,
        )
        .await
        .expect("pi-lens loads");

        let tools = host.registered_tools().len();
        let commands = host.registered_commands().await.len();
        assert!(
            tools + commands > 0,
            "pi-lens must register tools or commands: tools={tools} commands={commands}"
        );
        eprintln!("pi-lens surface: tools={tools} commands={commands}");
    });
}
