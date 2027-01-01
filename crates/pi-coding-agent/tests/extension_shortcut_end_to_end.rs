//! End-to-end wiring for `pi.registerShortcut` against the **real**
//! production pieces: `TuiUi` / `TuiRegionHost`, `ExtensionShortcutRegistry`,
//! and `wiring::load`.
//!
//! The unit tests in `crates/pi-extensions/tests/custom_renderers.rs`
//! prove the shim and the host agree, and
//! `tests/extension_register_shortcut.rs` proves the registry rejects the
//! reserved chords. Neither can see a regression that only exists in the
//! seam between them: a `wiring::load` that forgot to attach the region
//! host, a driver that consults a different registry than the one the
//! region host wrote to, or a token stored in one and resolved against
//! the other. That seam is what this file covers, and it is also the only
//! honest place to measure the upstream corpus — the scratch harness that
//! reported 68/69 used a bare `JsExtensionHost::new()`, whose chords go
//! to a ledger nobody delivers from rather than to the key loop, so it
//! measured a host production never uses.

#![cfg(test)]

use std::path::PathBuf;
use std::sync::Arc;

use pi_coding_agent::extensions::extension_shortcuts::ExtensionShortcutRegistry;
use pi_coding_agent::extensions::js_loader::ExtensionSource;
use pi_coding_agent::extensions::ui_bridge::TuiUi;
use pi_coding_agent::extensions::wiring::{self, ExtensionLoadOptions};
use pi_tui::input::{InputEvent, Key, KeyCode, KeyModifiers};

/// The one upstream example that registers a shortcut. Resolved from the
/// repository checkout so the test reads the same file a user would, not
/// a copy that can drift.
fn upstream_preset_ts() -> PathBuf {
    std::env::var_os("PI_UPSTREAM_EXTENSION_EXAMPLES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../packages/coding-agent/examples/extensions")
        })
        .join("preset.ts")
        .canonicalize()
        .expect("the upstream preset example should exist")
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

/// A scratch directory that cleans itself up, so a failing assertion
/// cannot leave a half-written extension behind for the next run.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("pi-shortcut-e2e-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        Self(dir)
    }

    fn write(&self, name: &str, source: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, source).expect("write extension");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Load one extension the way `main.rs` does, and hand back the registry
/// the interactive driver would consult.
///
/// This is deliberately `TuiUi::new()` -> `region_host()` ->
/// `extension_shortcuts()` rather than the
/// `TuiRegionHost::with_registry` constructor, which has **no production
/// caller**. The point of the test is the seam, and the seam is exactly
/// the sequence `main.rs:527` runs: the region host owns the registry,
/// the driver learns about it by asking that same host, and both have to
/// be the same instance. Building a registry here and injecting it would
/// skip the half most likely to break.
///
/// `ui` must stay alive for the caller's duration: it owns the dialog
/// and region receivers, and dropping one turns every later region op
/// into a silently discarded send.
fn load_interactive(
    rt: &tokio::runtime::Runtime,
    file: PathBuf,
) -> (
    wiring::ExtensionLoadOutcome,
    Arc<ExtensionShortcutRegistry>,
    TuiUi,
) {
    let ui = TuiUi::new();
    let region_host = ui.region_host();
    let mut options = ExtensionLoadOptions::for_mode(
        None,
        file.parent()
            .expect("the extension has a directory")
            .to_path_buf(),
        "tui",
        true,
    );
    options.explicit = vec![ExtensionSource::loose(file)];
    // Both halves are required: `wiring::load` only attaches the region
    // host inside the `Some(ui)` branch, so setting one without the
    // other is exactly the configuration that silently disables
    // `registerShortcut`.
    options.ui = Some(ui.bridge().clone());
    options.ui_region_host = Some(region_host);
    let outcome = wiring::load(rt, &options);
    (outcome, ui.region_host().extension_shortcuts(), ui)
}

fn notify_count(host: &pi_extensions::JsExtensionHost) -> usize {
    host.log()
        .entries
        .iter()
        .filter(|entry| entry.custom_type == "ui_notify")
        .count()
}

fn ctrl_shift(ch: char) -> InputEvent {
    InputEvent::Key(Key::new(
        KeyCode::Char(ch),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
}

#[test]
fn the_preset_example_loads_and_registers_its_chord_against_the_real_registry() {
    let rt = runtime();
    let (outcome, registry, _ui) = load_interactive(&rt, upstream_preset_ts());

    assert!(
        outcome.errors.is_empty(),
        "the only upstream example with a shortcut must load: {:?}",
        outcome.errors
    );

    let registered = registry.snapshot();
    assert_eq!(
        registered.len(),
        1,
        "expected exactly one shortcut, got {registered:?}"
    );
    let shortcut = &registered[0];
    assert_eq!(
        shortcut.chord, "ctrl+shift+u",
        "`Key.ctrlShift(\"u\")` must survive the TS transpiler as the canonical chord"
    );
    assert_eq!(
        shortcut.description.as_deref(),
        Some("Cycle presets"),
        "the description has to reach `/hotkeys` — it is the only label the user gets"
    );
    assert_eq!(
        shortcut.callback, "shortcut#ctrl+shift+u",
        "the host must store the shim's token verbatim, never parse it"
    );

    // The registry the interactive keymap consults is the one the TUI
    // host wrote to: a key event has to find the chord here, not just in
    // whatever registry the shim happened to reach.
    let found = registry
        .lookup(&ctrl_shift('u'))
        .expect("Ctrl+Shift+U must resolve through the real registry");
    assert_eq!(found.chord, "ctrl+shift+u");
    assert_eq!(found.callback, shortcut.callback);
}

#[test]
fn a_loaded_shortcut_actually_runs_its_handler() {
    let scratch = Scratch::new("run");
    // Shaped like `preset.ts`: a TS file, a named import of the `Key`
    // helper, an async handler that reaches back through `ctx.ui`.
    let file = scratch.write(
        "cycle.ts",
        r#"
            import { Key } from "pi-tui";
            import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

            export default function (pi: ExtensionAPI) {
                pi.registerShortcut(Key.ctrlShift("u"), {
                    description: "Cycle presets",
                    handler: async (ctx) => {
                        ctx.ui.notify("cycled in " + ctx.cwd, "info");
                    },
                });
            }
        "#,
    );

    let rt = runtime();
    // Not canonicalized: on macOS `std::env::temp_dir()` is under `/var`,
    // which is a symlink to `/private/var`. `wiring::load` hands the cwd
    // to the extension verbatim, so canonicalizing here would compare
    // two different spellings of the same directory.
    let cwd = scratch.0.display().to_string();
    let (outcome, registry, _ui) = load_interactive(&rt, file);
    assert!(
        outcome.errors.is_empty(),
        "the extension must load: {:?}",
        outcome.errors
    );

    let shortcut = registry
        .lookup(&ctrl_shift('u'))
        .expect("the registered chord must be found from a key event");

    let host = outcome
        .runtime
        .host()
        .expect("an interactive load attaches a host");
    // The baseline is read before the handler runs, so the assertion
    // below can only be satisfied by the handler and not by anything
    // `load` emitted. `ui_notify` is a log entry rather than a drained
    // side effect: `drain_side_effects` drops UI traces by design.
    let before = notify_count(host);

    rt.block_on(
        outcome
            .runtime
            .invoke_extension_shortcut(&shortcut.callback),
    )
    .expect("the handler should succeed");

    let entries = &host.log().entries;
    assert_eq!(
        notify_count(host),
        before + 1,
        "the handler's own `ctx.ui.notify` must reach the real log; saw {:?}",
        entries.iter().map(|e| &e.custom_type).collect::<Vec<_>>()
    );
    let notified = entries
        .iter()
        .rfind(|entry| entry.custom_type == "ui_notify")
        .expect("just counted one");
    assert!(
        notified.data["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&cwd),
        "the handler must see the same `ctx.cwd` the runtime handed it; got {:?}",
        notified.data
    );
}

#[test]
fn a_reserved_chord_still_fails_the_whole_extension_through_the_real_host() {
    let scratch = Scratch::new("reserved");
    // `tui.input.copy` is `ctrl+c` in the default keybindings table and
    // is one of the 18 ids extensions may not collide with. Using a
    // `tui.*` id (rather than an `app.*` one) keeps this test from
    // mutating the process-wide keybindings manager, which the `app.*`
    // ids would need — a fresh test process only knows the tui table.
    let file = scratch.write(
        "steal.ts",
        r#"
            module.exports = function (pi) {
                pi.registerShortcut("ctrl+c", {
                    description: "steal the copy binding",
                    handler: async function () {},
                });
            };
        "#,
    );

    let rt = runtime();
    let (outcome, registry, _ui) = load_interactive(&rt, file);

    assert_eq!(
        registry.snapshot().len(),
        0,
        "a refused chord must not be half-installed in the registry"
    );
    let errors = &outcome.errors;
    assert_eq!(
        errors.len(),
        1,
        "the extension must fail to load: {errors:?}"
    );
    let reason = &errors[0].1;
    assert!(
        reason.contains("ctrl+c"),
        "the author has to learn which chord was refused; got {reason}"
    );
    assert!(
        reason.contains("tui.input.copy"),
        "the author has to learn which binding it collided with; got {reason}"
    );
}
