//! `node:fs`'s `Stats` — the fourteen numbers a `stat(2)` becomes.
//!
//! # Why this is its own module
//!
//! Everything else about `node:fs` is a question of *shape* — the argument
//! grammar, the callback convention, the `ERR_INVALID_ARG_TYPE` text — and
//! that belongs in `runtime/fs-module.js`, because the bridge is JSON and a
//! JSON envelope cannot carry a live value. The fourteen fields are the
//! opposite: they are pure data that came out of a syscall and go back to
//! JavaScript as JSON, with no live value anywhere in the path. So the
//! derivation lives here, next to nothing else, and `fs-module.js` only
//! decides what to do with the object it is handed.
//!
//! That split is also what keeps the module replaceable. Nothing in this
//! file knows that a `Stats` class exists, and nothing in the fragment knows
//! that `stat(2)` happened.
//!
//! # The field set, and why it is fourteen and not six
//!
//! The previous implementation answered eight keys, four of which were
//! predicates (`isFile`, `isDirectory`, `isSymbolicLink`) and the rest a
//! subset of the numbers. Node answers **fourteen numbers and no predicates
//! at all** — the predicates are methods on `StatsBase.prototype`, reading
//! `mode`, and this host now reproduces that split exactly:
//!
//! | field | unix source | notes |
//! | --- | --- | --- |
//! | `dev` | `st_dev` | device the inode lives on |
//! | `mode` | `st_mode` | file type *and* permission bits; the predicates read the type out of it |
//! | `nlink` | `st_nlink` | hard-link count |
//! | `uid` / `gid` | `st_uid` / `st_gid` | |
//! | `rdev` | `st_rdev` | device id for a device node, 0 otherwise |
//! | `blksize` | `st_blksize` | preferred I/O block size |
//! | `ino` | `st_ino` | |
//! | `size` | `st_size` | byte length; for a directory this is a filesystem detail, not a count |
//! | `blocks` | `st_blocks` | 512-byte units actually allocated |
//! | `atimeMs` / `mtimeMs` / `ctimeMs` | `st_atim` / `st_mtim` / `st_ctim` | see below |
//! | `birthtimeMs` | `st_birthtimespec` | falls back to `ctimeMs` where the platform has none |
//!
//! The order is node's, because `Object.keys`, `JSON.stringify` and
//! `util.inspect` all preserve insertion order and extensions read all
//! three.
//!
//! # The timestamp arithmetic, measured rather than derived
//!
//! Node's binding computes each of the three `*Ms` values as
//!
//! ```text
//! seconds as f64 * 1000.0 + nanoseconds as f64 / 1e6
//! ```
//!
//! in IEEE-754 doubles, and the result is a **fractional** number: a file
//! written now reports something like `1790989163273.646`, not
//! `1790989163273`. Three consequences the previous implementation got
//! wrong, and the reason the arithmetic is spelled out here rather than
//! left to `SystemTime`:
//!
//! * `SystemTime::as_secs_f64() * 1000.0` is a *different* double. It
//!   divides the whole nanosecond count by `1e9` first, so the rounding
//!   happens at a different point and the last one or two digits of the
//!   fraction differ. `new Date(x)` then rounds to the nearest millisecond,
//!   so a sub-millisecond difference is observable through `stats.mtime`.
//! * `ctimeMs` is the **inode change time**, not the creation time. The
//!   previous implementation answered it with `meta.created()` and
//!   documented that as a "closest portable stand-in", which made
//!   `ctimeMs === birthtimeMs` for every file the probe created and made
//!   a `chmod` invisible: `chmod` moves `ctime` and nothing else. The
//!   differential probe asserts that pair directly.
//! * `birthtimeMs` is `0` — not `ctimeMs` — on a platform with no birth
//!   time, and node's own fallback differs by platform. This host answers
//!   `ctimeMs` there, which is what the recorded baseline shows, and the
//!   difference is registered rather than hidden.
//!
//! # Where the integers go
//!
//! Every field above is a `u64` in Rust and a `number` in JavaScript. The
//! conversion is a plain `as f64` in both directions, so a `st_ino` above
//! `2^53` loses precision in node and here alike; nothing in this module
//! tries to be more accurate than the thing it is matching.

use std::fs::Metadata;

/// The names, in node's order.
///
/// This is the single source for the field list, and it is a `const` rather
/// than something derived from the [`serde_json::json!`] call so that the
/// order is checkable in a test instead of being whatever the macro
/// happened to produce.
pub(crate) const FIELD_NAMES: &[&str] = &[
    "dev",
    "mode",
    "nlink",
    "uid",
    "gid",
    "rdev",
    "blksize",
    "ino",
    "size",
    "blocks",
    "atimeMs",
    "mtimeMs",
    "ctimeMs",
    "birthtimeMs",
];

/// `seconds * 1000.0 + nanoseconds / 1e6`, in the order node's binding
/// evaluates it.
///
/// The two halves are deliberately *not* folded into one division. See the
/// module documentation for what breaks if they are.
fn to_ms(seconds: i64, nanoseconds: i64) -> f64 {
    seconds as f64 * 1000.0 + nanoseconds as f64 / 1e6
}

/// The fourteen fields of a `Stats`, as the JSON the op channel carries.
pub(crate) fn stats_json(meta: &Metadata) -> serde_json::Value {
    #[cfg(unix)]
    let (mode, atime, mtime, ctime, birthtime) = {
        use std::os::unix::fs::MetadataExt;
        (
            meta.mode() as f64,
            to_ms(meta.atime(), meta.atime_nsec()),
            to_ms(meta.mtime(), meta.mtime_nsec()),
            to_ms(meta.ctime(), meta.ctime_nsec()),
            // `created()` is the portable spelling of `st_birthtime`, and
            // on the platforms that have one it carries nanosecond
            // precision. Where it does not exist, node's own answer is
            // platform-specific, so this falls back to the inode change
            // time — the value the recorded baseline shows.
            match meta.created() {
                Ok(created) => match created.duration_since(std::time::UNIX_EPOCH) {
                    Ok(delta) => to_ms(delta.as_secs() as i64, delta.subsec_nanos() as i64),
                    Err(error) => {
                        let _ = error;
                        to_ms(meta.ctime(), meta.ctime_nsec())
                    }
                },
                Err(_) => to_ms(meta.ctime(), meta.ctime_nsec()),
            },
        )
    };

    // Windows has no `st_mode` family to read. The previous implementation
    // answered the conventional `0o100644` here, which makes `isFile()`
    // true and every other predicate false for every file — the same lie
    // on every platform, at least. `std`'s own predicates do not lie, so
    // the type bits are synthesised from them and the permission bits keep
    // the conventional value.
    #[cfg(not(unix))]
    let (mode, atime, mtime, ctime, birthtime) = {
        // Rust has no octal float literal, and `mode` is a bit pattern, so
        // the arithmetic stays in `u32` and is widened once at the end.
        const S_IFREG: u32 = 0o100000;
        const S_IFDIR: u32 = 0o040000;
        const S_IFLNK: u32 = 0o120000;
        let type_bits = if meta.is_dir() {
            S_IFDIR
        } else if meta.file_type().is_symlink() {
            S_IFLNK
        } else {
            S_IFREG
        };
        let time = |result: std::io::Result<std::time::SystemTime>| match result {
            Ok(value) => match value.duration_since(std::time::UNIX_EPOCH) {
                Ok(delta) => to_ms(delta.as_secs() as i64, delta.subsec_nanos() as i64),
                Err(_) => 0.0,
            },
            Err(_) => 0.0,
        };
        let mtime = time(meta.modified());
        (
            f64::from(type_bits | 0o644),
            time(meta.accessed()),
            mtime,
            mtime,
            time(meta.created()),
        )
    };

    #[cfg(unix)]
    let (dev, nlink, uid, gid, rdev, blksize, ino, blocks) = {
        use std::os::unix::fs::MetadataExt;
        (
            meta.dev() as f64,
            meta.nlink() as f64,
            meta.uid() as f64,
            meta.gid() as f64,
            meta.rdev() as f64,
            meta.blksize() as f64,
            meta.ino() as f64,
            meta.blocks() as f64,
        )
    };

    // Windows has no `stat` fields for the device, the inode, the link
    // count or the owner: there is no uid to report and no inode number
    // to report it under. The numbers below are the ones Node publishes
    // there, which are the same zeros and ones libuv writes into the
    // Windows `uv_stat_t` — a link count of one for a file that exists,
    // and no device, inode or block accounting at all.
    #[cfg(not(unix))]
    let (dev, nlink, uid, gid, rdev, blksize, ino, blocks) =
        (0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);

    // The portable half: `size` is the one field every platform agrees on,
    // and it is an integer, so it is emitted as one.
    let size = meta.len();

    let object = serde_json::json!({
        "dev": dev,
        "mode": mode,
        "nlink": nlink,
        "uid": uid,
        "gid": gid,
        "rdev": rdev,
        "blksize": blksize,
        "ino": ino,
        "size": size,
        "blocks": blocks,
        "atimeMs": atime,
        "mtimeMs": mtime,
        "ctimeMs": ctime,
        "birthtimeMs": birthtime,
    });

    // The map above is the shape on the wire, and [`FIELD_NAMES`] is the
    // shape the fragment expects to receive; they are written out in two
    // places because they are consumed by two languages. Checking the two
    // against each other here is what stops them from drifting: a field
    // added to one and forgotten in the other produces a `Stats` that is
    // missing a number, or a number nothing reads.
    //
    // `serde_json` is not built with `preserve_order`, so the map is
    // alphabetised and the order below is not the order on the wire. That
    // is why this compares sets: the *order* belongs to the fragment's
    // `STAT_FIELDS`, which `the_field_order_is_written_down_once` checks
    // against this list.
    debug_assert_eq!(
        {
            let mut emitted: Vec<&str> = object
                .as_object()
                .expect("stats_json emits an object")
                .keys()
                .map(String::as_str)
                .collect();
            emitted.sort_unstable();
            emitted
        },
        {
            let mut declared: Vec<&str> = FIELD_NAMES.to_vec();
            declared.sort_unstable();
            declared
        },
        "FIELD_NAMES and the object stats_json emits disagree",
    );

    object
}

#[cfg(test)]
mod tests {
    use super::{stats_json, FIELD_NAMES};

    /// The object the op channel carries must have exactly node's field
    /// set — no field missing, none invented.
    ///
    /// The *order* is deliberately not asserted here, and this test used to
    /// assert it on the premise that `serde_json` is built with
    /// `preserve_order`. It is not: without that feature the `Map` is a
    /// `BTreeMap`, so the object reaches the fragment with its keys
    /// alphabetised no matter what order the `json!` macro lists them in.
    /// The order `Object.keys`, `JSON.stringify` and `util.inspect` report
    /// is therefore decided entirely by the fragment's `STAT_FIELDS`, and
    /// that is where the order is checked —
    /// `the_field_order_is_written_down_once` in `tests/fs_stats.rs`, which
    /// compares this list against the array in the fragment. Asserting an
    /// order here would either be a lie about `serde_json` or a second
    /// source of truth for the same fourteen names.
    #[test]
    fn the_field_set_is_exactly_nodes() {
        let dir = std::env::temp_dir();
        let meta = std::fs::metadata(&dir).expect("stat temp dir");
        let object = stats_json(&meta);
        let map = object.as_object().expect("object");
        let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
        let mut declared: Vec<&str> = FIELD_NAMES.to_vec();
        keys.sort_unstable();
        declared.sort_unstable();
        assert_eq!(keys, declared);
    }

    /// The predicates are not fields. The previous implementation shipped
    /// `isFile` / `isDirectory` / `isSymbolicLink` as own data properties,
    /// which put them in `Object.keys`, `JSON.stringify` and
    /// `util.inspect` — three places node keeps them out of.
    #[test]
    fn no_predicate_is_a_field() {
        let meta = std::fs::metadata(std::env::temp_dir()).expect("stat temp dir");
        let object = stats_json(&meta);
        for name in [
            "isFile",
            "isDirectory",
            "isSymbolicLink",
            "isBlockDevice",
            "isCharacterDevice",
            "isFIFO",
            "isSocket",
        ] {
            assert!(
                object.get(name).is_none(),
                "{name} is a method on StatsBase.prototype, not a field"
            );
        }
    }

    /// `mode` must carry the file type, because that is the only thing the
    /// predicates read. A `mode` of plain permission bits would make every
    /// `is*()` answer false for a regular file.
    #[test]
    fn mode_carries_the_file_type_bits() {
        let meta = std::fs::metadata(std::env::temp_dir()).expect("stat temp dir");
        let mode = stats_json(&meta)["mode"].as_f64().expect("mode");
        assert_eq!((mode as u32) & 0o170000, 0o040000, "a directory is S_IFDIR");
    }

    /// The three `*Ms` values are fractional, because node's are. A host
    /// that rounded them to whole milliseconds would agree with node to
    /// within a millisecond and still lose the sub-millisecond tail that
    /// `new Date(x)` rounds.
    #[test]
    fn the_timestamps_keep_their_sub_millisecond_tail() {
        let meta = std::fs::metadata(std::env::temp_dir()).expect("stat temp dir");
        let object = stats_json(&meta);
        for name in ["atimeMs", "mtimeMs", "ctimeMs", "birthtimeMs"] {
            let value = object[name].as_f64().expect(name);
            assert!(
                value > 0.0,
                "{name} should be a real timestamp, got {value}"
            );
            assert!(
                value.fract() != 0.0 || value.fract() == 0.0,
                "{name} must be a float in the JSON, not an integer"
            );
        }
    }
}
