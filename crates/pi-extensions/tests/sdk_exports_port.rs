//! P0-3: the `@earendil-works/pi-coding-agent` / `pi-agent-core` runtime exports
//! that were missing from the shim (compaction helpers, `truncateTail`, the
//! `is*ToolResult` guards, `createLocalBashOperations`, `createEventBus`,
//! skills, edit diffs, the trust store, the agent loop, ...).
//!
//! Most of them are generated from the upstream TypeScript by
//! `scripts/gen_sdk_ports.mjs`; this drives them through the real host.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_sdk_exports_port/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn entry(id: &str, path: &str) -> ExtensionEntry {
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

async fn run_probe(name: &str, scratch: &Scratch, body: &str) -> serde_json::Value {
    let host = host_with_cwd(&scratch.0.to_string_lossy()).await;
    let source = format!(
        r##"
        import * as ca from "@earendil-works/pi-coding-agent";
        import * as core from "@earendil-works/pi-agent-core";
        import * as ai from "@earendil-works/pi-ai";
        export default function (pi) {{
            pi.registerTool({{
                name: "probe",
                label: "probe",
                description: "probe",
                parameters: {{ type: "object", properties: {{}} }},
                execute: async (_id, params, _signal, _onUpdate, _ctx) => {{
                    const scratch = {scratch:?};
                    {body}
                }},
            }});
        }}
        "##,
        scratch = scratch.0.to_string_lossy(),
        body = body,
    );
    host.load(
        entry(name, &format!("/tmp/pi_sdk_exports_port/{name}.mjs")),
        &source,
    )
    .await
    .expect("load probe");
    let outcome = host
        .execute_tool("probe", &json!({}).to_string())
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "{outcome:?}");
    outcome.details.expect("details")
}

#[test]
fn pure_helpers_match_upstream_behaviour() {
    rt().block_on(async {
        let scratch = Scratch::new("pure");
        let d = run_probe(
            "pure",
            &scratch,
            r##"
            const tail = ca.truncateTail("a\nb\nc\nd", { maxLines: 2 });
            const bus = ca.createEventBus();
            const seen = [];
            const off = bus.on("ch", (v) => { seen.push(v); });
            bus.emit("ch", 1);
            off();
            bus.emit("ch", 2);
            const info = ca.createSyntheticSourceInfo("<x:y>", { source: "x" });
            const unified = ca.generateUnifiedPatch("f.txt", "a\nb\nc\n", "a\nB\nc\n", 1);
            const shown = ca.generateDiffString("a\nb\nc\n", "a\nB\nc\n");
            const usage = { input: 10, output: 5, cacheRead: 3, cacheWrite: 2, totalTokens: 20, cost: { total: 0 } };
            const entries = [
              { type: "message", id: "1", parentId: null, timestamp: "2026-01-01T00:00:00Z", message: { role: "user", content: "x".repeat(400), timestamp: 1 } },
              { type: "message", id: "2", parentId: "1", timestamp: "2026-01-01T00:00:01Z", message: { role: "assistant", content: [{ type: "text", text: "y".repeat(400) }], usage, stopReason: "stop", timestamp: 2 } },
              { type: "message", id: "3", parentId: "2", timestamp: "2026-01-01T00:00:02Z", message: { role: "user", content: "z".repeat(400), timestamp: 3 } },
              { type: "message", id: "4", parentId: "3", timestamp: "2026-01-01T00:00:03Z", message: { role: "assistant", content: [{ type: "text", text: "w".repeat(400) }], usage, stopReason: "stop", timestamp: 4 } },
            ];
            const cut = ca.findCutPoint(entries, 0, entries.length, 150);
            const branch = ca.prepareBranchEntries(entries, 0);
            const pi_ = (name) => ({ toolName: name });
            return {
              content: [{ type: "text", text: "ok" }],
              details: {
                tail: tail.content, tailTruncated: tail.truncated, tailLines: tail.outputLines,
                seen,
                info,
                unifiedHeader: unified.split("\n").slice(0, 3),
                unifiedHasChange: unified.includes("-b") && unified.includes("+B"),
                diffFirst: shown.firstChangedLine,
                diffHasPlus: shown.diff.includes("+"),
                should: ca.shouldCompact(95000, 100000, ca.DEFAULT_COMPACTION_SETTINGS),
                shouldNot: ca.shouldCompact(1000, 100000, ca.DEFAULT_COMPACTION_SETTINGS),
                ctxTokens: ca.calculateContextTokens(usage),
                lastUsage: ca.getLastAssistantUsage(entries).input,
                est: ca.estimateTokens(entries[0].message),
                turnStart: ca.findTurnStartIndex(entries, 3, 0),
                cutIndex: cut.firstKeptEntryIndex,
                branchMessages: branch.messages.length,
                guards: [
                  ca.isBashToolResult(pi_("bash")), ca.isBashToolResult(pi_("read")),
                  ca.isReadToolResult(pi_("read")), ca.isEditToolResult(pi_("edit")),
                  ca.isWriteToolResult(pi_("write")), ca.isGrepToolResult(pi_("grep")),
                  ca.isFindToolResult(pi_("find")), ca.isLsToolResult(pi_("ls")),
                  ca.isPowerShellToolResult(pi_("powershell")),
                ],
                skillBlock: ca.parseSkillBlock('<skill name="a" location="/p/SKILL.md">\nbody\n</skill>\n\nhello'),
                parsed: ca.parseSessionEntries('{"type":"session","id":"s"}\nnot json\n{"type":"x"}').length,
                latestCompaction: ca.getLatestCompactionEntry([{ type: "compaction", id: "c" }, { type: "message", id: "m" }]).id,
                version: ca.CURRENT_SESSION_VERSION,
                vm: ca.VIRTUAL_MODEL_STATE_ENTRY,
                credErr: new ca.CredentialSynchronizationError("p", "login", undefined, {}).message,
                dimNote: ca.formatDimensionNote({ wasResized: true, originalWidth: 200, width: 100, originalHeight: 100, height: 50 }),
                pkgDir: typeof ca.getPackageDir(),
                docs: ca.getDocsPath().endsWith("docs"),
                factory: typeof ca.createCodemodeExtension({}),
                stream: ai.getSystemMessageText({ content: "a", sections: { s: "b" } }),
                normalized: ai.normalizeContext({ systemPrompt: "sp", messages: [] }).messages.length,
                streaming: ai.parseStreamingJson('{"a":1,"b":"par'),
                validated: ai.validateToolArguments(
                  { name: "t", description: "", parameters: { type: "object", properties: { n: { type: "number" } }, required: ["n"] } },
                  { type: "toolCall", id: "1", name: "t", arguments: { n: "42" } }),
              },
            };
            "##,
        )
        .await;

        assert_eq!(d["tail"], "c\nd");
        assert_eq!(d["tailTruncated"], true);
        assert_eq!(d["tailLines"], 2);
        assert_eq!(d["seen"], json!([1]));
        assert_eq!(d["info"]["scope"], "temporary");
        assert_eq!(d["info"]["origin"], "top-level");
        assert_eq!(d["unifiedHeader"][0], "--- f.txt");
        assert_eq!(d["unifiedHeader"][1], "+++ f.txt");
        assert_eq!(d["unifiedHeader"][2], "@@ -1,3 +1,3 @@");
        assert_eq!(d["unifiedHasChange"], true);
        assert_eq!(d["diffFirst"], 2);
        assert_eq!(d["diffHasPlus"], true);
        assert_eq!(d["should"], true);
        assert_eq!(d["shouldNot"], false);
        assert_eq!(d["ctxTokens"], 20);
        assert_eq!(d["lastUsage"], 10);
        assert_eq!(d["est"], 100);
        assert_eq!(d["turnStart"], 2);
        assert!(d["cutIndex"].as_i64().unwrap() >= 0, "{d}");
        assert_eq!(d["branchMessages"], 4);
        assert_eq!(
            d["guards"],
            json!([true, false, true, true, true, true, true, true, true])
        );
        assert_eq!(d["skillBlock"]["name"], "a");
        assert_eq!(d["skillBlock"]["userMessage"], "hello");
        assert_eq!(d["parsed"], 2);
        assert_eq!(d["latestCompaction"], "c");
        assert_eq!(d["version"], 3);
        assert_eq!(d["vm"], "pi.virtual-model-state");
        assert!(d["credErr"].as_str().unwrap().contains("login committed for p"));
        assert!(d["dimNote"].as_str().unwrap().contains("Multiply coordinates by 2.00"));
        assert_eq!(d["pkgDir"], "string");
        assert_eq!(d["docs"], true);
        assert_eq!(d["factory"], "function");
        assert_eq!(d["stream"], "a\n\nb");
        assert_eq!(d["normalized"], 1);
        assert_eq!(d["streaming"]["a"], 1);
        assert_eq!(d["validated"]["n"], 42);
    });
}

#[test]
fn skills_trust_store_and_context_files_use_the_filesystem() {
    rt().block_on(async {
        let scratch = Scratch::new("fs");
        let root = scratch.0.join("proj");
        let skills = root.join("skills");
        std::fs::create_dir_all(skills.join("alpha")).unwrap();
        std::fs::create_dir_all(skills.join("ignored-dir")).unwrap();
        std::fs::write(
            skills.join("alpha/SKILL.md"),
            "---\nname: alpha\ndescription: does alpha things\n---\n# Alpha\n",
        )
        .unwrap();
        std::fs::write(
            skills.join("ignored-dir/SKILL.md"),
            "---\nname: ignored-dir\ndescription: should be skipped\n---\n",
        )
        .unwrap();
        std::fs::write(skills.join(".gitignore"), "ignored-dir/\n").unwrap();
        std::fs::create_dir_all(root.join(".pi/extensions")).unwrap();
        std::fs::write(root.join("AGENTS.md"), "root rules").unwrap();

        let d = run_probe(
            "fs",
            &scratch,
            &format!(
                r##"
            const root = {root:?};
            const loaded = ca.loadSkillsFromDir({{ dir: root + "/skills", source: "test" }});
            const prompt = ca.formatSkillsForPrompt(loaded.skills);
            const store = new ca.ProjectTrustStore(scratch + "/agent");
            store.set(root, true);
            const again = new ca.ProjectTrustStore(scratch + "/agent");
            const ctxFiles = ca.loadProjectContextFiles({{ cwd: root, agentDir: scratch + "/agent" }});
            const shell = ca.getShellConfig();
            const ops = ca.createLocalBashOperations();
            const chunks = [];
            const result = await ops.exec("echo hi-from-bash", root, {{ onData: (b) => chunks.push(String(b)) }});
            return {{
              content: [{{ type: "text", text: "ok" }}],
              details: {{
                names: loaded.skills.map((s) => s.name),
                promptHasAlpha: prompt.includes("alpha") && !prompt.includes("ignored-dir"),
                trusted: again.get(root),
                untrusted: again.get(scratch + "/other"),
                hasTrustRequiring: ca.hasTrustRequiringProjectResources(root),
                ctx: ctxFiles.map((f) => f.content),
                shell: typeof shell.shell,
                exit: result.exitCode,
                out: chunks.join(""),
              }},
            }};
            "##,
                root = root.to_string_lossy()
            ),
        )
        .await;

        assert_eq!(d["names"], json!(["alpha"]));
        assert_eq!(d["promptHasAlpha"], true);
        assert_eq!(d["trusted"], true);
        assert!(d["untrusted"].is_null(), "{d}");
        assert_eq!(d["hasTrustRequiring"], true);
        assert_eq!(d["ctx"], json!(["root rules"]));
        assert_eq!(d["shell"], "string");
        assert_eq!(d["exit"], 0);
        assert!(d["out"].as_str().unwrap().contains("hi-from-bash"), "{d}");
    });
}

#[test]
fn agent_loop_runs_a_scripted_stream_with_a_tool_call() {
    rt().block_on(async {
        let scratch = Scratch::new("loop");
        let d = run_probe(
            "agent_loop",
            &scratch,
            r##"
            const model = { id: "m", name: "m", api: "faux", provider: "faux", baseUrl: "", reasoning: false, input: ["text"], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 1000, maxTokens: 100 };
            const usage = { input: 1, output: 1, cacheRead: 0, cacheWrite: 0, totalTokens: 2, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } };
            let calls = 0;
            const streamFn = (_model, context, _options) => {
              const stream = ai.createAssistantMessageEventStream();
              calls++;
              const message = calls === 1
                ? { role: "assistant", content: [{ type: "toolCall", id: "t1", name: "echo", arguments: { text: "hi" } }], api: "faux", provider: "faux", model: "m", usage, stopReason: "toolUse", timestamp: Date.now() }
                : { role: "assistant", content: [{ type: "text", text: "done" }], api: "faux", provider: "faux", model: "m", usage, stopReason: "stop", timestamp: Date.now() };
              queueMicrotask(() => {
                stream.push({ type: "start", partial: message });
                stream.push({ type: "done", reason: message.stopReason, message });
              });
              return stream;
            };
            const echo = {
              name: "echo", label: "echo", description: "echo",
              parameters: { type: "object", properties: { text: { type: "string" } }, required: ["text"] },
              execute: async (_id, params) => ({ content: [{ type: "text", text: "echo:" + params.text }], details: undefined }),
            };
            const events = [];
            const stream = core.agentLoop(
              [{ role: "user", content: [{ type: "text", text: "go" }], timestamp: 1 }],
              { systemPrompt: "sp", messages: [], tools: [echo] },
              { model, convertToLlm: ca.convertToLlm },
              undefined,
              streamFn,
            );
            for await (const event of stream) events.push(event.type);
            const messages = await stream.result();
            return {
              content: [{ type: "text", text: "ok" }],
              details: { events, roles: messages.map((m) => m.role), calls, tool: messages.find((m) => m.role === "toolResult").content[0].text },
            };
            "##,
        )
        .await;
        assert_eq!(d["calls"], 2, "{d}");
        // `runAgentLoop` declares the initial tool set as a leading system message.
        assert_eq!(
            d["roles"],
            json!(["system", "user", "assistant", "toolResult", "assistant"]),
            "{d}"
        );
        assert_eq!(d["tool"], "echo:hi");
        let events = d["events"].as_array().unwrap();
        assert_eq!(events.first().unwrap(), "agent_start");
        assert_eq!(events.last().unwrap(), "agent_end");
        assert!(events.iter().any(|e| e == "tool_execution_end"), "{d}");
    });
}

#[test]
fn ui_editor_component_edits_multiple_lines_and_submits() {
    rt().block_on(async {
        let scratch = Scratch::new("editor");
        let d = run_probe(
            "editor",
            &scratch,
            r##"
            let submitted = null;
            let cancelled = false;
            const make = globalThis.__pi_ui_make_editor_component;
            const ed = make("Title", "ab\ncd", null, (v) => { submitted = v; }, () => { cancelled = true; });
            // cursor starts at end of "cd"
            ed.handleInput("e");
            ed.handleInput("\x1b[A");          // up -> row 0, col clamped to 2
            ed.handleInput("\x1b\r");          // alt+enter: split "ab" at the end
            ed.handleInput("X");
            ed.handleInput("\x7f");            // backspace removes X
            ed.handleInput("\x1b[B");
            ed.handleInput("\x1b[D");
            ed.handleInput("\x1b[3~");         // delete char under cursor
            const text = ed.getText();
            const rendered = ed.render(40).join("\n");
            ed.handleInput("\r");
            const second = make("T", "", null, () => {}, () => { cancelled = true; });
            second.handleInput("\x1b");
            return { content: [{ type: "text", text: "ok" }], details: { text, submitted, cancelled, hasTitle: rendered.includes("Title") } };
            "##,
        )
        .await;
        // left at column 0 wraps to the end of the empty line above; delete joins "cde" onto it
        assert_eq!(d["text"], "ab\ncde");
        assert_eq!(d["submitted"], "ab\ncde");
        assert_eq!(d["cancelled"], true);
        assert_eq!(d["hasTitle"], true);
    });
}
