//! System prompt section rendering and positional `pi.system` entry planning. Port of `harness/prompt.ts`.

use pi_chord::context::Context;
use serde_json::{json, Map, Value};

use super::messages::{
    declarations_equal, get_current_tools, replay_sections, to_tool_declaration, Sections,
};
use super::types::{ContextView, PromptInput, PromptSection, ToolRegistration};
use crate::entries::SYSTEM_ENTRY_KIND;
use crate::error::{Error, Result};
use crate::types::{ContextEdit, ContextEditAction, EntryDraft};

/// Render the agent's sections in order. `None` omits a section; tagged text is wrapped as `<key>\n...\n</key>`. A
/// section that fails keeps its shown text, if any, and is reported; errors after `context` is aborted propagate.
pub async fn render_sections(
    sections: &[PromptSection],
    input: &PromptInput,
    shown: &Sections,
    report: &(dyn Fn(Error) + Send + Sync),
    context: &Context,
) -> Result<Sections> {
    let mut desired = Sections::new();
    for section in sections {
        let text = match (section.render)(input.clone(), context.clone()).await {
            Ok(text) => text,
            Err(error) => {
                if context
                    .abort_signal()
                    .is_some_and(|signal| signal.is_aborted())
                {
                    return Err(error);
                }
                report(error);
                if let Some(kept) = shown.get(&section.key) {
                    desired.insert(section.key.clone(), kept.clone());
                }
                continue;
            }
        };
        let Some(text) = text else {
            continue;
        };
        let value = if section.tag == Some(false) {
            text
        } else {
            format!("<{key}>\n{text}\n</{key}>", key = section.key)
        };
        desired.insert(section.key.clone(), value);
    }
    Ok(desired)
}

struct ToolChanges {
    removed: Vec<Value>,
    added: Vec<Value>,
}

fn is_system_entry(entry: &crate::types::EntryRecord) -> bool {
    entry.kind == SYSTEM_ENTRY_KIND
}

/// Plan the `pi.system` entries that make the replayed sections and tools of `view` equal `desired` and `tools` in
/// values and order.
///
/// - A head marker with no later `pi.system` entry in context: one complete baseline that omits every retained earlier
///   `pi.system` entry, written even when it restates the replayed values.
/// - Otherwise, when a minimal section patch would leave a different order: remove every shown section, then re-add
///   every desired section in order.
/// - Otherwise the minimal patch of changed values and `null` removals, or nothing.
///
/// Tool changes ride on the last planned entry, or on one entry of their own.
pub fn plan_system_entries(
    view: &ContextView,
    desired: &Sections,
    tools: &[ToolRegistration],
    timestamp: u64,
) -> Vec<EntryDraft> {
    if let Some(head) = &view.head {
        if !view
            .entries
            .iter()
            .any(|entry| is_system_entry(entry) && entry.id > head.id)
        {
            let edits: Vec<ContextEdit> = view
                .entries
                .iter()
                .filter(|entry| is_system_entry(entry))
                .map(|entry| ContextEdit {
                    target: entry.id,
                    action: ContextEditAction::Omit,
                    messages: None,
                })
                .collect();
            let sections: Map<String, Value> =
                desired.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            let mut baseline = system_entry(
                Some(sections),
                Some(ToolChanges {
                    removed: Vec::new(),
                    added: tools
                        .iter()
                        .map(|t| to_tool_declaration(&t.declaration()))
                        .collect(),
                }),
                timestamp,
            );
            if !edits.is_empty() {
                baseline.edits = Some(edits);
            }
            return vec![baseline];
        }
    }
    let sections = plan_sections(&replay_sections(&view.messages), desired);
    let changes = plan_tools(&get_current_tools(&view.messages), tools);
    if changes.removed.is_empty() && changes.added.is_empty() {
        return sections
            .into_iter()
            .map(|patch| system_entry(Some(patch), None, timestamp))
            .collect();
    }
    if sections.is_empty() {
        return vec![system_entry(None, Some(changes), timestamp)];
    }
    let last = sections.len() - 1;
    let mut changes = Some(changes);
    sections
        .into_iter()
        .enumerate()
        .map(|(index, patch)| {
            system_entry(
                Some(patch),
                if index == last { changes.take() } else { None },
                timestamp,
            )
        })
        .collect()
}

/// Tool changes from `offered` to `desired`. A changed declaration is removed and re-added. Replay keeps retained tools
/// in place and appends additions; when that would not yield the desired order, every offered tool is removed and
/// every desired tool re-added in order.
fn plan_tools(offered: &[Value], desired: &[ToolRegistration]) -> ToolChanges {
    let wanted: Vec<Value> = desired.iter().map(ToolRegistration::declaration).collect();
    let name_of = |tool: &Value| {
        tool.get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let kept: Vec<&Value> = offered
        .iter()
        .filter(|tool| {
            wanted
                .iter()
                .find(|next| name_of(next) == name_of(tool))
                .is_some_and(|next| declarations_equal(tool, next))
        })
        .collect();
    let kept_names: Vec<String> = kept.iter().map(|tool| name_of(tool)).collect();
    let added: Vec<&Value> = wanted
        .iter()
        .filter(|tool| !kept_names.contains(&name_of(tool)))
        .collect();
    let replayed: Vec<String> = kept
        .iter()
        .map(|tool| name_of(tool))
        .chain(added.iter().map(|tool| name_of(tool)))
        .collect();
    let desired_names: Vec<String> = wanted.iter().map(name_of).collect();
    if replayed != desired_names {
        return ToolChanges {
            removed: offered
                .iter()
                .map(|tool| json!({"name": name_of(tool)}))
                .collect(),
            added: wanted.iter().map(to_tool_declaration).collect(),
        };
    }
    ToolChanges {
        removed: offered
            .iter()
            .filter(|tool| !kept_names.contains(&name_of(tool)))
            .map(|tool| json!({"name": name_of(tool)}))
            .collect(),
        added: added.into_iter().map(to_tool_declaration).collect(),
    }
}

/// Section patches: none, the minimal patch, or a remove-all/re-add-all pair when the order would differ.
fn plan_sections(shown: &Sections, desired: &Sections) -> Vec<Map<String, Value>> {
    let patched_order: Vec<&String> = shown
        .keys()
        .filter(|key| desired.contains_key(*key))
        .chain(desired.keys().filter(|key| !shown.contains_key(*key)))
        .collect();
    if patched_order
        .iter()
        .zip(desired.keys())
        .any(|(a, b)| *a != b)
    {
        let removals: Map<String, Value> =
            shown.keys().map(|key| (key.clone(), Value::Null)).collect();
        let additions: Map<String, Value> =
            desired.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        return vec![removals, additions];
    }
    let mut patch = Map::new();
    for (key, value) in shown {
        match desired.get(key) {
            Some(next) if next == value => {}
            Some(next) => {
                patch.insert(key.clone(), json!(next));
            }
            None => {
                patch.insert(key.clone(), Value::Null);
            }
        }
    }
    for (key, value) in desired {
        if !shown.contains_key(key) {
            patch.insert(key.clone(), json!(value));
        }
    }
    if patch.is_empty() {
        Vec::new()
    } else {
        vec![patch]
    }
}

fn system_entry(
    sections: Option<Map<String, Value>>,
    tools: Option<ToolChanges>,
    timestamp: u64,
) -> EntryDraft {
    let mut message = Map::new();
    message.insert("role".into(), json!("system"));
    message.insert("content".into(), json!(""));
    if let Some(sections) = sections {
        message.insert("sections".into(), Value::Object(sections));
    }
    if let Some(tools) = tools {
        if !tools.removed.is_empty() {
            message.insert("toolsRemoved".into(), Value::Array(tools.removed));
        }
        if !tools.added.is_empty() {
            message.insert("toolsAdded".into(), Value::Array(tools.added));
        }
    }
    message.insert("timestamp".into(), json!(timestamp));
    let mut draft = EntryDraft::new(SYSTEM_ENTRY_KIND);
    draft.model = Some(vec![Value::Object(message)]);
    draft
}

/// The tools a transcript currently declares.
pub fn current_tool_names(messages: &[Value]) -> Vec<String> {
    get_current_tools(messages)
        .iter()
        .filter_map(|tool| tool.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect()
}
