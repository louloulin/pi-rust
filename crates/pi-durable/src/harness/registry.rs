//! Application-owned registry of extensions. Port of `harness/registry.ts`.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;

use super::agent::INSTRUCTIONS_KEY;
use super::task::Task;
use super::types::{Extension, PromptSection, ToolRegistration};
use crate::error::{Error, Result};

/// Built-in task definitions every registry holds; they are not an extension and cannot be removed or replaced.
pub fn builtin_tasks() -> Vec<Task> {
    vec![
        super::generation::generation_task().clone(),
        super::tool::tool_task().clone(),
        super::compaction::compaction_task().clone(),
    ]
}

struct RegistryState {
    extensions: Vec<Arc<Extension>>,
    by_name: HashMap<String, Arc<Extension>>,
    tasks: HashMap<String, Task>,
    task_order: Vec<String>,
}

/// Immutable view of one published registry state. Cheap to clone; snapshots of one publication are the same
/// ([`RegistrySnapshot::same`]).
#[derive(Clone)]
pub struct RegistrySnapshot {
    state: Arc<RegistryState>,
}

impl RegistrySnapshot {
    fn build(extensions: Vec<Arc<Extension>>) -> Result<Self> {
        let by_name = extensions
            .iter()
            .map(|extension| (extension.name.clone(), extension.clone()))
            .collect();
        let mut tasks = HashMap::new();
        let mut task_order = Vec::new();
        for task in builtin_tasks() {
            task_order.push(task.definition.name.clone());
            tasks.insert(task.definition.name.clone(), task);
        }
        for extension in &extensions {
            for task in &extension.tasks {
                let name = task.definition.name.clone();
                if tasks.contains_key(&name) {
                    return Err(Error::msg(format!(
                        "Task {name} of extension {} is already installed",
                        extension.name
                    )));
                }
                task_order.push(name.clone());
                tasks.insert(name, task.clone());
            }
        }
        Ok(RegistrySnapshot {
            state: Arc::new(RegistryState {
                extensions,
                by_name,
                tasks,
                task_order,
            }),
        })
    }

    /// Whether both are the same published state.
    pub fn same(&self, other: &RegistrySnapshot) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    /// Installed extensions, in install order.
    pub fn installed(&self) -> &[Arc<Extension>] {
        &self.state.extensions
    }

    /// The installed extension named `name`.
    pub fn extension(&self, name: &str) -> Option<Arc<Extension>> {
        self.state.by_name.get(name).cloned()
    }

    /// Every installed tool with its extension, in install order. Names may repeat across extensions.
    pub fn tools(&self) -> Vec<(Arc<Extension>, ToolRegistration)> {
        self.state
            .extensions
            .iter()
            .flat_map(|extension| {
                extension
                    .tools
                    .iter()
                    .map(|tool| (extension.clone(), tool.clone()))
            })
            .collect()
    }

    /// Every installed section with its extension, in install order.
    pub fn sections(&self) -> Vec<(Arc<Extension>, PromptSection)> {
        self.state
            .extensions
            .iter()
            .flat_map(|extension| {
                extension
                    .sections
                    .iter()
                    .map(|section| (extension.clone(), section.clone()))
            })
            .collect()
    }

    /// Built-in and installed task definitions.
    pub fn tasks(&self) -> Vec<Task> {
        self.state
            .task_order
            .iter()
            .filter_map(|name| self.state.tasks.get(name).cloned())
            .collect()
    }

    /// The definition named `name`.
    pub fn task(&self, name: &str) -> Option<Task> {
        self.state.tasks.get(name).cloned()
    }
}

type Listener = Arc<dyn Fn() + Send + Sync>;

struct RegistryInner {
    current: Mutex<RegistrySnapshot>,
    listeners: Mutex<Vec<(u64, Listener)>>,
    next: Mutex<u64>,
}

/// Application-owned registry of extensions. Cheap to clone; clones are the same registry.
#[derive(Clone)]
pub struct Registry {
    inner: Arc<RegistryInner>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry {
    /// A registry holding only the built-in tasks (`createRegistry`).
    pub fn new() -> Self {
        Registry {
            inner: Arc::new(RegistryInner {
                current: Mutex::new(
                    RegistrySnapshot::build(Vec::new()).expect("built-in tasks are unique"),
                ),
                listeners: Mutex::new(Vec::new()),
                next: Mutex::new(0),
            }),
        }
    }

    /// Immutable view of the whole current registry.
    pub fn snapshot(&self) -> RegistrySnapshot {
        self.inner.current.lock().clone()
    }

    /// Called synchronously after every publication; returns a function that unsubscribes.
    pub fn subscribe(
        &self,
        listener: impl Fn() + Send + Sync + 'static,
    ) -> Box<dyn FnOnce() + Send + Sync> {
        let id = {
            let mut next = self.inner.next.lock();
            *next += 1;
            *next
        };
        self.inner.listeners.lock().push((id, Arc::new(listener)));
        let inner = self.inner.clone();
        Box::new(move || {
            inner
                .listeners
                .lock()
                .retain(|(candidate, _)| *candidate != id)
        })
    }

    /// Internal, for tests: how many subscriptions are live (`countingReader` of the TypeScript tests).
    pub fn subscription_count(&self) -> usize {
        self.inner.listeners.lock().len()
    }

    /// Install `extension`, or replace the installed extension with its name in place. Publishes at once.
    pub fn install(&self, extension: impl Into<Arc<Extension>>) -> Result<()> {
        let extension: Arc<Extension> = extension.into();
        validate_extension(&extension)?;
        let current = self.snapshot();
        let mut next: Vec<Arc<Extension>> = current.installed().to_vec();
        match next
            .iter()
            .position(|installed| installed.name == extension.name)
        {
            Some(index) => next[index] = extension,
            None => next.push(extension),
        }
        self.publish(next)
    }

    /// Remove the installed extension named `extension.name`, whichever object it is. A later install appends.
    pub fn uninstall(&self, name: &str) -> Result<()> {
        let current = self.snapshot();
        if !current
            .installed()
            .iter()
            .any(|installed| installed.name == name)
        {
            return Ok(());
        }
        let next = current
            .installed()
            .iter()
            .filter(|installed| installed.name != name)
            .cloned()
            .collect();
        self.publish(next)
    }

    /// Build and validate the next state, which fails on a task name collision, then publish it synchronously.
    fn publish(&self, extensions: Vec<Arc<Extension>>) -> Result<()> {
        let snapshot = RegistrySnapshot::build(extensions)?;
        *self.inner.current.lock() = snapshot;
        let listeners: Vec<Listener> = self
            .inner
            .listeners
            .lock()
            .iter()
            .map(|(_, listener)| listener.clone())
            .collect();
        for listener in listeners {
            listener();
        }
        Ok(())
    }
}

fn validate_extension(extension: &Extension) -> Result<()> {
    let mut tools = std::collections::HashSet::new();
    for tool in &extension.tools {
        if !tools.insert(tool.name.clone()) {
            return Err(Error::msg(format!(
                "Extension {} has two tools named {}",
                extension.name, tool.name
            )));
        }
    }
    let mut sections = std::collections::HashSet::new();
    for section in &extension.sections {
        let valid = {
            let mut chars = section.key.chars();
            chars.next().is_some_and(|c| c.is_ascii_lowercase())
                && chars
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        };
        if !valid {
            return Err(Error::type_error(format!(
                "Section key {:?} must match /^[a-z][a-z0-9_-]*$/",
                section.key
            )));
        }
        if section.key == INSTRUCTIONS_KEY {
            return Err(Error::msg(format!(
                "Section key {} is reserved for the agent's instructions",
                section.key
            )));
        }
        if !sections.insert(section.key.clone()) {
            return Err(Error::msg(format!(
                "Extension {} has two sections with key {}",
                extension.name, section.key
            )));
        }
    }
    Ok(())
}
