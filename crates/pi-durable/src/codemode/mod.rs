//! Durable code mode: a tool that runs model-written JavaScript in a QuickJS sandbox ([`pi_codemode`]), whose script
//! survives a restart. Port of `packages/durable/src/codemode`.
//!
//! Problem: a script is in-memory VM state. A restart while
//!
//! ```js
//! const results = await Promise.all(paths.map((path) => tools.read({ path })));
//! ```
//!
//! waits for the last of 200 reads would lose the script and every read it made.
//!
//! Solution: deterministic replay ([`pi_codemode::CodemodeSandbox::start`]). The VM only runs when the host hands it a
//! result; given the same start data, clock, seed, and results in the same order, it makes the same calls with the same
//! arguments. The tool is replay-safe: after a restart, `execute()` runs again, starts the script again from the stored
//! start data, and hands it the results it got before, in the order it got them, from a journal written before each
//! delivery. Nested tool calls reattach to their tasks by key (`c<VM call id>`), so they never run twice unless their
//! own replay policy reruns them; their results come from the nested-call document. Then the script continues live.
//!
//! Documents, scoped to the code mode call's task and gone when it settles:
//! - `pi.codemode.run`: the start data, written once before the VM starts, and the outcome, written once when the call
//!   decides it (with the store writes, in one transaction), so a rerun after that returns it without a VM.
//! - `pi.codemode.journal`: one entry per delivered result, in delivery order: the VM call ID, the clock value, the
//!   calls the VM had issued after processing it (once acknowledged), and a global's outcome, which nothing else
//!   stores.
//!
//! Each result's acknowledged call count is recorded with the next journal commit, or at once when the VM has
//! processed everything delivered: a script waiting on a long call is where a restart usually finds it. A sequential
//! script therefore costs one journal commit and one count commit per result, on top of its nested calls' own; that is
//! the price of checking the most common crash point.
//!
//! A call is launched only once the count of calls issued in the drain that made it is committed. So every key an
//! earlier attempt admitted is at most its last recorded count; a replay checks every recorded count, so when it
//! releases its calls it has made every call an earlier attempt could have admitted, and later calls are new.
//!
//! A rerun refuses to replay (no new nested calls; nested calls admitted earlier may still resume on their own and are
//! aborted by the call's cleanup) when this module's version or the VM's fingerprint changed, when the deadline passed,
//! or when the script diverges: it makes another call, or calls in another order, than the journal says. Each ends the
//! call with an error result.
//!
//! Deviations from the TypeScript module (see `docs/DURABLE_PORT.md`):
//! - `models.*` needs a [`CodemodeModels`] in [`CodemodeToolOptions::models`]; [`crate::harness::HarnessModels`] has no
//!   catalog, classifier or image calls.
//! - The harness's `ExecutionEnv` is a marker trait; the result's files are written through an [`EnvHandle`] the host
//!   returns from `HarnessOptions::env`. Without one the full output and images are not saved (the result says so).
//! - A tool declaration has no `constrainedSampling` field in this harness, so the script grammar
//!   ([`pi_codemode::CODEMODE_SOURCE_GRAMMAR`]) is not attached to the tool.

use std::any::Any;
use std::sync::Arc;

use futures::future::BoxFuture;
use pi_chord::context::Context;
use pi_codemode::{CodemodeRun, CodemodeSandbox};
use serde_json::{json, Value};

use crate::env::ExecutionEnv as FileEnv;
use crate::error::Result;
use crate::harness::{
    section, Caller, ExecutionEnv, Extension, Replay, ToolExecutionApi, ToolOutputLimits,
    ToolRegistration,
};

pub mod call;
pub mod describe;
pub mod docs;
pub mod models;
pub mod output;

pub use describe::{
    codemode_description, codemode_section, CodemodeNamespace, DEFAULT_CODEMODE_INLINE_BUDGET,
};
pub use docs::{
    codemode_journal_doc, codemode_run_doc, codemode_store_doc, CodemodeNestedCall,
    CodemodeToolDetails, CODEMODE_MODULE_VERSION, CODEMODE_TOOL_NAME,
};
pub use models::{CodemodeModels, SharedCodemodeModels, CODEMODE_INTERNAL_PREFIX};

/// Function of a global: the arguments the script passed (the argument list for a spread global), the call's api and
/// context; `None` is `undefined`.
pub type GlobalFn = Arc<
    dyn Fn(Option<Value>, ToolExecutionApi, Context) -> BoxFuture<'static, Result<Option<Value>>>
        + Send
        + Sync,
>;

/// A function scripts call as a top-level global; its result is journaled.
#[derive(Clone)]
pub struct CodemodeGlobal {
    /// The global's name.
    pub name: String,
    /// `execute` receives all call arguments as a list instead of the first one.
    pub spread: bool,
    /// The implementation.
    pub execute: GlobalFn,
}

impl CodemodeGlobal {
    /// A global named `name`.
    pub fn new<F, Fut>(name: impl Into<String>, execute: F) -> Self
    where
        F: Fn(Option<Value>, ToolExecutionApi, Context) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Option<Value>>> + Send + 'static,
    {
        CodemodeGlobal {
            name: name.into(),
            spread: false,
            execute: Arc::new(move |args, api, context| Box::pin(execute(args, api, context))),
        }
    }

    /// Receive all call arguments as a list.
    pub fn with_spread(mut self, spread: bool) -> Self {
        self.spread = spread;
        self
    }
}

/// An execution environment as the harness carries it, for the files of code mode results. Return it from
/// `HarnessOptions::env` as `Arc::new(EnvHandle(env))`.
pub struct EnvHandle(pub Arc<dyn FileEnv>);

impl ExecutionEnv for EnvHandle {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Called once per script start with the run, for hosts and tests that watch the VM.
pub type RunStartedFn = Arc<dyn Fn(Arc<CodemodeRun>) + Send + Sync>;

/// Options of the code mode tool and extension.
#[derive(Clone)]
pub struct CodemodeToolOptions {
    /// Runs the scripts: [`CodemodeSandbox::host`] or [`CodemodeSandbox::inline`].
    pub sandbox: Arc<CodemodeSandbox>,
    /// Groups of tools by name prefix, such as MCP servers, for the `codemode` section and tool search.
    pub namespaces: Vec<CodemodeNamespace>,
    /// Estimated tokens the tool declarations in the `codemode` section may use. Default 3000.
    pub inline_budget: Option<usize>,
    /// Gives scripts `models.*`: the model catalog, classifiers, and image generation. Absent: no `models`.
    pub models: Option<SharedCodemodeModels>,
    /// Host functions scripts call as globals.
    pub globals: Vec<CodemodeGlobal>,
    /// Called after each script start.
    pub on_run_started: Option<RunStartedFn>,
}

impl CodemodeToolOptions {
    /// Options with only the sandbox.
    pub fn new(sandbox: Arc<CodemodeSandbox>) -> Self {
        CodemodeToolOptions {
            sandbox,
            namespaces: Vec::new(),
            inline_budget: None,
            models: None,
            globals: Vec::new(),
            on_run_started: None,
        }
    }

    /// Set the namespaces.
    pub fn with_namespaces(mut self, namespaces: Vec<CodemodeNamespace>) -> Self {
        self.namespaces = namespaces;
        self
    }

    /// Set the inline budget.
    pub fn with_inline_budget(mut self, budget: usize) -> Self {
        self.inline_budget = Some(budget);
        self
    }

    /// Give scripts `models.*`.
    pub fn with_models(mut self, models: SharedCodemodeModels) -> Self {
        self.models = Some(models);
        self
    }

    /// Add a global.
    pub fn with_global(mut self, global: CodemodeGlobal) -> Self {
        self.globals.push(global);
        self
    }

    /// Watch script starts.
    pub fn with_run_started(
        mut self,
        hook: impl Fn(Arc<CodemodeRun>) + Send + Sync + 'static,
    ) -> Self {
        self.on_run_started = Some(Arc::new(hook));
        self
    }
}

fn codemode_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {"code": {"type": "string", "description": "Raw JavaScript source."}},
        "required": ["code"]
    })
}

/// The code mode tool. Scripts call the conversation's callable tools as `tools.<name>(args)`.
pub fn create_codemode_tool(options: CodemodeToolOptions) -> ToolRegistration {
    let description = codemode_description(options.models.is_some());
    let mut tool = ToolRegistration::new(
        CODEMODE_TOOL_NAME,
        description,
        codemode_parameters(),
        move |args, api, context| {
            let options = options.clone();
            async move {
                let code = args
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                call::Call::new(options, api, context).execute(&code).await
            }
        },
    );
    tool.output_limits = Some(ToolOutputLimits {
        max_bytes: Some(call::OUTPUT_LIMITS.max_bytes),
        max_lines: Some(call::OUTPUT_LIMITS.max_lines),
        retain: None,
    });
    tool.callers = Some(vec![Caller::Model]);
    tool.replay = Some(Replay::Safe);
    tool
}

/// The `codemode` extension: the code mode tool, and the `codemode` prompt section listing the tools scripts can call.
pub fn create_codemode_extension(options: CodemodeToolOptions) -> Extension {
    let namespaces = options.namespaces.clone();
    let budget = options
        .inline_budget
        .unwrap_or(DEFAULT_CODEMODE_INLINE_BUDGET);
    let model_tools = options
        .models
        .clone()
        .map(models::create_model_tools)
        .unwrap_or_default();
    let mut extension = Extension::new("codemode").with_tool(create_codemode_tool(options));
    for tool in model_tools {
        extension = extension.with_tool(tool);
    }
    extension.with_section(section("codemode", move |input, _context| {
        let namespaces = namespaces.clone();
        async move {
            // Deferred tools are found with `searchTools()`, as the coding agent leaves them out too.
            let listed: Vec<ToolRegistration> = input
                .agent
                .callable
                .iter()
                .filter(|tool| !tool.name.starts_with(CODEMODE_INTERNAL_PREFIX) && !tool.deferred)
                .cloned()
                .collect();
            Ok(codemode_section(&listed, &namespaces, budget))
        }
    }))
}
