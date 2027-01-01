//! Durable conversation, task and document runtime: foundation layer.
//!
//! Rust port of `packages/durable`. This crate holds everything below the harness: the durable
//! vocabulary ([`types`]), document definitions ([`documents`]), the Session kernel ([`session`]) and
//! three storage backends ([`storage`]). The harness layer (`harness`), tools, code mode and the
//! execution environment attach on top; see `docs/DURABLE_PORT.md` for the module map and the
//! hand-off contract.

#![forbid(unsafe_code)]

pub mod codemode;
pub mod documents;
pub mod entries;
pub mod env;
pub mod error;
pub mod harness;
pub mod ids;
pub mod images;
pub mod search;
pub mod serde_util;
pub mod session;
pub mod storage;
pub mod testing;
pub mod tool_search;
pub mod tools;
pub mod truncate;
pub mod types;

pub use error::{Error, Result};
