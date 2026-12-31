//! Persistent disk cache for transpiled module sources.
//!
//! QuickJS only speaks plain JavaScript, so every `.ts` / `.tsx`
//! extension has to go through SWC's `strip` pass before it can be
//! handed to the host. SWC's parse + transform + emit takes ~5–20 ms
//! per extension, which adds up to a noticeable chunk of the
//! interactive-mode startup budget when a user has many extensions
//! installed.
//!
//! This cache writes the transpiled source (plus a fingerprint of the
//! inputs that produced it) under a SHA-256-named file in a
//! configurable directory. A bumped [`CACHE_VERSION`] invalidates the
//! entire cache so a binary that ships a different transpiler never
//! reuses stale output produced by an older compiler pipeline.
//!
//! ## Cache key
//!
//! The cache key is `SHA-256(VERSION ‖ source ‖ path)`. Including the
//! path ensures two extensions with the same source but different
//! identities (e.g. `foo.ts` vs `node_modules/foo/index.ts`) do not
//! collide.
//!
//! ## Eviction
//!
//! We keep at most [`MAX_CACHE_FILES`] entries; oldest first, using
//! filesystem `mtime`. This caps the on-disk footprint at roughly
//! `MAX_CACHE_FILES × typical_module_size`, which is well under a
//! megabyte for any reasonable extension set.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

/// Bump whenever the transpiler pipeline changes. A mismatch between
/// the cached version and the running binary forces a re-transpile.
pub const CACHE_VERSION: u8 = 2;

/// Soft cap on the on-disk cache. Once exceeded, eviction removes
/// the oldest entries (by mtime) until we are back under the cap.
pub const MAX_CACHE_FILES: usize = 256;

const CACHE_SUBDIR: &str = "transpiled";

/// Compute the SHA-256 cache key for `source` interpreted as the file
/// at `path`. The returned hex string is also the file name inside
/// the cache directory.
pub fn cache_key(source: &str, path: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update([CACHE_VERSION]);
    hasher.update(b"\0");
    hasher.update(path.as_bytes());
    hasher.update(b"\0");
    hasher.update(source.as_bytes());
    hex_lower(&hasher.finalize())
}

/// Look up `source` in `cache_dir`. Returns the cached transpiled
/// source on hit, `None` otherwise.
pub fn lookup(cache_dir: &Path, source: &str, path: &str) -> Option<String> {
    let key = cache_key(source, path);
    let file = cache_dir.join(CACHE_SUBDIR).join(format!("{key}.js"));
    std::fs::read_to_string(&file).ok()
}

/// Persist `transpiled` under the cache key derived from `source`
/// and `path`. Errors are logged but never propagated — caching is a
/// best-effort optimisation, and a broken disk cache must not stop
/// the loader.
pub fn store(cache_dir: &Path, source: &str, path: &str, transpiled: &str) {
    let dir = cache_dir.join(CACHE_SUBDIR);
    if let Err(err) = std::fs::create_dir_all(&dir) {
        tracing::warn!(target: "pi_extension", error = %err, dir = %dir.display(), "module cache: mkdir failed; continuing without cache");
        return;
    }
    let key = cache_key(source, path);
    let file = dir.join(format!("{key}.js"));
    // Atomic write: tmp + rename, so a partial write cannot be
    // observed by a concurrent reader.
    let tmp = dir.join(format!("{key}.js.tmp"));
    if let Err(err) = std::fs::write(&tmp, transpiled) {
        tracing::warn!(target: "pi_extension", error = %err, "module cache: write failed; continuing without cache");
        return;
    }
    if let Err(err) = std::fs::rename(&tmp, &file) {
        tracing::warn!(target: "pi_extension", error = %err, "module cache: rename failed; continuing without cache");
        let _ = std::fs::remove_file(&tmp);
        return;
    }

    // Opportunistic eviction. We only sweep when a write succeeded
    // so the cost is amortised across lookups.
    evict_if_needed(&dir, MAX_CACHE_FILES);
}

/// Drop the oldest entries until `dir` has at most `cap` files.
fn evict_if_needed(dir: &Path, cap: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(PathBuf, SystemTime)> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let path = e.path();
            // Skip our own .tmp files (transient write artifacts).
            if path.extension().and_then(|s| s.to_str()) == Some("tmp") {
                return None;
            }
            let mtime = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            Some((path, mtime))
        })
        .collect();
    if entries.len() <= cap {
        return;
    }
    // Oldest first.
    entries.sort_by_key(|(_, t)| *t);
    for (path, _) in entries.iter().take(entries.len() - cap) {
        let _ = std::fs::remove_file(path);
    }
}

/// Look up `source` and, on miss, compute `transpile` and store the
/// result. Always returns the transpiled source either way.
/// [`get_or_insert_with`], for a caller that has to see the failure.
///
/// The lenient form below exists for the *entry* file: a source the stripper
/// rejects should still run, with the reason left in a comment where the
/// author is looking. A helper the author never sees must not be able to
/// fail silently — an error that became a comment would hand the raw
/// TypeScript to the engine and surface as a syntax error naming no source —
/// so this variant returns the error and, crucially, does **not** store a
/// body that never compiled. (A cached failure would be worse than a
/// swallowed one: it would keep failing after the source was fixed.)
pub fn try_get_or_insert_with<F>(
    cache_dir: &Path,
    source: &str,
    path: &str,
    transpile: F,
) -> Result<String, String>
where
    F: FnOnce() -> Result<String, String>,
{
    if let Some(hit) = lookup(cache_dir, source, path) {
        return Ok(hit);
    }
    let out = transpile()?;
    store(cache_dir, source, path, &out);
    Ok(out)
}

/// The lenient spelling: a transpile failure is cached as-is. The strict
/// counterpart [`try_get_or_insert_with`] is what a source cache should use
/// — this one stays because a *successful* body cached next to a failure is
/// the shape the bytecode path tolerates, and its callers document which
/// behaviour they chose.
pub fn get_or_insert_with<F>(cache_dir: &Path, source: &str, path: &str, transpile: F) -> String
where
    F: FnOnce() -> Result<String, String>,
{
    if let Some(hit) = lookup(cache_dir, source, path) {
        return hit;
    }
    let out = match transpile() {
        Ok(s) => s,
        Err(e) => return format!("/* transpile error: {e} */\n{source}"),
    };
    store(cache_dir, source, path, &out);
    out
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

/// Persistent disk cache for compiled QuickJS bytecode.
///
/// The transpile cache above answers "SWC is slow"; this one answers
/// "the QuickJS parser is slow". A large extension tree (the record so
/// far: a 28-extension session whose four npm packages pull in a few
/// hundred dependency modules) re-parses the same JavaScript every
/// process start, and parsing measured as the single largest slice of a
/// ~1 s load — bigger than SWC, which the transpile cache had already
/// removed. `JS_WriteObject` / `JS_ReadObject` round-trip a declared
/// module as bytecode, and the byte reader is roughly an order of
/// magnitude cheaper than the parser.
///
/// The same trust argument as the transpiled source applies unchanged:
/// the bytes live in the host's own cache directory, next to
/// transpiled JavaScript that is evaluated on load, so a writer there
/// already has code execution and bytecode adds no privilege. Format
/// drift between engine builds surfaces as a read error at
/// [`pi_extensions_ffi::module_from_bytecode`], which the loader
/// answers by falling back to the source; the [`BYTECODE_CACHE_VERSION`]
/// salt makes the invalidation proactive instead.
pub mod bytecode {
    use super::{evict_if_needed, hex_lower, Path};
    use sha2::{Digest, Sha256};

    /// Bump whenever the bytecode's meaning could change for the same
    /// source — an engine upgrade, a change to the compile prefix. A
    /// mismatch forces a fresh parse; a format drift that slips past
    /// this salt still fails the read and falls back.
    pub const BYTECODE_CACHE_VERSION: u8 = 1;

    /// A dependency tree is a few hundred modules for a heavy npm
    /// package, and several packages can share the tree, so the cap
    /// sits an order of magnitude above the transpile cache's.
    pub const MAX_BYTECODE_FILES: usize = 4096;

    /// How many stores between eviction sweeps. The overshoot is at
    /// most this many files above the cap.
    const EVICT_EVERY: u32 = 64;

    const BYTECODE_SUBDIR: &str = "bytecode";

    /// The SHA-256 cache key for the bytecode of `body` loaded as
    /// module `name`. The name is part of the compiled module (the
    /// engine embeds it at declare time), so it is part of the key.
    pub fn cache_key(body: &str, name: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update([BYTECODE_CACHE_VERSION]);
        hasher.update(b"\0");
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        hasher.update(body.as_bytes());
        hex_lower(&hasher.finalize())
    }

    /// The bytecode for `key`, when a previous process stored it.
    pub fn lookup(cache_dir: &Path, key: &str) -> Option<Vec<u8>> {
        let file = cache_dir.join(BYTECODE_SUBDIR).join(format!("{key}.bin"));
        std::fs::read(&file).ok()
    }

    /// Persist `bytecode` under `key`. Best-effort, like every cache
    /// write here: a broken cache must not stop the loader.
    pub fn store(cache_dir: &Path, key: &str, bytecode: &[u8]) {
        let dir = cache_dir.join(BYTECODE_SUBDIR);
        if let Err(err) = std::fs::create_dir_all(&dir) {
            tracing::warn!(target: "pi_extension", error = %err, dir = %dir.display(), "bytecode cache: mkdir failed; continuing without cache");
            return;
        }
        let file = dir.join(format!("{key}.bin"));
        // Atomic write, same reasoning as the transpile cache: a partial
        // file must never be observable under the real name.
        let tmp = dir.join(format!("{key}.bin.tmp"));
        if let Err(err) = std::fs::write(&tmp, bytecode) {
            tracing::warn!(target: "pi_extension", error = %err, "bytecode cache: write failed; continuing without cache");
            return;
        }
        if let Err(err) = std::fs::rename(&tmp, &file) {
            tracing::warn!(target: "pi_extension", error = %err, "bytecode cache: rename failed; continuing without cache");
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        // The sweep is amortised. A dependency tree is thousands of
        // modules, and a `read_dir` per store turned a cold load into an
        // O(n²) directory walk — the one measured 15 s cost of having a
        // cache at all. Counting stores instead of files: a sweep every
        // [`EVICT_EVERY`] writes bounds the cap overshoot the same way
        // the transpile cache does, at 1/64th of the directory reads.
        static STORES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let stores = STORES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if stores % EVICT_EVERY == 0 {
            evict_if_needed(&dir, MAX_BYTECODE_FILES);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn fresh_dir(name: &str) -> std::path::PathBuf {
            let dir = std::env::temp_dir().join(format!("pi_bytecode_test_{name}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        /// The cache is content-addressed by (module name, body) — the two
        /// inputs the compiler actually sees. A wrong key would silently
        /// load another module's bytecode, so both halves are pinned here.
        #[test]
        fn the_key_separates_bodies_and_names() {
            let base = cache_key("const a = 1;", "/m.js");
            assert_ne!(base, cache_key("const a = 2;", "/m.js"));
            assert_ne!(base, cache_key("const a = 1;", "/n.js"));
        }

        #[test]
        fn a_store_round_trips_and_a_miss_is_a_miss() {
            let dir = fresh_dir("bytecode_roundtrip");
            let key = cache_key("body", "/m.js");
            assert!(lookup(&dir, &key).is_none(), "cold cache");
            store(&dir, &key, &[1, 2, 3, 4]);
            assert_eq!(lookup(&dir, &key).as_deref(), Some(&[1u8, 2, 3, 4][..]));
            assert!(
                lookup(&dir, &cache_key("other", "/m.js")).is_none(),
                "a different body must not hit this entry"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// An entry the reader cannot trust — a truncated write that
        /// somehow survived the rename, a file dropped in by hand — has to
        /// be *readable* so the loader can reject it and fall back. The
        /// bytes are never interpreted without that.
        #[test]
        fn a_hand_planted_entry_comes_back_as_is_for_the_caller_to_reject() {
            let dir = fresh_dir("bytecode_planted");
            let key = cache_key("body", "/m.js");
            let file = dir.join(BYTECODE_SUBDIR).join(format!("{key}.bin"));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, b"garbage").unwrap();
            assert_eq!(lookup(&dir, &key).as_deref(), Some(&b"garbage"[..]));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pi_cache_test_{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cache_key_changes_with_source() {
        let a = cache_key("foo", "/x.ts");
        let b = cache_key("bar", "/x.ts");
        assert_ne!(a, b, "different sources should produce different keys");
    }

    #[test]
    fn cache_key_changes_with_path() {
        let a = cache_key("foo", "/x.ts");
        let b = cache_key("foo", "/y.ts");
        assert_ne!(a, b, "different paths should produce different keys");
    }

    #[test]
    fn store_then_lookup_round_trips() {
        let dir = fresh_dir("roundtrip");
        let transpiled = "export default function (pi) {};\n";
        store(&dir, "src", "/x.ts", transpiled);
        let got = lookup(&dir, "src", "/x.ts");
        assert_eq!(got.as_deref(), Some(transpiled));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lookup_misses_after_source_change() {
        let dir = fresh_dir("miss");
        store(&dir, "src-v1", "/x.ts", "v1");
        assert!(
            lookup(&dir, "src-v2", "/x.ts").is_none(),
            "new source should miss"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_or_insert_only_transpiles_on_miss() {
        let dir = fresh_dir("insert");
        let mut call_count = 0;
        let _ = get_or_insert_with(&dir, "src", "/x.ts", || {
            call_count += 1;
            Ok("first".to_string())
        });
        let _ = get_or_insert_with(&dir, "src", "/x.ts", || {
            call_count += 1;
            panic!("transpile fn must not be called on hit");
        });
        assert_eq!(call_count, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn evict_keeps_cache_within_cap() {
        let dir = fresh_dir("evict");
        // Write more than the cap.
        for i in 0..(MAX_CACHE_FILES + 10) {
            let src = format!("src-{i}");
            store(
                &dir,
                &src,
                &format!("/x{i}.ts"),
                &format!("export default {i};"),
            );
        }
        let count = std::fs::read_dir(dir.join(CACHE_SUBDIR))
            .map(|rd| rd.filter_map(Result::ok).count())
            .unwrap_or(0);
        assert!(count <= MAX_CACHE_FILES, "cache not evicted: {count}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
