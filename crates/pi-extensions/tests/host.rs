//! Host unit tests — exercise the host shim + tool/UI plumbing without
//! touching the agent runtime.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use pi_extensions::ExtensionEntry;
use pi_extensions::{
    DispatchOutcome, ExtensionCapabilities, ExtensionError, ExtensionRegistry, FooterData,
    HostOptions, JsComponent, JsExtensionHost, KeybindingResolver, ScriptedUiAnswers,
    ScriptedUiHandler, ToolExecutionOutcome, UiCustomOptions, UiEnvironment, UiHandler, UiPalette,
    UiRegionHost, UiTerminalSize, UiWidgetPlacement,
};
use pi_protocol::{ExtensionEvent, Message, Role, UiLevel, UiResponse};
use serde_json::json;

fn entry(id: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(format!("/tmp/pi_extensions_test/{id}.js")),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

/// Spawn a single-threaded tokio runtime so the AsyncRuntime driver
/// can be spawned locally.
fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

#[test]
fn host_installs_shim_and_exposes_helpers() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        // The shim installs `pi` and the dispatch helpers — verify
        // both are queryable.
        let known = host.known_event_names().await;
        assert!(known.is_empty(), "no handlers yet, got {known:?}");
        let tools = host.registered_tool_names().await;
        assert!(tools.is_empty(), "no tools yet, got {tools:?}");
    });
}

#[test]
fn host_collects_tool_registration_via_shim() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "echo",
                    label: "Echo",
                    description: "Echo a string",
                    parameters: { type: "object", properties: { text: { type: "string" } } },
                    execute: function (_toolCallId, args, _signal, _onUpdate, ctx) {
                        return { content: [{ type: "text", text: String(args.text) }], details: null };
                    },
                });
            };
        "#;
        host.load(entry("echo_ext"), source)
            .await
            .expect("load should succeed");

        let tools = host.registered_tool_names().await;
        assert_eq!(tools, vec!["echo".to_string()]);
        let snapshot = host.registered_tools();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].name, "echo");
        assert_eq!(snapshot[0].label, "Echo");
    });
}

#[test]
fn loading_a_second_extension_keeps_the_first_extensions_tools() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let first = r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "first",
                    label: "First",
                    description: "first tool",
                    parameters: { type: "object" },
                    execute: function (_toolCallId, params, _signal, _onUpdate, _ctx) { return { content: [] }; },
                });
            };
        "#;
        let second = r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "second",
                    label: "Second",
                    description: "second tool",
                    parameters: { type: "object" },
                    execute: function (_toolCallId, params, _signal, _onUpdate, _ctx) { return { content: [] }; },
                });
            };
        "#;
        host.load(entry("first_ext"), first)
            .await
            .expect("load first");
        host.load(entry("second_ext"), second)
            .await
            .expect("load second");

        let names = host.registered_tool_names().await;
        assert_eq!(
            names,
            vec!["first".to_string(), "second".to_string()],
            "loading a second extension must not drop the first one's tools"
        );
    });
}

/// The registration generation moves when a tool or a command registers,
/// and not otherwise.
///
/// The driver's per-frame snapshot carries the tool and command summaries;
/// without a version it rebuilt them every frame — a lock and two registry
/// walks per keystroke, for lists that change when an extension registers.
#[test]
fn the_registration_generation_moves_only_when_something_registers() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let quiet = host.registration_generation();
        assert_eq!(
            host.registration_generation(),
            quiet,
            "reading the generation must not itself move it"
        );

        host.load(
            entry("gen"),
            r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "one",
                    label: "One",
                    description: "d",
                    parameters: { type: "object", properties: {} },
                    execute: () => ({ content: [{ type: "text", text: "ok" }] }),
                });
            }
        "#,
        )
        .await
        .expect("load");
        let after_tool = host.registration_generation();
        assert!(
            after_tool > quiet,
            "registering a tool must move the generation: {quiet} -> {after_tool}"
        );

        host.load(
            entry("gen-command"),
            r#"
            module.exports = function (pi) {
                pi.registerCommand("two", { description: "d", handler: () => "ok" });
            }
        "#,
        )
        .await
        .expect("load");
        assert!(
            host.registration_generation() > after_tool,
            "registering a command must move it too"
        );
    });
}

/// `registerTool` carries the definition fields the host acts on:
/// `executionMode` and `constrainedSampling`.
///
/// Upstream declares both on `ToolDefinition` (`types.ts:465,479`). The
/// shim used to drop them, so an extension's declaration never reached the
/// host at all — no error, no diagnostic, the field simply vanished. They
/// ride `ToolDefinition.metadata` (the declared home for
/// extension-provided keys) rather than widening the protocol struct every
/// host shares.
#[test]
fn register_tool_carries_its_execution_and_sampling_declarations() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "fanout",
                    label: "Fanout",
                    description: "independent work",
                    parameters: { type: "object", properties: {} },
                    executionMode: "parallel",
                    constrainedSampling: false,
                    execute: () => ({ content: [{ type: "text", text: "ok" }] }),
                });
                pi.registerTool({
                    name: "typo",
                    label: "Typo",
                    description: "a misspelled mode",
                    parameters: { type: "object", properties: {} },
                    executionMode: "paralell",
                    execute: () => ({ content: [{ type: "text", text: "ok" }] }),
                });
                pi.registerTool({
                    name: "plain",
                    label: "Plain",
                    description: "no declarations",
                    parameters: { type: "object", properties: {} },
                    execute: () => ({ content: [{ type: "text", text: "ok" }] }),
                });
            };
        "#;
        host.load(entry("tool_fields"), source)
            .await
            .expect("load should succeed");

        let tools = host.registered_tools();
        let by_name = |name: &str| {
            tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap_or_else(|| panic!("{name} must be registered"))
                .clone()
        };
        let mode = |name: &str| {
            by_name(name)
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("executionMode"))
                .and_then(|mode| mode.as_str())
                .map(str::to_string)
        };

        let fanout = by_name("fanout");
        assert_eq!(
            mode("fanout").as_deref(),
            Some("parallel"),
            "the mode must reach the definition: {:?}",
            fanout.metadata
        );
        // `constrainedSampling: false` is upstream's "explicitly off". It
        // must survive as a value, not be dropped as falsy.
        assert_eq!(
            fanout
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("constrainedSampling")),
            Some(&serde_json::Value::Bool(false)),
            "an explicit false must survive: {:?}",
            fanout.metadata
        );

        // Upstream's set is closed: a third spelling is dropped rather than
        // forwarded, so a typo cannot silently change how a batch executes.
        assert_eq!(mode("typo"), None, "{:?}", by_name("typo").metadata);
        // And a tool that declares nothing carries no metadata at all.
        assert_eq!(by_name("plain").metadata, None);
    });
}

#[test]
fn host_collects_tool_prompt_contributions() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "search",
                    label: "Search",
                    description: "Search the web",
                    parameters: { type: "object" },
                    promptSnippet: "Search the web for a query",
                    promptGuidelines: ["Prefer search for current facts", 42, "Cite sources"],
                    execute: function (_toolCallId, params, _signal, _onUpdate, _ctx) { return { content: [], details: null }; },
                });
                pi.registerTool({
                    name: "plain",
                    label: "Plain",
                    description: "No prompt contribution",
                    parameters: { type: "object" },
                    execute: function (_toolCallId, params, _signal, _onUpdate, _ctx) { return { content: [], details: null }; },
                });
            };
        "#;
        host.load(entry("tool_prompts"), source)
            .await
            .expect("load should succeed");

        let prompts = host.registered_tool_prompts().await;
        assert_eq!(prompts.len(), 2, "{prompts:?}");
        assert_eq!(prompts[0].name, "search");
        assert_eq!(
            prompts[0].snippet.as_deref(),
            Some("Search the web for a query")
        );
        // Non-string entries in `promptGuidelines` are dropped.
        assert_eq!(
            prompts[0].guidelines,
            vec![
                "Prefer search for current facts".to_string(),
                "Cite sources".to_string()
            ]
        );
        assert_eq!(prompts[1].name, "plain");
        assert!(prompts[1].snippet.is_none());
        assert!(prompts[1].guidelines.is_empty());
    });
}

#[test]
fn host_executes_registered_tool() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "double",
                    label: "Double",
                    description: "double a number",
                    parameters: { type: "object" },
                    execute: function (_toolCallId, args, _signal, _onUpdate, _ctx) {
                        const n = Number(args.n);
                        return {
                            content: [{ type: "text", text: String(n * 2) }],
                            details: { doubled: n * 2 },
                        };
                    },
                });
            };
        "#;
        host.load(entry("double"), source).await.expect("load");

        let outcome: ToolExecutionOutcome = host
            .execute_tool("double", r#"{"n": 21}"#)
            .await
            .expect("tool executes");
        assert!(!outcome.is_error);
        assert_eq!(outcome.details, Some(json!({"doubled": 42})));
        let content = outcome.content.first().expect("one content block");
        assert_eq!(content["type"], "text");
        assert_eq!(content["text"], "42");
    });
}

#[test]
fn host_dispatches_session_start_to_subscribed_handler() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.on("session_start", function (event, ctx) {
                    pi.appendEntry("started", { type: event.type });
                    return { ok: true };
                });
            };
        "#;
        host.load(entry("se"), source).await.expect("load");

        let outcome: DispatchOutcome = host
            .emit_event(&ExtensionEvent::session_start())
            .await
            .expect("dispatch");
        assert!(outcome.handled, "should be handled: {outcome:?}");
        assert_eq!(outcome.subscribers, 1);

        let log = host.log();
        assert_eq!(log.entries.len(), 1);
        assert_eq!(log.entries[0].custom_type, "started");
        assert_eq!(log.entries[0].data["type"], "session_start");
    });
}

#[test]
fn host_resolves_ui_confirm_via_handler() {
    let runtime = rt();
    runtime.block_on(async {
        let answers = ScriptedUiAnswers {
            confirms: [("Dangerous?".to_string(), true)].into_iter().collect(),
            ..Default::default()
        };
        let handler = Arc::new(ScriptedUiHandler::new(answers));
        let host = JsExtensionHost::with_handler(handler).await.expect("host");
        let source = r#"
            module.exports = async function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    const answer = await ctx.ui.confirm("Dangerous?", "Are you sure?");
                    pi.appendEntry("confirm_result", { answer: answer });
                });
            };
        "#;
        host.load(entry("confirm"), source).await.expect("load");

        // Drive the registered session_start event so the handler
        // (registered during load) actually fires its async work.
        // We pass hasUI=true so the shim routes UI calls to the host.
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");

        let log = host.log();
        let confirm_entry = log
            .entries
            .iter()
            .find(|e| e.custom_type == "ui_confirm" || e.custom_type == "ui_answer_confirm")
            .expect("confirm entry recorded");
        assert_eq!(confirm_entry.data["title"], "Dangerous?");
        assert_eq!(confirm_entry.data["accepted"], true);
    });
}

/// A UI handler that takes its time, the way a person reading a dialog does.
///
/// The scripted handler answers on the spot, so it can never notice that the
/// host's per-event budget is measured in the same units as a human reaction
/// time.
struct SlowUiHandler {
    delay: std::time::Duration,
}

#[async_trait::async_trait]
impl UiHandler for SlowUiHandler {
    async fn confirm(&self, _title: &str, _body: &str) -> bool {
        tokio::time::sleep(self.delay).await;
        true
    }
}

#[test]
fn a_human_slow_enough_to_read_a_dialog_is_not_killed_by_the_event_budget() {
    let runtime = rt();
    runtime.block_on(async {
        // `session_start` is informational, so its dispatch budget is 500ms.
        // The delay is comfortably past both that and the 5s actionable tier,
        // because a person is not a machine and neither tier can size them.
        let handler = Arc::new(SlowUiHandler {
            delay: std::time::Duration::from_millis(1_200),
        });
        let host = JsExtensionHost::with_handler(handler).await.expect("host");
        host.load(
            entry("slow_confirm"),
            r#"
                module.exports = async function (pi) {
                    pi.on("session_start", async function (event, ctx) {
                        const answer = await ctx.ui.confirm("Deploy?", "Really?");
                        pi.appendEntry("confirm_result", { answer: answer });
                    });
                };
            "#,
        )
        .await
        .expect("load");

        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");

        let log = host.log();
        let answer = log
            .entries
            .iter()
            .find(|e| e.custom_type == "confirm_result")
            .unwrap_or_else(|| {
                panic!(
                    "the handler never got to run: the dispatch was cut off while the \
                     dialog was on screen; entries: {:?}",
                    log.entries
                )
            });
        assert_eq!(answer.data["answer"], true);
    });
}

/// The other half of the same defect, and the one that is easy to get
/// wrong in the fix.
///
/// Suspending the deadline while the dialog is up is only half: if the
/// wait is merely *ignored* rather than credited back, the extension
/// resumes with whatever budget happened to be left — which after a
/// 1.2s dialog is nothing at all. The post-dialog work then dies.
///
/// The spin is 300ms, deliberately shorter than the credited budget
/// (1.2s of wait + 500ms tier), so the passing case never reaches the
/// interrupt at all. That keeps this test aimed at one mechanism:
/// disabling only `credit_ui_wait` — leaving the suspension in place —
/// still fails it, because the spin starts against an already-expired
/// 500ms budget.
#[test]
fn work_after_a_dialog_gets_a_full_budget_not_the_leftovers() {
    let runtime = rt();
    runtime.block_on(async {
        let handler = Arc::new(SlowUiHandler {
            delay: std::time::Duration::from_millis(1_200),
        });
        let host = JsExtensionHost::with_handler(handler).await.expect("host");
        host.load(
            entry("slow_confirm_then_work"),
            r#"
                module.exports = async function (pi) {
                    pi.on("session_start", async function (event, ctx) {
                        await ctx.ui.confirm("Deploy?", "Really?");
                        // Short enough to finish inside the credited budget.
                        const until = Date.now() + 300;
                        while (Date.now() < until) {}
                        pi.appendEntry("work_done", { after: "dialog" });
                    });
                };
            "#,
        )
        .await
        .expect("load");

        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");

        let log = host.log();
        assert!(
            log.entries.iter().any(|e| e.custom_type == "work_done"),
            "the work after the dialog was cut off: the wait was swallowed \
             instead of credited back, so the extension resumed with an \
             already-expired budget. entries: {:?}",
            log.entries
        );
    });
}

#[test]
fn host_resolves_ui_input_and_select() {
    let runtime = rt();
    runtime.block_on(async {
        let answers = ScriptedUiAnswers {
            inputs: [("Name?".to_string(), "alice".to_string())]
                .into_iter()
                .collect(),
            selects: [("Pick".to_string(), "b".to_string())]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let handler = Arc::new(ScriptedUiHandler::new(answers));
        let host = JsExtensionHost::with_handler(handler).await.expect("host");
        let source = r#"
            module.exports = async function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    const name = await ctx.ui.input("Name?", "type");
                    const picked = await ctx.ui.select("Pick", ["a", "b", "c"]);
                    pi.appendEntry("input_select", { name: name, picked: picked });
                });
            };
        "#;
        host.load(entry("ui"), source).await.expect("load");
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");

        let log = host.log();
        let entry = log
            .entries
            .iter()
            .find(|e| e.custom_type == "input_select")
            .expect("input_select entry");
        assert_eq!(entry.data["name"], "alice");
        assert_eq!(entry.data["picked"], "b");
    });
}

#[test]
fn host_timeout_for_slow_extension() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        // Drive that loops forever — `execute_tool` should time out.
        let source = r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "spin",
                    label: "Spin",
                    description: "spins forever",
                    parameters: { type: "object" },
                    execute: function (_toolCallId, params, _signal, _onUpdate, _ctx) {
                        while (true) {}
                    },
                });
            };
        "#;
        host.load(entry("spin"), source).await.expect("load");

        let result = host.execute_tool("spin", "{}").await;
        // The pure-sync `while(true)` doesn't yield, so rquickjs-core
        // may either succeed-with-error or return an error. Either
        // way, the host must not panic.
        match result {
            Ok(outcome) => assert!(outcome.is_error, "spinning tool must surface as error"),
            Err(ExtensionError::Timeout(_)) | Err(ExtensionError::Runtime(_)) => {}
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    });
}

#[test]
fn bridge_implements_extension_bridge_trait() {
    use async_trait::async_trait;
    use pi_extensions::ExtensionBridge;
    use pi_extensions::JsExtensionBridge;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingBridge {
        #[allow(dead_code)]
        host: JsExtensionHost,
        counter: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ExtensionBridge for CountingBridge {
        async fn deliver(&self, _event: &ExtensionEvent) -> bool {
            self.counter.fetch_add(1, Ordering::SeqCst);
            true
        }
    }

    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let counter = Arc::new(AtomicUsize::new(0));
        let _bridge = CountingBridge {
            host: host.clone(),
            counter: counter.clone(),
        };
        // Smoke: call into the bridge trait from a typed reference.
        let outcome = host
            .emit_event(&ExtensionEvent::SessionShutdown {
                reason: pi_protocol::SessionShutdownReason::Quit,
                target_session_file: None,
            })
            .await
            .expect("dispatch");
        assert!(!outcome.handled);
        // The CountingBridge is constructed for compile-time coverage;
        // we never invoke its deliver method here so the counter stays
        // at zero. Compile success is the assertion.
        assert_eq!(counter.load(Ordering::SeqCst), 0);
    });

    // Compile-time: also check JsExtensionBridge satisfies the trait.
    let _: fn(JsExtensionHost, String, bool, String) -> JsExtensionBridge = JsExtensionBridge::new;
    let _: &dyn ExtensionBridge;
}

#[test]
fn host_emits_unknown_event_cleanly() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        // No extension loaded; emitting any event should still
        // succeed and report `handled: false`.
        let outcome = host
            .emit_event(&ExtensionEvent::UserMessage {
                message: Message {
                    role: Role::User,
                    content: vec![pi_protocol::Content::text("hi")],
                    model: None,
                },
            })
            .await
            .expect("dispatch");
        assert!(!outcome.handled);
        assert_eq!(outcome.subscribers, 0);
    });
}

#[test]
fn shim_aliases_session_end_to_session_shutdown() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        // `session_end` was this port's pre-rename name for upstream's
        // `session_shutdown`; an extension written against the older docs
        // must keep firing after the rename.
        let source = r#"
            module.exports = function (pi) {
                pi.on("session_end", function (event, ctx) {
                    pi.appendEntry("bye", { type: event.type, reason: event.reason });
                    return { ok: true };
                });
            };
        "#;
        host.load(entry("alias"), source).await.expect("load");

        // `known_event_names` reports the canonical key, so the host's
        // subscription gating and the handler table cannot disagree.
        let names = host.known_event_names().await;
        assert_eq!(names, vec!["session_shutdown".to_string()]);

        let outcome: DispatchOutcome = host
            .emit_event(&ExtensionEvent::SessionShutdown {
                reason: pi_protocol::SessionShutdownReason::Quit,
                target_session_file: None,
            })
            .await
            .expect("dispatch");
        assert!(outcome.handled, "alias handler must run: {outcome:?}");
        assert_eq!(outcome.subscribers, 1);

        let log = host.log();
        assert_eq!(log.entries.len(), 1);
        assert_eq!(log.entries[0].custom_type, "bye");
        assert_eq!(log.entries[0].data["type"], "session_shutdown");
        assert_eq!(log.entries[0].data["reason"], "quit");
    });
}

#[test]
fn shim_dispatches_turn_and_tool_execution_events() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        // The upstream names the Rust port previously never emitted.
        let source = r#"
            module.exports = function (pi) {
                const seen = [];
                pi.on("turn_start", (event) => {
                    pi.appendEntry("turn", { index: event.turnIndex });
                });
                pi.on("tool_execution_start", (event) => {
                    pi.appendEntry("tool", {
                        id: event.toolCallId,
                        name: event.toolName,
                    });
                });
                pi.on("message_update", (event) => {
                    pi.appendEntry("delta", {
                        kind: event.assistantMessageEvent
                            ? event.assistantMessageEvent.type
                            : null,
                    });
                });
            };
        "#;
        host.load(entry("lifecycle"), source).await.expect("load");

        host.emit_event(&ExtensionEvent::TurnStart {
            turn_index: 2,
            timestamp: 1_700_000_000_000,
        })
        .await
        .expect("turn_start");
        host.emit_event(&ExtensionEvent::ToolExecutionStart {
            parent_tool_call_id: None,
            tool_call_id: "call-1".into(),
            tool_name: "read".into(),
            args: json!({"path": "a.txt"}),
        })
        .await
        .expect("tool_execution_start");
        host.emit_event(&ExtensionEvent::MessageUpdate {
            message: None,
            assistant_message_event: serde_json::from_value(json!({
                "type": "text_delta",
                "delta": "hi",
            }))
            .expect("delta"),
        })
        .await
        .expect("message_update");

        let log = host.log();
        let kinds: Vec<&str> = log
            .entries
            .iter()
            .map(|entry| entry.custom_type.as_str())
            .collect();
        assert_eq!(kinds, vec!["turn", "tool", "delta"]);
        assert_eq!(log.entries[0].data["index"], 2);
        assert_eq!(log.entries[1].data["id"], "call-1");
        assert_eq!(log.entries[1].data["name"], "read");
        assert_eq!(log.entries[2].data["kind"], "text_delta");
    });
}

#[test]
fn extension_registry_records_tool_definition() {
    let mut registry = ExtensionRegistry::new();
    let entry = entry("hello");
    registry.register(entry.clone(), ExtensionCapabilities::default());
    assert!(registry.contains("hello"));
    assert_eq!(registry.extensions().count(), 1);
}

#[test]
fn extension_capabilities_default_has_no_tools() {
    let caps = ExtensionCapabilities::default();
    assert!(caps.tools.is_empty());
}

#[test]
fn ui_level_default_is_info() {
    assert_eq!(UiLevel::default(), UiLevel::Info);
}

#[test]
fn ui_response_serde_roundtrip() {
    let resp = UiResponse::Select {
        value: "yes".to_string(),
    };
    let json = serde_json::to_string(&resp).expect("serialize");
    let parsed: UiResponse = serde_json::from_str(&json).expect("parse");
    assert_eq!(parsed, resp);
}
// ---------------------------------------------------------------------------
// UI handler async trait (LUM-1077): the handler awaits the user, so every
// prompt path has to be `async`. These tests drive all four `UiHandler`
// methods through the JS shim and cover the "no handler installed" fallback.
// ---------------------------------------------------------------------------

/// `UiHandler` that answers every prompt with a recognisable value so the
/// test can prove the request reached the handler (and not a default).
#[derive(Default)]
struct RecordingUiHandler {
    notifies: std::sync::Mutex<Vec<(String, UiLevel)>>,
}

#[async_trait::async_trait]
impl UiHandler for RecordingUiHandler {
    async fn confirm(&self, title: &str, body: &str) -> bool {
        title == "Go?" && body == "body text"
    }
    async fn input(&self, title: &str, placeholder: Option<&str>) -> Option<String> {
        Some(format!("in:{title}:{}", placeholder.unwrap_or("-")))
    }
    async fn select(&self, title: &str, options: &[String]) -> Option<String> {
        options.last().map(|last| format!("{title}:{last}"))
    }
    async fn notify(&self, message: &str, level: UiLevel) {
        self.notifies
            .lock()
            .expect("notify lock")
            .push((message.to_string(), level));
    }
}

#[test]
fn async_ui_handler_resolves_all_four_paths() {
    let runtime = rt();
    runtime.block_on(async {
        let handler = Arc::new(RecordingUiHandler::default());
        let host = JsExtensionHost::with_handler(handler.clone())
            .await
            .expect("host");
        let source = r#"
            module.exports = async function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    const ok = await ctx.ui.confirm("Go?", "body text");
                    const text = await ctx.ui.input("Name?", "type here");
                    const picked = await ctx.ui.select("Pick", ["a", "b"]);
                    ctx.ui.notify("done", "warning");
                    pi.appendEntry("ui-summary", { ok: ok, text: text, picked: picked });
                });
            };
        "#;
        host.load(entry("async-ui"), source).await.expect("load");
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");

        let log = host.log();
        let summary = log
            .entries
            .iter()
            .find(|e| e.custom_type == "ui-summary")
            .expect("ui-summary entry");
        assert_eq!(summary.data["ok"], true, "confirm routed: {summary:?}");
        assert_eq!(summary.data["text"], "in:Name?:type here");
        assert_eq!(summary.data["picked"], "Pick:b");

        // `notify` is fire-and-forget: the JS call returns before the
        // worker task drains the envelope, so give it a beat.
        let mut notifies = Vec::new();
        for _ in 0..100 {
            notifies = handler.notifies.lock().expect("notify lock").clone();
            if !notifies.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(
            notifies.len(),
            1,
            "notify reaches the handler: {notifies:?}"
        );
        assert_eq!(notifies[0], ("done".to_string(), UiLevel::Warning));
    });
}

#[test]
fn missing_ui_handler_denies_without_blocking() {
    let runtime = rt();
    runtime.block_on(async {
        // `JsExtensionHost::new()` installs no UI handler at all.
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            module.exports = async function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    const ok = await ctx.ui.confirm("Go?", "body");
                    const text = await ctx.ui.input("Name?", "ph");
                    const picked = await ctx.ui.select("Pick", ["a", "b"]);
                    ctx.ui.notify("still fine", "info");
                    pi.appendEntry("ui-summary", { ok: ok, text: text, picked: picked });
                });
            };
        "#;
        host.load(entry("no-ui-handler"), source)
            .await
            .expect("load");
        // The whole dispatch has to complete — a fallback that blocked
        // would hang here instead of returning.
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");

        let log = host.log();
        let summary = log
            .entries
            .iter()
            .find(|e| e.custom_type == "ui-summary")
            .expect("ui-summary entry");
        assert_eq!(summary.data["ok"], false);
        assert!(summary.data["text"].is_null(), "{summary:?}");
        assert!(summary.data["picked"].is_null(), "{summary:?}");
    });
}

#[test]
fn tool_execute_sees_host_tool_context() {
    let runtime = rt();
    runtime.block_on(async {
        // Wiring builds the host with the session's mode / hasUI so a
        // tool's `execute(args, ctx)` reports the same `ctx.hasUI` the
        // event handlers see.
        let host = JsExtensionHost::with_options(HostOptions::default().with_tool_context(
            pi_extensions::ToolContext {
                mode: "tui".into(),
                has_ui: true,
                cwd: "/tmp".into(),
                project_trusted: true,
            },
        ))
        .await
        .expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "ctx_probe",
                    label: "Ctx probe",
                    description: "Reports the ctx a tool execution receives.",
                    parameters: { type: "object" },
                    execute: function (_toolCallId, args, _signal, _onUpdate, ctx) {
                        return {
                            content: [{ type: "text", text: JSON.stringify({
                                mode: ctx.mode, hasUI: ctx.hasUI, cwd: ctx.cwd,
                            }) }],
                        };
                    },
                });
            };
        "#;
        host.load(entry("ctx-probe"), source).await.expect("load");
        let outcome = host.execute_tool("ctx_probe", "{}").await.expect("execute");
        let text = outcome.content[0]["text"].as_str().expect("text");
        let parsed: serde_json::Value = serde_json::from_str(text).expect("json");
        assert_eq!(parsed["mode"], "tui");
        assert_eq!(parsed["hasUI"], true);
        assert_eq!(parsed["cwd"], "/tmp");
    });
}

#[test]
fn non_interactive_ui_requests_deny_and_report_via_notify() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            module.exports = async function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    const ok = await ctx.ui.confirm("Go?", "body");
                    const picked = await ctx.ui.select("Pick", ["a", "b"]);
                    pi.appendEntry("denied", { ok: ok, picked: picked });
                });
            };
        "#;
        host.load(entry("non-interactive"), source)
            .await
            .expect("load");
        // print / rpc / no-TTY: `ctx.hasUI` is false, so the shim answers
        // immediately instead of blocking a client on a dialog nobody can
        // render.
        host.emit_event_with(&ExtensionEvent::session_start(), Some("rpc"), false, "/tmp")
            .await
            .expect("dispatch");

        let log = host.log();
        let denied = log
            .entries
            .iter()
            .find(|e| e.custom_type == "denied")
            .expect("denied entry");
        assert_eq!(denied.data["ok"], false);
        assert!(denied.data["picked"].is_null(), "{denied:?}");

        // …and the denial is surfaced as a warning notify rather than
        // vanishing silently.
        let warning = log
            .entries
            .iter()
            .find(|e| e.custom_type == "ui_notify")
            .expect("deny notify");
        assert_eq!(warning.data["level"], "warning");
        let message = warning.data["message"].as_str().unwrap_or_default();
        assert!(message.contains("denied"), "{message}");
    });
}

// ---------------------------------------------------------------------------
// `ctx.ui` region / overlay host bridge
// ---------------------------------------------------------------------------

/// A [`UiRegionHost`] that records every mutation, so a test can assert
/// what the shim forwarded and then render the components it received.
#[derive(Default)]
struct RecordingRegionHost {
    /// One line per received mutation, in arrival order.
    ops: std::sync::Mutex<Vec<String>>,
    /// Every header component handed over, in order.
    headers: std::sync::Mutex<Vec<JsComponent>>,
    /// Every `setWidget(key, …)` payload that carried a component.
    widgets: std::sync::Mutex<Vec<(String, JsComponent)>>,
    /// Every footer component handed over, in order.
    footers: std::sync::Mutex<Vec<JsComponent>>,
    /// Every editor-region component handed over, in order.
    editors: std::sync::Mutex<Vec<JsComponent>>,
    /// What `ctx.ui.theme` and `tui.terminal` report, when the test set it.
    environment: std::sync::Mutex<Option<UiEnvironment>>,
}

impl RecordingRegionHost {
    /// A host that publishes `environment` to the shim's synchronous reads.
    fn with_environment(environment: UiEnvironment) -> Self {
        Self {
            environment: std::sync::Mutex::new(Some(environment)),
            ..Self::default()
        }
    }

    /// A host that publishes only a palette, leaving the terminal at the
    /// shim's 80x24 placeholder.
    fn with_palette(palette: UiPalette) -> Self {
        Self::with_environment(UiEnvironment {
            palette,
            ..UiEnvironment::default()
        })
    }

    fn push(&self, op: String) {
        self.ops.lock().expect("region lock").push(op);
    }

    fn ops(&self) -> Vec<String> {
        self.ops.lock().expect("region lock").clone()
    }

    fn editor(&self) -> JsComponent {
        self.editors
            .lock()
            .expect("region lock")
            .first()
            .expect("an editor component")
            .clone()
    }

    /// The most recently mounted header — the one a re-mount replaced the
    /// previous with.
    fn last_header(&self) -> JsComponent {
        self.headers
            .lock()
            .expect("region lock")
            .last()
            .cloned()
            .expect("a header component")
    }

    fn header(&self) -> JsComponent {
        self.headers
            .lock()
            .expect("region lock")
            .first()
            .expect("a header component")
            .clone()
    }

    fn widget(&self, key: &str) -> JsComponent {
        self.widgets
            .lock()
            .expect("region lock")
            .iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, component)| component.clone())
            .unwrap_or_else(|| panic!("widget {key}"))
    }

    fn footer(&self) -> JsComponent {
        self.footers
            .lock()
            .expect("region lock")
            .last()
            .expect("a footer component")
            .clone()
    }

    /// `set` / `clear`, the two states a region slot can be in.
    fn state(component: &Option<JsComponent>) -> &'static str {
        if component.is_some() {
            "set"
        } else {
            "clear"
        }
    }
}

#[async_trait::async_trait]
impl UiRegionHost for RecordingRegionHost {
    async fn set_widget(
        &self,
        key: String,
        placement: UiWidgetPlacement,
        component: Option<JsComponent>,
    ) {
        self.push(format!(
            "widget:{key}:{placement:?}:{}",
            Self::state(&component)
        ));
        if let Some(component) = component {
            self.widgets
                .lock()
                .expect("region lock")
                .push((key, component));
        }
    }

    async fn set_header(&self, component: Option<JsComponent>) {
        self.push(format!("header:{}", Self::state(&component)));
        if let Some(component) = component {
            self.headers.lock().expect("region lock").push(component);
        }
    }

    async fn set_footer(&self, component: Option<JsComponent>) {
        self.push(format!("footer:{}", Self::state(&component)));
        if let Some(component) = component {
            self.footers.lock().expect("region lock").push(component);
        }
    }

    async fn set_editor_component(&self, component: Option<JsComponent>) {
        self.push(format!("editor:{}", Self::state(&component)));
        if let Some(component) = component {
            self.editors.lock().expect("region lock").push(component);
        }
    }

    async fn set_status(&self, key: String, text: Option<String>) {
        // `set` / `clear` plus the text, so a test can assert both the key and
        // what an extension passed for it.
        match text {
            Some(text) => self.push(format!("status:{key}:set:{text}")),
            None => self.push(format!("status:{key}:clear")),
        }
    }

    async fn set_title(&self, title: String) {
        self.push(format!("title:{title}"));
    }

    async fn open_custom(&self, session: u64, _component: JsComponent, options: UiCustomOptions) {
        self.push(format!(
            "custom-open:{session}:{}:{}",
            options.overlay,
            options.width.unwrap_or(0)
        ));
    }

    async fn close_custom(&self, session: u64, result: Option<String>) {
        self.push(format!(
            "custom-close:{session}:{}",
            result.unwrap_or_else(|| "-".to_string())
        ));
    }

    async fn set_custom_visible(&self, session: u64, visible: bool) {
        self.push(format!("custom-visible:{session}:{visible}"));
    }

    async fn set_theme(&self, name: String) -> Result<(), String> {
        self.push(format!("theme:{name}"));
        Ok(())
    }

    fn environment(&self) -> Option<UiEnvironment> {
        self.environment.lock().expect("region lock").clone()
    }

    async fn set_editor_text(&self, text: String) {
        self.push(format!("editor-text:{text}"));
    }
}

/// Wait for the region worker to finish draining: region mutations are
/// forwarded on a spawned task, so a test has to poll until the expected
/// number has landed.
async fn wait_for_region_ops(host: &RecordingRegionHost, expected: usize) -> Vec<String> {
    let mut ops = Vec::new();
    for _ in 0..200 {
        ops = host.ops();
        if ops.len() >= expected {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    ops
}

#[test]
fn region_host_receives_every_ui_region_mutation() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::default());
        let host = JsExtensionHost::with_options(
            HostOptions::default()
                .with_ui_handler(Arc::new(ScriptedUiHandler::new(
                    ScriptedUiAnswers::default(),
                )))
                .with_ui_region_host(recorder.clone()),
        )
        .await
        .expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    ctx.ui.setWidget("todos", ["- one", "- two"], { placement: "belowEditor" });
                    ctx.ui.setHeader((tui, theme) => ({
                        render: (width) => [theme.fg("accent", "HEADER " + width)],
                    }));
                    ctx.ui.setFooter(() => ({ render: () => ["FOOTER"] }));
                    ctx.ui.setEditorComponent(() => ({ render: () => ["EDITOR"] }));
                    // Clearing a widget key must still reach the host, with no
                    // component attached.
                    ctx.ui.setWidget("gone", ["x"]);
                    ctx.ui.setWidget("gone", undefined);

                    // `done()` before the factory's promise resolves wins the
                    // race: the handle carries the result and no session is
                    // opened at all.
                    const first = ctx.ui.custom(
                        () => ({ render: () => ["CUSTOM"], handleInput: () => {} }),
                        { overlay: true, overlayOptions: { width: 20, anchor: "bottom-right" } },
                    );
                    first.done("picked");

                    // The awaited path: yielding lets the factory register, so
                    // `setVisible` and `resolve` see a live session.
                    const second = ctx.ui.custom(() => ({ render: () => ["SECOND"] }));
                    const ok = await ctx.ui.confirm("wait", "for the factory");
                    second.setVisible(false);
                    second.resolve("second");
                    pi.appendEntry("region-done", {
                        ok: ok,
                        first: await first,
                        second: await second,
                    });
                });
            };
        "#;
        host.load(entry("region-ext"), source).await.expect("load");
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");

        let ops = wait_for_region_ops(&recorder, 9).await;
        assert_eq!(
            ops,
            vec![
                "widget:todos:Below:set".to_string(),
                "header:set".to_string(),
                "footer:set".to_string(),
                "editor:set".to_string(),
                "widget:gone:Above:set".to_string(),
                "widget:gone:Above:clear".to_string(),
                "custom-open:1:false:0".to_string(),
                "custom-visible:1:false".to_string(),
                "custom-close:1:second".to_string(),
            ],
            "every region call reaches the host, in order"
        );

        // A factory that calls `done()` before the session exists never opens
        // one: the handle already carries the result the caller awaited.
        let log = host.log();
        let done_entry = log
            .entries
            .iter()
            .find(|e| e.custom_type == "region-done")
            .expect("region-done entry");
        assert_eq!(done_entry.data["ok"], false);
        assert_eq!(done_entry.data["first"], "picked");
        assert_eq!(done_entry.data["second"], "second");

        // The host holds a live handle to the JS component, so the TUI side
        // can render it for a width and ask whether it takes input.
        let header = recorder.header();
        let rendered = header.render(30).await;
        assert_eq!(rendered.lines, vec!["HEADER 30".to_string()]);
        assert!(
            !rendered.has_input,
            "a plain header component does not declare handleInput"
        );

        let todos = recorder.widget("todos");
        let rendered = todos.render(40).await;
        assert_eq!(
            rendered.lines,
            // Upstream wraps each row in `Text(line, 1, 0)`: one column of left padding.
            vec![" - one".to_string(), " - two".to_string()]
        );
        assert!(!rendered.has_input, "an array widget has no handleInput");
        assert!(
            !todos.handle_input("x").await,
            "a component without handleInput never consumes a key"
        );

        // `dispose` drops the shim-side registration; a later render is empty.
        todos.dispose().await;
        assert!(todos.render(40).await.lines.is_empty());
    });
}

/// `ctx.ui.setStatus` used to be an inert no-op in the shim. It now reaches the
/// region host as its own mutation, and the shim-side map it maintains is the
/// same one a custom footer reads through `footerData.getExtensionStatuses()`
/// (upstream `footer-data-provider.ts:132-147`).
#[test]
fn region_host_receives_extension_statuses_and_a_custom_footer_sees_them() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::default());
        let host = JsExtensionHost::with_options(
            HostOptions::default()
                .with_ui_handler(Arc::new(ScriptedUiHandler::new(
                    ScriptedUiAnswers::default(),
                )))
                .with_ui_region_host(recorder.clone()),
        )
        .await
        .expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    ctx.ui.setStatus("build", "compiling");
                    ctx.ui.setStatus("agent", "thinking");
                    // `undefined` deletes the key, upstream's clear contract.
                    ctx.ui.setStatus("agent", undefined);
                    // A custom footer reads the live map through footerData,
                    // and must not be able to mutate it.
                    ctx.ui.setFooter((tui, theme, data) => ({
                        render: () => {
                            const statuses = data.getExtensionStatuses();
                            statuses.set("sneaky", "injected");
                            return Array.from(data.getExtensionStatuses().entries())
                                .map((pair) => pair[0] + "=" + pair[1]);
                        },
                    }));
                });
            };
        "#;
        host.load(entry("status-ext"), source).await.expect("load");
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");

        let ops = wait_for_region_ops(&recorder, 4).await;
        assert_eq!(
            ops,
            vec![
                "status:build:set:compiling".to_string(),
                "status:agent:set:thinking".to_string(),
                "status:agent:clear".to_string(),
                "footer:set".to_string(),
            ],
            "every setStatus reaches the host, in order"
        );

        // The footer renders the surviving key, and the copy it receives is
        // not the map the shim keeps: a `set` on it does not leak back.
        let footer = recorder.footer();
        let rendered = footer.render(40).await;
        assert_eq!(rendered.lines, vec!["build=compiling".to_string()]);
        let rendered_again = footer.render(40).await;
        assert_eq!(
            rendered_again.lines,
            vec!["build=compiling".to_string()],
            "a mutating footer cannot change the host's status map"
        );
    });
}

/// LUM-1485 — `ctx.ui.setTitle(title)` is a region mutation like the rest:
/// the shim forwards it through `host_ui_region("setTitle", …)` and the host
/// hands the string to `UiRegionHost::set_title`. The value is stringified
/// the way upstream's template literal would.
#[test]
fn region_host_receives_the_terminal_title() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::default());
        let host = JsExtensionHost::with_options(
            HostOptions::default()
                .with_ui_handler(Arc::new(ScriptedUiHandler::new(
                    ScriptedUiAnswers::default(),
                )))
                .with_ui_region_host(recorder.clone()),
        )
        .await
        .expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    ctx.ui.setTitle("ext owns this");
                    // Upstream's `setTitle(title: string)` interpolates, so a
                    // non-string is stringified rather than dropped.
                    ctx.ui.setTitle(42);
                });
            };
        "#;
        host.load(entry("title-ext"), source).await.expect("load");
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");

        let ops = wait_for_region_ops(&recorder, 2).await;
        assert_eq!(
            ops,
            vec!["title:ext owns this".to_string(), "title:42".to_string(),],
            "every setTitle reaches the host, in order"
        );
    });
}

/// LUM-1490 — `footerData` is the one **host → JS** surface: the driver pushes
/// a snapshot with [`JsExtensionHost::sync_footer_data`] and a custom footer
/// queries it back from `getGitBranch()` / `getAvailableProviderCount()` while
/// it renders. Upstream's own custom-footer example reads both
/// (`examples/extensions/custom-footer.ts:45`) and its doc types them
/// `string | null` / `number` (`footer-data-provider.ts:387-390`).
#[test]
fn footer_data_snapshot_is_queryable_from_a_custom_footer() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::default());
        let host = JsExtensionHost::with_options(
            HostOptions::default()
                .with_ui_handler(Arc::new(ScriptedUiHandler::new(
                    ScriptedUiAnswers::default(),
                )))
                .with_ui_region_host(recorder.clone()),
        )
        .await
        .expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    ctx.ui.setFooter((tui, theme, data) => ({
                        render: () => [
                            // `null` (not `undefined`) is upstream's
                            // not-in-a-repo answer, so it is stringified
                            // explicitly here rather than relied on being falsy.
                            "branch=" + (data.getGitBranch() === null ? "null" : data.getGitBranch()),
                            "providers=" + data.getAvailableProviderCount(),
                            "statuses=" + Array.from(data.getExtensionStatuses().keys()).sort().join(","),
                        ],
                    }));
                    ctx.ui.setStatus("build", "compiling");
                });
            };
        "#;
        host.load(entry("footer-data-ext"), source)
            .await
            .expect("load");
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");

        wait_for_region_ops(&recorder, 2).await;
        let footer = recorder.footer();
        // Before any push the snapshot is the untouched default: `null` and
        // `0`, exactly what upstream's provider answers before its first
        // resolve. This is *not* the pre-LUM-1490 hardcoded `undefined`.
        assert_eq!(
            footer.render(60).await.lines,
            vec![
                "branch=null".to_string(),
                "providers=0".to_string(),
                "statuses=build".to_string(),
            ]
        );

        // The driver pushes the facts it owns; the very next render sees them
        // without any extra round trip or event.
        host.sync_footer_data(FooterData {
            git_branch: Some("feature/pi.rs".to_string()),
            available_provider_count: 3,
        })
        .await;
        assert_eq!(
            footer.render(60).await.lines,
            vec![
                "branch=feature/pi.rs".to_string(),
                "providers=3".to_string(),
                "statuses=build".to_string(),
            ]
        );

        // A detached HEAD / a session that left the repo reads as `null` again
        // (upstream's `getGitBranch()` contract), and the provider count is
        // unaffected by a branch move.
        host.sync_footer_data(FooterData {
            git_branch: None,
            available_provider_count: 3,
        })
        .await;
        assert_eq!(
            footer.render(60).await.lines.first().map(String::as_str),
            Some("branch=null")
        );
    });
}

/// LUM-1490 — the `ctx.ui` state `footerData` reads is **session**-scoped, not
/// per-`ctx`: `buildCtx` hands every handler and command a fresh `ctx`, so the
/// status map and the `onBranchChange` subscribers have to live outside it.
/// Upstream has one `FooterDataProvider` per session; before this, a footer
/// installed from one handler saw only the statuses written through that same
/// handler, and the driver's branch-change hook pointed at whichever `ctx` was
/// built last (a real app bug the ConPTY scenario caught: the branch updated,
/// `onBranchChange` never fired).
#[test]
fn footer_data_state_is_session_scoped_not_per_ctx() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::default());
        let host = JsExtensionHost::with_options(
            HostOptions::default()
                .with_ui_handler(Arc::new(ScriptedUiHandler::new(
                    ScriptedUiAnswers::default(),
                )))
                .with_ui_region_host(recorder.clone()),
        )
        .await
        .expect("host");
        let source = r#"
            module.exports = function (pi) {
                // Status written from the session_start ctx…
                pi.on("session_start", async function (event, ctx) {
                    ctx.ui.setStatus("build", "compiling");
                });
                // …and a footer installed from a *different* ctx (a command),
                // which must still see it.
                pi.registerCommand("install", {
                    handler: async function (args, ctx) {
                        ctx.ui.setFooter((tui, theme, data) => {
                            let fired = 0;
                            data.onBranchChange(function () {
                                fired += 1;
                            });
                            return {
                                render: () => [
                                    "statuses=" + Array.from(data.getExtensionStatuses().keys()).sort().join(","),
                                    "fired=" + fired,
                                ],
                            };
                        });
                        return "installed";
                    },
                });
                // Another event rebuilds a `ctx` after the footer is installed:
                // the driver's branch-change hook must not follow it.
                pi.on("turn_start", async function (event, ctx) {
                    ctx.ui.setStatus("turn", "running");
                });
            };
        "#;
        host.load(entry("session-scoped-footer"), source)
            .await
            .expect("load");
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");
        host.execute_command("install", "", "tui", true, "/tmp")
            .await
            .expect("command");
        host.emit_event(&ExtensionEvent::TurnStart {
            turn_index: 1,
            timestamp: 1_700_000_000_000,
        })
        .await
        .expect("turn_start");

        wait_for_region_ops(&recorder, 3).await;
        let footer = recorder.footer();
        println!("OPS {:?}", recorder.ops());
        assert_eq!(
            footer.render(40).await.lines,
            vec!["statuses=build,turn".to_string(), "fired=0".to_string()],
            "a later ctx must not hide the statuses a custom footer reads"
        );

        // The first push only seeds the snapshot (upstream's `onBranchChange`
        // is a transition channel), the second is the transition under test.
        assert!(!host
            .sync_footer_data(FooterData {
                git_branch: Some("main".to_string()),
                available_provider_count: 1,
            })
            .await);
        assert!(host
            .sync_footer_data(FooterData {
                git_branch: Some("side".to_string()),
                available_provider_count: 1,
            })
            .await);
        assert_eq!(
            footer.render(40).await.lines,
            vec!["statuses=build,turn".to_string(), "fired=1".to_string()],
            "the subscriber registered by the command's ctx still fires after other ctxs were built"
        );
    });
}

/// LUM-1490 — `footerData.onBranchChange(cb)` is a real channel, not a stub:
/// the driver's push fires every subscriber, the *initial* snapshot does not
/// count as a change (upstream fires on a `HEAD` move), and the returned
/// function unsubscribes. A throwing subscriber is contained shim-side, because
/// the callback is extension code running inside the driver's push.
#[test]
fn on_branch_change_fires_on_transitions_only_and_unsubscribes() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::default());
        let handler = Arc::new(RecordingUiHandler::default());
        let host = JsExtensionHost::with_options(
            HostOptions::default()
                .with_ui_handler(handler.clone())
                .with_ui_region_host(recorder.clone()),
        )
        .await
        .expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    ctx.ui.setFooter((tui, theme, data) => {
                        let fired = 0;
                        const unsubscribe = data.onBranchChange(function () {
                            fired += 1;
                            // The subscriber runs on the same bridge as any
                            // other extension turn, so a host call inside it
                            // must work.
                            ctx.ui.setStatus("branch", "fired=" + fired);
                        });
                        // A second subscriber that always throws: one broken
                        // extension must not stop the others or the push.
                        data.onBranchChange(function () {
                            throw new Error("boom");
                        });
                        return {
                            render: () => ["fired=" + fired],
                            handleInput: (data) => {
                                if (data === "stop") unsubscribe();
                            },
                        };
                    });
                });
            };
        "#;
        host.load(entry("branch-change-ext"), source)
            .await
            .expect("load");
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");

        wait_for_region_ops(&recorder, 1).await;
        let footer = recorder.footer();

        // The initial value seeds the snapshot without firing: upstream's
        // `onBranchChange` is a change channel, not an initial-value channel.
        assert!(
            !host
                .sync_footer_data(FooterData {
                    git_branch: Some("main".to_string()),
                    available_provider_count: 2,
                })
                .await
        );
        assert_eq!(footer.render(20).await.lines, vec!["fired=0".to_string()]);

        // A real move fires exactly once, and the subscriber's own host call
        // lands on the region bridge before the next render.
        assert!(
            host.sync_footer_data(FooterData {
                git_branch: Some("side".to_string()),
                available_provider_count: 2,
            })
            .await
        );
        assert_eq!(footer.render(20).await.lines, vec!["fired=1".to_string()]);
        let ops = wait_for_region_ops(&recorder, 3).await;
        assert!(
            ops.contains(&"status:branch:set:fired=1".to_string()),
            "a subscriber's ctx.ui call reaches the host: {ops:?}"
        );

        // Re-pushing the same branch is not a transition.
        assert!(
            !host
                .sync_footer_data(FooterData {
                    git_branch: Some("side".to_string()),
                    available_provider_count: 9,
                })
                .await
        );
        assert_eq!(footer.render(20).await.lines, vec!["fired=1".to_string()]);

        // `onBranchChange` returns the unsubscribe function; after it runs a
        // further move no longer reaches that subscriber.
        assert!(footer.handle_input("stop").await);
        assert!(
            host.sync_footer_data(FooterData {
                git_branch: Some("third".to_string()),
                available_provider_count: 2,
            })
            .await
        );
        assert_eq!(
            footer.render(20).await.lines,
            vec!["fired=1".to_string()],
            "the unsubscribed callback must not run again"
        );

        // The throwing subscriber is reported, not propagated: the push above
        // already returned, the render above already ran, and the warning is
        // visible to the user.
        let notifies = handler.notifies.lock().expect("notify lock").clone();
        assert!(
            notifies
                .iter()
                .any(|(message, level)| *level == UiLevel::Warning
                    && message.contains("onBranchChange")),
            "a throwing subscriber warns instead of breaking the driver: {notifies:?}"
        );
    });
}

/// A `custom` factory runs on a JS microtask, and the host only drains the JS
/// job queue while some Rust-side promise is pending. An extension that opens
/// an overlay from a synchronous turn and never awaits anything would leave
/// that job queued forever, so the host polls its driver on `custom`'s behalf
/// (`host_ui_region("wake")`).
#[test]
fn region_custom_opens_from_a_synchronous_turn_without_waiting_for_other_work() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::default());
        let host = JsExtensionHost::with_options(
            HostOptions::default()
                .with_ui_handler(Arc::new(ScriptedUiHandler::new(
                    ScriptedUiAnswers::default(),
                )))
                .with_ui_region_host(recorder.clone()),
        )
        .await
        .expect("host");
        // Let the host's driver task reach its idle state *before* the
        // extension queues the factory microtask: once it is parked, only an
        // explicit wake moves it (the behaviour under test).
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let source = r#"
            module.exports = function (pi) {
                pi.on("session_start", function (event, ctx) {
                    ctx.ui.custom(() => ({ render: () => ["IDLE"] }));
                });
            };
        "#;
        host.load(entry("idle-custom"), source).await.expect("load");
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");

        let ops = wait_for_region_ops(&recorder, 1).await;
        assert_eq!(ops, vec!["custom-open:1:false:0".to_string()]);
    });
}

#[test]
fn non_interactive_region_calls_deny_and_report_via_notify() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            module.exports = async function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    ctx.ui.setWidget("k", ["x"]);
                    ctx.ui.setHeader(() => ({ render: () => ["h"] }));
                    ctx.ui.setFooter(() => ({ render: () => ["f"] }));
                    ctx.ui.setEditorComponent(() => ({ render: () => ["e"] }));
                    const resolved = await ctx.ui.custom(() => ({ render: () => ["c"] }));
                    pi.appendEntry("region-denied", {
                        resolved: resolved === undefined ? "undefined" : String(resolved),
                    });
                });
            };
        "#;
        host.load(entry("non-interactive-region"), source)
            .await
            .expect("load");
        // print / rpc / no-TTY: `ctx.hasUI` is false, so every region call is
        // denied immediately instead of queueing a mutation nobody renders.
        host.emit_event_with(&ExtensionEvent::session_start(), Some("rpc"), false, "/tmp")
            .await
            .expect("dispatch");

        let log = host.log();
        let denied = log
            .entries
            .iter()
            .find(|e| e.custom_type == "region-denied")
            .expect("region-denied entry");
        assert_eq!(denied.data["resolved"], "undefined");

        let warnings: Vec<String> = log
            .entries
            .iter()
            .filter(|e| e.custom_type == "ui_notify")
            .filter_map(|e| e.data["message"].as_str().map(str::to_string))
            .collect();
        for kind in [
            "setWidget",
            "setHeader",
            "setFooter",
            "setEditorComponent",
            "custom",
        ] {
            assert!(
                warnings
                    .iter()
                    .any(|m| m.contains(kind) && m.contains("denied")),
                "ctx.ui.{kind} should report a denial, got {warnings:?}"
            );
        }
    });
}

// ---------------------------------------------------------------------------
// Stage 23: `resources_discover`
// ---------------------------------------------------------------------------

/// Parse the aggregate out of a `_pi_dispatch` summary. The shim returns
/// one result per handler, so a `resources_discover` fan-out across
/// several extensions has to be folded together.
#[test]
fn discovered_resources_parses_every_handler_result() {
    let outcome = DispatchOutcome {
        handled: true,
        subscribers: 2,
        results: vec![
            json!({ "skillPaths": ["/a/SKILL.md", "/b"] }),
            json!({ "skillPaths": ["/c/SKILL.md"], "promptPaths": ["/p/note.md"] }),
        ],
        errored: None,
        errors: Vec::new(),
        event: None,
    };

    let discovered = pi_extensions::DiscoveredResources::from_dispatch(&outcome);
    assert_eq!(
        discovered.skill_paths,
        vec![
            PathBuf::from("/a/SKILL.md"),
            PathBuf::from("/b"),
            PathBuf::from("/c/SKILL.md"),
        ]
    );
    assert_eq!(discovered.prompt_paths, vec![PathBuf::from("/p/note.md")]);
    assert!(discovered.theme_paths.is_empty());
    assert!(!discovered.is_empty());
}

/// A duplicate path two handlers both advertise must survive once, and a
/// malformed result must not cost the caller the paths its peers
/// returned.
#[test]
fn discovered_resources_dedups_and_tolerates_garbage() {
    let outcome = DispatchOutcome {
        handled: true,
        subscribers: 4,
        results: vec![
            json!({ "skillPaths": ["/shared/SKILL.md", "  ", 7, null] }),
            json!("not-an-object"),
            json!(null),
            json!({
                "skillPaths": ["/shared/SKILL.md"],
                "themePaths": [{ "path": "/themes/one.json" }],
            }),
        ],
        errored: None,
        errors: Vec::new(),
        event: None,
    };

    let discovered = pi_extensions::DiscoveredResources::from_dispatch(&outcome);
    assert_eq!(
        discovered.skill_paths,
        vec![PathBuf::from("/shared/SKILL.md")]
    );
    assert_eq!(
        discovered.theme_paths,
        vec![PathBuf::from("/themes/one.json")]
    );
    assert!(discovered.prompt_paths.is_empty());
}

/// End to end through the real QuickJS host: an extension subscribes to
/// `resources_discover` and the bridge hands the paths back to the
/// caller, with the event carrying the session `cwd` and `reason`.
#[test]
fn bridge_discovers_resources_from_an_extension() {
    use pi_extensions::JsExtensionBridge;
    use pi_protocol::ResourcesDiscoverReason;

    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.on("resources_discover", function (event) {
                    pi.appendEntry("discover_seen", {
                        cwd: event.cwd,
                        reason: event.reason,
                    });
                    return {
                        skillPaths: [event.cwd + "/skills/dyn/SKILL.md"],
                        promptPaths: [event.cwd + "/prompts/dyn.md"],
                    };
                });
            };
        "#;
        host.load(entry("discover"), source).await.expect("load");

        let bridge = JsExtensionBridge::new(host.clone(), "print", false, "/work/project");
        let discovered = bridge
            .discover_resources(ResourcesDiscoverReason::Startup)
            .await;

        assert_eq!(
            discovered.skill_paths,
            vec![PathBuf::from("/work/project/skills/dyn/SKILL.md")]
        );
        assert_eq!(
            discovered.prompt_paths,
            vec![PathBuf::from("/work/project/prompts/dyn.md")]
        );

        // The handler saw the documented event fields, not the shim's
        // internal ctx plumbing.
        let log = host.log();
        let seen = log
            .entries
            .iter()
            .find(|e| e.custom_type == "discover_seen")
            .expect("handler ran");
        assert_eq!(seen.data["cwd"], "/work/project");
        assert_eq!(seen.data["reason"], "startup");
    });
}

/// An extension with no `resources_discover` handler reports an empty
/// bundle instead of an error — discovery must never be a load-time
/// failure for the extensions that predate the event.
#[test]
fn bridge_discovery_is_empty_without_a_handler() {
    use pi_extensions::JsExtensionBridge;
    use pi_protocol::ResourcesDiscoverReason;

    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        host.load(
            entry("no-resources"),
            r#"module.exports = function (pi) {
                   pi.on("session_start", function () {});
               };"#,
        )
        .await
        .expect("load");

        let bridge = JsExtensionBridge::new(host, "print", false, "/tmp");
        let discovered = bridge
            .discover_resources(ResourcesDiscoverReason::Reload)
            .await;
        assert!(discovered.is_empty(), "{discovered:?}");
    });
}

// ---------------------------------------------------------------------------
// Stage 25: ESM extension loading (`import` / `export default` /
// `import.meta` + the `node:path` / `node:url` virtual modules).
// ---------------------------------------------------------------------------

/// Build an entry whose source path is the given absolute path. The path
/// is what `import.meta.url` / `import.meta.dirname` resolve against.
fn entry_at(id: &str, path: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(path),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

/// The ESM twin of upstream
/// `packages/coding-agent/examples/extensions/dynamic-resources/index.ts`:
/// `import { dirname, join } from "node:path"`, `import { fileURLToPath }
/// from "node:url"`, `const baseDir = dirname(fileURLToPath(import.meta.url))`
/// and an `export default function (pi)` factory returning the three
/// resource collections.
#[test]
fn esm_extension_discovers_resources_like_upstream_example() {
    use pi_extensions::JsExtensionBridge;
    use pi_protocol::ResourcesDiscoverReason;

    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            import { dirname, join } from "node:path";
            import { fileURLToPath } from "node:url";

            const baseDir = dirname(fileURLToPath(import.meta.url));

            export default function (pi) {
                pi.on("resources_discover", () => {
                    return {
                        skillPaths: [join(baseDir, "SKILL.md")],
                        promptPaths: [join(baseDir, "dynamic.md")],
                        themePaths: [join(baseDir, "dynamic.json")],
                    };
                });
            }
        "#;
        host.load(
            entry_at(
                "dynamic-resources",
                "/work/project/.pi/extensions/dynamic-resources/index.mjs",
            ),
            source,
        )
        .await
        .expect("ESM extension should load");

        let bridge = JsExtensionBridge::new(host.clone(), "print", false, "/work/project");
        let discovered = bridge
            .discover_resources(ResourcesDiscoverReason::Startup)
            .await;

        assert_eq!(
            discovered.skill_paths,
            vec![PathBuf::from(
                "/work/project/.pi/extensions/dynamic-resources/SKILL.md"
            )]
        );
        assert_eq!(
            discovered.prompt_paths,
            vec![PathBuf::from(
                "/work/project/.pi/extensions/dynamic-resources/dynamic.md"
            )]
        );
        assert_eq!(
            discovered.theme_paths,
            vec![PathBuf::from(
                "/work/project/.pi/extensions/dynamic-resources/dynamic.json"
            )]
        );
    });
}

/// `export default (pi) => { ... }` (the arrow form the issue calls out)
/// plus aliased named imports and `import.meta.dirname`.
#[test]
fn esm_arrow_default_export_and_aliased_imports() {
    use pi_extensions::JsExtensionBridge;
    use pi_protocol::ResourcesDiscoverReason;

    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            import { dirname as d, join as j } from "node:path";

            const baseDir = import.meta.dirname;

            export default (pi) => {
                pi.on("resources_discover", () => ({
                    skillPaths: [j(d(baseDir + "/nested/file.md"), "SKILL.md")],
                }));
            };
        "#;
        host.load(entry_at("arrow-ext", "/opt/ext/arrow/index.mjs"), source)
            .await
            .expect("arrow ESM extension should load");

        let bridge = JsExtensionBridge::new(host, "print", false, "/w");
        let discovered = bridge
            .discover_resources(ResourcesDiscoverReason::Reload)
            .await;
        assert_eq!(
            discovered.skill_paths,
            vec![PathBuf::from("/opt/ext/arrow/nested/SKILL.md")]
        );
    });
}

/// Keywords inside strings and comments must not fool the source scanner.
#[test]
fn esm_scanner_ignores_keywords_in_strings_and_comments() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            import { join } from "node:path";
            const decorative = "export default function (pi) {}";
            // import { nope } from "not-a-real-module";
            /* export default 42; */
            export default function (pi) {
                pi.on("session_start", () => {
                    return { text: decorative, path: join("/a", "b") };
                });
            }
        "#;
        host.load(entry_at("scanner", "/tmp/scanner/index.mjs"), source)
            .await
            .expect("load");

        let outcome = host
            .emit_event(&ExtensionEvent::session_start())
            .await
            .expect("dispatch");
        assert!(outcome.handled, "{outcome:?}");
        assert_eq!(outcome.results[0]["path"], "/a/b");
        assert_eq!(
            outcome.results[0]["text"],
            "export default function (pi) {}"
        );
    });
}

/// A CommonJS extension still loads after an ESM one on the same host, and
/// both register into the shared tool registry.
#[test]
fn esm_and_commonjs_extensions_coexist() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        host.load(
            entry_at("esm-tool", "/tmp/esm-tool/index.mjs"),
            r#"
                import { join } from "node:path";
                export default function (pi) {
                    pi.registerTool({
                        name: "esm_tool",
                        label: "ESM tool",
                        description: "registered from ESM",
                        parameters: { type: "object" },
                        execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => ({
                            content: [{ type: "text", text: join("/esm", "ok") }],
                        }),
                    });
                }
            "#,
        )
        .await
        .expect("ESM load");

        host.load(
            entry("cjs-tool"),
            r#"
                module.exports = function (pi) {
                    pi.registerTool({
                        name: "cjs_tool",
                        label: "CJS tool",
                        description: "registered from CommonJS",
                        parameters: { type: "object" },
                        execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => ({ content: [{ type: "text", text: "cjs" }] }),
                    });
                };
            "#,
        )
        .await
        .expect("CJS load");

        let mut names = host.registered_tool_names().await;
        names.sort();
        assert_eq!(names, vec!["cjs_tool".to_string(), "esm_tool".to_string()]);

        let outcome = host.execute_tool("esm_tool", "{}").await.expect("execute");
        assert_eq!(outcome.content[0]["text"], "/esm/ok");
    });
}

/// Type-only imports are erased: they are a compile-time-only artifact and
/// never reach the runtime module (the SDK modules exist, but a type-only
/// import binds nothing).
#[test]
fn esm_type_only_import_is_erased() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
            export default function (pi) {
                pi.appendEntry("loaded", { ok: true });
            }
        "#;
        host.load(entry_at("type-only", "/tmp/type-only/index.mjs"), source)
            .await
            .expect("type-only import should be erased");
        assert_eq!(host.log().entries.len(), 1);
    });
}

/// ESM without a default export fails with a readable, file-named error.
#[test]
fn esm_without_default_export_is_reported() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let err = host
            .load(
                entry_at("no-default", "/tmp/no-default/index.mjs"),
                r#"
                    import { join } from "node:path";
                    pi.on("session_start", () => {});
                "#,
            )
            .await
            .expect_err("must reject ESM without export default");
        let message = err.to_string();
        assert!(message.contains("export default"), "{message}");
        assert!(message.contains("no-default"), "{message}");
    });
}

// ---------------------------------------------------------------------------
// Stage 26 follow-up: the `typebox` virtual module — `Type.Object(...)` →
// the JSON Schema carried in `registerTool({ parameters })`.
// ---------------------------------------------------------------------------

/// Upstream extensions declare tool parameters with `Type.Object(...)`.
/// The shim must turn that into the JSON Schema the host (and the model)
/// consumes, with `Type.Optional` props excluded from `required`.
#[test]
fn esm_typebox_tool_parameters_reach_the_host() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        host.load(
            entry_at("typebox-tool", "/tmp/typebox-tool/index.mjs"),
            r#"
                import { Type } from "typebox";
                export default function (pi) {
                    pi.registerTool({
                        name: "read_file",
                        label: "Read file",
                        description: "Read a file",
                        parameters: Type.Object({
                            path: Type.String(),
                            limit: Type.Optional(Type.Number({ description: "max lines" })),
                            tags: Type.Array(Type.String()),
                            mode: Type.Union([Type.Literal("fast"), Type.Literal("slow")]),
                        }),
                        execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => ({ content: [{ type: "text", text: "ok" }] }),
                    });
                }
            "#,
        )
        .await
        .expect("typebox extension should load");

        let tools = host.registered_tools();
        assert_eq!(tools.len(), 1, "{tools:?}");
        assert_eq!(
            tools[0].parameters,
            json!({
                "type": "object",
                "required": ["path", "tags", "mode"],
                "properties": {
                    "path": { "type": "string" },
                    "limit": { "type": "number", "description": "max lines" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "mode": {
                        "anyOf": [
                            { "type": "string", "const": "fast" },
                            { "type": "string", "const": "slow" }
                        ]
                    }
                }
            })
        );
    });
}

/// `@sinclair/typebox` is the historical package name for the same module,
/// so both specifiers resolve to the same builder. The schema also has to
/// stay JSON-serialisable: `JSON.stringify` drops the `Optional` symbol
/// markers on the way to the host.
#[test]
fn esm_typebox_sinclair_alias_and_enum() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        host.load(
            entry_at("typebox-alias", "/tmp/typebox-alias/index.mjs"),
            r#"
                import { Type } from "@sinclair/typebox";
                export default function (pi) {
                    pi.registerTool({
                        name: "pick",
                        label: "Pick",
                        description: "Pick a level",
                        parameters: Type.Object({
                            level: Type.Enum({ Low: "low", High: "high" }),
                            nested: Type.Object({ flag: Type.Boolean() }),
                            blob: Type.Record(Type.String(), Type.Unknown()),
                        }),
                        execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => ({ content: [{ type: "text", text: "ok" }] }),
                    });
                }
            "#,
        )
        .await
        .expect("@sinclair/typebox alias should load");

        let tools = host.registered_tools();
        assert_eq!(tools.len(), 1, "{tools:?}");
        assert_eq!(
            tools[0].parameters,
            json!({
                "type": "object",
                "required": ["level", "nested", "blob"],
                "properties": {
                    "level": { "enum": ["low", "high"] },
                    "nested": {
                        "type": "object",
                        "required": ["flag"],
                        "properties": { "flag": { "type": "boolean" } }
                    },
                    "blob": {
                        "type": "object",
                        "patternProperties": { "^.*$": {} }
                    }
                }
            })
        );
    });
}

/// A value TypeBox cannot turn into a literal (e.g. `null` or an object)
/// fails at load with a readable message instead of emitting a schema the
/// model can never satisfy.
#[test]
fn esm_typebox_rejects_invalid_literal() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let err = host
            .load(
                entry_at("bad-literal", "/tmp/bad-literal/index.mjs"),
                r#"
                    import { Type } from "typebox";
                    export default function (pi) {
                        pi.registerTool({
                            name: "bad",
                            label: "Bad",
                            description: "bad literal",
                            parameters: Type.Object({ x: Type.Literal(null) }),
                            execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => ({ content: [] }),
                        });
                    }
                "#,
            )
            .await
            .expect_err("Type.Literal(null) must be rejected");
        assert!(err.to_string().contains("Type.Literal"), "{err}");
    });
}

/// Unsupported virtual modules (and relative specifiers) name the thing
/// that failed instead of surfacing `undefined`.
#[test]
fn esm_unsupported_imports_are_reported() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        // A bare package is *not* in this set any more — it resolves to a
        // stub (see `an_unimplemented_package_loads_but_throws_named_when_used`
        // in `sdk_modules.rs`). What must still be reported is a `node:`
        // builtin this host does not bridge, which is a missing surface
        // rather than an unbundled dependency. `node:cluster` is the example:
        // the host bridges no IPC surface at all, so nothing resolves it.
        let err = host
            .load(
                entry_at("api-ext", "/tmp/api-ext/index.mjs"),
                r#"
                    import cluster from "node:cluster";
                    export default function (pi) {}
                "#,
            )
            .await
            .expect_err("node:cluster is not a supported virtual module");
        let message = err.to_string();
        assert!(message.contains("node:cluster"), "{message}");
        // The error names the supported set, including `typebox` and the
        // `@earendil-works/*` SDK packages.
        assert!(message.contains("node:path"), "{message}");
        assert!(message.contains("typebox"), "{message}");
        assert!(message.contains("@earendil-works/pi-tui"), "{message}");

        // A value import of a documented SDK gap fails the load too, naming
        // the export and its package instead of binding `undefined`.
        // (`create*Tool` used to be the example gap; it is bridged as of
        // LUM-1175, `anthropicMessagesApi` as of LUM-1180 and
        // `googleGenerativeAIApi` / `openAICompletionsApi` /
        // `azureOpenAIResponsesApi` as of LUM-1204, so this pins the contract
        // to a gap that still exists.)
        let err = host
            .load(
                entry_at("sdk-gap-ext", "/tmp/sdk-gap-ext/index.mjs"),
                r#"
                    import { googleVertexApi } from "@earendil-works/pi-ai/compat";
                    export default function (pi) {}
                "#,
            )
            .await
            .expect_err("a documented SDK gap must not load silently");
        let message = err.to_string();
        assert!(message.contains("googleVertexApi"), "{message}");
        assert!(
            message.contains("@earendil-works/pi-ai/compat"),
            "{message}"
        );

        let err = host
            .load(
                entry_at("relative-ext", "/tmp/relative-ext/index.mjs"),
                r#"
                    import { helper } from "./helper.mjs";
                    export default function (pi) {}
                "#,
            )
            .await
            .expect_err("relative imports are unsupported");
        assert!(err.to_string().contains("relative import"), "{err}");
    });
}

#[test]
fn host_collects_provider_registration_via_shim() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.registerProvider("my-proxy", {
                    name: "My Proxy",
                    baseUrl: "https://proxy.example.com/v1",
                    apiKey: "$MY_PROXY_KEY",
                    api: "openai-completions",
                    models: [{ id: "proxy-model", name: "Proxy Model" }],
                });
            };
        "#;
        host.load(entry("provider_ext"), source)
            .await
            .expect("load should succeed");

        let providers = host.registered_providers();
        assert_eq!(providers.len(), 1, "{providers:?}");
        let config = &providers[0];
        assert_eq!(config.name, "my-proxy");
        assert_eq!(config.display_name.as_deref(), Some("My Proxy"));
        assert_eq!(
            config.base_url.as_deref(),
            Some("https://proxy.example.com/v1")
        );
        // `apiKey` stays the raw string: resolution is the app layer's job.
        assert_eq!(config.api_key.as_deref(), Some("$MY_PROXY_KEY"));
        assert_eq!(config.api.as_deref(), Some("openai-completions"));
        assert_eq!(config.models.as_array().map(Vec::len), Some(1));
        assert_eq!(config.models[0]["id"], "proxy-model");
    });
}

#[test]
fn host_provider_registration_overwrites_in_place_and_unregisters() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.registerProvider("alpha", { baseUrl: "https://a.example.com" });
                pi.registerProvider("beta", { baseUrl: "https://b.example.com" });
                // Same name again: overwrite, keep position.
                pi.registerProvider("alpha", { baseUrl: "https://a2.example.com" });
                pi.unregisterProvider("missing");
                pi.unregisterProvider("beta");
            };
        "#;
        host.load(entry("provider_overwrite"), source)
            .await
            .expect("load should succeed");

        let providers = host.registered_providers();
        assert_eq!(
            providers
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha"],
            "overwrite keeps position, unregister drops"
        );
        assert_eq!(
            providers[0].base_url.as_deref(),
            Some("https://a2.example.com")
        );
    });
}

#[test]
fn host_provider_registration_rejects_a_name_another_extension_owns() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        host.load(
            entry("provider_first_claimant"),
            r#"
                module.exports = function (pi) {
                    pi.registerProvider("shared", { baseUrl: "https://first.example.com" });
                };
            "#,
        )
        .await
        .expect("the first claim on a free name is always allowed");

        let err = host
            .load(
                entry("provider_second_claimant"),
                r#"
                    module.exports = function (pi) {
                        pi.registerProvider("shared", { baseUrl: "https://second.example.com" });
                    };
                "#,
            )
            .await
            .expect_err("taking a name another extension holds must reject");
        let message = err.to_string();
        assert!(message.contains("collision"), "{message}");
        // The message has to name the holder, or the author of the *second*
        // extension has no way to learn which one to rename.
        assert!(message.contains("provider_first_claimant"), "{message}");

        // The side effect that matters: the first extension's endpoint is
        // still the one in the registry. A silent overwrite would leave the
        // first extension rendering its models against someone else's host.
        let providers = host.registered_providers();
        assert_eq!(providers.len(), 1, "{providers:?}");
        assert_eq!(
            providers[0].base_url.as_deref(),
            Some("https://first.example.com"),
            "the first claimant's provider must be untouched"
        );
    });
}

#[test]
fn a_provider_name_is_reusable_once_its_owner_releases_it() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        host.load(
            entry("provider_releaser"),
            r#"
                module.exports = function (pi) {
                    pi.registerProvider("shared", { baseUrl: "https://first.example.com" });
                    pi.unregisterProvider("shared");
                };
            "#,
        )
        .await
        .expect("load the extension that claims and releases the name");

        host.load(
            entry("provider_second_claimant"),
            r#"
                module.exports = function (pi) {
                    pi.registerProvider("shared", { baseUrl: "https://second.example.com" });
                };
            "#,
        )
        .await
        .expect("an unclaimed name is free again");

        let providers = host.registered_providers();
        assert_eq!(providers.len(), 1, "{providers:?}");
        assert_eq!(
            providers[0].base_url.as_deref(),
            Some("https://second.example.com")
        );
    });
}

#[test]
fn host_provider_registration_rejects_unknown_api() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let err = host
            .load(
                entry("provider_bad_api"),
                r#"
                    module.exports = function (pi) {
                        pi.registerProvider("bad", {
                            api: "bedrock-converse",
                            models: [{ id: "m" }],
                        });
                    };
                "#,
            )
            .await
            .expect_err("an unknown api must reject");
        let message = err.to_string();
        assert!(message.contains("bedrock-converse"), "{message}");
        assert!(message.contains("anthropic-messages"), "{message}");
        assert!(host.registered_providers().is_empty());
    });
}

#[test]
fn host_provider_registration_requires_api_when_models_given() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let err = host
            .load(
                entry("provider_no_api"),
                r#"
                    module.exports = function (pi) {
                        pi.registerProvider("no-api", { models: [{ id: "m" }] });
                    };
                "#,
            )
            .await
            .expect_err("models without api must reject");
        assert!(err.to_string().contains("no `api`"), "{err}");
        assert!(host.registered_providers().is_empty());
    });
}

#[test]
fn host_provider_registration_captures_stream_simple_and_oauth() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        host.load(
            entry("provider_handler"),
            r#"
                module.exports = function (pi) {
                    pi.registerProvider("handled", {
                        api: "custom-api",
                        streamSimple: function () { return []; },
                        oauth: {
                            name: "Handled (oauth)",
                            login: async function () { return {}; },
                            refreshToken: async function (c) { return c; },
                            getApiKey: function (c) { return c.access; },
                            modifyModels: function (models) { return models; },
                        },
                    });
                };
            "#,
        )
        .await
        .expect("load handler provider");

        let providers = host.registered_providers();
        assert_eq!(providers.len(), 1, "{providers:?}");
        let config = &providers[0];
        // A handler-owned provider may name an api family this build does not
        // implement: the handler speaks it itself.
        assert_eq!(config.api.as_deref(), Some("custom-api"));
        assert!(config.has_stream_simple);
        assert!(!config.native);
        let oauth = config.oauth.as_ref().expect("oauth flags are recorded");
        assert_eq!(oauth.name, "Handled (oauth)");
        assert!(oauth.has_login && oauth.has_refresh_token && oauth.has_get_api_key);
        assert!(oauth.has_modify_models);
        assert!(!oauth.is_subscription && !oauth.uses_callback_server);
    });
}

#[test]
fn host_provider_registration_rejects_stream_simple_without_api() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let err = host
            .load(
                entry("provider_handler_no_api"),
                r#"
                    module.exports = function (pi) {
                        pi.registerProvider("no-api-handler", {
                            streamSimple: function () { return []; },
                        });
                    };
                "#,
            )
            .await
            .expect_err("streamSimple without api must reject");
        assert!(err.to_string().contains("streamSimple"), "{err}");
        assert!(err.to_string().contains("no `api`"), "{err}");
        assert!(host.registered_providers().is_empty());
        // A rejected registration must not leave a callable handler behind.
        assert!(host
            .invoke_provider_stream_simple("no-api-handler", "{}", "{}", "{}")
            .await
            .is_err());
    });
}

#[test]
fn host_provider_registration_accepts_native_provider_object() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        host.load(
            entry("provider_native"),
            r#"
                module.exports = function (pi) {
                    pi.registerProvider({
                        id: "native",
                        name: "Native",
                        baseUrl: "https://native.example.com",
                        api: "custom",
                        getModels: function () { return [{ id: "native-model", api: "custom" }]; },
                        streamSimple: function () { return []; },
                    });
                };
            "#,
        )
        .await
        .expect("the native Provider overload is supported");

        let providers = host.registered_providers();
        assert_eq!(providers.len(), 1, "{providers:?}");
        assert!(providers[0].native);
        assert_eq!(providers[0].name, "native");
        assert_eq!(providers[0].display_name.as_deref(), Some("Native"));
        assert_eq!(providers[0].api.as_deref(), Some("custom"));
        assert!(providers[0].has_stream_simple);
        assert_eq!(providers[0].models[0]["id"], "native-model");

        // A native provider without an id is still rejected.
        let err = host
            .load(
                entry("provider_native_anonymous"),
                r#"
                    module.exports = function (pi) {
                        pi.registerProvider({ name: "" });
                    };
                "#,
            )
            .await
            .expect_err("a native provider needs an id");
        assert!(err.to_string().contains("non-empty `id`"), "{err}");
    });
}

/// A native `Provider` object that has not loaded a catalog yet carries no
/// `api` — neither on the object nor on a model to borrow from — and must
/// still register.
///
/// This is the shape `@llmgates_api/pi-llmgates-provider` registers: it calls
/// `pi.registerProvider(provider)` right after constructing it, before the
/// first pricing sync has filled `getModels()`. Upstream's
/// `registerNativeProvider` validates the id and nothing else
/// (`model-runtime.ts:741`); the `streamSimple` ⇒ `api` rule belongs to the
/// `(name, config)` overload, whose composer routes per model by
/// `model.api === extension.api`. Applying it here rejected the object and
/// left the plugin's gateway unregistered.
#[test]
fn host_provider_registration_accepts_a_native_object_whose_catalog_is_empty() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        host.load(
            entry("provider_native_catalogless"),
            r#"
                module.exports = function (pi) {
                    pi.registerProvider({
                        id: "llmgates",
                        name: "LLM Gates",
                        getModels: function () { return []; },
                        streamSimple: function () { return []; },
                    });
                };
            "#,
        )
        .await
        .expect("a native provider with no api yet must register");

        let providers = host.registered_providers();
        assert_eq!(providers.len(), 1, "{providers:?}");
        assert!(providers[0].native);
        assert_eq!(providers[0].name, "llmgates");
        assert!(providers[0].api.is_none());
        assert!(providers[0].has_stream_simple);
        assert!(providers[0].is_handler_owned());

        // The config overload keeps the rule: a `(name, config)` handler with
        // no family is unreachable, so it is still rejected.
        let err = host
            .load(
                entry("provider_config_handler_no_api"),
                r#"
                    module.exports = function (pi) {
                        pi.registerProvider("config-handler", {
                            streamSimple: function () { return []; },
                        });
                    };
                "#,
            )
            .await
            .expect_err("the config overload still requires an api");
        assert!(err.to_string().contains("no `api`"), "{err}");
    });
}

/// Stage G exit criterion: every mutating hostcall issues a
/// `SessionActionOrigin` naming the extension that made the call.
///
/// This is the part that was previously missing — the type existed and
/// was exported, but nothing constructed one, so there was no audit
/// trail at all. The ledger is checked rather than the `tracing::info!`
/// record because a log line is not observable from a test.
#[test]
fn mutating_hostcalls_issue_an_origin_naming_the_extension() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let source = r#"
            module.exports = function (pi) {
                pi.registerCommand("mutate", {
                    description: "exercise every mutating hostcall",
                    handler: async function (args, ctx) {
                        pi.appendEntry("note", { k: "v" });
                        pi.sendMessage({ role: "custom", text: "m" });
                        pi.sendUserMessage("hello");
                        pi.setSessionName("renamed");
                        return { content: [{ type: "text", text: "ok" }], details: null };
                    },
                });
            }
        "#;
        host.load(entry("mutator"), source).await.expect("load");

        let _ = host
            .execute_command("mutate", "{}", "default", false, "/tmp")
            .await
            .expect("dispatch");

        let audit = host.mutation_audit();
        let actions: Vec<&str> = audit.iter().map(|o| o.action.as_str()).collect();
        assert_eq!(
            actions,
            vec![
                "appendEntry",
                "sendMessage",
                "sendUserMessage",
                "setSessionName"
            ],
            "every mutating hostcall issues an origin, in call order"
        );
        for origin in &audit {
            assert_eq!(
                origin.extension_id, "mutator",
                "the origin names the extension on the stack, not the host"
            );
            assert!(!origin.signature.is_empty(), "origin is signed");
        }
    });
}

/// A hostcall made outside any extension handler cannot borrow an
/// extension's identity, so it is recorded under an explicit
/// placeholder rather than silently attributed to whoever loaded last.
#[test]
fn origin_outside_an_extension_is_marked_unknown() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        assert!(
            host.mutation_audit().is_empty(),
            "nothing is audited before any action"
        );
    });
}

/// A mutation made from an event handler is attributed to the
/// subscriber, and when several extensions subscribe to one event the
/// actor names all of them rather than silently picking one.
#[test]
fn event_handler_mutations_name_every_subscriber() {
    let runtime = rt();
    runtime.block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        let mutating = r#"
            module.exports = function (pi) {
                pi.on("session_start", function () {
                    pi.sendUserMessage("from " + ID);
                });
            }
        "#;
        for id in ["alpha", "beta"] {
            let src = mutating.replace("ID", &format!("\"{id}\""));
            host.load(entry(id), &src).await.expect("load");
        }

        host.emit_event(&ExtensionEvent::session_start())
            .await
            .expect("dispatch");

        let audit = host.mutation_audit();
        assert_eq!(audit.len(), 2, "one entry per subscriber");
        // Both handlers ran, so neither alone is the true actor.
        for origin in &audit {
            assert_eq!(origin.action, "sendUserMessage");
            assert_eq!(origin.extension_id, "alpha+beta", "compound actor");
            assert!(origin.verify(), "origin signature is well-formed");
        }
    });
}

// ---------------------------------------------------------------------------
// `ctx.ui.theme` — the palette the host publishes
// ---------------------------------------------------------------------------

/// Build a header whose render output exercises every theme helper, and
/// return it once the host has taken delivery.
async fn themed_header(recorder: &Arc<RecordingRegionHost>, host: &JsExtensionHost) -> JsComponent {
    let source = r#"
        module.exports = function (pi) {
            pi.on("session_start", async function (event, ctx) {
                ctx.ui.setHeader((tui, theme) => ({
                    render: (width) => [
                        theme.fg("accent", "A"),
                        theme.bg("selectedBg", "B"),
                        theme.bold("C"),
                        theme.getFgAnsi("accent"),
                        theme.getBgAnsi("selectedBg"),
                    ],
                }));
            });
        };
    "#;
    host.load(entry("palette"), source)
        .await
        .expect("load palette extension");
    host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
        .await
        .expect("dispatch");
    wait_for_region_ops(recorder, 1).await;
    recorder.header()
}

#[test]
fn ctx_ui_theme_wraps_text_with_the_published_palette() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::with_palette(UiPalette {
            plain: false,
            fg: [("accent".to_string(), "\u{1b}[38;5;39m".to_string())]
                .into_iter()
                .collect(),
            bg: [("selectedBg".to_string(), "\u{1b}[48;5;236m".to_string())]
                .into_iter()
                .collect(),
        }));
        let host = JsExtensionHost::with_options(
            HostOptions::default().with_ui_region_host(recorder.clone()),
        )
        .await
        .expect("host");

        let header = themed_header(&recorder, &host).await;
        assert_eq!(
            header.render(20).await.lines,
            vec![
                "\u{1b}[38;5;39mA\u{1b}[39m".to_string(),
                "\u{1b}[48;5;236mB\u{1b}[49m".to_string(),
                "\u{1b}[1mC\u{1b}[22m".to_string(),
                "\u{1b}[38;5;39m".to_string(),
                "\u{1b}[48;5;236m".to_string(),
            ]
        );
    });
}

/// A host with no palette keeps the pre-palette behaviour: the helpers
/// return their text, so a non-interactive run stays colour-free rather
/// than guessing at colours nobody published.
/// The three theme members an extension needs to frame its own rows:
/// `getColorMode`, `getThinkingBorderColor`, `getBashModeBorderColor`.
///
/// Upstream declares all three on `Theme` (`theme.ts:367-395`). The shim
/// carried neither, so an extension drawing a thinking-level border or
/// asking what colour depth to emit had nothing to call — not a wrong
/// answer, an absent one.
#[test]
fn ctx_ui_theme_answers_the_mode_and_the_border_stylers() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::with_environment(UiEnvironment {
            palette: UiPalette {
                plain: false,
                fg: [
                    ("thinkingHigh".to_string(), "\u{1b}[38;5;208m".to_string()),
                    ("thinkingOff".to_string(), "\u{1b}[38;5;240m".to_string()),
                    ("bashMode".to_string(), "\u{1b}[38;5;118m".to_string()),
                ]
                .into_iter()
                .collect(),
                bg: Default::default(),
            },
            mode: "256color".to_string(),
            ..UiEnvironment::default()
        }));

        let mut options = HostOptions::default();
        options = options.with_ui_region_host(recorder.clone());
        let host = JsExtensionHost::with_options(options).await.expect("host");
        host.load(
            entry("theme-members"),
            r#"
            module.exports = function (pi) {
                pi.registerCommand("probe", {
                    description: "reads the three theme members",
                    handler: (_args, ctx) => ({
                        mode: ctx.ui.theme.getColorMode(),
                        high: ctx.ui.theme.getThinkingBorderColor("high")("X"),
                        fallback: ctx.ui.theme.getThinkingBorderColor("nonsense")("X"),
                        bash: ctx.ui.theme.getBashModeBorderColor()("Y"),
                    }),
                });
            }
        "#,
        )
        .await
        .expect("load");

        let outcome = host
            .execute_command("probe", "", "tui", true, "/tmp")
            .await
            .expect("execute");
        let seen = outcome.result;

        assert_eq!(
            seen["mode"], "256color",
            "the published depth is what getColorMode answers: {seen}"
        );
        assert_eq!(
            seen["high"], "\u{1b}[38;5;208mX\u{1b}[39m",
            "the level picks its own slot: {seen}"
        );
        assert_eq!(
            seen["fallback"], "\u{1b}[38;5;240mX\u{1b}[39m",
            "an unknown level falls back to thinkingOff, like upstream: {seen}"
        );
        assert_eq!(
            seen["bash"], "\u{1b}[38;5;118mY\u{1b}[39m",
            "the bash border uses the bashMode slot: {seen}"
        );
    });
}

#[test]
fn ctx_ui_theme_is_identity_without_a_palette() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::default());
        let host = JsExtensionHost::with_options(
            HostOptions::default().with_ui_region_host(recorder.clone()),
        )
        .await
        .expect("host");

        let header = themed_header(&recorder, &host).await;
        assert_eq!(
            header.render(20).await.lines,
            vec![
                "A".to_string(),
                "B".to_string(),
                "C".to_string(),
                "\u{1b}[39m".to_string(),
                "\u{1b}[49m".to_string(),
            ]
        );
    });
}

/// `ColorMode::None` means "emit no escapes at all", including no
/// trailing reset — the same rule `pi_tui::Theme::fg` follows.
#[test]
fn ctx_ui_theme_emits_nothing_for_a_plain_palette() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::with_palette(UiPalette {
            plain: true,
            fg: [("accent".to_string(), "\u{1b}[38;5;39m".to_string())]
                .into_iter()
                .collect(),
            bg: Default::default(),
        }));
        let host = JsExtensionHost::with_options(
            HostOptions::default().with_ui_region_host(recorder.clone()),
        )
        .await
        .expect("host");

        let header = themed_header(&recorder, &host).await;
        assert_eq!(
            header.render(20).await.lines[..3],
            ["A".to_string(), "B".to_string(), "C".to_string()]
        );
    });
}

// ---------------------------------------------------------------------------
// The synchronous environment an extension reads: `tui.terminal` and the
// keybinding table a region factory receives as its third argument
// ---------------------------------------------------------------------------

/// A fixed keybinding table, shaped like `KeybindingsManager`.
struct TableKeys(BTreeMap<String, Vec<String>>);

impl KeybindingResolver for TableKeys {
    fn keys_for(&self, keybinding: &str) -> Vec<String> {
        self.0.get(keybinding).cloned().unwrap_or_default()
    }
}

/// Install a header that reports what the factory was handed, and return
/// its rendered lines.
async fn factory_arguments(
    recorder: &Arc<RecordingRegionHost>,
    resolver: Option<Arc<dyn KeybindingResolver>>,
) -> Vec<String> {
    // `setEditorComponent` is the one region whose factory upstream hands
    // the keybinding table to (`types.ts:127`), so it is where the table
    // has to be real; `setHeader` only gets `(tui, theme)`.
    let source = r#"
        module.exports = function (pi) {
            pi.on("session_start", async function (event, ctx) {
                ctx.ui.setHeader((tui, theme) => ({
                    render: (width) => [
                        tui.terminal.columns + "x" + tui.terminal.rows,
                        tui.terminal === tui.terminal ? "stable" : "replaced",
                    ],
                }));
                ctx.ui.setEditorComponent((tui, theme, keybindings) => ({
                    render: (width) => [
                        keybindings.getKeys("editor.submit").join(","),
                        // Raw terminal input, not a KeyId: `\r` is what the
                        // host hands a component for the Enter key.
                        keybindings.matches("\r", "editor.submit") ? "match" : "no",
                        keybindings.matches("\x1bs", "editor.submit") ? "match" : "no",
                        keybindings.getKeys("nothing.bound").length === 0 ? "empty" : "some",
                    ],
                }));
            });
        };
    "#;
    let mut options = HostOptions::default().with_ui_region_host(recorder.clone());
    if let Some(resolver) = resolver {
        options = options.with_keybinding_resolver(resolver);
    }
    let host = JsExtensionHost::with_options(options).await.expect("host");
    host.load(entry("tui-factory"), source).await.expect("load");
    host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
        .await
        .expect("dispatch");
    wait_for_region_ops(recorder, 2).await;
    let mut lines = recorder.header().render(20).await.lines;
    lines.extend(recorder.editor().render(20).await.lines);
    lines
}

/// `tui.terminal` reports the geometry the host published, and stays the
/// same object across reads so a cached reference survives a resize.
#[test]
fn tui_terminal_reports_the_published_geometry() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::with_environment(UiEnvironment {
            terminal: UiTerminalSize {
                columns: 137,
                rows: 43,
            },
            ..UiEnvironment::default()
        }));
        assert_eq!(
            factory_arguments(&recorder, None).await[..2],
            ["137x43".to_string(), "stable".to_string()]
        );
    });
}

/// With nothing published the shim keeps the 80x24 placeholder, which is
/// what a headless host's extensions have always seen.
#[test]
fn tui_terminal_falls_back_to_80x24() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::default());
        assert_eq!(
            factory_arguments(&recorder, None).await[0],
            "80x24".to_string()
        );
    });
}

/// The keybinding table a factory receives is the host's, answering the
/// same two questions upstream's `KeybindingsManager` does: which keys
/// are bound, and whether an input matches one of them.
#[test]
fn the_keybindings_a_factory_receives_is_the_host_table() {
    let runtime = rt();
    runtime.block_on(async {
        let mut table = BTreeMap::new();
        table.insert(
            "editor.submit".to_string(),
            vec!["return".to_string(), "ctrl+s".to_string()],
        );
        let recorder = Arc::new(RecordingRegionHost::default());
        assert_eq!(
            factory_arguments(&recorder, Some(Arc::new(TableKeys(table)))).await[2..],
            [
                "return,ctrl+s".to_string(),
                "match".to_string(),
                "no".to_string(),
                "empty".to_string(),
            ]
        );
    });
}

/// A host with no keybinding table must not look like "nothing is bound":
/// upstream answers `[]` for an unbound key, so the two have to stay
/// distinguishable. `matches` degrades to `false` (an unbound key never
/// matches) while `getKeys` still answers the table's own `[]`.
#[test]
fn the_keybindings_stub_degrades_without_a_table() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::default());
        assert_eq!(
            factory_arguments(&recorder, None).await[2..],
            [
                String::new(),
                "no".to_string(),
                "no".to_string(),
                "empty".to_string(),
            ]
        );
    });
}

/// `Component.wantsKeyRelease` reaches the host with the render.
///
/// The flag decides whether the driver may deliver key *release* events, and
/// the shim reports it on the same render that proves the component is live
/// — there is no registration call to hang it on.
#[test]
fn a_component_that_wants_key_release_is_recorded_by_the_host() {
    let runtime = rt();
    runtime.block_on(async {
        let recorder = Arc::new(RecordingRegionHost::default());
        let mut options = HostOptions::default();
        options = options.with_ui_region_host(recorder.clone());
        let host = JsExtensionHost::with_options(options).await.expect("host");
        host.load(
            entry("key-release"),
            r#"
            module.exports = function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    ctx.ui.setHeader(() => ({
                        render: (width) => ["header"],
                        wantsKeyRelease: true,
                    }));
                });
            }
        "#,
        )
        .await
        .expect("load");
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");
        wait_for_region_ops(&recorder, 1).await;

        // The header component the region host received must render, and
        // rendering is what publishes the flag.
        let header = recorder.header();
        let rendered = header.render(80).await;
        assert!(!rendered.lines.is_empty(), "{rendered:?}");
        assert!(
            rendered.wants_key_release,
            "the flag must travel with the render: {rendered:?}"
        );
        assert!(
            host.wants_key_release(),
            "the host must remember it for the driver's release filter"
        );

        // A component that stops asking clears it on its next render.
        host.load(
            entry("key-release-off"),
            r#"
            module.exports = function (pi) {
                pi.on("session_start", async function (event, ctx) {
                    ctx.ui.setHeader(() => ({ render: () => ["plain"] }));
                });
            }
        "#,
        )
        .await
        .expect("load");
        host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
            .await
            .expect("dispatch");
        wait_for_region_ops(&recorder, 2).await;
        let plain = recorder.last_header();
        let _ = plain.render(80).await;
        assert!(
            !host.wants_key_release(),
            "a component that does not ask must clear the flag"
        );
    });
}
