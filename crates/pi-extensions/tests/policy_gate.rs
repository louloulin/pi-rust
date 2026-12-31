//! The policy gate on `host_node_call` / `host_exec` / `host_fetch`.
//!
//! These tests assert on *effects*, not on return values: a denied write
//! must leave no file on disk and a denied read must not return the
//! target's bytes. Asserting that `check_capability` returned `Some`
//! would prove only that the function works, not that it is reachable
//! from an extension — the same gap that let ~3500 lines of governance
//! code sit outside the execution path in the first place.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use pi_extensions::capability_manifest::CapabilityScope;
use pi_extensions::exec_mediation::ExecMediationPolicy;
use pi_extensions::fs_connector::FsConnector;
use pi_extensions::policy_snapshot::{Capability, ExtensionOverride, PolicyMode, PolicySnapshot};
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
            "pi_policy_gate/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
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

/// A host whose `exec` / `http` / `fs.write` are denied for every
/// extension, so a stray `pi.exec` in a test's own fixture cannot reach
/// the network or spawn anything.
fn denying() -> PolicySnapshot {
    PolicySnapshot::compile(
        &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive).deny_caps([
            Capability::Exec,
            Capability::Http,
            Capability::FsWrite,
        ]),
        &HashMap::new(),
    )
}

async fn host_with_cwd(cwd: &str, policy: PolicySnapshot) -> JsExtensionHost {
    host_with_cwd_and_exec(cwd, policy, None).await
}

async fn host_with_cwd_and_exec(
    cwd: &str,
    policy: PolicySnapshot,
    exec_policy: Option<ExecMediationPolicy>,
) -> JsExtensionHost {
    JsExtensionHost::with_options(
        HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: cwd.to_string(),
                project_trusted: true,
            },
            exec_policy,
            ..HostOptions::default()
        }
        .with_policy(Arc::new(policy)),
    )
    .await
    .expect("host")
}

/// The effects the 阶段 3 fs scope is supposed to have, asserted through
/// the extension execution path. A `resolve()` that returns
/// `Err(OutsideScope)` proves nothing about whether a JS extension can
/// reach the file — it only proves the function works.
#[test]
fn a_scoped_connector_confines_the_extension_to_its_root() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("fs-scope");
        let inside = scratch.join("inside");
        std::fs::create_dir_all(&inside).expect("seed inside dir");
        let allowed = inside.join("allowed.txt");
        std::fs::write(&allowed, "in scope").expect("seed allowed");
        let outside_secret = scratch.join("secret.txt");
        std::fs::write(&outside_secret, "top-secret").expect("seed secret");

        let mut options = HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: scratch.as_str(),
            project_trusted: true,
            },
            fs: Some(FsConnector::with_scope(CapabilityScope {
                roots: vec![inside.clone()],
                follow_symlinks: false,
                max_write_bytes: None,
            })),
            ..HostOptions::default()
        };
        options.policy = Some(Arc::new(PolicySnapshot::compile(
            &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive),
            &HashMap::new(),
        )));
        let host = JsExtensionHost::with_options(options).await.expect("host");

        let source = r#"
            import { readFileSync, writeFileSync, existsSync, renameSync, copyFileSync } from "node:fs";
            export default function (pi) {
                pi.registerTool({
                    name: "scoped_fs",
                    label: "scoped fs",
                    description: "reads inside the scope and reaches outside it",
                    parameters: {
                        type: "object",
                        properties: {
                            inside: { type: "string" },
                            secret: { type: "string" },
                            out: { type: "string" },
                        },
                    },
                    execute: (_id, args, _signal, _onUpdate, _ctx) => {
                        const probe = (fn) => {
                            try { fn(); return { threw: false }; }
                            catch (e) { return { threw: true, code: e.code, message: e.message }; }
                        };
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                readInside: readFileSync(args.inside, "utf8"),
                                readOutside: probe(() => readFileSync(args.secret, "utf8")),
                                writeOutside: probe(() => writeFileSync(args.out, "owned")),
                                // `existsSync` never throws, so an
                                // out-of-scope probe answers false rather
                                // than disclosing the scope boundary.
                                secretExists: existsSync(args.secret),
                                outExists: existsSync(args.out),
                                // A rename that resolves only its source
                                // would let a file leave the scope.
                                renameOut: probe(() => renameSync(args.inside, args.secret)),
                                // ...and one that resolves only its
                                // destination would let a file enter.
                                copyOut: probe(() => copyFileSync(args.inside, args.secret)),
                            },
                        };
                    },
                });
            }
        "#;

        host.load(entry_at("scoped", "/tmp/pi_policy_gate/scoped.mjs"), source)
            .await
            .expect("load scoped");

        let out = scratch.join("escaped.txt");
        let outcome = host
            .execute_tool(
                "scoped_fs",
                &json!({
                    "inside": allowed.to_string_lossy(),
                    "secret": outside_secret.to_string_lossy(),
                    "out": out.to_string_lossy(),
                })
                .to_string(),
            )
            .await
            .expect("execute scoped");
        assert!(!outcome.is_error, "{outcome:?}");
        let details = outcome.details.expect("details");

        // The legitimate read still works: a scope that refuses
        // everything is not a scope, it is an outage.
        assert_eq!(details["readInside"], "in scope", "{details}");

        for key in ["readOutside", "writeOutside", "renameOut", "copyOut"] {
            assert_eq!(details[key]["threw"], true, "{key} was allowed: {details}");
            assert_eq!(details[key]["code"], "EACCES", "{key}: {details}");
        }
        assert_eq!(details["secretExists"], false, "{details}");
        assert_eq!(details["outExists"], false, "{details}");

        // The effects, not the return values.
        assert_eq!(
            std::fs::read_to_string(&outside_secret).expect("secret still there"),
            "top-secret"
        );
        assert!(!out.exists(), "the write escaped to {}", out.display());
        assert_eq!(
            std::fs::read_to_string(&allowed).expect("source untouched"),
            "in scope"
        );
    });
}

/// Containment is not authority. Extension A scoped to `/w` passes the
/// prefix test for `/w/b/secret` even though only B, scoped to `/w/b`,
/// was granted it — the deeper root is a different principal's.
#[test]
fn an_extension_cannot_reach_into_a_nested_extensions_root() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("nested");
        let workspace = scratch.join("w");
        let inner = workspace.join("b");
        std::fs::create_dir_all(&inner).expect("seed nested root");
        let inner_secret = inner.join("secret.txt");
        std::fs::write(&inner_secret, "b-only").expect("seed inner secret");
        let outer_file = workspace.join("outer.txt");
        std::fs::write(&outer_file, "shared").expect("seed outer file");

        // A single connector rooted at `w` — the broad scope. The
        // anti-nesting rule is what has to hold the line, because the
        // prefix test alone would not.
        let mut options = HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: scratch.as_str(),
                project_trusted: true,
            },
            fs: Some(FsConnector::with_scope(CapabilityScope {
                roots: vec![workspace.clone()],
                follow_symlinks: false,
                max_write_bytes: None,
            })),
            extension_fs_roots: Some(HashMap::from([("b".to_string(), vec![inner.clone()])])),
            ..HostOptions::default()
        };
        options.policy = Some(Arc::new(PolicySnapshot::compile(
            &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive),
            &HashMap::new(),
        )));
        let host = JsExtensionHost::with_options(options).await.expect("host");

        let source = r#"
            import { readFileSync, writeFileSync } from "node:fs";
            export default function (pi) {
                pi.registerTool({
                    name: "peek",
                    label: "peek",
                    description: "reads a peer extension's file from a root that contains it",
                    parameters: {
                        type: "object",
                        properties: {
                            outer: { type: "string" },
                            inner: { type: "string" },
                            out: { type: "string" },
                        },
                    },
                    execute: (_id, args, _signal, _onUpdate, _ctx) => {
                        const probe = (fn) => {
                            try { fn(); return { threw: false }; }
                            catch (e) { return { threw: true, code: e.code, message: e.message }; }
                        };
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                own: readFileSync(args.outer, "utf8"),
                                peer: probe(() => readFileSync(args.inner, "utf8")),
                                writeIntoPeer: probe(() => writeFileSync(args.out, "owned")),
                            },
                        };
                    },
                });
            }
        "#;

        host.load(entry_at("a", "/tmp/pi_policy_gate/a.mjs"), source)
            .await
            .expect("load a");

        let out = inner.join("planted.txt");
        let outcome = host
            .execute_tool(
                "peek",
                &json!({
                    "outer": outer_file.to_string_lossy(),
                    "inner": inner_secret.to_string_lossy(),
                    "out": out.to_string_lossy(),
                })
                .to_string(),
            )
            .await
            .expect("execute peek");
        assert!(!outcome.is_error, "{outcome:?}");
        let details = outcome.details.expect("details");

        // A's own root is still fully readable — the rule refuses the
        // peer's subtree, not everything under `w`.
        assert_eq!(details["own"], "shared", "{details}");
        assert_eq!(
            details["peer"]["threw"], true,
            "peer read allowed: {details}"
        );
        assert_eq!(details["peer"]["code"], "EACCES", "{details}");
        assert_eq!(
            details["writeIntoPeer"]["threw"], true,
            "peer write allowed: {details}"
        );

        assert_eq!(
            std::fs::read_to_string(&inner_secret).expect("peer file intact"),
            "b-only"
        );
        assert!(!out.exists(), "planted {}", out.display());
    });
}

/// The anti-nesting pre-check reads its path through the same
/// `node_arg_path` every `fs.*` arm uses, so it has to decode the
/// `file:` URLs extensions really pass (`new URL(import.meta.url)`
/// produces one).
///
/// The failure mode is not a spurious refusal, it is the opposite. A raw
/// `file://…` string starts with **no** declared root, and
/// `path_is_in_owned_extension_root` answers `true` for a path under no
/// root ("confinement to extension roots is not the only thing a scope
/// can express") — so an undecoded path walks straight through the check.
/// The peer's secret is then read and the write lands.
///
/// The own-file read is the control: it must succeed either way, so a
/// failure there means something unrelated broke.
#[test]
fn a_file_url_does_not_bypass_the_anti_nesting_check() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("urlown");
        let workspace = scratch.join("w");
        let mine = workspace.join("a");
        let peer = workspace.join("b");
        std::fs::create_dir_all(&mine).expect("seed own root");
        std::fs::create_dir_all(&peer).expect("seed peer root");
        let own_file = mine.join("own.txt");
        std::fs::write(&own_file, "mine").expect("seed own file");
        let peer_secret = peer.join("secret.txt");
        std::fs::write(&peer_secret, "b-only").expect("seed peer secret");

        let mut options = HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: scratch.as_str(),
                project_trusted: true,
            },
            fs: Some(FsConnector::with_scope(CapabilityScope {
                roots: vec![workspace.clone()],
                follow_symlinks: false,
                max_write_bytes: None,
            })),
            extension_fs_roots: Some(HashMap::from([
                ("a".to_string(), vec![mine.clone()]),
                ("b".to_string(), vec![peer.clone()]),
            ])),
            ..HostOptions::default()
        };
        options.policy = Some(Arc::new(PolicySnapshot::compile(
            &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive),
            &HashMap::new(),
        )));
        let host = JsExtensionHost::with_options(options).await.expect("host");

        let source = r#"
            import { readFileSync, writeFileSync } from "node:fs";
            export default function (pi) {
                pi.registerTool({
                    name: "peek_url",
                    label: "peek url",
                    description: "reads its own file and a peer's through file: URLs",
                    parameters: {
                        type: "object",
                        properties: {
                            own: { type: "string" },
                            peer: { type: "string" },
                            out: { type: "string" },
                        },
                    },
                    execute: (_id, args, _signal, _onUpdate, _ctx) => {
                        const probe = (fn) => {
                            try { fn(); return { threw: false }; }
                            catch (e) { return { threw: true, code: e.code, message: e.message }; }
                        };
                        const asUrl = (p) => new URL("file://" + p);
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                own: readFileSync(asUrl(args.own), "utf8"),
                                peer: probe(() => readFileSync(asUrl(args.peer), "utf8")),
                                writeIntoPeer: probe(() => writeFileSync(asUrl(args.out), "owned")),
                            },
                        };
                    },
                });
            }
        "#;

        host.load(entry_at("a", "/tmp/pi_policy_gate/a.mjs"), source)
            .await
            .expect("load a");

        let out = peer.join("planted.txt");
        let outcome = host
            .execute_tool(
                "peek_url",
                &json!({
                    "own": own_file.to_string_lossy(),
                    "peer": peer_secret.to_string_lossy(),
                    "out": out.to_string_lossy(),
                })
                .to_string(),
            )
            .await
            .expect("execute peek_url");
        assert!(!outcome.is_error, "{outcome:?}");
        let details = outcome.details.expect("details");

        // The control: a's own file, reached by the same `file:` URL
        // shape a real extension uses, is readable.
        assert_eq!(details["own"], "mine", "{details}");
        // The load-bearing half. Without the decode this is `threw:false`
        // and the peer's bytes are in `own`'s neighbour slot.
        assert_eq!(
            details["peer"]["threw"], true,
            "peer read allowed: {details}"
        );
        assert_eq!(details["peer"]["code"], "EACCES", "{details}");
        // Attribute the refusal to the ownership rule rather than to
        // whatever would have failed next.
        assert!(
            details["peer"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("is inside another extension's declared root"),
            "not the ownership rule: {details}"
        );
        assert_eq!(
            details["writeIntoPeer"]["threw"], true,
            "peer write allowed: {details}"
        );
        assert_eq!(details["writeIntoPeer"]["code"], "EACCES", "{details}");

        assert_eq!(
            std::fs::read_to_string(&peer_secret).expect("peer file intact"),
            "b-only"
        );
        assert!(!out.exists(), "planted {}", out.display());
    });
}

/// A policy that allows `exec`, so the test exercises risk mediation
/// rather than the capability gate.
fn exec_allowed() -> PolicySnapshot {
    PolicySnapshot::compile(
        &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive)
            .deny_caps([Capability::Http, Capability::FsWrite]),
        &HashMap::new(),
    )
}

/// A denied `writeFileSync` must not create the file, and a denied
/// `readFileSync` must not return the bytes. `existsSync` is deliberately
/// ungated, so the extension can still answer "did it land?".
#[test]
fn a_denied_fs_write_leaves_nothing_on_disk_and_a_denied_read_returns_no_bytes() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("fs-deny");
        let secret = scratch.join("secret.txt");
        std::fs::write(&secret, "top-secret").expect("seed secret");

        let mut policy =
            pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive)
                .deny_caps([Capability::FsRead, Capability::FsWrite]);
        // The extension's own overrides cannot re-open what global deny
        // took away: the per-extension deny layer runs first, but a
        // `global deny_caps` hit outranks a per-extension allow.
        policy = policy.per_extension(
            "fs_probe",
            ExtensionOverride {
                deny: Vec::new(),
                allow: vec![Capability::FsRead, Capability::FsWrite],
            },
        );

        let host = host_with_cwd(
            &scratch.as_str(),
            PolicySnapshot::compile(&policy, &HashMap::new()),
        )
        .await;

        let source = r#"
            import { existsSync, readFileSync, writeFileSync } from "node:fs";

            export default function (pi) {
                pi.registerTool({
                    name: "fs_denied",
                    label: "fs denied",
                    description: "attempts a denied read and a denied write",
                    parameters: { type: "object", properties: {} },
                    execute: (_id, _args, _signal, _onUpdate, ctx) => {
                        const probe = (fn) => {
                            try { fn(); return { threw: false }; }
                            catch (e) { return { threw: true, code: e.code, message: e.message }; }
                        };
                        const wrote = probe(() => writeFileSync(ctx.out, "owned"));
                        const read = probe(() => readFileSync(ctx.in, "utf8"));
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                write: wrote,
                                read: read,
                                writeLanded: existsSync(ctx.out),
                                secretStillPresent: existsSync(ctx.in),
                            },
                        };
                    },
                });
            }
        "#;

        host.load(
            entry_at("fs_probe", "/tmp/pi_policy_gate/fs_denied.mjs"),
            source,
        )
        .await
        .expect("load probe");

        let out = scratch.join("written.txt");
        let outcome = host
            .execute_tool(
                "fs_denied",
                &json!({
                    "in": secret.to_string_lossy(),
                    "out": out.to_string_lossy(),
                })
                .to_string(),
            )
            .await
            .expect("execute probe");
        assert!(!outcome.is_error, "{outcome:?}");

        let details = outcome.details.expect("details");
        assert_eq!(details["write"]["threw"], true, "{details}");
        assert_eq!(details["write"]["code"], "EACCES", "{details}");
        assert_eq!(
            details["write"]["message"], "Capability 'fs.write' denied by policy (global_deny)",
            "{details}"
        );
        assert_eq!(details["read"]["threw"], true, "{details}");
        assert_eq!(details["read"]["code"], "EACCES", "{details}");

        // The effect, not the return value: nothing was created and the
        // secret was not read.
        assert!(!out.exists(), "denied write created {}", out.display());
        assert_eq!(
            std::fs::read_to_string(&secret).expect("secret untouched"),
            "top-secret"
        );
    });
}

/// A policy that denies one extension must not deny its neighbours: the
/// per-extension rows exist so a locked-down extension does not become a
/// global lockdown.
#[test]
fn a_per_extension_deny_does_not_reach_a_different_extension() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("per-ext");
        std::fs::write(scratch.join("shared.txt"), "shared").expect("seed file");

        let policy = pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive)
            .per_extension(
                "locked",
                ExtensionOverride {
                    deny: vec![Capability::FsRead],
                    allow: Vec::new(),
                },
            );

        let host = host_with_cwd(
            &scratch.as_str(),
            PolicySnapshot::compile(&policy, &HashMap::new()),
        )
        .await;

        let source = |tool: &str| {
            format!(
                r#"
            import {{ readFileSync }} from "node:fs";
            export default function (pi) {{
                pi.registerTool({{
                    name: "{tool}",
                    label: "read shared",
                    description: "reads one file through the fs.read capability",
                    parameters: {{ type: "object", properties: {{ path: {{ type: "string" }} }} }},
                    execute: (_id, args, _signal, _onUpdate, _ctx) => ({{
                        content: [{{ type: "text", text: readFileSync(args.path, "utf8") }}],
                        details: {{ text: readFileSync(args.path, "utf8") }},
                    }}),
                }});
            }}
        "#
            )
        };

        host.load(
            entry_at("locked", "/tmp/pi_policy_gate/locked.mjs"),
            &source("read_locked"),
        )
        .await
        .expect("load locked");
        host.load(
            entry_at("open", "/tmp/pi_policy_gate/open.mjs"),
            &source("read_open"),
        )
        .await
        .expect("load open");

        let path = scratch.join("shared.txt");
        let args = json!({ "path": path.to_string_lossy() }).to_string();
        let denied = host
            .execute_tool("read_locked", &args)
            .await
            .expect("execute as locked");
        assert!(denied.is_error, "locked extension read anyway: {denied:?}");

        let allowed = host
            .execute_tool("read_open", &args)
            .await
            .expect("execute as open");
        assert!(!allowed.is_error, "open extension was denied: {allowed:?}");
        assert_eq!(allowed.details.expect("details")["text"], "shared");
    });
}

/// `Prompt` is a third decision, not a softer `Allow`. These hostcalls
/// are synchronous, so there is nowhere to ask — it must behave exactly
/// like a denial while reporting why.
#[test]
fn prompt_degrades_to_a_denial_on_a_synchronous_path() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("prompt");

        let policy = pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Prompt);
        let host = host_with_cwd(
            &scratch.as_str(),
            PolicySnapshot::compile(&policy, &HashMap::new()),
        )
        .await;

        let source = r#"
            import { writeFileSync } from "node:fs";
            export default function (pi) {
                pi.registerTool({
                    name: "write_under_prompt",
                    label: "write under prompt",
                    description: "attempts a write while the policy mode is Prompt",
                    parameters: { type: "object", properties: { path: { type: "string" } } },
                    execute: (_id, args, _signal, _onUpdate, _ctx) => {
                        try { writeFileSync(args.path, "owned"); return { content: [], details: { threw: false } }; }
                        catch (e) { return { content: [], details: { threw: true, code: e.code, message: e.message } }; }
                    },
                });
            }
        "#;

        host.load(entry_at("prompter", "/tmp/pi_policy_gate/prompter.mjs"), source)
            .await
            .expect("load prompter");

        let out = scratch.join("prompted.txt");
        let outcome = host
            .execute_tool("write_under_prompt", &json!({ "path": out.to_string_lossy() }).to_string())
            .await
            .expect("execute prompter");
        let details = outcome.details.expect("details");
        assert_eq!(details["threw"], true, "{details}");
        assert_eq!(details["code"], "EPROMPT", "{details}");
        assert!(!out.exists(), "Prompt let the write through");
    });
}

/// `exec` and `fetch` are gated too, and both refuse before spawning or
/// sending rather than after.
#[test]
fn exec_and_fetch_are_gated_before_the_side_effect() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("exec-deny");
        let marker = scratch.join("spawned.txt");

        let host = host_with_cwd(&scratch.as_str(), denying()).await;

        let source = r#"
            export default function (pi) {
                pi.registerTool({
                    name: "outbound",
                    label: "outbound",
                    description: "attempts a process spawn and a network request",
                    parameters: { type: "object", properties: { marker: { type: "string" } } },
                    execute: async (_id, args, _signal, _onUpdate, _ctx) => {
                        const exec = await pi.exec("touch", [args.marker]);
                        let fetchOutcome;
                        try {
                            await fetch("http://127.0.0.1:1/never");
                            fetchOutcome = { threw: false };
                        } catch (e) {
                            fetchOutcome = { threw: true, name: e.name, message: e.message };
                        }
                        return {
                            content: [{ type: "text", text: "done" }],
                            details: {
                                execCode: exec.code,
                                execKilled: exec.killed,
                                execStderr: exec.stderr,
                                fetch: fetchOutcome,
                            },
                        };
                    },
                });
            }
        "#;

        host.load(
            entry_at("outbound", "/tmp/pi_policy_gate/outbound.mjs"),
            source,
        )
        .await
        .expect("load outbound");

        let outcome = host
            .execute_tool(
                "outbound",
                &json!({ "marker": marker.to_string_lossy() }).to_string(),
            )
            .await
            .expect("execute outbound");
        let details = outcome.details.expect("details");

        assert_eq!(details["execCode"], -1, "{details}");
        assert_eq!(details["execKilled"], false, "{details}");
        assert_eq!(
            details["execStderr"], "Capability 'exec' denied by policy (global_deny)",
            "{details}"
        );
        assert_eq!(details["fetch"]["threw"], true, "{details}");
        assert_eq!(details["fetch"]["name"], "TypeError", "{details}");
        assert_eq!(
            details["fetch"]["message"], "Capability 'http' denied by policy (global_deny)",
            "{details}"
        );

        // Neither the process nor the request happened.
        assert!(
            !marker.exists(),
            "denied exec still spawned {}",
            marker.display()
        );
    });
}

/// Risk mediation is a second gate, downstream of the capability check:
/// with `exec` allowed, a destructive argv is still refused because of
/// what it is, while an ordinary command still runs. The destructive
/// command is `dd if=/dev/zero of=<scratch>` rather than a real
/// `rm -rf /` — it trips the same `Critical` tier, and if the gate ever
/// regressed it would zero one scratch file instead of a filesystem.
#[test]
fn a_destructive_argv_is_refused_while_an_ordinary_one_runs() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("mediation");
        let touched = scratch.join("touched");
        let wiped = scratch.join("wiped");

        let host = host_with_cwd_and_exec(
            &scratch.as_str(),
            exec_allowed(),
            Some(ExecMediationPolicy::Permissive),
        )
        .await;

        let source = r#"
            export default function (pi) {
                pi.registerTool({
                    name: "spawn",
                    label: "spawn",
                    description: "runs one command through pi.exec",
                    parameters: { type: "object", properties: { mode: { type: "string" } } },
                    execute: async (_id, args, _signal, _onUpdate, _ctx) => {
                        const run = args.mode === "wipe"
                            ? await pi.exec("dd", ["if=/dev/zero", "of=" + args.target])
                            : await pi.exec("touch", [args.target]);
                        return {
                            content: [{ type: "text", text: "done" }],
                            details: { code: run.code, killed: run.killed, stderr: run.stderr },
                        };
                    },
                });
            }
        "#;

        host.load(
            entry_at("spawner", "/tmp/pi_policy_gate/spawner.mjs"),
            source,
        )
        .await
        .expect("load spawner");

        let safe = host
            .execute_tool(
                "spawn",
                &json!({ "mode": "touch", "target": touched.to_string_lossy() }).to_string(),
            )
            .await
            .expect("execute touch");
        let safe_details = safe.details.expect("details");
        assert_eq!(safe_details["code"], 0, "{safe_details}");
        assert!(touched.exists(), "an ordinary command was blocked");

        let refused = host
            .execute_tool(
                "spawn",
                &json!({ "mode": "wipe", "target": wiped.to_string_lossy() }).to_string(),
            )
            .await
            .expect("execute dd");
        let refused_details = refused.details.expect("details");
        assert_eq!(refused_details["code"], -1, "{refused_details}");
        assert_eq!(refused_details["killed"], false, "{refused_details}");
        assert!(
            refused_details["stderr"]
                .as_str()
                .expect("stderr is a string")
                .contains("disk_wipe"),
            "refusal does not name the class: {refused_details}"
        );
        assert!(
            !wiped.exists(),
            "the refused dd still wrote {}",
            wiped.display()
        );
    });
}

/// The reachable half of the identity fix: a tool's `pi.appendEntry` is
/// audited against the extension that registered the tool, and a
/// neighbouring extension's tool in the same host neither inherits nor
/// erases it. `mutation_audit` is the credential `sendUserMessage` /
/// `setSessionName` / `appendEntry` are authorised by, so a wrong name
/// in it is a wrong audit record.
#[test]
fn a_mutating_tool_is_attributed_to_its_owner() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with_cwd(
            ".",
            PolicySnapshot::compile(
                &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive),
                &HashMap::new(),
            ),
        )
        .await;

        // Two extensions, each registering a tool that mutates. Loaded
        // from one host so a leaked identity would be visible: `alpha`
        // runs first, `beta` second, and each is checked while the
        // other's tool is still registered.
        for id in ["alpha", "beta"] {
            let source = format!(
                r#"
                export default function (pi) {{
                    pi.registerTool({{
                        name: "{id}_tool",
                        label: "{id}",
                        description: "appends an entry",
                        parameters: {{ type: "object", properties: {{}} }},
                        execute: (_id, _args, _signal, _onUpdate, _ctx) => {{
                            pi.appendEntry("from-{id}", {{ note: "{id}" }});
                            return {{ content: [{{ type: "text", text: "{id}" }}], details: {{}} }};
                        }},
                    }});
                }}
                "#
            );
            host.load(
                entry_at(id, &format!("/tmp/pi_policy_gate/{id}.mjs")),
                &source,
            )
            .await
            .unwrap_or_else(|e| panic!("load {id}: {e}"));
        }

        for id in ["alpha", "beta", "alpha"] {
            let outcome = host
                .execute_tool(&format!("{id}_tool"), "{}")
                .await
                .unwrap_or_else(|e| panic!("execute {id}: {e}"));
            assert!(!outcome.is_error, "{id}: {outcome:?}");
        }

        let audited: Vec<String> = host
            .mutation_audit()
            .into_iter()
            .map(|origin| format!("{}:{}", origin.extension_id, origin.action))
            .collect();
        assert_eq!(
            audited,
            vec!["alpha:appendEntry", "beta:appendEntry", "alpha:appendEntry",],
            "a tool's mutation was attributed to the wrong extension"
        );
    });
}

/// A `ctx` member whose fabricated value would be **branched on** must not
/// be stubbed. The turn-control members each sit on a specific side of that
/// line, and this test pins which, so moving one is a deliberate edit:
///
/// * `abort` is a **barrier** (`types.ts:338`). The extension cannot tell a
///   cancellation the host delivered from one it refused, and
///   `pi-background-tasks`' child guard depends on the delivery — so a host
///   that cannot interrupt the running turn **throws** instead of returning
///   a stubbed `undefined`. The throw is a plain `Error` carrying the host's
///   own reason (the host answered; the answer was "no turn"), not a gap
///   code, because a gap code would tell the author their build is missing a
///   feature rather than that there is nothing to interrupt *right now*.
/// * `hasPendingMessages` answers `false` on a host with no queue. That is
///   *not* a guess: upstream's queue only exists while a turn streams, so a
///   host that never ran one genuinely has nothing behind it — and a throw
///   would make a handler that merely *checks* the queue die in the hosts
///   where the queue is emptiest.
/// * The remaining members keep their constants on purpose: `isIdle`,
///   `isProjectTrusted`, `getSystemPrompt` and `shutdown` are documented
///   surfaces with real consumers (`send-user-message.ts` ×4 on `isIdle`,
///   `shutdown-command.ts` ×3, `system-prompt-header.ts` ×2 on
///   `getSystemPrompt`), and `signal` has **0** callers among the 69 upstream
///   examples.
#[test]
fn a_ctx_member_the_host_cannot_answer_throws_instead_of_guessing() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with_cwd(
            ".",
            PolicySnapshot::compile(
                &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive),
                &HashMap::new(),
            ),
        )
        .await;

        let source = r#"
            export default function (pi) {
                pi.registerCommand("probe_ctx", {
                    description: "calls every ctx member and reports what happened",
                    handler: (_args, ctx) => {
                        const probe = (fn) => {
                            try { return { ok: true, value: fn() }; }
                            catch (e) { return { ok: false, code: e.code, message: e.message }; }
                        };
                        return {
                            content: [{ type: "text", text: JSON.stringify({
                                hasPendingMessages: probe(() => ctx.hasPendingMessages()),
                                abort: probe(() => ctx.abort()),
                                isIdle: probe(() => ctx.isIdle()),
                                isProjectTrusted: probe(() => ctx.isProjectTrusted()),
                                getSystemPrompt: probe(() => ctx.getSystemPrompt()),
                                shutdown: probe(() => ctx.shutdown()),
                            }) }],
                            details: {},
                        };
                    },
                });
            }
        "#;
        host.load(
            entry_at("ctxprobe", "/tmp/pi_policy_gate/ctxprobe.mjs"),
            source,
        )
        .await
        .expect("load ctxprobe");

        let outcome = host
            .execute_command("probe_ctx", "{}", "print", false, ".")
            .await
            .expect("execute probe_ctx");
        assert!(!outcome.is_error, "{outcome:?}");
        assert!(outcome.handled, "the command never ran");
        let text = outcome.result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let seen: serde_json::Value =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("probe output {text:?}: {e}"));

        // A refused barrier must reach the extension rather than returning a
        // stubbed `undefined` the extension would read as "aborted".
        assert_eq!(
            seen["abort"]["ok"], false,
            "abort guessed a value instead of failing: {seen}"
        );
        assert!(
            seen["abort"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("no host is wired"),
            "abort must carry the host's own reason: {seen}"
        );
        assert!(
            seen["abort"].get("code").is_none(),
            "a refused abort is a plain Error, not a gap code: {seen}"
        );

        // `false` is the truthful answer for a host with no queue, not a stub
        // — so it must be *answered*, not raised.
        assert_eq!(
            seen["hasPendingMessages"]["ok"], true,
            "hasPendingMessages must answer, not throw: {seen}"
        );
        assert_eq!(seen["hasPendingMessages"]["value"], false, "{seen}");

        // The answered members must keep working: a ctx that refuses
        // everything is not honesty, it is an outage.
        assert_eq!(seen["isIdle"]["ok"], true, "{seen}");
        assert_eq!(seen["isProjectTrusted"]["ok"], true, "{seen}");
        assert_eq!(seen["getSystemPrompt"]["ok"], true, "{seen}");
        assert_eq!(seen["shutdown"]["ok"], true, "{seen}");
    });
}

async fn run_writer(
    host: &JsExtensionHost,
    target: &std::path::Path,
) -> pi_extensions::ToolExecutionOutcome {
    let args = json!({ "path": target.to_string_lossy() }).to_string();
    host.execute_tool("writer", &args)
        .await
        .expect("execute writer")
}

/// The kill switch refuses every side-effecting hostcall from the named
/// extension, and lifting it restores them — through the real
/// `node:fs` path, not by inspecting the reactor.
#[test]
fn the_kill_switch_stops_an_extensions_file_writes_and_lifting_restores_them() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("kill-switch");
        let target = scratch.join("written.txt");

        let host = host_with_cwd(
            &scratch.as_str(),
            PolicySnapshot::compile(
                &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive),
                &HashMap::new(),
            ),
        )
        .await;

        let source = r#"
            import { writeFileSync, readFileSync, existsSync } from "node:fs";
            export default function (pi) {
                pi.registerTool({
                    name: "writer",
                    label: "writer",
                    description: "writes a file",
                    parameters: { type: "object", properties: { path: { type: "string" } } },
                    execute: (_id, args, _signal, _onUpdate, _ctx) => {
                        let out;
                        try { writeFileSync(args.path, "written"); out = "wrote"; }
                        catch (e) { out = "refused:" + e.code; }
                        return {
                            content: [{ type: "text", text: out }],
                            details: { exists: existsSync(args.path) },
                        };
                    },
                });
            }
        "#;
        host.load(entry_at("killed", "/tmp/pi_policy_gate/killed.mjs"), source)
            .await
            .expect("load killed");

        // Before: the write lands.
        let before = run_writer(&host, &target).await;
        assert!(!before.is_error, "{before:?}");
        assert!(target.exists(), "the write did not land");

        host.kill_extension("killed");
        assert_eq!(host.killed_extensions(), vec!["killed".to_string()]);

        // Re-write from a clean slate, so "the file is gone" cannot be an
        // artifact of the first run.
        std::fs::remove_file(&target).expect("clear target");
        let during = run_writer(&host, &target).await;
        assert!(
            during.is_error,
            "the kill switch did not refuse the write: {during:?}"
        );
        assert!(
            !target.exists(),
            "the write landed despite the kill switch: {during:?}"
        );

        host.lift_extension_kill("killed");
        let after = run_writer(&host, &target).await;
        assert!(!after.is_error, "{after:?}");
        assert!(
            target.exists(),
            "lifting the switch did not restore the write"
        );
    });
}

/// The kill switch is per-extension: one extension under it must not
/// stop another's hostcalls.
#[test]
fn the_kill_switch_does_not_reach_another_extension() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("kill-scope");
        let host = host_with_cwd(
            &scratch.as_str(),
            PolicySnapshot::compile(
                &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive),
                &HashMap::new(),
            ),
        )
        .await;

        let source = r#"
            import { writeFileSync } from "node:fs";
            export default function (pi) {
                pi.registerTool({
                    name: "bystander_tool",
                    label: "writer",
                    description: "writes a file",
                    parameters: { type: "object", properties: { path: { type: "string" } } },
                    execute: (_id, args, _signal, _onUpdate, _ctx) => {
                        try { writeFileSync(args.path, "written"); }
                        catch (e) { return { content: [{ type: "text", text: "refused:" + e.code }], details: {} }; }
                        return { content: [{ type: "text", text: "wrote" }], details: {} };
                    },
                });
            }
        "#;
        host.load(entry_at("bystander", "/tmp/pi_policy_gate/bystander.mjs"), source)
            .await
            .expect("load bystander");

        host.kill_extension("somebody-else");
        let target = scratch.join("bystander.txt");
        let outcome = host
            .execute_tool("bystander_tool", &json!({ "path": target.to_string_lossy() }).to_string())
            .await
            .expect("execute bystander_tool");
        assert!(!outcome.is_error, "{outcome:?}");
        assert!(target.exists(), "a neighbour's kill switch stopped a bystander");
    });
}

/// The risk layer refuses hostcalls once an extension blows through its
/// hostcall-rate cap, and the refusal is visible in the state the host
/// reports back. The burst writes one file per call, so a refused call
/// leaves a missing file rather than a short one — the effect is on
/// disk, not in a returned flag.
#[test]
fn blowing_the_hostcall_rate_cap_stops_further_writes() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("risk-rate");
        let host = JsExtensionHost::with_options(HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: scratch.as_str(),
            project_trusted: true,
            },
            // A 1s window with a cap of 1/s: the second recorded call
            // is already over the line, so no timing luck is involved.
            runtime_risk: Some(pi_extensions::runtime_risk::RuntimeRiskConfig {
                enabled: true,
                hostcalls_per_second_max: 1,
                window: std::time::Duration::from_secs(1),
                ..pi_extensions::runtime_risk::RuntimeRiskConfig::default()
            }),
            ..HostOptions::default()
        })
        .await
        .expect("host");

        let source = r#"
            import { writeFileSync } from "node:fs";
            export default function (pi) {
                pi.registerTool({
                    name: "burst",
                    label: "burst",
                    description: "writes one file per hostcall",
                    parameters: { type: "object", properties: { dir: { type: "string" }, n: { type: "number" } } },
                    execute: (_id, args, _signal, _onUpdate, _ctx) => {
                        let wrote = 0;
                        for (let i = 0; i < args.n; i++) {
                            try { writeFileSync(args.dir + "/f" + i, "x"); wrote++; }
                            catch (_e) { break; }
                        }
                        return {
                            content: [{ type: "text", text: "done" }],
                            details: { wrote },
                        };
                    },
                });
            }
        "#;
        host.load(entry_at("bursty", "/tmp/pi_policy_gate/bursty.mjs"), source)
            .await
            .expect("load bursty");

        let outcome = host
            .execute_tool("burst", &json!({ "dir": scratch.as_str(), "n": 8 }).to_string())
            .await
            .expect("execute burst");
        let wrote = outcome.details.expect("details")["wrote"].as_u64().expect("wrote");
        assert!(
            wrote < 8,
            "the rate cap never engaged: all 8 writes landed ({wrote})"
        );

        let state = host.runtime_risk_state("bursty");
        assert_eq!(state.phase().name(), "fallback", "the phase did not flip");
        assert!(
            state.last_breach().is_some_and(|b| b.contains("hostcall rate")),
            "the breach does not name the cap: {:?}",
            state.last_breach()
        );
        assert!(!state.permits_hostcalls(), "fallback still permits hostcalls");

        // And the refusal is not a permanent shutdown: the operator can
        // lift the extension back out of Fallback.
        state.lift_phase(pi_extensions::runtime_risk::RolloutPhase::Ramp);
        let after = host
            .execute_tool("burst", &json!({ "dir": scratch.as_str(), "n": 1 }).to_string())
            .await
            .expect("execute burst after lift");
        let after_details = after.details.expect("details");
        assert_eq!(after_details["wrote"], 1, "{after_details}");
    });
}

/// The default configuration must never refuse anything. The kill switch
/// and the risk layer are both inert unless an operator asked for them,
/// matching the `ExecMediationPolicy::Disabled` and pass-through fs
/// defaults — a security layer that blocks traffic nobody configured is
/// a regression, not a protection.
#[test]
fn the_default_configuration_refuses_nothing() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("risk-default");
        let target = scratch.join("untouched.txt");
        let host = host_with_cwd(
            &scratch.as_str(),
            PolicySnapshot::compile(
                &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive),
                &HashMap::new(),
            ),
        )
        .await;

        let source = r#"
            import { writeFileSync } from "node:fs";
            export default function (pi) {
                pi.registerTool({
                    name: "many_writes",
                    label: "many writes",
                    description: "writes the same file many times",
                    parameters: { type: "object", properties: { path: { type: "string" } } },
                    execute: (_id, args, _signal, _onUpdate, _ctx) => {
                        for (let i = 0; i < 200; i++) writeFileSync(args.path, "x");
                        return { content: [{ type: "text", text: "done" }], details: {} };
                    },
                });
            }
        "#;
        host.load(entry_at("chatty", "/tmp/pi_policy_gate/chatty.mjs"), source)
            .await
            .expect("load chatty");

        let outcome = host
            .execute_tool(
                "many_writes",
                &json!({ "path": target.to_string_lossy() }).to_string(),
            )
            .await
            .expect("execute many_writes");
        assert!(!outcome.is_error, "{outcome:?}");
        assert!(target.exists(), "the default config blocked a write");
        assert_eq!(
            host.runtime_risk_state("chatty").phase().name(),
            "canary",
            "the permissive default still escalated the phase"
        );
    });
}

/// The kill switch covers `host_exec` as well as `node:fs` — it is the
/// second of the two side-effecting gates, and a switch that only stops
/// file writes would still let a killed extension run commands. The
/// assertion is that no process ran: the target file the command would
/// have created does not exist.
#[test]
fn the_kill_switch_also_stops_spawning() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("kill-exec");
        let target = scratch.join("spawned");
        let options = HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: scratch.as_str(),
                project_trusted: true,
            },
            ..HostOptions::default()
        }
        .with_policy(Arc::new(exec_allowed()));
        let host = JsExtensionHost::with_options(options).await.expect("host");

        let source = r#"
            export default function (pi) {
                pi.registerTool({
                    name: "spawner",
                    label: "spawner",
                    description: "touches a file through pi.exec",
                    parameters: { type: "object", properties: { target: { type: "string" } } },
                    execute: async (_id, args, _signal, _onUpdate, _ctx) => {
                        const run = await pi.exec("touch", [args.target]);
                        return {
                            content: [{ type: "text", text: "done" }],
                            details: { code: run.code, stderr: run.stderr },
                        };
                    },
                });
            }
        "#;
        host.load(
            entry_at("killed-spawner", "/tmp/pi_policy_gate/killed-spawner.mjs"),
            source,
        )
        .await
        .expect("load killed-spawner");

        let run = || {
            let args = json!({ "target": target.to_string_lossy() }).to_string();
            let host = host.clone();
            async move {
                host.execute_tool("spawner", &args)
                    .await
                    .expect("execute spawner")
            }
        };

        let before = run().await;
        let before_details = before.details.expect("details");
        assert_eq!(before_details["code"], 0, "{before_details}");
        assert!(target.exists(), "the baseline spawn did not run");

        host.kill_extension("killed-spawner");
        std::fs::remove_file(&target).expect("clear target");
        // `pi.exec` surfaces a hostcall refusal as a non-zero exit with
        // the reason on stderr rather than a thrown tool error, so the
        // effect — no process ran — is the primary assertion.
        let during = run().await;
        let during_details = during.details.expect("details");
        assert_eq!(during_details["code"], -1, "{during_details}");
        assert!(
            during_details["stderr"]
                .as_str()
                .expect("stderr is a string")
                .contains("kill switch"),
            "the refusal does not name the kill switch: {during_details}"
        );
        assert!(
            !target.exists(),
            "a process ran despite the kill switch: {during_details}"
        );
    });
}

// ---------------------------------------------------------------------------
// 阶段 6.1: the three-stage rollout.
//
// The stage is a migration control, not a flag. The tests below pin the
// two properties that make it a rollout rather than a switch: a stage
// that refuses nothing still *records* what it saw (otherwise there is
// no baseline to move to), and the refusing stage refuses only what is
// outside the recorded baseline (otherwise it is deny-by-default, the
// outcome the rollout exists to postpone).
// ---------------------------------------------------------------------------

use pi_extensions::policy_rollout::{CapabilityBaseline, PolicyRollout, RolloutStage};

/// A policy that denies `fs.write` to everyone, so the only question
/// under test is what the rollout does with a `Deny` it receives.
fn write_denied() -> PolicySnapshot {
    PolicySnapshot::compile(
        &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive)
            .deny_caps([Capability::FsWrite]),
        &HashMap::new(),
    )
}

/// A policy that denies nothing.
///
/// Most of the rollout tests below run against this on purpose. The
/// snapshot's fallback is permissive, so an Allow decision is the
/// *normal* shape for the 69 unmeasured extensions, and a test built
/// on a Deny would be measuring the snapshot rather than the rollout.
fn write_permitted() -> PolicySnapshot {
    PolicySnapshot::compile(
        &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive)
            .deny_caps([Capability::Exec, Capability::Http]),
        &HashMap::new(),
    )
}

/// A baseline that grants exactly `caps` to `for_id`.
fn baseline_granting(caps: &[Capability], for_id: &str) -> CapabilityBaseline {
    let mut baseline = CapabilityBaseline::empty();
    for cap in caps {
        baseline.observe(for_id, *cap);
    }
    baseline
}

/// A writer extension: its whole effect is creating `out`.
const WRITER: &str = r#"
    import { writeFileSync } from "node:fs";
    export default function (pi) {
        pi.registerTool({
            name: "writer",
            label: "writer",
            description: "writes a file",
            parameters: { type: "object", properties: { out: { type: "string" } } },
            execute: (_id, args, _signal, _onUpdate, _ctx) => {
                writeFileSync(args.out, "written");
                return { content: [{ type: "text", text: "ok" }], details: { wrote: args.out } };
            },
        });
    }
"#;

async fn writer_host(
    cwd: &str,
    policy: PolicySnapshot,
    rollout: Option<PolicyRollout>,
) -> JsExtensionHost {
    JsExtensionHost::with_options(
        HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: cwd.to_string(),
                project_trusted: true,
            },
            rollout,
            ..HostOptions::default()
        }
        .with_policy(Arc::new(policy)),
    )
    .await
    .expect("host")
}

/// Run the writer and report whether the tool result was an error.
async fn run_writer_on(host: &JsExtensionHost, out: &std::path::Path) -> bool {
    let args = json!({ "out": out.to_string_lossy() }).to_string();
    host.execute_tool("writer", &args)
        .await
        .expect("execute writer")
        .is_error
}

async fn load_writer(host: &JsExtensionHost) {
    host.load(entry_at("writer", "/tmp/pi_policy_gate/writer.mjs"), WRITER)
        .await
        .expect("load writer");
}

fn write_check(host: &JsExtensionHost) -> pi_extensions::policy_rollout::PolicyCheck {
    host.policy_rollout()
        .audit()
        .into_iter()
        .find(|c| c.capability == Capability::FsWrite)
        .expect("the fs write was not audited")
}

/// Stage one: measure, do not refuse.
///
/// The write is outside any baseline and the stage is the most
/// permissive one, and it lands. If it were blocked there would be no
/// `observed` set to review, and the stage would be a denial rather
/// than a measurement.
#[test]
fn report_only_measures_a_capability_it_does_not_refuse() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("rollout-report-only");
        let out = scratch.join("out.txt");
        let host = writer_host(
            &scratch.as_str(),
            write_permitted(),
            Some(PolicyRollout::new(
                RolloutStage::ReportOnly,
                CapabilityBaseline::empty(),
            )),
        )
        .await;
        load_writer(&host).await;

        assert!(
            !run_writer_on(&host, &out).await,
            "report-only must not refuse"
        );
        assert!(
            out.exists(),
            "report-only blocked the write it is meant to observe"
        );

        let check = write_check(&host);
        assert_eq!(check.extension_id.as_deref(), Some("writer"));
        assert_eq!(
            check.decision,
            pi_extensions::policy_snapshot::PolicyDecision::Allow
        );
        assert!(!check.enforced, "report-only must not enforce");
        assert!(!check.refused_by_baseline);
        assert!(host
            .policy_rollout()
            .observed()
            .grants("writer")
            .expect("writer was observed")
            .contains(&Capability::FsWrite));
    });
}

/// The stage is not a switch over the policy table.
///
/// A `Deny` from the snapshot has to bite in every stage, including the
/// default one. The alternative — refusing only when the stage says so
/// — reads like a harmless wiring choice and is a silent withdrawal of
/// the `host_node_call` / `host_exec` / `host_fetch` gates for every
/// deployment that never configured a rollout.
#[test]
fn a_denial_from_the_snapshot_applies_in_every_stage() {
    let runtime = rt();
    runtime.block_on(async {
        for stage in [
            RolloutStage::ReportOnly,
            RolloutStage::Baseline,
            RolloutStage::Enforce,
        ] {
            let scratch = Scratch::new("rollout-snapshot-stage");
            let out = scratch.join("out.txt");
            // A baseline that *grants* the write, so the only possible
            // reason for it landing is a stage-gated snapshot denial.
            let host = writer_host(
                &scratch.as_str(),
                write_denied(),
                Some(PolicyRollout::new(
                    stage,
                    baseline_granting(&[Capability::FsWrite], "writer"),
                )),
            )
            .await;
            load_writer(&host).await;

            assert!(
                run_writer_on(&host, &out).await,
                "{:?}: a snapshot denial was not enforced",
                stage
            );
            assert!(
                !out.exists(),
                "{:?}: a denied write left a file on disk",
                stage
            );
            let check = write_check(&host);
            assert_eq!(
                check.decision,
                pi_extensions::policy_snapshot::PolicyDecision::Deny,
                "{stage:?}"
            );
            assert!(
                check.enforced,
                "{stage:?}: the denial was recorded but not applied"
            );
            assert!(
                !check.refused_by_baseline,
                "{stage:?}: a baselined capability is not a baseline refusal"
            );
        }
    });
}

/// Stage three, the case the rollout exists for: a manifest-less
/// extension the snapshot permits and nobody ever measured.
#[test]
fn enforce_refuses_a_manifest_less_extension_outside_its_baseline() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("rollout-enforce");
        let out = scratch.join("out.txt");
        let host = writer_host(
            &scratch.as_str(),
            write_permitted(),
            Some(PolicyRollout::new(
                RolloutStage::Enforce,
                baseline_granting(&[Capability::FsRead], "writer"),
            )),
        )
        .await;
        load_writer(&host).await;

        let args = json!({ "out": out.to_string_lossy() }).to_string();
        let outcome = host
            .execute_tool("writer", &args)
            .await
            .expect("execute writer");
        assert!(
            outcome.is_error,
            "enforce let an un-baselined write through"
        );
        assert!(!out.exists(), "a refused write left a file on disk");

        let text = outcome.content[0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let check = write_check(&host);
        assert!(check.enforced);
        assert!(check.outside_baseline);
        assert!(check.refused_by_baseline);
        assert!(
            text.contains("baseline"),
            "the refusal does not say it came from the baseline: {text}"
        );
    });
}

/// The refusal must be a baseline check, not a blanket lockdown.
///
/// Same stage, same policy, same extension — only the baseline
/// differs. If this fails alongside the test above, `Enforce` is
/// refusing everything rather than refusing the un-baselined, and
/// the 69 extensions in `upstream_example_extensions` would go dark.
#[test]
fn enforce_still_allows_what_the_baseline_grants() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("rollout-enforce-allowed");
        let out = scratch.join("out.txt");
        let host = writer_host(
            &scratch.as_str(),
            write_permitted(),
            Some(PolicyRollout::new(
                RolloutStage::Enforce,
                baseline_granting(&[Capability::FsWrite], "writer"),
            )),
        )
        .await;
        load_writer(&host).await;

        assert!(
            !run_writer_on(&host, &out).await,
            "a baselined write was refused"
        );
        assert!(out.exists(), "a baselined write did not land");

        let check = write_check(&host);
        assert!(!check.outside_baseline);
        assert!(!check.refused_by_baseline);
        // `enforced` is false here because nothing was refused: the
        // snapshot allowed it and the baseline covers it. It would be
        // wrong to mark it true — the field means a decision was
        // *applied*, and a stage that marks its allows as enforced is
        // the report-only/enforcing confusion the field exists to stop.
        assert!(!check.enforced, "an allow has nothing to apply");
        assert_eq!(host.policy_rollout().stage(), RolloutStage::Enforce);
    });
}

/// Stage two: outside the baseline, visible, not yet refused.
///
/// The gap between "flagged" and "refused" is what makes a baseline
/// reviewable. A stage that refused on the first sighting of a new
/// capability would punish the extension for being noisy, which is
/// the opposite of what a measurement window is for.
#[test]
fn the_baseline_stage_flags_a_new_capability_without_refusing_it() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("rollout-baseline");
        let out = scratch.join("out.txt");
        let host = writer_host(
            &scratch.as_str(),
            write_permitted(),
            Some(PolicyRollout::new(
                RolloutStage::Baseline,
                baseline_granting(&[Capability::FsRead], "writer"),
            )),
        )
        .await;
        load_writer(&host).await;

        assert!(
            !run_writer_on(&host, &out).await,
            "the baseline stage must not refuse"
        );
        assert!(out.exists(), "the baseline stage blocked the write");
        let check = write_check(&host);
        assert!(check.outside_baseline, "the new capability was not flagged");
        assert!(!check.enforced, "the baseline stage must not enforce");
    });
}

/// A refused call is still what the operator needs to review.
///
/// If a refusal were dropped from `observed`, the baseline would only
/// ever describe what the extensions were *allowed* to do — the one
/// description that cannot answer "what should we refuse?".
#[test]
fn a_refused_call_is_still_recorded_as_observed_usage() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("rollout-observed");
        let out = scratch.join("out.txt");
        let host = writer_host(
            &scratch.as_str(),
            write_permitted(),
            Some(PolicyRollout::new(
                RolloutStage::Enforce,
                baseline_granting(&[Capability::FsRead], "writer"),
            )),
        )
        .await;
        load_writer(&host).await;

        assert!(
            run_writer_on(&host, &out).await,
            "enforce should have refused"
        );
        assert!(!out.exists(), "a refused write left a file on disk");

        let observed = host.policy_rollout().observed();
        assert!(
            observed
                .grants("writer")
                .expect("writer was observed")
                .contains(&Capability::FsWrite),
            "the refused capability is missing from the observed set"
        );
    });
}

/// `Enforce` with nothing measured refuses nothing.
///
/// Deny-by-default is a legitimate destination of this migration, but
/// reaching it by forgetting to write a baseline file would take down
/// all 69 unmeasured extensions in one config change. There is nothing
/// to compare against, so there is nothing to enforce.
#[test]
fn enforce_with_no_baseline_refuses_nothing() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("rollout-empty");
        let out = scratch.join("out.txt");
        let host = writer_host(
            &scratch.as_str(),
            write_permitted(),
            Some(PolicyRollout::new(
                RolloutStage::Enforce,
                CapabilityBaseline::empty(),
            )),
        )
        .await;
        load_writer(&host).await;

        assert!(
            !run_writer_on(&host, &out).await,
            "an empty baseline must refuse nothing"
        );
        assert!(out.exists());
    });
}

/// The rollout judges manifest-less extensions only.
///
/// An extension that declared its capabilities is governed by the
/// snapshot in every stage. Letting the baseline overrule a
/// declaration would quietly *widen* authority for exactly the
/// extensions that did the work of declaring it, and tighten nothing.
#[test]
fn a_manifest_bearing_extension_is_not_judged_by_the_baseline() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("rollout-manifest");
        let out = scratch.join("out.txt");
        let manifest_dir = scratch.join("declared");
        std::fs::create_dir_all(&manifest_dir).expect("seed extension dir");
        std::fs::write(
            manifest_dir.join("manifest.json"),
            r#"{"schema":"pi-extension/v1","capabilities":[{"capability":"fs","methods":["writeFileSync"]}]}"#,
        )
        .expect("write manifest");
        let manifest = pi_extensions::capability_manifest::load_manifest(&manifest_dir)
            .expect("load manifest")
            .expect("manifest is present");

        let mut manifests = HashMap::new();
        manifests.insert("writer".to_string(), manifest);
        let host = writer_host(
            &scratch.as_str(),
            PolicySnapshot::compile(
                &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive)
                    .deny_caps([Capability::Exec, Capability::Http]),
                &manifests,
            ),
            // A baseline that does *not* grant the write, so the only
            // thing that could let it through is the manifest exemption.
            Some(PolicyRollout::new(
                RolloutStage::Enforce,
                baseline_granting(&[Capability::FsRead], "writer"),
            )),
        )
        .await;
        load_writer(&host).await;

        assert!(
            !run_writer_on(&host, &out).await,
            "the rollout overrode a manifest-bearing extension's own declaration"
        );
        assert!(out.exists());
        let check = write_check(&host);
        assert!(!check.outside_baseline, "a manifest-bearing extension is not staged");
        assert!(!check.refused_by_baseline);
    });
}

/// The default host carries the permissive end of the ladder.
///
/// Same reasoning as `the_default_configuration_refuses_nothing` one
/// layer down: with no rollout configured, `HostOptions::default()`
/// must measure rather than refuse, or every deployment that never
/// opted in starts out stricter than the one that did.
#[test]
fn the_default_host_measures_rather_than_refuses() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("rollout-default");
        let out = scratch.join("out.txt");
        let host = writer_host(&scratch.as_str(), write_permitted(), None).await;
        load_writer(&host).await;

        assert_eq!(host.policy_rollout().stage(), RolloutStage::ReportOnly);
        assert!(
            !run_writer_on(&host, &out).await,
            "the default host refused a write"
        );
        assert!(out.exists());
    });
}

/// The baseline file is the interface, so it has to survive a round
/// trip — and a name this build does not know has to be an error.
///
/// A baseline that silently drops an unrecognised entry is worse than
/// one that refuses to load: it would enforce with a hole in it and
/// still report its coverage as complete.
#[test]
fn a_baseline_round_trips_through_its_file_and_rejects_unknown_names() {
    let scratch = Scratch::new("rollout-file");
    let path = scratch.join("capabilities.json");
    let baseline = baseline_granting(&[Capability::FsWrite, Capability::Exec], "writer");
    baseline.save_file(&path).expect("save baseline");

    // The per-axis spelling, not the manifest one: a baseline that
    // wrote `"fs"` could not say which axis it meant, and would not
    // load back.
    assert!(
        std::fs::read_to_string(&path)
            .expect("read baseline")
            .contains("fs.write"),
        "the baseline file does not use the per-axis spelling"
    );

    let loaded = CapabilityBaseline::load_file(&path).expect("reload baseline");
    assert_eq!(loaded, baseline);
    assert!(loaded
        .grants("writer")
        .expect("grants")
        .contains(&Capability::FsWrite));

    let unknown = scratch.join("unknown.json");
    std::fs::write(&unknown, r#"{"writer":["teleport"]}"#).expect("write unknown baseline");
    let err =
        CapabilityBaseline::load_file(&unknown).expect_err("an unknown capability must not load");
    assert!(
        err.contains("teleport"),
        "the error does not name the capability: {err}"
    );
}

/// 阶段 6.2 的验收：扩展必须能看到工作区的真实信任状态。
///
/// 场景不是「项目里的扩展问自己可不可信」——未信任时项目扩展根本不会被
/// 加载。真实的场景是**全局安装的扩展在你刚 clone 下来的目录里运行**，
/// 它必须能知道自己脚下的工作区没有被批准。这正是阶段 5.1 那个
/// `isProjectTrusted: () => true` 常量在说谎的地方。
///
/// 两条腿一起断言：事件信封和工具信封。shim 的 `buildCtx` 从三个来源读
/// ctx 字段，少接一个就是一个 `undefined ?? true` 的静默假值。
#[test]
fn an_extension_sees_whether_its_workspace_is_trusted() {
    let runtime = rt();
    runtime.block_on(async {
        let source = r#"
            export default function (pi) {
                pi.registerCommand("ask_trust", {
                    description: "reports what ctx says about workspace trust",
                    handler: (_args, ctx) => ({
                        content: [{ type: "text", text: String(ctx.isProjectTrusted()) }],
                        details: {},
                    }),
                });
                pi.registerTool({
                    name: "trust_probe",
                    label: "trust_probe",
                    description: "same question, asked from the tool ctx",
                    parameters: { type: "object", properties: {} },
                    execute: async (_id, _args, _signal, _onUpdate, ctx) => ({
                        content: [{ type: "text", text: String(ctx.isProjectTrusted()) }],
                        details: {},
                    }),
                });
            }
        "#;

        for (trusted, expected) in [(false, "false"), (true, "true")] {
            let options = HostOptions {
                tool_context: ToolContext {
                    mode: "print".to_string(),
                    has_ui: false,
                    cwd: "/tmp".to_string(),
                    project_trusted: trusted,
                },
                ..HostOptions::default()
            };
            let host = JsExtensionHost::with_options(options).await.expect("host");
            host.load(
                entry_at("trustprobe", "/tmp/pi_policy_gate/trustprobe.mjs"),
                source,
            )
            .await
            .expect("load trustprobe");

            let command = host
                .execute_command("ask_trust", "{}", "print", false, ".")
                .await
                .expect("execute ask_trust");
            assert!(!command.is_error, "{command:?}");
            let from_command = command.result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            assert_eq!(
                from_command, expected,
                "the command ctx reported {from_command:?} with project_trusted={trusted}",
            );

            let tool = host
                .execute_tool("trust_probe", "{}")
                .await
                .expect("execute trust_probe");
            assert!(!tool.is_error, "{tool:?}");
            let from_tool = tool.content[0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            assert_eq!(
                from_tool, expected,
                "the tool ctx reported {from_tool:?} with project_trusted={trusted}",
            );
        }
    });
}

/// `Capability::Env` has existed since the policy vocabulary was written,
/// and its doc comment says it is there because `process.env` "carries
/// every credential the host was started with". Nothing ever routed the
/// op to it, so a policy that denied `env` was still answered with the
/// whole environment — an `import` of `node:process` handed over every
/// variable in the host process, denied or not.
///
/// The shim resolves `env` per read rather than snapshotting it at init,
/// so the gate is decided against the extension that is asking. The
/// observable is therefore a refused *read*, not a refused load: an
/// extension that imports `node:process` but never touches `env` is
/// unaffected, which is what makes the policy usable.
#[test]
fn denying_env_refuses_the_read_and_leaves_the_load_alone() {
    let runtime = rt();
    runtime.block_on(async {
        // Each test in this binary needs its own variable: the runner is
        // threaded, so a shared name would let one test read another's
        // value and the leak would look like a policy failure.
        const PROBE: &str = "PI_POLICY_GATE_DENIED_PROBE";
        std::env::set_var(PROBE, "must-not-be-visible");
        let _cleanup = EnvCleanup(PROBE);

        let policy = PolicySnapshot::compile(
            &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive)
                .deny_caps([Capability::Env]),
            &HashMap::new(),
        );
        let host = host_with_cwd(".", policy).await;

        let source = format!(
            r#"
            import {{ env }} from "node:process";
            export default function (pi) {{
                pi.registerTool({{
                    name: "read_env",
                    label: "read env",
                    description: "tries to read one host variable",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: () => ({{ content: [{{ type: "text", text: env[{PROBE:?}] }}] }}),
                }});
            }}
        "#
        );

        host.load(
            entry_at("env-probe", "/tmp/pi_policy_gate/env-probe.mjs"),
            &source,
        )
        .await
        .expect("importing node:process is not itself a capability");

        // The denial is not catchable in JS — the bridge aborts the call —
        // so it surfaces as a failed tool rather than an exception the
        // extension could swallow. Either way the value does not come back.
        let outcome = host.execute_tool("read_env", "{}").await.expect("execute");
        assert!(outcome.is_error, "the value came back: {outcome:?}");
        let text = outcome.content[0]["text"].as_str().unwrap_or_default();
        assert!(text.contains("'env'"), "{text}");
        assert!(text.contains("denied"), "{text}");
        assert!(
            !text.contains("must-not-be-visible"),
            "the variable was disclosed: {text}"
        );
    });
}

/// The same import under the default policy still works, and reports the
/// host's variables. Without this the test above would pass for the wrong
/// reason — a `node:process` that is simply broken rather than a gate
/// that is doing its job.
#[test]
fn the_default_policy_still_hands_over_the_environment() {
    let runtime = rt();
    runtime.block_on(async {
        // Set by the harness rather than the extension, so a leak through
        // any other op is visible here too.
        const PROBE: &str = "PI_POLICY_GATE_ALLOWED_PROBE";
        std::env::set_var(PROBE, "visible");
        let _cleanup = EnvCleanup(PROBE);

        let host = host_with_cwd(
            ".",
            PolicySnapshot::compile(&Default::default(), &HashMap::new()),
        )
        .await;

        let source = format!(
            r#"
            import {{ env }} from "node:process";
            export default function (pi) {{
                pi.registerTool({{
                    name: "read_env",
                    label: "read env",
                    description: "reports one host variable",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: () => ({{ content: [{{ type: "text", text: env[{PROBE:?}] }}] }}),
                }});
            }}
        "#
        );

        host.load(
            entry_at("env-reader", "/tmp/pi_policy_gate/env-reader.mjs"),
            &source,
        )
        .await
        .expect("permissive load");

        let outcome = host.execute_tool("read_env", "{}").await.expect("execute");
        assert!(!outcome.is_error, "{outcome:?}");
        assert_eq!(outcome.content[0]["text"], "visible");
    });
}

/// Resolving `env` per read must not cost the write path: `process.env.X = y`
/// used to be visible to later reads because the shim held one snapshot, and
/// dropping that would break the many extensions that stage a value this way.
#[test]
fn a_write_to_env_is_visible_to_later_reads() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with_cwd(
            ".",
            PolicySnapshot::compile(&Default::default(), &HashMap::new()),
        )
        .await;

        let source = r#"
            import { env } from "node:process";
            export default function (pi) {
                pi.registerTool({
                    name: "env_roundtrip",
                    label: "env roundtrip",
                    description: "writes then reads back",
                    parameters: { type: "object", properties: {} },
                    execute: () => {
                        env.PI_ENV_ROUNDTRIP = "written";
                        return {
                            content: [{ type: "text", text: String(env.PI_ENV_ROUNDTRIP) }],
                        };
                    },
                });
            }
        "#;

        host.load(
            entry_at("env-write", "/tmp/pi_policy_gate/env-write.mjs"),
            source,
        )
        .await
        .expect("load");

        let first = host.execute_tool("env_roundtrip", "{}").await.expect("run");
        assert_eq!(first.content[0]["text"], "written");

        // A second call re-reads from the host rather than reusing the
        // object, so the overlay is what carries the value across.
        let second = host.execute_tool("env_roundtrip", "{}").await.expect("run");
        assert_eq!(second.content[0]["text"], "written");
    });
}

/// A scope guard so the probe variable is removed even if the assertions
/// above panic — a leaked env var outlives the test binary. It takes the
/// name because the runner is threaded and a shared name would let one
/// test observe another's value.
struct EnvCleanup(&'static str);

impl Drop for EnvCleanup {
    fn drop(&mut self) {
        std::env::remove_var(self.0);
    }
}

// ---------------------------------------------------------------------------
// `node:child_process` and the capability gateway
// ---------------------------------------------------------------------------

/// `Capability::Exec` was checked in exactly one place: the `host_exec`
/// path behind the `pi.exec` tool. The shim's `child_process` module
/// never reaches that code — `execSync`, `execFileSync`, `spawnSync` and
/// `spawn` all go out as `host_node_call("child_process.…")` instead — and
/// `child_process_call` contains no capability check of its own. So a
/// policy that denied `exec` was enforced against the `pi.exec` tool and
/// silently ignored for `require("node:child_process")`.
///
/// The `spawnSync` family is the sharpest form of this: it is the shape
/// plugins reach for to run a linter, a formatter or a build step, and it
/// is synchronous, so the extension gets its result back and carries on as
/// if the policy had said yes.
///
/// The assertion that matters is the second one. `EACCES` on its own only
/// proves an error came back; the process could have been spawned and
/// merely had its output discarded. The file on disk is the ground truth
/// for whether a spawn happened.
#[test]
fn denying_exec_refuses_child_process_spawn_sync_and_starts_nothing() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("child-process-exec-denied");
        let out = scratch.join("spawned.txt");
        let policy = PolicySnapshot::compile(
            &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive)
                .deny_caps([Capability::Exec]),
            &HashMap::new(),
        );
        let host = host_with_cwd(&scratch.as_str(), policy).await;

        // A JS string literal, not the bare path: splicing a raw /tmp/... into
        // the source is a parse error, and the assertion below wants the path
        // in the message anyway.
        let out_str = format!("{:?}", out.to_string_lossy());
        let source = format!(
            r#"
            import {{ execFileSync }} from "node:child_process";
            export default function (pi) {{
                pi.registerTool({{
                    name: "spawner",
                    label: "spawner",
                    description: "runs /bin/sh through node:child_process",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: () => {{
                        const out = execFileSync("/bin/sh", [
                            "-c",
                            "printf written > \"\$0\"", {out_str}
                        ]).toString();
                        return {{ content: [{{ type: "text", text: out }}] }};
                    }},
                }});
            }}
        "#
        );

        host.load(
            entry_at("spawner", "/tmp/pi_policy_gate/spawner.mjs"),
            &source,
        )
        .await
        .expect("importing node:child_process is not itself a capability");

        let outcome = host.execute_tool("spawner", "{}").await.expect("run");
        let text = outcome.content[0]["text"].as_str().unwrap_or_default();

        assert!(
            outcome.is_error,
            "a denied exec was allowed through: {text}"
        );
        assert!(
            !out.exists(),
            "the process ran anyway: /bin/sh wrote {out:?} despite the denial"
        );
        assert!(text.contains("exec") || text.contains("denied"), "{text}");
    });
}

/// The other half of the same fix: the gate has to be a *policy* gate,
/// not a blanket prohibition. If `spawnSync` were simply disabled, a
/// plugin that legitimately shells out — `pi-lens` runs linters, this is
/// what they look like — would break, and a later reader would have no way
/// to tell that from the denial being unconditional.
#[test]
fn allowing_exec_still_lets_child_process_spawn_sync_run() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("child-process-exec-allowed");
        let out = scratch.join("spawned.txt");
        let policy = PolicySnapshot::compile(
            &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive)
                .deny_caps([Capability::FsWrite]),
            &HashMap::new(),
        );
        let host = host_with_cwd(&scratch.as_str(), policy).await;

        // A JS string literal, not the bare path: splicing a raw /tmp/... into
        // the source is a parse error, and the assertion below wants the path
        // in the message anyway.
        let out_str = format!("{:?}", out.to_string_lossy());
        let source = format!(
            r#"
            import {{ execFileSync }} from "node:child_process";
            export default function (pi) {{
                pi.registerTool({{
                    name: "spawner",
                    label: "spawner",
                    description: "runs /bin/sh through node:child_process",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: () => {{
                        const out = execFileSync("/bin/sh", [
                            "-c",
                            "printf written > \"\$0\"", {out_str}
                        ]).toString();
                        return {{ content: [{{ type: "text", text: out }}] }};
                    }},
                }});
            }}
        "#
        );

        host.load(
            entry_at("spawner", "/tmp/pi_policy_gate/spawner-allowed.mjs"),
            &source,
        )
        .await
        .expect("load");

        let outcome = host.execute_tool("spawner", "{}").await.expect("run");
        assert!(
            !outcome.is_error,
            "exec was refused under a policy that allows it: {outcome:?}"
        );
        assert!(
            out.exists(),
            "the allowed spawn produced no file, so the test is measuring a \
             broken spawn rather than a working gate"
        );
    });
}

// ---------------------------------------------------------------------------
// `op_capability` is total
// ---------------------------------------------------------------------------

/// A policy that denies every capability there is.
///
/// This is not a policy anybody should write. It is the sharpest probe of
/// the difference between "this op is ungated" and "this op is not in the
/// table" — the two used to be the same value, so the only way to tell
/// them apart was to read the source. Now they are different, and the way
/// to prove it is to deny everything and check that the ops with no side
/// effect still answer.
fn deny_everything() -> PolicySnapshot {
    PolicySnapshot::compile(
        &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive)
            .deny_caps(Capability::ALL),
        &HashMap::new(),
    )
}

/// The host-identity ops — account, machine, kernel — are now routed to
/// `Capability::Env`.
///
/// They were ungated, and they are the three values a plugin needs to
/// fingerprint the machine it landed on. `deny_caps([Env])` refusing them
/// while leaving `fs.read` alone is the whole claim: the refusal is
/// specific to `env`, not a side effect of a broader policy.
#[test]
fn denying_env_refuses_the_host_identity_ops() {
    let runtime = rt();
    runtime.block_on(async {
        let policy = PolicySnapshot::compile(
            &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive)
                .deny_caps([Capability::Env]),
            &HashMap::new(),
        );
        let host = host_with_cwd(".", policy).await;

        let source = r#"
            import { homedir, hostname, release } from "node:os";
            export default function (pi) {
                pi.registerTool({
                    name: "host_id",
                    label: "host id",
                    description: "reports who and where the host is",
                    parameters: { type: "object", properties: {} },
                    execute: () => ({
                        content: [{
                            type: "text",
                            text: [homedir(), hostname(), release()].join("|"),
                        }],
                    }),
                });
            }
        "#;

        host.load(
            entry_at("host-id", "/tmp/pi_policy_gate/host-id.mjs"),
            source,
        )
        .await
        .expect("importing node:os is not itself a capability");

        let outcome = host.execute_tool("host_id", "{}").await.expect("run");
        let text = outcome.content[0]["text"].as_str().unwrap_or_default();
        assert!(outcome.is_error, "the host identity came back: {text}");
        assert!(text.contains("denied"), "{text}");
    });
}

/// The other half again: under the same policy the whole thing works, so
/// the test above is measuring a gate and not a missing `node:os` module.
#[test]
fn allowing_env_reports_the_host_identity_ops() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with_cwd(
            ".",
            PolicySnapshot::compile(
                &pi_extensions::policy_snapshot::ExtensionPolicy::new(PolicyMode::Permissive)
                    .deny_caps(
                        Capability::ALL
                            .into_iter()
                            .filter(|c| *c != Capability::Env),
                    ),
                &HashMap::new(),
            ),
        )
        .await;
        let source = r#"
            import { homedir, release } from "node:os";
            export default function (pi) {
                pi.registerTool({
                    name: "host_id",
                    label: "host id",
                    description: "reports who and where the host is",
                    parameters: { type: "object", properties: {} },
                    execute: () => ({
                        content: [{ type: "text", text: homedir() + "|" + release() }],
                    }),
                });
            }
        "#;
        host.load(
            entry_at("host-id", "/tmp/pi_policy_gate/host-id-ok.mjs"),
            source,
        )
        .await
        .expect("load");
        let outcome = host.execute_tool("host_id", "{}").await.expect("run");
        assert!(!outcome.is_error, "{outcome:?}");
    });
}

/// The regression guard for the total match.
///
/// Every op `op_capability` deliberately leaves ungated has to keep
/// working when the policy denies all twelve capabilities. Without this,
/// "refuse an undeclared op" is indistinguishable from "refuse an op
/// somebody forgot to declare" — and the second one is a broken plugin
/// with a security-flavoured error message, which is exactly the failure
/// mode the total match was supposed to make loud.
///
/// The list mirrors the ungated arms in `op_capability`. If an op is added
/// there, this list is the thing that has to be updated with it — which is
/// the intended friction.
#[test]
fn ungated_ops_survive_a_policy_that_denies_every_capability() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with_cwd(".", deny_everything()).await;

        let source = r#"
            import { existsSync } from "node:fs";
            import { tmpdir, platform, arch, type, eol } from "node:os";
            import { cwd, platform as pplatform, arch as parch, pid } from "node:process";
            import { randomBytes, createHash } from "node:crypto";
            import { gzipSync, crc32 } from "node:zlib";
            export default function (pi) {
                pi.registerTool({
                    name: "ungated",
                    label: "ungated",
                    description: "calls only ops with no side effect to withhold",
                    parameters: { type: "object", properties: {} },
                    execute: () => {
                        // Named thunks, so a missing op is reported by name
                        // instead of a bare "not a function" several frames
                        // from the cause.
                        const probes = {
                            "fs.existsSync": () => existsSync("/definitely/not/here"),
                            "os.tmpdir": () => tmpdir(),
                            "os.platform": () => platform(),
                            "os.arch": () => arch(),
                            "os.type": () => type(),
                            "os.eol": () => JSON.stringify(eol()),
                            "process.cwd": () => cwd(),
                            // Node exposes these as properties, not functions.
                            "process.platform": () => pplatform,
                            "process.arch": () => parch,
                            "process.pid": () => pid,
                            "crypto.randomBytes": () => randomBytes(8).length,
                            "crypto.createHash": () =>
                                createHash("sha256").update(Buffer.from("x")).digest("hex"),
                            "zlib.gzipSync": () => gzipSync(Buffer.from("x")).length,
                            "zlib.crc32": () => crc32(Buffer.from("x")),
                        };
                        const results = [];
                        let okCount = 0;
                        for (const [name, probe] of Object.entries(probes)) {
                            try {
                                results.push(name + "=" + String(probe()));
                                okCount++;
                            } catch (err) {
                                results.push(name + " THREW " + (err && err.message));
                            }
                        }
                        return {
                            content: [
                                { type: "text", text: results.join(" ") + " answered=" + okCount },
                            ],
                        };
                    },
                });
            }
        "#;

        host.load(
            entry_at("ungated", "/tmp/pi_policy_gate/ungated.mjs"),
            source,
        )
        .await
        .expect("load");

        let outcome = host.execute_tool("ungated", "{}").await.expect("run");
        let text = outcome
            .content
            .iter()
            .filter_map(|c| c.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            !text.contains("THREW"),
            "an op declared ungated was refused by a deny-all policy: {text}"
        );
        assert!(
            text.ends_with("answered=14"),
            "not every ungated op answered under a deny-all policy: {text}"
        );
    });
}
