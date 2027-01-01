//! The `pi.agent` document, settings resolution and agent resolution. Port of `harness/agent.ts`.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use serde_json::Value;

use super::docs::update_doc;
use super::registry::RegistrySnapshot;
use super::types::*;
use crate::documents::{define_doc, DocToken};
use crate::error::Result;
use crate::ids::ConversationId;
use crate::session::{document_retention, Tx};
use crate::types::{ConversationRecord, DocumentSemantics, ForkPolicy, HistoryPolicy};

/// Default retry policy.
pub fn default_retry_policy() -> ConversationRetryPolicy {
    ConversationRetryPolicy {
        enabled: true,
        max_retries: 3,
        base_delay_ms: 2000,
        max_agent_delay_ms: Some(60000),
    }
}

/// Default compaction policy.
pub fn default_compaction_policy() -> CompactionPolicy {
    CompactionPolicy {
        enabled: true,
        reserve_tokens: 16384,
        keep_recent_tokens: 20000,
        background_tokens: 32768,
    }
}

/// Default progress policy.
pub fn default_progress_policy() -> ProgressPolicy {
    ProgressPolicy {
        partial_interval_ms: 100,
        output_interval_ms: 100,
    }
}

/// The reserved section key of the agent's `instructions`.
pub const INSTRUCTIONS_KEY: &str = "instructions";

static AGENT_DOC: LazyLock<DocToken> = LazyLock::new(|| {
    define_doc(
        "pi.agent",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Rewindable,
            fork: ForkPolicy::AsOf,
        },
        Default::default,
    )
    .checkpoint_when(|_, _, _| true)
    .build()
    .expect("pi.agent definition is valid")
});

/// Built-in agent document; rewindable so forks start from the agent at their fork entry.
pub fn agent_doc() -> &'static DocToken {
    &AGENT_DOC
}

/// Default `settings.context_retention_ms`: ten minutes.
const DEFAULT_CONTEXT_RETENTION_MS: u64 = 600_000;

/// Resolve the host settings: every field over its built-in default, object fields merged.
pub fn resolve_settings(settings: &HarnessSettings) -> Settings {
    let retry = default_retry_policy();
    let compaction = default_compaction_policy();
    let progress = default_progress_policy();
    Settings {
        extensions: settings.extensions.clone(),
        stream: settings.stream.clone().unwrap_or_default(),
        retry: ConversationRetryPolicy {
            enabled: settings.retry.enabled.unwrap_or(retry.enabled),
            max_retries: settings.retry.max_retries.unwrap_or(retry.max_retries),
            base_delay_ms: settings.retry.base_delay_ms.unwrap_or(retry.base_delay_ms),
            max_agent_delay_ms: settings
                .retry
                .max_agent_delay_ms
                .or(retry.max_agent_delay_ms),
        },
        compaction: CompactionPolicy {
            enabled: settings.compaction.enabled.unwrap_or(compaction.enabled),
            reserve_tokens: settings
                .compaction
                .reserve_tokens
                .unwrap_or(compaction.reserve_tokens),
            keep_recent_tokens: settings
                .compaction
                .keep_recent_tokens
                .unwrap_or(compaction.keep_recent_tokens),
            background_tokens: settings
                .compaction
                .background_tokens
                .unwrap_or(compaction.background_tokens),
        },
        progress: ProgressPolicy {
            partial_interval_ms: settings
                .progress
                .partial_interval_ms
                .unwrap_or(progress.partial_interval_ms),
            output_interval_ms: settings
                .progress
                .output_interval_ms
                .unwrap_or(progress.output_interval_ms),
        },
        tool_execution: settings
            .tool_execution
            .unwrap_or(ToolExecutionMode::Parallel),
        steering_mode: settings.steering_mode.unwrap_or(QueueMode::OneAtATime),
        follow_up_mode: settings.follow_up_mode.unwrap_or(QueueMode::OneAtATime),
        context_retention_ms: settings
            .context_retention_ms
            .unwrap_or(DEFAULT_CONTEXT_RETENTION_MS),
        document_retention_ms: document_retention(settings.document_retention_ms),
    }
}

fn names_change(change: &Change<NamesChange>) -> Change<NameSelection> {
    match change {
        Change::Keep => Change::Keep,
        Change::Clear => Change::Clear,
        Change::Set(NamesChange::List(names)) => Change::Set(NameSelection::List(names.clone())),
        Change::Set(NamesChange::Edit { add, remove }) => Change::Set(NameSelection::Edit {
            add: add.clone(),
            remove: remove.clone(),
        }),
    }
}

fn apply<T>(slot: &mut Option<T>, change: Change<T>) {
    match change {
        Change::Keep => {}
        Change::Clear => *slot = None,
        Change::Set(value) => *slot = Some(value),
    }
}

/// Apply one change to a stored agent state.
pub fn apply_change(state: &mut AgentState, change: &AgentChange) {
    apply(&mut state.model, change.model.clone());
    apply(&mut state.thinking_level, change.thinking_level.clone());
    apply(&mut state.extensions, names_change(&change.extensions));
    apply(&mut state.tools, names_change(&change.tools));
    apply(&mut state.model_tools, names_change(&change.model_tools));
    apply(&mut state.instructions, change.instructions.clone());
    apply(&mut state.cwd, change.cwd.clone());
}

/// Apply one change to `pi.agent`: a given field replaces the stored one, `Clear` clears it, `Keep` changes nothing.
pub async fn configure(
    tx: &Tx,
    conversation_id: ConversationId,
    change: &AgentChange,
) -> Result<()> {
    update_doc::<AgentState, _>(tx, agent_doc(), conversation_id, |state| {
        apply_change(state, change)
    })
    .await
}

/// `addTools` of a tool round, applied to `tools` and `modelTools`, so the next request offers the tools.
pub async fn add_tools(tx: &Tx, conversation_id: ConversationId, added: &[String]) -> Result<()> {
    update_doc::<AgentState, _>(tx, agent_doc(), conversation_id, |state| {
        match &mut state.tools {
            Some(NameSelection::List(tools)) => {
                for name in added {
                    if !tools.contains(name) {
                        tools.push(name.clone());
                    }
                }
            }
            Some(NameSelection::Edit {
                remove: Some(remove),
                ..
            }) if remove.iter().any(|name| added.contains(name)) => {
                let remaining: Vec<String> = remove
                    .iter()
                    .filter(|name| !added.contains(name))
                    .cloned()
                    .collect();
                state.tools = Some(NameSelection::Edit {
                    add: None,
                    remove: Some(remaining),
                });
            }
            _ => {}
        }
        match &mut state.model_tools {
            Some(NameSelection::List(model_tools)) => {
                for name in added {
                    if !model_tools.contains(name) {
                        model_tools.push(name.clone());
                    }
                }
            }
            other => {
                let (stored_remove, stored_add) = match other {
                    Some(NameSelection::Edit { add, remove }) => (remove.clone(), add.clone()),
                    _ => (None, None),
                };
                let remove: Vec<String> = stored_remove
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|name| !added.contains(name))
                    .collect();
                let mut add = stored_add.unwrap_or_default();
                for name in added {
                    if !add.contains(name) {
                        add.push(name.clone());
                    }
                }
                *other = Some(NameSelection::Edit {
                    add: Some(add),
                    remove: if remove.is_empty() {
                        None
                    } else {
                        Some(remove)
                    },
                });
            }
        }
    })
    .await
}

/// Built-in part of every Harness commit that creates or forks a conversation, for `pi.agent`: a fork keeps its
/// `asOf` copy; a new task-owned conversation copies the stored agent of its owner task's conversation; a new
/// ownerless one starts empty.
pub async fn create_agent(tx: &Tx, conversation: &ConversationRecord) -> Result<()> {
    if conversation.parent.is_some() {
        return Ok(());
    }
    let agent = tx.doc(agent_doc(), conversation.id).await?;
    let Some(owner) = &conversation.owner else {
        return Ok(());
    };
    let owner_state = tx.doc(agent_doc(), owner.conversation_id).await?.get()?;
    agent.replace(owner_state)?;
    Ok(())
}

/// Handlers of the selected extensions' hooks for a task name, in extension order.
pub fn agent_hooks(agent: &Agent, task_name: &str) -> Vec<HookHandlers> {
    let mut handlers = Vec::new();
    for extension in &agent.extensions {
        for hook in &extension.hooks {
            if hook.task == task_name {
                handlers.push(hook.handlers.clone());
            }
        }
    }
    handlers
}

/// Resolve an agent from its stored state (absent: every field unset), a registry snapshot, and resolved settings. A
/// wrapper that fails or renames drops its target and is reported; a wrapper without a target does nothing.
pub fn resolve_agent(
    state: Option<&AgentState>,
    snapshot: &RegistrySnapshot,
    settings: &Settings,
    report: &dyn Fn(String),
) -> Agent {
    let default_state = AgentState::default();
    let state = state.unwrap_or(&default_state);
    let extensions = select_extensions(state.extensions.as_ref(), snapshot, settings);

    let mut composed: Vec<ToolRegistration> = Vec::new();
    for extension in &extensions {
        for tool in &extension.tools {
            match composed
                .iter()
                .position(|existing| existing.name == tool.name)
            {
                Some(index) => composed[index] = tool.clone(),
                None => composed.push(tool.clone()),
            }
        }
    }
    let mut sections: Vec<PromptSection> = Vec::new();
    for extension in &extensions {
        for section in &extension.sections {
            match sections
                .iter()
                .position(|existing| existing.key == section.key)
            {
                Some(index) => sections[index] = section.clone(),
                None => sections.push(section.clone()),
            }
        }
    }
    for extension in &extensions {
        for wrap in &extension.wraps {
            match wrap {
                Wrap::Tool { tool, wrap } => {
                    if let Some(index) = composed.iter().position(|item| &item.name == tool) {
                        match wrap(&composed[index]) {
                            Ok(wrapped) if wrapped.name == *tool => composed[index] = wrapped,
                            Ok(wrapped) => {
                                composed.remove(index);
                                report(format!("Wrapper renamed {tool} to {}", wrapped.name));
                            }
                            Err(error) => {
                                composed.remove(index);
                                report(error);
                            }
                        }
                    }
                }
                Wrap::Section { section, wrap } => {
                    if let Some(index) = sections.iter().position(|item| &item.key == section) {
                        match wrap(&sections[index]) {
                            Ok(wrapped) if wrapped.key == *section => sections[index] = wrapped,
                            Ok(wrapped) => {
                                sections.remove(index);
                                report(format!("Wrapper renamed {section} to {}", wrapped.key));
                            }
                            Err(error) => {
                                sections.remove(index);
                                report(error);
                            }
                        }
                    }
                }
            }
        }
    }

    let enabled = filter_tools(composed, state.tools.as_ref());
    let model_callable: Vec<ToolRegistration> = enabled
        .iter()
        .filter(|tool| tool.callable_by(Caller::Model))
        .cloned()
        .collect();
    let tools = offered_tools(&model_callable, state.model_tools.as_ref());
    let offered: HashSet<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    let deferred = model_callable
        .iter()
        .filter(|tool| tool.deferred && !offered.contains(tool.name.as_str()))
        .cloned()
        .collect();
    let callable = enabled
        .iter()
        .filter(|tool| tool.callable_by(Caller::Tools))
        .cloned()
        .collect();

    let instructions = state.instructions.clone();
    if let Some(text) = &instructions {
        let text = text.clone();
        sections.push(PromptSection {
            key: INSTRUCTIONS_KEY.to_owned(),
            render: Arc::new(move |_, _| {
                let text = text.clone();
                Box::pin(async move { Ok(Some(text)) })
            }),
            tag: None,
        });
    }

    Agent {
        model: state.model.clone(),
        thinking_level: state
            .thinking_level
            .clone()
            .unwrap_or_else(|| "off".to_owned()),
        extensions,
        tools,
        callable,
        deferred,
        sections,
        instructions,
        cwd: state.cwd.clone(),
    }
}

/// The tools offered to the model, as `AgentState::model_tools` describes.
fn offered_tools(
    tools: &[ToolRegistration],
    filter: Option<&NameSelection>,
) -> Vec<ToolRegistration> {
    if let Some(NameSelection::List(names)) = filter {
        return filter_tools(tools.to_vec(), Some(&NameSelection::List(names.clone())));
    }
    let (remove, add) = match filter {
        Some(NameSelection::Edit { remove, add }) => (
            remove.clone().unwrap_or_default(),
            add.clone().unwrap_or_default(),
        ),
        _ => (Vec::new(), Vec::new()),
    };
    let removed: HashSet<&String> = remove.iter().collect();
    let mut result: Vec<ToolRegistration> = tools
        .iter()
        .filter(|tool| !tool.deferred && !removed.contains(&tool.name))
        .cloned()
        .collect();
    // Loaded deferred tools follow in load order.
    let mut seen = HashSet::new();
    for name in &add {
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(tool) = tools.iter().find(|tool| &tool.name == name) {
            if tool.deferred && !removed.contains(name) {
                result.push(tool.clone());
            }
        }
    }
    result
}

/// `tools` through a stored filter: an array selects exactly its names, in its order; `{ remove }` drops names.
fn filter_tools(
    tools: Vec<ToolRegistration>,
    filter: Option<&NameSelection>,
) -> Vec<ToolRegistration> {
    match filter {
        None => tools,
        Some(NameSelection::List(names)) => {
            let mut seen = HashSet::new();
            names
                .iter()
                .filter(|name| seen.insert((*name).clone()))
                .filter_map(|name| tools.iter().find(|tool| &tool.name == name).cloned())
                .collect()
        }
        Some(NameSelection::Edit { remove, .. }) => {
            let removed: HashSet<&String> = remove.iter().flatten().collect();
            tools
                .into_iter()
                .filter(|tool| !removed.contains(&tool.name))
                .collect()
        }
    }
}

/// Selected installed extensions: the stored array, or the default selection edited by `{ add, remove }`.
fn select_extensions(
    stored: Option<&NameSelection>,
    snapshot: &RegistrySnapshot,
    settings: &Settings,
) -> Vec<Arc<Extension>> {
    let selected: Vec<String> = match stored {
        Some(NameSelection::List(names)) => names.clone(),
        other => {
            let base: Vec<String> = match &settings.extensions {
                Some(extensions) => extensions
                    .iter()
                    .map(|extension| extension.name.clone())
                    .collect(),
                None => snapshot
                    .installed()
                    .iter()
                    .map(|extension| extension.name.clone())
                    .collect(),
            };
            let (add, remove) = match other {
                Some(NameSelection::Edit { add, remove }) => (
                    add.clone().unwrap_or_default(),
                    remove.clone().unwrap_or_default(),
                ),
                _ => (Vec::new(), Vec::new()),
            };
            let removed: HashSet<&String> = remove.iter().collect();
            base.into_iter()
                .chain(add)
                .filter(|name| !removed.contains(name))
                .collect()
        }
    };
    let mut seen = HashSet::new();
    let mut extensions = Vec::new();
    for name in selected {
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(extension) = snapshot.extension(&name) {
            extensions.push(extension);
        }
    }
    extensions
}

/// A JSON string value.
pub fn json_string(text: &str) -> Value {
    Value::String(text.to_owned())
}
