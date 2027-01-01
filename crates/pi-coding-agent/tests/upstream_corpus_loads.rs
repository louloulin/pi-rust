//! Every upstream example extension must load through the real
//! production path.
//!
//! This is the measurement that found the relative-import gap: walking
//! `packages/coding-agent/examples/extensions` through `TuiUi::new()` +
//! `wiring::load` is the only setup that catches what a bare
//! `JsExtensionHost::new()` cannot — a missing region host, a helper
//! file the host cannot resolve. An earlier number measured with the
//! bare host read 68/69, and the three "failures" it reported were
//! artefacts of that host, not of production.
//!
//! `registerShortcut` is no longer one of those artefacts: a headless
//! host now accepts the chord and records it (see
//! `JsExtensionHost::undeliverable_shortcuts`). The TUI host is still
//! the right thing to measure through, because it is the one that
//! *delivers* chords and the one production actually uses.
//!
//! The assertion is deliberately a **named allowlist**, not a count.
//! A count silently absorbs a new failure by going up by one; a named
//! gap fails with the new name in it, which is the thing a reviewer
//! needs to see.

#![cfg(test)]

use std::path::{Path, PathBuf};

use pi_coding_agent::extensions::js_loader::ExtensionSource;
use pi_coding_agent::extensions::ui_bridge::TuiUi;
use pi_coding_agent::extensions::wiring::{self, ExtensionLoadOptions};

/// Extensions known not to load, with the reason. Adding an entry is a
/// claim about upstream compatibility, so the reason must say what is
/// missing rather than that it "does not work".
const KNOWN_GAPS: &[(&str, &str)] = &[
    (
        "gondolin/index.ts",
        "imports `RealFSProvider` from `@earendil-works/gondolin`, a third-party VM \
         sandbox that is not bundled with the extension host",
    ),
    (
        "custom-provider-anthropic/index.ts",
        "imports `ToolCallArgumentsStream` from `@earendil-works/pi-ai`, which this \
         extension host's SDK module table does not export yet",
    ),
];

fn upstream_dir() -> PathBuf {
    std::env::var_os("PI_UPSTREAM_EXTENSION_EXAMPLES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../packages/coding-agent/examples/extensions")
        })
}

/// Every entry point upstream ships: a top-level `*.ts` file, or a
/// directory's `index.ts`.
fn entry_points(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read upstream examples")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("ts"))
        .collect();
    let mut indexed: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read upstream examples")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter_map(|path| {
            let index = path.join("index.ts");
            index.exists().then_some(index)
        })
        .collect();
    files.append(&mut indexed);
    files.sort();
    files
}

#[test]
fn every_upstream_example_loads_through_the_production_path() {
    let dir = upstream_dir();
    let files = entry_points(&dir);
    assert!(
        !files.is_empty(),
        "no upstream examples found under {}",
        dir.display()
    );

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    let mut failures: Vec<(String, String)> = Vec::new();
    for file in &files {
        // A fresh `TuiUi` per extension: the region host holds the
        // shortcuts and widgets the previous one registered, and one
        // extension's registration must not be able to satisfy
        // another's.
        let ui = TuiUi::new();
        let mut options = ExtensionLoadOptions::for_mode(
            None,
            file.parent()
                .expect("every entry point has a parent")
                .to_path_buf(),
            "tui",
            true,
        );
        options.explicit = vec![ExtensionSource::loose(file.clone())];
        options.ui = Some(ui.bridge().clone());
        options.ui_region_host = Some(ui.region_host());

        let outcome = wiring::load(&runtime, &options);
        if !outcome.errors.is_empty() {
            let name = file
                .strip_prefix(&dir)
                .expect("entry point is under the examples dir")
                .display()
                .to_string();
            failures.push((
                name,
                outcome
                    .errors
                    .iter()
                    .map(|(source, error)| format!("{source:?}: {error}"))
                    .collect::<Vec<_>>()
                    .join("; "),
            ));
        }
    }

    let unexpected: Vec<&(String, String)> = failures
        .iter()
        .filter(|(name, _)| !KNOWN_GAPS.iter().any(|(gap, _)| gap == name))
        .collect();
    assert!(
        unexpected.is_empty(),
        "{} upstream example(s) failed to load through the production path:\n{}\n\n\
         If one of these is a real upstream capability gap, add it to KNOWN_GAPS with the \
         reason — do not loosen the assertion to a count.",
        unexpected.len(),
        unexpected
            .iter()
            .map(|(name, error)| format!("  {name}: {error}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
}

/// The allowlist itself must not rot: an entry that no longer fails is
/// a claim about a gap that has been closed, and leaving it there hides
/// a fixed defect behind a passing exception.
#[test]
fn every_known_gap_still_fails_and_is_still_listed() {
    let dir = upstream_dir();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    let mut now_loading = Vec::new();
    for (name, _) in KNOWN_GAPS {
        let file = dir.join(name);
        assert!(
            file.exists(),
            "known gap `{name}` names a file that no longer exists"
        );
        let ui = TuiUi::new();
        let mut options = ExtensionLoadOptions::for_mode(
            None,
            file.parent()
                .expect("entry point has a parent")
                .to_path_buf(),
            "tui",
            true,
        );
        options.explicit = vec![ExtensionSource::loose(file.clone())];
        options.ui = Some(ui.bridge().clone());
        options.ui_region_host = Some(ui.region_host());
        if wiring::load(&runtime, &options).errors.is_empty() {
            now_loading.push(*name);
        }
    }

    assert!(
        now_loading.is_empty(),
        "these KNOWN_GAPS now load and should be deleted from the allowlist: {now_loading:?}",
    );
}
