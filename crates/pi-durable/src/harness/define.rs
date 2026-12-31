//! Constructors for extensions and what they hold. Port of `harness/define.ts`; Rust uses builder methods on
//! [`Extension`] and free functions for sections, hooks, and wrappers.

use std::any::Any;
use std::sync::Arc;

use pi_chord::context::Context;

use super::task::Task;
use super::types::{
    CompactionHooks, Extension, GenerationHooks, HookHandlers, HookRegistration, PromptInput,
    PromptSection, ToolHooks, ToolRegistration, Wrap,
};
use crate::error::Result;

impl Extension {
    /// Add a tool.
    pub fn with_tool(mut self, tool: ToolRegistration) -> Self {
        self.tools.push(tool);
        self
    }

    /// Add a prompt section.
    pub fn with_section(mut self, section: PromptSection) -> Self {
        self.sections.push(section);
        self
    }

    /// Add a hook registration.
    pub fn with_hook(mut self, hook: HookRegistration) -> Self {
        self.hooks.push(hook);
        self
    }

    /// Add a wrapper.
    pub fn with_wrap(mut self, wrap: Wrap) -> Self {
        self.wraps.push(wrap);
        self
    }

    /// Add a task definition.
    pub fn with_task(mut self, task: Task) -> Self {
        self.tasks.push(task);
        self
    }
}

/// A prompt section rendered by `render`; `None` omits it.
pub fn section<F, Fut>(key: impl Into<String>, render: F) -> PromptSection
where
    F: Fn(PromptInput, Context) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Option<String>>> + Send + 'static,
{
    PromptSection {
        key: key.into(),
        render: Arc::new(move |input, context| Box::pin(render(input, context))),
        tag: None,
    }
}

/// Hooks of `pi.generation`.
pub fn generation_hook(handlers: impl GenerationHooks + 'static) -> HookRegistration {
    HookRegistration {
        task: "pi.generation".into(),
        handlers: HookHandlers::Generation(Arc::new(handlers)),
    }
}

/// Hooks of `pi.tool`.
pub fn tool_hook(handlers: impl ToolHooks + 'static) -> HookRegistration {
    HookRegistration {
        task: "pi.tool".into(),
        handlers: HookHandlers::Tool(Arc::new(handlers)),
    }
}

/// Hooks of `pi.compaction`.
pub fn compaction_hook(handlers: impl CompactionHooks + 'static) -> HookRegistration {
    HookRegistration {
        task: "pi.compaction".into(),
        handlers: HookHandlers::Compaction(Arc::new(handlers)),
    }
}

/// Hooks of a custom task, an object its phases downcast.
pub fn custom_hook(task: &Task, handlers: Arc<dyn Any + Send + Sync>) -> HookRegistration {
    HookRegistration {
        task: task.definition.name.clone(),
        handlers: HookHandlers::Custom(handlers),
    }
}

/// Wrap the tool named `tool` where the extension is selected; an `Err` drops it and is reported.
pub fn wrap_tool(
    tool: impl Into<String>,
    wrap: impl Fn(&ToolRegistration) -> std::result::Result<ToolRegistration, String>
        + Send
        + Sync
        + 'static,
) -> Wrap {
    Wrap::Tool {
        tool: tool.into(),
        wrap: Arc::new(wrap),
    }
}

/// Wrap the section `section`; an `Err` drops it and is reported.
pub fn wrap_section(
    section: impl Into<String>,
    wrap: impl Fn(&PromptSection) -> std::result::Result<PromptSection, String> + Send + Sync + 'static,
) -> Wrap {
    Wrap::Section {
        section: section.into(),
        wrap: Arc::new(wrap),
    }
}
