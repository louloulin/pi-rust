//! JSONL storage: a directory holding `main.jsonl` (commit markers) plus `task-<id>.jsonl` /
//! `doc-<id>.jsonl` sidecars. Port of `src/storage/jsonl/*`; the on-disk format is byte compatible
//! with the TypeScript package.

mod fs;
mod storage;

pub use fs::{DirEntry, FileError, FileErrorCode, FileKind, JsonlFileSystem, LocalFileSystem};
pub use storage::{open_local_jsonl_storage, JsonlStorage, JsonlStorageOptions};
