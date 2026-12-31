//! Per-call execution context handed to the built-in tools.
//!
//! Upstream tools receive `ctx.cwd` (the session's working directory), an
//! `AbortSignal`, and the session / model metadata the bash tool exports as
//! `PI_*` environment variables (`core/tools/bash.ts` `resolveSpawnContext`).
//! [`ToolContext`] carries the same three things so a tool never has to
//! consult the process working directory or a global to learn them.
//!
//! The context is passed through
//! [`AgentTool::execute_with_context`](super::AgentTool::execute_with_context),
//! an additive trait method: tools that do not override it keep receiving
//! only the abort handle through [`AgentTool::execute`](super::AgentTool::execute).

use std::path::PathBuf;

use super::AbortLike;

/// Session / model metadata exported to shell commands as `PI_*` variables.
///
/// Mirrors the fields upstream reads from `ExtensionContext` in
/// `resolveSpawnContext`: `PI_SESSION_ID`, `PI_SESSION_FILE`, `PI_PROVIDER`,
/// `PI_MODEL`, `PI_REASONING_LEVEL`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionEnvironment {
    /// `PI_SESSION_ID`.
    pub session_id: String,
    /// `PI_SESSION_FILE`, when the session is persisted to a file.
    pub session_file: Option<PathBuf>,
    /// `PI_PROVIDER`, when a model is selected.
    pub provider: Option<String>,
    /// `PI_MODEL`, when a model is selected.
    pub model: Option<String>,
    /// `PI_REASONING_LEVEL`, when a thinking level is set.
    pub reasoning_level: Option<String>,
}

impl SessionEnvironment {
    /// The `PI_*` variables this environment exports, in a stable order.
    pub fn variables(&self) -> Vec<(&'static str, String)> {
        let mut vars = vec![("PI_SESSION_ID", self.session_id.clone())];
        if let Some(file) = &self.session_file {
            vars.push(("PI_SESSION_FILE", file.to_string_lossy().into_owned()));
        }
        if let Some(provider) = &self.provider {
            vars.push(("PI_PROVIDER", provider.clone()));
        }
        if let Some(model) = &self.model {
            vars.push(("PI_MODEL", model.clone()));
        }
        if let Some(level) = &self.reasoning_level {
            vars.push(("PI_REASONING_LEVEL", level.clone()));
        }
        vars
    }
}

/// Every `PI_*` variable [`SessionEnvironment`] can set. The shell tools
/// strip these from the inherited environment first so a nested `pi` never
/// leaks its parent session's identity into a child command.
pub const SESSION_ENVIRONMENT_KEYS: [&str; 5] = [
    "PI_SESSION_ID",
    "PI_SESSION_FILE",
    "PI_PROVIDER",
    "PI_MODEL",
    "PI_REASONING_LEVEL",
];

/// What a tool needs to know about the call it is running for.
#[derive(Debug, Clone)]
pub struct ToolContext {
    /// Session working directory. Relative tool paths resolve against it and
    /// shell commands start in it.
    pub cwd: PathBuf,
    /// Cooperative cancellation for this call.
    pub abort: AbortLike,
    /// Session metadata for the `PI_*` shell variables, when known.
    pub session: Option<SessionEnvironment>,
}

impl ToolContext {
    /// Context for `cwd` with no session metadata.
    pub fn new(cwd: impl Into<PathBuf>, abort: AbortLike) -> Self {
        Self {
            cwd: cwd.into(),
            abort,
            session: None,
        }
    }

    /// Context anchored at the process working directory. This is what the
    /// legacy [`AgentTool::execute`](super::AgentTool::execute) entry point
    /// uses, since it has no other source of truth for the cwd.
    pub fn from_process(abort: AbortLike) -> Self {
        Self::new(
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            abort,
        )
    }

    /// Attach session metadata.
    pub fn with_session(mut self, session: Option<SessionEnvironment>) -> Self {
        self.session = session;
        self
    }

    /// Whether the session's current model accepts image input (upstream
    /// `ctx.model.input.includes("image")`), looked up in the model metadata
    /// by the session's provider / model id. `None` when no model is known
    /// or its metadata does not record the capability.
    pub fn model_image_input(&self) -> Option<bool> {
        let session = self.session.as_ref()?;
        let provider = session.provider.as_deref()?;
        let model = session.model.as_deref()?;
        pi_ai::model_meta::ModelMeta::lookup(provider, model).input_image
    }
}
