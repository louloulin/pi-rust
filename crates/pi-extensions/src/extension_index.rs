//! Extension registry index.
//!
//! Mirrors `pi_agent_rust::extension_index`. Given a list of paths
//! (the result of `ExtensionSearchPaths::candidates()`), build an
//! in-memory index of extensions with file-stem ids, types, sizes,
//! and descriptor metadata (when available).
//!
//! The index is a plain `Vec<ExtensionIndexEntry>` — no Arc-swap /
//! RCU. The host rebuilds it on every load; queries run lock-free
//! against an `Arc<Vec<_>>` snapshot when callers want concurrent
//! reads.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::capability_manifest::load_manifest;
use crate::native_runtime::{ExtensionRuntimeEngineSelection, NativeRustExtensionDescriptor};

/// Classification of an indexed entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
/// Which runtime an indexed extension runs on.
pub enum ExtensionKind {
    /// QuickJS-hosted module.
    Js,
    /// WebAssembly module.
    Wasm,
    /// Rust extension, loaded from a descriptor or a shared library.
    Native,
}

/// One indexed extension entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// One extension as the registry sees it.
pub struct ExtensionIndexEntry {
    /// Stable id derived from the path.
    pub id: String,
    /// Path the entry was indexed from.
    pub source: PathBuf,
    /// Extension kind inferred from the file extension.
    pub kind: ExtensionKind,
    /// Size of the source file in bytes.
    pub size_bytes: u64,
    /// Whether a manifest sits next to the source.
    pub has_manifest: bool,
    /// `schema` value from the manifest, when one is present.
    pub manifest_schema: Option<String>,
}

impl ExtensionIndexEntry {
    /// Classify and describe one file.
    ///     ///
    ///     /// Returns `None` when the extension is not one this runtime
    ///     /// handles, or when a `.json` file is not actually a native
    ///     /// descriptor — otherwise an unrelated JSON file in the extension
    ///     /// directory would be indexed as a loadable extension.
    pub fn from_path(path: PathBuf) -> Option<Self> {
        let metadata = fs::metadata(&path).ok()?;
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        let ext = path.extension().and_then(|s| s.to_str());
        // `from_extension` maps `.json` to Native (it is a descriptor,
        // not a JS module). Confirm the descriptor actually parses so
        // an unrelated JSON file in the directory is not indexed as an
        // extension.
        let kind = match ExtensionRuntimeEngineSelection::from_extension(ext) {
            ExtensionRuntimeEngineSelection::Native => {
                if ext == Some("json")
                    && fs::read_to_string(&path)
                        .ok()
                        .and_then(|t| {
                            serde_json::from_str::<NativeRustExtensionDescriptor>(&t).ok()
                        })
                        .is_none()
                {
                    return None;
                }
                ExtensionKind::Native
            }
            ExtensionRuntimeEngineSelection::Wasm => ExtensionKind::Wasm,
            ExtensionRuntimeEngineSelection::Js => ExtensionKind::Js,
            ExtensionRuntimeEngineSelection::Auto => return None,
        };
        let has_manifest = path
            .parent()
            .map(|p| p.join("manifest.json").exists())
            .unwrap_or(false);
        let manifest_schema = if has_manifest {
            let dir = path.parent()?;
            load_manifest(dir).ok().flatten().map(|m| m.inner.schema)
        } else {
            None
        };
        Some(Self {
            id,
            source: path,
            kind,
            size_bytes: metadata.len(),
            has_manifest,
            manifest_schema,
        })
    }
}

/// Build an extension index from a list of paths. Returns the entries
/// in the order they were discovered; the loader iterates and tries
/// each.
/// Index every path this runtime recognises, in discovery order.
pub fn build_extension_index(paths: &[PathBuf]) -> Vec<ExtensionIndexEntry> {
    paths
        .iter()
        .filter_map(|p| ExtensionIndexEntry::from_path(p.clone()))
        .collect()
}

/// Filter an index by kind (useful for "list all native extensions").
/// The entries running on one particular runtime.
pub fn filter_by_kind(
    index: &[ExtensionIndexEntry],
    kind: ExtensionKind,
) -> Vec<&ExtensionIndexEntry> {
    index.iter().filter(|e| e.kind == kind).collect()
}

/// Convenience: list js-extension ids (the typical use case — listing
/// what `/extensions` shows).
/// Ids of the JS extensions — what `/extensions` lists.
pub fn js_extension_ids(index: &[ExtensionIndexEntry]) -> Vec<String> {
    filter_by_kind(index, ExtensionKind::Js)
        .into_iter()
        .map(|e| e.id.clone())
        .collect()
}

/// Read a native descriptor from a sibling `native.json` next to a
/// `.rs` file. Returns `None` when the file is absent or invalid; the
/// loader treats that as "skip native descriptor" rather than error.
/// Read the `native.json` beside an extension, if it is present and valid.
pub fn read_native_descriptor(dir: &Path) -> Option<NativeRustExtensionDescriptor> {
    let path = dir.join("native.json");
    let raw = fs::read_to_string(&path).ok()?;
    serde_json::from_str(&raw).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability_manifest::MANIFEST_SCHEMA;

    #[test]
    fn build_index_from_empty_list() {
        let idx = build_extension_index(&[]);
        assert!(idx.is_empty());
    }

    #[test]
    fn js_extension_ids_filters_by_kind() {
        let entries = vec![
            ExtensionIndexEntry {
                id: "a".into(),
                source: PathBuf::from("/x/a.ts"),
                kind: ExtensionKind::Js,
                size_bytes: 10,
                has_manifest: false,
                manifest_schema: None,
            },
            ExtensionIndexEntry {
                id: "b".into(),
                source: PathBuf::from("/x/b.rs"),
                kind: ExtensionKind::Native,
                size_bytes: 20,
                has_manifest: false,
                manifest_schema: None,
            },
        ];
        let ids = js_extension_ids(&entries);
        assert_eq!(ids, vec!["a"]);
    }

    #[test]
    fn filter_by_kind_matches_native() {
        let entries = vec![ExtensionIndexEntry {
            id: "n".into(),
            source: PathBuf::from("/x/n.rs"),
            kind: ExtensionKind::Native,
            size_bytes: 100,
            has_manifest: true,
            manifest_schema: Some(MANIFEST_SCHEMA.to_string()),
        }];
        let natives = filter_by_kind(&entries, ExtensionKind::Native);
        assert_eq!(natives.len(), 1);
        assert_eq!(natives[0].manifest_schema.as_deref(), Some(MANIFEST_SCHEMA));
    }
}
