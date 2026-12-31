//! Load **verbatim upstream example extensions** and verify what they do.
//!
//! The staged plan's "真实扩展加载" step asks for the upstream
//! `packages/coding-agent/examples/extensions/` files to be loaded and
//! exercised e2e. The older `e2e.rs` deliberately translated those
//! examples into hand-written JS "so the test binary does not need a
//! TypeScript compiler" — which means no upstream `.ts` file was ever
//! actually run. This file closes that gap: it reads the real `.ts`
//! sources from the checkout, runs them through the same SWC `strip`
//! pass the loader uses, and drives the behaviour the extension claims.
//!
//! It found a real bug on first run: `hello.ts` returned
//! `Hello, undefined!`, because `_pi_execute_tool` called
//! `definition.execute(args, ctx)` while upstream's
//! `ToolDefinition.execute` is positional —
//! `execute(toolCallId, params, signal, onUpdate, ctx)`
//! (`packages/coding-agent/src/core/extensions/types.ts:482`). A
//! verbatim extension declares five parameters and reads `params.name`,
//! so every argument was shifted. The shim now dispatches positionally
//! and the host threads the real tool-call id through.
//!
//! Skips (rather than fails) when the upstream checkout is not present,
//! so the crate still tests standalone.

use std::path::{Path, PathBuf};

use pi_extensions::{
    ts_transpiler, ExtensionEntry, JsExtensionHost, SourceKind, ToolCallHookOutcome, UiHandler,
};
use pi_protocol::{ExtensionEvent, SessionBeforeSwitchReason, UiLevel};
use serde_json::json;

/// `UiHandler` that records every notification, so a test can assert what
/// an extension asked the session to show. Mirrors the fixture in
/// `tests/host.rs`.
#[derive(Default)]
struct RecordingUiHandler {
    notifies: std::sync::Mutex<Vec<(String, UiLevel)>>,
}

#[async_trait::async_trait]
impl UiHandler for RecordingUiHandler {
    async fn notify(&self, message: &str, level: UiLevel) {
        self.notifies
            .lock()
            .expect("notify lock")
            .push((message.to_string(), level));
    }
}

impl RecordingUiHandler {
    /// Poll until at least `n` notifications arrived (notify is fire and
    /// forget, so the worker task needs a beat to drain the envelope).
    async fn wait_for_notifies(&self, n: usize) -> Vec<(String, UiLevel)> {
        let mut seen = Vec::new();
        for _ in 0..200 {
            seen = self.notifies.lock().expect("notify lock").clone();
            if seen.len() >= n {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        seen
    }
}

/// `crates/pi-extensions` → repository root → the upstream examples.
fn upstream_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join("packages/coding-agent/examples/extensions")
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// Read `name` from the upstream examples and load it the way the real
/// loader does: SWC `strip` on the raw `.ts` source, then `host.load`.
///
/// Returns `None` when the upstream checkout is not in this tree.
async fn load_upstream(host: &JsExtensionHost, name: &str) -> Option<()> {
    let path = upstream_dir().join(name);
    let source = std::fs::read_to_string(&path).ok()?;
    let js = ts_transpiler::transpile(&source, &path.to_string_lossy(), SourceKind::TypeScript)
        .unwrap_or_else(|err| panic!("{name} must transpile: {err}"));
    host.load(
        ExtensionEntry {
            source: path,
            id: name.trim_end_matches(".ts").to_string(),
            label: None,
            package_root: None,
        },
        &js,
    )
    .await
    .unwrap_or_else(|err| panic!("{name} must load: {err}"));
    Some(())
}

/// True when a `session_before_*` handler returned `{ cancel: true }`.
///
/// Mirrors `interactive::extension_cancelled` — the fold the session
/// driver itself applies, so the test asserts the same contract.
fn cancelled(outcome: &pi_extensions::DispatchOutcome) -> bool {
    outcome
        .results
        .iter()
        .any(|r| r.get("cancel").and_then(serde_json::Value::as_bool) == Some(true))
}

/// `tool_call` hook dispatch, folded the way the agent folds it.
async fn tool_call(
    host: &JsExtensionHost,
    tool: &str,
    input: serde_json::Value,
) -> ToolCallHookOutcome {
    let event = ExtensionEvent::ToolCall {
        tool_call_id: "call-1".into(),
        tool_name: tool.into(),
        input: input.clone(),
    };
    let outcome = host.emit_event(&event).await.expect("emit tool_call");
    ToolCallHookOutcome::from_dispatch(&outcome, &input)
}

/// `hello.ts` — the canonical `defineTool` + `Type.Object` example.
///
/// This is the regression test for the argument-shift bug: the tool must
/// greet the name it was actually given.
#[test]
fn upstream_hello_define_tool_receives_its_params() {
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        if load_upstream(&host, "hello.ts").await.is_none() {
            eprintln!("skipping: upstream example extensions are not in this checkout");
            return;
        }

        let names: Vec<String> = host
            .registered_tools()
            .iter()
            .map(|t| t.name.clone())
            .collect();
        assert!(names.contains(&"hello".to_string()), "tools: {names:?}");

        let outcome = host
            .execute_tool_with_id("hello", r#"{"name":"World"}"#, "call-abc")
            .await
            .expect("execute hello");
        assert!(!outcome.is_error, "outcome: {outcome:?}");
        let text = outcome
            .content
            .first()
            .and_then(|c| c.get("text").and_then(|t| t.as_str()))
            .expect("a text block");
        // Before the fix this was "Hello, undefined!" — the params object
        // had been passed where `toolCallId` belongs.
        assert_eq!(text, "Hello, World!");
        assert_eq!(outcome.details, Some(json!({ "greeted": "World" })));
    });
}

/// `protected-paths.ts` — a `tool_call` hook that blocks by path.
#[test]
fn upstream_protected_paths_blocks_writes_to_protected_paths() {
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        if load_upstream(&host, "protected-paths.ts").await.is_none() {
            eprintln!("skipping: upstream example extensions are not in this checkout");
            return;
        }

        let blocked = tool_call(&host, "write", json!({ "path": ".env" })).await;
        assert!(blocked.blocked, "writing .env must be blocked");
        assert_eq!(
            blocked.reason.as_deref(),
            Some("Path \".env\" is protected")
        );

        // A `.git/` path is protected too, and `edit` is covered as well.
        assert!(
            tool_call(&host, "edit", json!({ "path": ".git/config" }))
                .await
                .blocked
        );

        // An ordinary path passes untouched.
        let allowed = tool_call(&host, "write", json!({ "path": "src/main.rs" })).await;
        assert!(!allowed.blocked, "an ordinary path must not be blocked");
        assert!(
            allowed.is_noop(),
            "a pass-through must not patch: {allowed:?}"
        );

        // Tools the extension does not care about are not its business.
        assert!(
            !tool_call(&host, "read", json!({ "path": ".env" }))
                .await
                .blocked
        );
    });
}

/// `permission-gate.ts` — blocks dangerous bash by pattern, and (with no
/// UI to confirm in) blocks rather than prompting.
#[test]
fn upstream_permission_gate_blocks_dangerous_commands() {
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        if load_upstream(&host, "permission-gate.ts").await.is_none() {
            eprintln!("skipping: upstream example extensions are not in this checkout");
            return;
        }

        for command in ["rm -rf /tmp/x", "sudo apt install thing", "chmod 777 file"] {
            let folded = tool_call(&host, "bash", json!({ "command": command })).await;
            assert!(folded.blocked, "{command:?} must be blocked: {folded:?}");
            assert_eq!(
                folded.reason.as_deref(),
                Some("Dangerous command blocked (no UI for confirmation)")
            );
        }

        for command in ["echo hi", "ls -la", "git status"] {
            assert!(
                !tool_call(&host, "bash", json!({ "command": command }))
                    .await
                    .blocked,
                "{command:?} must be allowed through"
            );
        }

        // Only bash is gated.
        assert!(
            !tool_call(&host, "read", json!({ "command": "rm -rf /" }))
                .await
                .blocked
        );
    });
}

/// `notify.ts` — subscribes to `agent_settled`; loading it must not throw
/// on its use of `process.stdout.write` / `process.env`.
#[test]
fn upstream_notify_subscribes_and_settles_without_throwing() {
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        if load_upstream(&host, "notify.ts").await.is_none() {
            eprintln!("skipping: upstream example extensions are not in this checkout");
            return;
        }

        let outcome = host
            .emit_event(&ExtensionEvent::AgentSettled { aborted: false })
            .await
            .expect("emit agent_settled");
        assert!(outcome.handled, "{outcome:?}");
        assert_eq!(outcome.subscribers, 1, "{outcome:?}");
        // The handler is fire-and-forget by contract; nothing to drain,
        // but it must not have raised.
        assert!(
            outcome.results.iter().all(|r| r.get("error").is_none()),
            "the notify handler must not error: {:?}",
            outcome.results
        );
    });
}

/// `dirty-repo-guard.ts` — in a non-UI session it cancels a session switch
/// when the repo is dirty, and the `pi.exec` it uses to find out is real.
///
/// Runs in a scratch directory (clean, so the guard has nothing to say),
/// then in a directory made dirty with a real `git` invocation.
#[test]
fn upstream_dirty_repo_guard_uses_a_real_git_check() {
    rt().block_on(async {
        let dir = std::env::temp_dir().join(format!("pi_upstream_dirty_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");

        let host = JsExtensionHost::with_options(pi_extensions::HostOptions {
            tool_context: pi_extensions::ToolContext {
                mode: "print".into(),
                has_ui: false,
                cwd: dir.to_string_lossy().into_owned(),
                project_trusted: true,
            },
            ..Default::default()
        })
        .await
        .expect("host boots");

        if load_upstream(&host, "dirty-repo-guard.ts").await.is_none() {
            let _ = std::fs::remove_dir_all(&dir);
            eprintln!("skipping: upstream example extensions are not in this checkout");
            return;
        }

        // Not a git repo: `git status --porcelain` exits non-zero, so the
        // guard allows the switch.
        let clean = host
            .emit_event(&ExtensionEvent::SessionBeforeSwitch {
                reason: SessionBeforeSwitchReason::New,
                target_session_file: None,
            })
            .await
            .expect("emit session_before_switch");
        assert!(
            !cancelled(&clean),
            "a non-repo must not cancel the switch: {clean:?}"
        );

        // Make it a real, dirty repo.
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "t"],
        ] {
            let status = std::process::Command::new("git")
                .args(&args)
                .current_dir(&dir)
                .status()
                .expect("run git");
            assert!(status.success(), "git {args:?} failed");
        }
        std::fs::write(dir.join("tracked.txt"), "change\n").expect("write");
        std::process::Command::new("git")
            .args(["add", "-A"])
            .current_dir(&dir)
            .status()
            .expect("git add");

        let dirty = host
            .emit_event(&ExtensionEvent::SessionBeforeSwitch {
                reason: SessionBeforeSwitchReason::New,
                target_session_file: None,
            })
            .await
            .expect("emit session_before_switch");
        assert!(
            cancelled(&dirty),
            "a dirty repo must cancel the switch without UI: {dirty:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    });
}

/// `event-bus.ts` — the inter-extension bus (`pi.events`).
///
/// This is the regression test for the `pi.events` gap: before the shim
/// grew an `events` member, loading this verbatim upstream file failed at
/// load time with `cannot read property 'on' of undefined`.
///
/// The extension itself only demonstrates the bus, so the test drives it
/// through the command it registers: `/emit <message>` publishes on
/// `my:notification`, and the listener the same extension installed
/// turns that into a `ctx.ui.notify`. A second, test-only extension
/// proves the bus is genuinely shared rather than per-extension.
#[test]
fn upstream_event_bus_emits_and_listens_across_extensions() {
    rt().block_on(async {
        let handler = std::sync::Arc::new(RecordingUiHandler::default());
        let host = JsExtensionHost::with_handler(handler.clone())
            .await
            .expect("host boots");
        if load_upstream(&host, "event-bus.ts").await.is_none() {
            eprintln!("skipping: upstream example extensions are not in this checkout");
            return;
        }

        // A second extension on the *same* session bus: it subscribes to
        // the channel `event-bus.ts` publishes on, proving the bus is one
        // shared instance (not a per-extension private map).
        let peer = r#"
            export default function (pi) {
                pi.events.on("my:notification", (data) => {
                    pi.appendEntry("peer-heard", { message: data.message, from: data.from });
                });
            }
        "#;
        host.load(
            ExtensionEntry {
                source: PathBuf::from("<inline peer>"),
                id: "peer".into(),
                label: None,
                package_root: None,
            },
            peer,
        )
        .await
        .expect("peer loads");

        // `event-bus.ts` stashes the `ctx` on `session_start` and only
        // notifies through it; without this the listener has no UI to talk
        // to (exactly as upstream's `currentCtx?.ui.notify` implies).
        host.emit_event(&ExtensionEvent::session_start())
            .await
            .expect("emit session_start");

        // `/emit hello-bus`: the command publishes, the peer's listener
        // records, and `event-bus.ts`'s own listener notifies through the
        // UI handler. Both must observe the same payload.
        let outcome = host
            .execute_command("emit", "hello-bus", "tui", true, "/tmp")
            .await
            .expect("run /emit");
        assert!(outcome.handled, "the emit command must be registered");
        assert!(
            !outcome.is_error,
            "the emit command must not error: {outcome:?}"
        );

        // The peer saw it. `event-bus.ts` also publishes once on
        // `session_start`, so the peer records two payloads: that proves
        // the bus carried both the lifecycle emit and the command emit.
        let log = host.log();
        let heard: Vec<&serde_json::Value> = log
            .entries
            .iter()
            .filter(|e| e.custom_type == "peer-heard")
            .map(|e| &e.data)
            .collect();
        assert!(
            heard
                .iter()
                .any(|d| d["message"] == "Session started" && d["from"] == "event-bus-example"),
            "the session_start emit must reach the peer: {heard:?}"
        );
        assert!(
            heard
                .iter()
                .any(|d| d["message"] == "hello-bus" && d["from"] == "/emit command"),
            "the /emit publish must reach the peer: {heard:?}"
        );

        // The upstream extension's own listener turned it into a notify.
        let notifies = handler.wait_for_notifies(1).await;
        assert!(
            notifies
                .iter()
                .any(|(msg, level)| msg.contains("hello-bus") && *level == UiLevel::Info),
            "the event-bus listener must notify: {notifies:?}"
        );
    });
}

/// The `pi.events` surface itself: contract of `emit` / `on` / unsubscribe,
/// including upstream's "a throwing handler is logged, peers still run"
/// behaviour.
#[test]
fn pi_events_matches_the_upstream_event_bus_contract() {
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        let source = r#"
            export default function (pi) {
                const seen = [];
                const off = pi.events.on("t:channel", (data) => {
                    seen.push("first:" + JSON.stringify(data));
                });
                pi.events.on("t:channel", (data) => {
                    seen.push("second:" + JSON.stringify(data));
                });
                // A handler that throws must not stop the others.
                pi.events.on("t:channel", () => {
                    throw new Error("boom");
                });
                pi.events.on("other:channel", () => {
                    seen.push("wrong-channel");
                });

                pi.on("session_start", () => {
                    pi.events.emit("t:channel", { n: 1 });
                    // After unsubscribing the first listener only the
                    // second one (and the throwing one) remain.
                    off();
                    pi.events.emit("t:channel", { n: 2 });
                    pi.appendEntry("bus-seen", { seen: seen });
                });
            }
        "#;
        host.load(
            ExtensionEntry {
                source: PathBuf::from("<inline bus contract>"),
                id: "bus-contract".into(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("loads");

        host.emit_event(&ExtensionEvent::session_start())
            .await
            .expect("emit session_start");

        let log = host.log();
        let entry = log
            .entries
            .iter()
            .find(|e| e.custom_type == "bus-seen")
            .unwrap_or_else(|| panic!("bus-seen must be appended: {:?}", log.entries));
        assert_eq!(
            entry.data["seen"],
            json!(["first:{\"n\":1}", "second:{\"n\":1}", "second:{\"n\":2}"]),
            "fan-out order, unsubscribe, and the throw must all behave: {:?}",
            entry.data["seen"]
        );
    });
}

/// `ssh.ts` — a real upstream extension whose *first* statement is
/// `pi.registerFlag("ssh", …)`.
///
/// This is the regression test for the `registerFlag` / `getFlag` gap:
/// before the shim grew them, this file failed at load time with
/// `Error: not a function`. It also shows the honest value surface: with
/// no CLI pass-through for extension flags, `getFlag("ssh")` answers
/// `undefined` (the flag was declared without a default), so the
/// extension takes its documented "no SSH" path and only registers the
/// delegated tools.
#[test]
fn upstream_ssh_registers_its_flag_and_loads() {
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        if load_upstream(&host, "ssh.ts").await.is_none() {
            eprintln!("skipping: upstream example extensions are not in this checkout");
            return;
        }

        // It registers the four delegated tools (read/write/edit/bash).
        let names: Vec<String> = host
            .registered_tools()
            .iter()
            .map(|t| t.name.clone())
            .collect();
        for tool in ["read", "write", "edit", "bash"] {
            assert!(
                names.contains(&tool.to_string()),
                "ssh.ts must register {tool}: {names:?}"
            );
        }

        // With no flag value, `session_start` must not raise and must not
        // switch to a remote (the guarded `if (arg)` branch is skipped).
        let outcome = host
            .emit_event(&ExtensionEvent::session_start())
            .await
            .expect("emit session_start");
        assert!(outcome.handled, "{outcome:?}");
        assert!(
            outcome.results.iter().all(|r| r.get("error").is_none()),
            "ssh.ts session_start must not error: {:?}",
            outcome.results
        );
    });
}

/// The `pi.registerFlag` / `pi.getFlag` surface: type validation and the
/// declared-default value surface, matching upstream
/// (`packages/coding-agent/src/core/extensions/loader.ts:321-361`).
#[test]
fn pi_flags_match_the_upstream_contract() {
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        let source = r#"
            export default function (pi) {
                pi.registerFlag("verbose", { type: "boolean", default: false });
                pi.registerFlag("remote", { type: "string" });
                pi.on("session_start", () => {
                    pi.appendEntry("flag-seen", {
                        verbose: pi.getFlag("verbose"),
                        remoteType: typeof pi.getFlag("remote"),
                        remote: pi.getFlag("remote"),
                        unknown: pi.getFlag("nope"),
                    });
                });
            }
        "#;
        host.load(
            ExtensionEntry {
                source: PathBuf::from("<inline flags>"),
                id: "flags".into(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("loads");

        host.emit_event(&ExtensionEvent::session_start())
            .await
            .expect("emit session_start");
        let log = host.log();
        let entry = log
            .entries
            .iter()
            .find(|e| e.custom_type == "flag-seen")
            .unwrap_or_else(|| panic!("flag-seen must be appended: {:?}", log.entries));
        assert_eq!(entry.data["verbose"], json!(false), "declared default");
        assert_eq!(
            entry.data["remoteType"],
            json!("undefined"),
            "a flag without a default must read undefined"
        );
        assert_eq!(
            entry.data["unknown"],
            json!(null),
            "an unknown flag must read undefined"
        );

        // A default that does not match the declared type is rejected with
        // upstream's message, so a misdeclared flag fails fast at load.
        let bad = r#"
            export default function (pi) {
                pi.registerFlag("broken", { type: "boolean", default: "yes" });
            }
        "#;
        let err = host
            .load(
                ExtensionEntry {
                    source: PathBuf::from("<inline bad flag>"),
                    id: "bad-flag".into(),
                    label: None,
                    package_root: None,
                },
                bad,
            )
            .await
            .expect_err("a mismatched default must be rejected at load");
        let message = err.to_string();
        assert!(
            message.contains("Invalid default for flag \"broken\": expected boolean, got string"),
            "upstream's message must be preserved: {message}"
        );
    });
}

/// Every upstream example loads.
///
/// The plan's acceptance bar is "79 个上游 TS 示例全量加载", and until this
/// ran, nine of them had ever been executed. A sweep is the only way to
/// know the number: each failure here is a compatibility bug with a name,
/// not a statistic.
#[test]
fn every_upstream_example_loads() {
    let runtime = rt();
    runtime.block_on(async {
        let dir = upstream_dir();
        if !dir.is_dir() {
            // The upstream checkout is not in this tree; the crate still
            // tests standalone.
            return;
        }
        let host = JsExtensionHost::new().await.expect("host");
        let mut entries: Vec<String> = Vec::new();
        for item in std::fs::read_dir(&dir).expect("read examples dir") {
            let path = item.expect("dir entry").path();
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            if path.is_file() && name.ends_with(".ts") {
                entries.push(name);
            } else if path.is_dir() && path.join("index.ts").is_file() {
                entries.push(format!("{name}/index.ts"));
            }
        }
        entries.sort();
        assert!(
            entries.len() >= 40,
            "the examples directory should hold the upstream corpus, found {}",
            entries.len()
        );

        let mut failures: Vec<String> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        for name in &entries {
            let path = dir.join(name);
            let source = match std::fs::read_to_string(&path) {
                Ok(source) => source,
                Err(err) => {
                    failures.push(format!("{name}: read: {err}"));
                    continue;
                }
            };
            let js = match ts_transpiler::transpile(
                &source,
                &path.to_string_lossy(),
                SourceKind::TypeScript,
            ) {
                Ok(js) => js,
                Err(err) => {
                    failures.push(format!("{name}: transpile: {err}"));
                    continue;
                }
            };
            let entry = ExtensionEntry {
                source: path.clone(),
                id: name.replace(['/', '.'], "-"),
                label: None,
                package_root: None,
            };
            if let Err(err) = host.load(entry, &js).await {
                // An example that declares a dependency the checkout does
                // not have installed is an environment gap, not a load
                // failure: upstream resolves the same bare specifier from
                // that example's own `node_modules`, and this sweep loads
                // the file directly. Every other error is a defect in this
                // host and belongs in the failure list.
                let text = err.to_string();
                if unresolved_declared_dependency(&path, &text) {
                    skipped.push(format!("{name}: {}", declared_missing_dependency(&text)));
                    continue;
                }
                failures.push(format!("{name}: load: {err}"));
            }
        }
        println!(
            "upstream examples: {} entries, {} loaded, {} skipped (dependency not installed), {} failed",
            entries.len(),
            entries.len() - failures.len() - skipped.len(),
            skipped.len(),
            failures.len()
        );
        for name in &skipped {
            println!("  SKIP {name}");
        }
        for failure in &failures {
            println!("  FAIL {failure}");
        }
        assert!(failures.is_empty(), "{} example(s) failed", failures.len());
    });
}

/// The specifier a "not implemented by the pi extension host" error names.
fn declared_missing_dependency(error: &str) -> String {
    error.split('"').nth(3).unwrap_or_default().to_string()
}

/// True when the failure is an unresolved import of a package the example
/// itself declares — the reachable case being a checkout where that
/// example's `node_modules` was never installed.
fn unresolved_declared_dependency(entry: &Path, error: &str) -> bool {
    // The engine caps a thrown message at 255 bytes (see `host.rs`), so the
    // tail — "host: … See docs/SDK_MODULES.md." — is not always present.
    // Match the part that always is.
    if !error.contains("is not implemented by the pi extension") {
        return false;
    }
    let specifier = declared_missing_dependency(error);
    if specifier.is_empty() {
        return false;
    }
    let Some(directory) = entry.parent() else {
        return false;
    };
    let Ok(manifest) = std::fs::read_to_string(directory.join("package.json")) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&manifest) else {
        return false;
    };
    let declared = parsed
        .get("dependencies")
        .and_then(|value| value.as_object())
        .is_some_and(|deps| deps.contains_key(&specifier));
    // The package is declared and not installed: `node_modules` is the
    // only place the loader could have found it.
    declared && !directory.join("node_modules").join(&specifier).exists()
}
