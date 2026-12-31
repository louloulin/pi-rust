//! `ctx.ui.onTerminalInput` — the raw-input handler chain.
//!
//! Three installed npm packages register one (`pi-memory` observes Ctrl+D,
//! `pi-subagents` claims Escape for one slash command, `rspiv-ask-user-question`
//! toggles an overlay), and the member did not exist at all before this:
//! `ctx.ui.onTerminalInput` was absent, so a plugin probing for it took its
//! own fallback path. These tests drive the contract the shim implements —
//! observe, rewrite, consume, unsubscribe — through the real host calls.

use pi_extensions::{ExtensionEntry, JsExtensionHost};
use pi_protocol::ExtensionEvent;

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

fn entry(id: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: std::path::PathBuf::from(format!("/tmp/{id}.js")),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

/// Load the fixture and fire `session_start`, which is where the real
/// packages register (they need `ctx.hasUI` and a live session).
async fn host_with_handlers(source: &str) -> JsExtensionHost {
    let host = JsExtensionHost::new().await.expect("host");
    host.load(entry("terminal-input"), source)
        .await
        .expect("load");
    host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
        .await
        .expect("dispatch");
    host
}

#[test]
fn a_handler_observes_rewrites_and_consumes() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with_handlers(
            r#"
            module.exports = function (pi) {
                pi.on("session_start", (event, ctx) => {
                    if (!ctx.hasUI) return;
                    ctx.ui.onTerminalInput((data) => {
                        globalThis.__seen = (globalThis.__seen || "") + data;
                        return undefined;
                    });
                    ctx.ui.onTerminalInput((data) => {
                        if (data === "\u001b") return { consume: true };
                        if (data === "!") return { data: "rewritten" };
                        return undefined;
                    });
                });
            };
        "#,
        )
        .await;

        assert_eq!(
            host.terminal_input_handler_count(),
            2,
            "both handlers must be registered with the host"
        );

        // Observe only: the input passes through untouched.
        let observed = host.dispatch_terminal_input("x").await.expect("dispatch");
        assert_eq!(
            observed,
            pi_extensions::TerminalInputOutcome {
                consume: false,
                data: None
            }
        );

        // `consume: true` claims the chunk.
        let claimed = host
            .dispatch_terminal_input("\u{1b}")
            .await
            .expect("dispatch");
        assert!(claimed.consume, "Escape must be claimed: {claimed:?}");

        // `data` replaces it.
        let rewritten = host.dispatch_terminal_input("!").await.expect("dispatch");
        assert_eq!(
            rewritten.data.as_deref(),
            Some("rewritten"),
            "a handler may rewrite the input: {rewritten:?}"
        );
        assert!(!rewritten.consume);
    });
}

#[test]
fn unsubscribe_takes_only_its_own_handler_back() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with_handlers(
            r#"
            module.exports = function (pi) {
                pi.on("session_start", (event, ctx) => {
                    if (!ctx.hasUI) return;
                    ctx.ui.onTerminalInput(() => ({ consume: true }));
                    const off = ctx.ui.onTerminalInput(() => ({ consume: true }));
                    // Idempotent, like upstream's unsubscribe: the packages
                    // call it from both a `finally` and a shutdown path.
                    off();
                    off();
                });
            };
        "#,
        )
        .await;

        assert_eq!(
            host.terminal_input_handler_count(),
            1,
            "one handler must remain; a second unsubscribe must not remove it"
        );
        let outcome = host.dispatch_terminal_input("q").await.expect("dispatch");
        assert!(
            outcome.consume,
            "the surviving handler still decides: {outcome:?}"
        );
    });
}

#[test]
fn a_throwing_handler_does_not_stop_the_others_or_the_caller() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with_handlers(
            r#"
            module.exports = function (pi) {
                pi.on("session_start", (event, ctx) => {
                    if (!ctx.hasUI) return;
                    ctx.ui.onTerminalInput(() => { throw new Error("boom"); });
                    ctx.ui.onTerminalInput(() => ({ consume: true }));
                });
            };
        "#,
        )
        .await;

        let outcome = host
            .dispatch_terminal_input("q")
            .await
            .expect("a throwing handler must not fail the dispatch, or typing stops");
        assert!(
            outcome.consume,
            "the handler after the throw still runs: {outcome:?}"
        );
    });
}

#[test]
fn no_handlers_means_no_round_trip() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        assert_eq!(host.terminal_input_handler_count(), 0);
        // The driver checks the count first; the call itself is still safe.
        let outcome = host.dispatch_terminal_input("q").await.expect("dispatch");
        assert_eq!(outcome, pi_extensions::TerminalInputOutcome::default());
    });
}
