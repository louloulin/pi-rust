//! Load **every** upstream example extension and record what it registers.
//!
//! The staged plan's P5 exit criterion is "79/79 示例绿" — every entry in
//! `packages/coding-agent/examples/extensions/` must load through the real
//! host (SWC `strip` + ESM loader + virtual modules), not just the nine the
//! behavioural suite in `upstream_example_extensions.rs` exercises. A new
//! upstream example therefore fails here until it loads, the same way the
//! `node:*` import gate in `tests/node_builtins.rs` fails on a new specifier.
//!
//! The count is asserted exactly (currently 79: 70 top-level `.ts` files and
//! 9 directory examples, `README.md` excluded) so an example *removed*
//! upstream is noticed too. When upstream adds or removes one, update
//! `EXPECTED_ENTRIES` — the failure message lists both sides of the diff.
//!
//! Per-entry registration surface (tools, commands, providers, flags) is
//! printed, not asserted: the behavioural assertions stay in
//! `upstream_example_extensions.rs`. This file is the breadth gate; that one
//! is the depth gate.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use pi_extensions::{ts_transpiler, ExtensionEntry, JsExtensionHost, SourceKind};

/// Examples that cannot load **in a checkout where their own dependencies
/// are not installed**, with the reason and the remedy.
///
/// `gondolin` is a workspace example whose entry imports
/// `RealFSProvider` from `@earendil-works/gondolin`, a third-party sandbox
/// VM that is not bundled with the extension host (documented as a known
/// unbridged third party in `docs/SDK_MODULES.md`). The dependency is not
/// installed in this checkout, and Node would fail to link the same named
/// import there — this host just fails with the documented message instead
/// of silently stubbing, which is the deliberate policy for a *required*
/// import (only *optional* dependencies get the throw-on-use stub). Once
/// `npm install` runs for the workspace, the example loads and this entry
/// goes away.
///
/// The v1.3.0 examples that used to fail to load for missing SDK exports
/// (`built-in-tool-renderer`, `minimal-mode`, `subagent`,
/// `custom-provider-anthropic`, `overlay-test`) and for missing
/// `pi.registerVirtualModel` (`jev-router`) are no longer listed: the exports
/// and the registration API exist now, so they are expected to load. Anything
/// that still fails belongs in the failure list of the test, not here.
///
/// The list is cross-checked against the document below, so an entry cannot
/// rot into an excuse.
const KNOWN_UNLOADABLE: &[(&str, &str)] = &[("gondolin", "third-party sandbox VM")];

/// `crates/pi-extensions` → repository root → the upstream examples.
fn upstream_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join("packages/coding-agent/examples/extensions")
}

/// One loadable example: its display name and the file to load.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ExampleEntry {
    name: String,
    entry: PathBuf,
}

/// Enumerate every loadable example: a top-level `.ts` file is itself, a
/// directory example loads its `index.ts` (every current directory example
/// follows that convention — `with-deps`, `plan-mode`, `subagent`, …).
fn example_entries(root: &Path) -> Vec<ExampleEntry> {
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for found in std::fs::read_dir(root).expect("read the examples directory") {
        let found = found.expect("readdir entry");
        let path = found.path();
        let file_type = found.file_type().expect("file type");
        let name = path
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        if file_type.is_dir() {
            let index = path.join("index.ts");
            assert!(
                index.is_file(),
                "directory example {name} has no index.ts entry"
            );
            entries.push((name, index));
        } else if path.extension().and_then(|e| e.to_str()) == Some("ts") {
            entries.push((name.trim_end_matches(".ts").to_string(), path));
        }
        // Anything else (README.md, package-lock.json …) is not an example.
    }
    entries.sort();
    entries
        .into_iter()
        .map(|(name, entry)| ExampleEntry { name, entry })
        .collect()
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// What one example registered, as displayable lines.
#[derive(Debug, Default)]
struct RegisteredSurface {
    tools: Vec<String>,
    commands: Vec<String>,
    providers: Vec<String>,
}

/// Load every example in its own host and report the registration surface.
///
/// Loading is the assertion; the surface is evidence printed on failure so a
/// regression says *which* example stopped registering *what*.
#[test]
fn every_upstream_example_extension_loads() {
    const EXPECTED_ENTRIES: usize = 79;

    let root = upstream_dir();
    if !root.is_dir() {
        eprintln!("skipping: upstream example extensions are not in this checkout");
        return;
    }

    let found = example_entries(&root);
    assert_eq!(
        found.len(),
        EXPECTED_ENTRIES,
        "the upstream example set changed; update EXPECTED_ENTRIES after checking \
         the new examples load.\nfound {} entries:\n{found:?}",
        found.len()
    );

    let rt = rt();
    let mut failures: Vec<String> = Vec::new();
    let mut excluded: Vec<String> = Vec::new();
    let mut surfaces: BTreeMap<String, RegisteredSurface> = BTreeMap::new();

    for example in &found {
        let result: Result<RegisteredSurface, String> = rt.block_on(async {
            let host = JsExtensionHost::new()
                .await
                .map_err(|err| format!("host boot: {err}"))?;
            let source =
                std::fs::read_to_string(&example.entry).map_err(|err| format!("read: {err}"))?;
            let js = ts_transpiler::transpile(
                &source,
                &example.entry.to_string_lossy(),
                SourceKind::TypeScript,
            )
            .map_err(|err| format!("transpile: {err}"))?;
            host.load(
                ExtensionEntry {
                    source: example.entry.clone(),
                    id: example.name.clone(),
                    label: None,
                    package_root: example.entry.parent().map(Path::to_path_buf),
                },
                &js,
            )
            .await
            .map_err(|err| format!("load: {err}"))?;

            let providers = host
                .registered_providers()
                .configs()
                .iter()
                .map(|config| config.name.clone())
                .collect::<Vec<_>>();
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
                providers,
            })
        });

        match result {
            Ok(surface) => {
                surfaces.insert(example.name.clone(), surface);
            }
            Err(err) => {
                if KNOWN_UNLOADABLE
                    .iter()
                    .any(|(name, _reason)| *name == example.name)
                {
                    eprintln!("EXCLUDED {}: {err}", example.name);
                    excluded.push(example.name.clone());
                    continue;
                }
                failures.push(format!("{}: {err}", example.name));
            }
        }
    }

    // Every exclusion must be justified by the same document the host cites.
    let sdk_docs = include_str!("../docs/SDK_MODULES.md");
    for (name, reason) in KNOWN_UNLOADABLE {
        assert!(
            sdk_docs.contains(name),
            "{name} is excluded from the load gate but is not documented in \
             SDK_MODULES.md: the exclusion must stay traceable to the doc"
        );
        assert!(
            sdk_docs.contains(reason),
            "SDK_MODULES.md does not mention the reason for excluding {name}"
        );
    }

    assert_eq!(
        excluded.len(),
        KNOWN_UNLOADABLE.len(),
        "an excluded example started loading (remove it from KNOWN_UNLOADABLE) \
         or stopped: excluded={excluded:?}"
    );
    assert!(
        failures.is_empty(),
        "{} of {} upstream examples failed to load ({} documented exclusions):\n{}",
        failures.len(),
        found.len(),
        excluded.len(),
        failures.join("\n")
    );

    // The evidence line: one row per example, so a failed semantic assert in
    // a follow-up test can be diagnosed from this test's captured output.
    for (name, surface) in &surfaces {
        eprintln!(
            "LOADED {name}: tools={:?} commands={:?} providers={:?}",
            surface.tools, surface.commands, surface.providers
        );
    }
}

/// `todo.ts` — registers the task-list tools the examples' README
/// advertises; a breadth-suite spot check that the surface match above is
/// not vacuous.
#[test]
fn upstream_todo_registers_its_task_tools() {
    let root = upstream_dir();
    if !root.is_dir() {
        eprintln!("skipping: upstream example extensions are not in this checkout");
        return;
    }
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        let path = root.join("todo.ts");
        let source = std::fs::read_to_string(&path).expect("read todo.ts");
        let js = ts_transpiler::transpile(&source, "todo.ts", SourceKind::TypeScript)
            .expect("todo.ts transpiles");
        host.load(
            ExtensionEntry {
                source: path,
                id: "todo".into(),
                label: None,
                package_root: None,
            },
            &js,
        )
        .await
        .expect("todo.ts loads");

        let names: Vec<String> = host
            .registered_tools()
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert!(names.iter().any(|name| name.contains("todo")), "{names:?}");
    });
}

/// `commands.ts` — registers slash commands; breadth-suite spot check on the
/// command half of the surface.
#[test]
fn upstream_commands_registers_slash_commands() {
    let root = upstream_dir();
    if !root.is_dir() {
        eprintln!("skipping: upstream example extensions are not in this checkout");
        return;
    }
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        let path = root.join("commands.ts");
        let source = std::fs::read_to_string(&path).expect("read commands.ts");
        let js = ts_transpiler::transpile(&source, "commands.ts", SourceKind::TypeScript)
            .expect("commands.ts transpiles");
        host.load(
            ExtensionEntry {
                source: path,
                id: "commands".into(),
                label: None,
                package_root: None,
            },
            &js,
        )
        .await
        .expect("commands.ts loads");

        let names: Vec<String> = host
            .registered_commands()
            .await
            .into_iter()
            .map(|command| command.name)
            .collect();
        assert!(
            !names.is_empty(),
            "commands.ts must register at least one command"
        );
    });
}
