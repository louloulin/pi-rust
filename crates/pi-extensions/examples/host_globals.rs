//! Print this host's `globalThis` inventory as JSON on stdout.
//!
//! `scripts/extension_ecosystem_coverage.py` needs to know which globals
//! the host actually publishes, and there is no way to get that from
//! outside the runtime: a name is "present" exactly when the install path
//! an extension gets ran, so reading the registry or the prelude's source
//! would answer a different question than the one being asked.
//!
//! This is the same install path `tests/host_globals.rs` uses, driven from
//! `main` so a measurement script can consume it without a test harness.
//!
//! ```text
//! cargo run -p pi-extensions --offline --example host_globals
//! ```
//!
//! Output is a single JSON array of sorted names on stdout. Diagnostics go
//! to stderr, so the output can be piped straight into `jq` or a script.

use std::path::PathBuf;

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let dir = std::env::temp_dir().join("pi_host_globals_example");
    std::fs::create_dir_all(&dir).expect("create scratch dir");

    let host = JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: dir.to_string_lossy().into_owned(),
            project_trusted: true,
        },
        ..HostOptions::default()
    })
    .await
    .expect("boot host");

    // The inventory is collected by an extension rather than by a host
    // intrinsic, so what it reports is what an extension can see — which
    // is the population the compatibility question is actually about.
    let source = r#"
export default function (pi) {
    pi.registerTool({
        name: "inventory",
        label: "Global inventory",
        description: "lists the global names an extension can see",
        parameters: { type: "object", properties: {} },
        execute: async () => ({
            content: [{ type: "text", text: "ok" }],
            details: Object.getOwnPropertyNames(globalThis).sort(),
        }),
    });
}
"#;

    host.load(
        ExtensionEntry {
            source: PathBuf::from("/tmp/pi_host_globals_example/inventory.mjs"),
            id: "inventory".to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load inventory extension");

    let outcome = host
        .execute_tool("inventory", &json!({}).to_string())
        .await
        .expect("run inventory");
    assert!(!outcome.is_error, "{outcome:?}");

    let names = outcome
        .details
        .expect("the inventory tool must return details");
    println!(
        "{}",
        serde_json::to_string(&names).expect("serialize names")
    );
}
