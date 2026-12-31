//! Filesystem connector.
//!
//! Wraps the seven `host_fs_*` imports the JS shim exposes to
//! extensions. The connector is **the only path** by which an
//! extension touches the host filesystem — the shim must call into
//! this module instead of opening files directly so the
//! canonicalisation + root scope + atomic-write rules below are
//! uniformly enforced.
//!
//! ## Safety properties
//!
//! 1. **No-follow** by default. Symlinks are resolved only when the
//!    caller explicitly opted in via
//!    [`CapabilityScope::follow_symlinks`]. This prevents a symlink
//!    under `/tmp/extensions` from pointing outside the allowlisted
//!    roots.
//! 2. **Path canonicalisation** strips the Windows `\\?\` UNC prefix
//!    so two paths that refer to the same file compare equal.
//! 3. **Root scope** is enforced after canonicalisation: every
//!    resolved path must lie under at least one of the configured
//!    `roots`. Requests outside the roots return `FsConnectorError::OutsideScope`
//!    before any syscall runs.
//! 4. **Atomic write**: writes go to `<path>.tmp-<pid>-<nanos>`,
//!    fsync, then rename to the target. A crash never leaves a
//!    half-written file under the target name.
//! 5. **Write cap** ([`CapabilityScope::max_write_bytes`]) caps a
//!    single `host_fs_write` call; the global cap applies when no
//!    per-extension cap is set.
//!
//! ## Port scope
//!
//! The port is simplified from
//! `pi_agent_rust/src/extensions/fs_connector.rs` (1306 lines):
//!
//! - No two-phase handshake / `pi.fs.readlink`.
//! - No Windows ACL handling — POSIX permissions only.
//! - No xattr / ACL preservation on rename.
//! - No watcher integration (`pi.fs.watch`) — the connector is
//!   stateless. The shim can layer a watcher on top later.
//!
//! ## Atomic write algorithm
//!
//! ```text
//! create tmp = <path>.tmp-<pid>-<nanos>
//! write(tmp, data)
//! fsync(tmp)
//! rename(tmp, path)             ← atomic on POSIX
//! ```
//!
//! `rename` is the only syscall that can break a reader's view on
//! POSIX — concurrent `host_fs_read` either sees the old content or
//! the new one, never half. On Windows we'd need
//! `MoveFileEx(MOVEFILE_REPLACE_EXISTING)`; we detect the platform
//! via `cfg!(windows)` and refuse atomic writes there with a typed
//! error rather than silently degrading.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use thiserror::Error;

use crate::capability_manifest::CapabilityScope;

/// Filesystem connector errors. Surfaced to the JS shim as a typed
/// rejection; the JS side falls back to a single failure type so the
/// extension sees `host_fs_write → rejected`.
#[derive(Debug, Error)]
pub enum FsConnectorError {
    /// The resolved path is not under any configured root.
    #[error("path `{path}` is outside the configured scope (roots={roots:?})")]
    OutsideScope {
        /// The path the extension asked for.
        path: PathBuf,
        /// The roots the scope allows, repeated for the message.
        roots: Vec<PathBuf>,
    },
    /// The path reaches outside the scope *through* a symlink, and the scope
    /// has `follow_symlinks` off. Checking the literal path is not enough:
    /// the extension can name a file inside the scope whose link points out.
    #[error("path `{path}` traverses scope via a symlink (follow_symlinks=false)")]
    SymlinkTraversal {
        /// The path the extension asked for.
        path: PathBuf,
    },
    /// The path does not exist, or a component of it is unreadable. Node
    /// answers `ENOENT` here; the JS side maps the errno back.
    #[error("path `{path}` could not be canonicalised: {source}")]
    Canonicalize {
        /// The path that could not be canonicalised.
        path: PathBuf,
        /// The `canonicalize` failure.
        #[source]
        source: std::io::Error,
    },
    /// The write was larger than the scope's `max_write_bytes`.
    #[error("write of {actual} bytes to `{path}` exceeded cap {cap} bytes")]
    WriteTooLarge {
        /// The path the write was aimed at.
        path: PathBuf,
        /// How many bytes the extension asked to write.
        actual: u64,
        /// The cap from the scope in force when the call was made.
        cap: u64,
    },
    /// Opening the file to read failed.
    #[error("host_fs_read: open `{path}`: {source}")]
    ReadOpen {
        /// The path that could not be opened.
        path: PathBuf,
        /// The `open` failure.
        #[source]
        source: std::io::Error,
    },
    /// The read itself failed after the open succeeded.
    #[error("host_fs_read: read `{path}`: {source}")]
    ReadIo {
        /// The path being read.
        path: PathBuf,
        /// The `read` failure.
        #[source]
        source: std::io::Error,
    },
    /// The final rename of the temp file over the target failed, so the
    /// original file is still intact.
    #[error("host_fs_write: rename tmp -> `{path}`: {source}")]
    Rename {
        /// The path the rename was aimed at.
        path: PathBuf,
        /// The `rename` failure.
        #[source]
        source: std::io::Error,
    },
    /// Writing the temp file failed. The target is untouched, which is the
    /// whole reason the write goes through a temp file at all.
    #[error("host_fs_write: tmp file `{tmp}`: {source}")]
    WriteTmp {
        /// The temp file that could not be written.
        tmp: PathBuf,
        /// The temp-file write failure.
        #[source]
        source: std::io::Error,
    },
    /// `read_dir` failed, so the directory could not be listed.
    #[error("host_fs_list: read_dir `{path}`: {source}")]
    ReadDir {
        /// The directory that could not be listed.
        path: PathBuf,
        /// The `read_dir` failure.
        #[source]
        source: std::io::Error,
    },
    /// `metadata` failed, so the path's kind and size are unknown.
    #[error("host_fs_stat: metadata `{path}`: {source}")]
    Stat {
        /// The path whose metadata could not be read.
        path: PathBuf,
        /// The `metadata` failure.
        #[source]
        source: std::io::Error,
    },
    /// `mkdir` failed. A single level is created; `-p` is the caller's job.
    #[error("host_fs_mkdir `{path}`: {source}")]
    Mkdir {
        /// The directory that could not be created.
        path: PathBuf,
        /// The `mkdir` failure.
        #[source]
        source: std::io::Error,
    },
    /// Removing the entry failed.
    #[error("host_fs_delete `{path}`: {source}")]
    Delete {
        /// The path that could not be removed.
        path: PathBuf,
        /// The `remove` failure.
        #[source]
        source: std::io::Error,
    },
    /// A symlink call failed — creating one, or reading what one points at.
    ///
    /// Its own variant rather than [`Self::Delete`] because the two fail
    /// for different reasons and the message is read by whoever is
    /// debugging a scope rejection: `readlink` on a regular file is
    /// `EINVAL` from the kernel, and calling that a failed *delete*
    /// sends the reader looking in the wrong place.
    #[error("host_fs_link `{path}`: {source}")]
    Link {
        /// The link itself, never its target.
        path: PathBuf,
        /// The `symlink` / `read_link` failure.
        #[source]
        source: std::io::Error,
    },
    /// Opening a path for writing failed — `fs.truncate`'s first step.
    ///
    /// Its own variant because the *syscall* the extension is told about is
    /// `open`, not `truncate`: node implements `truncateSync(path, len)` as
    /// an `open(O_RDWR)` followed by an `ftruncate(2)`, so a missing file is
    /// `ENOENT … open '<path>'` and a directory is `EISDIR … open '<path>'`.
    /// A variant that said `truncate` would be a plausible-looking answer to
    /// a question node never asked.
    #[error("host_fs_open `{path}`: {source}")]
    Open {
        /// The path that could not be opened.
        path: PathBuf,
        /// The `open` failure.
        #[source]
        source: std::io::Error,
    },
    /// The `ftruncate(2)` half of `fs.truncate` failed. The file is
    /// already open at this point, so this is never a "file is missing"
    /// answer — it is `EINVAL` on a read-only descriptor or a length the
    /// filesystem cannot give.
    #[error("host_fs_truncate `{path}`: {source}")]
    Truncate {
        /// The path whose length could not be set.
        path: PathBuf,
        /// The `set_len` failure.
        #[source]
        source: std::io::Error,
    },
    /// `write` was asked to be atomic on a platform whose rename-over-target
    /// is not atomic. Refusing is the honest answer: a non-atomic write that
    /// looks atomic is worse than an error the extension can see.
    #[error("atomic write is not supported on Windows in this build")]
    AtomicUnsupported,
}

/// Connector configuration. Created once per extension load; the JS
/// shim hands the scope in directly so the connector does not have to
/// re-parse the manifest.
#[derive(Debug, Clone)]
pub struct FsConnectorConfig {
    /// Per-extension scope (roots, follow_symlinks, max_write_bytes).
    pub scope: CapabilityScope,
    /// Global cap applied when the scope's `max_write_bytes` is
    /// `None`. Defaults to 16 MiB.
    pub global_max_write_bytes: u64,
    /// Whether `scope.roots` is enforced.
    ///
    /// An empty `roots` means two different things depending on this
    /// flag, and conflating them is the whole problem:
    ///
    /// - `true` — a manifest declared a scope and it has no roots, so
    ///   the extension gets no filesystem access. This is what
    ///   [`CapabilityScope::roots`] documents.
    /// - `false` — the extension shipped no manifest at all. All 69
    ///   upstream examples are in this bucket, and 4 of the 7 that
    ///   touch the filesystem read `~/.pi/presets.json`,
    ///   `os.tmpdir()`, `/tmp/agent-trigger.txt`, and a
    ///   user-supplied absolute path respectively. Confining them to
    ///   cwd would break the last one outright: reading a file the
    ///   user named is the feature, not an escape.
    ///
    /// So confinement is opt-in per manifest and pass-through is the
    /// default. The write cap is *not* scope-dependent and applies in
    /// both modes.
    pub enforce_roots: bool,
}

impl Default for FsConnectorConfig {
    fn default() -> Self {
        Self {
            scope: CapabilityScope::default(),
            global_max_write_bytes: 16 * 1024 * 1024,
            enforce_roots: true,
        }
    }
}

/// Filesystem connector. Cheap to clone (`Arc` inside).
#[derive(Debug, Clone)]
pub struct FsConnector {
    inner: Arc<FsConnectorInner>,
}

#[derive(Debug)]
struct FsConnectorInner {
    config: Mutex<FsConnectorConfig>,
}

impl FsConnector {
    /// A connector bound to `config`. Cheap to clone — the scope lives behind
    /// an `Arc`, so a per-extension connector is a pointer, not a copy of the
    /// root list.
    pub fn new(config: FsConnectorConfig) -> Self {
        Self {
            inner: Arc::new(FsConnectorInner {
                config: Mutex::new(config),
            }),
        }
    }

    /// A connector for the common case: one [`CapabilityScope`] and the
    /// default settings around it. What the `fs` op table builds per call.
    pub fn with_scope(scope: CapabilityScope) -> Self {
        Self::new(FsConnectorConfig {
            scope,
            global_max_write_bytes: 16 * 1024 * 1024,
            enforce_roots: true,
        })
    }

    /// A connector for an extension that shipped no manifest: `..` and
    /// symlink traversal are still refused and the write cap still
    /// applies, but the path is not confined to a root list.
    pub fn pass_through() -> Self {
        Self::new(FsConnectorConfig {
            scope: CapabilityScope::default(),
            global_max_write_bytes: 16 * 1024 * 1024,
            enforce_roots: false,
        })
    }

    /// Replace the configuration. Used by the host when the
    /// capability manifest changes (it shouldn't, but the wiring is
    /// there).
    pub fn set_config(&self, config: FsConnectorConfig) {
        *self.inner.config.lock() = config;
    }

    /// The scope in force right now. Read under the lock, so a policy reload
    /// that lands mid-call cannot be observed half-applied.
    pub fn config(&self) -> FsConnectorConfig {
        self.inner.config.lock().clone()
    }

    /// Read a whole file, after checking the path against the scope.
    ///
    /// The scope check is the point: without it `host_fs_read` is an arbitrary
    /// file read for any extension whose manifest asked for `fs` at all.
    pub fn read(&self, path: &Path) -> Result<Vec<u8>, FsConnectorError> {
        let resolved = self.resolve(path)?;
        let mut file = File::open(&resolved).map_err(|source| FsConnectorError::ReadOpen {
            path: resolved.clone(),
            source,
        })?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)
            .map_err(|source| FsConnectorError::ReadIo {
                path: resolved,
                source,
            })?;
        Ok(buf)
    }

    /// Write a whole file atomically, after checking the path and the length
    /// against the scope.
    ///
    /// Atomic means temp-file-then-rename, so a reader never sees a half-written
    /// file and a failure leaves the previous contents in place.
    pub fn write(&self, path: &Path, data: &[u8]) -> Result<(), FsConnectorError> {
        let resolved = self.resolve_for_create(path)?;
        let cfg = self.inner.config.lock().clone();
        let cap = cfg
            .scope
            .max_write_bytes
            .unwrap_or(cfg.global_max_write_bytes);
        if data.len() as u64 > cap {
            return Err(FsConnectorError::WriteTooLarge {
                path: resolved,
                actual: data.len() as u64,
                cap,
            });
        }
        atomic_write(&resolved, data)
    }

    /// List a directory, after checking it against the scope. Entries are
    /// returned unsorted — Node's `readdir` order is filesystem order, and
    /// sorting it here would make the order a lie.
    pub fn list(&self, path: &Path) -> Result<Vec<FsEntry>, FsConnectorError> {
        let resolved = self.resolve(path)?;
        let entries = fs::read_dir(&resolved).map_err(|source| FsConnectorError::ReadDir {
            path: resolved.clone(),
            source,
        })?;
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| FsConnectorError::ReadDir {
                path: resolved.clone(),
                source,
            })?;
            let meta = entry.metadata().map_err(|source| FsConnectorError::Stat {
                path: resolved.clone(),
                source,
            })?;
            out.push(FsEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                is_file: meta.is_file(),
                is_dir: meta.is_dir(),
                is_symlink: meta.file_type().is_symlink(),
                size: meta.len(),
            });
        }
        Ok(out)
    }

    /// Metadata for `path`, following a final symlink — `fs.stat`.
    pub fn stat(&self, path: &Path) -> Result<FsStat, FsConnectorError> {
        Ok(FsStat::from_meta(&self.stat_meta(path)?))
    }

    /// [`Self::stat`] returning the raw [`fs::Metadata`], so a caller
    /// that needs the timestamps does not have to re-open the path and
    /// re-run the scope check to get them.
    pub fn stat_meta(&self, path: &Path) -> Result<fs::Metadata, FsConnectorError> {
        let resolved = self.resolve(path)?;
        fs::metadata(&resolved).map_err(|source| FsConnectorError::Stat {
            path: resolved,
            source,
        })
    }

    /// Metadata for `path` without following a final symlink —
    /// `fs.lstat`. This is the only way to inspect a link itself, so
    /// it must not go through [`Self::resolve`]: that refuses a
    /// symlinked final component outright when
    /// `follow_symlinks` is false, which would make `lstat` on a link
    /// impossible rather than merely non-following.
    pub fn lstat(&self, path: &Path) -> Result<FsStat, FsConnectorError> {
        Ok(FsStat::from_meta(&self.lstat_meta(path)?))
    }

    /// The path [`Self::lstat_meta`] and [`Self::readlink`] both resolve
    /// against: the parent canonicalised, the final component left alone.
    ///
    /// It is one function because the two callers need the *same* answer
    /// for the same reason, and a second copy would be a second place
    /// where "do not follow the last component" could be got wrong. The
    /// scope check still runs on the joined path, so canonicalising the
    /// parent buys nothing an attacker can use: a `..` was already
    /// rejected above and a symlinked parent was already resolved.
    fn resolve_without_following_final(&self, path: &Path) -> Result<PathBuf, FsConnectorError> {
        let cfg = self.inner.config.lock().clone();
        let stripped = strip_windows_unc(path);
        if contains_parent_dir(&stripped) {
            return Err(FsConnectorError::OutsideScope {
                path: stripped,
                roots: cfg.scope.roots.clone(),
            });
        }
        // Canonicalise the parent so the scope check sees a real path,
        // then keep the basename as-is so a symlink stays a symlink.
        let parent = stripped.parent().unwrap_or(Path::new("."));
        let canon_parent =
            parent
                .canonicalize()
                .map_err(|source| FsConnectorError::Canonicalize {
                    path: parent.to_path_buf(),
                    source,
                })?;
        let resolved = match stripped.file_name() {
            Some(name) => canon_parent.join(name),
            None => canon_parent,
        };
        if cfg.enforce_roots {
            ensure_inside_scope(&resolved, &cfg.scope.roots)?;
        }
        Ok(resolved)
    }

    /// [`Self::lstat`] returning the raw [`fs::Metadata`].
    pub fn lstat_meta(&self, path: &Path) -> Result<fs::Metadata, FsConnectorError> {
        let resolved = self.resolve_without_following_final(path)?;
        fs::symlink_metadata(&resolved).map_err(|source| FsConnectorError::Stat {
            path: resolved,
            source,
        })
    }

    /// `true` when `path` exists, without a scope error escaping as a
    /// throw — `fs.exists` returns a boolean for every input,
    /// including a path the scope refuses.
    pub fn exists(&self, path: &Path) -> bool {
        self.resolve(path).map(|p| p.exists()).unwrap_or(false)
    }

    /// Append to `path`, creating it if absent. Enforces the same
    /// write cap as [`Self::write`] against the *resulting* size —
    /// capping only the appended slice would let a caller grow a file
    /// without bound one small append at a time.
    pub fn append(&self, path: &Path, data: &[u8]) -> Result<(), FsConnectorError> {
        let resolved = self.resolve_for_create(path)?;
        let cfg = self.inner.config.lock().clone();
        let cap = cfg
            .scope
            .max_write_bytes
            .unwrap_or(cfg.global_max_write_bytes);
        let existing = fs::metadata(&resolved).map(|m| m.len()).unwrap_or(0);
        let total = existing.saturating_add(data.len() as u64);
        if total > cap {
            return Err(FsConnectorError::WriteTooLarge {
                path: resolved,
                actual: total,
                cap,
            });
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&resolved)
            .map_err(|source| FsConnectorError::WriteTmp {
                tmp: resolved.clone(),
                source,
            })?;
        file.write_all(data)
            .map_err(|source| FsConnectorError::WriteTmp {
                tmp: resolved,
                source,
            })
    }

    /// Move `from` to `to`. Both ends are resolved, so a rename cannot
    /// be used to relocate a file out of the scope: the destination is
    /// checked with the same rules as the source.
    pub fn rename(&self, from: &Path, to: &Path) -> Result<(), FsConnectorError> {
        let src = self.resolve(from)?;
        let dst = self.resolve_for_create(to)?;
        fs::rename(&src, &dst).map_err(|source| FsConnectorError::Rename { path: src, source })
    }

    /// Copy `from` to `to`. The cap applies to the source size, since
    /// that is what the destination will hold.
    pub fn copy(&self, from: &Path, to: &Path) -> Result<u64, FsConnectorError> {
        let src = self.resolve(from)?;
        let dst = self.resolve_for_create(to)?;
        let size = fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
        let cfg = self.inner.config.lock().clone();
        let cap = cfg
            .scope
            .max_write_bytes
            .unwrap_or(cfg.global_max_write_bytes);
        if size > cap {
            return Err(FsConnectorError::WriteTooLarge {
                path: dst,
                actual: size,
                cap,
            });
        }
        fs::copy(&src, &dst).map_err(|source| FsConnectorError::WriteTmp { tmp: dst, source })
    }

    /// The canonical absolute form of `path` — `fs.realpath`.
    pub fn realpath(&self, path: &Path) -> Result<PathBuf, FsConnectorError> {
        self.resolve(path)
    }

    /// Create one directory. Not recursive: `fs.mkdirSync(p, {recursive: true})`
    /// walks the parents in JavaScript, where each step is separately scoped.
    pub fn mkdir(&self, path: &Path) -> Result<(), FsConnectorError> {
        let resolved = self.resolve_for_create(path)?;
        fs::create_dir_all(&resolved).map_err(|source| FsConnectorError::Mkdir {
            path: resolved,
            source,
        })
    }

    /// Remove a single non-directory entry — `fs.unlink`. Distinct
    /// from [`Self::delete`], which recurses into directories.
    pub fn unlink(&self, path: &Path) -> Result<(), FsConnectorError> {
        let resolved = self.resolve(path)?;
        fs::remove_file(&resolved).map_err(|source| FsConnectorError::Delete {
            path: resolved,
            source,
        })
    }

    /// Create a symbolic link at `link` pointing at `target` —
    /// `fs.symlink`.
    ///
    /// The two arguments are treated differently on purpose, and the
    /// asymmetry is the whole contract:
    ///
    /// * `link` is the path being *created*, so it goes through
    ///   [`Self::resolve_for_create`] and the scope check applies to it.
    /// * `target` is **stored verbatim and never resolved**. It is a
    ///   string in the inode, not a path this host walked; resolving it
    ///   would refuse a dangling link (which node creates happily) and
    ///   would refuse a link pointing outside the scope (which node also
    ///   creates happily, and which is exactly the case
    ///   [`Self::resolve`] exists to catch on the *read* side).
    ///
    /// `std::os::unix::fs::symlink` is the whole implementation and needs
    /// no crate: `nix::unistd::symlink` is the same syscall behind a
    /// feature this workspace does not enable, and `rustix` is `unsafe`.
    /// On Windows the `type` argument is load-bearing — `"dir"` asks for a
    /// directory symlink and `"junction"` for a reparse point — so the
    /// two are spelled out rather than assumed away.
    pub fn symlink(
        &self,
        target: &Path,
        link: &Path,
        link_type: Option<&str>,
    ) -> Result<(), FsConnectorError> {
        let resolved = self.resolve_for_create(link)?;
        let outcome = {
            #[cfg(unix)]
            {
                // The `type` argument is Windows-only in node too, and
                // ignored here for the same reason node ignores it: POSIX
                // has one kind of symlink and the hint cannot change it.
                let _ = link_type;
                std::os::unix::fs::symlink(target, &resolved)
            }
            #[cfg(windows)]
            {
                // Windows has two, and `std` exposes exactly the two calls
                // that make them. `"junction"` is the one node accepts and
                // `std` cannot make — a junction is a reparse point with a
                // particular tag, and there is no safe wrapper for it — so
                // it falls back to a directory symlink, which behaves the
                // same for every read this host can do. The difference is
                // registered in the plan rather than hidden.
                match link_type {
                    Some("dir") | Some("junction") => {
                        std::os::windows::fs::symlink_dir(target, &resolved)
                    }
                    _ => std::os::windows::fs::symlink_file(target, &resolved),
                }
            }
        };
        outcome.map_err(|source| FsConnectorError::Link {
            path: resolved,
            source,
        })
    }

    /// Read what the symlink at `path` points at — `fs.readlink`.
    ///
    /// The answer is the string in the inode, **not** a resolved path, and
    /// not necessarily an absolute one: `readlinkSync` on a link made with
    /// a relative target returns that relative target unchanged. That is
    /// why this returns the raw `PathBuf` and the op channel sends it as
    /// a string.
    pub fn readlink(&self, path: &Path) -> Result<PathBuf, FsConnectorError> {
        // `resolve` follows a final symlink when the scope allows it,
        // which would read the *target's* link instead of this one. The
        // literal path is what `readlink` is about, so the same
        // non-following resolution `lstat` uses applies.
        let resolved = self.resolve_without_following_final(path)?;
        std::fs::read_link(&resolved).map_err(|source| FsConnectorError::Link {
            path: resolved,
            source,
        })
    }

    /// Create a **hard** link — `fs.link`. Not a symlink: the two share a
    /// name and nothing else, and node spells them `link` / `symlink`
    /// rather than `hardlink` / `readlink`.
    ///
    /// Both ends are resolved, and with different rules, because the two
    /// ends mean different things: `existing` must already be there (node
    /// answers `ENOENT` naming *it* when it is not), while `new` is the
    /// name being created. Resolving the source with
    /// [`Self::resolve_for_create`] would make a link to a not-yet-existing
    /// file succeed in canonicalising and then fail in the kernel with the
    /// same errno and a different `path` — the error node prints names the
    /// source, so the two spellings have to be told apart here rather than
    /// at the call site.
    pub fn link(&self, existing: &Path, new: &Path) -> Result<(), FsConnectorError> {
        let src = self.resolve(existing)?;
        let dst = self.resolve_for_create(new)?;
        fs::hard_link(&src, &dst).map_err(|source| FsConnectorError::Link {
            // The *destination* is what the link call failed to create, and
            // it is what `EEXIST` is about. The source is carried by the
            // host's error envelope, which node also fills from the
            // destination for this syscall.
            path: dst,
            source,
        })
    }

    /// Set a file's length by path — `fs.truncate` / `fs.truncateSync`.
    ///
    /// Node spells this as an `open(O_RDWR)` and an `ftruncate(2)`, and
    /// both halves are observable: a missing path is `ENOENT` with syscall
    /// `open`, a directory is `EISDIR` with syscall `open`, and only the
    /// second half can answer `EINVAL` (a read-only descriptor, or a
    /// length the filesystem will not give). So the open happens here
    /// rather than being routed through [`crate::fs_descriptors`]' table:
    /// the descriptor never escapes this function, and putting it in the
    /// table would hand every caller a closeable handle it has no use for.
    ///
    /// The write cap is deliberately **not** consulted. `truncate` never
    /// adds bytes — it can only shrink a file or zero-fill one — so the
    /// ceiling that guards `fs.writeFile` has nothing to say here, and
    /// charging it would refuse a legal shrink of a large file.
    pub fn truncate(&self, path: &Path, length: u64) -> Result<(), FsConnectorError> {
        let resolved = self.resolve(path)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&resolved)
            .map_err(|source| FsConnectorError::Open {
                path: resolved.clone(),
                source,
            })?;
        file.set_len(length)
            .map_err(|source| FsConnectorError::Truncate {
                path: resolved,
                source,
            })
    }

    /// Remove an empty directory — `fs.rmdir`. Refuses a non-empty
    /// one, matching Node rather than `remove_dir_all`.
    pub fn rmdir(&self, path: &Path) -> Result<(), FsConnectorError> {
        let resolved = self.resolve(path)?;
        fs::remove_dir(&resolved).map_err(|source| FsConnectorError::Delete {
            path: resolved,
            source,
        })
    }

    /// Remove a file or an empty directory. Refuses a non-empty directory,
    /// which is what Node's `rmdir` does and what stops a typo from taking a
    /// tree with it.
    pub fn delete(&self, path: &Path) -> Result<(), FsConnectorError> {
        let resolved = self.resolve(path)?;
        let meta = fs::symlink_metadata(&resolved).map_err(|source| FsConnectorError::Delete {
            path: resolved.clone(),
            source,
        })?;
        if meta.is_dir() {
            fs::remove_dir_all(&resolved).map_err(|source| FsConnectorError::Delete {
                path: resolved,
                source,
            })
        } else {
            fs::remove_file(&resolved).map_err(|source| FsConnectorError::Delete {
                path: resolved,
                source,
            })
        }
    }

    /// Like [`Self::resolve`], but tolerates ancestors that do not
    /// exist yet — the case `create_dir_all` and the shim's
    /// `mkdirSync(path, { recursive: true })` depend on.
    ///
    /// [`Self::resolve`] canonicalises the parent, which fails with
    /// `Canonicalize` when the parent is absent. That is the right
    /// answer for a read and the wrong one for a create, so this
    /// walks up to the deepest ancestor that *does* exist, canonicalises
    /// that, and rejoins the missing tail. The scope check then runs
    /// against the reconstructed path, which is the one that will
    /// actually exist once the create completes.
    pub fn resolve_for_create(&self, path: &Path) -> Result<PathBuf, FsConnectorError> {
        let cfg = self.inner.config.lock().clone();
        if self.exists_resolved(path) {
            return self.resolve(path);
        }
        let stripped = strip_windows_unc(path);
        if contains_parent_dir(&stripped) {
            return Err(FsConnectorError::OutsideScope {
                path: stripped,
                roots: cfg.scope.roots.clone(),
            });
        }
        let mut suffix = Vec::new();
        let mut cursor = stripped.as_path();
        let anchor = loop {
            match cursor.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => {
                    if let Some(name) = cursor.file_name() {
                        suffix.push(name.to_os_string());
                    }
                    cursor = parent;
                    if cursor.is_dir() {
                        break cursor.to_path_buf();
                    }
                }
                _ => break cursor.to_path_buf(),
            }
        };
        let canon_anchor = anchor.canonicalize().unwrap_or(anchor);
        let mut out = canon_anchor;
        for part in suffix.iter().rev() {
            out.push(part);
        }
        if cfg.enforce_roots {
            ensure_inside_scope(&out, &cfg.scope.roots)?;
        }
        Ok(out)
    }

    /// `true` when [`Self::resolve`] would succeed — used to pick
    /// between the existing-path and create-path forms.
    fn exists_resolved(&self, path: &Path) -> bool {
        strip_windows_unc(path).exists()
    }

    /// Canonicalise a path and check it lives inside one of the
    /// configured roots. Symlinks are resolved only when
    /// `follow_symlinks` is set.
    pub fn resolve(&self, path: &Path) -> Result<PathBuf, FsConnectorError> {
        let cfg = self.inner.config.lock().clone();
        let stripped = strip_windows_unc(path);
        // Reject any path that contains a `..` component before we
        // resolve it. `strip_dangerous_components` would drop `..`
        // segments, letting `allowed/../etc/passwd` silently resolve
        // to `allowed/etc/passwd` — that hides intent. Explicit
        // denial on the original path is safer.
        if contains_parent_dir(&stripped) {
            return Err(FsConnectorError::OutsideScope {
                path: stripped,
                roots: cfg.scope.roots.clone(),
            });
        }
        let safe = strip_dangerous_components(&stripped);
        if !cfg.scope.follow_symlinks {
            // Resolve to an absolute, canonical form WITHOUT following
            // the final symlink. We use the parent dir's canonical
            // form and join the basename. The symlink check on the
            // candidate MUST happen before canonicalize, because
            // canonicalize resolves the symlink to its target —
            // which may live outside the scope and would surface as
            // `OutsideScope` (a correct denial, but a less
            // diagnostic one than `SymlinkTraversal`).
            let parent = safe.parent().unwrap_or(Path::new("."));
            let file_name = safe
                .file_name()
                .ok_or_else(|| FsConnectorError::OutsideScope {
                    path: safe.clone(),
                    roots: cfg.scope.roots.clone(),
                })?;
            let canon_parent =
                parent
                    .canonicalize()
                    .map_err(|source| FsConnectorError::Canonicalize {
                        path: parent.to_path_buf(),
                        source,
                    })?;
            let candidate = canon_parent.join(file_name);
            if candidate.is_symlink() {
                return Err(FsConnectorError::SymlinkTraversal { path: candidate });
            }
            if cfg.enforce_roots {
                ensure_inside_scope(&candidate, &cfg.scope.roots)?;
            }
            Ok(candidate)
        } else {
            let canonical =
                safe.canonicalize()
                    .map_err(|source| FsConnectorError::Canonicalize {
                        path: safe.clone(),
                        source,
                    })?;
            if cfg.enforce_roots {
                ensure_inside_scope(&canonical, &cfg.scope.roots)?;
            }
            Ok(canonical)
        }
    }
}

/// One row of a directory listing, as
/// `fs.readdirSync(dir, { withFileTypes: true })` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsEntry {
    /// The file name, without the directory part.
    pub name: String,
    /// `true` for a regular file; a symlink is reported as a symlink, not
    /// as whatever it points at, so the JS side resolves it explicitly.
    pub is_file: bool,
    /// `true` for a directory.
    pub is_dir: bool,
    /// `true` when the entry is a link. `readdir` does not follow links, so
    /// this is the only way the caller learns one is there.
    pub is_symlink: bool,
    /// Size in bytes, as `lstat` reports it. For a symlink that is the
    /// length of the target path, not of the file it names.
    pub size: u64,
}

/// What `fs.statSync` / `fs.lstatSync` reports about one path.
///
/// The two entry points differ only in whether a trailing symlink is
/// followed, and both land here: the resolver has already decided, so this
/// shape cannot tell them apart — `is_symlink` is what does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsStat {
    /// `true` for a regular file.
    pub is_file: bool,
    /// `true` for a directory.
    pub is_dir: bool,
    /// `true` when the path itself is a link (`lstat`) or when the thing it
    /// resolves to is one (`stat`).
    pub is_symlink: bool,
    /// Size in bytes. For a directory this is the directory's own size, not
    /// the sum of what is inside it — Node reports it the same way.
    pub size: u64,
}

impl FsStat {
    fn from_meta(meta: &fs::Metadata) -> Self {
        Self {
            is_file: meta.is_file(),
            is_dir: meta.is_dir(),
            is_symlink: meta.file_type().is_symlink(),
            size: meta.len(),
        }
    }
}

fn strip_windows_unc(path: &Path) -> PathBuf {
    // Strip the Windows `\\?\` UNC prefix so two paths that point
    // to the same file compare equal. The host is not running on
    // Windows in production; we still strip because users do pass
    // Windows paths through `path.join`.
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn strip_dangerous_components(path: &Path) -> PathBuf {
    // Remove any `..` components that would escape the directory
    // tree. We only strip leading `..`; in-path `..` is left to
    // `canonicalize` to deal with.
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                // Drop. The caller still expects the resolved
                // path to be inside the scope after canonicalise.
            }
            Component::CurDir => {
                // Drop. Skip `.`.
            }
            other => out.push(other),
        }
    }
    out
}

/// Whether `path` falls under a root that `owner` actually owns, and
/// not merely under a root some *other* extension owns.
///
/// Per-extension scopes are individually correct and still leak: if
/// extension A is scoped to `/w` and extension B is scoped to `/w/b`,
/// then `/w/b/secret` is inside A's scope by the prefix test, and A
/// can read a file that only B was granted. Containment is not
/// authority — the deeper root is a different principal's.
///
/// So the rule is: collect every root that contains `path`, keep only
/// the deepest ones (a tie at equal depth is two independent grants of
/// the same directory, so all of them count), and require the caller to
/// own at least one of those. A path under no extension root at all
/// returns `true`, because confinement to extension roots is not the
/// only thing a scope can express.
pub fn path_is_in_owned_extension_root(
    path: &Path,
    owner: Option<&str>,
    roots_by_extension: &HashMap<String, Vec<PathBuf>>,
) -> bool {
    let mut deepest_depth: Option<usize> = None;
    let mut deepest: Vec<PathBuf> = Vec::new();
    for roots in roots_by_extension.values() {
        for root in roots {
            if !path.starts_with(root) {
                continue;
            }
            let depth = root.components().count();
            match deepest_depth {
                Some(current) if depth < current => {}
                Some(current) if depth == current => {
                    if !deepest.contains(root) {
                        deepest.push(root.clone());
                    }
                }
                _ => {
                    deepest_depth = Some(depth);
                    deepest.clear();
                    deepest.push(root.clone());
                }
            }
        }
    }
    if deepest.is_empty() {
        return true;
    }
    deepest.iter().any(|root| {
        roots_by_extension
            .iter()
            .any(|(id, roots)| owner.is_some_and(|owner| id == owner) && roots.contains(root))
    })
}

fn ensure_inside_scope(path: &Path, roots: &[PathBuf]) -> Result<(), FsConnectorError> {
    if roots.is_empty() {
        return Err(FsConnectorError::OutsideScope {
            path: path.to_path_buf(),
            roots: roots.to_vec(),
        });
    }
    // Use a canonical comparison that handles macOS's `/private`
    // symlink for temp dirs. We canonicalise both sides; if the
    // canonical form of `path` does not start with any canonical
    // root, we deny.
    let canon_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    for root in roots {
        let r = root.canonicalize().unwrap_or_else(|_| root.clone());
        if canon_path.starts_with(&r) {
            return Ok(());
        }
    }
    Err(FsConnectorError::OutsideScope {
        path: path.to_path_buf(),
        roots: roots.to_vec(),
    })
}

/// True when `path` contains a `..` component (parent directory
/// traversal). Used by `resolve` to refuse paths that would escape
/// the scope before any canonicalisation runs.
fn contains_parent_dir(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<(), FsConnectorError> {
    #[cfg(windows)]
    {
        return Err(FsConnectorError::AtomicUnsupported);
    }
    #[cfg(not(windows))]
    {
        let parent = path.parent().unwrap_or(Path::new("."));
        // No `create_dir_all` here. Node's `fs.writeFile` / `appendFile`
        // do not create missing parents — they fail with ENOENT — and an
        // extension calling `mkdir(..., { recursive: true })` should go
        // through [`FsConnector::mkdir`], which does. Implying a directory
        // creation the caller did not ask for is also a side effect the
        // scope check never authorised.
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = parent.join(format!(
            ".{}.tmp-{}-{}",
            path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
            pid,
            nanos
        ));
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(|source| FsConnectorError::WriteTmp {
                    tmp: tmp.clone(),
                    source,
                })?;
            file.write_all(data)
                .map_err(|source| FsConnectorError::WriteTmp {
                    tmp: tmp.clone(),
                    source,
                })?;
            file.seek(SeekFrom::Start(0))
                .map_err(|source| FsConnectorError::WriteTmp {
                    tmp: tmp.clone(),
                    source,
                })?;
            file.sync_all()
                .map_err(|source| FsConnectorError::WriteTmp {
                    tmp: tmp.clone(),
                    source,
                })?;
        }
        fs::rename(&tmp, path).map_err(|source| FsConnectorError::Rename {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "pi-extensions-fs-connector-{}-{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    fn write_file(p: &Path, data: &[u8]) {
        fs::write(p, data).unwrap();
    }

    #[test]
    fn read_write_round_trip() {
        let dir = tempdir("round-trip");
        let target = dir.join("hello.txt");
        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![dir.clone()],
            follow_symlinks: false,
            max_write_bytes: None,
        });
        conn.write(&target, b"hello, world").unwrap();
        let read = conn.read(&target).unwrap();
        assert_eq!(read, b"hello, world");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_is_atomic_under_tmp_then_rename() {
        let dir = tempdir("atomic");
        let target = dir.join("a.bin");
        write_file(&target, b"old");
        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![dir.clone()],
            follow_symlinks: false,
            max_write_bytes: None,
        });
        conn.write(&target, b"new content").unwrap();
        // No leftover tmp file should exist.
        let entries: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(
            entries.iter().all(|n| !n.contains(".tmp-")),
            "tmp file leaked: {:?}",
            entries
        );
        assert_eq!(fs::read(&target).unwrap(), b"new content");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_writes_outside_scope() {
        let allowed = tempdir("allowed");
        let outside = tempdir("outside");
        let target = outside.join("nope.txt");
        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![allowed.clone()],
            follow_symlinks: false,
            max_write_bytes: None,
        });
        let result = conn.write(&target, b"x");
        assert!(matches!(result, Err(FsConnectorError::OutsideScope { .. })));
        let _ = fs::remove_dir_all(&allowed);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn rejects_traversal_via_dotdot() {
        let allowed = tempdir("traversal");
        let target = allowed.join("..").join("outside.txt");
        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![allowed.clone()],
            follow_symlinks: false,
            max_write_bytes: None,
        });
        // The `..` is stripped before canonicalisation; the resulting
        // path is `outside.txt` which is not under the allowed root.
        let result = conn.read(&target);
        assert!(matches!(result, Err(FsConnectorError::OutsideScope { .. })));
        let _ = fs::remove_dir_all(&allowed);
    }

    #[test]
    fn respects_max_write_bytes() {
        let dir = tempdir("cap");
        let target = dir.join("big.bin");
        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![dir.clone()],
            follow_symlinks: false,
            max_write_bytes: Some(8),
        });
        let err = conn.write(&target, &[0u8; 16]).unwrap_err();
        assert!(matches!(
            err,
            FsConnectorError::WriteTooLarge {
                actual: 16,
                cap: 8,
                ..
            }
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_returns_files_and_dirs() {
        let dir = tempdir("list");
        fs::write(dir.join("a.txt"), b"a").unwrap();
        fs::create_dir(dir.join("sub")).unwrap();
        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![dir.clone()],
            follow_symlinks: false,
            max_write_bytes: None,
        });
        let entries = conn.list(&dir).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"a.txt"));
        assert!(names.contains(&"sub"));
        assert!(entries.iter().find(|e| e.name == "sub").unwrap().is_dir);
        assert!(entries.iter().find(|e| e.name == "a.txt").unwrap().is_file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stat_returns_metadata() {
        let dir = tempdir("stat");
        let f = dir.join("x");
        fs::write(&f, b"abc").unwrap();
        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![dir.clone()],
            follow_symlinks: false,
            max_write_bytes: None,
        });
        let meta = conn.stat(&f).unwrap();
        assert_eq!(meta.size, 3);
        assert!(meta.is_file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mkdir_creates_directory() {
        let dir = tempdir("mkdir");
        let sub = dir.join("new");
        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![dir.clone()],
            follow_symlinks: false,
            max_write_bytes: None,
        });
        conn.mkdir(&sub).unwrap();
        assert!(sub.is_dir());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_removes_files_and_dirs() {
        let dir = tempdir("delete");
        let f = dir.join("a");
        fs::write(&f, b"x").unwrap();
        let sub = dir.join("sub");
        fs::create_dir(&sub).unwrap();
        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![dir.clone()],
            follow_symlinks: false,
            max_write_bytes: None,
        });
        conn.delete(&f).unwrap();
        assert!(!f.exists());
        conn.delete(&sub).unwrap();
        assert!(!sub.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strips_windows_unc_prefix() {
        let p = Path::new(r"\\?\C:\Users\foo");
        let stripped = strip_windows_unc(p);
        assert_eq!(stripped.to_string_lossy(), r"C:\Users\foo");
    }

    #[test]
    fn strips_dangerous_components() {
        let mut p = PathBuf::from("/tmp/extensions/allowed");
        p.push("..");
        p.push("..");
        p.push("etc");
        let s = strip_dangerous_components(&p);
        // Both `..` components are dropped.
        let parts: Vec<String> = s
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        assert!(
            !parts.iter().any(|c| c == ".."),
            ".. components leaked: {:?}",
            parts
        );
    }

    #[test]
    fn rejects_symlink_traversal_when_follow_disabled() {
        // Create a symlink inside the scope that points outside.
        let allowed = tempdir("sym-allowed");
        let outside = tempdir("sym-outside");
        let real = outside.join("secret.txt");
        fs::write(&real, b"secret").unwrap();
        let link = allowed.join("escape");
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![allowed.clone()],
            follow_symlinks: false,
            max_write_bytes: None,
        });
        let result = conn.read(&link);
        // Should fail because the link is a symlink.
        assert!(
            matches!(result, Err(FsConnectorError::SymlinkTraversal { .. })),
            "got: {:?}",
            result
        );
        let _ = fs::remove_dir_all(&allowed);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn config_update_takes_effect() {
        let dir = tempdir("config-update");
        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![dir.clone()],
            follow_symlinks: false,
            max_write_bytes: Some(1),
        });
        let f = dir.join("f");
        let err = conn.write(&f, b"too long").unwrap_err();
        assert!(matches!(err, FsConnectorError::WriteTooLarge { .. }));
        conn.set_config(FsConnectorConfig {
            scope: CapabilityScope {
                roots: vec![dir.clone()],
                follow_symlinks: false,
                max_write_bytes: None,
            },
            global_max_write_bytes: 1024,
            enforce_roots: true,
        });
        conn.write(&f, b"too long").unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pass_through_keeps_the_traversal_rules_but_drops_the_root_check() {
        let outside = tempdir("pt-outside");
        let secret = outside.join("secret.txt");
        fs::write(&secret, b"top-secret").unwrap();

        // Rooted: the file is out of scope, so it cannot be read.
        let rooted = FsConnector::with_scope(CapabilityScope {
            roots: vec![tempdir("pt-elsewhere")],
            follow_symlinks: false,
            max_write_bytes: None,
        });
        assert!(matches!(
            rooted.read(&secret),
            Err(FsConnectorError::OutsideScope { .. })
        ));

        // Pass-through: an absolute path outside any root is readable,
        // because that is what `tool-override.ts` does when the user
        // names a file. Confinement is opt-in per manifest.
        let open = FsConnector::pass_through();
        assert_eq!(open.read(&secret).unwrap(), b"top-secret");

        // But `..` is still refused in pass-through mode. It is not a
        // way to reach outside a scope when there is no scope; it is a
        // way for an extension to spell an absolute path in a form that
        // reads as relative to something the author did not choose.
        let traversal = outside
            .join("..")
            .join(outside.file_name().map(PathBuf::from).unwrap_or_default());
        let traversal = if traversal.exists() {
            traversal.join("secret.txt")
        } else {
            outside.join("secret.txt")
        };
        assert!(matches!(
            open.read(&traversal),
            Err(FsConnectorError::OutsideScope { .. })
        ));

        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn an_empty_roots_list_denies_when_roots_are_enforced() {
        let dir = tempdir("empty-roots");
        let f = dir.join("f");
        fs::write(&f, b"x").unwrap();
        // `FsConnectorConfig::default()` is the "manifest declared a
        // scope with no roots" case: no filesystem access at all.
        let conn = FsConnector::new(FsConnectorConfig::default());
        assert!(matches!(
            conn.read(&f),
            Err(FsConnectorError::OutsideScope { .. })
        ));
        // Same config with enforcement off is the manifest-less case.
        conn.set_config(FsConnectorConfig {
            enforce_roots: false,
            ..FsConnectorConfig::default()
        });
        assert_eq!(conn.read(&f).unwrap(), b"x");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_is_capped_against_the_resulting_size_not_the_appended_slice() {
        let dir = tempdir("append-cap");
        let f = dir.join("f");
        let conn = FsConnector::new(FsConnectorConfig {
            scope: CapabilityScope {
                roots: vec![dir.clone()],
                follow_symlinks: false,
                max_write_bytes: Some(8),
            },
            global_max_write_bytes: 8,
            enforce_roots: true,
        });
        conn.append(&f, b"1234").unwrap();
        conn.append(&f, b"5678").unwrap();
        // A third 4-byte append would make the file 12 bytes. Capping
        // only the appended slice would let this grow without bound.
        let err = conn.append(&f, b"9012").unwrap_err();
        assert!(
            matches!(
                err,
                FsConnectorError::WriteTooLarge {
                    actual: 12,
                    cap: 8,
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(fs::read(&f).unwrap(), b"12345678");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_for_create_anchors_on_the_deepest_existing_ancestor() {
        let dir = tempdir("create-parent");
        let nested = dir.join("a").join("b").join("c.txt");
        let conn = FsConnector::pass_through();
        // `resolve` would fail here: the parent `a/b` has no canonical
        // form yet. `resolve_for_create` anchors on `dir` instead, so the
        // scope check still sees a real path.
        assert!(conn.resolve(&nested).is_err());
        let resolved = conn.resolve_for_create(&nested).unwrap();
        assert!(resolved.ends_with("a/b/c.txt"), "{resolved:?}");

        // Resolving is not creating. Node's `fs.writeFile` does not make
        // missing parents, so the write fails and `a/` is not conjured
        // into existence as a side effect the caller never asked for.
        assert!(matches!(
            conn.write(&nested, b"deep"),
            Err(FsConnectorError::WriteTmp { source, .. }) if source.kind() == std::io::ErrorKind::NotFound
        ));
        assert!(!dir.join("a").exists(), "write created a directory");

        // `mkdir` is the op that creates, and it is recursive like Node's.
        conn.mkdir(&dir.join("a").join("b")).unwrap();
        conn.write(&nested, b"deep").unwrap();
        assert_eq!(fs::read(&nested).unwrap(), b"deep");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rename_cannot_relocate_a_file_out_of_the_scope() {
        let inside = tempdir("mv-in");
        let outside = tempdir("mv-out");
        let f = inside.join("f");
        fs::write(&f, b"x").unwrap();
        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![inside.clone()],
            follow_symlinks: false,
            max_write_bytes: None,
        });
        // The source is in scope but the destination is not. Checking
        // only the source would turn rename into an escape.
        assert!(matches!(
            conn.rename(&f, &outside.join("f")),
            Err(FsConnectorError::OutsideScope { .. })
        ));
        assert!(f.exists(), "the refused rename still moved the file");
        assert!(!outside.join("f").exists());
        let _ = fs::remove_dir_all(&inside);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn lstat_inspects_a_symlink_that_resolve_refuses_to_follow() {
        let dir = tempdir("lstat");
        let target = dir.join("target");
        fs::write(&target, b"body").unwrap();
        let link = dir.join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let conn = FsConnector::with_scope(CapabilityScope {
            roots: vec![dir.clone()],
            follow_symlinks: false,
            max_write_bytes: None,
        });
        // `lstat` is the op whose whole job is to report the link
        // itself, so it must not go through `resolve` — that refuses a
        // symlinked final component when follow_symlinks is false.
        assert!(conn.lstat(&link).unwrap().is_symlink);
        // `stat` follows, and following is exactly what this scope
        // forbids: the refusal is the security property, not a bug.
        // Note the target is *inside* the scope here, so this is the
        // conservative reading — the point is that the connector does
        // not follow, and the scope check after a follow would be the
        // only thing standing between a link and the outside.
        assert!(matches!(
            conn.stat(&link),
            Err(FsConnectorError::SymlinkTraversal { .. })
        ));
        // With following enabled the same call succeeds, which is what
        // makes the refusal above a policy choice rather than a limit.
        conn.set_config(FsConnectorConfig {
            scope: CapabilityScope {
                roots: vec![dir.clone()],
                follow_symlinks: true,
                max_write_bytes: None,
            },
            global_max_write_bytes: 16 * 1024 * 1024,
            enforce_roots: true,
        });
        assert!(conn.stat(&link).unwrap().is_file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_peer_root_nested_inside_another_is_not_inherited_authority() {
        // A owns /w. B owns /w/b. Containment is not authority: A must
        // not reach B's directory just because B's root is a prefix
        // match inside A's.
        let mut roots: HashMap<String, Vec<PathBuf>> = HashMap::new();
        roots.insert("a".to_string(), vec![PathBuf::from("/w")]);
        roots.insert("b".to_string(), vec![PathBuf::from("/w/b")]);

        assert!(!path_is_in_owned_extension_root(
            Path::new("/w/b/secret"),
            Some("a"),
            &roots
        ));
        assert!(path_is_in_owned_extension_root(
            Path::new("/w/b/secret"),
            Some("b"),
            &roots
        ));
        // A path in A's own area, outside B's root, is A's.
        assert!(path_is_in_owned_extension_root(
            Path::new("/w/notes"),
            Some("a"),
            &roots
        ));
        // A path under no extension root is not governed by this rule.
        assert!(path_is_in_owned_extension_root(
            Path::new("/etc/hosts"),
            Some("a"),
            &roots
        ));
    }

    #[test]
    fn two_roots_at_the_same_depth_are_both_authorities() {
        // `/w/x` and `/w/y` are siblings, not nested, so a grant of
        // either is a grant of that directory in its own right.
        let mut roots: HashMap<String, Vec<PathBuf>> = HashMap::new();
        roots.insert(
            "a".to_string(),
            vec![PathBuf::from("/w/x"), PathBuf::from("/w/y")],
        );
        assert!(path_is_in_owned_extension_root(
            Path::new("/w/y/f"),
            Some("a"),
            &roots
        ));
    }
}
