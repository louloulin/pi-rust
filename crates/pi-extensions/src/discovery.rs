//! Extension discovery rules, mirroring upstream `loader.ts`
//! (`discoverExtensionsInDir` / `resolveExtensionEntries`).
//!
//! * A file directly inside the directory is an extension when its type is
//!   one the host evaluates (see [`is_extension_candidate`]).
//! * A subdirectory contributes only its entry points: the paths declared in
//!   `package.json#pi.extensions`, otherwise `index.{ts,js,...}`. Other files
//!   in the subdirectory are helpers the entry imports, never extensions.
//! * Native descriptors / libraries (a Rust-port addition) directly inside a
//!   subdirectory are entry points when the subdirectory has no JS entry.
//! * There is no recursion past one level.

use std::path::{Path, PathBuf};

use crate::loader::{is_extension_candidate, is_native_candidate};

/// `index` file names tried in order when a directory has no manifest.
/// Upstream knows `.ts` and `.js`; the port also evaluates the others.
const INDEX_FILES: [&str; 5] = [
    "index.ts",
    "index.js",
    "index.mjs",
    "index.cjs",
    "index.tsx",
];

/// Entry points of an extension directory, or `None` when it has none.
pub fn resolve_extension_entries(dir: &Path) -> Option<Vec<PathBuf>> {
    let manifest_entries = declared_entries(dir);
    if !manifest_entries.is_empty() {
        return Some(manifest_entries);
    }
    INDEX_FILES
        .iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file())
        .map(|path| vec![path])
}

/// Paths from `package.json#pi.extensions` that exist on disk.
fn declared_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(raw) = std::fs::read_to_string(dir.join("package.json")) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let Some(items) = value
        .get("pi")
        .and_then(|pi| pi.get("extensions"))
        .and_then(|e| e.as_array())
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| item.as_str())
        .map(|rel| normalize(&dir.join(rel)))
        .filter(|path| path.exists())
        .collect()
}

/// Lexically collapse `.` and `..` so `./index.ts` and `index.ts` agree.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Discover extensions one level below `dir`.
pub fn discover_extensions_in_dir(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut children: Vec<PathBuf> = read.filter_map(Result::ok).map(|e| e.path()).collect();
    children.sort();
    let mut out = Vec::new();
    for path in children {
        if path.is_file() {
            if is_extension_candidate(&path) {
                out.push(path);
            }
        } else if path.is_dir() {
            if let Some(entries) = resolve_extension_entries(&path) {
                out.extend(entries);
            } else {
                out.extend(native_entries(&path));
            }
        }
    }
    out
}

/// Discover the extensions an explicit directory names: its own entry points
/// when it has any, otherwise whatever [`discover_extensions_in_dir`] finds.
pub fn discover_explicit_dir(dir: &Path) -> Vec<PathBuf> {
    resolve_extension_entries(dir).unwrap_or_else(|| discover_extensions_in_dir(dir))
}

fn native_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = read
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_native_candidate(p) && is_extension_candidate(p))
        .collect();
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pi_ext_discovery_{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn write(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, body).expect("write");
    }

    #[test]
    fn subdirectory_helpers_are_not_extensions() {
        let root = scratch("helpers");
        write(&root, "top.ts", "");
        write(&root, "sub/index.ts", "");
        write(&root, "sub/utils.ts", "");
        write(&root, "nested/deep/index.ts", "");
        write(
            &root,
            "pkg/package.json",
            r#"{"pi":{"extensions":["./src/main.ts","./missing.ts"]}}"#,
        );
        write(&root, "pkg/src/main.ts", "");
        write(&root, "pkg/src/helper.ts", "");

        let found: Vec<String> = discover_extensions_in_dir(&root)
            .iter()
            .map(|p| p.strip_prefix(&root).unwrap().display().to_string())
            .collect();
        assert_eq!(found, vec!["pkg/src/main.ts", "sub/index.ts", "top.ts"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
