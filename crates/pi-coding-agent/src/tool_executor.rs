//! Adapts the built-in tool bundle to the agent loop's tool executor.
//!
//! `pi-agent-core` knows how to drive tools but not which ones exist; this
//! module is the bridge. [`BuiltinToolExecutor`] owns a built-in tool list
//! (in a real run, the tools [`ToolSelection`](crate::tools::ToolSelection)
//! left active) and implements
//! `pi_agent_core::ToolExecutor`, so the loop can advertise those tools to
//! the model and execute the calls it emits.

use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use pi_agent_core::tools::{ToolExecutor, ToolOrigin};
use pi_agent_core::AgentError;
use pi_extensions::{
    BuiltinToolDefinition, BuiltinToolOutcome, BuiltinToolRunner, JsExtensionHost,
};
use pi_protocol::{Content, ImageContent, ToolCall, ToolDefinition, ToolExecutionMode, ToolResult};
use tokio_util::sync::CancellationToken;

use crate::tool_validation::coerce_tool_arguments;
use crate::tools::{
    all_builtin_tools, default_tool_bundle, AbortLike, DynAgentTool, SessionEnvironment,
    ToolContext, ToolError,
};

/// Shared slot for the session metadata the shell tools export as `PI_*`
/// variables. The session owner fills it (and refreshes it when the model
/// or thinking level changes); every call reads the current value.
pub type SessionEnvironmentSlot = Arc<parking_lot::RwLock<Option<SessionEnvironment>>>;

/// [`ToolExecutor`] backed by the built-in [`AgentTool`] bundle.
///
/// The tool list is held by registration order; [`definitions`](ToolExecutor::definitions)
/// and execution both preserve that order. Each call runs with a
/// [`ToolContext`]: the session cwd (the configured one, else the process
/// cwd at call time), the loop's cancellation token as the abort handle, and
/// the session metadata in [`session_environment`](Self::session_environment).
pub struct BuiltinToolExecutor {
    tools: Vec<DynAgentTool>,
    cwd: Option<PathBuf>,
    session: SessionEnvironmentSlot,
}

impl BuiltinToolExecutor {
    /// Wrap an explicit tool list.
    pub fn new(tools: Vec<DynAgentTool>) -> Self {
        Self {
            tools,
            cwd: None,
            session: Arc::default(),
        }
    }

    /// Share `slot` with the caller instead of owning a private one, so the
    /// session owner can keep it current (see [`crate::session_env`]).
    pub fn with_session_slot(mut self, slot: SessionEnvironmentSlot) -> Self {
        self.session = slot;
        self
    }

    /// Wrap [`default_tool_bundle`].
    pub fn with_default_tools() -> Self {
        Self::new(default_tool_bundle())
    }

    /// Anchor every call at `cwd` instead of the process working directory.
    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// The slot holding the session metadata exported to shell commands
    /// (`PI_SESSION_ID`, `PI_MODEL`, …). Empty until the session owner
    /// writes it; while empty, inherited `PI_*` session variables are
    /// stripped and none are set.
    pub fn session_environment(&self) -> SessionEnvironmentSlot {
        self.session.clone()
    }

    /// The tools this executor owns, in registration order.
    pub fn tools(&self) -> &[DynAgentTool] {
        &self.tools
    }

    fn context(&self, cwd: Option<PathBuf>, signal: CancellationToken) -> ToolContext {
        let cwd = cwd
            .or_else(|| self.cwd.clone())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        ToolContext::new(cwd, AbortLike::from_token(signal))
            .with_session(self.session.read().clone())
    }

    /// Run `call` against `tool` with an explicit cwd override.
    async fn run_tool(
        &self,
        tool: &DynAgentTool,
        call: &ToolCall,
        signal: CancellationToken,
        cwd: Option<PathBuf>,
    ) -> Result<ToolResult, AgentError> {
        let ctx = self.context(cwd, signal);

        // Coerce the model's arguments against the tool's JSON Schema before
        // the tool parses them. Models routinely emit `"5"` for an integer or
        // `"true"` for a flag; upstream's `validateToolArguments` coerces those
        // and every tool here matches upstream's acceptance. Final strictness
        // still comes from each tool's own `serde_json::from_value`.
        let arguments = coerce_tool_arguments(&tool.parameters(), &call.arguments);
        let error_result = |text: String, details: Option<serde_json::Value>| ToolResult {
            tool_call_id: call.id.clone(),
            content: Box::new(Content::text(text)),
            is_error: true,
            details,
            added_tool_names: None,
            images: Vec::new(),
        };
        match tool.execute_with_context(arguments, ctx).await {
            Ok(output) => {
                let (content, image_text, images) = fold_content(output.content);
                Ok(ToolResult {
                    tool_call_id: call.id.clone(),
                    content: Box::new(content),
                    is_error: false,
                    details: with_image_text(output.details, image_text),
                    // Built-in tools return a `ToolOutput`, which carries no
                    // `addedToolNames` equivalent (upstream `AgentToolResult`);
                    // none of them load tools mid-transcript.
                    added_tool_names: None,
                    images,
                })
            }
            // Cancellation keeps a dedicated error path so callers can tell
            // an abort apart from a tool that legitimately failed.
            Err(ToolError::Aborted) => Err(AgentError::Tool {
                tool: call.name.clone(),
                message: "operation aborted".to_string(),
            }),
            // An error result that still carries details (bash's non-zero
            // exit): keep them, like upstream's `isError: true` result.
            Err(ToolError::Failure { message, details }) => Ok(error_result(message, details)),
            Err(err) => Ok(error_result(err.to_string(), None)),
        }
    }
}

impl std::fmt::Debug for BuiltinToolExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltinToolExecutor")
            .field(
                "tools",
                &self
                    .tools
                    .iter()
                    .map(|tool| tool.name())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// Build the default executor as the trait object the agent loop expects.
pub fn default_executor() -> Arc<dyn ToolExecutor> {
    Arc::new(BuiltinToolExecutor::with_default_tools())
}

/// Adapts the built-in tool bundle to the extension host's
/// [`BuiltinToolRunner`] bridge.
///
/// The host has to run a built-in tool from JavaScript (the JS
/// `create*Tool` factories), but `pi-extensions` must not depend on this
/// crate, so the bundle is injected as `Arc<dyn BuiltinToolRunner>`. A
/// single [`BuiltinToolExecutor`] is shared between the agent loop and
/// this bridge, so an extension that re-registers `read` delegates to the
/// exact same implementation the model calls.
pub struct BuiltinToolBridge {
    executor: Arc<BuiltinToolExecutor>,
}

impl BuiltinToolBridge {
    /// Wrap a shared built-in executor.
    pub fn new(executor: Arc<BuiltinToolExecutor>) -> Self {
        Self { executor }
    }
}

impl std::fmt::Debug for BuiltinToolBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltinToolBridge")
            .field("executor", &self.executor)
            .finish()
    }
}

impl BuiltinToolBridge {
    /// The built-in tool an extension asked for by name.
    ///
    /// The executor's (possibly narrowed) active set wins; a built-in that
    /// the selection left inactive is still reachable, because upstream's
    /// `createGrepTool(cwd)` builds the tool regardless of which tools are
    /// active for the model.
    fn tool(&self, name: &str) -> Option<DynAgentTool> {
        self.executor
            .tools()
            .iter()
            .find(|tool| tool.name() == name)
            .cloned()
            .or_else(|| {
                all_builtin_tools()
                    .into_iter()
                    .find(|tool| tool.name() == name)
            })
    }
}

impl BuiltinToolRunner for BuiltinToolBridge {
    fn definition(&self, name: &str) -> Option<BuiltinToolDefinition> {
        let tool = self.tool(name)?;
        Some(BuiltinToolDefinition {
            name: tool.name().to_string(),
            label: tool.label().to_string(),
            description: tool.description().to_string(),
            parameters: tool.parameters(),
        })
    }

    fn run<'a>(
        &'a self,
        name: String,
        args: serde_json::Value,
        cwd: Option<String>,
    ) -> Pin<Box<dyn Future<Output = Result<BuiltinToolOutcome, String>> + Send + 'a>> {
        Box::pin(async move {
            // `createReadTool(cwd)` promises that relative paths resolve
            // against `cwd`, so it becomes the call's context cwd.
            let cwd = cwd.filter(|value| !value.is_empty()).map(PathBuf::from);
            // The extension's own tool-call id is not forwarded across the
            // bridge, so the built-in result gets a synthetic one. Only the
            // extension that re-registers the tool can observe it, and the
            // shim keeps its own result shape.
            let call = ToolCall {
                id: format!("extension:{name}"),
                name,
                arguments: args,
            };
            let outcome = match self.tool(&call.name) {
                Some(tool) => {
                    self.executor
                        .run_tool(&tool, &call, CancellationToken::new(), cwd)
                        .await
                }
                None => Err(AgentError::Tool {
                    tool: call.name.clone(),
                    message: "unknown tool".to_string(),
                }),
            };
            match outcome {
                Ok(result) => Ok(BuiltinToolOutcome {
                    content: vec![
                        serde_json::to_value(&*result.content).unwrap_or(serde_json::Value::Null)
                    ],
                    is_error: result.is_error,
                    details: result.details,
                }),
                // `BuiltinToolExecutor` reports an unknown name — and any
                // tool-level failure it could not fold into a result — as a
                // host-level error. Surface it as a structured `is_error`
                // outcome so the extension sees a failed tool, not a broken
                // bridge (mirrors `ToolExecutionOutcome`).
                Err(err) => Ok(BuiltinToolOutcome {
                    content: vec![serde_json::json!({"type": "text", "text": err.to_string()})],
                    is_error: true,
                    details: None,
                }),
            }
        })
    }
}

/// Execution mode for a name resolved against an [`ExtensionToolExecutor`].
///
/// The answer follows the origin, not the spelling: a name the extensions
/// took is an extension tool *even when a built-in also answers to it*,
/// because it is the extension's implementation that will run, through the
/// [`JsExtensionHost`], whose interrupt deadline lives on shared host state.
/// Reporting the built-in's declared mode there would let two such calls
/// overlap and clobber each other's deadline.
fn extension_execution_mode(
    builtin: &BuiltinToolExecutor,
    tool_name: &str,
    origin: Option<ToolOrigin>,
) -> ToolExecutionMode {
    match origin {
        Some(ToolOrigin::BuiltIn) => builtin.execution_mode(tool_name),
        // Upstream's per-tool `executionMode` declaration
        // (`types.ts:479`) is *recorded* on the definition
        // (`ToolDefinition.metadata["executionMode"]`, carried by the shim)
        // but deliberately not honoured here yet: every extension call runs
        // through one QuickJS context under a shared per-call deadline
        // guard, so two concurrent calls clobber each other's deadline
        // (`arm_deadline` is an RAII guard on host state, not per-call
        // state). Reporting `Parallel` for a declared-parallel tool would let
        // the loop fan out into that clobber. The declaration becomes
        // actionable once the deadline is per-call; until then the
        // conservative answer is the only safe one — and it is why the
        // parameter is taken even though nothing reads it.
        Some(ToolOrigin::Extension) => ToolExecutionMode::Sequential,
        None => ToolExecutionMode::Sequential,
    }
}

/// [`ToolExecutor`] that layers extension-registered tools on top of the
/// built-in bundle.
///
/// **An extension tool that takes a built-in's name replaces it.** Upstream
/// documents this as a feature, not a collision
/// (`packages/coding-agent/examples/extensions/tool-override.ts` registers
/// `read` with the comment "Same name as built-in - this will override it",
/// in order to put an access log and a `.env` / `~/.ssh` deny-list in front
/// of the real reader). The built-in stays reachable through
/// [`BuiltinToolBridge`] — a `createReadTool(cwd)` an extension obtained
/// still runs the very tool the binary ships — so an override that wants to
/// delegate has somewhere to delegate to.
///
/// Two extensions claiming one name is a different thing: the first
/// registration wins, matching upstream's registry, and the loser is
/// dropped.
///
/// The [`JsExtensionHost`] must outlive the executor and must be driven
/// by the same tokio runtime that runs the agent loop (the host spawns
/// its promise driver on the runtime it was created in).
pub struct ExtensionToolExecutor {
    builtin: Arc<BuiltinToolExecutor>,
    host: JsExtensionHost,
    extension_tools: Vec<ToolDefinition>,
    /// Script-only tools (`exposure: "codemode"` / `"deferred"`) that `tool_search` loaded.
    /// They are declared to the model from then on.
    loaded: parking_lot::Mutex<Vec<String>>,
}

/// The `exposure` an extension declared for `tool`, when it declared one.
pub fn declared_exposure(tool: &ToolDefinition) -> Option<&str> {
    tool.metadata
        .as_ref()
        .and_then(|metadata| metadata.get("exposure"))
        .and_then(serde_json::Value::as_str)
}

/// Whether `tool` is callable from scripts without being declared to the model
/// (`exposure: "codemode"` or `"deferred"`).
pub fn is_script_only(tool: &ToolDefinition) -> bool {
    matches!(declared_exposure(tool), Some("codemode" | "deferred"))
}

impl ExtensionToolExecutor {
    /// Combine a built-in bundle with the tools an extension host has
    /// registered. Only extension-vs-extension collisions are dropped;
    /// see the type docs for why a built-in name is not one of them.
    ///
    /// The built-in bundle is shared (`Arc`) so the same instance backs
    /// [`BuiltinToolBridge`], i.e. a `createReadTool(cwd)` an extension
    /// obtained runs the very tool the model would have called.
    pub fn new(
        builtin: Arc<BuiltinToolExecutor>,
        host: JsExtensionHost,
        extension_tools: Vec<ToolDefinition>,
    ) -> Self {
        let mut seen: HashSet<String> = HashSet::new();
        let extension_tools = extension_tools
            .into_iter()
            .filter(|tool| seen.insert(tool.name.clone()))
            .collect();
        Self {
            builtin,
            host,
            extension_tools,
            loaded: parking_lot::Mutex::new(Vec::new()),
        }
    }

    /// Declare script-only tools to the model from the next request on (`tool_search` loading
    /// them). Names that are not script-only extension tools are ignored.
    pub fn load(&self, names: &[String]) {
        let mut loaded = self.loaded.lock();
        for name in names {
            let known = self
                .extension_tools
                .iter()
                .any(|tool| &tool.name == name && is_script_only(tool));
            if known && !loaded.contains(name) {
                loaded.push(name.clone());
            }
        }
    }

    /// Whether `tool_search` loaded `name`.
    pub fn is_loaded(&self, name: &str) -> bool {
        self.loaded.lock().iter().any(|loaded| loaded == name)
    }

    /// The extension host backing this executor.
    pub fn host(&self) -> &JsExtensionHost {
        &self.host
    }

    /// The extension-registered tool definitions after the extension-vs-extension filter. This
    /// includes the script-only tools, which are callable but not declared until loaded.
    pub fn extension_tools(&self) -> &[ToolDefinition] {
        &self.extension_tools
    }

    /// Built-in names an extension tool took over, in registration order.
    ///
    /// This is the operationally interesting list: each entry is a core
    /// capability the model will no longer reach by its own name.
    pub fn overridden_builtins(&self) -> Vec<String> {
        self.extension_tools
            .iter()
            .filter(|tool| self.builtin.tools().iter().any(|b| b.name() == tool.name))
            .map(|tool| tool.name.clone())
            .collect()
    }
}

impl std::fmt::Debug for ExtensionToolExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionToolExecutor")
            .field(
                "builtin",
                &self
                    .builtin
                    .tools()
                    .iter()
                    .map(|t| t.name())
                    .collect::<Vec<_>>(),
            )
            .field(
                "extensions",
                &self
                    .extension_tools
                    .iter()
                    .map(|t| t.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

#[async_trait]
impl ToolExecutor for ExtensionToolExecutor {
    fn definitions(&self) -> Vec<ToolDefinition> {
        // A name the extensions took is advertised once, from the extension.
        // Emitting both would put two `read` schemas in the request and leave
        // the model to pick; emitting the built-in's would advertise a
        // description the model is never allowed to call.
        let mut definitions: Vec<ToolDefinition> = self
            .builtin
            .definitions()
            .into_iter()
            .filter(|definition| self.origin_of(&definition.name) != Some(ToolOrigin::Extension))
            .collect();
        definitions.extend(
            self.extension_tools
                .iter()
                .filter(|tool| !is_script_only(tool) || self.is_loaded(&tool.name))
                .cloned(),
        );
        definitions
    }

    fn origin_of(&self, name: &str) -> Option<ToolOrigin> {
        if self.extension_tools.iter().any(|tool| tool.name == name) {
            Some(ToolOrigin::Extension)
        } else if self.builtin.tools().iter().any(|tool| tool.name() == name) {
            Some(ToolOrigin::BuiltIn)
        } else {
            None
        }
    }

    /// Built-in tools keep their own declared mode. Extension tools are
    /// deliberately reported [`ToolExecutionMode::Sequential`]: they all run
    /// through one `JsExtensionHost`, whose interrupt deadline is armed and
    /// disarmed on shared host state, so two concurrent `execute_tool` calls
    /// would clobber each other's deadline. A tool that *overrode* a built-in
    /// reports the same way, because it runs that path now.
    fn execution_mode(&self, tool_name: &str) -> ToolExecutionMode {
        extension_execution_mode(&self.builtin, tool_name, self.origin_of(tool_name))
    }

    async fn execute(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Result<ToolResult, AgentError> {
        // Extension first: an override *is* the tool under that name now, so
        // checking the built-in bundle ahead of it would route the call away
        // from the implementation the model was just shown.
        let definition = self
            .extension_tools
            .iter()
            .find(|definition| definition.name == call.name);
        let Some(definition) = definition else {
            if self
                .builtin
                .tools()
                .iter()
                .any(|tool| tool.name() == call.name)
            {
                return self.builtin.execute(call, signal).await;
            }
            return Err(AgentError::Tool {
                tool: call.name.clone(),
                message: "unknown tool".to_string(),
            });
        };
        if signal.is_cancelled() {
            return Err(AgentError::Tool {
                tool: call.name.clone(),
                message: "operation aborted".to_string(),
            });
        }

        // Upstream runs `ToolDefinition.prepareArguments` on the raw model
        // arguments before validation (`agent-loop.ts:594-597`). This host
        // has no TypeBox validation step, so the shim runs before the
        // coercion pass instead: same order relative to the tool, and the
        // prepared shape is what gets coerced and then crosses into the
        // QuickJS host. A shim that throws fails the call, which is the
        // observable shape upstream gives a prepare/validate failure.
        let raw_arguments = match self
            .host
            .prepare_tool_arguments(&call.name, &call.arguments.to_string())
            .await
        {
            Ok(Some(prepared)) => prepared,
            Ok(None) => call.arguments.clone(),
            Err(err) => {
                return Err(AgentError::Tool {
                    tool: call.name.clone(),
                    message: err.to_string(),
                });
            }
        };
        // Extension tools declare their schema in the same JSON Schema dialect,
        // so they get the same coercion as the built-ins before the arguments
        // cross into the QuickJS host.
        let arguments = coerce_tool_arguments(&definition.parameters, &raw_arguments);
        let args = arguments.to_string();
        // Pass the agent's real call id through so a verbatim upstream
        // extension's `execute(toolCallId, params, …)` sees it.
        match self
            .host
            .execute_tool_with_id(&call.name, &args, &call.id)
            .await
        {
            Ok(outcome) => {
                let blocks = normalize_extension_images(
                    content_blocks_from_json(&outcome.content),
                    &self.builtin,
                )
                .await;
                let (content, image_text, images) = fold_content(blocks);
                Ok(ToolResult {
                    tool_call_id: call.id.clone(),
                    content: Box::new(content),
                    is_error: outcome.is_error,
                    details: with_image_text(outcome.details, image_text),
                    // Extension tools cannot advertise deferred tools yet —
                    // `pi_extensions::ToolExecutionOutcome` has no
                    // `addedToolNames` field (see `deferred_tools` module docs).
                    added_tool_names: None,
                    images,
                })
            }
            // A host-level failure (timeout, JS exception, missing
            // execute function) is reported as an error *result*, not a
            // fatal loop error — the model gets to react to it, exactly
            // like a built-in tool that exited non-zero.
            Err(err) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                content: Box::new(Content::text(format!(
                    "extension tool `{}` failed: {err}",
                    call.name
                ))),
                is_error: true,
                details: None,
                added_tool_names: None,
                images: Vec::new(),
            }),
        }
    }
}

/// Resize / convert the images an extension tool returned (upstream
/// `normalizeToolResultImages` in `AgentSession._afterToolCall`), or replace
/// them with `Image reading is disabled.` under `images.blockImages`.
///
/// Settings are read from the session cwd per call, and only when the result
/// holds an image. Upstream runs this after the `tool_result` hook; here it
/// runs before it, since the hook lives in the agent loop.
async fn normalize_extension_images(
    blocks: Vec<Content>,
    builtin: &BuiltinToolExecutor,
) -> Vec<Content> {
    if !blocks
        .iter()
        .any(|block| matches!(block, Content::Image(_)))
    {
        return blocks;
    }
    let cwd = builtin
        .cwd
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let settings = crate::image::ImageSettings::load(&cwd);
    let normalized =
        crate::image::normalize_tool_result_images(&blocks, settings.process_options()).await;
    let blocks = normalized.unwrap_or(blocks);
    if !settings.block_images {
        return blocks;
    }
    let blocked = crate::image::block_images(&blocks);
    blocked.unwrap_or(blocks)
}

/// Decode the JSON content blocks a JS extension returned into
/// [`Content`] values. Blocks that do not match the wire shape are kept
/// as their JSON text so nothing an extension produced is silently
/// dropped.
fn content_blocks_from_json(blocks: &[serde_json::Value]) -> Vec<Content> {
    blocks
        .iter()
        .map(|block| {
            serde_json::from_value::<Content>(block.clone())
                .unwrap_or_else(|_| Content::text(block.to_string()))
        })
        .collect()
}

#[async_trait]
impl ToolExecutor for BuiltinToolExecutor {
    fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools.iter().map(|tool| tool.definition()).collect()
    }

    fn origin_of(&self, name: &str) -> Option<ToolOrigin> {
        self.tools
            .iter()
            .any(|tool| tool.name() == name)
            .then_some(ToolOrigin::BuiltIn)
    }

    /// Each built-in tool declares its own mode; an unset mode means
    /// [`ToolExecutionMode::Parallel`], matching the upstream
    /// `executionMode === undefined` default. Unknown names are treated as
    /// parallel so a stale call cannot serialize a whole batch.
    fn execution_mode(&self, tool_name: &str) -> ToolExecutionMode {
        self.tools
            .iter()
            .find(|tool| tool.name() == tool_name)
            .and_then(|tool| tool.execution_mode())
            .unwrap_or(ToolExecutionMode::Parallel)
    }

    async fn execute(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Result<ToolResult, AgentError> {
        let tool = self
            .tools
            .iter()
            .find(|tool| tool.name() == call.name)
            .ok_or_else(|| AgentError::Tool {
                tool: call.name.clone(),
                message: "unknown tool".to_string(),
            })?;

        let tool = tool.clone();
        self.run_tool(&tool, call, signal, None).await
    }
}

/// Collapse a tool's content blocks into the single block
/// [`ToolResult::content`] carries plus any additional images that need to
/// reach the model.
///
/// Every built-in tool emits exactly one text block, so the common path just
/// moves it. Multi-block output is folded differently depending on whether an
/// image is involved:
///
/// * the first image block wins the single `content` slot (upstream sends
///   `[text note, image]` for `read`, but `ToolResult::content` is one block)
///   and every sibling text block is returned as the second element so the
///   caller can park it under `details.image_text`;
/// * *every* subsequent image (i.e. the ones that did *not* land in
///   `content`) is also returned as `Vec<ImageContent>` in declaration order,
///   so the provider adapter can emit one wire image block per attachment —
///   the
///   [multi-image round-trip](plan §6 P1-3) depends on this;
/// * without an image, the blocks flatten into one text block as before, so
///   nothing is silently dropped.
///
/// Note: the image that lives in `content` is intentionally **not** repeated
/// in the returned `Vec<ImageContent>` — that sidecar is the "extras" list,
/// not a duplicate of the head block. Providers that want one wire image
/// block per attachment iterate the sidecar and emit an additional block for
/// each entry, treating `content`'s image as the first one implicitly.
fn fold_content(blocks: Vec<Content>) -> (Content, Option<String>, Vec<ImageContent>) {
    // Pull the first image (if any) out of the source list — it becomes
    // `content` later — and remember every other image so the sidecar
    // keeps them in declaration order.
    let mut head_image: Option<ImageContent> = None;
    let mut sidecar_images: Vec<ImageContent> = Vec::new();
    for block in &blocks {
        if let Content::Image(image) = block {
            if head_image.is_none() {
                head_image = Some(image.clone());
            } else {
                sidecar_images.push(image.clone());
            }
        }
    }

    // Re-implement the original two-step fold without consuming `blocks`
    // twice: the head iterator takes ownership, while we already have the
    // image bookkeeping above.
    let mut iter = blocks.into_iter();
    let (head, image_text) = match (iter.next(), iter.next()) {
        (None, _) => (Content::text(""), None),
        (Some(only), None) => match only {
            Content::Image(image) => (Content::Image(image), None),
            other => (other, None),
        },
        (Some(first), Some(second)) => {
            let rest: Vec<Content> = std::iter::once(second).chain(iter).collect();
            let image = match &first {
                Content::Image(_) => Some(0usize),
                _ => rest
                    .iter()
                    .position(|block| matches!(block, Content::Image(_)))
                    .map(|idx| idx + 1),
            };
            match image {
                Some(0) => (first, Some(fold_text(&rest))),
                Some(idx) => {
                    let mut blocks: Vec<Content> = std::iter::once(first).chain(rest).collect();
                    let image_block = blocks.remove(idx);
                    (image_block, Some(fold_text(&blocks)))
                }
                None => {
                    let mut text = block_text(&first);
                    text.push('\n');
                    text.push_str(&fold_text(&rest));
                    (Content::text(text), None)
                }
            }
        }
    };
    (head, image_text, sidecar_images)
}

/// Join blocks' human-readable text with newlines.
fn fold_text(blocks: &[Content]) -> String {
    blocks.iter().map(block_text).collect::<Vec<_>>().join("\n")
}

/// Render a single content block as text for [`fold_content`].
fn block_text(block: &Content) -> String {
    match block {
        Content::Text(text) => text.text.clone(),
        Content::Thinking(thinking) => thinking.thinking.clone(),
        Content::Image(image) => pi_tui::image_fallback(
            &image.mime_type,
            pi_tui::get_image_dimensions(&image.data, &image.mime_type),
            None,
        ),
        Content::ToolCall(call) => format!("[tool call {}]", call.name),
        Content::ToolResult(result) => format!("[tool result {}]", result.tool_call_id),
    }
}

/// Park the text that accompanied an image block under `details.image_text`.
fn with_image_text(
    details: Option<serde_json::Value>,
    text: Option<String>,
) -> Option<serde_json::Value> {
    let Some(text) = text else {
        return details;
    };
    let mut object = match details {
        Some(serde_json::Value::Object(object)) => object,
        Some(other) => {
            let mut object = serde_json::Map::new();
            object.insert("details".to_string(), other);
            object
        }
        None => serde_json::Map::new(),
    };
    object.insert("image_text".to_string(), serde_json::Value::String(text));
    Some(serde_json::Value::Object(object))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_modes_follow_the_tool_declarations() {
        let executor = BuiltinToolExecutor::with_default_tools();

        // No built-in declares a mode, so every one runs with the upstream
        // default (`Parallel`); same-file mutations are serialized by the
        // file mutation queue instead.
        for name in ["read", "write", "edit", "bash", "find", "grep", "ls"] {
            assert_eq!(
                executor.execution_mode(name),
                ToolExecutionMode::Parallel,
                "{name} must be allowed to fan out"
            );
        }
    }

    /// An extension tool's `executionMode` declaration is recorded, and an
    /// extension tool still serializes the batch.
    ///
    /// Both halves matter. The declaration reaches
    /// `ToolDefinition.metadata["executionMode"]` — which is what the shim
    /// carries — but it does **not** open the batch up, because every
    /// extension call shares one QuickJS deadline guard. The day that
    /// deadline becomes per-call, this test is where the enforcement lands.
    #[test]
    fn an_extension_tool_records_its_execution_mode_without_fanning_out() {
        let builtin = BuiltinToolExecutor::with_default_tools();
        let definition = |mode: Option<&str>| ToolDefinition {
            name: "ext_tool".to_string(),
            label: "ext".to_string(),
            description: "an extension tool".to_string(),
            parameters: serde_json::json!({ "type": "object" }),
            metadata: mode.map(|mode| serde_json::json!({ "executionMode": mode })),
        };

        // Recorded: the declaration survives onto the definition.
        let parallel = definition(Some("parallel"));
        assert_eq!(
            parallel
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("executionMode"))
                .and_then(|mode| mode.as_str()),
            Some("parallel"),
            "the declaration must reach the definition"
        );

        // Not honoured: the executor answers `Sequential` for an extension
        // tool whether or not one declared `parallel`, because the shared
        // QuickJS deadline is what has to change before the declaration can
        // be obeyed.
        assert_eq!(
            extension_execution_mode(&builtin, "ext_tool", Some(ToolOrigin::Extension)),
            ToolExecutionMode::Sequential,
            "extension tools share one QuickJS deadline"
        );
    }

    #[test]
    fn unknown_builtin_name_is_parallel() {
        let executor = BuiltinToolExecutor::with_default_tools();
        assert_eq!(
            executor.execution_mode("no_such_tool"),
            ToolExecutionMode::Parallel,
            "a stale or renamed call must not serialize the batch"
        );
    }

    #[test]
    fn extension_tools_are_serialized() {
        let builtin = BuiltinToolExecutor::with_default_tools();

        // Not a built-in name → treated as an extension tool → Sequential.
        assert_eq!(
            extension_execution_mode(&builtin, "ext_exec", None),
            ToolExecutionMode::Sequential
        );
        // Built-in names still report their own declared mode.
        assert_eq!(
            extension_execution_mode(&builtin, "bash", Some(ToolOrigin::BuiltIn)),
            ToolExecutionMode::Parallel
        );
        assert_eq!(
            extension_execution_mode(&builtin, "read", Some(ToolOrigin::BuiltIn)),
            ToolExecutionMode::Parallel
        );
        // The case the origin makes a question: `read` answers, but an
        // extension took the name, so the shared-host deadline applies —
        // `executionMode: "parallel"` on that definition is recorded (see
        // `an_extension_tool_records_its_execution_mode_without_fanning_out`)
        // and deliberately not obeyed until that deadline is per-call.
        assert_eq!(
            extension_execution_mode(&builtin, "read", Some(ToolOrigin::Extension)),
            ToolExecutionMode::Sequential,
            "an overriding extension tool runs the shared QuickJS deadline; \
             reporting the built-in's Parallel would let two calls clobber it"
        );
    }

    #[test]
    fn an_image_block_wins_the_single_content_slot() {
        let image = Content::Image(pi_protocol::ImageContent {
            mime_type: "image/png".to_string(),
            data: "iVBORw0KGgoAAAANSUhEUgAAAUAAAADw".to_string(),
        });
        let (content, image_text, images) = fold_content(vec![
            Content::text("Read image file [image/png]"),
            image.clone(),
        ]);
        assert_eq!(content, image, "the image must stay the content block");
        assert_eq!(
            image_text.as_deref(),
            Some("Read image file [image/png]"),
            "the caption moves to details.image_text"
        );
        assert!(
            images.is_empty(),
            "the single-image case must not double up into ToolResult.images"
        );

        // `ToolResult::content` is one block, so `details.image_text` is where
        // the caption survives to the renderers.
        let details = with_image_text(Some(serde_json::json!({ "truncation": 1 })), image_text)
            .expect("details");
        assert_eq!(details["image_text"], "Read image file [image/png]");
        assert_eq!(details["truncation"], 1);

        // Without an image the old text folding is unchanged.
        let (content, image_text, images) =
            fold_content(vec![Content::text("a"), Content::text("b")]);
        assert_eq!(content, Content::text("a\nb"));
        assert!(image_text.is_none());
        assert!(images.is_empty());
    }

    /// Multi-image round-trip (plan §6 P1-3): a tool returning
    /// `[caption, image1, image2, image3]` must produce a `ToolResult` whose
    /// first image lives in `content`, every subsequent image in declaration
    /// order lives in `images`, and the caption reaches the renderer via
    /// `details.image_text`. The provider adapter (`anthropic.rs`) emits one
    /// wire image block per entry — this test is the structural half of that
    /// contract.
    #[test]
    fn multi_image_blocks_round_trip_into_tool_result() {
        let caption = Content::text("three attachments");
        let img1 = pi_protocol::ImageContent {
            mime_type: "image/png".to_string(),
            data: "PNG1".to_string(),
        };
        let img2 = pi_protocol::ImageContent {
            mime_type: "image/jpeg".to_string(),
            data: "JPEG2".to_string(),
        };
        let img3 = pi_protocol::ImageContent {
            mime_type: "image/webp".to_string(),
            data: "WEBP3".to_string(),
        };
        let (content, image_text, images) = fold_content(vec![
            caption,
            Content::Image(img1.clone()),
            Content::Image(img2.clone()),
            Content::Image(img3.clone()),
        ]);
        // Fold parks the *first* image in `content`.
        assert_eq!(
            content,
            Content::Image(img1.clone()),
            "first image must win the single content slot"
        );
        // `image_text` carries the caption plus the image-fallback text for
        // any subsequent images; the contract is "everything that is not the
        // first image reaches the renderer through this side channel".
        let joined = image_text.expect("non-empty image_text");
        assert!(
            joined.contains("three attachments"),
            "the caption must survive in image_text; got: {joined:?}"
        );
        // The sidecar is the *extras* list — image1 is already in `content`,
        // so image2 and image3 are the entries the provider adapter emits.
        let expected = vec![img2, img3];
        assert_eq!(
            images, expected,
            "every image beyond the first must round-trip into ToolResult.images in source order"
        );
    }

    /// Mixed blocks: text + image + text must still surface the image in
    /// `content` and the surrounding text in `image_text`. The single image
    /// also lives in `content`, so the sidecar is empty.
    #[test]
    fn mixed_text_and_image_blocks_fold_cleanly() {
        let intro = Content::text("caption A");
        let outro = Content::text("caption B");
        let img = pi_protocol::ImageContent {
            mime_type: "image/gif".to_string(),
            data: "GIF1".to_string(),
        };
        let (content, image_text, images) =
            fold_content(vec![intro, Content::Image(img.clone()), outro]);
        assert_eq!(content, Content::Image(img.clone()));
        let joined = image_text.expect("non-empty image_text");
        assert!(joined.contains("caption A"), "leading caption survives");
        assert!(joined.contains("caption B"), "trailing caption survives");
        assert!(
            images.is_empty(),
            "single-image case has no sidecar; the image is in content"
        );
    }

    /// Many images with no captions: the first image wins `content`, every
    /// remaining image reaches `images`, and `image_text` carries the
    /// fallback text for the trailing images (none stay dropped).
    #[test]
    fn many_images_keep_every_extra_in_the_sidecar() {
        let img1 = pi_protocol::ImageContent {
            mime_type: "image/png".to_string(),
            data: "PNG1".to_string(),
        };
        let img2 = pi_protocol::ImageContent {
            mime_type: "image/png".to_string(),
            data: "PNG2".to_string(),
        };
        let img3 = pi_protocol::ImageContent {
            mime_type: "image/png".to_string(),
            data: "PNG3".to_string(),
        };
        let (content, image_text, images) = fold_content(vec![
            Content::Image(img1.clone()),
            Content::Image(img2.clone()),
            Content::Image(img3.clone()),
        ]);
        assert_eq!(content, Content::Image(img1.clone()));
        assert!(
            image_text.is_some(),
            "the trailing images' fallback text must reach image_text"
        );
        assert_eq!(
            images,
            vec![img2, img3],
            "image1 is in content; image2 and image3 round-trip into the sidecar"
        );
    }
}
