//! The P5 compatibility gate: the Rust export table and the shim fragments
//! cannot disagree.
//!
//! Every Rust-owned virtual module declares its exports twice — once in
//! `VirtualModule::exports` (the list the host checks the fragment against at
//! boot) and once as keys on the object the fragment publishes. The per-module
//! unit tests check each pair in isolation, but nothing checked the *set*: a
//! module could be added, dropped, or have an export removed and no test would
//! notice, because every individual pair was still internally consistent.
//!
//! This test closes that hole. It renders the whole registry — specifier,
//! aliases, export names — as one deterministic manifest and compares it to a
//! checked-in snapshot. Changing the bridge surface (a new module, a new
//! export, a dropped one) fails here until the snapshot is updated on purpose,
//! which puts the change in the diff where a reviewer sees it. That is what
//! "the export table and the shim fragments must not drift" means as a gate.

use pi_extensions::runtime::virtual_module_fingerprint;

/// The snapshot the live registry is compared against.
///
/// Regenerate with:
///
/// ```text
/// PI_UPDATE_FINGERPRINT=1 cargo test -p pi-extensions --test module_fingerprint
/// ```
const SNAPSHOT: &str = include_str!("../docs/VIRTUAL_MODULE_MANIFEST.txt");

/// The snapshot was recorded on macOS, where `node:constants` exposes
/// `O_SYMLINK` and `SIGINFO`; Linux's headers do not define either name, so
/// the live registry correctly omits them there. Strip the macOS-only names
/// from both sides on non-macOS hosts before the byte comparison.
fn normalize_platform(mut manifest: String) -> String {
    #[cfg(not(target_os = "macos"))]
    {
        manifest = manifest
            .lines()
            .map(|line| {
                if line.starts_with("node:constants |") {
                    line.replace(",O_SYMLINK", "").replace(",SIGINFO", "")
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        manifest.push('\n');
    }
    manifest
}

#[test]
fn the_rust_export_table_matches_the_pinned_manifest() {
    let live = virtual_module_fingerprint();

    if std::env::var("PI_UPDATE_FINGERPRINT").is_ok() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/docs/VIRTUAL_MODULE_MANIFEST.txt"
        );
        std::fs::write(path, &live).expect("write the fingerprint snapshot");
        eprintln!("wrote the fingerprint snapshot ({} bytes)", live.len());
        return;
    }

    assert_eq!(
        normalize_platform(live.clone()),
        normalize_platform(SNAPSHOT.to_string()),
        "the Rust-owned virtual module surface changed but \
         docs/VIRTUAL_MODULE_MANIFEST.txt was not updated.\n\
         If this change is intended, regenerate the snapshot with \
         PI_UPDATE_FINGERPRINT=1 and review the diff.\n\n\
         --- live manifest ---\n{live}"
    );
}

#[test]
fn every_manifest_module_also_appears_in_the_bridge_docs() {
    // The snapshot proves the registry is stable; this proves it stays
    // documented, so a bridged module cannot appear in code while the
    // reference docs still describe the surface as unbridged.
    let docs = include_str!("../docs/NODE_BUILTINS.md");
    let live = virtual_module_fingerprint();
    let mut undocumented = Vec::new();
    for line in live.lines() {
        let specifier = line.split(" | ").next().unwrap_or(line).trim();
        if specifier.is_empty() {
            continue;
        }
        // `node:fs/promises` and friends are documented under their base
        // module's section; check the base name so a sub-path does not look
        // undocumented.
        let base = specifier.strip_prefix("node:").unwrap_or(specifier);
        let base = base.split('/').next().unwrap_or(base);
        if docs.contains(&format!("`node:{base}`")) || docs.contains(&format!("`{base}`")) {
            continue;
        }
        undocumented.push(specifier.to_string());
    }
    assert!(
        undocumented.is_empty(),
        "these bridged modules have no section in docs/NODE_BUILTINS.md: \
         {undocumented:?}\n\
         (the manifest changed without the reference docs following)"
    );
}
