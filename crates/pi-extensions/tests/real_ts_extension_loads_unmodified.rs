//! End-to-end tests that load **TypeScript** extension sources verbatim,
//! without pre-transpilation in the test body. The shim pipeline is:
//!
//!   1. The test embeds the `.ts` source as a raw `&str`.
//!   2. `ts_transpiler::transpile(source, name, SourceKind::TypeScript)`
//!      runs SWC's `strip` pass to erase every TS-only construct
//!      (`import type`, type aliases, interfaces, param annotations,
//!      generics, `declare`, accessibility modifiers).
//!   3. The cleaned ESM string is forwarded to `JsExtensionHost::load`,
//!      which evaluates it through `_pi_load_extension` — proving that
//!      real `.ts` extensions drop in unmodified.
//!
//! §10.5 of `PLAN-V2-PARITY.md` lists the four fixtures this file
//! covers:
//!
//!   * `hello`            — minimal ESM default export, no type syntax.
//!   * `register_command` — typed params + a `registerCommand` call.
//!   * `register_tool`    — registers a tool with a typed parameter
//!     schema (the upstream `defineTool` shape).
//!   * `hook_observer`    — observes `session_start` and records the
//!     event type via `appendEntry`.
//!
//! The intent is parity with the upstream `examples/*.ts` files
//! (preserved verbatim in `crates/pi-extensions/examples/` for tracking);
//! these fixtures cover the small subset the shim transpiles without
//! needing the `@earendil-works/*` virtual modules.

use pi_extensions::{ts_transpiler, ExtensionEntry, JsExtensionHost, SourceKind};
use pi_protocol::ExtensionEvent;

const HELLO_TS: &str = r#"
import type { ExtensionAPI } from "node:url";

export default function (pi: ExtensionAPI): void {
    pi.appendEntry("hello_loaded", { ready: true });
}
"#;

const REGISTER_COMMAND_TS: &str = r#"
import type { ExtensionAPI } from "node:url";

interface EchoArgs {
    text: string;
}

export default function (pi: ExtensionAPI): void {
    pi.registerCommand("echo", {
        description: "Echo a string",
        handler: async (args: string, _ctx) => {
            const parsed: EchoArgs = JSON.parse(args || "{}");
            pi.appendEntry("echo_invoked", { text: parsed.text });
        },
    });
}
"#;

const REGISTER_TOOL_TS: &str = r#"
import type { ExtensionAPI } from "node:url";

interface ToolParams {
    name: string;
}

export default function (pi: ExtensionAPI): void {
    pi.registerTool({
        name: "ts_hello",
        label: "TS Hello",
        description: "Greets the named person",
        parameters: {
            type: "object",
            properties: {
                name: { type: "string", description: "Name to greet" },
            },
            required: ["name"],
        },
        execute: async (_toolCallId, args: ToolParams, _signal, _onUpdate, _ctx) => {
            return {
                content: [{ type: "text", text: `Hello, ${args.name}!` }],
                details: { greeted: args.name },
            };
        },
    });
}
"#;

const HOOK_OBSERVER_TS: &str = r#"
import type { ExtensionAPI } from "node:url";

export default function (pi: ExtensionAPI): void {
    pi.on("session_start", (event: { type: string }, _ctx) => {
        pi.appendEntry("ts_observer_saw", { type: event.type });
    });
}
"#;

fn entry(id: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: format!("/virtual/{id}.ts").into(),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

fn transpile(source: &str, name: &str) -> String {
    ts_transpiler::transpile(source, name, SourceKind::TypeScript)
        .expect("SWC transpiles the TS extension source")
}

#[tokio::test(flavor = "current_thread")]
async fn ts_hello_extension_loads_unmodified() {
    let host = JsExtensionHost::new().await.expect("host boots");
    let source = transpile(HELLO_TS, "hello.ts");
    host.load(entry("ts_hello"), &source)
        .await
        .expect("TS hello loads");

    let log = host.log();
    assert!(
        log.entries.iter().any(|e| e.custom_type == "hello_loaded"),
        "expected hello_loaded entry, got {log:?}",
    );
}

#[tokio::test(flavor = "current_thread")]
async fn ts_register_command_extension_loads_unmodified() {
    let host = JsExtensionHost::new().await.expect("host boots");
    let source = transpile(REGISTER_COMMAND_TS, "echo.ts");
    host.load(entry("ts_echo"), &source)
        .await
        .expect("TS echo command loads");

    let commands = host.registered_commands().await;
    assert!(
        commands.iter().any(|c| c.name == "echo"),
        "expected echo command, got {commands:?}",
    );

    // Drive the handler end-to-end via the host's command lane so we
    // prove the typed `handler: async (args: string, _ctx) => …`
    // signature still binds correctly after SWC strips the annotation.
    let outcome = host
        .execute_command("echo", r#"{"text":"hi"}"#, "tui", true, "/tmp")
        .await
        .expect("execute_command succeeds");
    assert!(outcome.handled, "echo handler must run: {outcome:?}");
    assert!(
        !outcome.is_error,
        "echo handler must not error: {outcome:?}"
    );

    let log = host.log();
    assert!(
        log.entries.iter().any(|e| e.custom_type == "echo_invoked"),
        "expected echo_invoked entry, got {log:?}",
    );
}

#[tokio::test(flavor = "current_thread")]
async fn ts_register_tool_extension_loads_unmodified() {
    let host = JsExtensionHost::new().await.expect("host boots");
    let source = transpile(REGISTER_TOOL_TS, "tool.ts");
    host.load(entry("ts_tool"), &source)
        .await
        .expect("TS tool loads");

    let tools = host.registered_tools();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert!(
        names.contains(&"ts_hello"),
        "expected ts_hello in {names:?}",
    );

    let outcome = host
        .execute_tool("ts_hello", r#"{"name":"World"}"#)
        .await
        .expect("execute_tool succeeds");
    assert!(!outcome.is_error, "outcome: {outcome:?}");
    let text = outcome
        .content
        .first()
        .and_then(|c| c.get("text").and_then(|t| t.as_str()))
        .expect("tool returns a text content block");
    assert_eq!(text, "Hello, World!");
}

#[tokio::test(flavor = "current_thread")]
async fn ts_hook_observer_extension_loads_unmodified() {
    let host = JsExtensionHost::new().await.expect("host boots");
    let source = transpile(HOOK_OBSERVER_TS, "observer.ts");
    host.load(entry("ts_observer"), &source)
        .await
        .expect("TS observer loads");

    let outcome = host
        .emit_event(&ExtensionEvent::session_start())
        .await
        .expect("emit_event succeeds");
    assert!(outcome.handled, "observer must subscribe: {outcome:?}");
    assert_eq!(outcome.subscribers, 1);

    let log = host.log();
    let observed = log
        .entries
        .iter()
        .find(|e| e.custom_type == "ts_observer_saw")
        .expect("observer must record");
    assert_eq!(observed.data["type"], "session_start");
}
