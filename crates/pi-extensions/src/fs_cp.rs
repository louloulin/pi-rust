//! `fs.cp` — the recursive copy, as a walk that owns nothing but the walk.
//!
//! # Why this is a module and not an op
//!
//! Every other `fs` member is one host call: an argument in, a value or an
//! error out. `fs.cp` is the only one that **invents a sequence of paths**
//! and asks a question about each of them, and that difference changes what
//! the code has to look like.
//!
//! The question is the caller's `filter(source, destination)` — a live
//! JavaScript predicate, which cannot cross the JSON op channel in either
//! direction. So the walk cannot be a `node_call` arm: an op returns once,
//! and this has to stop and ask between every entry.
//!
//! [`Filter`] is the seam. It is one method, and the walk calls it once per
//! entry. The caller supplies an implementation — [`crate::host`] has two,
//! one that calls the predicate synchronously and one that awaits it — and
//! this file learns nothing about `rquickjs`, about the host, or about
//! JavaScript. That is the whole point of putting it here rather than in
//! `host.rs`: the same seam is what a live `net.Socket` needs, and a
//! second module that has to invent its own would be the coupling this
//! file exists to avoid.
//!
//! # What the walk owns, and why each of the three is here
//!
//! **The traversal.** Depth-first, pre-order, in `readdir` order, and
//! **not** sorted. Node's order was measured on v24.16.0 and the sort
//! would change which entry a `filter` sees first, which is the one thing
//! a predicate is allowed to depend on. [`crate::fs_connector::FsConnector::list`]
//! already returns entries in filesystem order; this file must not reorder
//! them. (The `fs.readdir` *op* sorts, which is a registered divergence
//! for that one entry point and is not a licence to sort here.)
//!
//! **The scope check, per entry.** This is the reason `fs.cp` is in Rust
//! at all rather than a `walkdir` call or a crate. `fs.cp` is the only
//! `fs` member that builds a path the caller never wrote, and a library
//! that takes a bare root and recurses — `fs_extra` is the one that was
//! evaluated and rejected, see `docs/PLUGIN_ECOSYSTEM_LIB_MAP.md` §2.35 —
//! cannot run the connector's check on paths it invented. Every `source`
//! and every `destination` below goes through
//! [`crate::fs_connector::FsConnector`] on its way to a syscall.
//!
//! **The `force` / `errorOnExist` decision.** It is per destination and
//! needs the destination's *kind*, which is a `stat` — and putting that in
//! the fragment would mean a `stat` round-trip per entry over a channel
//! that is JSON.
//!
//! # Two things node does that look like bugs and are reproduced anyway
//!
//! **A symlink at the root is resolved; a symlink inside the tree is not.**
//! `cpSync(link, dst)` reads the link, decides directory-vs-file by
//! *following* it, and writes a link at `dst` whose target has been made
//! absolute. The same link one level down is copied as a link with no
//! resolution and no check that its target exists — a dangling link inside
//! a tree copies fine (measured). Two different rules for two positions,
//! and both are measured rather than inferred.
//!
//! **A symlink at the root whose target cannot be reached is `ENOENT`
//! naming the *source*.** Not the target: the envelope says
//! `lstat '<the link>'` even when the target is what is missing. The
//! kernel produces this on its own — `stat` on a link to `subX/../real.txt`
//! fails with `ENOENT` because `subX` does not exist, and succeeds when
//! the intermediate directory does — so following the link is not a
//! special case here at all, only the *path in the message* is.

use std::path::{Path, PathBuf};

use futures::future::LocalBoxFuture;

use crate::fs_connector::{FsConnector, FsConnectorError};

/// The boxed future [`Filter::keep`] hands back, and the shape every
/// recursive step in this file is returned in.
///
/// `LocalBoxFuture` rather than `FutureExt::boxed` for one reason: the
/// value on the other end is a JavaScript object living in one engine, and
/// a `Send` bound would be a promise this crate cannot keep. It is also
/// what the recursion needs — an `async fn` that calls itself has no
/// finite type without a box.
pub(crate) type Boxed<'a, T> = LocalBoxFuture<'a, T>;

/// Why a predicate did not answer with a `boolean`.
///
/// Two shapes because they reach the extension differently, and the walk
/// cannot tell them apart on its own: one is the caller's own error coming
/// back out, the other is this host refusing a value node refuses.
#[derive(Debug, Clone)]
pub(crate) enum PredicateFailure {
    /// The predicate threw. Node lets that escape unchanged — the `cp`
    /// error code never appears, because nothing about the copy failed.
    Threw(String),
    /// It answered with something that is not a `boolean`. Node's own text
    /// for the sync form names what came back, and under `cpSync` an
    /// `async` filter lands here: a `Promise` is the measured case, and
    /// `ERR_INVALID_RETURN_VALUE` is what it is worth.
    NotABoolean {
        /// Node's rendering of the value, e.g. `an instance of Promise`.
        got: String,
    },
}

/// The live predicate `fs.cp`'s `options.filter` is.
///
/// Implemented by the host twice: once for the synchronous forms, which
/// require a `boolean` back, and once for the promise form, which awaits
/// whatever came back. Both are the same one-method question asked of
/// JavaScript at a different time.
pub(crate) trait Filter {
    /// Whether to copy `source` to `destination`. `Err` is the message of
    /// whatever the predicate threw; node lets it escape unchanged, and so
    /// does this.
    ///
    /// Asynchronous on purpose, and that is the one shape that covers
    /// everything: `fs.cpSync` requires a `boolean` back, and
    /// `fs.promises.cp` awaits whatever came back — measured, an `async`
    /// filter under `cpSync` is `ERR_INVALID_RETURN_VALUE` and under
    /// `fsp.cp` is honoured. One walk with an async question in the middle
    /// serves both, where a sync question would have to be written twice
    /// or the promise form would quietly reject every async predicate.
    fn keep<'a>(
        &'a mut self,
        source: &'a str,
        destination: &'a str,
    ) -> Boxed<'a, Result<bool, PredicateFailure>>;
}

/// A `cp` that keeps everything, for the no-`filter` case.
///
/// Not an `Option<Filter>` at every call site: the walk is recursive, and a
/// branch on "is there a filter" in the middle of it is the kind of
/// condition that gets one branch tested and the other forgotten.
pub(crate) struct KeepAll;

impl Filter for KeepAll {
    fn keep<'a>(
        &'a mut self,
        _source: &'a str,
        _destination: &'a str,
    ) -> Boxed<'a, Result<bool, PredicateFailure>> {
        Box::pin(async { Ok(true) })
    }
}

/// The options `fs.cp`'s third argument carries, already validated.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CpOptions {
    /// `recursive` — without it a directory source is `ERR_FS_EISDIR`.
    pub recursive: bool,
    /// `force` — whether an existing destination is overwritten.
    /// Node's default, and the only one that differs.
    pub force: bool,
    /// `errorOnExist` — only has an effect together with `force: false`.
    pub error_on_exist: bool,
    /// `preserveTimestamps` — applies to files; see [`copy_file`].
    pub preserve_timestamps: bool,
    /// `dereference` — follow links instead of copying them.
    pub dereference: bool,
    /// `verbatimSymlinks` — write the link target as it is in the inode.
    pub verbatim_symlinks: bool,
}

impl Default for CpOptions {
    fn default() -> Self {
        Self {
            recursive: false,
            force: true,
            error_on_exist: false,
            preserve_timestamps: false,
            dereference: false,
            verbatim_symlinks: false,
        }
    }
}

/// What a source path turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Directory,
    File,
    Symlink,
}

/// A `fs.cp` failure, in the shape node's envelope has.
///
/// This is deliberately **not** [`crate::host::NodeError`]: this file is
/// the walk, and the walk does not know that errors are going to a bridge
/// or that a bridge exists. [`crate::host`] converts.
#[derive(Debug, Clone)]
pub(crate) struct CpError {
    /// `EEXIST`, `ERR_FS_CP_EINVAL`, …
    pub code: String,
    /// The full sentence node prints, without the code prefix.
    pub message: String,
    /// `lstat`, `scandir`, `cp` — the syscall node names, when it names
    /// one. Node leaves it `null` for its own `ERR_FS_CP_*` codes.
    pub syscall: Option<&'static str>,
    /// `err.path`, when node fills it.
    pub path: Option<String>,
    /// The **promise** form's rendering of the same condition, which is a
    /// different sentence over the same `code`.
    ///
    /// Boxed rather than four more fields because this struct is the error
    /// half of `run`'s `Result`, and four `Option`s would push it past the
    /// size [`clippy::result_large_err`] measures — on every function in
    /// the crate that returns one, not just this one. `None` is the
    /// common case: a real `ENOENT` and a predicate's own throw are
    /// reported **identically** by both forms, and only node's six own
    /// refusals carry a second shape.
    pub node: Option<Box<NodeShape>>,
}

/// Node's internal `NodeError` spelling of one of its own `cp` refusals.
///
/// Node has two implementations of this operation — `cp-sync.js` and
/// `cp.js` — and the second one routes every refusal it raises itself
/// through `NodeError`, which prefixes a reason and wraps the detail in
/// `cp returned <ERRNO> (… )`. The *same* condition therefore reaches an
/// extension as two different sentences depending on whether the caller
/// wrote `cpSync` or `await cp`:
///
/// ```text
/// fs.cpSync(src, src)
///   Error     ERR_FS_CP_EINVAL  src and dest cannot be the same /s
/// await fsp.cp(src, src)
///   NodeError ERR_FS_CP_EINVAL  Invalid src or dest: cp returned EINVAL
///                                        (src and dest cannot be the same) /s
/// ```
///
/// Both are measured on v24.16.0 and both are reproduced; picking one
/// would be a divergence in one direction, and picking the tidier one
/// would be a divergence in two.
#[derive(Debug, Clone)]
pub(crate) struct NodeShape {
    /// `Invalid src or dest`, `Path is a directory`, …
    pub reason: &'static str,
    /// The errno the detail claims: `EINVAL`, `EISDIR`, `ENOTDIR`,
    /// `EEXIST`. Note it is **not** always the same as [`Self::code`]'s
    /// tail — `ERR_FS_CP_DIR_TO_NON_DIR` reports `EISDIR`.
    pub errno: &'static str,
    /// The parenthesised detail, which is the same sentence as
    /// [`Self::message`] in lower case and, for the `EINVAL` case,
    /// without the path.
    pub detail: String,
    /// The path node repeats after the closing parenthesis, and the one it
    /// puts in `err.path`. Not always the destination: the
    /// `ERR_FS_EISDIR` refusal names the **source**.
    pub path: String,
}

impl CpError {
    fn plain(code: &str, message: String) -> Self {
        Self {
            code: code.to_string(),
            message,
            syscall: None,
            path: None,
            node: None,
        }
    }

    /// Attach the promise form's spelling of the same refusal.
    fn with_node(mut self, shape: NodeShape) -> Self {
        self.node = Some(Box::new(shape));
        self
    }

    /// `ERR_FS_CP_EINVAL` — the two arguments name the same tree.
    ///
    /// The promise form's detail is the same sentence **without the
    /// path** for the equal case and **without the trailing slash** for
    /// the subdirectory case (measured, v24.16.0), so the two details are
    /// written out rather than derived from the sync message — deriving
    /// them would mean a lower-casing pass that gets the path wrong
    /// exactly where node's own text is not a case transform.
    fn same_tree(source: &str, destination: &str, subdirectory: bool) -> Self {
        let (message, detail, path) = if subdirectory {
            (
                format!("Cannot copy {source}/ to a subdirectory of self {destination}"),
                format!("cannot copy {source} to a subdirectory of self {destination}"),
                destination.to_string(),
            )
        } else {
            (
                format!("src and dest cannot be the same {source}"),
                "src and dest cannot be the same".to_string(),
                source.to_string(),
            )
        };
        Self::plain("ERR_FS_CP_EINVAL", message).with_node(NodeShape {
            reason: "Invalid src or dest",
            errno: "EINVAL",
            detail,
            path,
        })
    }

    /// `ERR_FS_CP_NON_DIR_TO_DIR` / `ERR_FS_CP_DIR_TO_NON_DIR`.
    ///
    /// The errno the promise form reports is **not** the code's tail: a
    /// directory over a non-directory reports `EISDIR` under
    /// `ERR_FS_CP_DIR_TO_NON_DIR`, and the reverse reports `ENOTDIR`
    /// under `ERR_FS_CP_NON_DIR_TO_DIR`. Writing them out per arm is the
    /// only way to keep the two from being transposed.
    fn kind_mismatch(source: &str, destination: &str, source_is_dir: bool) -> Self {
        let (code, message, reason, errno, detail) = if source_is_dir {
            (
                "ERR_FS_CP_DIR_TO_NON_DIR",
                format!("Cannot overwrite non-directory {destination} with directory {source}"),
                "Cannot overwrite non-directory with directory",
                "EISDIR",
                format!("cannot overwrite non-directory {destination} with directory {source}"),
            )
        } else {
            (
                "ERR_FS_CP_NON_DIR_TO_DIR",
                format!("Cannot overwrite directory {destination} with non-directory {source}"),
                "Cannot overwrite directory with non-directory",
                "ENOTDIR",
                format!("cannot overwrite directory {destination} with non-directory {source}"),
            )
        };
        Self::plain(code, message).with_node(NodeShape {
            reason,
            errno,
            detail,
            path: destination.to_string(),
        })
    }

    /// `ERR_FS_EISDIR` — a directory with `recursive` off.
    ///
    /// The one refusal whose `err.path` names the **source**, and the one
    /// whose sync message ends in a slash node's promise form does not
    /// put anywhere.
    fn not_recursive(source: &str) -> Self {
        Self::plain(
            "ERR_FS_EISDIR",
            format!("Recursive option not enabled, cannot copy a directory: {source}/"),
        )
        .with_node(NodeShape {
            reason: "Path is a directory",
            errno: "EISDIR",
            detail: format!("{source} is a directory (not copied)"),
            path: source.to_string(),
        })
    }

    /// `ERR_FS_CP_EEXIST` for a **root** file, which node reports as a
    /// `SystemError` with a syscall and the destination repeated.
    ///
    /// The same condition one level down is reported differently — a plain
    /// `Error`, no syscall, the code inside the message. That is node's
    /// own inconsistency, measured on v24.16.0: the root goes through one
    /// error path and a nested entry through another. Reproducing both is
    /// the point; a single tidier shape would be a divergence in both
    /// directions at once.
    fn exists_root(destination: &str) -> Self {
        let node = exists_node(destination);
        Self {
            code: "ERR_FS_CP_EEXIST".to_string(),
            message: format!(
                "Target already exists: cp returned EEXIST ({destination} already exists) {destination}"
            ),
            syscall: Some("cp"),
            path: Some(destination.to_string()),
            node: Some(Box::new(node)),
        }
    }

    /// `ERR_FS_CP_EEXIST` for a nested file.
    fn exists_nested(destination: &str) -> Self {
        Self::plain(
            "ERR_FS_CP_EEXIST",
            format!(
                "[ERR_FS_CP_EEXIST]: Target already exists: cp returned EEXIST ({destination} already exists)"
            ),
        )
        .with_node(exists_node(destination))
    }
}

/// The promise form's `ERR_FS_CP_EEXIST`, which does not distinguish the
/// root from a nested entry the way the sync form does.
///
/// Measured: `await fsp.cp(src, dst, { force: false, errorOnExist: true })`
/// over an already-copied tree reports the **root**, where `cpSync` reports
/// the nested file. Node's promise implementation checks the root before
/// it walks, so the two paths are not two renderings of one observation
/// and the root is simply the one that escapes first.
fn exists_node(destination: &str) -> NodeShape {
    NodeShape {
        reason: "Target already exists",
        errno: "EEXIST",
        detail: format!("{destination} already exists"),
        path: destination.to_string(),
    }
}

/// What `lstat` / `stat` / `scandir` failing is worth saying.
fn io_error(source: &std::io::Error, syscall: &'static str, path: &str) -> CpError {
    let code = crate::host::errno_code(source);
    CpError {
        message: format!(
            "{code}: {}, {syscall} '{path}'",
            crate::host::errno_message(source)
        ),
        code,
        syscall: Some(syscall),
        path: Some(path.to_string()),
        // A real errno is reported **identically** by both forms — same
        // sentence, same `lstat`, same `err.path`, and a plain `Error`
        // rather than a `NodeError`. Only node's own six refusals take the
        // second shape, so there is nothing to record here.
        node: None,
    }
}

/// The lexical half of `path.resolve`: `..` and `.` folded away, nothing
/// touched on disk.
///
/// Reused from the `node:path` builtin rather than written again, because
/// this is the same function that module exports and a second
/// implementation would be one more place for the two to disagree.
fn resolve_lexically(base: &Path, relative: &str) -> PathBuf {
    if relative.starts_with('/') {
        return PathBuf::from(crate::runtime::builtins::path::normalize(relative));
    }
    let joined = format!("{}/{}", base.to_string_lossy(), relative);
    PathBuf::from(crate::runtime::builtins::path::normalize(&joined))
}

/// What the source path is, without following a final link.
fn lstat_kind(connector: &FsConnector, source: &Path) -> Result<Kind, CpError> {
    let meta = connector
        .lstat_meta(source)
        .map_err(|e| fs_error(e, "lstat", source))?;
    Ok(if meta.is_dir() {
        Kind::Directory
    } else if meta.file_type().is_symlink() {
        Kind::Symlink
    } else {
        Kind::File
    })
}

/// A connector failure in node's envelope.
///
/// The syscall travels in `FsConnectorError` already — the variant for a
/// `truncate` open says `open`, not `truncate` — so the caller decides and
/// this only formats.
fn fs_error(err: FsConnectorError, syscall: &'static str, path: &Path) -> CpError {
    let spelled = path.to_string_lossy().into_owned();
    match connector_source(err) {
        Ok(source) => io_error(&source, syscall, &spelled),
        Err(err) => CpError::plain(
            match &err {
                FsConnectorError::WriteTooLarge { .. } => "EFBIG",
                _ => "EACCES",
            },
            err.to_string(),
        ),
    }
}

/// The `io::Error` behind a connector failure, moved out whole.
///
/// Moved, not rebuilt from its `kind`. `io::Error::from(kind)` produces a
/// custom error with no OS code, and the errno name is read off exactly
/// that code — so rebuilding is how `fs.truncateSync(dir)` came to answer
/// `EIO` where node says `EISDIR` (errno 21 has no `ErrorKind` to fall
/// back on). This is the same trap the whole-`fs` family walked into once;
/// it is written here as a move so it cannot be walked into twice.
fn connector_source(err: FsConnectorError) -> Result<std::io::Error, FsConnectorError> {
    match err {
        FsConnectorError::Canonicalize { source, .. }
        | FsConnectorError::ReadOpen { source, .. }
        | FsConnectorError::ReadIo { source, .. }
        | FsConnectorError::Rename { source, .. }
        | FsConnectorError::WriteTmp { source, .. }
        | FsConnectorError::ReadDir { source, .. }
        | FsConnectorError::Stat { source, .. }
        | FsConnectorError::Mkdir { source, .. }
        | FsConnectorError::Delete { source, .. }
        | FsConnectorError::Open { source, .. }
        | FsConnectorError::Truncate { source, .. }
        | FsConnectorError::Link { source, .. } => Ok(source),
        other => Err(other),
    }
}

/// Run one `fs.cp`.
///
/// `source` and `destination` arrive already anchored to the session
/// working directory by `crate::fs_paths`; this file works in those terms
/// and does not re-anchor anything.
pub(crate) async fn run(
    connector: &FsConnector,
    source: &Path,
    destination: &Path,
    options: &CpOptions,
    filter: &mut dyn Filter,
) -> Result<(), CpError> {
    // The two tree checks come first, and before any `stat`: node refuses
    // a copy into itself without touching the filesystem, and a source
    // that does not exist is reported against the *source* path, which
    // comparing first would have replaced with a self-reference message.
    let source_text = source.to_string_lossy().into_owned();
    let destination_text = destination.to_string_lossy().into_owned();
    let source_lexical = PathBuf::from(crate::runtime::builtins::path::normalize(&source_text));
    let destination_lexical =
        PathBuf::from(crate::runtime::builtins::path::normalize(&destination_text));
    if source_lexical == destination_lexical {
        return Err(CpError::same_tree(&source_text, &destination_text, false));
    }
    if destination_lexical.starts_with(&source_lexical) {
        return Err(CpError::same_tree(&source_text, &destination_text, true));
    }

    let kind = lstat_kind(connector, source)?;
    // A link at the root is followed for the directory-or-file question and
    // nothing else. `stat` is what makes a dangling root link an `ENOENT`
    // naming the source, and it is also what makes `subX/../real.txt`
    // fail while `sub2/../real.txt` succeeds — the kernel resolves `..`
    // after `subX`, and there is no code here that has to know that.
    // What the source *means*, which for a link is what it names. Kept
    // apart from `kind`, which is what the source *is*, because the two
    // pick different actions below: a link is followed to answer "is this
    // a directory" and is still written back as a link.
    let meaning = if kind == Kind::Symlink {
        match connector.stat_meta(source) {
            Ok(meta) if meta.is_dir() => Kind::Directory,
            Ok(_) => Kind::File,
            Err(err) => return Err(fs_error(err, "lstat", source)),
        }
    } else {
        kind
    };

    if meaning == Kind::Directory && !options.recursive {
        return Err(CpError::not_recursive(&source_text));
    }

    // The filter sees the root before anything is created, and a `false`
    // here is a **silent no-op**: the call resolves, and the destination
    // is never made. Measured on v24.16.0 across all six shapes — a
    // directory source and a file source, `cpSync` and `await fsp.cp`,
    // the root and the whole tree — and every one of them returns
    // normally with nothing written.
    //
    // This was previously an `ENOENT` naming the destination under a
    // `scandir` syscall, on the reading that node would go on to read a
    // directory it had not made. It does not: it returns before the walk
    // starts. A caller filtering out a whole tree on a condition its own
    // predicate computed — `filter: (s) => !s.includes("node_modules")`
    // against a source that *is* `node_modules` — would have had that
    // ordinary case reported as a filesystem failure.
    if !filter
        .keep(&source_text, &destination_text)
        .await
        .map_err(CpError::from)?
    {
        return Ok(());
    }

    match (kind, meaning) {
        // A link is written back as a link; `dereference: true` changes
        // what the *directory-or-file* question above was answered with,
        // not what lands on disk. Node's own behaviour here is not
        // self-consistent — `dereference: true` on a link to a file is
        // measured as `ERR_FS_EISDIR`, as if the target were a directory
        // — and that is registered as a divergence rather than copied,
        // because reproducing it would mean answering a question the
        // caller did not ask. See `docs/NODE_BUILTINS.md`.
        (Kind::Symlink, _) if !options.dereference => {
            copy_symlink(connector, source, destination, options)
        }
        (Kind::Symlink, Kind::Directory) => {
            copy_dir(connector, source, destination, options, filter).await
        }
        (Kind::Symlink, _) => copy_file(connector, source, destination, options, true),
        (Kind::Directory, _) => copy_dir(connector, source, destination, options, filter).await,
        (Kind::File, _) => copy_file(connector, source, destination, options, true),
    }
}

impl From<PredicateFailure> for CpError {
    /// A predicate's failure, on its way to the extension.
    ///
    /// [`PredicateFailure::Threw`] becomes a code-less error carrying the
    /// predicate's own message: node does not wrap it, so
    /// `fs.cpSync(src, dst, { filter() { throw new Error("boom") } })`
    /// surfaces `Error: boom` and not a `cp` code. An empty `code` is how
    /// the host knows to raise it as a plain `Error` rather than as one of
    /// node's own — see `host::cp_failure`.
    fn from(failure: PredicateFailure) -> Self {
        match failure {
            PredicateFailure::Threw(message) => Self::plain("", message),
            PredicateFailure::NotABoolean { got } => Self::plain(
                "ERR_INVALID_RETURN_VALUE",
                format!(
                    "Expected boolean to be returned from the \"filter\" function but got {got}."
                ),
            ),
        }
    }
}

/// Copy one directory and everything under it.
fn copy_dir<'a>(
    connector: &'a FsConnector,
    source: &'a Path,
    destination: &'a Path,
    options: &'a CpOptions,
    filter: &'a mut dyn Filter,
) -> Boxed<'a, Result<(), CpError>> {
    Box::pin(copy_dir_inner(
        connector,
        source,
        destination,
        options,
        filter,
    ))
}

async fn copy_dir_inner(
    connector: &FsConnector,
    source: &Path,
    destination: &Path,
    options: &CpOptions,
    filter: &mut dyn Filter,
) -> Result<(), CpError> {
    // A destination that exists and is not a directory is refused before
    // anything is made. `lstat` rather than `stat`: a link to a directory
    // is measured as `ERR_FS_CP_DIR_TO_NON_DIR`, which is the same answer
    // a plain file gets, so the link must not be followed here.
    if let Ok(meta) = connector.lstat_meta(destination) {
        if !meta.is_dir() {
            return Err(CpError::kind_mismatch(
                &source.to_string_lossy(),
                &destination.to_string_lossy(),
                true,
            ));
        }
    }
    // `mkdir` is `create_dir_all` and the destination of a directory copy
    // is allowed to exist — node merges into it, which is what
    // `force: false` on an existing directory does. The mode is **not**
    // taken from the source: a 0750 source lands as 0755, measured,
    // because node lets `mkdir`'s own default stand.
    connector
        .mkdir(destination)
        .map_err(|e| fs_error(e, "mkdir", destination))?;

    // `list` rather than `read_dir`, so the directory is scope-checked
    // before it is opened, and unsorted, so the filter sees the order the
    // filesystem does.
    let entries = connector
        .list(source)
        .map_err(|e| fs_error(e, "scandir", source))?;
    for entry in entries {
        let child_source = source.join(&entry.name);
        let child_destination = destination.join(&entry.name);
        if !filter
            .keep(
                &child_source.to_string_lossy(),
                &child_destination.to_string_lossy(),
            )
            .await
            .map_err(CpError::from)?
        {
            continue;
        }
        let kind = lstat_kind(connector, &child_source)?;
        match kind {
            Kind::Directory => {
                copy_dir(
                    connector,
                    &child_source,
                    &child_destination,
                    options,
                    filter,
                )
                .await?
            }
            Kind::Symlink if !options.dereference => {
                copy_symlink(connector, &child_source, &child_destination, options)?
            }
            Kind::Symlink | Kind::File => {
                // `dereference: true` on a link inside the tree copies what
                // the link names, so the kind is the target's.
                let effective = if kind == Kind::Symlink {
                    match connector.stat_meta(&child_source) {
                        Ok(meta) if meta.is_dir() => Kind::Directory,
                        Ok(_) => Kind::File,
                        Err(err) => return Err(fs_error(err, "lstat", &child_source)),
                    }
                } else {
                    kind
                };
                match effective {
                    Kind::Directory => {
                        copy_dir(
                            connector,
                            &child_source,
                            &child_destination,
                            options,
                            filter,
                        )
                        .await?
                    }
                    _ => copy_file(connector, &child_source, &child_destination, options, false)?,
                }
            }
        }
    }
    Ok(())
}

/// Copy one regular file, applying the `force` / `errorOnExist` rules.
///
/// `at_root` selects which of node's two `ERR_FS_CP_EEXIST` shapes to
/// report. See [`CpError::exists_root`].
fn copy_file(
    connector: &FsConnector,
    source: &Path,
    destination: &Path,
    options: &CpOptions,
    at_root: bool,
) -> Result<(), CpError> {
    let source_text = source.to_string_lossy().into_owned();
    let destination_text = destination.to_string_lossy().into_owned();

    if let Ok(meta) = connector.lstat_meta(destination) {
        if meta.is_dir() {
            return Err(CpError::kind_mismatch(
                &source_text,
                &destination_text,
                false,
            ));
        }
        if meta.file_type().is_symlink() {
            // Replaced, not written through. `fs::copy` follows a symlink
            // at the destination, so without this the bytes would land
            // wherever the link points and the name would still be a link
            // — measured, node leaves a plain file there.
            connector
                .delete(destination)
                .map_err(|e| fs_error(e, "unlink", destination))?;
            connector
                .copy(source, destination)
                .map_err(|e| fs_error(e, "copyfile", source))?;
            return preserve_times(connector, source, destination, options);
        }
        if !options.force {
            if options.error_on_exist {
                return Err(if at_root {
                    CpError::exists_root(&destination_text)
                } else {
                    CpError::exists_nested(&destination_text)
                });
            }
            // `force: false` on two files is a silent skip, not an error.
            // Measured: the destination keeps its old contents.
            return Ok(());
        }
    }

    connector
        .copy(source, destination)
        .map_err(|e| fs_error(e, "copyfile", source))?;
    preserve_times(connector, source, destination, options)
}

/// `preserveTimestamps`, for files only.
///
/// Node applies the option to files and leaves a copied **directory's**
/// own mtime alone (measured: the file matches, the directory does not),
/// which is the right answer rather than an oversight — a directory's
/// timestamps move again as each child lands, so the value copied at the
/// top would be stale by the time the walk finished. `atime` is copied
/// alongside `mtime` because node copies both.
fn preserve_times(
    connector: &FsConnector,
    source: &Path,
    destination: &Path,
    options: &CpOptions,
) -> Result<(), CpError> {
    if !options.preserve_timestamps {
        return Ok(());
    }
    let Ok(source_meta) = connector.stat_meta(source) else {
        return Ok(());
    };
    // Both ends are re-resolved rather than reusing the `Metadata` the copy
    // already had: `filetime` takes a path, and resolving here is what puts
    // the *destination* back through the scope check instead of trusting a
    // path the copy produced.
    let destination_resolved = connector
        .resolve(destination)
        .map_err(|err| fs_error(err, "utime", destination))?;
    let atime = source_meta
        .accessed()
        .map(filetime::FileTime::from_system_time);
    let mtime = source_meta
        .modified()
        .map(filetime::FileTime::from_system_time);
    filetime::set_file_times(
        &destination_resolved,
        atime.unwrap_or(filetime::FileTime::zero()),
        mtime.unwrap_or(filetime::FileTime::zero()),
    )
    .map_err(|err| io_error(&err, "utime", &destination.to_string_lossy()))?;
    Ok(())
}

/// Write a symlink at `destination` naming whatever `source` names.
///
/// The target is made absolute against the **source's own directory**, not
/// the session's: a link copied from one directory to another has to mean
/// the same thing from where it landed, and the alternative is a link that
/// only resolves next to the original.
fn copy_symlink(
    connector: &FsConnector,
    source: &Path,
    destination: &Path,
    options: &CpOptions,
) -> Result<(), CpError> {
    let target = connector
        .readlink(source)
        .map_err(|e| fs_error(e, "readlink", source))?;
    let written = if options.verbatim_symlinks {
        target
    } else {
        let base = source.parent().unwrap_or(Path::new("/"));
        resolve_lexically(base, &target.to_string_lossy())
    };
    // A destination that is already a link is replaced rather than
    // followed, so the result is a link and not a write through it.
    if let Ok(meta) = connector.lstat_meta(destination) {
        if meta.file_type().is_symlink() {
            connector
                .delete(destination)
                .map_err(|e| fs_error(e, "unlink", destination))?;
        }
    }
    connector
        .symlink(&written, destination, None)
        .map_err(|e| fs_error(e, "symlink", destination))
}
