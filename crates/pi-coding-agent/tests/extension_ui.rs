//! End-to-end tests for the interactive extension UI bridge (LUM-1077).
//!
//! These drive the real JS host: an extension file calls
//! `ctx.ui.confirm(...)` from a command, from a tool, and from
//! `session_start`, and the test asserts what the host answers in
//! interactive mode (TUI dialog) versus print mode (documented deny).

use std::sync::Arc;
use std::time::Duration;

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_coding_agent::extensions::js_loader::ExtensionSource;
use pi_coding_agent::extensions::ui_bridge::{RegionPump, TuiUi};
use pi_coding_agent::extensions::wiring::{self, ExtensionLoadOptions};
use pi_protocol::{Api, Content, Model, ProviderId, ToolCall};
use pi_tui::app::{App, AppConfig, StepOutcome};
use pi_tui::dialog::DialogKind;
use pi_tui::input::{Key, KeyCode, KeyModifiers};
use tokio_util::sync::CancellationToken;

/// Extension used by every test: a command and a tool that both ask the
/// user to confirm, plus a `session_start` handler that asks *during*
/// load (when the TUI is not pumping dialogs yet).
const EXTENSION: &str = r#"
    module.exports = function (pi) {
        async function ask(ctx) {
            return await ctx.ui.confirm("Delete files?", "This cannot be undone.");
        }
        pi.on("session_start", async function (event, ctx) {
            const ok = await ask(ctx);
            pi.appendEntry("boot-result", { ok: ok });
        });
        pi.registerCommand("ask", {
            description: "Asks for confirmation",
            handler: async function (args, ctx) {
                const ok = await ask(ctx);
                pi.appendEntry("ask-result", { ok: ok });
                return ok ? "accepted" : "denied";
            },
        });
        pi.registerTool({
            name: "ask_tool",
            label: "Ask",
            description: "Confirms before acting",
            parameters: { type: "object" },
            execute: async function (toolCallId, params, signal, onUpdate, ctx) {
                const ok = await ask(ctx);
                pi.appendEntry("tool-result", { ok: ok });
                return { content: [{ type: "text", text: ok ? "accepted" : "denied" }] };
            },
        });
    };
"#;

fn faux_model() -> Model {
    Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: Api::Faux,
        label: Some("Faux".into()),
        context_window: 8192,
        max_output_tokens: 1024,
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime")
}

/// Write [`EXTENSION`] into a unique temp dir and return its path.
fn write_extension(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    write_extension_source(tag, EXTENSION)
}

/// Write `source` into a unique temp dir and return `(dir, file)`.
fn write_extension_source(tag: &str, source: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("pi-ext-ui-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    let file = dir.join("ui.js");
    std::fs::write(&file, source).expect("write extension");
    (dir, file)
}

fn app() -> App {
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    let config = AppConfig {
        session_id: "extension-ui".into(),
        ..AppConfig::default()
    };
    App::new(&agent, config)
}

/// Pump the App until the extension's dialog shows up, then press Enter.
///
/// `Join` is whatever the spawned extension call returns; the helper
/// returns it so each test can assert on the outcome it cares about.
async fn answer_prompt_with_enter<T>(
    app: &mut App,
    join: impl std::future::Future<Output = T>,
) -> T {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !app.dialog_open() {
            app.poll_ui_dialogs();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            app.dialog().map(|d| d.kind()),
            Some(DialogKind::Confirm),
            "extension asked for a confirmation"
        );
        assert_eq!(
            app.step_key(Key::new(KeyCode::Enter, KeyModifiers::NONE)),
            StepOutcome::Redraw
        );
        join.await
    })
    .await
    .expect("the extension dialog never reached the TUI")
}

#[test]
fn interactive_command_confirm_is_accepted_by_the_tui() {
    let (dir, file) = write_extension("command");
    let rt = runtime();

    let mut ui = TuiUi::new();
    let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "tui", true);
    options.explicit = vec![ExtensionSource::loose(file)];
    options.ui = Some(ui.bridge().clone());
    let loaded = wiring::load(&rt, &options);
    assert!(loaded.errors.is_empty(), "errors: {:?}", loaded.errors);
    assert!(loaded.runtime.has_command("ask"));
    ui.arm();

    let mut app = app();
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));

    let runtime = loaded.runtime.clone();
    let handle = rt.spawn(async move { runtime.execute_command("ask", "").await });

    let outcome = rt
        .block_on(answer_prompt_with_enter(&mut app, handle))
        .expect("join")
        .expect("execute command");
    assert!(outcome.handled, "{outcome:?}");
    assert_eq!(outcome.result, serde_json::json!("accepted"));

    // The extension observed the accepted answer too.
    let entries = loaded.runtime.drain_side_effects().entries;
    let ask = entries
        .iter()
        .find(|e| e.custom_type == "ask-result")
        .expect("ask-result entry");
    assert_eq!(ask.data["ok"], true);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn interactive_tool_confirm_is_accepted_by_the_tui() {
    let (dir, file) = write_extension("tool");
    let rt = runtime();

    let mut ui = TuiUi::new();
    let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "tui", true);
    options.explicit = vec![ExtensionSource::loose(file)];
    options.ui = Some(ui.bridge().clone());
    let loaded = wiring::load(&rt, &options);
    assert!(loaded.errors.is_empty(), "errors: {:?}", loaded.errors);
    ui.arm();

    let mut app = app();
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));

    let executor = loaded.executor.clone();
    let call = ToolCall {
        id: "call-1".into(),
        name: "ask_tool".into(),
        arguments: serde_json::json!({}),
    };
    let handle = rt.spawn(async move { executor.execute(&call, CancellationToken::new()).await });

    let result = rt
        .block_on(answer_prompt_with_enter(&mut app, handle))
        .expect("join")
        .expect("execute tool");
    assert!(!result.is_error, "{result:?}");
    match result.content.as_ref() {
        Content::Text(text) => assert_eq!(text.text, "accepted"),
        other => panic!("unexpected tool content: {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn print_mode_confirm_denies_instead_of_hanging() {
    let (dir, file) = write_extension("print");
    let rt = runtime();

    // No bridge: print mode has no way to render a dialog, so
    // `ctx.hasUI` is false and the request must resolve immediately.
    let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
    options.explicit = vec![ExtensionSource::loose(file)];
    let loaded = wiring::load(&rt, &options);
    assert!(loaded.errors.is_empty(), "errors: {:?}", loaded.errors);

    let outcome = rt
        .block_on(loaded.runtime.execute_command("ask", ""))
        .expect("execute command");
    assert!(outcome.handled, "{outcome:?}");
    assert_eq!(outcome.result, serde_json::json!("denied"));

    let entries = loaded.runtime.drain_side_effects().entries;
    let ask = entries
        .iter()
        .find(|e| e.custom_type == "ask-result")
        .expect("ask-result entry");
    assert_eq!(ask.data["ok"], false);
    // `drain_side_effects` deliberately hides the host's internal
    // `ui_notify` entries (they are not session content); the warning
    // the user sees on stderr is asserted in the pi-extensions suite.

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn session_start_ui_request_is_denied_before_the_tui_pumps_dialogs() {
    let (dir, file) = write_extension("boot");
    let rt = runtime();

    // Extension loading dispatches `session_start` before the render
    // loop exists; a modal queued there could never be answered, so the
    // bridge answers it with the deny default instead of blocking.
    let mut ui = TuiUi::new();
    let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "tui", true);
    options.explicit = vec![ExtensionSource::loose(file)];
    options.ui = Some(ui.bridge().clone());

    let started = std::time::Instant::now();
    let loaded = wiring::load(&rt, &options);
    assert!(loaded.errors.is_empty(), "errors: {:?}", loaded.errors);
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "load blocked on a dialog: {:?}",
        started.elapsed()
    );

    let entries = loaded.runtime.drain_side_effects().entries;
    let boot = entries
        .iter()
        .find(|e| e.custom_type == "boot-result")
        .expect("boot-result entry");
    assert_eq!(boot.data["ok"], false);

    // Nothing was queued for a TUI that was not running yet.
    let mut dialogs = ui.take_dialogs().expect("dialog receiver");
    assert!(dialogs.try_recv().is_err(), "no dialog may be queued");

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// `ctx.ui` regions / overlays (LUM-1190)
//
// The dialog tests above cover the request/response half of `ctx.ui`. These
// cover the mutation half: `setWidget` / `setHeader` / `setFooter` /
// `setEditorComponent` / `custom` travel through the region bridge and land in
// the `App`, which renders them.
// ---------------------------------------------------------------------------

/// Installs every region from `session_start`, echoing the render width so the
/// test can prove the TUI's width reaches the JS `render(width)`.
const EXTENSION_REGIONS: &str = r#"
    module.exports = function (pi) {
        pi.on("session_start", function (event, ctx) {
            ctx.ui.setHeader(() => ({ render: (width) => ["HEADER@" + width] }));
            ctx.ui.setWidget("todos", ["TODO one", "TODO two"], { placement: "aboveEditor" });
            ctx.ui.setFooter(() => ({ render: () => ["FOOTER"] }));
            ctx.ui.setEditorComponent(() => ({
                render: () => ["EDITOR"],
                handleInput: (data) => { pi.appendEntry("editor-key", { data: data }); },
            }));
        });
    };
"#;

/// An editor component that reports both the bytes it received and whether
/// those bytes say "release". The predicate is upstream's
/// (`packages/tui/src/keys.ts:527`); inlining it keeps the assertion about
/// what crossed the bridge rather than about the SDK import map.
const EXTENSION_KEY_RELEASE: &str = r#"
    function isKeyRelease(data) {
        if (data.includes("\x1b[200~")) return false;
        return data.includes(":3u") || data.includes(":3;");
    }
    module.exports = function (pi) {
        pi.on("session_start", function (event, ctx) {
            ctx.ui.setEditorComponent(() => ({
                render: () => ["EDITOR"],
                handleInput: (data) => {
                    pi.appendEntry("editor-key", { data: data, release: isKeyRelease(data) });
                },
            }));
        });
    };
"#;

/// Opens an overlay and leaves it up (no `await`, so the session stays live).
const EXTENSION_OVERLAY: &str = r#"
    module.exports = function (pi) {
        pi.on("session_start", function (event, ctx) {
            ctx.ui.custom(() => ({ render: () => ["== OVERLAY =="] }), { overlay: true });
        });
    };
"#;

/// Opens an overlay, then needs two dialogs to observe: the first opens it,
/// the second gives the render loop a chance to see it hidden before
/// `resolve()` closes it. Driven from a command because a `session_start`
/// handler runs before the TUI pumps dialogs (see
/// `session_start_ui_request_is_denied_before_the_tui_pumps_dialogs`).
const EXTENSION_OVERLAY_LIFECYCLE: &str = r#"
    module.exports = function (pi) {
        pi.registerCommand("overlay", {
            description: "Drives the overlay lifecycle",
            handler: async function (args, ctx) {
                const handle = ctx.ui.custom(() => ({ render: () => ["== OVERLAY =="] }), {
                    overlay: true,
                });
                await ctx.ui.confirm("one", "open the overlay");
                handle.setVisible(false);
                await ctx.ui.confirm("two", "hide the overlay");
                handle.resolve("done");
                await handle;
                pi.appendEntry("overlay-closed", { result: "done" });
                return "done";
            },
        });
    };
"#;

/// `ctx.ui.setStatus(key, text)` used to be inert here: the shim answered
/// `not available in the pi extension host` and the footer stayed two rows.
/// This drives the real JS host, the region pump and the App, so the assertion
/// is on a rendered frame, not on a counter.
const EXTENSION_STATUS: &str = r#"
    module.exports = function (pi) {
        pi.on("session_start", function (event, ctx) {
            // Installed out of order, and one key cleared, so the test also
            // pins the sort and the clear contract.
            ctx.ui.setStatus("zz", "queued");
            ctx.ui.setStatus("aa", "thinking");
            ctx.ui.setStatus("gone", "never seen");
            ctx.ui.setStatus("gone", undefined);
        });
    };
"#;

/// Load an extension that drives `ctx.ui` regions and return the pieces the
/// interactive loop owns: the dialog/region halves plus the host runtime.
fn load_regions(
    rt: &tokio::runtime::Runtime,
    dir: &std::path::Path,
    file: &std::path::Path,
) -> (
    TuiUi,
    RegionPump,
    pi_coding_agent::extensions::wiring::ExtensionLoadOutcome,
) {
    let mut ui = TuiUi::new();
    let host = ui.region_host();
    let mut options = ExtensionLoadOptions::for_mode(None, dir.to_path_buf(), "tui", true);
    options.explicit = vec![ExtensionSource::loose(file.to_path_buf())];
    options.ui = Some(ui.bridge().clone());
    options.ui_region_host = Some(host.clone());
    let loaded = wiring::load(rt, &options);
    assert!(loaded.errors.is_empty(), "errors: {:?}", loaded.errors);
    ui.arm();
    let (ops, tx) = ui.take_regions().expect("region receiver");
    // The pump publishes into the *same* slots the region host serves reads
    // from, which is what the interactive loop does. A pump with private
    // slots (`RegionPump::new`) leaves `ctx.ui.theme`/`tui.terminal` on their
    // placeholder values, and an extension that colours its lines through
    // `theme` then gets no escapes at all.
    let pump = RegionPump::with_hosts(
        ops,
        tx,
        host.environment_slot(),
        host.interactive_slot(),
        host.theme_slot(),
    );
    (ui, pump, loaded)
}

#[test]
fn interactive_extension_statuses_reach_the_footer_row() {
    let (dir, file) = write_extension_source("status", EXTENSION_STATUS);
    let rt = runtime();
    let (mut ui, mut pump, _loaded) = load_regions(&rt, &dir, &file);

    let mut app = app();
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));
    // `session_start` ran during load, so the mutations are already queued.
    rt.block_on(async { pump.pump(&mut app, 60, 24).await });

    // The host's map landed in the App's footer snapshot, sorted by key and
    // with the cleared key gone.
    let statuses = app.status_data().extension_statuses.clone();
    assert_eq!(
        statuses
            .iter()
            .map(|(key, text)| (key.as_str(), text.as_str()))
            .collect::<Vec<_>>(),
        vec![("aa", "thinking"), ("zz", "queued")],
        "the cleared key must not survive"
    );

    // …and the frame grew a third footer row with the extension text on it.
    // Batch 1.5 reserves row 0 for the full-width rule line, so the 14-row
    // chrome layout that comfortably held pre-batch frames now needs 15
    // rows; the status row sits one row lower than before.
    let snapshot = app.render_snapshot(60, 15);
    let last = snapshot.lines.last().expect("a rendered frame").trim_end();
    assert_eq!(last, "thinking queued", "{:?}", snapshot.lines);
    // The stats row is still the row above it — the status row is appended
    // below upstream's `[pwdLine, statsLine]`, not inserted between them.
    assert!(
        !snapshot.lines[14 - 1].contains("thinking"),
        "{:?}",
        snapshot.lines
    );

    // Clearing the last status restores the two-row footer.
    app.clear_extension_statuses();
    rt.block_on(async { pump.pump(&mut app, 60, 24).await });
    let snapshot = app.render_snapshot(60, 15);
    assert!(!snapshot.lines.iter().any(|line| line.contains("thinking")));
    assert!(!snapshot.lines.iter().any(|line| line.contains("queued")));
}

/// LUM-1485 — `ctx.ui.setTitle` crosses the same bridge as the region
/// mutations but lands in a different sink: the App queues the OSC 0 sequence
/// for the tty and the frame stays unchanged, which is exactly why the driver
/// writes it outside `terminal.draw` (a terminal title is not cell content).
const EXTENSION_TITLE: &str = r#"
    module.exports = function (pi) {
        pi.on("session_start", function (event, ctx) {
            ctx.ui.setTitle("ext - compiling");
        });
    };
"#;

#[test]
fn interactive_extension_title_reaches_the_terminal_queue() {
    let (dir, file) = write_extension_source("title", EXTENSION_TITLE);
    let rt = runtime();
    let (mut ui, mut pump, _loaded) = load_regions(&rt, &dir, &file);

    let mut app = app();
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));
    // Put the App in the state the driver leaves it in (session facts set,
    // automatic title already written) so the assertion is about the
    // extension's value and not about the default title.
    app.set_status_cwd(Some("/srv/repo".to_string()));
    assert_eq!(app.take_terminal_title().as_deref(), Some("pi - repo"));

    rt.block_on(async { pump.pump(&mut app, 60, 24).await });

    assert_eq!(app.terminal_title(), Some("ext - compiling"));
    let queued = app.take_terminal_title().expect("the extension title");
    assert_eq!(
        pi_tui::terminal_title::title_sequence(&queued),
        "\u{1b}]0;ext - compiling\u{7}",
        "the driver writes exactly upstream's OSC 0 sequence"
    );
    // Drained: the loop must not re-emit it on every subsequent frame.
    assert_eq!(app.take_terminal_title(), None);

    // …and none of it is cell content.
    let rendered = app.render_snapshot(60, 14).lines.join("\n");
    assert!(!rendered.contains("ext - compiling"), "{rendered}");
}

#[test]
fn interactive_regions_render_into_the_app() {
    let (dir, file) = write_extension_source("regions", EXTENSION_REGIONS);
    let rt = runtime();
    let (mut ui, mut pump, loaded) = load_regions(&rt, &dir, &file);

    let mut app = app();
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));

    // `session_start` ran during load, so the mutations are already queued.
    rt.block_on(async { pump.pump(&mut app, 40, 24).await });

    let lines = app.render_snapshot(40, 12).lines;
    let row = |needle: &str| {
        lines
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle} missing from {lines:#?}"))
    };
    // The width the loop passed to `pump` reached the JS `render(width)`.
    let header = row("HEADER@40");
    let widget = row("TODO one");
    let editor = row("EDITOR");
    let footer = row("FOOTER");
    assert!(
        header < widget && widget < editor && editor < footer,
        "regions keep their order (header, widget, editor, footer): {lines:#?}"
    );
    assert_eq!(lines[widget + 1].trim(), "TODO two");

    // The editor component, not the default prompt, owns the editor region…
    assert!(
        !lines[editor].contains("> "),
        "the custom editor replaced the prompt: {lines:#?}"
    );

    // …and it receives terminal input, which is delivered to JS on the next
    // pump as the raw data string upstream's `handleInput(data)` expects.
    assert_eq!(
        app.step_key(Key::new(KeyCode::Char('x'), KeyModifiers::NONE)),
        StepOutcome::Redraw
    );
    rt.block_on(async { pump.pump(&mut app, 40, 24).await });
    let entries = loaded.runtime.drain_side_effects().entries;
    let key = entries
        .iter()
        .find(|e| e.custom_type == "editor-key")
        .expect("editor-key entry");
    assert_eq!(key.data["data"], "x");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_extension_editor_tells_a_key_release_from_a_key_press() {
    // Upstream's contract is `handleInput(data: string)` — the sequence, not
    // a decoded chord (`packages/tui/src/tui.ts:120`). Kitty reports a press
    // as `ESC [ 97;1:1u` and the release as `ESC [ 97;1:3u`; both decode to
    // `Char('a')`, so re-encoding the chord turns them into the same `a` and
    // `isKeyRelease` never fires. `space-invaders.ts` (an upstream example
    // extension) gates its whole drag loop on that predicate.
    let (dir, file) = write_extension_source("key-release", EXTENSION_KEY_RELEASE);
    let rt = runtime();
    let (mut ui, mut pump, loaded) = load_regions(&rt, &dir, &file);
    let mut app = app();
    app.messages_mut().push(pi_tui::MessageItem::user("hello"));
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));
    rt.block_on(pump.pump(&mut app, 40, 24));

    let a = Key::new(KeyCode::Char('a'), KeyModifiers::NONE);
    for (raw, _want_release) in [("\x1b[97;1:1u", false), ("\x1b[97;1:3u", true)] {
        assert_eq!(
            app.step_key_at_with_raw(a, Some(raw), std::time::Instant::now()),
            StepOutcome::Redraw
        );
        rt.block_on(async { pump.pump(&mut app, 40, 24).await });
    }

    let entries = loaded.runtime.drain_side_effects().entries;
    let keys: Vec<_> = entries
        .iter()
        .filter(|e| e.custom_type == "editor-key")
        .collect();
    assert_eq!(keys.len(), 2, "both keys reached the component: {keys:#?}");
    assert_eq!(keys[0].data["data"], "\x1b[97;1:1u");
    assert_eq!(keys[0].data["release"], false);
    assert_eq!(keys[1].data["data"], "\x1b[97;1:3u");
    assert_eq!(
        keys[1].data["release"], true,
        "the release must stay distinguishable from its press: {keys:#?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A real JS editor component that records whatever `handleInput` receives.
const EXTENSION_EDITOR_PASTE: &str = r#"
    module.exports = function (pi) {
        pi.on("session_start", function (event, ctx) {
            ctx.ui.setEditorComponent(() => ({
                render: () => ["EDITOR"],
                handleInput: (data) => {
                    pi.appendEntry("editor-input", { data: data });
                },
            }));
        });
    };
"#;

/// An extension's editor component receives a bracketed paste as the same
/// `ESC[200~` … `ESC[201~` frame upstream hands `handleInput(data)` — the
/// port's driver decodes the paste into its own event, so the bridge has to
/// put the frame back. Without this the component's editor simply never sees
/// a paste.
#[test]
fn an_extension_editor_receives_a_paste_as_the_bracketed_frame() {
    let (dir, file) = write_extension_source("editor-paste", EXTENSION_EDITOR_PASTE);
    let rt = runtime();
    let (mut ui, mut pump, loaded) = load_regions(&rt, &dir, &file);
    let mut app = app();
    app.messages_mut().push(pi_tui::MessageItem::user("hello"));
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));
    rt.block_on(pump.pump(&mut app, 40, 24));

    assert_eq!(app.step_paste("pasted body"), StepOutcome::Redraw);
    rt.block_on(async { pump.pump(&mut app, 40, 24).await });

    let entries = loaded.runtime.drain_side_effects().entries;
    let seen: Vec<_> = entries
        .iter()
        .filter(|e| e.custom_type == "editor-input")
        .collect();
    assert_eq!(
        seen.len(),
        1,
        "the component must be handed the paste: {seen:#?}"
    );
    assert_eq!(seen[0].data["data"], "\x1b[200~pasted body\x1b[201~");
    assert_eq!(
        app.prompt().editor().text(),
        "",
        "a paste the component took must not also land in the composer"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn interactive_custom_overlay_renders_over_the_transcript() {
    let (dir, file) = write_extension_source("overlay", EXTENSION_OVERLAY);
    let rt = runtime();
    let (mut ui, mut pump, _loaded) = load_regions(&rt, &dir, &file);

    let mut app = app();
    app.messages_mut().push(pi_tui::MessageItem::user("hello"));
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));

    // The factory resolves on a microtask, so pump until the overlay lands.
    rt.block_on(async {
        for _ in 0..200 {
            pump.pump(&mut app, 40, 24).await;
            if app.custom_open() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the custom overlay never opened");
    });

    let lines = app.render_snapshot(40, 12).lines;
    assert!(
        lines.iter().any(|line| line.contains("== OVERLAY ==")),
        "the overlay renders: {lines:#?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn interactive_custom_overlay_visibility_and_close_reach_the_app() {
    let (dir, file) = write_extension_source("overlay-lifecycle", EXTENSION_OVERLAY_LIFECYCLE);
    let rt = runtime();
    let (mut ui, mut pump, loaded) = load_regions(&rt, &dir, &file);

    let mut app = app();
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));

    let runtime = loaded.runtime.clone();
    let handle = rt.spawn(async move { runtime.execute_command("overlay", "").await });

    let mut dialogs_answered = 0;
    let mut saw_hidden = false;
    let mut saw_visible = false;
    rt.block_on(async {
        for _ in 0..600 {
            pump.pump(&mut app, 40, 24).await;
            app.poll_ui_dialogs();
            if app.custom_open() {
                if app.custom_visible() {
                    saw_visible = true;
                } else {
                    saw_hidden = true;
                }
            }
            if app.dialog_open() {
                dialogs_answered += 1;
                app.step_key(Key::new(KeyCode::Enter, KeyModifiers::NONE));
            }
            if dialogs_answered >= 2 && !app.custom_open() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    let outcome = rt.block_on(handle).expect("join").expect("execute command");
    assert_eq!(outcome.result, serde_json::json!("done"));

    assert_eq!(dialogs_answered, 2, "both extension dialogs were answered");
    assert!(
        saw_visible,
        "the overlay was open and visible after it opened"
    );
    assert!(
        saw_hidden,
        "`handle.setVisible(false)` reached the App while the session stayed open"
    );
    assert!(!app.custom_open(), "`handle.resolve()` closed the overlay");

    let entries = loaded.runtime.drain_side_effects().entries;
    assert!(
        entries.iter().any(|e| e.custom_type == "overlay-closed"),
        "the extension's `resolve()` future completed"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `ctx.ui.setWorkingMessage` / `setWorkingVisible` / `setHiddenThinkingLabel`
/// ride the same `setStatus` transport as an ordinary extension status, under
/// reserved `__`-prefixed keys (`crates/pi-extensions/src/host.rs`). Before the
/// split landed, nothing consumed those keys and `StatusData` did not filter
/// them — so a call painted a literal `__working_message: …` row in the footer.
///
/// This drives the real JS host end to end and asserts both halves of the fix:
/// the values reach live App state, and none of them reach the footer.
const EXTENSION_WORKING_UI: &str = r#"
    module.exports = function (pi) {
        pi.on("session_start", function (event, ctx) {
            ctx.ui.setWorkingMessage("Cogitating");
            ctx.ui.setWorkingVisible(false);
            ctx.ui.setHiddenThinkingLabel("Hmm...");
        });
    };
"#;

#[test]
fn interactive_extension_working_settings_drive_state_not_the_footer() {
    let (dir, file) = write_extension_source("working-ui", EXTENSION_WORKING_UI);
    let rt = runtime();
    let (mut ui, mut pump, _loaded) = load_regions(&rt, &dir, &file);

    let mut app = app();
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));
    rt.block_on(async { pump.pump(&mut app, 60, 24).await });

    // The transport writes landed on the message view.
    assert_eq!(app.messages().working_message(), Some("Cogitating"));
    assert!(!app.messages().working_visible());
    assert_eq!(app.messages().hidden_thinking_label(), Some("Hmm..."));

    // …and the footer stayed clean: a transport key is not reader-facing text.
    let statuses = app.status_data().extension_statuses.clone();
    assert!(
        statuses.is_empty(),
        "reserved keys must not enter the extension-status map: {statuses:?}"
    );
    let snapshot = app.render_snapshot(60, 14);
    let frame = snapshot.lines.join("\n");
    for leaked in ["Cogitating", "Hmm...", "__working_message"] {
        assert!(
            !frame.contains(leaked),
            "{leaked:?} leaked into the frame: {frame:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `ctx.ui.setWorkingMessage(null)` clears the override — upstream treats
/// `undefined` as "restore the default", not "hide" (`interactive-mode.ts:411`).
const EXTENSION_WORKING_UI_CLEAR: &str = r#"
    module.exports = function (pi) {
        pi.on("session_start", function (event, ctx) {
            ctx.ui.setWorkingMessage("Cogitating");
            ctx.ui.setWorkingVisible(false);
            ctx.ui.setWorkingMessage(null);
            ctx.ui.setWorkingVisible(true);
        });
    };
"#;

#[test]
fn interactive_extension_working_message_null_clears_the_override() {
    let (dir, file) = write_extension_source("working-ui-clear", EXTENSION_WORKING_UI_CLEAR);
    let rt = runtime();
    let (mut ui, mut pump, _loaded) = load_regions(&rt, &dir, &file);

    let mut app = app();
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));
    rt.block_on(async { pump.pump(&mut app, 60, 24).await });

    assert_eq!(
        app.messages().working_message(),
        None,
        "`setWorkingMessage(null)` restores the default `Working`"
    );
    assert!(app.messages().working_visible(), "visible again");

    let _ = std::fs::remove_dir_all(&dir);
}

/// A component that caches its own lines, the shape every caching component in
/// the installed corpus has (`pi-background-tasks`' fusion selector,
/// `pi-mcp-adapter`'s compact result, and upstream's own `Text` at
/// `packages/tui/src/components/text.ts:39-43`).
///
/// The rendered line carries the width **and** the invalidate count, so both
/// properties under test are observable in the frame that produced them.
/// Routing the count through `ctx.ui.setStatus` instead would read it back a
/// frame late — `setStatus` is a region mutation, drained by the next pump —
/// and a test that has to pump once more to see the answer can no longer tell
/// which pump caused it.
const CACHING_HEADER: &str = r##"
    module.exports = function (pi) {
        pi.on("session_start", function (event, ctx) {
            ctx.ui.setHeader(() => {
                let calls = 0;
                let cached = null;
                return {
                    render(width) {
                        if (cached) return cached;
                        cached = ["HEADER@" + width + "#" + calls];
                        return cached;
                    },
                    invalidate() {
                        calls += 1;
                        cached = null;
                    },
                };
            });
        });
    };
"##;

/// The rendered header line, or a panic naming what was on screen.
fn header_line(app: &App, width: u16) -> String {
    let lines = app.render_snapshot(width, 12).lines;
    lines
        .iter()
        .find(|line| line.contains("HEADER@"))
        .unwrap_or_else(|| panic!("no header line in {lines:#?}"))
        .trim()
        .to_string()
}

#[test]
fn a_resize_invalidates_the_cached_components_before_rendering_them() {
    let (dir, file) = write_extension_source("caching-header", CACHING_HEADER);
    let rt = runtime();
    let (mut ui, mut pump, _loaded) = load_regions(&rt, &dir, &file);

    let mut app = app();
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));

    rt.block_on(async { pump.pump(&mut app, 40, 24).await });
    assert_eq!(
        header_line(&app, 40),
        "HEADER@40#0",
        "the installing frame neither measures twice nor invalidates"
    );

    // Same geometry: nothing moved, so nothing is invalidated. Doing it every
    // frame would defeat the fingerprint — a component that manages its own
    // cache keeps control of when that cache is dropped, and a spinner whose
    // `invalidate` advances a frame would run at 60Hz against a 40ms tick.
    for _ in 0..3 {
        rt.block_on(async { pump.pump(&mut app, 40, 24).await });
    }
    assert_eq!(
        header_line(&app, 40),
        "HEADER@40#0",
        "an unchanged frame must not invalidate"
    );

    // A real resize. Upstream's trigger is exactly this: `Tui.invalidate`
    // (`tui.ts:873-876`) is called from the cell-dimension handler
    // (`tui.ts:1135`) and nowhere else that matters.
    rt.block_on(async { pump.pump(&mut app, 100, 24).await });
    assert_eq!(
        header_line(&app, 100),
        "HEADER@100#1",
        "one resize, one invalidate, and the cache re-measured against 100"
    );
}

#[test]
fn a_component_installed_mid_tick_is_not_invalidated_by_its_own_frame() {
    // Upstream's `Tui.invalidate` walks the roots mounted *at that moment*
    // (`tui.ts:874-875`), so a component installed by this tick's own mutations
    // is not among them: it was constructed against the geometry this frame
    // already published and has nothing cached to drop.
    //
    // The observable difference is a component whose `invalidate` has a side
    // effect. Counting those is not a contrived fixture — `pi-background-tasks`
    // forwards `invalidate` to `tui.requestRender()` precisely so the frame is
    // redrawn, which is a side effect by another name.
    let (dir, file) = write_extension_source("late-header", CACHING_HEADER);
    let rt = runtime();
    let (mut ui, mut pump, _loaded) = load_regions(&rt, &dir, &file);

    let mut app = app();
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));

    // The install arrives in this tick's drain, so the header component exists
    // only after it. The fingerprint moves on the very first publish, and that
    // is the case that would wrongly reach a component installed later in the
    // same tick.
    rt.block_on(async { pump.pump(&mut app, 40, 24).await });
    assert_eq!(
        header_line(&app, 40),
        "HEADER@40#0",
        "a component installed this tick is not invalidated by this tick"
    );

    // And it stays that way: a later resize invalidates it exactly once, not
    // once for the tick it arrived in plus once for the resize.
    rt.block_on(async { pump.pump(&mut app, 100, 24).await });
    assert_eq!(header_line(&app, 100), "HEADER@100#1");
}

/// A JS component that colours its output the way every upstream component
/// does — through the `theme` the factory receives.
///
/// `theme.fg("accent", …)` returns `ESC[38;…m…ESC[39m`. The frame buffer is
/// slot-based (`pi_tui::styled`) and `ESC` is a zero-width control character
/// to the width rule, so before the `pi_tui::utils::ansi_spans` step this
/// line painted as the literal text `[38;…mCOLORED[39m` and the colour was
/// lost.
const EXTENSION_THEMED_WIDGET: &str = r#"
    module.exports = function (pi) {
        pi.on("session_start", function (event, ctx) {
            ctx.ui.setWidget("banner", (tui, theme) => ({
                render: () => [theme.fg("accent", "COLORED"), theme.bold("BOLD")],
            }));
        });
    };
"#;

#[test]
fn an_extension_components_theme_colours_become_cell_styles() {
    let (dir, file) = write_extension_source("themed-widget", EXTENSION_THEMED_WIDGET);
    let rt = runtime();
    let (mut ui, mut pump, _loaded) = load_regions(&rt, &dir, &file);

    let mut app = app();
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));
    rt.block_on(async { pump.pump(&mut app, 60, 24).await });

    let frame = app.render_snapshot(60, 24).lines.join("\n");
    assert!(frame.contains("COLORED"), "{frame:?}");
    assert!(frame.contains("BOLD"), "{frame:?}");
    for literal in ["\u{1b}", "[38;", "[39m", "[1m", "[22m"] {
        assert!(
            !frame.contains(literal),
            "the escape {literal:?} reached the frame as text: {frame:?}"
        );
    }

    // The colour survived as a *cell style*: the widget row's first cell
    // carries the same foreground the accent slot resolves to.
    let area = ratatui::layout::Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 24,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.render_to_buffer(area, &mut buf);
    let want = pi_tui::styled::SpanStyle::fg(pi_tui::ThemeColor::Accent).to_style(app.theme());
    let mut checked = 0;
    for y in 0..24 {
        let row: String = (0..60)
            .map(|x| {
                buf.cell((x, y))
                    .map(|cell| cell.symbol().to_string())
                    .unwrap_or_default()
            })
            .collect();
        let Some(column) = row.find("COLORED") else {
            continue;
        };
        let style = buf.cell((column as u16, y)).expect("in bounds").style();
        assert_eq!(
            style.fg, want.fg,
            "the accent foreground has to be a cell style, not dropped: {style:?}"
        );
        assert_ne!(style.fg, Some(ratatui::style::Color::Reset));
        checked += 1;
    }
    assert_eq!(checked, 1, "the widget row is rendered exactly once");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Two stacked overlays, `focus()` / `unfocus()` / `getBounds()` /
/// `isFocused()` on the handle, a `visible(w, h)` callback and the
/// `setExpanded` / `setPaddingX` hooks, all through the real JS host and the
/// pump.
const EXTENSION_STACK: &str = r#"
    module.exports = function (pi) {
        function overlay(label, options) {
            return {
                render: function () { return [label]; },
                handleInput: function (data) { pi.appendEntry("key-" + label, { data: data }); },
            };
        }
        pi.on("session_start", function (event, ctx) {
            ctx.ui.custom(function () { return overlay("AAAA"); }, {
                overlay: true,
                overlayOptions: { width: 4, anchor: "top-left", margin: 0 },
                onHandle: function (h) { globalThis.__a = h; },
            });
            ctx.ui.custom(function () { return overlay("BBBB"); }, {
                overlay: true,
                overlayOptions: { width: 4, anchor: "bottom-right", margin: { top: 0, right: 2, bottom: 1, left: 0 } },
                onHandle: function (h) { globalThis.__b = h; },
            });
            ctx.ui.custom(function () { return overlay("HUD"); }, {
                overlay: true,
                overlayOptions: {
                    width: 3, anchor: "top-right", margin: 0, nonCapturing: true,
                    visible: function (w) { return w >= 30; },
                },
                onHandle: function (h) { globalThis.__hud = h; },
            });
            let expanded = "unset";
            ctx.ui.setHeader(function () {
                return {
                    render: function () { return ["HDR:" + expanded]; },
                    setExpanded: function (v) { expanded = String(v); },
                };
            });
        });
        pi.registerCommand("probe", {
            description: "report handle state",
            handler: async function (args, ctx) {
                const a = globalThis.__a, b = globalThis.__b, hud = globalThis.__hud;
                const bb = b.getBounds();
                pi.appendEntry("probe", {
                    aFocused: a.isFocused(), bFocused: b.isFocused(), hudFocused: hud.isFocused(),
                    bBounds: bb ? [bb.row, bb.col, bb.width, bb.height] : null,
                });
                return "ok";
            },
        });
        pi.registerCommand("focus-a", {
            description: "focus a",
            handler: async function () { globalThis.__a.focus(); return "ok"; },
        });
        pi.registerCommand("unfocus-a", {
            description: "unfocus a",
            handler: async function () { globalThis.__a.unfocus(); return "ok"; },
        });
    };
"#;

#[test]
fn stacked_js_overlays_have_a_real_focus_order_and_bounds() {
    let (dir, file) = write_extension_source("overlay-stack", EXTENSION_STACK);
    let rt = runtime();
    let (mut ui, mut pump, loaded) = load_regions(&rt, &dir, &file);
    let mut app = app();
    app.attach_ui_dialogs(ui.take_dialogs().expect("dialog receiver"));

    let tick = |app: &mut App, pump: &mut RegionPump| {
        rt.block_on(async {
            pump.pump(app, 40, 12).await;
        });
    };
    rt.block_on(async {
        for _ in 0..300 {
            pump.pump(&mut app, 40, 12).await;
            if app.custom_ids().len() == 3 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("three overlays never opened: {:?}", app.custom_ids());
    });

    // All three paint (the HUD is visible at width 40), the header got the
    // initial `setExpanded(false)`.
    let lines = app.render_snapshot(40, 12).lines;
    let joined = lines.join("\n");
    assert!(joined.contains("AAAA"), "{lines:#?}");
    assert!(joined.contains("BBBB"), "{lines:#?}");
    assert!(joined.contains("HUD"), "{lines:#?}");
    assert!(joined.contains("HDR:false"), "{lines:#?}");

    // The newest capturing overlay (B) owns focus; the HUD never does.
    fn run_command(
        rt: &tokio::runtime::Runtime,
        loaded: &pi_coding_agent::extensions::wiring::ExtensionLoadOutcome,
        app: &mut App,
        pump: &mut RegionPump,
        name: &'static str,
    ) {
        let runtime = loaded.runtime.clone();
        let handle = rt.spawn(async move { runtime.execute_command(name, "").await });
        rt.block_on(async {
            for _ in 0..200 {
                pump.pump(app, 40, 12).await;
                if handle.is_finished() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        rt.block_on(handle).expect("join").expect("command");
        // Region ops travel through the host's worker task; let them land.
        rt.block_on(async {
            for _ in 0..10 {
                pump.pump(app, 40, 12).await;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
    }
    // Keys go to the focused overlay only.
    app.step_key(Key::new(KeyCode::Char('x'), KeyModifiers::NONE));
    tick(&mut app, &mut pump);
    run_command(&rt, &loaded, &mut app, &mut pump, "probe");
    // `getBounds` / `isFocused` read the state published after a paint.
    app.render_snapshot(40, 12);
    tick(&mut app, &mut pump);
    run_command(&rt, &loaded, &mut app, &mut pump, "probe");
    let entries = loaded.runtime.drain_side_effects().entries;
    assert!(
        entries.iter().any(|e| e.custom_type == "key-BBBB"),
        "focused overlay B received the key"
    );
    assert!(
        !entries.iter().any(|e| e.custom_type == "key-AAAA"),
        "unfocused overlay A got nothing"
    );
    let probe = entries
        .iter()
        .rev()
        .find(|e| e.custom_type == "probe")
        .expect("probe entry");
    assert_eq!(probe.data["aFocused"], false, "{probe:?}");
    assert_eq!(probe.data["bFocused"], true, "{probe:?}");
    assert_eq!(probe.data["hudFocused"], false, "{probe:?}");
    // `margin.right = 2`, `bottom = 1`, width 4 on a 40x12 terminal.
    assert_eq!(
        probe.data["bBounds"],
        serde_json::json!([10, 34, 4, 1]),
        "{probe:?}"
    );

    // focus() on A: it takes the next key.
    run_command(&rt, &loaded, &mut app, &mut pump, "focus-a");
    app.step_key(Key::new(KeyCode::Char('y'), KeyModifiers::NONE));
    tick(&mut app, &mut pump);
    let entries = loaded.runtime.drain_side_effects().entries;
    assert!(
        entries.iter().any(|e| e.custom_type == "key-AAAA"),
        "A took focus: {entries:?}"
    );

    // unfocus() on A hands focus back to B.
    run_command(&rt, &loaded, &mut app, &mut pump, "unfocus-a");
    app.step_key(Key::new(KeyCode::Char('z'), KeyModifiers::NONE));
    tick(&mut app, &mut pump);
    let entries = loaded.runtime.drain_side_effects().entries;
    assert!(
        entries
            .iter()
            .any(|e| e.custom_type == "key-BBBB" && e.data["data"] == "z"),
        "focus returned to B: {entries:?}"
    );

    // The HUD's `visible(w)` hides it on a narrow terminal, per frame.
    rt.block_on(async {
        pump.pump(&mut app, 24, 12).await;
        pump.pump(&mut app, 24, 12).await;
    });
    let narrow = app.render_snapshot(24, 12).lines.join("\n");
    assert!(!narrow.contains("HUD"), "{narrow}");
    assert!(narrow.contains("AAAA"), "{narrow}");

    // Toggling tool expansion reaches the header's `setExpanded`.
    app.toggle_tools_expanded();
    rt.block_on(async {
        pump.pump(&mut app, 40, 12).await;
        pump.pump(&mut app, 40, 12).await;
    });
    assert!(
        app.render_snapshot(40, 12)
            .lines
            .join("\n")
            .contains("HDR:true"),
        "setExpanded(true) was forwarded"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
