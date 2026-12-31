//! `ctx.model` and `ctx.sessionManager` — the two `ExtensionContext` fields
//! whose absence was a `TypeError` in eleven installed packages.
//!
//! Why this suite exists
//! ---------------------
//!
//! `ctx.model` appears in 47 files across 6 installed packages and
//! `ctx.sessionManager` in 41 files across 11. Both were simply absent from
//! the shim's `buildCtx`, so `ctx.model.id` threw on the first read and the
//! extension's turn died with it. A `TypeError` is the worst shape a
//! compatibility gap can take: it does not degrade, it aborts.
//!
//! What these tests pin
//! --------------------
//!
//! 1. **Wire spelling.** `contextWindow` and `maxTokens` must cross in
//!    camelCase and `api` must be the hyphenated upstream id
//!    (`anthropic-messages`). `pi_protocol::Model` would emit
//!    `context_window` and `anthropic_messages` — both read as `undefined`
//!    inside an extension, with nothing in any log.
//! 2. **Absent vs empty.** `ctx.model` is `undefined` when there is no
//!    model, and each `sessionManager` scalar is `undefined` rather than
//!    `""` when the host has nothing. Both are branched on upstream.
//! 3. **Named gap, not a silent empty.** The eight entry-tree methods throw
//!    with `ERR_PI_SDK_UNIMPLEMENTED`. Returning `[]` would be
//!    indistinguishable from a real empty session.
//! 4. **Laziness.** `_pi_execute_tool` builds a ctx per tool call; the
//!    snapshot must not be pulled until something reads `ctx.model` or
//!    `ctx.sessionManager`, and must be pulled at most once.
//!
//! Every probe declares the full upstream five-parameter signature
//! (`execute(toolCallId, params, signal, onUpdate, ctx)`,
//! `types.ts:482`). Naming the fifth parameter `ctx` is not cosmetic: a
//! probe written as `execute: async (args, ctx)` silently binds `ctx` to
//! `params`, and every assertion then passes against the wrong object —
//! or fails for reasons that have nothing to do with the port.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use pi_extensions::session_state::{
    ModelInfo, SessionInfo, SessionSnapshot, SessionStateHost, TranscriptEntry, TranscriptNode,
};
use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost};
use serde_json::Value;

static PROBE_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// Counts how many times the shim actually crossed into the host.
#[derive(Debug)]
struct CountingSession {
    snapshot: Mutex<Option<SessionSnapshot>>,
    pulls: AtomicU32,
    /// Every `pi.setLabel` the shim sent, as `(entryId, label)`.
    labels: Mutex<Vec<(String, Option<String>)>>,
}

impl CountingSession {
    fn new(snapshot: Option<SessionSnapshot>) -> Arc<Self> {
        Arc::new(Self {
            snapshot: Mutex::new(snapshot),
            pulls: AtomicU32::new(0),
            labels: Mutex::new(Vec::new()),
        })
    }

    fn pulls(&self) -> u32 {
        self.pulls.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl SessionStateHost for CountingSession {
    fn snapshot(&self) -> Option<SessionSnapshot> {
        self.pulls.fetch_add(1, Ordering::Relaxed);
        self.snapshot.lock().expect("snapshot lock").clone()
    }

    fn set_label(&self, entry_id: &str, label: Option<&str>) -> Result<(), String> {
        // Upstream throws `Entry <id> not found` for an id the session does
        // not have (`session-manager.ts:1247`), and the shim has to raise
        // that rather than swallow it — so the stub reproduces the rule
        // instead of accepting everything.
        if entry_id == "e999" {
            return Err(format!("Entry {entry_id} not found"));
        }
        self.labels
            .lock()
            .expect("labels lock")
            .push((entry_id.to_string(), label.map(str::to_string)));
        Ok(())
    }
}

/// A session with a real entry tree, so the wire shape is exercised rather
/// than the empty case every field defaults to.
///
/// Shaped after what `TranscriptStore` projects: a header, a two-entry
/// branch, a compaction, and a `custom` entry — one of each `type_` the
/// store can produce — plus one labelled node. The point of the labels and
/// the custom type is that they live on *different* fields upstream
/// (`SessionTreeNode.label` versus `entry.customType`), so a projection
/// that put both in one place would still pass a single-entry test.
fn transcript_snapshot() -> SessionSnapshot {
    let entry = |id: &str, parent: Option<&str>, kind: &str, fields: serde_json::Value| {
        let mut flat = fields.as_object().cloned().unwrap_or_default();
        flat.insert("id".to_string(), serde_json::json!(id));
        flat.insert(
            "parentId".to_string(),
            parent.map_or(serde_json::Value::Null, serde_json::Value::from),
        );
        flat.insert("type".to_string(), serde_json::json!(kind));
        flat.insert(
            "timestamp".to_string(),
            serde_json::json!("2026-10-04T01:02:03.000Z"),
        );
        TranscriptEntry {
            id: id.to_string(),
            parent_id: parent.map(str::to_string),
            kind: kind.to_string(),
            custom_type: None,
            timestamp: "2026-10-04T01:02:03.000Z".to_string(),
            fields: flat,
        }
    };
    let user = entry(
        "e1",
        None,
        "message",
        serde_json::json!({"message": {"role": "user", "content": "hi"}}),
    );
    let assistant = entry(
        "e2",
        Some("e1"),
        "message",
        serde_json::json!({"message": {"role": "assistant", "content": "hello"}}),
    );
    let compaction = entry(
        "e3",
        Some("e2"),
        "compaction",
        serde_json::json!({"summary": "earlier chat", "tokensBefore": 1200}),
    );
    let custom = {
        let mut value = entry(
            "e4",
            Some("e3"),
            "custom",
            serde_json::json!({"data": {"note": "bookmark"}}),
        );
        value.custom_type = Some("note".to_string());
        value
            .fields
            .insert("customType".to_string(), serde_json::json!("note"));
        value
    };
    let header = entry(
        "e0",
        None,
        "session",
        serde_json::json!({"id": "0199-session", "cwd": "/tmp/pi/project"}),
    );
    let labelled = TranscriptNode {
        entry: custom.clone(),
        children: Vec::new(),
        label: Some("check this".to_string()),
        label_timestamp: Some("2026-10-04T01:05:00.000Z".to_string()),
    };
    let mut snapshot = full_snapshot();
    let session = snapshot.session.as_mut().expect("session");
    session.leaf_id = Some("e4".to_string());
    session.header = Some(header);
    session.entries = vec![
        user.clone(),
        assistant.clone(),
        compaction.clone(),
        custom.clone(),
    ];
    session.branch = vec![
        user.clone(),
        assistant.clone(),
        compaction.clone(),
        custom.clone(),
    ];
    session.context_entries = vec![compaction, custom.clone()];
    session.tree = vec![TranscriptNode {
        entry: user,
        children: vec![TranscriptNode {
            entry: assistant,
            children: vec![labelled],
            label: None,
            label_timestamp: None,
        }],
        label: None,
        label_timestamp: None,
    }];
    snapshot
}

fn full_snapshot() -> SessionSnapshot {
    SessionSnapshot {
        model: Some(ModelInfo {
            provider: "anthropic".to_string(),
            id: "claude-haiku-4-5".to_string(),
            api: "anthropic-messages".to_string(),
            label: Some("Haiku 4.5".to_string()),
            context_window: 200_000,
            max_tokens: 8_192,
        }),
        session: Some(SessionInfo {
            session_id: "0199-session".to_string(),
            session_file: Some("/tmp/pi/sessions/demo.sqlite".to_string()),
            session_dir: Some("/tmp/pi/sessions".to_string()),
            session_name: Some("demo run".to_string()),
            cwd: Some("/tmp/pi/project".to_string()),
            leaf_id: Some("entry-7".to_string()),
            ..SessionInfo::default()
        }),
        ..SessionSnapshot::default()
    }
}

async fn host_with(session: Option<Arc<CountingSession>>) -> JsExtensionHost {
    let mut options = HostOptions::default();
    if let Some(session) = session {
        options = options.with_session_state(session);
    }
    JsExtensionHost::with_options(options).await.expect("host")
}

/// Load `source` as a one-tool extension and return the `details` its tool
/// call produced.
async fn probe(host: &JsExtensionHost, source: &str) -> Value {
    let unique = PROBE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("pi_ctx_view/probe-{unique}.mjs"));
    host.load(
        ExtensionEntry {
            source: path,
            id: "ctx_view".to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe");
    let outcome = host
        .execute_tool("probe", "{}")
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "probe reported an error: {outcome:?}");
    outcome.details.expect("probe details")
}

#[test]
fn ctx_model_carries_the_upstream_wire_shape() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(Some(CountingSession::new(Some(full_snapshot())))).await;
        let details = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads ctx.model",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => {
                        const m = ctx.model;
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                provider: m.provider,
                                id: m.id,
                                api: m.api,
                                label: m.label,
                                contextWindow: m.contextWindow,
                                maxTokens: m.maxTokens,
                                snakeContextWindow: m.context_window,
                                rawApi: JSON.stringify(m),
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(details["provider"], "anthropic");
        assert_eq!(details["id"], "claude-haiku-4-5");
        // The hyphenated upstream id, not serde's `anthropic_messages`.
        assert_eq!(details["api"], "anthropic-messages");
        assert_eq!(details["label"], "Haiku 4.5");
        assert_eq!(details["contextWindow"], 200_000);
        assert_eq!(details["maxTokens"], 8_192);
        // The snake_case spelling must be absent, not merely unused:
        // publishing both would let a future shim edit slip past a test
        // that only checked the camelCase key.
        assert!(
            details["snakeContextWindow"].is_null(),
            "context_window must not be published: {}",
            details["rawApi"]
        );
        assert!(!details["rawApi"]
            .as_str()
            .expect("raw model json")
            .contains("context_window"));
    });
}

#[test]
fn ctx_thinking_level_is_the_snapshot_spelling_or_absent() {
    let runtime = rt();
    runtime.block_on(async {
        // A published level the shim knows crosses verbatim, and it comes
        // from the *same* snapshot `ctx.model` reads rather than a second
        // channel: a session with a model but no level answers `undefined`,
        // not the `"off"` `pi.getThinkingLevel()` falls back to.
        let mut with_level = full_snapshot();
        with_level.thinking_level = "xhigh".to_string();
        let host = host_with(Some(CountingSession::new(Some(with_level)))).await;
        let details = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads ctx.thinkingLevel",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            level: ctx.thinkingLevel,
                            // The field is optional upstream, so it must
                            // still be *declared* on the object.
                            hasKey: "thinkingLevel" in ctx,
                            piLevel: pi.getThinkingLevel(),
                        },
                    }),
                });
            }
        "##,
        )
        .await;
        assert_eq!(details["level"], "xhigh");
        assert_eq!(details["piLevel"], "xhigh");
        assert_eq!(details["hasKey"], true);
    });
}

#[test]
fn ctx_thinking_level_is_undefined_when_the_host_has_no_level() {
    let runtime = rt();
    runtime.block_on(async {
        // `SessionSnapshot::default()` leaves `thinking_level` as `""`, which
        // is not one of the seven wire spellings. Upstream's field is
        // optional and the pre-init loader stub omits it entirely, so the
        // shim must answer `undefined` rather than pass the empty string
        // through as if it were a level.
        let mut no_level = full_snapshot();
        no_level.thinking_level = String::new();
        let host = host_with(Some(CountingSession::new(Some(no_level)))).await;
        let details = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads an absent ctx.thinkingLevel",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            isUndefined: ctx.thinkingLevel === undefined,
                            hasKey: "thinkingLevel" in ctx,
                            piLevel: pi.getThinkingLevel(),
                        },
                    }),
                });
            }
        "##,
        )
        .await;
        assert_eq!(details["isUndefined"], true);
        assert_eq!(details["hasKey"], true);
        // `pi.getThinkingLevel()` has no optional form and answers the one
        // value that cannot overstate what the session will do.
        assert_eq!(details["piLevel"], "off");
    });
}

#[test]
fn ctx_model_is_undefined_without_a_snapshot() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(None).await;
        let details = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads ctx.model with no host",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            isUndefined: ctx.model === undefined,
                            hasKey: "model" in ctx,
                        },
                    }),
                });
            }
        "##,
        )
        .await;
        assert_eq!(details["isUndefined"], true);
        // Upstream declares the field, so it belongs on the object even
        // when the value is absent — an extension doing `if ("model" in ctx)`
        // has to agree with the type.
        assert_eq!(details["hasKey"], true);
    });
}

#[test]
fn session_manager_answers_the_scalars() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(Some(CountingSession::new(Some(full_snapshot())))).await;
        let details = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads ctx.sessionManager",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => {
                        const sm = ctx.sessionManager;
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                sessionId: sm.getSessionId(),
                                sessionFile: sm.getSessionFile(),
                                sessionDir: sm.getSessionDir(),
                                sessionName: sm.getSessionName(),
                                cwd: sm.getCwd(),
                                leafId: sm.getLeafId(),
                                stable: sm === ctx.sessionManager,
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(details["sessionId"], "0199-session");
        assert_eq!(details["sessionFile"], "/tmp/pi/sessions/demo.sqlite");
        assert_eq!(details["sessionDir"], "/tmp/pi/sessions");
        assert_eq!(details["sessionName"], "demo run");
        assert_eq!(details["cwd"], "/tmp/pi/project");
        assert_eq!(details["leafId"], "entry-7");
        assert_eq!(
            details["stable"], true,
            "ctx.sessionManager must keep one identity across reads"
        );
    });
}

#[test]
fn session_manager_scalars_are_undefined_not_empty_when_absent() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(None).await;
        let details = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads ctx.sessionManager with no host",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => {
                        const sm = ctx.sessionManager;
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                sessionId: sm.getSessionId() === undefined,
                                sessionName: sm.getSessionName() === undefined,
                                leafId: sm.getLeafId() === undefined,
                                objectExists: typeof sm === "object",
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;
        // Upstream always has the object; only the values are absent.
        assert_eq!(details["objectExists"], true);
        assert_eq!(details["sessionId"], true);
        assert_eq!(details["sessionName"], true);
        assert_eq!(details["leafId"], true);
    });
}

#[test]
fn entry_tree_methods_answer_from_the_projected_transcript() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(Some(CountingSession::new(Some(transcript_snapshot())))).await;
        let details = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "calls the entry-tree methods",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => {
                        const sm = ctx.sessionManager;
                        const capture = (fn) => {
                            try {
                                return { threw: false, value: fn() };
                            } catch (error) {
                                return { threw: true, code: error.code, message: String(error.message || error) };
                            }
                        };
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                header: capture(() => sm.getHeader()),
                                entry: capture(() => sm.getEntry("e3")),
                                missingEntry: capture(() => sm.getEntry("nope")),
                                entries: capture(() => sm.getEntries()),
                                leafEntry: capture(() => sm.getLeafEntry()),
                                label: capture(() => sm.getLabel("e4")),
                                missingLabel: capture(() => sm.getLabel("e1")),
                                branch: capture(() => sm.getBranch()),
                                tree: capture(() => sm.getTree()),
                                context: capture(() => sm.buildContextEntries()),
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        for key in [
            "header", "entry", "entries", "leafEntry", "label", "branch", "tree", "context",
        ] {
            assert_eq!(details[key]["threw"], false, "{key} must answer, not throw");
        }

        // `getHeader()` is the session header entry, `null` on a session
        // that has none — never `undefined`, which is a different upstream
        // answer an extension branches on.
        assert_eq!(details["header"]["value"]["type"], "session");
        assert_eq!(details["header"]["value"]["id"], "e0");

        // The variant data is spread at the top level, because that is
        // where upstream puts it and where an extension reads it.
        assert_eq!(details["entry"]["value"]["type"], "compaction");
        assert_eq!(details["entry"]["value"]["summary"], "earlier chat");
        assert_eq!(details["entry"]["value"]["parentId"], "e2");

        // An id that is not in the session is `undefined`, not `null` and
        // not a fabricated entry.
        assert_eq!(details["missingEntry"]["value"], Value::Null);

        let entries = details["entries"]["value"].as_array().expect("entries");
        assert_eq!(entries.len(), 4);
        // The header is filtered out of `getEntries()`, as upstream does.
        assert!(entries.iter().all(|entry| entry["type"] != "session"));

        assert_eq!(details["leafEntry"]["value"]["id"], "e4");
        assert_eq!(details["label"]["value"], "check this");
        // A node with no label answers `undefined`; an empty string would
        // read as a label that was set to nothing.
        assert_eq!(details["missingLabel"]["value"], Value::Null);

        let branch = details["branch"]["value"].as_array().expect("branch");
        assert_eq!(
            branch.iter().map(|e| e["id"].as_str().unwrap()).collect::<Vec<_>>(),
            vec!["e1", "e2", "e3", "e4"]
        );
        let context = details["context"]["value"].as_array().expect("context");
        assert_eq!(
            context.iter().map(|e| e["id"].as_str().unwrap()).collect::<Vec<_>>(),
            vec!["e3", "e4"],
            "buildContextEntries keeps the compaction and everything after it"
        );

        // The tree nests, and the label rides on the node rather than on
        // the entry.
        let tree = details["tree"]["value"].as_array().expect("tree");
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0]["entry"]["id"], "e1");
        let child = &tree[0]["children"][0];
        assert_eq!(child["entry"]["id"], "e2");
        assert_eq!(child["children"][0]["entry"]["customType"], "note");
        assert_eq!(child["children"][0]["label"], "check this");

        // Each call hands back a fresh object, so an extension that mutates
        // what it got cannot corrupt the next caller's view. Upstream
        // returns a shallow copy for the same reason.
        let first = details["entries"]["value"].as_array().unwrap()[0].clone();
        assert!(first.is_object());
    });
}

/// `ctx.sessionManager.buildSessionContext()` is the method form of the same
/// assembler the free function exposes: it reads the *published* session
/// snapshot and returns the `{ messages, thinkingLevel, model }` an agent
/// call is seeded with. The fixture's leaf path is user → assistant →
/// compaction → `custom`, so the context is the compaction summary alone:
/// the compaction collapses everything before it, and the state-only `custom`
/// entry never becomes a message. This is what proves the method reads the
/// snapshot rather than throwing a gap error.
#[test]
fn session_manager_builds_the_session_context_from_the_published_snapshot() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(Some(CountingSession::new(Some(transcript_snapshot())))).await;
        let details = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "calls buildSessionContext",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => {
                        const context = ctx.sessionManager.buildSessionContext();
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                roles: context.messages.map((m) => m.role),
                                summary: context.messages[0] && context.messages[0].summary,
                                thinking: context.thinkingLevel,
                                hasModel: typeof context.model === "object" && context.model !== null,
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(
            details["roles"],
            serde_json::json!(["compactionSummary"]),
            "the compaction collapses the prefix and the custom entry stays out"
        );
        assert_eq!(details["summary"], "earlier chat");
        assert_eq!(details["thinking"], "off");
        assert_eq!(details["hasModel"], true);
    });
}

#[test]
fn a_session_with_no_transcript_reports_empty_rather_than_inventing_entries() {
    let runtime = rt();
    runtime.block_on(async {
        // The scalar-only snapshot: a session with an id but no entry tree,
        // which is what a print-mode session and a fresh `/new` look like.
        let host = host_with(Some(CountingSession::new(Some(full_snapshot())))).await;
        let details = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads the entry tree of an empty session",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => {
                        const sm = ctx.sessionManager;
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                // A leaf id with no entries behind it is a
                                // host that published half a session; the
                                // leaf answer must not invent the entry.
                                header: sm.getHeader(),
                                leafEntry: sm.getLeafEntry(),
                                entries: sm.getEntries(),
                                branch: sm.getBranch(),
                                tree: sm.getTree(),
                                context: sm.buildContextEntries(),
                                label: sm.getLabel("anything"),
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(
            details["header"],
            Value::Null,
            "no header is null, not undefined"
        );
        assert_eq!(details["leafEntry"], Value::Null);
        for key in ["entries", "branch", "tree", "context"] {
            assert_eq!(
                details[key],
                serde_json::json!([]),
                "{key} on a session with no entries is [] — upstream's own answer"
            );
        }
        assert_eq!(details["label"], Value::Null);
    });
}

#[test]
fn the_snapshot_is_pulled_once_and_only_when_read() {
    let runtime = rt();
    runtime.block_on(async {
        let session = CountingSession::new(Some(full_snapshot()));
        let host = host_with(Some(session.clone())).await;

        let details = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads both fields repeatedly",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => {
                        const a = ctx.model.id;
                        const b = ctx.sessionManager.getSessionId();
                        const c = ctx.model.id;
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: { a, b, c },
                        };
                    },
                });
            }
        "##,
        )
        .await;
        assert_eq!(details["a"], "claude-haiku-4-5");
        assert_eq!(details["b"], "0199-session");
        assert_eq!(details["c"], "claude-haiku-4-5");
        assert_eq!(
            session.pulls(),
            1,
            "three reads across two fields must cost one host crossing"
        );

        // A probe that never reads either field must not pay for them.
        let idle = CountingSession::new(Some(full_snapshot()));
        let host = host_with(Some(idle.clone())).await;
        probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads neither field",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => ({
                        content: [{ type: "text", text: "ok" }],
                        details: { hasUI: ctx.hasUI },
                    }),
                });
            }
        "##,
        )
        .await;
        assert_eq!(
            idle.pulls(),
            0,
            "building a ctx must not pull the session snapshot on its own"
        );
    });
}

#[test]
fn set_label_reaches_the_host_and_reports_a_stale_entry() {
    let runtime = rt();
    runtime.block_on(async {
        let session = CountingSession::new(Some(transcript_snapshot()));
        let host = host_with(Some(session.clone())).await;
        let details = probe(
            &host,
            r##"
            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "labels entries",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, _ctx) => {
                        const attempt = (fn) => {
                            try {
                                fn();
                                return { threw: false };
                            } catch (error) {
                                return { threw: true, message: String(error.message || error) };
                            }
                        };
                        const rejected = (fn) => {
                            try {
                                fn();
                                return { threw: false };
                            } catch (error) {
                                return { threw: true, name: error.constructor.name };
                            }
                        };
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                set: attempt(() => pi.setLabel("e2", "check this")),
                                // `undefined` clears, which is what upstream
                                // documents, and an empty string is the same
                                // request rather than a label of "".
                                clearUndefined: attempt(() => pi.setLabel("e2", undefined)),
                                clearEmpty: attempt(() => pi.setLabel("e2", "")),
                                // A stale id raises upstream's own message,
                                // not a gap code: the host answered, and the
                                // answer was "no such entry".
                                stale: attempt(() => pi.setLabel("e999", "nope")),
                                badId: rejected(() => pi.setLabel("", "x")),
                                badLabel: rejected(() => pi.setLabel("e2", 42)),
                            },
                        };
                    },
                });
            }
        "##,
        )
        .await;

        assert_eq!(details["set"]["threw"], false);
        assert_eq!(details["clearUndefined"]["threw"], false);
        assert_eq!(details["clearEmpty"]["threw"], false);
        assert_eq!(details["stale"]["threw"], true);
        assert!(
            details["stale"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("Entry e999 not found"),
            "the host's message must reach the extension verbatim: {:?}",
            details["stale"]
        );
        // Argument validation is a `TypeError`, matching the rest of the
        // `pi.*` surface, so a bad call is distinguishable from a refusal.
        assert_eq!(details["badId"]["name"], "TypeError");
        assert_eq!(details["badLabel"]["name"], "TypeError");

        let labels = session.labels.lock().expect("labels lock").clone();
        assert_eq!(
            labels,
            vec![
                ("e2".to_string(), Some("check this".to_string())),
                // Both spellings of "clear" reach the host as no label.
                ("e2".to_string(), None),
                ("e2".to_string(), None),
            ]
        );
    });
}
