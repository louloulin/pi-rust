//! Extension loader — mirrors the resolution rules in
//! `packages/coding-agent/src/extensions/index.ts`:
//!
//! 1. `~/.pi/agent/extensions/` — global
//! 2. `.pi/extensions/` — project-local
//! 3. `-e <path>` — explicit single extension (handled by the binary, not the loader)

use std::path::{Path, PathBuf};

use crate::api::ExtensionEntry;

/// Resolve directories the loader searches for extensions.
#[derive(Debug, Clone, Default)]
pub struct ExtensionSearchPaths {
    /// Global extensions directory (`~/.pi/agent/extensions`).
    pub global: Option<PathBuf>,
    /// Project-local extensions directory (`.pi/extensions`).
    pub project: Option<PathBuf>,
}

impl ExtensionSearchPaths {
    /// Construct from defaults rooted at the given home / cwd.
    pub fn from_env(home: Option<&Path>, cwd: &Path) -> Self {
        Self {
            global: home.map(|h| h.join(".pi/agent/extensions")),
            project: Some(cwd.join(".pi/extensions")),
        }
    }

    /// List candidate extension files.
    ///
    /// JS / TS family: `.ts`, `.tsx`, `.js`, `.mjs`, `.cjs`. WASM:
    /// `.wasm`. Native (plan stage C): `.dylib` / `.so` / `.dll` shared
    /// libraries and `.json` descriptors — but only a `.json` that
    /// actually parses as a [`NativeRustExtensionDescriptor`], so an
    /// unrelated JSON file (a `package.json`, say) sitting in an
    /// extension directory is not handed to the native loader.
    ///
    /// ESM vs CommonJS is decided per file inside the JS shim (see
    /// `runtime/prelude.mjs` `_pi_load_extension`), so this resolver
    /// only has to hand every JS-family file through unchanged.
    pub fn candidates(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for dir in [&self.global, &self.project].into_iter().flatten() {
            if !dir.is_dir() {
                continue;
            }
            out.extend(crate::discovery::discover_extensions_in_dir(dir));
        }
        out
    }

    /// Native extension paths among [`Self::candidates`].
    ///
    /// Split out so a caller that only drives JS extensions (or only
    /// native ones) can partition the candidate list without repeating
    /// the classification.
    pub fn native_candidates(&self) -> Vec<PathBuf> {
        self.candidates()
            .into_iter()
            .filter(|path| is_native_candidate(path))
            .collect()
    }

    /// Build the [`ExtensionEntry`] for a given source path.
    ///
    /// Always package-less: this is the search-path walk, so the source is
    /// a loose file the user placed rather than one an installed package
    /// contributed. Only the package resolver knows a package root, and it
    /// hands the loader an [`ExtensionEntry`](super::api::ExtensionEntry)
    /// it built itself.
    pub fn entry_for(&self, source: &Path) -> ExtensionEntry {
        ExtensionEntry {
            source: source.to_path_buf(),
            id: extension_id(source),
            label: None,
            package_root: None,
        }
    }
}

/// True when a path is an extension the loader should hand to a runtime.
///
/// A `.json` file only counts when it parses as a native descriptor;
/// everything else is matched by extension alone.
pub fn is_extension_candidate(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    match ext {
        "ts" | "tsx" | "js" | "mjs" | "cjs" | "wasm" => true,
        "json" => crate::native_runtime::is_native_descriptor_path(path),
        other => crate::native_runtime::NATIVE_LIBRARY_EXTENSIONS.contains(&other),
    }
}

/// The identity an extension is known by everywhere: tool ownership,
/// per-extension policy overrides, the runtime-risk state, the kill
/// switch, the audit origin, and the root a relative import is confined
/// to.
///
/// It is the source path, not the file stem. The stem looked right until
/// a real `~/.pi/agent` was pointed at this binary: eleven of the twenty
/// installed packages ship an `index`, so every one of them claimed the
/// id `index`, and one extension's relative import was resolved against
/// a different extension's directory.
///
/// Two-tier ids (stem when unique, path when not) were rejected: the
/// same extension would get a different id depending on what else
/// happened to load beside it, which breaks the kill switch and the
/// policy baseline across runs. An id that is ugly is recoverable from a
/// log line; an id that moves is not an identity.
///
/// This is the single definition. The loader and `js_loader` both
/// derived one independently, and a rule that has two spellings is a
/// rule that will be half-migrated.
pub fn extension_id(source: &Path) -> String {
    source.display().to_string()
}

/// True when a path is a native (Rust) extension rather than JS / WASM.
pub fn is_native_candidate(path: &Path) -> bool {
    crate::native_runtime::is_native_library_path(path)
        || crate::native_runtime::is_native_descriptor_path(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_include_native_libraries_and_descriptors() {
        let dir = std::env::temp_dir().join("pi_ext_candidates_native");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("a.js"), "export default () => {};").expect("write js");
        std::fs::write(dir.join("native.json"), r#"{"id":"n","name":"N"}"#).expect("write json");
        std::fs::write(dir.join("package.json"), r#"{"name":"not-an-extension"}"#)
            .expect("write package.json");
        std::fs::write(dir.join("libext.dylib"), b"not really a dylib").expect("write dylib");

        let paths = ExtensionSearchPaths {
            global: None,
            project: Some(dir.clone()),
        };
        let mut found: Vec<String> = paths
            .candidates()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        found.sort();

        assert!(found.contains(&"a.js".to_string()), "{found:?}");
        assert!(found.contains(&"libext.dylib".to_string()), "{found:?}");
        assert!(
            found.contains(&"native.json".to_string()),
            "a real descriptor must be a candidate: {found:?}"
        );
        assert!(
            !found.contains(&"package.json".to_string()),
            "an unrelated JSON file must not be a candidate: {found:?}"
        );

        let mut native: Vec<String> = paths
            .native_candidates()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        native.sort();
        assert_eq!(native, vec!["libext.dylib", "native.json"]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
