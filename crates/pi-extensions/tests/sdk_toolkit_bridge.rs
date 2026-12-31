//! The `host_sdk_*` injection port, end to end.
//!
//! `crates/pi-extensions/src/sdk_toolkit.rs` declares the port; this suite
//! drives both of its states through a real extension:
//!
//! * **no toolkit** — the four SDK exports backed by one throw
//!   `ERR_PI_SDK_UNIMPLEMENTED`, while `isFocusable` still answers because it
//!   is a JavaScript type guard and needs no host at all;
//! * **a toolkit** — all five answer with the shapes upstream produces, so a
//!   named import links and a call returns something usable.
//!
//! The shapes are the point. `getLanguageFromPath` returning `undefined`
//! versus `""`, `highlightCode` returning a list versus a joined string, and
//! `renderDiff` returning a string are three ways an implementation can be
//! "present" and still break every caller. The toolkit here records what it
//! was asked so the test can assert the *arguments* crossed the bridge
//! correctly too, not just that something came back.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use pi_extensions::sdk_toolkit::SdkToolkit;
use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_sdk_toolkit/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn as_str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn entry_at(id: &str, path: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(path),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

/// A toolkit that answers with recognisable sentinels and records its calls,
/// so the test can prove the arguments crossed the bridge rather than only
/// that a value came back.
#[derive(Default)]
struct RecordingToolkit {
    calls: Mutex<Vec<String>>,
}

impl RecordingToolkit {
    fn record(&self, call: String) {
        self.calls.lock().expect("calls lock").push(call);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls lock").clone()
    }
}

impl SdkToolkit for RecordingToolkit {
    fn slice_by_column(&self, line: &str, start_col: usize, length: usize, strict: bool) -> String {
        self.record(format!("slice:{line}|{start_col}|{length}|{strict}"));
        format!("<{line}>[{start_col},{length}]")
    }

    fn get_language_from_path(&self, file_path: &str) -> Option<String> {
        self.record(format!("language:{file_path}"));
        // A `.toml` path answers, an unknown extension does not — the pair is
        // what makes `undefined` distinguishable from `""`.
        file_path.ends_with(".toml").then(|| "toml".to_string())
    }

    fn highlight_code(&self, code: &str, language: Option<&str>, base_slot: &str) -> String {
        self.record(format!(
            "highlight:{code}|{}|{base_slot}",
            language.unwrap_or("<none>"),
        ));
        format!("<{code}>")
    }

    fn render_diff(&self, diff_text: &str) -> String {
        self.record(format!("diff:{diff_text}"));
        format!("<{diff_text}>")
    }

    fn copy_to_clipboard(&self, text: &str) -> bool {
        self.record(format!("clipboard:{text}"));
        true
    }
}

/// The probe extension both states run: one tool that reports what each
/// export did.
const PROBE: &str = r##"
    import { isFocusable, sliceByColumn } from "@earendil-works/pi-tui";
    import {
        copyToClipboard, getLanguageFromPath, highlightCode, renderDiff,
    } from "@earendil-works/pi-coding-agent";

    function attempt(fn) {
        try {
            return { ok: true, value: fn() };
        } catch (error) {
            return { ok: false, code: error.code, exportName: error.exportName };
        }
    }

    async function attemptAsync(fn) {
        try {
            await fn();
            return { ok: true };
        } catch (error) {
            return { ok: false, code: error.code, exportName: error.exportName };
        }
    }

    export default function (pi) {
        pi.registerTool({
            name: "sdk_toolkit_probe",
            label: "sdk toolkit probe",
            description: "reports what each host_sdk_* export answered",
            parameters: { type: "object", properties: {} },
            execute: async () => {
                const details = {
                    focusableComponent: isFocusable({ focused: true }),
                    focusablePlain: isFocusable({}),
                    focusableNull: isFocusable(null),
                    focusableUndefined: isFocusable(undefined),
                    slice: attempt(() => sliceByColumn("hello", 1, 3, true)),
                    language: attempt(() => getLanguageFromPath("Cargo.toml")),
                    languageUnknown: attempt(() => getLanguageFromPath("main.zzz")),
                    highlight: attempt(() => highlightCode("let x = 1;\nlet y = 2;", "rust")),
                    highlightNoLang: attempt(() => highlightCode("x", undefined)),
                    diff: attempt(() => renderDiff(" 1 a\n-2 b")),
                    // `copyToClipboard` is async upstream, so the probe has
                    // to await it: a host that answers synchronously would
                    // otherwise be tested on the wrong code path.
                    clipboard: await attemptAsync(() => copyToClipboard("copied text")),
                };
                return { content: [{ type: "text", text: "ok" }], details };
            },
        });
    }
"##;

async fn run(toolkit: Option<Arc<dyn SdkToolkit>>, id: &str) -> serde_json::Value {
    let scratch = Scratch::new(id);
    let mut options = HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: scratch.as_str(),
            project_trusted: true,
        },
        ..HostOptions::default()
    };
    if let Some(toolkit) = toolkit {
        options = options.with_sdk_toolkit(toolkit);
    }
    let host = JsExtensionHost::with_options(options).await.expect("host");
    host.load(
        entry_at(id, &format!("/tmp/pi_sdk_toolkit/{id}.mjs")),
        PROBE,
    )
    .await
    .expect("load probe");
    // `execute_tool` addresses the tool by its registered name, not by the
    // extension id.
    let outcome = host
        .execute_tool("sdk_toolkit_probe", &json!({}).to_string())
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "{outcome:?}");
    outcome.details.expect("details")
}

#[test]
fn without_a_toolkit_the_four_render_exports_throw_and_focusable_still_works() {
    let runtime = rt();
    runtime.block_on(async {
        let d = run(None, "no_toolkit").await;

        // `isFocusable` is a structural type guard over a live JS object.
        // Routing it through the host would buy nothing, so it must keep
        // working with no toolkit at all.
        assert_eq!(d["focusableComponent"], true);
        assert_eq!(d["focusablePlain"], false);
        assert_eq!(d["focusableNull"], false);
        assert_eq!(d["focusableUndefined"], false);

        for (name, probe) in [
            ("sliceByColumn", &d["slice"]),
            ("getLanguageFromPath", &d["language"]),
            ("highlightCode", &d["highlight"]),
            ("renderDiff", &d["diff"]),
            ("copyToClipboard", &d["clipboard"]),
        ] {
            assert_eq!(probe["ok"], false, "{name} should not have answered");
            assert_eq!(
                probe["code"], "ERR_PI_SDK_UNIMPLEMENTED",
                "{name} has to report the upstream-shaped error"
            );
            assert_eq!(probe["exportName"], name, "{name} has to name itself");
        }
    });
}

#[test]
fn an_injected_toolkit_serves_every_export_with_the_upstream_shape() {
    let runtime = rt();
    runtime.block_on(async {
        let toolkit = Arc::new(RecordingToolkit::default());
        let d = run(
            Some(Arc::clone(&toolkit) as Arc<dyn SdkToolkit>),
            "with_toolkit",
        )
        .await;

        assert_eq!(d["slice"]["ok"], true);
        assert_eq!(d["slice"]["value"], "<hello>[1,3]");

        // A recognised extension answers with the identifier; an unknown one
        // answers `undefined`, not `""`.
        assert_eq!(d["language"]["ok"], true);
        assert_eq!(d["language"]["value"], "toml");
        assert_eq!(d["languageUnknown"]["ok"], true);
        assert_eq!(d["languageUnknown"]["value"], serde_json::Value::Null);

        // `highlightCode` returns a **list**, one entry per source line, even
        // though the host hands back a single joined string.
        assert_eq!(d["highlight"]["ok"], true);
        assert_eq!(
            d["highlight"]["value"],
            json!(["<let x = 1;", "let y = 2;>"]),
            "two source lines must stay two entries"
        );
        // An absent `lang` arrives as `undefined`, not an empty string, so
        // the host can tell "no language" from "the empty language".
        assert_eq!(d["highlightNoLang"]["ok"], true);
        assert_eq!(d["highlightNoLang"]["value"], json!(["<x>"]));

        // `renderDiff` returns a **string**, not a list.
        assert_eq!(d["diff"]["ok"], true);
        assert_eq!(d["diff"]["value"], "< 1 a\n-2 b>");
        // `copyToClipboard` resolves with nothing on success — the value is
        // not the point, the absence of a throw is.
        assert_eq!(d["clipboard"]["ok"], true);

        // And the arguments crossed correctly in every case.
        assert_eq!(
            toolkit.calls(),
            vec![
                "slice:hello|1|3|true",
                "language:Cargo.toml",
                "language:main.zzz",
                "highlight:let x = 1;\nlet y = 2;|rust|mdCodeBlock",
                "highlight:x|<none>|mdCodeBlock",
                "diff: 1 a\n-2 b",
                "clipboard:copied text",
            ],
        );
    });
}
