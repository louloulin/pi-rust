//! `SessionManager` — upstream's entry-tree store over a JSONL session file.
//!
//! Why this suite exists
//! ---------------------
//!
//! `pi-subagents` statically imports `SessionManager` in
//! `src/shared/fork-context.js:9`, reached from its extension entry through a
//! chain of static imports. A named import that cannot link fails the **whole
//! package**, so before the port the plugin was not merely missing a feature —
//! it did not load, registering no tools and no commands at all. That is what
//! `npm_extension_e2e` reported as
//! `NPM-ACCEPTED pi-subagents: reaches unbridged export "SessionManager"`.
//!
//! The class is portable where `createAgentSession` is not, because it holds no
//! model, no agent loop and no TUI: it is a header line plus append-only entries
//! carrying `id`/`parentId`, and a leaf pointer, over one file. So the port is a
//! transliteration of `packages/coding-agent/src/core/session-manager.ts`.
//!
//! What these tests pin
//! --------------------
//!
//! 1. **The read surface answers from a real file.** The fixture below is written
//!    by this test, in pi.dev's format, and read back through `open()`. An export
//!    that merely *exports* proves nothing — a named import resolving only says
//!    the module declared the name.
//! 2. **`getBranch(null)` is not `getBranch()`.** Upstream's `fromId ?? this.leafId`
//!    collapses an explicit `null` to the leaf; the shim's own
//!    `__pi_sdk_session_path` treats `null` as "no leaf, empty context". Both
//!    spellings are upstream's and they disagree, so both are asserted.
//! 3. **The file-format boundary is a refusal, not a crash or a clobber.**
//!    pi-rust's *own* session files are SQLite, and `pi_session::export` writes
//!    `{"type":"header",…}` — so `open()` on either must raise upstream's own
//!    `Session file is not a valid pi session: <path>` and leave the file alone.
//! 4. **A branch round-trips through the filesystem.** `createBranchedSession`
//!    re-chains the retained path, remaps a compaction's `firstKeptEntryId`, and
//!    re-appends labels as entries; reading the new file back is the only way to
//!    see whether that survived.
//! 5. **The two unported statics throw a named gap**, not `TypeError`.

#![cfg(not(target_arch = "wasm32"))]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost};
use serde_json::{json, Value};

static PROBE_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// A scratch directory that removes itself, so a failing assertion leaves no
/// half-written session file behind for the next run to read.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = PROBE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_session_manager/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_lines(path: &Path, lines: &[&str]) -> PathBuf {
    let mut text = String::new();
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    std::fs::write(path, text).expect("write session file");
    path.to_path_buf()
}

fn as_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Load `source` as a one-tool extension and return the `details` its tool call
/// produced. A fresh host per probe keeps one test's registered surface out of
/// the next one's.
async fn probe(source: &str, params: Value) -> Value {
    let host = JsExtensionHost::with_options(HostOptions::default())
        .await
        .expect("host");
    let unique = PROBE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let entry = std::env::temp_dir().join(format!("pi_session_manager/probe-{unique}.mjs"));
    host.load(
        ExtensionEntry {
            source: entry,
            id: "session_manager".to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe");
    let outcome = host
        .execute_tool("probe", &params.to_string())
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "probe reported an error: {outcome:?}");
    outcome.details.expect("probe details")
}

const SESSION_ID: &str = "0199aaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const START: &str = "2026-10-04T01:02:03.000Z";
const LABEL_AT: &str = "2026-10-04T01:02:05.000Z";

const USER_ONE: &str = "1a2b3c4d";
const ASSISTANT_ONE: &str = "5e6f7a8b";
const LABEL_ONE: &str = "9c0d1e2f";
const USER_TWO: &str = "3a4b5c6d";
const ASSISTANT_TWO: &str = "7e8f9a0b";

/// A well-formed pi.dev session: two turns, a label entry *between* them (so the
/// leaf pointer, the branch and the label resolution are three different
/// answers), the assistant message carrying the provider/model pair
/// `buildSessionContext` reads back as the active model.
fn write_valid_session(dir: &Path) -> PathBuf {
    write_lines(
        &dir.join("session.jsonl"),
        &[
            &format!(
                r#"{{"type":"session","version":3,"id":"{SESSION_ID}","timestamp":"{START}","cwd":"/tmp/pi/project"}}"#
            ),
            &format!(
                r#"{{"type":"message","id":"{USER_ONE}","parentId":null,"timestamp":"{START}","message":{{"role":"user","content":"hi"}}}}"#
            ),
            &format!(
                r#"{{"type":"message","id":"{ASSISTANT_ONE}","parentId":"{USER_ONE}","timestamp":"2026-10-04T01:02:04.000Z","message":{{"role":"assistant","provider":"anthropic","model":"claude-haiku-4-5","content":"hello"}}}}"#
            ),
            &format!(
                r#"{{"type":"label","id":"{LABEL_ONE}","parentId":"{ASSISTANT_ONE}","timestamp":"{LABEL_AT}","targetId":"{USER_ONE}","label":"start"}}"#
            ),
            &format!(
                r#"{{"type":"message","id":"{USER_TWO}","parentId":"{LABEL_ONE}","timestamp":"2026-10-04T01:02:06.000Z","message":{{"role":"user","content":"again"}}}}"#
            ),
            &format!(
                r#"{{"type":"message","id":"{ASSISTANT_TWO}","parentId":"{USER_TWO}","timestamp":"2026-10-04T01:02:07.000Z","message":{{"role":"assistant","provider":"anthropic","model":"claude-haiku-4-5","content":"sure"}}}}"#
            ),
        ],
    )
}

const READ_SURFACE: &str = r##"
    import { SessionManager } from "@earendil-works/pi-coding-agent";

    export default function (pi) {
        pi.registerTool({
            name: "probe",
            label: "probe",
            description: "SessionManager read surface",
            parameters: { type: "object", properties: { path: { type: "string" } }, required: ["path"] },
            execute: async (_toolCallId, params, _signal, _onUpdate, _ctx) => {
                const m = SessionManager.open(params.path);
                const tree = m.getTree();
                const context = m.buildSessionContext();
                let depth = 0;
                for (let node = tree[0]; node; node = node.children[0]) depth++;
                const leaf = m.getLeafEntry();
                const header = m.getHeader();
                return {
                    content: [{ type: "text", text: "ok" }],
                    details: {
                        sessionId: m.getSessionId(),
                        cwd: m.getCwd(),
                        sessionDir: m.getSessionDir(),
                        sessionFile: m.getSessionFile(),
                        persisted: m.isPersisted(),
                        usesDefault: m.usesDefaultSessionDir(),
                        name: m.getSessionName(),
                        leafId: m.getLeafId(),
                        leafType: leaf ? leaf.type : null,
                        headerId: header ? header.id : null,
                        entryCount: m.getEntries().length,
                        branchIds: m.getBranch().map((e) => e.id),
                        branchFromFirst: m.getBranch("1a2b3c4d").map((e) => e.id),
                        branchFromNull: m.getBranch(null).map((e) => e.id),
                        label: m.getLabel("1a2b3c4d"),
                        labelMissing: m.getLabel("deadbeef"),
                        roleOf: m.getEntry("5e6f7a8b").message.role,
                        childIds: m.getChildren("1a2b3c4d").map((e) => e.id),
                        childCountOfLeaf: m.getChildren("7e8f9a0b").length,
                        contextEntryCount: m.buildContextEntries().length,
                        messageCount: context.messages.length,
                        thinkingLevel: context.thinkingLevel,
                        model: context.model,
                        rootId: tree[0] ? tree[0].entry.id : null,
                        rootLabel: tree[0] ? tree[0].label : null,
                        rootLabelTimestamp: tree[0] ? tree[0].labelTimestamp : null,
                        depth: depth,
                    },
                };
            },
        });
    }
"##;

#[test]
fn open_reads_a_real_pi_dev_session_file() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("read");
        let file = write_valid_session(&scratch.0);
        let details = probe(READ_SURFACE, json!({ "path": as_str(&file) })).await;

        assert_eq!(details["sessionId"], SESSION_ID);
        assert_eq!(details["cwd"], "/tmp/pi/project");
        assert_eq!(details["sessionDir"], as_str(&scratch.0));
        assert_eq!(details["sessionFile"], as_str(&file));
        assert_eq!(details["persisted"], true);
        // `open()` with no sessionDir derives the file's parent, which is not
        // the `~/.pi/agent/sessions/<encoded-cwd>` default.
        assert_eq!(details["usesDefault"], false);

        // No `session_info` entry, so the name is `undefined` — not `""`, which
        // is what an explicit clear would answer.
        assert!(details["name"].is_null(), "name: {}", details["name"]);

        // The last entry is a message, not a label: the leaf is the file's last
        // line, and `_buildIndex` advances it per entry regardless of type.
        assert_eq!(details["leafId"], ASSISTANT_TWO);
        assert_eq!(details["leafType"], "message");
        assert_eq!(details["headerId"], SESSION_ID);
        assert_eq!(details["entryCount"], 5);

        // `getBranch()` walks from the leaf; `null` collapses to the leaf, which
        // is the same answer here — the point is that it must not be `[]`.
        assert_eq!(
            details["branchIds"],
            json!([USER_ONE, ASSISTANT_ONE, LABEL_ONE, USER_TWO, ASSISTANT_TWO])
        );
        assert_eq!(details["branchFromNull"], details["branchIds"]);
        // From an inner entry the branch stops there.
        assert_eq!(details["branchFromFirst"], json!([USER_ONE]));

        assert_eq!(details["label"], "start");
        assert!(details["labelMissing"].is_null());
        assert_eq!(details["roleOf"], "assistant");
        assert_eq!(details["childIds"], json!([ASSISTANT_ONE]));
        assert_eq!(details["childCountOfLeaf"], 0);

        // The label entry is on the path, so it is a context entry — but it
        // produces no message, which is why the two counts differ.
        assert_eq!(details["contextEntryCount"], 5);
        assert_eq!(details["messageCount"], 4);
        assert_eq!(details["thinkingLevel"], "off");
        assert_eq!(
            details["model"],
            json!({ "provider": "anthropic", "modelId": "claude-haiku-4-5" })
        );

        // The tree nests one node deep per entry and carries the resolved label
        // on the *node*, not on the entry: `entry.customType` lives on the entry,
        // and a projection that put both in one place would still pass a
        // single-node check.
        assert_eq!(details["rootId"], USER_ONE);
        assert_eq!(details["rootLabel"], "start");
        assert_eq!(details["rootLabelTimestamp"], LABEL_AT);
        assert_eq!(details["depth"], 5);
    });
}

const REFUSES_FOREIGN_FILE: &str = r##"
    import { SessionManager } from "@earendil-works/pi-coding-agent";

    export default function (pi) {
        pi.registerTool({
            name: "probe",
            label: "probe",
            description: "SessionManager refuses a foreign file",
            parameters: { type: "object", properties: { path: { type: "string" } }, required: ["path"] },
            execute: async (_toolCallId, params, _signal, _onUpdate, _ctx) => {
                let message = null;
                let sessionFile = null;
                try {
                    sessionFile = SessionManager.open(params.path).getSessionFile();
                } catch (error) {
                    message = String(error && error.message);
                }
                return {
                    content: [{ type: "text", text: "ok" }],
                    details: { message: message, sessionFile: sessionFile },
                };
            },
        });
    }
"##;

#[test]
fn open_refuses_a_foreign_session_file_without_touching_it() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("foreign");
        // pi-rust's own export spelling: `header`, not `session`, and no `cwd`.
        // This is exactly what `pi_session::export::render_jsonl` writes, so it
        // is the file `ctx.sessionManager.getSessionFile()` most often names.
        let file = write_lines(
            &scratch.path("rust-format.jsonl"),
            &[
                &format!(
                    r#"{{"type":"header","version":3,"id":"{SESSION_ID}","timestamp":"{START}"}}"#
                ),
                &format!(
                    r#"{{"type":"message","id":"{USER_ONE}","parentId":null,"timestamp":"{START}","message":{{"role":"user","content":"hi"}}}}"#
                ),
            ],
        );
        let before = std::fs::read_to_string(&file).expect("read fixture");
        let details = probe(REFUSES_FOREIGN_FILE, json!({ "path": as_str(&file) })).await;

        let message = details["message"].as_str().expect("error message");
        assert!(
            message.contains("Session file is not a valid pi session"),
            "unexpected error: {message}"
        );
        assert!(
            message.contains(&as_str(&file)),
            "the error must name the file it refused: {message}"
        );
        assert!(details["sessionFile"].is_null());

        // The refusal is a refusal: a file that did not parse as a pi session
        // must come back byte-identical, not truncated to a fresh header.
        let after = std::fs::read_to_string(&file).expect("read fixture");
        assert_eq!(before, after, "open() modified a file it refused");
    });
}

const OPENS_MISSING_PATH: &str = r##"
    import { existsSync } from "node:fs";
    import { SessionManager } from "@earendil-works/pi-coding-agent";

    export default function (pi) {
        pi.registerTool({
            name: "probe",
            label: "probe",
            description: "SessionManager on a missing path",
            parameters: { type: "object", properties: { path: { type: "string" } }, required: ["path"] },
            execute: async (_toolCallId, params, _signal, _onUpdate, _ctx) => {
                const m = SessionManager.open(params.path);
                return {
                    content: [{ type: "text", text: "ok" }],
                    details: {
                        sessionFile: m.getSessionFile(),
                        sessionDir: m.getSessionDir(),
                        sessionDirExists: existsSync(m.getSessionDir()),
                        entryCount: m.getEntries().length,
                        headerCwd: m.getHeader() ? m.getHeader().cwd : null,
                        // `createSessionId()` is `uuidv7()`, so the version nibble
                        // is 7 — the one bit of the id a reader can check without
                        // reimplementing the generator.
                        isUuidV7: /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-/.test(m.getSessionId()),
                    },
                };
            },
        });
    }
"##;

#[test]
fn open_on_a_missing_path_keeps_the_explicit_path() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("missing");
        let nested = scratch.0.join("sessions");
        let file = nested.join("fresh.jsonl");
        assert!(!file.exists());

        let details = probe(OPENS_MISSING_PATH, json!({ "path": as_str(&file) })).await;

        // The explicit path survives `newSession()`'s own file naming — that is
        // what makes `--session <path>` mean anything.
        assert_eq!(details["sessionFile"], as_str(&file));
        assert_eq!(details["entryCount"], 0);
        assert_eq!(details["isUuidV7"], true);
        assert_eq!(details["sessionDir"], as_str(&nested));
        // The constructor creates the session directory it was handed.
        assert_eq!(details["sessionDirExists"], true);
        // The header cwd falls back to this process's cwd, because there is no
        // header to read it from.
        assert_eq!(
            details["headerCwd"],
            std::env::current_dir()
                .expect("cwd")
                .to_string_lossy()
                .into_owned()
        );
    });
}

const ROUND_TRIP: &str = r##"
    import { readFileSync } from "node:fs";
    import { SessionManager } from "@earendil-works/pi-coding-agent";

    export default function (pi) {
        pi.registerTool({
            name: "probe",
            label: "probe",
            description: "SessionManager append + createBranchedSession round trip",
            parameters: { type: "object", properties: { path: { type: "string" } }, required: ["path"] },
            execute: async (_toolCallId, params, _signal, _onUpdate, _ctx) => {
                const m = SessionManager.open(params.path);
                const user = m.appendMessage({ role: "user", content: "one" });
                const assistant = m.appendMessage({
                    role: "assistant",
                    provider: "anthropic",
                    model: "claude-haiku-4-5",
                    content: "two",
                });
                m.appendLabelChange(user, "picked");
                // Newlines collapse and the result is trimmed, so the stored name
                // is not the string the caller passed.
                m.appendSessionInfo("  my\n run  ");
                const nameBefore = m.getSessionName();

                const branchFile = m.createBranchedSession(assistant);
                const reopened = SessionManager.open(branchFile);
                const lines = readFileSync(branchFile, "utf8").split("\n").filter(Boolean).length;
                const header = reopened.getHeader();
                const branch = reopened.getBranch();

                return {
                    content: [{ type: "text", text: "ok" }],
                    details: {
                        idIsShort: typeof user === "string" && user.length === 8,
                        idsDiffer: user !== assistant,
                        name: nameBefore,
                        branchFile: branchFile,
                        branchLines: lines,
                        branchEntryCount: reopened.getEntries().length,
                        branchIds: branch.map((e) => e.id),
                        // `[id, parentId]` per entry, root first. Branching
                        // re-chains the retained path, so a label entry sitting
                        // in the middle is gone and its neighbours must now point
                        // at each other.
                        branchChain: branch.map((e) => [e.id, e.parentId]),
                        branchLabels: branch
                            .filter((e) => e.type === "label")
                            .map((e) => ({
                                label: e.label,
                                target: e.targetId,
                                targetIsFirstFixtureEntry: e.targetId === "1a2b3c4d",
                            })),
                        branchLeafId: reopened.getLeafId(),
                        branchLabel: reopened.getLabel(user),
                        branchLabelMissing: reopened.getLabel(assistant),
                        // The session_info entry is not on the user->assistant
                        // path, so the branched session has no name.
                        branchName: reopened.getSessionName(),
                        parentSession: header ? header.parentSession : null,
                        cwd: header ? header.cwd : null,
                    },
                };
            },
        });
    }
"##;

#[test]
fn append_and_create_branched_session_round_trip_through_the_filesystem() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("branch");
        let file = write_valid_session(&scratch.0);
        let details = probe(ROUND_TRIP, json!({ "path": as_str(&file) })).await;

        // `generateId` is 8 hex chars; the two must not collide.
        assert_eq!(details["idIsShort"], true);
        assert_eq!(details["idsDiffer"], true);
        assert_eq!(details["name"], "my  run");

        // Nine lines is the header plus eight entries. Eight is not a guess: the
        // branch is taken from the *loaded* fixture, so the retained path is the
        // fixture chain (e1, e2, label, e4, e5) minus the label entry, plus this
        // test's two appends — six entries — and then both surviving labels are
        // re-appended as entries, giving eight. `getEntries()` drops the header.
        assert_eq!(details["branchLines"], 9);
        assert_eq!(details["branchEntryCount"], 8);

        let ids = details["branchIds"].as_array().expect("branch ids");
        assert_eq!(ids.len(), 8);
        assert_eq!(
            &ids[..4],
            &[
                json!(USER_ONE),
                json!(ASSISTANT_ONE),
                json!(USER_TWO),
                json!(ASSISTANT_TWO),
            ],
            "the fixture order survives branching, with the label entry dropped"
        );
        assert_ne!(ids[6], ids[7], "the two re-appended labels must differ");

        // The distinctive part of `createBranchedSession`, and the part a
        // "does it throw" test cannot see: the label entry that sat between
        // e2 and e4 is gone, so e4 must have been re-chained onto e2 — not left
        // pointing at an entry that is not in the new file.
        let chain = details["branchChain"].as_array().expect("branch chain");
        assert_eq!(chain[0], json!([USER_ONE, null]));
        assert_eq!(chain[1], json!([ASSISTANT_ONE, USER_ONE]));
        assert_eq!(chain[2], json!([USER_TWO, ASSISTANT_ONE]));
        assert_eq!(chain[3], json!([ASSISTANT_TWO, USER_TWO]));
        // The two labels chain onto the tip, so the branch's tip is bookkeeping,
        // exactly as upstream leaves it.
        assert_eq!(chain[6].as_array().expect("pair")[1], ids[5]);
        assert_eq!(chain[7].as_array().expect("pair")[1], ids[6]);
        assert_eq!(details["branchLeafId"], ids[7]);

        // Both labels survive — the fixture's own `start` on e1 and this test's
        // `picked` on the first append — in insertion order.
        assert_eq!(
            details["branchLabels"],
            json!([
                { "label": "start", "target": USER_ONE, "targetIsFirstFixtureEntry": true },
                { "label": "picked", "target": details["branchIds"][4].clone(), "targetIsFirstFixtureEntry": false },
            ])
        );

        assert_eq!(details["branchLabel"], "picked");
        assert!(details["branchLabelMissing"].is_null());
        assert!(details["branchName"].is_null());

        // `parentSession` points back at the file this branch came from, and the
        // cwd is inherited from the session being branched.
        assert_eq!(details["parentSession"], as_str(&file));
        assert_eq!(details["cwd"], "/tmp/pi/project");
    });
}

const NAMED_GAPS: &str = r##"
    import { SessionManager } from "@earendil-works/pi-coding-agent";

    export default function (pi) {
        pi.registerTool({
            name: "probe",
            label: "probe",
            description: "SessionManager unported statics report a named gap",
            parameters: { type: "object", properties: {} },
            execute: async (_toolCallId, _params, _signal, _onUpdate, _ctx) => {
                const report = (fn) => {
                    try {
                        fn();
                        return { threw: false, code: null, message: null };
                    } catch (error) {
                        return {
                            threw: true,
                            code: error && error.code ? error.code : null,
                            message: String(error && error.message),
                        };
                    }
                };
                const inMemory = SessionManager.inMemory("/tmp/pi/project");
                return {
                    content: [{ type: "text", text: "ok" }],
                    details: {
                        list: report(() => SessionManager.list("/tmp")),
                        listAll: report(() => SessionManager.listAll("/tmp")),
                        inMemoryPersisted: inMemory.isPersisted(),
                        inMemoryFile: inMemory.getSessionFile(),
                        inMemoryEntries: inMemory.getEntries().length,
                        inMemoryDir: inMemory.getSessionDir(),
                    },
                };
            },
        });
    }
"##;

#[test]
fn unported_statics_throw_a_named_gap_and_in_memory_never_persists() {
    let runtime = rt();
    runtime.block_on(async {
        let details = probe(NAMED_GAPS, json!({})).await;

        for key in ["list", "listAll"] {
            let entry = &details[key];
            assert_eq!(entry["threw"], true, "{key} did not throw");
            assert_eq!(entry["code"], "ERR_PI_SDK_UNIMPLEMENTED");
            let message = entry["message"].as_str().expect("gap message");
            assert!(
                message.contains(&format!("SessionManager.{key}")),
                "{key} gap must name itself: {message}"
            );
        }

        // `inMemory` is the one constructor that must touch no filesystem at all.
        assert_eq!(details["inMemoryPersisted"], false);
        assert!(details["inMemoryFile"].is_null());
        assert_eq!(details["inMemoryEntries"], 0);
        assert_eq!(details["inMemoryDir"], "");
    });
}

/// A named import of `SessionManager` must *link*, which is the property that
/// unblocks `pi-subagents`. The tests above prove behaviour; this one pins the
/// module-graph property they all depend on, so a future reword of the export
/// table cannot silently trade behaviour for a load failure.
#[test]
fn the_export_links_as_a_named_import() {
    let runtime = rt();
    runtime.block_on(async {
        let details = probe(
            r##"
            import { SessionManager } from "@earendil-works/pi-coding-agent";

            export default function (pi) {
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "named import binding",
                    parameters: { type: "object", properties: {} },
                    execute: async () => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            isFunction: typeof SessionManager === "function",
                            statics: ["open", "create", "continueRecent", "inMemory", "forkFrom", "list", "listAll"]
                                .filter((name) => typeof SessionManager[name] === "function"),
                            methods: [
                                "newSession", "isPersisted", "getCwd", "getSessionDir", "usesDefaultSessionDir",
                                "getSessionId", "getSessionFile", "getSessionName", "getLeafId", "getLeafEntry",
                                "getEntry", "getChildren", "getLabel", "getBranch", "buildContextEntries",
                                "buildSessionContext", "getHeader", "getEntries", "getTree", "createBranchedSession",
                                "appendMessage", "appendLabelChange", "branch", "resetLeaf", "branchWithSummary",
                                "setSessionFile",
                            ].filter((name) => typeof SessionManager.prototype[name] === "function"),
                        },
                    }),
                });
            }
        "##,
            json!({}),
        )
        .await;

        assert_eq!(details["isFunction"], true);
        // Seven statics: five real, two throwing their own named gap. Both count
        // as bound — a caller must reach the gap error, not `TypeError`.
        assert_eq!(
            details["statics"],
            json!(["open", "create", "continueRecent", "inMemory", "forkFrom", "list", "listAll"])
        );
        assert_eq!(
            details["methods"].as_array().expect("methods").len(),
            26,
            "a method left unbound is a TypeError in a plugin: {}",
            details["methods"]
        );
    });
}
