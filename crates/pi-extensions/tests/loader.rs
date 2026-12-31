//! Smoke tests for `pi-extensions` loader.

use std::path::PathBuf;

use pi_extensions::ExtensionSearchPaths;

#[test]
fn candidates_skip_missing_dirs() {
    let paths = ExtensionSearchPaths {
        global: None,
        project: Some(PathBuf::from("/tmp/__nonexistent_pi_extensions__")),
    };
    let cands = paths.candidates();
    assert!(cands.is_empty(), "expected no candidates, got {cands:?}");
}

#[test]
fn entry_for_identifies_by_path_so_two_index_files_do_not_collide() {
    let paths = ExtensionSearchPaths::default();
    let entry = paths.entry_for(PathBuf::from("/tmp/extensions/summarize.ts").as_path());
    assert_eq!(entry.id, "/tmp/extensions/summarize.ts");
    assert_eq!(entry.source, PathBuf::from("/tmp/extensions/summarize.ts"));

    // The collision this rule exists for. A `settings.packages[]` entry
    // of `["./"]` expands a package into every `.ts`/`.js` file it ships,
    // and real packages have more than one `index`. The id is the key for
    // tool ownership, per-extension policy and the kill switch, so a
    // shared id silently merges two extensions into one identity.
    let a = paths.entry_for(PathBuf::from("/tmp/one/index.ts").as_path());
    let b = paths.entry_for(PathBuf::from("/tmp/two/index.ts").as_path());
    assert_ne!(a.id, b.id, "two extensions must not share an identity");
}

#[test]
fn registry_records_tools() {
    use pi_extensions::{ExtensionCapabilities, ExtensionEntry, ExtensionRegistry};
    use pi_protocol::ToolDefinition;
    use serde_json::json;

    let mut reg = ExtensionRegistry::new();
    reg.register(
        ExtensionEntry {
            source: PathBuf::from("/tmp/x.ts"),
            id: "x".into(),
            label: None,
            package_root: None,
        },
        ExtensionCapabilities {
            tools: vec![ToolDefinition {
                name: "echo".into(),
                label: "Echo".into(),
                description: "Echo a string".into(),
                parameters: json!({"type": "object"}),
                metadata: None,
            }],
        },
    );

    assert!(reg.contains("x"));
    let tools: Vec<_> = reg.tools().map(|t| t.name.clone()).collect();
    assert_eq!(tools, vec!["echo".to_string()]);
}
