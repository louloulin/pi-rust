//! The coding tools: `read`, `write`, `edit`, `bash` and `powershell` over an [`crate::env::ExecutionEnv`]. Port of
//! `packages/durable/src/tools/**`.
//!
//! Each tool is a [`crate::harness::ToolRegistration`] whose body calls a plain async function (`read::read`,
//! `write::write`, `edit::edit`, `bash::bash`) over a [`ToolHost`]. A running call is a
//! [`crate::harness::ToolExecutionApi`], which is a `ToolHost`; anything else (a test, a script runner) can be one too.
//! The environment of a call is the [`ToolEnv`] its conversation's `HarnessOptions::env` returned.

use std::sync::Arc;

use async_trait::async_trait;
use pi_chord::context::Context;

use crate::env::ExecutionEnv;
use crate::error::Result;
use crate::harness::output::{Chunk, OutputSkip};
use crate::harness::tool::{OutputWindow, ToolExecutionApi};
use crate::harness::{Extension, ToolDiagnostic};

pub mod bash;
pub mod edit;
pub mod edit_diff;
pub mod env;
pub mod file_mutation_queue;
pub mod image;
pub mod image_processor;
pub mod path_utils;
pub mod read;
pub mod text_diff;
pub mod write;

pub use bash::{
    create_bash_tool, create_powershell_tool, BashExecution, BashPrepare, BashToolOptions,
    PowerShellToolOptions, ShellStructuredOutput,
};
pub use edit::{create_edit_tool, EditToolDetails};
pub use env::{require_env, ToolEnv};
pub use file_mutation_queue::with_file_mutation_queue;
pub use image_processor::{ImageLimits, ImageProcessor, PreparedImage, DEFAULT_IMAGE_LIMITS};
pub use read::{create_read_tool, ReadToolInput, ReadToolOptions};
pub use write::create_write_tool;

/// What the model's images must satisfy: whether it takes images at all, and within which limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageModel {
    /// Whether the model takes image input; without it the model sees a placeholder.
    pub vision: bool,
    /// Size limits of an image.
    pub limits: ImageLimits,
}

/// Receives the output a tool streams: text and what an environment skipped right before it.
pub type OutputSink = Arc<dyn Fn(&str, Option<OutputSkip>) -> Result<()> + Send + Sync>;

/// What the tools use of a running call: the environment, the output stream, diagnostics, and the conversation's
/// model. [`ToolExecutionApi`] is one.
#[async_trait]
pub trait ToolHost: Send + Sync {
    /// The call's execution environment, `None` when it has none.
    fn env(&self) -> Option<Arc<dyn ExecutionEnv>>;
    /// Where the call's output goes (`api.output()`).
    fn output_sink(&self) -> OutputSink;
    /// The retained output so far and whether anything was dropped.
    fn retained_output(&self) -> Result<(String, bool)>;
    /// Record a diagnostic.
    fn diagnostic(&self, diagnostic: ToolDiagnostic) -> Result<()>;
    /// The window of a tail-retaining tool, handed to the environment.
    fn output_window(&self) -> Option<OutputWindow>;
    /// The conversation model's image input.
    async fn image_model(&self, context: &Context) -> Result<ImageModel>;
}

#[async_trait]
impl ToolHost for ToolExecutionApi {
    fn env(&self) -> Option<Arc<dyn ExecutionEnv>> {
        self.env
            .as_ref()
            .and_then(|env| env.as_any().downcast_ref::<ToolEnv>())
            .map(|env| env.0.clone())
    }

    fn output_sink(&self) -> OutputSink {
        let api = self.clone();
        Arc::new(move |text, skipped| api.output(Chunk::Text(text), skipped))
    }

    fn retained_output(&self) -> Result<(String, bool)> {
        ToolExecutionApi::retained_output(self)
    }

    fn diagnostic(&self, diagnostic: ToolDiagnostic) -> Result<()> {
        ToolExecutionApi::diagnostic(self, diagnostic)
    }

    fn output_window(&self) -> Option<OutputWindow> {
        self.output_window
    }

    /// The harness's `ModelInfo` carries neither `input` nor `inputLimits`, so every model counts as one that takes
    /// images within `DEFAULT_IMAGE_LIMITS`, as a conversation without a resolvable model does in TypeScript.
    async fn image_model(&self, _context: &Context) -> Result<ImageModel> {
        Ok(ImageModel {
            vision: true,
            limits: DEFAULT_IMAGE_LIMITS,
        })
    }
}

/// The `coding-tools` extension: `read`, `write`, `edit`, and `bash`; nothing installs it automatically.
/// `create_powershell_tool` adds `powershell`. `options.images` prepares the images `read` returns.
pub fn create_coding_tools(options: ReadToolOptions) -> Extension {
    Extension::new("coding-tools")
        .with_tool(create_read_tool(options))
        .with_tool(create_write_tool())
        .with_tool(create_edit_tool())
        .with_tool(create_bash_tool(BashToolOptions::default()))
}

/// `create_coding_tools` without an image processor.
pub fn coding_tools() -> Extension {
    create_coding_tools(ReadToolOptions::default())
}

/// `Array.prototype.slice`'s conversion of an index: NaN is 0, other values truncate toward zero.
pub(crate) fn js_slice_index(value: f64) -> f64 {
    if value.is_nan() {
        0.0
    } else {
        value.trunc()
    }
}

/// A JS number as `String(value)` prints the values the tools meet: integers without a fraction or exponent.
pub(crate) fn js_number(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_owned()
    } else if value == 0.0 {
        "0".to_owned()
    } else if value.is_infinite() {
        if value > 0.0 {
            "Infinity".to_owned()
        } else {
            "-Infinity".to_owned()
        }
    } else {
        value.to_string()
    }
}
