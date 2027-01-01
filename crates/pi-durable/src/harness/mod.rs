//! Harness layer: conversations, submissions, durable tasks (generation, tools, compaction), prompts and live state
//! over the Session kernel. Port of `packages/durable/src/harness/**`; see `docs/DURABLE_PORT.md` for what is not
//! ported.

pub mod agent;
pub mod coerce;
pub mod compaction;
pub mod context;
pub mod define;
pub mod docs;
pub mod events;
pub mod generation;
pub mod harness;
pub mod inbox;
pub mod live;
pub mod messages;
pub mod models;
pub mod output;
pub mod prompt;
pub mod provider;
pub mod registry;
pub mod runtime;
pub mod scheduler;
pub mod submissions;
pub mod task;
pub mod task_graph;
pub mod tool;
pub mod types;
pub mod usage;
pub mod util;
pub mod view;

pub use define::{
    compaction_hook, custom_hook, generation_hook, section, tool_hook, wrap_section, wrap_tool,
};
pub use events::{watch_events, AgentEvent, AgentEventStream};
pub use harness::{BoundSubmission, Conversation, ConversationHandle, Harness};
pub use models::{HarnessModels, ModelInfo, Models, PiAiModels, StreamOptions};
pub use registry::{Registry, RegistrySnapshot};
pub use runtime::TaskRuntime;
pub use submissions::{AbortResult, Submission, Submissions};
pub use task::{define_task, NextTaskState, PhaseHandler, Task, TaskDefinition};
pub use task_graph::{TaskGraph, TaskGraphNode, TaskGraphState, TaskGraphView};
pub use tool::ToolExecutionApi;
pub use types::*;
pub use view::{ConversationView, ConversationViews};
