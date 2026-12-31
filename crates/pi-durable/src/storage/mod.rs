//! Storage backends of the durable runtime.
//!
//! * [`memory::MemoryStorage`] is the detached in-memory reference implementation.
//! * [`jsonl::JsonlStorage`] persists the same contract to a directory of JSONL files.
//! * [`sqlite::SqliteStorage`] persists it to one SQLite database.
//!
//! All three pass the same conformance suite (`crate::testing`).

pub mod jsonl;
pub mod memory;
pub mod scan;
pub mod sqlite;

pub use jsonl::{JsonlStorage, JsonlStorageOptions};
pub use memory::MemoryStorage;
pub use sqlite::{SqliteStorage, SqliteStorageOptions};
