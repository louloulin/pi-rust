//! The session-level `pi.*` surface: `getActiveTools`, `setActiveTools`,
//! `getAllTools`, `getCommands`, `getSessionName`, `getThinkingLevel`,
//! `setThinkingLevel`, `setModel`.
//!
//! Why this suite exists
//! --------------------
//!
//! These eight methods are on the published `STABLE_API` list and every one
//! of them was a `TypeError` in an extension: `pi.getActiveTools` appeared
//! 52 times across 11 installed packages, `pi.setActiveTools` 50 times
//! across 10. A `TypeError` is the worst shape a compatibility gap can take
//! — it does not degrade, it aborts whatever the extension was doing.
//!
//! What these tests pin is not "the method exists" but the four answers an
//! extension can actually observe, because each one has a way to be wrong
//! that no type system catches:
//!
//! 1. **Shape.** `getAllTools()` returns `ToolInfo`, which upstream defines
//!    as a `Pick` of `ToolDefinition` — five fields, and no `label`. A
//!    serializer that emitted the whole struct would hand extensions a
//!    field that does not exist upstream, and one that snake_cased
//!    `promptGuidelines` would make it `undefined`.
//! 2. **Read-after-write.** `setActiveTools` is `void` upstream and its
//!    only observable effect is a later `getActiveTools`. A host that
//!    queues the write behind a worker makes the two disagree inside one
//!    expression.
//! 3. **Absent vs empty.** `getSessionName()` returns `undefined` for an
//!    unnamed session, not `""`, and `promptGuidelines` is absent rather
//!    than `[]`. Both are branched on upstream.
//! 4. **Refusal vs not-switched.** `setModel` answers `false` when the
//!    provider is not authenticated, and that is not the same as a host
//!    that could not try at all.

#![cfg(not(target_arch = "wasm32"))]

use async_trait::async_trait;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pi_extensions::session_state::{
    SessionSnapshot, SessionStateHost, SlashCommandInfo, SourceInfo, ToolInfo,
};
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
            "pi_session_state/{}-{name}-{unique}",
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

/// A host that owns one snapshot and records what the extension asked it to
/// change.
///
/// The setters publish into the snapshot **before** returning, which is the
/// contract [`SessionStateHost::set_active_tools`] asks for and the thing
/// test `a_set_is_visible_to_the_next_get_in_the_same_tick` exists to pin.
///
/// The turn-control half — `abort`, `hasPendingMessages`, `waitForIdle` — is
/// recorded rather than modelled, because what those three pin is the *wire*,
/// not the scheduling: the shim has to reach the host synchronously for
/// `abort` and hand the promise back for `waitForIdle`, and whether the turn
/// actually stops is `TurnState`'s business
/// (`pi-coding-agent/src/extensions/session_bridge.rs`).
#[derive(Debug)]
struct FakeSession {
    snapshot: Mutex<SessionSnapshot>,
    model_calls: AtomicUsize,
    model_answer: Mutex<Result<bool, String>>,
    /// Every `ctx.abort()` the shim sent, and how the host answered it.
    abort_calls: AtomicUsize,
    abort_answer: Mutex<Result<(), String>>,
    /// Whether prompts are queued behind the running turn.
    pending: AtomicBool,
    /// Every `ctx.waitForIdle()` the shim sent, and how the host answered it.
    wait_calls: AtomicUsize,
    wait_answer: Mutex<Result<(), String>>,
    /// Every `session_action` op the shim sent, in order, with the last
    /// payload and the answer it will give.
    action_ops: Mutex<Vec<String>>,
    action_payload: Mutex<serde_json::Value>,
    action_answer: Mutex<Result<serde_json::Value, String>>,
}

impl FakeSession {
    fn new(snapshot: SessionSnapshot) -> Arc<Self> {
        Arc::new(Self {
            snapshot: Mutex::new(snapshot),
            model_calls: AtomicUsize::new(0),
            model_answer: Mutex::new(Ok(true)),
            abort_calls: AtomicUsize::new(0),
            abort_answer: Mutex::new(Ok(())),
            pending: AtomicBool::new(false),
            wait_calls: AtomicUsize::new(0),
            wait_answer: Mutex::new(Ok(())),
            action_ops: Mutex::new(Vec::new()),
            action_payload: Mutex::new(serde_json::Value::Null),
            action_answer: Mutex::new(Ok(serde_json::Value::Null)),
        })
    }

    /// What the next `session_action` answers with.
    fn answer_action_with(&self, answer: Result<serde_json::Value, String>) {
        *self.action_answer.lock().expect("action answer lock") = answer;
    }

    fn action_ops(&self) -> Vec<String> {
        self.action_ops.lock().expect("action ops lock").clone()
    }

    fn answer_model_with(&self, answer: Result<bool, String>) {
        *self.model_answer.lock().expect("model answer lock") = answer;
    }

    fn answer_abort_with(&self, answer: Result<(), String>) {
        *self.abort_answer.lock().expect("abort answer lock") = answer;
    }

    fn set_pending(&self, pending: bool) {
        self.pending.store(pending, Ordering::SeqCst);
    }

    fn answer_wait_with(&self, answer: Result<(), String>) {
        *self.wait_answer.lock().expect("wait answer lock") = answer;
    }
}

#[async_trait]
impl SessionStateHost for FakeSession {
    fn snapshot(&self) -> Option<SessionSnapshot> {
        Some(self.snapshot.lock().expect("snapshot lock").clone())
    }

    fn set_active_tools(&self, names: Vec<String>) -> Result<(), String> {
        self.snapshot.lock().expect("snapshot lock").active_tools = names;
        Ok(())
    }

    fn set_thinking_level(&self, level: String) -> Result<(), String> {
        self.snapshot.lock().expect("snapshot lock").thinking_level = level;
        Ok(())
    }

    async fn set_model(&self, _model: serde_json::Value) -> Result<bool, String> {
        self.model_calls.fetch_add(1, Ordering::Relaxed);
        self.model_answer.lock().expect("model answer lock").clone()
    }

    fn abort(&self) -> Result<(), String> {
        self.abort_calls.fetch_add(1, Ordering::Relaxed);
        self.abort_answer.lock().expect("abort answer lock").clone()
    }

    fn has_pending_messages(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }

    async fn wait_for_idle(&self) -> Result<(), String> {
        self.wait_calls.fetch_add(1, Ordering::Relaxed);
        self.wait_answer.lock().expect("wait answer lock").clone()
    }

    async fn session_action(
        &self,
        op: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.action_ops
            .lock()
            .expect("action ops lock")
            .push(op.to_string());
        *self.action_payload.lock().expect("action payload lock") = payload;
        self.action_answer
            .lock()
            .expect("action answer lock")
            .clone()
    }
}

fn sample_source_info() -> SourceInfo {
    SourceInfo {
        path: "/pkg/tools/mine.ts".to_string(),
        source: "pi-example".to_string(),
        scope: "package".to_string(),
        origin: "npm".to_string(),
        base_dir: Some("/pkg/tools".to_string()),
    }
}

fn sample_snapshot() -> SessionSnapshot {
    SessionSnapshot {
        active_tools: vec!["bash".to_string(), "read".to_string()],
        all_tools: vec![
            ToolInfo {
                name: "bash".to_string(),
                description: "run a shell command".to_string(),
                parameters: json!({"type": "object", "properties": {"cmd": {"type": "string"}}}),
                prompt_guidelines: Some(vec!["prefer non-interactive flags".to_string()]),
                source_info: sample_source_info(),
            },
            ToolInfo {
                name: "read".to_string(),
                description: "read a file".to_string(),
                parameters: json!({"type": "object"}),
                // Upstream's pick makes this optional, and an extension
                // guards on `.length` — so absent has to stay absent.
                prompt_guidelines: None,
                source_info: sample_source_info(),
            },
        ],
        commands: vec![
            SlashCommandInfo {
                name: "clear".to_string(),
                description: Some("clear the transcript".to_string()),
                source: "builtin".to_string(),
                source_info: sample_source_info(),
            },
            SlashCommandInfo {
                name: "deploy".to_string(),
                description: None,
                source: "extension".to_string(),
                source_info: sample_source_info(),
            },
        ],
        session_name: Some("release-notes".to_string()),
        thinking_level: "high".to_string(),
        // `ctx.model` / `ctx.sessionManager` are covered by
        // `tests/ctx_session_view.rs`; this fixture stays focused on the
        // `pi.*` half, so both are absent.
        model: None,
        session: None,
        context_usage: None,
        scoped_models: Vec::new(),
        system_prompt_options: None,
    }
}

async fn host_with(session: Option<Arc<FakeSession>>, cwd: &str) -> JsExtensionHost {
    let mut options = HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        ..HostOptions::default()
    };
    if let Some(session) = session {
        options = options.with_session_state(session);
    }
    JsExtensionHost::with_options(options).await.expect("host")
}

/// Load `source` as `probe` and return the `details` its tool call produced.
async fn probe(host: &JsExtensionHost, source: &str) -> serde_json::Value {
    host.load(entry_at("probe", "/tmp/pi_session_state/probe.mjs"), source)
        .await
        .expect("load probe extension");
    let outcome = host
        .execute_tool("probe", &json!({}).to_string())
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "{outcome:?}");
    outcome.details.expect("details")
}

/// Load `source` as `probe` and return what its command handler `return`ed.
///
/// The command path is a distinct ctx from the tool path — it is the only one
/// built with `"command": true` — so the members whose placement differs
/// between the two (`ctx.waitForIdle`) can only be exercised through here.
async fn command_probe(host: &JsExtensionHost, source: &str, name: &str) -> serde_json::Value {
    host.load(entry_at("probe", "/tmp/pi_session_state/probe.mjs"), source)
        .await
        .expect("load probe extension");
    let outcome = host
        .execute_command(name, "", "tui", true, "/tmp")
        .await
        .expect("execute command");
    assert!(!outcome.is_error, "{outcome:?}");
    assert!(outcome.handled, "{outcome:?}");
    outcome.result
}

#[test]
fn the_read_only_getters_answer_from_the_published_snapshot() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("getters");
        let host = host_with(Some(FakeSession::new(sample_snapshot())), &scratch.as_str()).await;

        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads the session surface",
                    parameters: { type: "object", properties: {} },
                    execute: async () => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            activeTools: pi.getActiveTools(),
                            allTools: pi.getAllTools(),
                            commands: pi.getCommands(),
                            sessionName: pi.getSessionName(),
                            hasSessionName: pi.getSessionName() !== undefined,
                            thinkingLevel: pi.getThinkingLevel(),
                            allAreFunctions: [
                                pi.getActiveTools, pi.getAllTools, pi.getCommands,
                                pi.getSessionName, pi.getThinkingLevel,
                            ].every((fn) => typeof fn === "function"),
                        },
                    }),
                });
            }
        "##,
        )
        .await;

        // The four that used to be a `TypeError` now answer.
        assert!(
            d["allAreFunctions"].as_bool() == Some(true),
            "every getter must be a function, got {d}"
        );
        assert_eq!(d["activeTools"], json!(["bash", "read"]));
        assert_eq!(d["sessionName"], "release-notes");
        assert_eq!(d["thinkingLevel"], "high");

        // `ToolInfo` is a `Pick` of `ToolDefinition` plus `sourceInfo`
        // (`types.ts:1645`) — so `promptGuidelines` and `sourceInfo` are
        // the two extension-side names that have to be camelCase, and
        // `label` must be absent because upstream's pick omits it.
        let tools = d["allTools"].as_array().expect("allTools array");
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["name"], "bash");
        assert_eq!(tools[0]["description"], "run a shell command");
        assert_eq!(tools[0]["parameters"]["type"], "object");
        assert_eq!(
            tools[0]["promptGuidelines"][0],
            "prefer non-interactive flags"
        );
        assert_eq!(tools[0]["sourceInfo"]["path"], "/pkg/tools/mine.ts");
        assert_eq!(tools[0]["sourceInfo"]["baseDir"], "/pkg/tools");
        assert!(
            tools[0].get("label").is_none(),
            "upstream's ToolInfo pick has no label: {tools:?}"
        );
        // A tool registered without guidelines keeps the field absent, not
        // `[]` and not null.
        assert!(
            tools[1].get("promptGuidelines").is_none(),
            "absent promptGuidelines must stay absent: {tools:?}"
        );

        let commands = d["commands"].as_array().expect("commands array");
        assert_eq!(commands[0]["name"], "clear");
        assert_eq!(commands[0]["description"], "clear the transcript");
        assert_eq!(commands[0]["sourceInfo"]["origin"], "npm");
        // `description` is optional upstream, so a command without one
        // reads `undefined` rather than `""`.
        assert!(commands[1].get("description").is_none(), "{commands:?}");
    });
}

#[test]
fn a_set_is_visible_to_the_next_get_in_the_same_tick() {
    // The reason the setters are synchronous imports rather than queued
    // mutations. Upstream's are `void` (`types.ts:1406,1426`), so the only
    // thing an extension can do with the call is read the value back — and
    // a host that published asynchronously makes
    // `setActiveTools(xs); getActiveTools()` disagree inside one
    // expression, which is the shape eleven installed packages write.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("read-after-write");
        let host = host_with(Some(FakeSession::new(sample_snapshot())), &scratch.as_str()).await;

        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "sets then reads the session surface",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        pi.setActiveTools(["read", "grep"]);
                        const afterTools = pi.getActiveTools();
                        pi.setThinkingLevel("minimal");
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                afterTools,
                                afterLevel: pi.getThinkingLevel(),
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(
            d["afterTools"],
            json!(["read", "grep"]),
            "setActiveTools must be visible to the very next getActiveTools"
        );
        assert_eq!(d["afterLevel"], "minimal");
    });
}

#[test]
fn an_empty_allowlist_is_a_request_not_a_no_op() {
    // `setActiveTools([])` turns every tool off. A guard written on the
    // length rather than on the type would silently skip it, and an
    // extension calling it to stop a tool would keep the tool.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("empty-allowlist");
        let host = host_with(Some(FakeSession::new(sample_snapshot())), &scratch.as_str()).await;

        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "clears the allowlist",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        pi.setActiveTools([]);
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: { after: pi.getActiveTools() },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(d["after"], json!([]));
    });
}

#[test]
fn a_bad_argument_is_the_extensions_own_type_error() {
    // Both setters validate in the shim rather than in the host, so a typo
    // is a `TypeError` at the call site the way a TypeScript caller would
    // expect, instead of a silent refusal the extension cannot see.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("bad-args");
        let host = host_with(Some(FakeSession::new(sample_snapshot())), &scratch.as_str()).await;

        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "passes wrong types",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const caught = (fn) => {
                            try { fn(); return "no-throw"; }
                            catch (error) { return error instanceof TypeError ? "TypeError" : "other"; }
                        };
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                notAnArray: caught(() => pi.setActiveTools("bash")),
                                badLevel: caught(() => pi.setThinkingLevel("highh")),
                                badLevelType: caught(() => pi.setThinkingLevel(3)),
                                untouched: pi.getThinkingLevel(),
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(d["notAnArray"], "TypeError");
        assert_eq!(d["badLevel"], "TypeError");
        assert_eq!(d["badLevelType"], "TypeError");
        assert_eq!(
            d["untouched"], "high",
            "a rejected call must not have changed the level"
        );
    });
}

#[test]
fn set_model_resolves_false_when_the_provider_is_not_authenticated() {
    // `false` is upstream's own answer (`types.ts:1415-1419`) and is what
    // ten installed packages branch on.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("model-false");
        let session = FakeSession::new(sample_snapshot());
        session.answer_model_with(Ok(false));
        let host = host_with(Some(session.clone()), &scratch.as_str()).await;

        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "switches model",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        // A promise, not a bare boolean: upstream's
                        // `setModel` returns `Promise<boolean>` because the
                        // answer is whether the provider is authenticated.
                        // `instanceof` does not evaluate its left operand,
                        // so the value is produced first and then checked.
                        const pending = pi.setModel({ id: "some-model", provider: "nope" });
                        const isPromise = pending instanceof Promise;
                        const switched = await pending;
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: { switched, isPromise },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(d["switched"], false);
        assert_eq!(
            d["isPromise"], true,
            "setModel must return a promise, not a bare boolean"
        );
        assert_eq!(
            session.model_calls.load(Ordering::Relaxed),
            1,
            "one call reaches the host, and the promise is that call rather than a second one"
        );
    });
}

#[test]
fn a_host_that_cannot_switch_rejects_rather_than_answers_false() {
    // The two are different answers and the shim keeps them apart: an
    // extension writing `if (await pi.setModel(m))` must not proceed on a
    // host that never attempted the switch, and must be able to tell the
    // difference in a `catch`.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("model-refused");
        let session = FakeSession::new(sample_snapshot());
        session.answer_model_with(Err("this build has no session".to_string()));
        let host = host_with(Some(session), &scratch.as_str()).await;

        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "tries a refused switch",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        let caught = null;
                        try { await pi.setModel({ id: "m" }); }
                        catch (error) { caught = { code: error.code, name: error.exportName }; }
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: { caught },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(
            d["caught"]["code"], "ERR_PI_SDK_UNIMPLEMENTED",
            "a refusal carries the same code as every other gap error, so one catch covers them: {d}"
        );
        assert_eq!(d["caught"]["name"], "setModel");
    });
}

#[test]
fn an_unwired_host_answers_the_empty_view_instead_of_a_type_error() {
    // The failure this whole port exists to remove. With no adapter
    // injected — a print-mode or RPC session, or an embedder that has not
    // wired one — the methods are still **defined**, because they are on
    // the published `STABLE_API` list, and a shim that omitted them would
    // turn every call into `TypeError: pi.getActiveTools is not a
    // function` in the fifteen packages that use them.
    //
    // The answer is the empty view, which is what a session with no tools,
    // no commands and no name genuinely has. `setModel` is the exception:
    // it has no empty-view answer, so it throws the named gap error.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("unwired");
        let host = host_with(None, &scratch.as_str()).await;

        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads an unwired session",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        let modelError = null;
                        try { await pi.setModel({ id: "m" }); }
                        catch (error) { modelError = error.code; }
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                activeTools: pi.getActiveTools(),
                                allTools: pi.getAllTools(),
                                commands: pi.getCommands(),
                                sessionName: pi.getSessionName(),
                                hasSessionName: pi.getSessionName() !== undefined,
                                thinkingLevel: pi.getThinkingLevel(),
                                modelError,
                                settersAreFunctions: [
                                    pi.setActiveTools, pi.setThinkingLevel,
                                ].every((fn) => typeof fn === "function"),
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(d["activeTools"], json!([]));
        assert_eq!(d["allTools"], json!([]));
        assert_eq!(d["commands"], json!([]));
        assert_eq!(
            d["hasSessionName"], false,
            "an unnamed session is undefined"
        );
        assert_eq!(
            d["thinkingLevel"], "off",
            "off is the one level that cannot overstate what the session will do"
        );
        assert_eq!(d["settersAreFunctions"], true);
        assert_eq!(d["modelError"], "ERR_PI_SDK_UNIMPLEMENTED");
    });
}

#[test]
fn a_mutating_call_on_an_unwired_host_is_refused_without_throwing() {
    // Upstream's `setActiveTools` is `void` — there is no channel to report
    // a refusal through, and an extension that narrows its tool list from
    // an event handler must not have the turn torn down because a headless
    // host has no list to narrow. So the call is accepted and does nothing,
    // and the getter still reports the empty view.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("unwired-mutate");
        let host = host_with(None, &scratch.as_str()).await;

        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "mutates an unwired session",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        let threw = false;
                        try {
                            pi.setActiveTools(["bash"]);
                            pi.setThinkingLevel("high");
                        } catch (_error) { threw = true; }
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                threw,
                                activeTools: pi.getActiveTools(),
                                thinkingLevel: pi.getThinkingLevel(),
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(d["threw"], false, "a refused void setter must not throw");
        assert_eq!(d["activeTools"], json!([]));
        assert_eq!(d["thinkingLevel"], "off");
    });
}

#[test]
fn a_mutating_result_array_is_a_copy_the_extension_cannot_corrupt() {
    // Upstream returns a copy of the array (`types.ts:1398`). An extension
    // that sorts or truncates the result must not be able to reorder the
    // host's allowlist, so the shim slices before handing it over.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("copy");
        let host = host_with(Some(FakeSession::new(sample_snapshot())), &scratch.as_str()).await;

        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "mutates the returned array",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const first = pi.getActiveTools();
                        first.length = 0;
                        first.push("injected");
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: { afterMutation: pi.getActiveTools() },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(
            d["afterMutation"],
            json!(["bash", "read"]),
            "the host's allowlist must survive an extension mutating the array it was handed"
        );
    });
}

// ---------------------------------------------------------------------------
// The turn in flight: `ctx.abort()`, `ctx.hasPendingMessages()` and
// `ctx.waitForIdle()`.
//
// These three are the only session members the *snapshot* cannot answer, and
// each has a failure mode no type system catches:
//
// 1. **`abort` is a barrier.** `@earendil-works/pi-background-tasks`' child
//    guard calls it from a `context` handler and documents that the provider
//    call following that handler must see an already-aborted signal — and
//    that a *throw* from the same handler does "NOT stop dispatch". A host
//    that queued the cancellation, or a shim that swallowed the refusal,
//    would leave the guard believing it held while the request it exists to
//    stop goes out.
// 2. **`hasPendingMessages` is a question, not a mutation.** The wrong answer
//    is a throw: a host with no queue genuinely has nothing queued behind a
//    turn it never ran, so `false` is its real answer — the only guess would
//    be a `true` no host can back.
// 3. **`waitForIdle` is command-context only.** It is declared on
//    `ExtensionCommandContext` (`types.ts:355-389`), not on the
//    `ExtensionContext` an event handler receives; publishing it everywhere
//    would let an event handler await it from *inside* the turn it is asking
//    to end, a wait that cannot finish.

#[test]
fn ctx_abort_reaches_the_host_and_returns_void() {
    // The barrier in one assertion: the host is reached *synchronously* (a
    // count of 1 after the call returned, not after a later tick), and a
    // wired host answers `void` the way upstream does (`types.ts:338`).
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("abort");
        let session = FakeSession::new(sample_snapshot());
        let host = host_with(Some(session.clone()), &scratch.as_str()).await;

        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "aborts the turn",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => {
                        let threw = null;
                        let returned;
                        try { returned = ctx.abort(); }
                        catch (error) { threw = String(error.message || error); }
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                threw,
                                isUndefined: returned === undefined,
                                isFunction: typeof ctx.abort === "function",
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert!(d["threw"].is_null(), "a wired host must not raise: {d}");
        assert_eq!(d["isUndefined"], true, "upstream's abort() returns void");
        assert_eq!(d["isFunction"], true);
        assert_eq!(
            session.abort_calls.load(Ordering::Relaxed),
            1,
            "the cancellation must reach the host before the handler's next statement"
        );
    });
}

#[test]
fn a_refused_abort_raises_a_plain_error_not_a_gap_code() {
    // The refusal has to *reach* the extension: a swallowed one is a guard
    // the extension believes it set. And the error is a plain `Error` with
    // the host's own text — the host answered, and the answer was "no turn"
    // — not `ERR_PI_SDK_UNIMPLEMENTED`, which would tell the author their
    // build cannot do the thing.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("abort-refused");
        let session = FakeSession::new(sample_snapshot());
        session.answer_abort_with(Err("this session has no running turn to interrupt".to_string()));
        let host = host_with(Some(session.clone()), &scratch.as_str()).await;

        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "aborts a host that cannot",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => {
                        const caught = (() => {
                            try { ctx.abort(); return null; }
                            catch (error) {
                                return { message: String(error.message || error), code: error.code };
                            }
                        })();
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: { caught },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert!(
            d["caught"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("no running turn to interrupt"),
            "the host's own message must reach the extension: {d}"
        );
        assert!(
            d["caught"]["code"].is_null(),
            "a refused abort is a plain Error, not a gap error: {d}"
        );
        assert_eq!(session.abort_calls.load(Ordering::Relaxed), 1);
    });
}

#[test]
fn ctx_has_pending_messages_follows_the_host_queue() {
    // Upstream's `pendingMessageCount > 0` (`agent-session.ts:2658-2660`).
    // The answer tracks the host rather than a constant, and it is a strict
    // boolean — an extension writes `if (ctx.hasPendingMessages())`.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("pending");

        let queued = FakeSession::new(sample_snapshot());
        queued.set_pending(true);
        let host = host_with(Some(queued), &scratch.as_str()).await;
        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads the queue depth",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            pending: ctx.hasPendingMessages(),
                            isBoolean: typeof ctx.hasPendingMessages() === "boolean",
                        },
                    }),
                });
            }
        "##,
        )
        .await;
        assert_eq!(d["pending"], true, "a queued prompt must be visible: {d}");
        assert_eq!(d["isBoolean"], true);

        // The same host with the queue drained answers `false`, so the value
        // is read from the host rather than latched on first call.
        let idle = FakeSession::new(sample_snapshot());
        idle.set_pending(false);
        let host = host_with(Some(idle), &scratch.as_str()).await;
        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads an empty queue",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => ({
                        content: [{ type: "text", text: "ok" }],
                        details: { pending: ctx.hasPendingMessages() },
                    }),
                });
            }
        "##,
        )
        .await;
        assert_eq!(d["pending"], false);
    });
}

#[test]
fn has_pending_messages_on_an_unwired_host_is_false_not_a_throw() {
    // With no adapter injected — a print-mode or RPC session — the method is
    // still **defined** (it is on the published surface), and its real answer
    // is `false`: a session that never streams a turn has nothing queued
    // behind one. A throw here would make a handler that merely *checks* the
    // queue die in the hosts where the queue is emptiest.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("pending-unwired");
        let host = host_with(None, &scratch.as_str()).await;

        let d = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads an unwired queue",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => {
                        let threw = null;
                        let pending;
                        try { pending = ctx.hasPendingMessages(); }
                        catch (error) { threw = String(error.message || error); }
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                threw,
                                pending,
                                isFunction: typeof ctx.hasPendingMessages === "function",
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert!(d["threw"].is_null(), "a question must not throw: {d}");
        assert_eq!(d["pending"], false);
        assert_eq!(d["isFunction"], true);
    });
}

#[test]
fn wait_for_idle_is_present_on_a_command_ctx_and_absent_on_a_tool_ctx() {
    // The placement rule, in one test: the member belongs on exactly the ctxs
    // upstream puts it on. Present on a command ctx, absent on the
    // event-handler-shaped ctx a tool call receives — because an event
    // handler that awaited it would be waiting from *inside* the turn it is
    // asking to end. `abort` and `hasPendingMessages`, which upstream
    // declares on the plain `ExtensionContext`, stay on both.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("wait-member");

        let tool_host =
            host_with(Some(FakeSession::new(sample_snapshot())), &scratch.as_str()).await;
        let tool = probe(
            &tool_host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "inspects a tool ctx",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            waitKey: "waitForIdle" in ctx,
                            waitType: typeof ctx.waitForIdle,
                            abortType: typeof ctx.abort,
                            pendingType: typeof ctx.hasPendingMessages,
                        },
                    }),
                });
            }
        "##,
        )
        .await;
        assert_eq!(
            tool["waitKey"], false,
            "waitForIdle must be absent from a tool ctx: {tool}"
        );
        assert_eq!(tool["waitType"], "undefined");
        assert_eq!(
            tool["abortType"], "function",
            "abort lives on the plain ExtensionContext, so a tool ctx carries it"
        );
        assert_eq!(tool["pendingType"], "function");

        let cmd_host =
            host_with(Some(FakeSession::new(sample_snapshot())), &scratch.as_str()).await;
        let cmd = command_probe(
            &cmd_host,
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "inspects a command ctx",
                    handler: (args, ctx) => ({
                        waitKey: "waitForIdle" in ctx,
                        waitType: typeof ctx.waitForIdle,
                        abortType: typeof ctx.abort,
                        pendingType: typeof ctx.hasPendingMessages,
                    }),
                });
            }
        "##,
            "probe",
        )
        .await;
        assert_eq!(
            cmd["waitKey"], true,
            "waitForIdle is an ExtensionCommandContext member: {cmd}"
        );
        assert_eq!(cmd["waitType"], "function");
        assert_eq!(cmd["abortType"], "function");
        assert_eq!(cmd["pendingType"], "function");
    });
}

#[test]
fn wait_for_idle_settles_on_the_hosts_answer() {
    // `waitForIdle()` is the one session member whose value is a *moment*
    // rather than a fact, so it crosses as a promise backed by a host async
    // import. Two settlements have to be distinguishable in the handler:
    // resolve when the turn ends, reject when the host never waited — because
    // resolving on a host that did nothing would let the command continue as
    // though the agent had finished.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("wait-idle");

        let idle = FakeSession::new(sample_snapshot());
        let host = host_with(Some(idle.clone()), &scratch.as_str()).await;
        let d = command_probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "waits for idle",
                    handler: async (args, ctx) => {
                        const pending = ctx.waitForIdle();
                        const isPromise = pending && typeof pending.then === "function";
                        await pending;
                        return { isPromise, resolved: true };
                    },
                });
            }
        "##,
            "probe",
        )
        .await;
        assert_eq!(
            d["isPromise"], true,
            "waitForIdle must return a promise: {d}"
        );
        assert_eq!(d["resolved"], true);
        assert_eq!(idle.wait_calls.load(Ordering::Relaxed), 1);

        let refusing = FakeSession::new(sample_snapshot());
        refusing.answer_wait_with(Err(
            "this session has no running turn to wait for".to_string()
        ));
        let host = host_with(Some(refusing.clone()), &scratch.as_str()).await;
        let d = command_probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "waits on a host that cannot",
                    handler: async (args, ctx) => {
                        try { await ctx.waitForIdle(); return { resolved: true }; }
                        catch (error) { return { rejected: String(error.message || error) }; }
                    },
                });
            }
        "##,
            "probe",
        )
        .await;
        assert!(
            d.get("resolved").is_none(),
            "a refusal must not resolve: {d}"
        );
        assert!(
            d["rejected"]
                .as_str()
                .unwrap_or_default()
                .contains("no running turn to wait for"),
            "the host's own reason must cross as the rejection: {d}"
        );
        assert_eq!(refusing.wait_calls.load(Ordering::Relaxed), 1);
    });
}

#[test]
fn wait_for_idle_on_an_unwired_host_rejects_rather_than_resolves() {
    // The one place a promise is the *right* shape for a refusal: with no
    // adapter there is no turn to wait for, and a resolve would be
    // indistinguishable from a real idle — so the command would proceed
    // against an agent that is still streaming.
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("wait-unwired");
        let host = host_with(None, &scratch.as_str()).await;

        let d = command_probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "waits on an unwired host",
                    handler: async (args, ctx) => {
                        try { await ctx.waitForIdle(); return { resolved: true }; }
                        catch (error) { return { rejected: String(error.message || error) }; }
                    },
                });
            }
        "##,
            "probe",
        )
        .await;
        assert!(d.get("resolved").is_none(), "{d}");
        assert!(
            d["rejected"]
                .as_str()
                .unwrap_or_default()
                .contains("does not track a running turn"),
            "an unwired host must say why it cannot wait: {d}"
        );
    });
}

/// The session-lifecycle group, placement included: `compact` and
/// `getContextUsage` upstream declares on `ExtensionContext`, so they ride
/// every ctx; the five replacements are `ExtensionCommandContext` members
/// (`types.ts:346-388`) and must not appear where an event handler could
/// swap the session out from under the turn it is serving.
#[test]
fn the_session_lifecycle_members_follow_their_upstream_placement() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("session-lifecycle-placement");

        let tool_host =
            host_with(Some(FakeSession::new(sample_snapshot())), &scratch.as_str()).await;
        let tool = probe(
            &tool_host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "inspects a tool ctx",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            compactType: typeof ctx.compact,
                            usageType: typeof ctx.getContextUsage,
                            newSessionType: typeof ctx.newSession,
                            forkType: typeof ctx.fork,
                            navigateType: typeof ctx.navigateTree,
                            switchType: typeof ctx.switchSession,
                            reloadType: typeof ctx.reload,
                        },
                    }),
                });
            }
        "##,
        )
        .await;
        assert_eq!(
            tool["compactType"], "function",
            "compact is an ExtensionContext member: {tool}"
        );
        assert_eq!(tool["usageType"], "function");
        for member in [
            "newSessionType",
            "forkType",
            "navigateType",
            "switchType",
            "reloadType",
        ] {
            assert_eq!(
                tool[member], "undefined",
                "{member} is command-ctx only and must be absent here: {tool}"
            );
        }

        let cmd_host =
            host_with(Some(FakeSession::new(sample_snapshot())), &scratch.as_str()).await;
        let cmd = command_probe(
            &cmd_host,
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "inspects a command ctx",
                    handler: (args, ctx) => ({
                        compactType: typeof ctx.compact,
                        usageType: typeof ctx.getContextUsage,
                        newSessionType: typeof ctx.newSession,
                        forkType: typeof ctx.fork,
                        navigateType: typeof ctx.navigateTree,
                        switchType: typeof ctx.switchSession,
                        reloadType: typeof ctx.reload,
                    }),
                });
            }
        "##,
            "probe",
        )
        .await;
        for member in [
            "compactType",
            "usageType",
            "newSessionType",
            "forkType",
            "navigateType",
            "switchType",
            "reloadType",
        ] {
            assert_eq!(cmd[member], "function", "{member} on a command ctx: {cmd}");
        }
    });
}

/// `ctx.compact()` is upstream's fire-and-forget: it returns `void` and
/// reports through `onComplete` / `onError` (`types.ts:346,298-302`). The
/// test pins all three halves — the request reaches the host with its
/// instructions, the call returns before the host answered, and the callback
/// fires with the host's value once it does.
#[test]
fn compact_fires_the_request_and_reports_through_the_callbacks() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("compact-action");
        let session = FakeSession::new(sample_snapshot());
        session.answer_action_with(Ok(serde_json::json!({ "summarized": 3 })));
        let host = host_with(Some(session.clone()), &scratch.as_str()).await;

        let result = command_probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "triggers a compaction",
                    handler: async (args, ctx) => {
                        let seen = { completed: null, errored: null };
                        const returned = ctx.compact({
                            customInstructions: "只保留结论",
                            onComplete: (value) => { seen.completed = value; },
                            onError: (error) => { seen.errored = String(error); },
                        });
                        // Upstream returns void: not a promise, and the
                        // callbacks have not run yet.
                        seen.returnedIsPromise = Boolean(returned && returned.then);
                        await new Promise((resolve) => setTimeout(resolve, 60));
                        return seen;
                    },
                });
            }
        "##,
            "probe",
        )
        .await;

        assert_eq!(
            result["returnedIsPromise"], false,
            "compact() must return void, not a promise: {result}"
        );
        assert_eq!(
            session.action_ops(),
            vec!["compact".to_string()],
            "the request must reach the host as one compact action"
        );
        assert_eq!(
            session.action_payload.lock().expect("payload lock")["customInstructions"],
            "只保留结论",
            "the caller's instructions must cross to the host verbatim"
        );
        assert_eq!(
            result["completed"]["summarized"], 3,
            "onComplete must receive the host's own value: {result}"
        );
        assert_eq!(result["errored"], serde_json::Value::Null);
    });
}

/// A host that cannot compact rejects, and `onError` is how upstream hears
/// about it — the promise this port hands back is never awaited by the shim.
#[test]
fn a_refused_compaction_reaches_on_error() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("compact-refused");
        let session = FakeSession::new(sample_snapshot());
        session.answer_action_with(Err("a turn is in flight".to_string()));
        let host = host_with(Some(session.clone()), &scratch.as_str()).await;

        let result = command_probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "tries a compaction",
                    handler: async (args, ctx) => {
                        const seen = { errored: null };
                        ctx.compact({ onError: (error) => { seen.errored = error.message; } });
                        await new Promise((resolve) => setTimeout(resolve, 60));
                        return seen;
                    },
                });
            }
        "##,
            "probe",
        )
        .await;

        assert_eq!(
            result["errored"], "a turn is in flight",
            "the host's refusal must reach onError: {result}"
        );
    });
}

/// `ctx.getContextUsage()` is a read: upstream's triple, or `undefined`
/// while the count is unknown (`types.ts:291`).
#[test]
fn get_context_usage_answers_the_snapshot_and_never_a_zero() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("context-usage");

        let mut with_usage = sample_snapshot();
        with_usage.context_usage = Some(pi_extensions::session_state::ContextUsage {
            tokens: Some(2048.0),
            context_window: 100_000,
            percent: Some(2.048),
        });
        let host = host_with(Some(FakeSession::new(with_usage)), &scratch.as_str()).await;
        let reported = command_probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "reads the context usage",
                    handler: (args, ctx) => ({ usage: ctx.getContextUsage() || null }),
                });
            }
        "##,
            "probe",
        )
        .await;
        assert_eq!(reported["usage"]["tokens"], 2048.0);
        assert_eq!(reported["usage"]["contextWindow"], 100_000.0);
        assert_eq!(reported["usage"]["percent"], 2.048);
        assert_eq!(
            reported["usage"].get("ok"),
            None,
            "the extension must see upstream's shape, not the host envelope: {reported}"
        );

        // A session that has not reported usage yet answers `undefined`,
        // never a zero-filled triple that reads as an empty context.
        let host = host_with(Some(FakeSession::new(sample_snapshot())), &scratch.as_str()).await;
        let unknown = command_probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "reads an unknown usage",
                    handler: (args, ctx) => ({ usage: ctx.getContextUsage() === undefined }),
                });
            }
        "##,
            "probe",
        )
        .await;
        assert_eq!(
            unknown["usage"], true,
            "an unknown count must be undefined, not zero: {unknown}"
        );
    });
}

/// A host async member awaited from an **event handler** must still settle.
///
/// This is the control that separates "the new session-action global is
/// wrong" from "no async global settles from an event handler": it uses
/// `pi.setModel`, which shipped long before the session actions. The handler
/// is synchronous and fire-and-forget — exactly how `ctx.compact()` is
/// specified to be used (`types.ts:346` returns `void` and reports through
/// callbacks) — so the promise's continuation has to run after the dispatch
/// that started it has returned.
#[test]
fn an_async_member_fired_from_an_event_handler_still_settles() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("event-async");
        let session = FakeSession::new(sample_snapshot());
        let host = host_with(Some(session.clone()), &scratch.as_str()).await;

        host.load(
            entry_at("probe", "/tmp/pi_session_state/async.mjs"),
            r##"
            let settled = "no";
            export default function (pi) {
                pi.on("agent_end", () => {
                    // Fire and forget, with a continuation — the shape
                    // `ctx.compact({ onComplete })` is specified to use.
                    pi.setModel({ provider: "faux", id: "faux-model" })
                        .then((ok) => { settled = "resolved:" + ok; })
                        .catch((error) => { settled = "rejected:" + error.message; });
                });
                pi.registerCommand("probe", {
                    description: "reports whether the continuation ran",
                    handler: () => ({ settled }),
                });
            }
        "##,
        )
        .await
        .expect("load probe");

        host.emit_event(&pi_protocol::ExtensionEvent::AgentEnd { messages: vec![] })
            .await
            .expect("deliver agent_end");

        // Give the runtime's driver a chance to run the continuation.
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            let seen = command_probe_quiet(&host, "probe").await;
            if seen["settled"] != "no" {
                break;
            }
        }

        let seen = command_probe_quiet(&host, "probe").await;
        assert_ne!(
            seen["settled"], "no",
            "an async member awaited from an event handler never settled: {seen}"
        );
    });
}

/// `command_probe` without the load: the probe registration is done by the
/// caller, and a second load would re-run the extension.
async fn command_probe_quiet(host: &JsExtensionHost, name: &str) -> serde_json::Value {
    host.execute_command(name, "", "tui", true, "/tmp")
        .await
        .expect("execute command")
        .result
}

/// `ctx.scopedModels` is always an array — empty for an unscoped session.
///
/// Upstream assigns `config.scopedModels ?? []` (`agent-session.ts:384`), so
/// an unscoped session answers `[]` there. A member that vanished instead
/// would be read by a feature-detecting plugin as "this build does not
/// support scoping", which is a different claim.
#[test]
fn scoped_models_is_an_array_and_carries_what_the_snapshot_published() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("scoped-models");

        // Unscoped: present, empty.
        let host = host_with(Some(FakeSession::new(sample_snapshot())), &scratch.as_str()).await;
        let unscoped = command_probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "reads the scope",
                    handler: (args, ctx) => ({
                        isArray: Array.isArray(ctx.scopedModels),
                        length: ctx.scopedModels.length,
                    }),
                });
            }
        "##,
            "probe",
        )
        .await;
        assert_eq!(
            unscoped["isArray"], true,
            "the member must be an array, not undefined: {unscoped}"
        );
        assert_eq!(unscoped["length"], 0.0, "{unscoped}");

        // Scoped: the entries the driver published.
        let mut snapshot = sample_snapshot();
        snapshot.scoped_models = vec![pi_extensions::session_state::ScopedModelInfo {
            model: pi_extensions::session_state::ModelInfo {
                provider: "beta".to_string(),
                id: "b".to_string(),
                api: "openai-completions".to_string(),
                label: None,
                context_window: 8_192,
                max_tokens: 1_024,
            },
            thinking_level: Some("high".to_string()),
        }];
        let host = host_with(Some(FakeSession::new(snapshot)), &scratch.as_str()).await;
        let scoped = command_probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "reads the scope",
                    handler: (args, ctx) => ({
                        length: ctx.scopedModels.length,
                        provider: ctx.scopedModels[0].model.provider,
                        id: ctx.scopedModels[0].model.id,
                        level: ctx.scopedModels[0].thinkingLevel,
                    }),
                });
            }
        "##,
            "probe",
        )
        .await;
        assert_eq!(scoped["length"], 1.0, "{scoped}");
        assert_eq!(scoped["provider"], "beta", "{scoped}");
        assert_eq!(scoped["id"], "b", "{scoped}");
        assert_eq!(
            scoped["level"], "high",
            "a pinned level must survive the crossing: {scoped}"
        );
    });
}

/// `ctx.getSystemPromptOptions()` answers the session's own build inputs.
///
/// Command-context only upstream (`types.ts:357`), and a *diagnostic* read:
/// reconstructing the options in the shim would be a second assembly that
/// can disagree with the prompt the model actually received.
#[test]
fn get_system_prompt_options_answers_the_published_inputs() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("prompt-options");

        let mut snapshot = sample_snapshot();
        snapshot.system_prompt_options =
            Some(pi_extensions::session_state::SystemPromptOptionsInfo {
                custom_prompt: None,
                selected_tools: vec!["read".to_string(), "bash".to_string()],
                tool_snippets: [("read".to_string(), "read a file".to_string())]
                    .into_iter()
                    .collect(),
                prompt_guidelines: vec!["prefer non-interactive flags".to_string()],
                append_system_prompt: Some("be terse".to_string()),
                cwd: "/work".to_string(),
                context_files: vec![pi_extensions::session_state::SystemPromptContextFile {
                    path: "/work/AGENTS.md".to_string(),
                    content: "rules".to_string(),
                }],
                skills: vec![pi_extensions::session_state::SystemPromptSkill {
                    name: "review".to_string(),
                    description: "review code".to_string(),
                }],
            });
        let host = host_with(Some(FakeSession::new(snapshot)), &scratch.as_str()).await;
        let seen = command_probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "reads the prompt inputs",
                    handler: (args, ctx) => {
                        const options = ctx.getSystemPromptOptions();
                        return {
                            cwd: options.cwd,
                            tools: options.selectedTools,
                            snippet: options.toolSnippets.read,
                            guidelines: options.promptGuidelines,
                            appended: options.appendSystemPrompt,
                            contextFile: options.contextFiles[0].path,
                            skill: options.skills[0].name,
                        };
                    },
                });
            }
        "##,
            "probe",
        )
        .await;
        assert_eq!(seen["cwd"], "/work", "{seen}");
        assert_eq!(seen["tools"], serde_json::json!(["read", "bash"]), "{seen}");
        assert_eq!(seen["snippet"], "read a file", "{seen}");
        assert_eq!(seen["appended"], "be terse", "{seen}");
        assert_eq!(seen["contextFile"], "/work/AGENTS.md", "{seen}");
        assert_eq!(seen["skill"], "review", "{seen}");

        // A host that published none refuses rather than answering a hollow
        // object: upstream's return type has no "unknown" member, so an
        // empty tool list would be a wrong answer, not a missing one.
        let host = host_with(Some(FakeSession::new(sample_snapshot())), &scratch.as_str()).await;
        host.load(
            entry_at("probe", "/tmp/pi_session_state/prompt-options.mjs"),
            r##"
            export default function (pi) {
                pi.registerCommand("probe", {
                    description: "reads the prompt inputs",
                    handler: (args, ctx) => {
                        try {
                            ctx.getSystemPromptOptions();
                            return { outcome: "answered" };
                        } catch (error) {
                            return { outcome: "threw", message: error && error.message };
                        }
                    },
                });
            }
        "##,
        )
        .await
        .expect("load probe");
        let refused = host
            .execute_command("probe", "", "tui", true, "/tmp")
            .await
            .expect("execute")
            .result;
        assert_eq!(refused["outcome"], "threw", "{refused}");
        assert!(
            refused["message"]
                .as_str()
                .unwrap_or_default()
                .contains("no system-prompt options"),
            "{refused}"
        );
    });
}
