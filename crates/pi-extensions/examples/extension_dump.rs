//! Load one extension and dump its observable surface as JSON on stdout.
//!
//! `scripts/extension_diff.py` needs both hosts to answer the *same* question
//! about the *same* extension — "what did registering this extension actually
//! produce?" — so the two dumps can be compared item by item. This binary is
//! the pi-rust half: it runs the real install path (`ExtensionEntry` →
//! `load`), then reports what came back.
//!
//! The surface it reports is deliberately the *observable* one, not the
//! internal one: the tool names, command names, and the categories of failure
//! the loader can produce. An internal detail that happens to match between
//! two implementations proves nothing; "this extension registered these
//! thirteen tools and these nine commands, or it failed this way" is the claim
//! worth diffing.
//!
//! ```text
//! cargo run -p pi-extensions --example extension_dump -- /abs/path/to/entry.mjs
//! ```
//!
//! Output is a single JSON object on stdout. Diagnostics go to stderr, so the
//! output can be piped straight into `jq` or a script. Exit status is 0 when
//! the extension loaded and 1 when it did not, so a driver can tell "loaded,
//! surface empty" from "failed to load" without parsing.

use std::path::{Path, PathBuf};

use pi_extensions::{ts_transpiler, ExtensionEntry, JsExtensionHost, SourceKind};
use serde_json::json;

/// The source kind a path implies. `SourceKind::for_path` returns `None`
/// for an unknown extension; a JS dump is the right answer for a file this
/// host does not transpile.
fn source_kind(path: &Path) -> SourceKind {
    ts_transpiler::SourceKind::for_path(path).unwrap_or(SourceKind::JavaScript)
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let Some(arg) = std::env::args().nth(1) else {
        eprintln!("usage: extension_dump <entry-file>");
        std::process::exit(2);
    };
    let entry_path = PathBuf::from(&arg);
    // The package root is the entry's parent: it is the confinement boundary
    // the loader resolves bare imports against, so an extension that imports
    // its own sibling files needs the real root, not the temp dir.
    let package_root = entry_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let dump = match dump(&entry_path, package_root).await {
        Ok(value) => value,
        Err(message) => {
            println!(
                "{}",
                json!({
                    "loaded": false,
                    "error": message,
                    "tools": [],
                    "commands": [],
                })
            );
            std::process::exit(1);
        }
    };
    println!(
        "{}",
        serde_json::to_string(&dump).expect("serialize the dump")
    );
}

async fn dump(entry: &Path, package_root: PathBuf) -> Result<serde_json::Value, String> {
    let source =
        std::fs::read_to_string(entry).map_err(|err| format!("read {}: {err}", entry.display()))?;
    let kind = source_kind(entry);
    let js = ts_transpiler::transpile(&source, &entry.to_string_lossy(), kind)
        .map_err(|err| format!("transpile: {err}"))?;

    let host = JsExtensionHost::new()
        .await
        .map_err(|err| format!("host boot: {err}"))?;
    host.load(
        ExtensionEntry {
            source: entry.to_path_buf(),
            id: entry
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "extension".to_string()),
            label: None,
            package_root: Some(package_root),
        },
        &js,
    )
    .await
    .map_err(|err| format!("load: {err}"))?;

    let mut tools: Vec<String> = host
        .registered_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    tools.sort();
    let mut commands: Vec<String> = host
        .registered_commands()
        .await
        .into_iter()
        .map(|command| command.name)
        .collect();
    commands.sort();

    Ok(json!({
        "loaded": true,
        "error": serde_json::Value::Null,
        "tools": tools,
        "commands": commands,
    }))
}
