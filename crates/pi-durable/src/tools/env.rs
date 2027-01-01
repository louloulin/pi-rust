//! The call's execution environment. Port of `tools/env.ts`.
//!
//! The harness carries an environment as the marker trait [`crate::harness::ExecutionEnv`]; the tools need the
//! file system and shell of [`crate::env::ExecutionEnv`]. [`ToolEnv`] joins them: an `EnvFn` returns
//! `ToolEnv::shared(env)` and the tools downcast to it.

use std::any::Any;
use std::sync::Arc;

use crate::env::{ExecutionEnv, FileError};
use crate::error::{Error, Result};

/// A [`crate::env::ExecutionEnv`] as the harness's environment of a conversation.
#[derive(Clone)]
pub struct ToolEnv(pub Arc<dyn ExecutionEnv>);

impl ToolEnv {
    /// `env` as the harness's environment marker, the value for `HarnessOptions::env` to return.
    pub fn shared(env: Arc<dyn ExecutionEnv>) -> Arc<dyn crate::harness::ExecutionEnv> {
        Arc::new(ToolEnv(env))
    }
}

impl crate::harness::ExecutionEnv for ToolEnv {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The failure of a file system call as the tools throw it: its message.
pub(crate) fn throw(error: FileError) -> Error {
    Error::msg(error.message)
}

/// The call's execution environment; a tool without one fails with an ordinary error result.
pub fn require_env(host: &dyn super::ToolHost) -> Result<Arc<dyn ExecutionEnv>> {
    host.env()
        .ok_or_else(|| Error::msg("No execution environment is configured"))
}
