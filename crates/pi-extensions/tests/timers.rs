//! `setTimeout` / `setInterval` and the surface built on them.
//!
//! The host had no timer at all until this landed, and the gap was not
//! cosmetic: `@juicesharp/rpiv-todo` and
//! `@juinesharp/rpiv-ask-user-question` both warm a cache with
//! `setTimeout(() => void load().catch(() => undefined), DELAY)` at module
//! scope, so both failed to *load* — not to run. `AbortSignal.timeout(ms)`
//! was a documented gap for the same reason.
//!
//! Every test here observes a value the callback appended, so a timer that
//! never fires, or fires twice, or fires with the wrong arguments, fails.
//! They also await real wall-clock time, because that is the whole claim:
//! the callback runs after the delay, not on a microtask.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};

static SCRATCH_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

fn scratch_dir() -> PathBuf {
    let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("pi_timers/{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir.canonicalize().expect("canonicalize scratch dir")
}

fn entry_for(path: &Path) -> ExtensionEntry {
    ExtensionEntry {
        source: path.to_path_buf(),
        id: path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("ext")
            .to_string(),
        label: None,
        package_root: None,
    }
}

async fn load_in(dir: &Path, index_source: &str) -> Result<JsExtensionHost, String> {
    let host =
        JsExtensionHost::with_options(HostOptions::default().with_tool_context(ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: dir.to_string_lossy().to_string(),
            project_trusted: true,
        }))
        .await
        .expect("host boots");
    let index = dir.join("index.mjs");
    std::fs::write(&index, index_source).expect("write index");
    host.load(entry_for(&index), index_source)
        .await
        .map_err(|err| err.to_string())?;
    Ok(host)
}

/// Every appended payload under `kind`, in append order.
fn entries(host: &JsExtensionHost, kind: &str) -> Vec<serde_json::Value> {
    host.log()
        .entries
        .iter()
        .filter(|e| e.custom_type == kind)
        .map(|e| e.data.clone())
        .collect()
}

#[test]
fn a_timeout_fires_after_its_delay() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load_in(
            &dir,
            r#"
            export default function (pi) {
                globalThis.__pi_timer_started = Date.now();
                setTimeout(() => pi.appendEntry("fired", { ok: true }), 20);
            }
            "#,
        )
        .await
        .expect("load");

        assert!(
            entries(&host, "fired").is_empty(),
            "the callback must not run during load — a timer that fires \
             synchronously is a microtask, which is the thing this replaces"
        );

        tokio::time::sleep(Duration::from_millis(250)).await;
        let fired = entries(&host, "fired");
        assert_eq!(fired.len(), 1, "expected one fire, got {fired:?}");
        assert_eq!(fired[0]["ok"], serde_json::json!(true));
    });
}

#[test]
fn clearing_a_timeout_prevents_its_callback() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load_in(
            &dir,
            r#"
            export default function (pi) {
                const timer = setTimeout(() => pi.appendEntry("fired", { ok: true }), 30);
                clearTimeout(timer);
            }
            "#,
        )
        .await
        .expect("load");

        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            entries(&host, "fired").is_empty(),
            "clearTimeout must disarm the callback, not merely detach the handle"
        );
    });
}

#[test]
fn the_handle_survives_a_chained_unref() {
    rt().block_on(async {
        let dir = scratch_dir();
        // `clearTimeout(timer.unref())` is the idiom libraries use to
        // park a timer on a background warm-up. If `unref` returned
        // `undefined` the clear would address nothing and the callback
        // would fire anyway.
        let host = load_in(
            &dir,
            r#"
            export default function (pi) {
                const timer = setTimeout(() => pi.appendEntry("fired", { ok: true }), 30);
                clearTimeout(timer.unref());
                pi.appendEntry("shape", {
                    unref: typeof timer.unref === "function",
                    hasRef: timer.hasRef(),
                    refresh: timer.refresh() === timer,
                });
            }
            "#,
        )
        .await
        .expect("load");

        tokio::time::sleep(Duration::from_millis(250)).await;
        let shape = entries(&host, "shape");
        assert_eq!(shape.len(), 1);
        assert_eq!(shape[0]["unref"], serde_json::json!(true));
        assert_eq!(shape[0]["hasRef"], serde_json::json!(true));
        assert_eq!(shape[0]["refresh"], serde_json::json!(true));
        assert!(
            entries(&host, "fired").is_empty(),
            "`clearTimeout(timer.unref())` must still clear the timer"
        );
    });
}

#[test]
fn extra_arguments_reach_the_callback() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load_in(
            &dir,
            r#"
            export default function (pi) {
                setTimeout((a, b) => pi.appendEntry("args", { a, b }), 5, "text", 7);
            }
            "#,
        )
        .await
        .expect("load");

        tokio::time::sleep(Duration::from_millis(200)).await;
        let args = entries(&host, "args");
        assert_eq!(args.len(), 1, "expected one fire, got {args:?}");
        assert_eq!(args[0]["a"], serde_json::json!("text"));
        assert_eq!(args[0]["b"], serde_json::json!(7));
    });
}

#[test]
fn an_interval_repeats_until_it_is_cleared() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load_in(
            &dir,
            r#"
            export default function (pi) {
                let n = 0;
                const timer = setInterval(() => {
                    n += 1;
                    pi.appendEntry("tick", { n });
                    if (n >= 3) clearInterval(timer);
                }, 10);
            }
            "#,
        )
        .await
        .expect("load");

        tokio::time::sleep(Duration::from_millis(400)).await;
        let ticks = entries(&host, "tick");
        assert_eq!(
            ticks.len(),
            3,
            "an interval must repeat and stop when cleared, got {ticks:?}"
        );
        assert_eq!(ticks[2]["n"], serde_json::json!(3));
    });
}

#[test]
fn a_throwing_callback_does_not_stop_the_runtime_pump() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The panic this guards against is not hypothetical: a panicking
        // future unwinds out of `drive()`, and `drive()` is the one
        // fire-and-forget task every later promise and timer in the
        // process is polled by. One bad callback would take the whole
        // host's async machinery with it.
        let host = load_in(
            &dir,
            r#"
            export default function (pi) {
                setTimeout(() => { throw new Error("boom"); }, 5);
                setTimeout(() => pi.appendEntry("survivor", { ok: true }), 40);
            }
            "#,
        )
        .await
        .expect("load");

        tokio::time::sleep(Duration::from_millis(300)).await;
        let survivors = entries(&host, "survivor");
        assert_eq!(
            survivors.len(),
            1,
            "a throwing timer callback must not take the pump down, got {survivors:?}"
        );
    });
}

#[test]
fn node_timers_exports_the_same_functions() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load_in(
            &dir,
            r#"
            import { setTimeout, setInterval } from "node:timers";
            export default function (pi) {
                setTimeout(() => pi.appendEntry("module", { ok: true }), 5);
                pi.appendEntry("surface", {
                    timeout: typeof setTimeout === "function",
                    interval: typeof setInterval === "function",
                });
            }
            "#,
        )
        .await
        .expect("load");

        tokio::time::sleep(Duration::from_millis(200)).await;
        let surface = entries(&host, "surface");
        assert_eq!(surface[0]["timeout"], serde_json::json!(true));
        assert_eq!(surface[0]["interval"], serde_json::json!(true));
        assert_eq!(entries(&host, "module").len(), 1);
    });
}

#[test]
fn timers_promises_resolves_with_its_value() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load_in(
            &dir,
            r#"
            import { setTimeout as delay } from "node:timers/promises";
            export default async function (pi) {
                const value = await delay(5, "done");
                pi.appendEntry("promised", { value });
            }
            "#,
        )
        .await
        .expect("load");

        tokio::time::sleep(Duration::from_millis(200)).await;
        let promised = entries(&host, "promised");
        assert_eq!(promised.len(), 1, "got {promised:?}");
        assert_eq!(promised[0]["value"], serde_json::json!("done"));
    });
}

#[test]
fn abort_signal_timeout_aborts_with_a_timeout_error() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The shim documented this as a gap for as long as the host had
        // no timer. Extensions read the reason by `name`, so that is what
        // the test asserts — a bare `AbortError` would be a lie about
        // why the operation stopped.
        let host = load_in(
            &dir,
            r#"
            export default function (pi) {
                const signal = AbortSignal.timeout(20);
                pi.appendEntry("initially", { aborted: signal.aborted });
                signal.addEventListener("abort", () => {
                    pi.appendEntry("aborted", { name: signal.reason.name });
                });
            }
            "#,
        )
        .await
        .expect("load");

        assert_eq!(
            entries(&host, "initially")[0]["aborted"],
            serde_json::json!(false)
        );

        tokio::time::sleep(Duration::from_millis(250)).await;
        let aborted = entries(&host, "aborted");
        assert_eq!(aborted.len(), 1, "got {aborted:?}");
        assert_eq!(aborted[0]["name"], serde_json::json!("TimeoutError"));
    });
}
