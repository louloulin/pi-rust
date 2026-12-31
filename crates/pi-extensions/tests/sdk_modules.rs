//! `@earendil-works/*` SDK virtual module tests — LUM-1120.
//!
//! Upstream extensions import pi's own SDK packages (`pi-tui`,
//! `pi-coding-agent`, `pi-ai`, …), not just Node builtins. The shim ships
//! them as virtual modules registered under `@earendil-works/<pkg>`, the
//! historical `@mariozechner/<pkg>` scope and the bare package name. These
//! tests drive that surface through the real host: an extension registered
//! from source, executed through [`JsExtensionHost::execute_tool`], with a
//! scratch directory standing in for the session working tree.
//!
//! The suite checks three things:
//!
//! 1. the modules load and the helpers/components actually work;
//! 2. a name the shim does not implement throws a *named* error, a name the
//!    module never declared reads as `undefined` the way a real ESM namespace
//!    object does, and the module protocol names stay inert;
//! 3. every value import in the upstream examples is implemented or a
//!    documented gap — read from `globalThis.__pi_sdk_manifest()` rather
//!    than restated here, so the shim stays the source of truth.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// A unique scratch directory, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_sdk_modules/{}-{name}-{unique}",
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

async fn host_with_cwd(cwd: &str) -> JsExtensionHost {
    JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        ..HostOptions::default()
    })
    .await
    .expect("host")
}

/// One extension exercising the three SDK specifiers plus the alias
/// spellings. Every assertion is packed into one `details` object so a
/// single tool call covers the surface.
#[test]
fn sdk_modules_load_and_exercise_the_upstream_surface() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("surface");
        let host = host_with_cwd(&scratch.as_str()).await;

        let source = r##"
            import {
                Box, CURSOR_MARKER, Container, Key, Markdown, SelectList, SettingsList,
                Spacer, Text, fuzzyFilter, getMarkdownTheme, hyperlink, isKeyRelease,
                matchesKey, parseKey, truncateToWidth, visibleWidth, wrapTextWithAnsi,
            } from "@earendil-works/pi-tui";
            import {
                BorderedLoader, CONFIG_DIR_NAME, DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES,
                DynamicBorder, VERSION, convertToLlm, defineTool, formatSize, getAgentDir,
                parseFrontmatter, serializeConversation, stripFrontmatter, truncateHead,
                truncateLine,
            } from "@earendil-works/pi-coding-agent";
            import { StringEnum, Type, calculateCost, contentText, uuidv7 } from "@earendil-works/pi-ai";
            import * as tuiAlias from "@mariozechner/pi-tui";
            import * as bareTui from "pi-tui";
            import { Text as BareText } from "pi-tui";
            import * as compat from "@earendil-works/pi-ai/compat";
            import * as agentCore from "@earendil-works/pi-agent-core";

            export default function (pi) {
                pi.registerTool({
                    name: "sdk_probe",
                    label: "sdk probe",
                    description: "exercises the @earendil-works/* virtual modules",
                    parameters: { type: "object", properties: {} },
                    execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => {
                        const rendered = new Text("hello world", 1, 1).render(10);
                        const box = new Box(1, 0);
                        box.addChild(new Text("hi", 0, 0));
                        const container = new Container();
                        container.addChild(new Spacer(2));
                        const md = new Markdown("# Title\n\n- item\n\n`code`", 0, 0, getMarkdownTheme());
                        const list = new SelectList(
                            [{ value: "a", label: "alpha" }, { value: "b", label: "beta" }],
                            5,
                            tuiAlias.getSelectListTheme(),
                        );
                        const settings = new SettingsList(
                            [{ id: "x", label: "X", currentValue: "1", values: ["1", "2"] }],
                            5,
                            tuiAlias.getSettingsListTheme(),
                            function () { settings.changed = true; },
                            function () {},
                        );
                        settings.handleInput("\r");
                        const loader = new BorderedLoader(undefined, undefined, "loading");
                        const border = new DynamicBorder();
                        const fm = parseFrontmatter("---\nname: demo\n---\nbody");
                        const head = truncateHead("a\nb\nc", { maxLines: 2 });
                        const line = truncateLine("abcdef", 3);
                        const usage = { input: 1000000, output: 500000, cacheRead: 0, cacheWrite: 0, cost: {} };
                        const cost = calculateCost(
                            { cost: { input: 3, output: 15, cacheRead: 0, cacheWrite: 0 } },
                            usage,
                        );
                        const tool = defineTool({ name: "t" });
                        const llm = convertToLlm([
                            { role: "bashExecution", command: "ls", output: "f", exitCode: 0, cancelled: false, truncated: false, timestamp: 1 },
                        ]);
                        const uuid = uuidv7(1700000000000);
                        const enumSchema = StringEnum(["a", "b"], { description: "pick" });

                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                renderedLines: rendered.length,
                                renderedWidth: visibleWidth(rendered[1]),
                                boxWidth: visibleWidth(box.render(10)[0]),
                                containerLines: container.render(5).length,
                                mdHasTitle: md.render(30).join("\n").indexOf("Title") !== -1,
                                mdHasCode: md.render(30).join("\n").indexOf("code") !== -1,
                                listSelected: list.getSelectedItem().value,
                                settingsValue: settings.getSelectedItem().currentValue,
                                settingsChanged: settings.changed === true,
                                loaderSignal: loader.signal instanceof AbortSignal,
                                loaderRendered: loader.render(20).join("\n").indexOf("loading") !== -1,
                                borderWidth: visibleWidth(border.render(4)[0]),
                                fmName: fm.frontmatter.name,
                                fmBody: fm.body,
                                strippedBody: stripFrontmatter("---\na: 1\n---\nbody"),
                                headContent: head.content,
                                headTruncatedBy: head.truncatedBy,
                                headOutputLines: head.outputLines,
                                lineText: line.text,
                                configDir: CONFIG_DIR_NAME,
                                version: VERSION,
                                maxLines: DEFAULT_MAX_LINES,
                                maxBytes: DEFAULT_MAX_BYTES,
                                size512: formatSize(512),
                                size2048: formatSize(2048),
                                agentDirOk: getAgentDir().indexOf("agent") !== -1,
                                costTotal: cost.total,
                                llmRoles: llm.map((m) => m.role),
                                serialized: serializeConversation([{ role: "user", content: "hi" }]),
                                contentText: contentText([{ type: "text", text: "a" }, { type: "image" }, { type: "text", text: "b" }]),
                                uuid,
                                enumType: enumSchema.type,
                                enumValues: enumSchema.enum,
                                typeUnsafe: typeof Type.Unsafe,
                                toolName: tool.name,
                                aliasSameObject: tuiAlias.Text === Text && bareTui.Text === Text && BareText === Text,
                                compatResolves: typeof compat === "object",
                                agentCoreResolves: typeof agentCore === "object",
                                keyUp: Key.up,
                                parsedUp: parseKey("\x1b[A"),
                                matchesDown: matchesKey("\x1b[B", Key.down),
                                releaseFlag: isKeyRelease("\x1b[97;1:3u"),
                                fuzzy: fuzzyFilter([{ n: "alpha" }, { n: "beta" }], "bt", (i) => i.n).map((i) => i.n),
                                truncated: truncateToWidth("hello world", 8),
                                wrapped: wrapTextWithAnsi("aaa bbb ccc", 7),
                                link: hyperlink("x", "http://a"),
                                cursorWidth: visibleWidth(CURSOR_MARKER),
                            },
                        };
                    },
                });
            }
        "##;

        host.load(entry_at("sdk_probe", "/tmp/pi_sdk_modules/surface.mjs"), source)
            .await
            .expect("load sdk probe extension");

        let outcome = host
            .execute_tool("sdk_probe", &json!({}).to_string())
            .await
            .expect("execute sdk probe");
        assert!(!outcome.is_error, "{outcome:?}");
        let d = outcome.details.expect("details");

        // pi-tui components
        assert_eq!(d["renderedLines"], 4, "2 wrapped content lines + paddingY");
        assert_eq!(d["renderedWidth"], 10);
        assert_eq!(d["boxWidth"], 10);
        assert_eq!(d["containerLines"], 2);
        assert_eq!(d["mdHasTitle"], true);
        assert_eq!(d["mdHasCode"], true);
        assert_eq!(d["listSelected"], "a");
        assert_eq!(d["settingsValue"], "2", "Enter advances to the next value");
        assert_eq!(d["settingsChanged"], true);
        assert_eq!(d["loaderSignal"], true);
        assert_eq!(d["loaderRendered"], true);
        assert_eq!(d["borderWidth"], 4);

        // pi-coding-agent helpers
        assert_eq!(d["fmName"], "demo");
        assert_eq!(d["fmBody"], "body");
        assert_eq!(d["strippedBody"], "body");
        assert_eq!(d["headContent"], "a\nb");
        assert_eq!(d["headTruncatedBy"], "lines");
        assert_eq!(d["headOutputLines"], 2);
        assert_eq!(d["lineText"], "abc... [truncated]");
        assert_eq!(d["configDir"], ".pi");
        assert_eq!(d["version"], "0.85.1-pi-rust");
        assert_eq!(d["maxLines"], 2000);
        assert_eq!(d["maxBytes"], 50 * 1024);
        assert_eq!(d["size512"], "512B");
        assert_eq!(d["size2048"], "2.0KB");
        assert_eq!(d["agentDirOk"], true);
        assert_eq!(d["serialized"], "[User]: hi");

        // pi-ai helpers
        assert_eq!(d["costTotal"], 10.5);
        assert_eq!(d["llmRoles"], json!(["user"]));
        assert_eq!(d["contentText"], "a\nb");
        let uuid = d["uuid"].as_str().expect("uuid string");
        assert_eq!(uuid.len(), 36, "uuidv7 shape: {uuid}");
        assert_eq!(uuid.as_bytes()[14], b'7', "uuidv7 version nibble: {uuid}");
        assert!(
            matches!(uuid.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "uuidv7 variant nibble: {uuid}"
        );
        assert!(uuid.starts_with("018bcfe5"), "uuidv7 timestamp: {uuid}");
        assert_eq!(d["enumType"], "string");
        assert_eq!(d["enumValues"], json!(["a", "b"]));
        assert_eq!(d["typeUnsafe"], "function");
        assert_eq!(d["toolName"], "t");

        // every alias spelling is the same object; the gap-only modules resolve
        assert_eq!(d["aliasSameObject"], true);
        assert_eq!(d["compatResolves"], true);
        assert_eq!(d["agentCoreResolves"], true);

        // keys / geometry
        assert_eq!(d["keyUp"], "up");
        assert_eq!(d["parsedUp"], "up");
        assert_eq!(d["matchesDown"], true);
        assert_eq!(d["releaseFlag"], true);
        assert_eq!(d["fuzzy"], json!(["beta"]));
        // A cut is closed with a reset on both sides of the ellipsis, which
        // is upstream `truncateToWidth` and not the prelude's simplification
        // of it: the ellipsis must not inherit the colour of the text it
        // replaced. `visibleWidth` of the result is still 8.
        assert_eq!(d["truncated"], "hello\u{1b}[0m...\u{1b}[0m");
        assert_eq!(d["wrapped"], json!(["aaa bbb", "ccc"]));
        assert_eq!(d["link"], "\u{1b}]8;;http://a\u{1b}\\x\u{1b}]8;;\u{1b}\\");
        assert_eq!(d["cursorWidth"], 0);
    });
}

/// `buildSessionContext` is upstream's pure session-context assembler — the
/// name `pi-web-access` imports that would not link before the session stack
/// was bridged. It takes a whole entry tree (`entries`, a `leafId`, an
/// optional id index) and walks the leaf's path to the message list an agent
/// call is seeded with. Because it is pure over its argument, a plugin hands
/// it its *own* tree, so this builds trees by hand and pins the three things
/// the walk has to get right: a `custom` entry is extension state and stays
/// out of the messages, a `custom_message` entry becomes a `custom`-role
/// message, and a compaction drops the pre-compaction prefix while keeping
/// the entry from `firstKeptEntryId` onward.
#[test]
fn build_session_context_assembles_a_leaf_path() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("session-context");
        let host = host_with_cwd(&scratch.as_str()).await;

        let source = r##"
            import { buildSessionContext } from "@earendil-works/pi-coding-agent";

            export default function (pi) {
                pi.registerTool({
                    name: "session_context_probe",
                    label: "session context probe",
                    description: "exercises buildSessionContext over a hand-built entry tree",
                    parameters: { type: "object", properties: {} },
                    execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => {
                        const tree = [
                            { id: "e1", parentId: null, type: "message", timestamp: 1,
                              message: { role: "user", content: [{ type: "text", text: "hi" }] } },
                            { id: "e2", parentId: "e1", type: "custom", customType: "state",
                              timestamp: 2, data: { note: "ignored" } },
                            { id: "e3", parentId: "e2", type: "custom_message", customType: "inject",
                              content: "remember to run tests", display: true, timestamp: 3 },
                            { id: "e4", parentId: "e3", type: "message", timestamp: 4,
                              message: { role: "assistant", provider: "p", model: "m",
                                         content: [{ type: "text", text: "ok" }] } },
                        ];
                        const plain = buildSessionContext(tree, "e4");

                        const compacted = buildSessionContext([
                            { id: "c0", parentId: null, type: "message", timestamp: 1,
                              message: { role: "user", content: "dropped before compaction" } },
                            { id: "k", parentId: "c0", type: "message", timestamp: 2,
                              message: { role: "user", content: "kept tail" } },
                            { id: "cmp", parentId: "k", type: "compaction", summary: "sum",
                              tokensBefore: 10, firstKeptEntryId: "k", timestamp: 3 },
                            { id: "c3", parentId: "cmp", type: "message", timestamp: 4,
                              message: { role: "user", content: "after" } },
                        ], "c3");

                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                plainRoles: plain.messages.map((m) => m.role),
                                customType: plain.messages[1].customType,
                                customContent: plain.messages[1].content,
                                modelId: plain.model && plain.model.modelId,
                                thinking: plain.thinkingLevel,
                                compactRoles: compacted.messages.map((m) => m.role),
                                compactSummary: compacted.messages[0].summary,
                                compactDropped: compacted.messages.some(
                                    (m) => m.role === "user" && typeof m.content === "string"
                                        && m.content.indexOf("dropped") !== -1),
                            },
                        };
                    },
                });
            }
        "##;

        host.load(
            entry_at("session_context_probe", "/tmp/pi_sdk_modules/session_context.mjs"),
            source,
        )
        .await
        .expect("load session context probe extension");

        let outcome = host
            .execute_tool("session_context_probe", &json!({}).to_string())
            .await
            .expect("execute session context probe");
        assert!(!outcome.is_error, "{outcome:?}");
        let d = outcome.details.expect("details");

        // The state-only `custom` entry is skipped; the `custom_message`
        // becomes a `custom`-role message carrying its customType.
        assert_eq!(d["plainRoles"], json!(["user", "custom", "assistant"]));
        assert_eq!(d["customType"], "inject");
        assert_eq!(d["customContent"], "remember to run tests");
        // The assistant message on the path names the model the context was
        // built for, and an untouched tree reports the default thinking level.
        assert_eq!(d["modelId"], "m");
        assert_eq!(d["thinking"], "off");

        // Compaction drops the pre-compaction prefix but keeps the summary
        // entry and the tail from `firstKeptEntryId` onward.
        assert_eq!(
            d["compactRoles"],
            json!(["compactionSummary", "user", "user"])
        );
        assert_eq!(d["compactSummary"], "sum");
        assert_eq!(
            d["compactDropped"], false,
            "the message before firstKeptEntryId must not survive compaction"
        );
    });
}

/// The `pi-ai` event stream and the `pi-ai/compat` provider registry are pure
/// JS upstream (`utils/event-stream.ts` / `compat.ts`), so the shim backs them
/// without a host bridge. This is the surface the `custom-provider-*` upstream
/// examples use to plug a streaming implementation in.
#[test]
fn pi_ai_event_stream_and_compat_registry_match_upstream() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("event-stream");
        let host = host_with_cwd(&scratch.as_str()).await;

        let source = r##"
            import {
                AssistantMessageEventStream, EventStream, createAssistantMessageEventStream,
            } from "@earendil-works/pi-ai";
            import {
                // The built-in provider factories (LUM-1180 / LUM-1204) plus
                // the registry surface: all imported by value so a regression
                // that drops one fails at load, not at a `typeof` check.
                anthropicMessagesApi, azureOpenAIResponsesApi, completeSimple, getApiProvider,
                getApiProviders, googleGenerativeAIApi, openAICompletionsApi, openAIResponsesApi,
                registerApiProvider, registerBuiltInApiProviders,
                resetApiProviders, streamSimple, unregisterApiProviders,
            } from "@earendil-works/pi-ai/compat";

            export default function (pi) {
                pi.registerTool({
                    name: "event_probe",
                    label: "event probe",
                    description: "exercises the pi-ai event stream + compat provider registry",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, params, _signal, _onUpdate, _ctx) => {
                        const captured = {};

                        // Generic EventStream: completion predicate + result
                        // extractor, async iteration, idempotent push after done.
                        const numbers = new EventStream((n) => n >= 3, (n) => n * 10);
                        const iterator = numbers[Symbol.asyncIterator]();
                        const seen = [];
                        numbers.push(1);
                        numbers.push(2);
                        seen.push((await iterator.next()).value);
                        seen.push((await iterator.next()).value);
                        numbers.push(3);
                        numbers.push(99); // ignored: already complete
                        seen.push((await iterator.next()).value);
                        captured.eventDone = (await iterator.next()).done;
                        captured.eventSeen = seen;
                        captured.eventResult = await numbers.result();

                        // `for await` drains an ended stream.
                        const forAwaited = [];
                        const ended = new AssistantMessageEventStream();
                        ended.end("explicit");
                        for await (const event of ended) forAwaited.push(event);
                        captured.forAwaitCount = forAwaited.length;
                        captured.forAwaitResult = await ended.result();

                        // `createAssistantMessageEventStream` resolves on the
                        // terminal event and exposes the message / error payload.
                        const message = { role: "assistant", content: [{ type: "text", text: "hi" }] };
                        const stream = createAssistantMessageEventStream();
                        stream.push({ type: "text_delta", delta: "hi" });
                        stream.push({ type: "done", reason: "stop", message: message });
                        captured.assistantResultText = (await stream.result()).content[0].text;

                        const errorStream = createAssistantMessageEventStream();
                        errorStream.push({
                            type: "error",
                            reason: "error",
                            error: { role: "assistant", errorMessage: "boom" },
                        });
                        captured.assistantErrorText = (await errorStream.result()).errorMessage;

                        // compat registry: register, look up, stream, complete,
                        // unregister.
                        function makeStream() {
                            const s = createAssistantMessageEventStream();
                            s.push({
                                type: "done",
                                reason: "stop",
                                message: { role: "assistant", content: [{ type: "text", text: "registered" }] },
                            });
                            return s;
                        }
                        // `registerBuiltInApiProviders()` ran at module init,
                        // so every bridged api is already registered.
                        captured.builtinApis = getApiProviders().map((p) => p.api).sort();
                        captured.builtinFactoryTypes = [
                            typeof anthropicMessagesApi,
                            typeof openAIResponsesApi,
                            typeof openAICompletionsApi,
                            typeof googleGenerativeAIApi,
                            typeof azureOpenAIResponsesApi,
                            typeof registerBuiltInApiProviders,
                            typeof resetApiProviders,
                        ];
                        captured.builtinStreamReturn = Object.keys(anthropicMessagesApi()).sort();
                        registerApiProvider({ api: "shim-probe-api", stream: makeStream, streamSimple: makeStream }, "probe");
                        const model = { id: "probe-model", provider: "probe", api: "shim-probe-api" };
                        captured.streamText = (await streamSimple(model, { messages: [] }, {}).result()).content[0].text;
                        captured.completeText = (await completeSimple(model, { messages: [] }, {})).content[0].text;
                        captured.registryApi = getApiProvider("shim-probe-api").api;
                        captured.registryCount = getApiProviders().length;

                        let mismatch = null;
                        try {
                            getApiProvider("shim-probe-api").streamSimple(
                                { id: "x", provider: "p", api: "other-api" },
                                { messages: [] },
                                {},
                            );
                        } catch (err) {
                            mismatch = err.message;
                        }
                        captured.mismatch = mismatch;

                        let missing = null;
                        try {
                            streamSimple({ id: "x", provider: "p", api: "nope-api" }, { messages: [] }, {});
                        } catch (err) {
                            missing = err.message;
                        }
                        captured.missing = missing;

                        unregisterApiProviders("probe");
                        captured.registryAfterUnregister = getApiProviders().length;

                        // `resetApiProviders()` is the documented hard reset:
                        // everything goes, then the builtins come back.
                        registerApiProvider({ api: "shim-probe-api", stream: makeStream, streamSimple: makeStream }, "probe");
                        captured.probeBeforeReset = getApiProviders().length;
                        resetApiProviders();
                        captured.afterResetApis = getApiProviders().map((p) => p.api).sort();

                        return { content: [{ type: "text", text: "ok" }], details: captured };
                    },
                });
            }
        "##;

        host.load(entry_at("event_probe", "/tmp/pi_sdk_modules/events.mjs"), source)
            .await
            .expect("load event probe extension");

        let outcome = host
            .execute_tool("event_probe", &json!({}).to_string())
            .await
            .expect("execute event probe");
        assert!(!outcome.is_error, "{outcome:?}");
        let d = outcome.details.expect("details");

        assert_eq!(d["eventSeen"], json!([1, 2, 3]));
        assert_eq!(d["eventDone"], true);
        assert_eq!(d["eventResult"], 30, "extractResult runs on the terminal event");
        assert_eq!(d["forAwaitCount"], 0, "an ended stream has no pending events");
        assert_eq!(d["forAwaitResult"], "explicit", "end(result) resolves the result");
        assert_eq!(d["assistantResultText"], "hi");
        assert_eq!(d["assistantErrorText"], "boom");
        assert_eq!(d["streamText"], "registered");
        assert_eq!(d["completeText"], "registered");
        assert_eq!(d["registryApi"], "shim-probe-api");
        assert_eq!(d["registryCount"], 6, "five builtins + the probe");
        assert_eq!(
            d["builtinApis"],
            json!([
                "anthropic-messages",
                "azure-openai-responses",
                "google-generative-ai",
                "openai-completions",
                "openai-responses",
            ]),
            "registerBuiltInApiProviders runs at module init"
        );
        assert_eq!(
            d["builtinFactoryTypes"],
            json!(["function", "function", "function", "function", "function", "function", "function"]),
            "every bridged builtin provider factory is implemented"
        );
        assert_eq!(
            d["builtinStreamReturn"],
            json!(["stream", "streamSimple"]),
            "a builtin api hands back a ProviderStreams"
        );
        assert_eq!(
            d["mismatch"], "Mismatched api: other-api expected shim-probe-api",
            "a registered provider rejects a model from another api"
        );
        assert_eq!(d["missing"], "No API provider registered for api: nope-api");
        assert_eq!(
            d["registryAfterUnregister"], 5,
            "the builtins survive"
        );
        assert_eq!(d["probeBeforeReset"], 6);
        assert_eq!(
            d["afterResetApis"],
            json!([
                "anthropic-messages",
                "azure-openai-responses",
                "google-generative-ai",
                "openai-completions",
                "openai-responses",
            ]),
            "resetApiProviders() clears overrides and re-registers the builtins"
        );
    });
}

/// Documented gaps throw a *named* error on both access forms; a name the
/// module never declared reads as `undefined`, the way a real ESM namespace
/// object does. The link-time half of that rule — a *named import* of an
/// undeclared name — is pinned by
/// [`a_named_import_of_an_undeclared_export_fails_the_load`].
#[test]
fn sdk_gaps_throw_named_errors_and_undeclared_names_read_as_undefined() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("gaps");
        let host = host_with_cwd(&scratch.as_str()).await;

        let source = r##"
            import * as coding from "@earendil-works/pi-coding-agent";
            import * as ai from "@earendil-works/pi-ai";
            import * as compat from "@earendil-works/pi-ai/compat";
            import * as gondolin from "@earendil-works/gondolin";

            export default function (pi) {
                pi.registerTool({
                    name: "gap_probe",
                    label: "gap probe",
                    description: "checks the unimplemented / unknown export errors",
                    parameters: { type: "object", properties: {} },
                    execute: (_toolCallId, args, _signal, _onUpdate, ctx) => {
                        const captured = {};
                        // A real ESM namespace reads `undefined` for a name the
                        // module never declared. `pi-background-tasks` depends on
                        // this: it probes a host-injected helper with Reflect.get
                        // and explicitly supports an older host that has neither.
                        captured.unknownRead = coding.noSuchHelper === undefined;
                        captured.reflectProbe =
                            Reflect.get(coding, "getCurrentSystemPrompt") === undefined;
                        captured.implementedIsReal = typeof coding.createReadTool === "function";
                        captured.streamFactoryType = typeof ai.createAssistantMessageEventStream;
                        captured.compatFactoryTypes = [
                            typeof compat.anthropicMessagesApi,
                            typeof compat.openAIResponsesApi,
                            typeof compat.registerBuiltInApiProviders,
                            typeof compat.resetApiProviders,
                        ];
                        // The *namespace* is a real ESM namespace, so a name
                        // the module never declared reads as `undefined` —
                        // which is what `pi-background-tasks` probes for. The
                        // live module object, whose property reads throw the
                        // SDK's named gap error, is the module's `default`
                        // export (the same object the shim's namespace used to
                        // be). A *named import* of a gap never gets this far:
                        // the loader fails the load with the module's own
                        // reason, which `top_level_gap_import_fails_the_load`
                        // pins.
                        captured.gapNamespaceRead = compat.googleVertexApi === undefined;
                        try {
                            compat.default.googleVertexApi;
                        } catch (err) {
                            captured.streamCode = err.code;
                            captured.streamExportName = err.exportName;
                            captured.streamNamesDoc = err.message.indexOf("SDK_MODULES.md") !== -1;
                            captured.streamReasonNamesAdapter = err.message.indexOf("google-vertex") !== -1;
                        }
                        try {
                            gondolin.default.VM;
                        } catch (err) {
                            captured.gondolinCode = err.code;
                        }
                        let customIsHandle = false;
                        try {
                            const handle = ctx.ui.custom(function () { return null; });
                            customIsHandle =
                                !!handle &&
                                typeof handle.resolve === "function" &&
                                typeof handle.isVisible === "function" &&
                                typeof handle.then === "function";
                        } catch (err) {
                            captured.customCode = err.code;
                        }
                        let widgetThrew = false;
                        try {
                            ctx.ui.setWidget("x", function () { return null; });
                        } catch (err) {
                            widgetThrew = true;
                        }
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                ...captured,
                                customIsHandle,
                                widgetThrew,
                                themeStyled: ctx.ui.theme.fg("accent", "text"),
                                protocolInert:
                                    coding.then === undefined &&
                                    coding.toJSON === undefined &&
                                    coding.default.default === coding.default &&
                                    Object.keys(coding).indexOf("defineTool") !== -1,
                                defaultIsLiveModule: typeof coding.default.createReadTool === "function",
                                factoriesInKeys: [
                                    "createBashTool",
                                    "createEditTool",
                                    "createFindTool",
                                    "createGrepTool",
                                    "createLsTool",
                                    "createReadTool",
                                    "createWriteTool",
                                ].every((name) => Object.keys(coding).indexOf(name) !== -1),
                                factoryTypes: [
                                    typeof coding.createReadTool,
                                    typeof coding.createBashTool,
                                ],
                            },
                        };
                    },
                });
            }
        "##;

        host.load(
            entry_at("gap_probe", "/tmp/pi_sdk_modules/gaps.mjs"),
            source,
        )
        .await
        .expect("load gap probe extension");

        let outcome = host
            .execute_tool("gap_probe", &json!({}).to_string())
            .await
            .expect("execute gap probe");
        assert!(!outcome.is_error, "{outcome:?}");
        let d = outcome.details.expect("details");

        assert_eq!(d["unknownRead"], true);
        assert_eq!(d["reflectProbe"], true);
        assert_eq!(
            d["implementedIsReal"], true,
            "an implemented name is still a real value, not a read that happens not to throw"
        );
        assert_eq!(
            d["gapNamespaceRead"], true,
            "a namespace read of a name the module never declared is `undefined`"
        );
        assert_eq!(d["streamCode"], "ERR_PI_SDK_UNIMPLEMENTED");
        assert_eq!(d["streamExportName"], "googleVertexApi");
        assert_eq!(d["streamNamesDoc"], true);
        assert_eq!(
            d["streamReasonNamesAdapter"], true,
            "a remaining gap names the missing adapter instead of a flat 'not implemented'"
        );
        assert_eq!(
            d["streamFactoryType"], "function",
            "createAssistantMessageEventStream is implemented now"
        );
        assert_eq!(
            d["compatFactoryTypes"],
            json!(["function", "function", "function", "function"]),
            "the bridged builtin provider factories are callable"
        );
        assert_eq!(d["gondolinCode"], "ERR_PI_SDK_UNIMPLEMENTED");
        assert_eq!(
            d["customCode"],
            serde_json::Value::Null,
            "custom no longer throws: it returns a handle and resolves in non-interactive mode"
        );
        assert_eq!(
            d["customIsHandle"], true,
            "custom returns the CustomHandle shape"
        );
        assert_eq!(d["widgetThrew"], false, "setWidget is an inert no-op");
        assert_eq!(
            d["themeStyled"], "text",
            "theme helpers are identity functions"
        );
        assert_eq!(d["protocolInert"], true);
        assert_eq!(d["defaultIsLiveModule"], true);
        assert_eq!(
            d["factoriesInKeys"], true,
            "the built-in tool factories are enumerable implementations now"
        );
        assert_eq!(
            d["factoryTypes"],
            json!(["function", "function"]),
            "create*Tool are callable"
        );
    });
}

/// A *top-level* value import of an unimplemented name fails the load with
/// the same readable error — the extension never half-initialises with a
/// `undefined` binding.
#[test]
fn top_level_gap_import_fails_the_load() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("top-level-gap");
        let host = host_with_cwd(&scratch.as_str()).await;

        let source = r##"
            import { googleVertexApi } from "@earendil-works/pi-ai/compat";
            export default function () {}
        "##;

        let error = host
            .load(
                entry_at("bad_import", "/tmp/pi_sdk_modules/bad.mjs"),
                source,
            )
            .await
            .expect_err("load must fail");
        let message = format!("{error}");
        assert!(
            message.contains("googleVertexApi"),
            "error names the export: {message}"
        );
        assert!(
            message.contains("@earendil-works/pi-ai/compat"),
            "error names the specifier: {message}"
        );
    });
}

/// A *named import* of a name the module never declared fails the load too,
/// which is the half of the ESM rule the namespace read cannot report.
///
/// The namespace half is deliberately permissive: `Reflect.get(mod, name)`
/// yields `undefined` for a name the module never exported, because that is
/// what a real ESM namespace object does and because
/// `pi-background-tasks` probes the host for `getCurrentSystemPrompt` /
/// `getCurrentTools` that way and explicitly supports an older host that has
/// neither. Weakening the read is only safe because this test pins the other
/// half — without it, dropping the check entirely would look identical.
#[test]
fn a_named_import_of_an_undeclared_export_fails_the_load() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("undeclared-named-import");
        let host = host_with_cwd(&scratch.as_str()).await;

        let source = r##"
            import { noSuchExport } from "@earendil-works/pi-coding-agent";
            export default function () {}
        "##;

        let error = host
            .load(
                entry_at("undeclared_import", "/tmp/pi_sdk_modules/undeclared.mjs"),
                source,
            )
            .await
            .expect_err("a named import of an undeclared name is a link-time error");
        let message = format!("{error}");
        assert!(
            message.contains("noSuchExport"),
            "error names the export: {message}"
        );
        assert!(
            message.contains("@earendil-works/pi-coding-agent"),
            "error names the specifier: {message}"
        );
    });
}

/// A comment inside `import { … }` is not part of the specifier list, and a
/// name that follows it on the same line still binds.
///
/// The import-clause slice the rewriter works on is *raw source*, so a `//`
/// comment between the braces used to reach the entry splitter, and the
/// comment text was re-emitted verbatim into the generated `const { … }`
/// where a leading `//` commented itself out. The accidental reason that
/// stayed harmless is the point: the namespace was never read for those
/// entries, so the undeclared-name check never saw them either.
///
/// The comment below carries a comma for the same reason the real one in
/// `pi_ai_event_stream_and_compat_registry_match_upstream` does — a naive
/// `split(",")` turns one comment into two fragments, and the second one
/// swallows the first real name after it.
///
/// The assertion is the entry the extension appends from the imported
/// values, not the fact that the module loaded: a rewriter that bound
/// everything to `undefined` would still load.
#[test]
fn a_comment_inside_a_named_import_does_not_swallow_the_name_after_it() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("comment-in-named-import");
        let host = host_with_cwd(&scratch.as_str()).await;

        let source = r##"
            import {
                // The registry surface, all imported by value, so a regression
                // that drops one fails at load, not at a typeof check.
                VERSION, CONFIG_DIR_NAME,
                // A second comment, immediately above the names it precedes.
                createReadTool, defineTool,
            } from "@earendil-works/pi-coding-agent";

            export default function (pi) {
                pi.appendEntry("imported", {
                    version: VERSION,
                    configDir: CONFIG_DIR_NAME,
                    readerIsFactory: typeof createReadTool,
                    toolIsFactory: typeof defineTool,
                });
            }
        "##;

        host.load(
            entry_at(
                "comment_in_named_import",
                "/tmp/pi_sdk_modules/comment-in-named-import.mjs",
            ),
            source,
        )
        .await
        .expect("a comment inside the braces is not a specifier");

        let log = host.log();
        let entries: Vec<_> = log
            .entries
            .iter()
            .filter(|e| e.custom_type == "imported")
            .collect();
        assert_eq!(
            entries.len(),
            1,
            "expected exactly one `imported` entry, got {:?}",
            log.entries
                .iter()
                .map(|e| &e.custom_type)
                .collect::<Vec<_>>()
        );
        let data = &entries[0].data;
        assert_eq!(data["configDir"], json!(".pi"), "CONFIG_DIR_NAME");
        assert_ne!(data["version"], json!(""), "VERSION bound: {data}");
        assert_eq!(
            data["readerIsFactory"],
            json!("function"),
            "createReadTool bound across the comment: {data}"
        );
        assert_eq!(
            data["toolIsFactory"],
            json!("function"),
            "defineTool bound: {data}"
        );
    });
}

/// The half of the previous test that matters for the undeclared-name check:
/// when an undeclared name follows a comment, the error names the *name*.
///
/// Before comments were stripped, the checker read `ns[<comment text>]` and
/// the reported error carried the comment instead of the import that
/// actually failed.
#[test]
fn an_undeclared_name_after_a_comment_is_reported_by_its_own_name() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("comment-then-undeclared");
        let host = host_with_cwd(&scratch.as_str()).await;

        let source = r##"
            import {
                // these two are declared, and this comma used to split the comment
                VERSION,
                CONFIG_DIR_NAME, definitelyNotAnExport,
            } from "@earendil-works/pi-coding-agent";
            export default function () {}
        "##;

        let error = host
            .load(
                entry_at(
                    "comment_then_undeclared",
                    "/tmp/pi_sdk_modules/comment-then-undeclared.mjs",
                ),
                source,
            )
            .await
            .expect_err("an undeclared name is a link-time error wherever it sits");
        let message = format!("{error}");
        assert!(
            message.contains("definitelyNotAnExport"),
            "error names the real export: {message}"
        );
        assert!(
            !message.contains("this comma used to split"),
            "the comment must not be reported as a missing export: {message}"
        );
    });
}

/// The SDK inventory as JSON, read out of the running shim.
async fn sdk_manifest(host: &JsExtensionHost) -> serde_json::Value {
    let source = r##"
        export default function (pi) {
            pi.registerTool({
                name: "sdk_manifest",
                label: "sdk manifest",
                description: "returns the shim's SDK module inventory",
                parameters: { type: "object", properties: {} },
                execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => ({
                    content: [{ type: "text", text: "ok" }],
                    details: { manifest: globalThis.__pi_sdk_manifest() },
                }),
            });
        }
    "##;
    host.load(
        entry_at("manifest", "/tmp/pi_sdk_modules/manifest.mjs"),
        source,
    )
    .await
    .expect("load manifest probe");
    let outcome = host
        .execute_tool("sdk_manifest", &json!({}).to_string())
        .await
        .expect("execute manifest probe");
    assert!(!outcome.is_error, "{outcome:?}");
    let details = outcome.details.expect("details");
    let raw = details["manifest"].as_str().expect("manifest string");
    serde_json::from_str(raw).expect("manifest JSON")
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

fn is_pi_sdk_specifier(specifier: &str) -> bool {
    specifier.starts_with("@earendil-works/") || specifier.starts_with("@mariozechner/")
}

/// Collect `(specifier, value names)` for every `import … from
/// "@earendil-works/…"` / `"@mariozechner/…"` in a source file.
///
/// `import type { … }` and inline `type X` specifiers are skipped: the
/// loader erases them, so they never bind at runtime.
fn sdk_value_imports(source: &str) -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let bytes = source.as_bytes();
    let mut cursor = 0usize;
    while let Some(rel) = source[cursor..].find("import") {
        let start = cursor + rel;
        cursor = start + "import".len();
        // A word boundary before, and whitespace / `{` / `*` after.
        if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
            continue;
        }
        let after = &source[start + "import".len()..];
        if !(after.starts_with(char::is_whitespace)
            || after.starts_with('{')
            || after.starts_with('*'))
        {
            continue;
        }
        // Bound the search to one statement so a missing `from` cannot
        // swallow the rest of the file.
        let window_len = after.len().min(4096);
        let window = &after[..window_len];
        let Some(from_rel) = window.find("from") else {
            continue;
        };
        let rest = window[from_rel + "from".len()..].trim_start();
        let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else {
            continue;
        };
        let spec_rest = &rest[quote.len_utf8()..];
        let Some(end) = spec_rest.find(quote) else {
            continue;
        };
        let specifier = &spec_rest[..end];
        if !is_pi_sdk_specifier(specifier) {
            continue;
        }

        let clause = &source[start + "import".len()..start + "import".len() + from_rel];
        let clause = clause.trim();
        if clause.starts_with("type ") {
            // Whole statement is type-only.
            continue;
        }
        let Some(open) = clause.find('{') else {
            // `import * as ns from` / default import: no named bindings.
            continue;
        };
        let Some(close) = clause[open + 1..].find('}') else {
            continue;
        };
        let names = out.entry(specifier.to_string()).or_default();
        for part in clause[open + 1..open + 1 + close].split(',') {
            let part = part.trim();
            if part.is_empty() || part.starts_with("type ") {
                continue;
            }
            if let Some(name) = part.split_whitespace().next() {
                if !name.is_empty() {
                    names.insert(name.to_string());
                }
            }
        }
    }
    out
}

fn manifest_names(manifest: &serde_json::Value, specifier: &str, key: &str) -> BTreeSet<String> {
    manifest
        .get(specifier)
        .and_then(|entry| entry.get(key))
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Compatibility gate: every value the upstream examples import from a pi
/// SDK package is either implemented or a documented gap in the shim.
///
/// The implemented / gap sets come from `globalThis.__pi_sdk_manifest()`
/// (the shim is the source of truth), and the scan is skipped when the
/// upstream example directories are not part of the checkout.
#[test]
fn upstream_sdk_imports_are_all_bridged_or_documented() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("upstream");
        let host = host_with_cwd(&scratch.as_str()).await;
        let manifest = sdk_manifest(&host).await;

        // Canonical specifiers and their two aliases must all be present.
        for canonical in [
            "@earendil-works/pi-tui",
            "@earendil-works/pi-coding-agent",
            "@earendil-works/pi-ai",
            "@earendil-works/pi-ai/compat",
            "@earendil-works/pi-agent-core",
            "@earendil-works/gondolin",
        ] {
            assert!(
                manifest.get(canonical).is_some(),
                "`{canonical}` is not registered in the shim"
            );
            let bare = canonical
                .strip_prefix("@earendil-works/")
                .expect("canonical scope");
            for alias in [format!("@mariozechner/{bare}"), bare.to_string()] {
                assert_eq!(
                    manifest.get(&alias),
                    manifest.get(canonical),
                    "`{alias}` must share `{canonical}`'s inventory"
                );
            }
        }

        // `crates/pi-extensions` → the repository root, where the upstream
        // examples live.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let mut scanned_files = 0usize;
        let mut upstream: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for dir in [
            ".pi/extensions",
            "packages/coding-agent/examples/extensions",
        ] {
            let dir = root.join(dir);
            if !dir.is_dir() {
                continue;
            }
            for entry in walk(&dir) {
                let is_source = entry
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| matches!(ext, "ts" | "mts" | "js" | "mjs"));
                if !is_source {
                    continue;
                }
                scanned_files += 1;
                let source = std::fs::read_to_string(&entry).expect("read upstream example");
                for (specifier, names) in sdk_value_imports(&source) {
                    upstream.entry(specifier).or_default().extend(names);
                }
            }
        }
        if scanned_files == 0 {
            // Nothing to compare against in this checkout.
            return;
        }

        let documented = include_str!("../docs/SDK_MODULES.md");
        for (specifier, names) in &upstream {
            let entry = manifest.get(specifier).unwrap_or_else(|| {
                panic!("upstream examples import `{specifier}`, which the shim does not register")
            });
            assert!(
                entry.get("implemented").is_some() && entry.get("unimplemented").is_some(),
                "`{specifier}` manifest entry is malformed: {entry}"
            );
            let implemented = manifest_names(&manifest, specifier, "implemented");
            let gaps = manifest_names(&manifest, specifier, "unimplemented");
            for name in names {
                assert!(
                    implemented.contains(name) || gaps.contains(name),
                    "upstream examples import `{name}` from `{specifier}`, which the shim neither \
                     implements nor documents as a gap"
                );
                if gaps.contains(name) {
                    assert!(
                        documented.contains(name),
                        "`{name}` is a documented gap for `{specifier}` but docs/SDK_MODULES.md \
                         does not name it"
                    );
                }
            }
        }

        // The known unbridged third-party package stays a gap, never an
        // implementation.
        let gondolin = manifest
            .get("@earendil-works/gondolin")
            .expect("gondolin registered");
        assert!(
            manifest_names(&manifest, "@earendil-works/gondolin", "implemented").is_empty(),
            "gondolin must not claim implemented exports: {gondolin}"
        );
        assert!(
            documented.contains("gondolin"),
            "docs/SDK_MODULES.md must document the gondolin gap"
        );

        // The tool factories are wired to the host's built-in bundle as of
        // LUM-1175; the upstream examples import all seven, so a regression
        // that drops one from the implemented set must fail here.
        let factories = manifest_names(&manifest, "@earendil-works/pi-coding-agent", "implemented");
        for factory in [
            "createReadTool",
            "createWriteTool",
            "createEditTool",
            "createBashTool",
            "createGrepTool",
            "createFindTool",
            "createLsTool",
        ] {
            assert!(
                factories.contains(factory),
                "`{factory}` must be an implemented export"
            );
        }

        assert!(
            upstream.len() >= 3 && upstream.values().map(BTreeSet::len).sum::<usize>() >= 15,
            "expected several SDK imports in the upstream examples, found {upstream:?}"
        );
    });
}

// ---------------------------------------------------------------------------
// Automatic package stubs.
//
// A third-party import the host has no implementation for must not be fatal
// at load time: an extension that merely *carries* a dependency (a `chalk`
// used only in a help string it never renders, a `date-fns` behind a branch)
// should still load and register its tools. The stub is what makes that
// work, and the four assertions below pin the properties that keep it from
// becoming a silent lie.
// ---------------------------------------------------------------------------

/// Loading must survive an unimplemented bare package, and using one of its
/// exports must fail by name — never by evaluating to `undefined`.
#[test]
fn an_unimplemented_package_loads_but_throws_named_when_used() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("stub");
        let host = host_with_cwd(&scratch.as_str()).await;

        // Every import form the ESM rewriter supports, against a package
        // with no implementation. If any of these were fatal, `load` below
        // would fail and the test would never reach its assertions.
        let source = r##"
            import chalk from "some-unbundled-pkg";
            import { cyan, bold } from "some-unbundled-pkg";
            import * as everything from "some-unbundled-pkg";
            import { join as aliased } from "@acme/never-shipped";

            export default function (pi) {
                pi.registerTool({
                    name: "stub_probe",
                    label: "stub probe",
                    description: "loads against stubbed packages and reports what using one does",
                    parameters: { type: "object", properties: {} },
                    execute: (_toolCallId, _args, _signal, _onUpdate, _ctx) => {
                        const captured = {};
                        // Property presence, so the shim's answer is visible
                        // without paying for a call.
                        captured.namedType = typeof cyan;
                        captured.aliasedType = typeof aliased;
                        captured.namespaceType = typeof everything;
                        captured.namespaceDefaultType = typeof everything.default;
                        captured.defaultType = typeof chalk;
                        captured.inOperator = "cyan" in everything;
                        // The module object must not be a thenable, or
                        // `await` on it would hang instead of resolving.
                        captured.thenIsUndefined = everything.then === undefined;
                        // Using an export must throw, and the message must
                        // name the package and the symbol.
                        try {
                            chalk.red("x");
                        } catch (err) {
                            captured.callMessage = err.message;
                            captured.namedPackage = err.message.indexOf("some-unbundled-pkg") !== -1;
                            captured.namedSymbol = err.message.indexOf("red") !== -1;
                        }
                        try {
                            aliased(1);
                        } catch (err) {
                            captured.scopedMessage = err.message;
                            captured.scopedNamed = err.message.indexOf("@acme/never-shipped") !== -1;
                        }
                        return { content: [{ type: "text", text: "ok" }], details: captured };
                    },
                });
            }
        "##;

        host.load(entry_at("stub_probe", "/tmp/pi_sdk_modules/stub.mjs"), source)
            .await
            .expect("an unimplemented package must not stop the extension from loading");

        let outcome = host
            .execute_tool("stub_probe", &json!({}).to_string())
            .await
            .expect("execute stub probe");
        assert!(!outcome.is_error, "{outcome:?}");
        let d = outcome.details.expect("details");

        // A stub's *exports* are functions, so the `typeof x === "function"`
        // capability guards extensions write still see what they expect. A
        // namespace import binds a real ESM namespace, which is an object
        // with the callable behind `.default` — exactly the shape Node
        // gives for a package whose export is a function.
        assert_eq!(d["namedType"], "function");
        assert_eq!(d["aliasedType"], "function");
        assert_eq!(d["namespaceType"], "object");
        assert_eq!(d["namespaceDefaultType"], "function");
        assert_eq!(d["defaultType"], "function");
        assert_eq!(d["inOperator"], true, "`in` must not report a missing export");
        assert_eq!(d["thenIsUndefined"], true, "a callable `then` would make the module awaitable forever");

        // The difference between this and a silent stub: using an export
        // throws, and the message is actionable.
        let message = d["callMessage"].as_str().expect("calling an export must throw");
        assert!(message.contains("some-unbundled-pkg"), "{message}");
        assert!(message.contains("red"), "{message}");
        assert!(message.contains("not implemented"), "{message}");
        let scoped = d["scopedMessage"].as_str().expect("scoped-package export must throw");
        assert!(scoped.contains("@acme/never-shipped"), "{scoped}");
        assert_eq!(d["namedPackage"], true);
        assert_eq!(d["namedSymbol"], true);
        assert_eq!(d["scopedNamed"], true);
    });
}

/// Surfaces that are *supposed* to exist here keep throwing at import time.
/// A stub for `node:fs` or for pi's own SDK would be a lie about a surface
/// an extension is entitled to count on — the difference between "this
/// dependency is not bundled" and "this surface is missing".
///
/// Asserted through `load`, not through a tool: the point is that these
/// throw at *import* time, which is before any tool can run.
#[test]
fn surfaces_that_must_exist_are_never_stubbed() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("nostub");
        let host = host_with_cwd(&scratch.as_str()).await;

        // `node:cluster` has no host implementation at all — not a stub, not
        // a lazy no-op, not a mapping. `node:worker_threads` would be the
        // wrong probe here: it is bridged now.
        let missing_node_builtin = r##"
            import "node:cluster";
            export default function (pi) {
                pi.registerTool({
                    name: "t", label: "t", description: "t",
                    parameters: { type: "object", properties: {} },
                    execute: () => ({ content: [{ type: "text", text: "ok" }] }),
                });
            }
        "##;
        let err = host
            .load(
                entry_at("node_builtin", "/tmp/pi_sdk_modules/node.mjs"),
                missing_node_builtin,
            )
            .await
            .expect_err("a node: builtin with no implementation must not be stubbed");
        assert!(
            err.to_string().contains("unsupported import"),
            "expected the honest unsupported-import error, got {err}"
        );

        let missing_sdk = r##"
            import * as missing from "@earendil-works/pi-nonexistent";
            export default function (pi) {
                pi.registerTool({
                    name: "t", label: "t", description: "t",
                    parameters: { type: "object", properties: {} },
                    execute: () => ({ content: [{ type: "text", text: "ok" }] }),
                });
            }
        "##;
        let err = host
            .load(
                entry_at("sdk_module", "/tmp/pi_sdk_modules/sdk.mjs"),
                missing_sdk,
            )
            .await
            .expect_err("an unknown @earendil-works package must not be stubbed");
        assert!(
            err.to_string().contains("unsupported import"),
            "expected the honest unsupported-import error, got {err}"
        );
    });
}

/// `node:events` must behave like the one pi's own Node runtime hands an
/// extension, because the shim's streams (`child.stdout`, `fs.createReadStream`'s
/// stream, `readline.Interface`) already inherit from this class. Every value
/// below was read out of a real extension running on the real QuickJS host;
/// each case names the Node behaviour it pins, because a shim that merely
/// "works" is the failure mode this test exists to prevent.
#[test]
fn node_events_behaves_like_the_node_event_emitter() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("events");
        let host = host_with_cwd(&scratch.as_str()).await;

        let source = r##"
            import { EventEmitter, once, on, getEventListeners, addAbortListener } from "node:events";

            export default function (pi) {
                pi.registerTool({
                    name: "events_probe",
                    label: "events probe",
                    description: "reports node:events behaviour as the host actually runs it",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _args, _signal, _onUpdate, _ctx) => {
                        const out = {};

                        // --- instance surface -------------------------------------
                        const e = new EventEmitter();
                        const seen = [];
                        e.on("x", (a, b) => seen.push(`on:${a},${b}`));
                        e.prependListener("x", (a, b) => seen.push(`prepend:${a},${b}`));
                        out.emitReturnsTrue = e.emit("x", 1, 2);
                        out.order = seen.join("|");
                        out.emitReturnsFalseWithoutListener = new EventEmitter().emit("nobody");

                        e.once("y", (v) => seen.push(`once:${v}`));
                        out.listenersUnwrapsOnce = e.listeners("y")[0] !== undefined;
                        out.listenerCountY = e.listenerCount("y");
                        e.emit("y", "first");
                        e.emit("y", "second");
                        out.onceRanOnce = seen.filter((s) => s.startsWith("once:")).join("|");

                        const po = new EventEmitter();
                        const poSeen = [];
                        po.once("p", () => poSeen.push("once"));
                        po.prependOnceListener("p", () => poSeen.push("prependOnce"));
                        po.emit("p");
                        po.emit("p");
                        // Prepend must also beat a prior `once`, and the whole
                        // pair must still be spent after one emission.
                        out.prependOnceOrder = poSeen.join("|");

                        e.on("z", () => {});
                        // `y` is absent because the once listener detached
                        // itself when it fired above — Node reports the same
                        // list, so this also pins that a spent `once` does not
                        // linger in `eventNames()`.
                        out.eventNames = e.eventNames().sort().join(",");

                        // --- the meta-events ---------------------------------------
                        const meta = new EventEmitter();
                        const fired = [];
                        meta.on("newListener", (type) => fired.push(`new:${type}:${meta.listenerCount(type)}`));
                        meta.on("removeListener", (type) => fired.push(`gone:${type}`));
                        const plain = () => {};
                        meta.on("m", plain);
                        meta.off("m", plain);
                        meta.removeAllListeners();
                        out.meta = fired.join("|");

                        // --- the contract that is easiest to get wrong ---------------
                        // Node throws for a missing listener argument; a shim that
                        // treats it as "remove every listener for m" turns a typo
                        // into silent data loss.
                        try {
                            meta.off("m");
                            out.offWithoutListener = "did not throw";
                        } catch (err) {
                            out.offWithoutListener = err.constructor.name;
                        }

                        // --- max listeners -----------------------------------------
                        const leaky = new EventEmitter();
                        leaky.setMaxListeners(2);
                        out.maxListeners = leaky.getMaxListeners();
                        leaky.on("hot", () => {});
                        leaky.on("hot", () => {});
                        leaky.on("hot", () => {});
                        out.listenerCountPastMax = leaky.listenerCount("hot");

                        // Node validates by type and range, not integrality.
                        const probeSetMax = (value) => {
                            try {
                                return "ok:" + new EventEmitter().setMaxListeners(value).getMaxListeners();
                            } catch (err) {
                                return (err.code || err.constructor.name) + ":" + err.constructor.name;
                            }
                        };
                        out.maxNonInteger = probeSetMax(1.5);
                        out.maxNegative = probeSetMax(-1);
                        out.maxNotANumber = probeSetMax(NaN);
                        out.maxInfinite = probeSetMax(Infinity);
                        out.maxString = probeSetMax("x");
                        out.maxNull = probeSetMax(null);
                        // 0 is legal and means "never warn", not "no listeners".
                        const silent = new EventEmitter().setMaxListeners(0);
                        for (let i = 0; i < 20; i += 1) silent.on("hot", () => {});
                        out.maxZeroSilences = silent.listenerCount("hot");

                        // --- unhandled error ---------------------------------------
                        try {
                            new EventEmitter().emit("error", "a string");
                        } catch (err) {
                            out.unhandledNonError = err.message;
                        }

                        // --- events.once --------------------------------------------
                        const source = new EventEmitter();
                        const pending = once(source, "ready");
                        source.emit("ready", "payload");
                        out.onceResolved = JSON.stringify(await pending);
                        // Both probes must be gone, or a long-lived emitter
                        // accumulates one listener per call.
                        out.onceLeftNothing = source.eventNames().length === 0;

                        // Awaiting `error` is a normal await, not a failure.
                        const errorSource = new EventEmitter();
                        const pendingError = once(errorSource, "error");
                        errorSource.emit("error", new Error("observed"));
                        out.onceOnErrorResolved = (await pendingError).length;
                        // An `error` before the event rejects.
                        const failing = new EventEmitter();
                        const doomed = once(failing, "ready");
                        failing.emit("error", new Error("early"));
                        out.onceRejectsOnError = await doomed.then(() => "resolved", (err) => err.message);

                        // Node rejects rather than throwing synchronously, so a
                        // caller that only wrote `.catch()` still handles it.
                        out.onceBadEmitter = await once({}, "x").then(
                            () => "resolved",
                            () => "rejected",
                        );

                        // --- events.on ----------------------------------------------
                        const stream = new EventEmitter();
                        const iterator = on(stream, "tick");
                        stream.emit("tick", 1);
                        stream.emit("tick", 2);
                        out.onBuffered = JSON.stringify((await iterator.next()).value);
                        out.onSecond = JSON.stringify((await iterator.next()).value);
                        await iterator.return();
                        out.onStoppedListening = stream.eventNames().length === 0;

                        // --- getEventListeners / addAbortListener -------------------
                        const inspected = new EventEmitter();
                        const original = () => {};
                        inspected.once("w", original);
                        out.getEventListenersUnwraps = getEventListeners(inspected, "w")[0] === original;

                        const controller = new AbortController();
                        let aborted = false;
                        const disposable = addAbortListener(controller.signal, () => { aborted = true; });
                        out.addAbortListenerIsDisposable = typeof disposable[Symbol.dispose] === "function";
                        controller.abort();
                        out.addAbortListenerFired = aborted;
                        disposable[Symbol.dispose]();

                        return { content: [{ type: "text", text: "ok" }], details: out };
                    },
                });
            }
        "##;

        host.load(entry_at("events_probe", "/tmp/pi_sdk_modules/events.mjs"), source)
            .await
            .expect("node:events must load");

        let outcome = host
            .execute_tool("events_probe", &json!({}).to_string())
            .await
            .expect("execute events probe");
        assert!(!outcome.is_error, "{outcome:?}");
        let d = outcome.details.expect("details");

        assert_eq!(d["emitReturnsTrue"], true, "emit must report it had a listener");
        assert_eq!(d["emitReturnsFalseWithoutListener"], false, "emit must report no listener");
        assert_eq!(d["order"], "prepend:1,2|on:1,2", "prependListener must run before on()");
        assert_eq!(d["onceRanOnce"], "once:first", "a once listener must not run twice");
        assert_eq!(d["listenerCountY"], 1);
        assert_eq!(
            d["prependOnceOrder"], "prependOnce|once",
            "prependOnceListener must run first and only once"
        );
        assert_eq!(d["eventNames"], "x,z", "eventNames must list attached types only");

        // The first entry is Node's own behaviour: attaching the
        // `removeListener` observer is itself an `on()` call, so the
        // already-installed `newListener` observer sees it. `newListener`
        // sees the pre-attach count, and `removeAllListeners()` still
        // reports the removals it performed.
        assert_eq!(
            d["meta"], "new:removeListener:0|new:m:0|gone:m",
            "meta-events must fire around attach/detach"
        );

        assert_eq!(
            d["offWithoutListener"], "TypeError",
            "off(type) with no listener must throw, as Node does"
        );

        assert_eq!(d["maxListeners"], 2, "setMaxListeners must round-trip");
        assert_eq!(d["listenerCountPastMax"], 3, "the cap warns, it does not refuse");

        assert_eq!(d["maxNonInteger"], "ok:1.5", "Node keeps a non-integer verbatim");
        assert_eq!(
            d["maxNegative"], "ERR_OUT_OF_RANGE:RangeError",
            "a negative cap is out of range, not merely unusual"
        );
        assert_eq!(d["maxNotANumber"], "ERR_OUT_OF_RANGE:RangeError");
        assert_eq!(d["maxInfinite"], "ERR_OUT_OF_RANGE:RangeError");
        assert_eq!(
            d["maxString"], "TypeError:TypeError",
            "a non-number must be rejected by type, not range"
        );
        assert_eq!(d["maxNull"], "TypeError:TypeError");
        assert_eq!(
            d["maxZeroSilences"], 20,
            "setMaxListeners(0) silences the leak warning, it does not refuse listeners"
        );

        assert_eq!(
            d["unhandledNonError"], "Unhandled error. ('a string')",
            "a non-Error payload must keep Node's util.inspect rendering"
        );

        assert_eq!(d["onceResolved"], r#"["payload"]"#, "once must resolve with the arg array");
        assert_eq!(d["onceLeftNothing"], true, "once must detach both probes");
        assert_eq!(d["onceOnErrorResolved"], 1, "awaiting `error` must resolve, not reject");
        assert_eq!(d["onceRejectsOnError"], "early", "an early error must reject the once");
        assert_eq!(d["onceBadEmitter"], "rejected", "a bad emitter must reject, not throw");

        assert_eq!(d["onBuffered"], "[1]", "on must buffer an emission that beats next()");
        assert_eq!(d["onSecond"], "[2]", "on must yield every emission");
        assert_eq!(d["onStoppedListening"], true, "return() must detach the iterator");

        assert_eq!(d["getEventListenersUnwraps"], true, "getEventListeners must unwrap once");
        assert_eq!(d["addAbortListenerIsDisposable"], true, "callers use the `using` form");
        assert_eq!(d["addAbortListenerFired"], true, "abort must reach the listener");
    });
}

/// The class `node:events` exports and the class the shim's own streams
/// inherit from must be one object. Two copies would let an extension
/// `instanceof`-check a child stream and get `false` on a stream it just
/// created through the documented API.
#[test]
fn node_events_shares_the_class_the_streams_inherit_from() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("events_shared");
        let host = host_with_cwd(&scratch.as_str()).await;

        let source = r##"
            import { EventEmitter } from "node:events";
            import { spawn } from "node:child_process";

            export default function (pi) {
                pi.registerTool({
                    name: "events_shared",
                    label: "events shared",
                    description: "checks node:events and the stream classes are one EventEmitter",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _args, _signal, _onUpdate, _ctx) => {
                        const out = {};
                        const child = spawn("printf", ["hello"]);
                        out.stdoutIsEventEmitter = child.stdout instanceof EventEmitter;
                        out.stdoutHasPrependListener = typeof child.stdout.prependListener === "function";
                        out.stdoutEventNames = Array.isArray(child.stdout.eventNames());
                        let exited = false;
                        await new Promise((resolve) => child.on("close", () => { exited = true; resolve(); }));
                        out.sawClose = exited;
                        return { content: [{ type: "text", text: "ok" }], details: out };
                    },
                });
            }
        "##;

        host.load(entry_at("events_shared", "/tmp/pi_sdk_modules/events_shared.mjs"), source)
            .await
            .expect("load");

        let outcome = host
            .execute_tool("events_shared", &json!({}).to_string())
            .await
            .expect("execute");
        assert!(!outcome.is_error, "{outcome:?}");
        let d = outcome.details.expect("details");

        assert_eq!(
            d["stdoutIsEventEmitter"], true,
            "child.stdout must be an instance of the exported EventEmitter"
        );
        assert_eq!(
            d["stdoutHasPrependListener"], true,
            "an extension must get Node's full surface on a stream it did not construct"
        );
        assert_eq!(d["stdoutEventNames"], true, "eventNames must be callable on a stream");
        assert_eq!(
            d["sawClose"], true,
            "the `close` listener attached through the shared class must fire"
        );
    });
}

/// `execFile` / `exec` without a callback return a live `ChildProcess` in Node,
/// and a real extension depends on it: `notify.ts:38` calls
/// `execFile("powershell.exe", [...])` with no callback and no other use of the
/// return value. The shim used to throw `The "callback" argument must be of
/// type function` there, so that extension could not load-and-run at all.
#[test]
fn exec_file_without_a_callback_returns_a_child_process() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("exec_nocb");
        let host = host_with_cwd(&scratch.as_str()).await;

        let source = r##"
            import { execFile, exec, ChildProcess } from "node:child_process";
            import { EventEmitter } from "node:events";

            export default function (pi) {
                pi.registerTool({
                    name: "exec_nocb",
                    label: "exec no callback",
                    description: "checks the callback-less execFile/exec shape",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _args, _signal, _onUpdate, _ctx) => {
                        const out = {};

                        const child = execFile("printf", ["hello"]);
                        out.isChildProcess = child instanceof ChildProcess;
                        out.isEventEmitter = child instanceof EventEmitter;
                        out.hasStdout = child.stdout !== null && child.stdout !== undefined;
                        out.stdoutReadable = typeof child.stdout.read === "function";
                        out.hasKill = typeof child.kill === "function";
                        out.spawnargs = JSON.stringify(child.spawnargs);
                        out.pidIsNumber = typeof child.pid === "number";
                        let text = "";
                        child.stdout.on("data", (chunk) => { text += chunk.toString(); });
                        const closed = await new Promise((resolve) =>
                            child.on("close", (code, signal) => resolve({ code, signal })),
                        );
                        out.close = JSON.stringify(closed);
                        out.stdout = text;

                        // `exec` differs only in that it runs through a shell;
                        // the returned shape must be the same one.
                        const shelled = exec("printf bye");
                        out.execIsChildProcess = shelled instanceof ChildProcess;
                        let shelledOut = "";
                        shelled.stdout.on("data", (chunk) => { shelledOut += chunk.toString(); });
                        await new Promise((resolve) => shelled.on("close", () => resolve()));
                        out.execStdout = shelledOut;

                        // A non-zero exit is reported through `close`, not
                        // through a throw or an `error` event.
                        const failed = execFile("sh", ["-c", "exit 3"]);
                        let sawError = false;
                        failed.on("error", () => { sawError = true; });
                        const failedClose = await new Promise((resolve) =>
                            failed.on("close", (code, signal) => resolve({ code, signal })),
                        );
                        out.failedClose = JSON.stringify(failedClose);
                        out.failedSawError = sawError;

                        // `maxBuffer` is enforced by Node on this path too,
                        // even with no callback: the child is killed rather
                        // than allowed to stream without bound.
                        //
                        // The loop is large on purpose. A small one can
                        // finish writing before the pump has read its first
                        // chunk and issued the kill, so the child exits 0 and
                        // the "killed" assertion becomes a coin flip — which
                        // is how this fixture first failed (2 of 3 whole-
                        // binary runs, 0 of 5 run alone). Two megabytes
                        // cannot be emitted and consumed inside the pump's
                        // first-chunk window, and it stays bounded so a
                        // broken kill self-terminates instead of hanging CI.
                        let overflowBytes = 0;
                        const noisy = execFile(
                            "sh",
                            ["-c", "for i in $(seq 1 100000); do printf 'aaaaaaaaaaaaaaaaaaaa'; done"],
                            { maxBuffer: 50 },
                        );
                        noisy.stdout.on("data", (chunk) => { overflowBytes += chunk.length; });
                        let overflowError = false;
                        noisy.on("error", () => { overflowError = true; });
                        const overflowClose = await new Promise((resolve) =>
                            noisy.on("close", (code, signal) => resolve({ code, signal })),
                        );
                        out.overflowBytes = overflowBytes;
                        out.overflowClose = JSON.stringify(overflowClose);
                        out.overflowError = overflowError;

                        // Under the cap nothing is cut off.
                        let underBytes = 0;
                        const quiet = execFile("printf", ["0123456789"], { maxBuffer: 4096 });
                        quiet.stdout.on("data", (chunk) => { underBytes += chunk.length; });
                        const quietClose = await new Promise((resolve) =>
                            quiet.on("close", (code, signal) => resolve({ code, signal })),
                        );
                        out.underBytes = underBytes;
                        out.underClose = JSON.stringify(quietClose);

                        return { content: [{ type: "text", text: "ok" }], details: out };
                    },
                });
            }
        "##;

        host.load(entry_at("exec_nocb", "/tmp/pi_sdk_modules/exec_nocb.mjs"), source)
            .await
            .expect("load");

        let outcome = host
            .execute_tool("exec_nocb", &json!({}).to_string())
            .await
            .expect("execute");
        assert!(!outcome.is_error, "{outcome:?}");
        let d = outcome.details.expect("details");

        assert_eq!(d["isChildProcess"], true, "no-callback execFile must return a ChildProcess");
        assert_eq!(
            d["isEventEmitter"], true,
            "that child must be an EventEmitter, or `on(\"close\")` is unusable"
        );
        assert_eq!(d["hasStdout"], true, "the child must expose a piped stdout");
        assert_eq!(d["stdoutReadable"], true, "stdout must be a real readable stream");
        assert_eq!(d["hasKill"], true, "the child must be killable");
        assert_eq!(d["pidIsNumber"], true, "a live handle implies a real pid");
        assert_eq!(d["spawnargs"], r#"["printf","hello"]"#, "spawnargs must mirror the call");
        assert_eq!(d["close"], r#"{"code":0,"signal":null}"#, "close must carry the exit code");
        assert_eq!(d["stdout"], "hello", "the piped stdout must actually carry the output");
        assert_eq!(d["execIsChildProcess"], true, "no-callback exec returns the same shape");
        assert_eq!(d["execStdout"], "bye", "exec must still run through the shell");
        assert_eq!(
            d["failedClose"], r#"{"code":3,"signal":null}"#,
            "a non-zero exit must reach `close`, not throw"
        );
        assert_eq!(
            d["failedSawError"], false,
            "a non-zero exit is not an `error` event in the callback-less shape"
        );

        assert!(
            d["overflowBytes"].as_u64().unwrap_or(u64::MAX) <= 50,
            "maxBuffer must stop the stream, got {} bytes",
            d["overflowBytes"]
        );
        assert!(
            d["overflowBytes"].as_u64().unwrap_or(0) > 0,
            "the output produced before the cap is still delivered"
        );
        assert_eq!(
            d["overflowClose"], r#"{"code":null,"signal":"SIGKILL"}"#,
            "exceeding maxBuffer must kill the child, exactly as Node kills it \
             (Node's own signal is SIGPIPE; this host can only deliver SIGKILL)"
        );
        assert_eq!(
            d["overflowError"], false,
            "a killed child is reported through `close`, not `error`"
        );
        assert_eq!(d["underBytes"], 10, "output under the cap must pass through whole");
        assert_eq!(
            d["underClose"], r#"{"code":0,"signal":null}"#,
            "staying under the cap must not affect the exit status"
        );
    });
}

// ---------------------------------------------------------------------------
// `node:net`
//
// The address-classification half of `node:net` (`isIP` / `isIPv4` / `isIPv6`
// / `BlockList`) is pure string work, so it lives entirely in the shim. The
// socket half is a gated host op, not a shim builtin — see
// `node_net_names_the_socket_gap_instead_of_resolving_to_undefined`.
//
// Every assertion below is a *file on disk*. An extension consults a
// `BlockList` to decide whether a peer is denied, and a denied peer must
// leave no line in the real log. Asserting `check()` returning `false` would
// prove only that a function returned a boolean; the log is the side effect
// the block list exists to prevent.
// ---------------------------------------------------------------------------

/// An egress guard: `record(peer)` writes one line per *allowed* peer, and
/// the test reads the file back. Shared by the three block-list tests so the
/// three differ only in how the block list is built.
const EGRESS_GUARD: &str = r#"
    import { BlockList } from "node:net";
    import { appendFileSync } from "node:fs";

    export default function (pi) {
        pi.registerTool({
            name: "egress",
            label: "egress",
            description: "records the peers a block list lets through",
            parameters: { type: "object", properties: {} },
            execute: (_toolCallId, _params, _signal, _onUpdate, ctx) => {
                const lines = [];
                const decide = (configureBody) => {
                    const list = new BlockList();
                    let error = null;
                    try {
                        // The body is injected as source rather than as a closure:
                        // a closure built at the argument site cannot see `list`,
                        // which is local to this frame.
                        new Function("list", configureBody)(list);
                    } catch (e) {
                        // A refused add must leave the list empty — that is the
                        // property the caller is entitled to rely on, and it is
                        // only observable through the write that follows.
                        error = e.code || e.message;
                    }
                    for (const [peer, family] of PROBES) {
                        let blocked;
                        try {
                            blocked = list.check(peer, family);
                        } catch (e) {
                            blocked = "threw:" + (e.code || e.message);
                        }
                        if (blocked) continue;
                        appendFileSync(ctx.cwd + "/allowed.log", peer + "\n");
                        lines.push(peer);
                    }
                    return { peers: lines, error, name: NAME };
                };
                return { content: [{ type: "text", text: "ok" }], details: decide(CONFIGURATOR) };
            },
        });
    }
"#;

/// Build one egress-guard extension. `probes` is `[peer, family]` pairs and
/// `build` is the block-list constructor body.
///
/// `build` is injected as a *source string* consumed by one
/// `new Function("list", …)` call, not spliced into the call site: the call
/// site also contains the text `configure(list)`, so a plain `.replace` on a
/// shared substring would rewrite the wrong occurrence and leave the argument
/// reference dangling.
fn egress_extension(name: &str, probes: &[(&str, &str)], build: &str) -> String {
    let probe_list = serde_json::to_string(
        &probes
            .iter()
            .map(|(p, f)| json!([p, f]))
            .collect::<Vec<_>>(),
    )
    .expect("probe list");
    EGRESS_GUARD
        .replace("PROBES", &probe_list)
        .replace("NAME", &format!("{name:?}"))
        .replace("CONFIGURATOR", &format!("{build:?}"))
}

/// Read back the real log: which peers' lines actually reached the disk.
fn allowed_log(scratch: &Scratch) -> Vec<String> {
    let path = scratch.0.join("allowed.log");
    match std::fs::read_to_string(&path) {
        Ok(text) => text.lines().map(str::to_string).collect(),
        Err(_) => Vec::new(),
    }
}

/// `addSubnet("10.0.0.0", 8)` with no family argument must behave as ipv4,
/// which is what the installed corpus relies on
/// (`pi-mcp-adapter/dist/server-manager.js:32-45` calls it exactly that way).
#[test]
fn node_net_a_subnet_without_a_family_blocks_the_peers_it_covers() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("net-subnet");
        let host = host_with_cwd(&scratch.as_str()).await;

        host.load(
            entry_at("egress", "/tmp/pi_sdk_modules/egress-subnet.mjs"),
            &egress_extension(
                "subnet",
                &[
                    ("10.1.2.3", "ipv4"),
                    ("10.255.255.255", "ipv4"),
                    ("11.1.2.3", "ipv4"),
                    ("192.168.7.7", "ipv4"),
                    ("192.168.7.8", "ipv4"),
                ],
                r#"list.addSubnet("10.0.0.0", 8); list.addAddress("192.168.7.7", "ipv4");"#,
            ),
        )
        .await
        .expect("load the egress guard");

        let outcome = host
            .execute_tool("egress", &json!({}).to_string())
            .await
            .expect("run the egress guard");
        assert!(!outcome.is_error, "{outcome:?}");
        let d = outcome.details.expect("details");
        assert_eq!(d["error"], json!(null), "a well-formed add must not throw");

        assert_eq!(
            allowed_log(&scratch),
            vec!["11.1.2.3", "192.168.7.8"],
            "only the peers outside 10.0.0.0/8 and unlike 192.168.7.7 may be recorded; \
             the blocked four must leave nothing on disk"
        );
    });
}

/// An IPv4-mapped IPv6 address is judged by the IPv4 rules. The installed
/// corpus depends on it: `@llmgates_api/pi-llmgates-provider/dist/connection.js:53-115`
/// carries a comment saying it relies on `::ffff:127.0.0.1` — and the hex
/// spelling `::ffff:7f00:1` — being recognised as loopback.
#[test]
fn node_net_an_ipv4_mapped_peer_is_blocked_by_the_ipv4_rule_that_covers_it() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("net-mapped");
        let host = host_with_cwd(&scratch.as_str()).await;

        host.load(
            entry_at("egress", "/tmp/pi_sdk_modules/egress-mapped.mjs"),
            &egress_extension(
                "mapped",
                &[
                    ("::ffff:127.0.0.1", "ipv6"),
                    ("::ffff:7f00:1", "ipv6"),
                    ("::ffff:10.1.2.3", "ipv6"),
                    ("::1", "ipv6"),
                ],
                r#"list.addSubnet("127.0.0.0", 8, "ipv4");
                   list.addSubnet("10.0.0.0", 8, "ipv4");"#,
            ),
        )
        .await
        .expect("load the egress guard");

        let outcome = host
            .execute_tool("egress", &json!({}).to_string())
            .await
            .expect("run the egress guard");
        assert!(!outcome.is_error, "{outcome:?}");

        assert_eq!(
            allowed_log(&scratch),
            vec!["::1"],
            "a mapped ipv6 address must be judged by the ipv4 rules, so the two \
             loopback spellings and the 10/8 one are all denied; only the real \
             ipv6 address may be recorded"
        );
    });
}

/// `type` defaults to `ipv4` on `addAddress` too — it does not follow the
/// address. So `addAddress("::1")` with no family is `ERR_INVALID_ADDRESS`,
/// and an ipv6 entry is unreachable from a bare `check(addr)`.
#[test]
fn node_net_a_refused_ipv6_add_leaves_the_list_empty_rather_than_half_loaded() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("net-refused");
        let host = host_with_cwd(&scratch.as_str()).await;

        host.load(
            entry_at("egress", "/tmp/pi_sdk_modules/egress-refused.mjs"),
            &egress_extension(
                "refused",
                &[("::1", "ipv6"), ("1.2.3.4", "ipv4")],
                r#"list.addAddress("::1");"#,
            ),
        )
        .await
        .expect("load the egress guard");

        let outcome = host
            .execute_tool("egress", &json!({}).to_string())
            .await
            .expect("run the egress guard");
        assert!(!outcome.is_error, "{outcome:?}");
        let d = outcome.details.expect("details");

        assert_eq!(
            d["error"],
            json!("ERR_INVALID_ADDRESS"),
            "an ipv6 address added with the default family is not a valid ipv4 one"
        );
        assert_eq!(
            allowed_log(&scratch),
            vec!["::1", "1.2.3.4"],
            "a refused add must register nothing, so the very address it refused \
             is still allowed through; a list that stored it anyway would have \
             denied the first line"
        );
    });
}

/// The classification surface, as a table read back through the real host.
///
/// The `version` argument and the coercion rules are the two places a
/// docs-faithful reading diverges from Node: `isIP(input, version)` ignores
/// `version` outright, and the coercion is template-literal rather than
/// `String()` — `String(Symbol())` does not throw but `isIP(Symbol())` does.
/// The uncompressed eight-group literals are the regression pin for a bug the
/// differential caught: an absent `::` was indistinguishable from a failed
/// parse, so every one of them parsed as `0`.
#[test]
fn node_net_classifies_addresses_the_way_node_does() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("net-classify");
        let host = host_with_cwd(&scratch.as_str()).await;

        let source = r##"
            import { isIP, isIPv4, isIPv6, createConnection, connect, Socket } from "node:net";
            import netDefault from "node:net";

            const ADDRESSES = [
                "1.2.3.4", "1.2.3.4.5", "256.1.1.1", "1.2.3.04", "01.2.3.4", "1.2.3.4 ",
                "localhost", "", "::1", "::", "fe80::1%eth0", "::ffff:1.2.3.4",
                "0:0:0:0:0:0:0:0", "0:0:0:0:0:0:0:1", "1:2:3:4:5:6:7:8", "1:2:3:4:5:6:7:8:9",
                "1:2:3:4:5:6:1.2.3.4", "1:2:3:4:5:6:7:1.2.3.4", "1:2:3:4:5:6:7:8%eth0",
                "0:0:0:0:0:ffff:1.2.3.4", "1::2::3", "g::1", "::1.2.3.4", "1::1.2.3.4",
                "1:2::3:4", "1:2:3:4:5:6:7::", ":::", "1:", ":1", "1:::2", "fe80::1%",
                "%eth0", "::%eth0", "ABCD::EF", "abcd::ef",
            ];

            export default function (pi) {
                pi.registerTool({
                    name: "net_classify",
                    label: "net classify",
                    description: "classifies addresses",
                    parameters: { type: "object", properties: {} },
                    execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => {
                        const kinds = {};
                        for (const address of ADDRESSES) {
                            kinds[address] = [isIP(address), isIPv4(address), isIPv6(address)];
                        }
                        const observed = (fn) => { try { return fn(); } catch (e) { return "threw:" + e.name; } };
                        // `createConnection` is node's alias for `connect`,
                        // and it used to be one of this host's named gaps —
                        // a call that threw `net.createConnection is not
                        // implemented` rather than a socket. With the socket
                        // half implemented it is a real connect, so what is
                        // asserted here is the shape it hands back: an
                        // opening, still-pending `Socket`, which is node's
                        // answer *before* the refusal that port 1 will
                        // produce. The `error` listener is there because
                        // that refusal is an unhandled `error` event
                        // otherwise, and an extension that only wanted the
                        // socket would trip over it too.
                        let createConnectionShape;
                        try {
                            const outbound = createConnection(1);
                            outbound.on("error", () => {});
                            createConnectionShape = {
                                is_socket: outbound instanceof Socket,
                                readyState: outbound.readyState,
                                pending: outbound.pending,
                            };
                            outbound.destroy();
                        } catch (e) {
                            createConnectionShape = "threw:" + e.message;
                        }
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                kinds,
                                versionIgnored: [isIP("1.2.3.4", 6), isIP("::1", 4), isIP("1.2.3.4", 5)],
                                coercion: [isIP(1234), isIP(null), isIP({ toString: () => "1.2.3.4" })],
                                symbol: observed(() => isIP(Symbol("x"))),
                                surface: [typeof createConnection, typeof connect],
                                createConnectionShape,
                                // shimOnly: `mod.default = mod` is this shim's
                                // CJS-interop convention (node:path and
                                // node:readline do it too) while Node's
                                // `require("net").default` is undefined — so this
                                // is asserted, but never compared against Node.
                                defaultIsModule: netDefault.createConnection === createConnection,
                            },
                        };
                    },
                });
            }
        "##;

        host.load(entry_at("net_classify", "/tmp/pi_sdk_modules/net-classify.mjs"), source)
            .await
            .expect("load the classifier");

        let outcome = host
            .execute_tool("net_classify", &json!({}).to_string())
            .await
            .expect("classify");
        assert!(!outcome.is_error, "{outcome:?}");
        let d = outcome.details.expect("details");
        let kinds = d["kinds"].as_object().expect("kinds");

        // [isIP, isIPv4, isIPv6] per address, transcribed from Node v24.16.0.
        let expected: &[(&str, serde_json::Value)] = &[
            ("1.2.3.4", json!([4, true, false])),
            ("1.2.3.4.5", json!([0, false, false])),
            ("256.1.1.1", json!([0, false, false])),
            ("1.2.3.04", json!([0, false, false])),
            ("01.2.3.4", json!([0, false, false])),
            ("1.2.3.4 ", json!([0, false, false])),
            ("localhost", json!([0, false, false])),
            ("", json!([0, false, false])),
            ("::1", json!([6, false, true])),
            ("::", json!([6, false, true])),
            ("fe80::1%eth0", json!([6, false, true])),
            ("::ffff:1.2.3.4", json!([6, false, true])),
            // The regression: these five used to classify as 0.
            ("0:0:0:0:0:0:0:0", json!([6, false, true])),
            ("0:0:0:0:0:0:0:1", json!([6, false, true])),
            ("1:2:3:4:5:6:7:8", json!([6, false, true])),
            ("1:2:3:4:5:6:1.2.3.4", json!([6, false, true])),
            ("1:2:3:4:5:6:7:8%eth0", json!([6, false, true])),
            ("0:0:0:0:0:ffff:1.2.3.4", json!([6, false, true])),
            ("1:2:3:4:5:6:7:8:9", json!([0, false, false])),
            ("1:2:3:4:5:6:7:1.2.3.4", json!([0, false, false])),
            ("1::2::3", json!([0, false, false])),
            ("g::1", json!([0, false, false])),
            ("::1.2.3.4", json!([6, false, true])),
            ("1::1.2.3.4", json!([6, false, true])),
            ("1:2::3:4", json!([6, false, true])),
            ("1:2:3:4:5:6:7::", json!([6, false, true])),
            (":::", json!([0, false, false])),
            ("1:", json!([0, false, false])),
            (":1", json!([0, false, false])),
            ("1:::2", json!([0, false, false])),
            ("fe80::1%", json!([0, false, false])),
            ("%eth0", json!([0, false, false])),
            ("::%eth0", json!([6, false, true])),
            ("ABCD::EF", json!([6, false, true])),
            ("abcd::ef", json!([6, false, true])),
        ];
        for (address, want) in expected {
            assert_eq!(
                kinds[*address],
                want.clone(),
                "{address:?} must classify as Node does"
            );
        }

        assert_eq!(
            d["versionIgnored"],
            json!([4, 6, 4]),
            "isIP ignores its second argument entirely"
        );
        assert_eq!(
            d["coercion"],
            json!([0, 0, 4]),
            "a non-string input is coerced by template-literal semantics"
        );
        assert_eq!(
            d["symbol"],
            json!("threw:TypeError"),
            "`String(symbol)` would not throw, but Node's template coercion does"
        );
        assert_eq!(d["surface"], json!(["function", "function"]));
        assert_eq!(
            d["defaultIsModule"],
            json!(true),
            "shimOnly: the default export is the module itself, which is this \
             shim's CJS-interop convention and deliberately differs from Node"
        );
        assert_eq!(
            d["createConnectionShape"],
            json!({ "is_socket": true, "readyState": "opening", "pending": true }),
            "outbound TCP is implemented, so `createConnection` is a real \
             connect: it returns an opening socket rather than throwing, and \
             the refusal arrives later as an `error` event"
        );
    });
}
