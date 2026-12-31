//! A load that runs out of budget must say so.
//!
//! The QuickJS interrupt handler is polled on every bytecode iteration, so
//! it can win the race against `drive_call`'s tokio timer. When it does, the
//! load returns from `Ctx::with` as an ordinary JS error reading
//! `interrupted`, which lands on the `Ok(Err(e))` arm of `load` and gets
//! wrapped as `ExtensionError::Load` — a malformed-source diagnosis for what
//! is actually a timeout. `pi-lens` (a 4.97 MB bundle) is the case that
//! motivated the rewrite: the honest message names the budget, because the
//! budget is the actionable one.
//!
//! Which mechanism wins is a race, so the reproduction has to pin down the
//! *phase*. Spinning inside the module body is the eval phase, where
//! `drive_call`'s timer reliably fires first and the error is a Timeout
//! either way — a test written that way passes with or without the fix. The
//! phase that actually produced `interrupted` is parsing, where the shim's
//! own analysis (`scanCode` → `__pi_mask_source` → `__pi_analyze_module`)
//! runs inside a single `Ctx::with` before the future can be polled. So the
//! fixture is a source big enough that parsing alone exhausts the budget.
//!
//! The second test is the guard on the guard. Rewriting on the substring
//! alone would also swallow an extension's own `interrupted`, so the
//! rewrite is gated on the deadline actually having passed — and that gate
//! is only meaningful if it is exercised from the other side.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use pi_extensions::{ExtensionEntry, ExtensionError, HostOptions, JsExtensionHost, ToolContext};

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

fn entry_at(id: &str, path: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(path),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

fn scratch_dir() -> PathBuf {
    let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("pi_load_timeout/{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn base_options(cwd: &str) -> HostOptions {
    HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        ..HostOptions::default()
    }
}

/// A source big enough that the shim's parse pass alone exhausts a short
/// budget — the shape of a bundled `dist/index.js`.
///
/// A top-level spin loop would be the obvious fixture and is the wrong one:
/// it is bounded by bytecode *execution*, which is the phase where
/// `drive_call`'s timer wins and the error is a Timeout regardless of this
/// fix. Bounded by size rather than made infinite, so a regression that
/// removed the deadline fails an assertion instead of hanging the binary.
fn bulky_extension() -> String {
    let mut src = String::with_capacity(2_000_000);
    for i in 0..40_000 {
        src.push_str(&format!("const v{i} = {i} + Math.cos({i});\n"));
    }
    src.push_str("export default function (pi) {}\n");
    src
}

/// A load that overruns its budget is reported as a timeout.
///
/// The assertion is on the variant, not the text: the point is that the
/// caller can tell "too slow" from "malformed", and only the variant
/// carries that.
#[test]
fn a_load_that_overruns_its_budget_is_reported_as_a_timeout() {
    let runtime = rt();
    runtime.block_on(async {
        let cwd = scratch_dir();
        let host = JsExtensionHost::with_options(
            base_options(&cwd.to_string_lossy()).with_timeout(Duration::from_millis(200)),
        )
        .await
        .expect("host");

        let result = host
            .load(entry_at("bulky", "/tmp/bulky.mjs"), &bulky_extension())
            .await;

        assert!(
            matches!(result, Err(ExtensionError::Timeout(_))),
            "a load cut off by the deadline must be a Timeout, not a Load \
             failure — got {result:?}"
        );
    });
}

/// An extension that throws the word itself keeps its own message.
///
/// Without the deadline check the rewrite would be a substring match on
/// `interrupted`, and any extension raising that word — a genuine
/// cancellation of its own, say — would be told it ran out of time when it
/// did not.
#[test]
fn an_extension_that_says_interrupted_itself_is_not_relabelled_a_timeout() {
    let runtime = rt();
    runtime.block_on(async {
        let cwd = scratch_dir();
        // A generous budget, so the deadline is nowhere near expiring.
        let host = JsExtensionHost::with_options(
            base_options(&cwd.to_string_lossy()).with_timeout(Duration::from_secs(30)),
        )
        .await
        .expect("host");

        let source = r#"
            throw new Error("interrupted: this one is mine");
        "#;
        let result = host.load(entry_at("mine", "/tmp/mine.mjs"), source).await;

        match result {
            Err(ExtensionError::Load(message)) => {
                assert!(
                    message.contains("this one is mine"),
                    "the extension's own message must survive: {message}"
                );
            }
            other => panic!("expected a Load failure carrying the message, got {other:?}"),
        }
    });
}
