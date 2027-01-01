//! Executable task definitions. Port of `tasks.ts` and `types.ts` lines 136-271 (`TaskDefinition`, `Task`,
//! `PhaseHandler`, `NextTaskState`).
//!
//! The TypeScript package types a task by input, checkpoint, result and hook generics; the Rust definition is
//! erased to JSON, like the stored record, and tasks (de)serialize their own input and checkpoint types with serde.
//! Hook objects are the traits of [`super::types`], carried in [`super::types::HookHandlers`].

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use pi_chord::context::Context;
use serde::Serialize;
use serde_json::Value;

use super::runtime::TaskRuntime;
use crate::error::{Error, Result};
use crate::ids::TaskId;
use crate::types::{JoinPolicy, TaskOutcome, TaskRecord, TaskSpec};

/// Live task record reserved by one invocation. Its state is `running`.
pub type RunningTask = TaskRecord;

/// Next state a task commits for itself: a replacement checkpoint, a wait, or its outcome. A returned `Terminal`
/// state is stored as `completing` while ordinary owned work below the task is live.
#[derive(Clone, Debug, PartialEq)]
pub enum NextTaskState {
    /// Keep running from this checkpoint.
    Running {
        /// The checkpoint.
        checkpoint: Value,
    },
    /// Park until every task in `on` is terminal.
    Waiting {
        /// The checkpoint to resume at.
        checkpoint: Value,
        /// Awaited tasks.
        on: Vec<TaskId>,
        /// Failure policy.
        policy: JoinPolicy,
    },
    /// Settle with an outcome.
    Terminal {
        /// The outcome.
        outcome: TaskOutcome,
    },
}

impl NextTaskState {
    /// `Running` with a serializable checkpoint.
    pub fn running(checkpoint: &impl Serialize) -> Result<Self> {
        Ok(NextTaskState::Running {
            checkpoint: serde_json::to_value(checkpoint)?,
        })
    }

    /// `Waiting` with a serializable checkpoint.
    pub fn waiting(
        checkpoint: &impl Serialize,
        on: Vec<TaskId>,
        policy: JoinPolicy,
    ) -> Result<Self> {
        Ok(NextTaskState::Waiting {
            checkpoint: serde_json::to_value(checkpoint)?,
            on,
            policy,
        })
    }

    /// `Terminal` completed with a serializable result.
    pub fn completed(result: &impl Serialize) -> Result<Self> {
        Ok(NextTaskState::Terminal {
            outcome: TaskOutcome::Completed {
                result: serde_json::to_value(result)?,
            },
        })
    }

    /// `Terminal` aborted.
    pub fn aborted(reason: Option<String>) -> Self {
        NextTaskState::Terminal {
            outcome: TaskOutcome::Aborted {
                reason,
                result: None,
            },
        }
    }
}

/// Runs one checkpoint phase. It must commit a changed checkpoint or a terminal outcome through
/// [`TaskRuntime::commit`]; returning without durable progress faults the task.
pub type PhaseHandler =
    Arc<dyn Fn(RunningTask, TaskRuntime, Context) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// Converts a record stored by an older version: `(input, checkpoint, from_version)` to `(input, checkpoint)`.
pub type MigrateFn = Arc<dyn Fn(&Value, &Value, u32) -> Result<(Value, Value)> + Send + Sync>;

/// First durable checkpoint of a new task.
pub type InitialFn = Arc<dyn Fn(&Value) -> Result<Value> + Send + Sync>;

/// Executable durable state machine definition, registered in the registry by `name`.
pub struct TaskDefinition {
    /// Registered task kind persisted in `TaskRecord::kind`.
    pub name: String,
    /// Definition version persisted with live input and checkpoints.
    pub version: u32,
    /// First durable checkpoint for a newly created task.
    pub initial: InitialFn,
    /// Phase handlers by `checkpoint.phase`.
    pub phases: HashMap<String, PhaseHandler>,
    /// Runs in a fresh invocation after an abort mark and must commit a terminal outcome.
    pub abort: PhaseHandler,
    /// Convert a record stored by any older supported version; runs at reservation.
    pub migrate: Option<MigrateFn>,
}

/// Typed executable task definition (`defineTask`). Cheap to clone; clones are the same definition.
#[derive(Clone)]
pub struct Task {
    /// The definition.
    pub definition: Arc<TaskDefinition>,
}

impl Task {
    /// Whether two handles are the same definition object.
    pub fn same(&self, other: &Task) -> bool {
        Arc::ptr_eq(&self.definition, &other.definition)
    }
}

impl TaskSpec for Task {
    fn name(&self) -> &str {
        &self.definition.name
    }

    fn version(&self) -> u32 {
        self.definition.version
    }

    fn initial(&self, input: &Value) -> Result<Value> {
        (self.definition.initial)(input)
    }
}

/// Builder of a [`Task`].
pub struct TaskBuilder {
    definition: TaskDefinition,
}

/// Define an executable task (`defineTask`). Register it in an extension so a Harness can run tasks of its kind.
pub fn define_task<F, Fut>(
    name: impl Into<String>,
    version: u32,
    initial: impl Fn(&Value) -> Result<Value> + Send + Sync + 'static,
    abort: F,
) -> TaskBuilder
where
    F: Fn(RunningTask, TaskRuntime, Context) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<()>> + Send + 'static,
{
    TaskBuilder {
        definition: TaskDefinition {
            name: name.into(),
            version,
            initial: Arc::new(initial),
            phases: HashMap::new(),
            abort: Arc::new(move |task, runtime, context| Box::pin(abort(task, runtime, context))),
            migrate: None,
        },
    }
}

impl TaskBuilder {
    /// Add the handler of `phase`.
    pub fn phase<F, Fut>(mut self, phase: &str, handler: F) -> Self
    where
        F: Fn(RunningTask, TaskRuntime, Context) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<()>> + Send + 'static,
    {
        self.definition.phases.insert(
            phase.to_owned(),
            Arc::new(move |task, runtime, context| Box::pin(handler(task, runtime, context))),
        );
        self
    }

    /// Convert records of older versions.
    pub fn migrate(
        mut self,
        migrate: impl Fn(&Value, &Value, u32) -> Result<(Value, Value)> + Send + Sync + 'static,
    ) -> Self {
        self.definition.migrate = Some(Arc::new(migrate));
        self
    }

    /// Finish the definition.
    pub fn build(self) -> Task {
        Task {
            definition: Arc::new(self.definition),
        }
    }
}

/// The checkpoint of a running record, or an error when it is not `running`.
pub fn checkpoint_of(task: &TaskRecord) -> &Value {
    match &task.state {
        crate::types::TaskState::Pending { checkpoint }
        | crate::types::TaskState::Running { checkpoint }
        | crate::types::TaskState::Waiting { checkpoint, .. } => checkpoint,
        _ => &Value::Null,
    }
}

/// Deserialize a running task's input.
pub fn input_of<T: serde::de::DeserializeOwned>(task: &TaskRecord) -> Result<T> {
    serde_json::from_value(task.input.clone())
        .map_err(|error| Error::msg(format!("Task {} has an invalid input: {error}", task.id)))
}

/// Deserialize a running task's checkpoint.
pub fn state_of<T: serde::de::DeserializeOwned>(task: &TaskRecord) -> Result<T> {
    serde_json::from_value(checkpoint_of(task).clone()).map_err(|error| {
        Error::msg(format!(
            "Task {} has an invalid checkpoint: {error}",
            task.id
        ))
    })
}
