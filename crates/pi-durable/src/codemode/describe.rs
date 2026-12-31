//! What the model reads about code mode: the tool's fixed description (the script environment and its globals), and the
//! `codemode` prompt section, which lists the tools scripts can call as TypeScript declarations, grouped by namespace
//! and limited to a token budget. Tools that do not fit are found with `searchTools()`. Port of `codemode/describe.ts`.

use std::collections::BTreeSet;

use pi_codemode::{render_tool_sample, ToolDeclaration};
use serde_json::json;

use super::models::MODELS_DESCRIPTION;
use crate::harness::ToolRegistration;

/// A group of tools named by a common prefix, such as an MCP server's `mcp__github__`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodemodeNamespace {
    /// Namespace name.
    pub name: String,
    /// Shown under the namespace heading.
    pub description: Option<String>,
    /// Usage notes for `describeNamespace()`.
    pub instructions: Option<String>,
    /// Tool names starting with it belong to the namespace; the longest matching prefix wins.
    pub prefix: String,
}

impl CodemodeNamespace {
    /// A namespace without description or instructions.
    pub fn new(name: impl Into<String>, prefix: impl Into<String>) -> Self {
        CodemodeNamespace {
            name: name.into(),
            prefix: prefix.into(),
            ..Default::default()
        }
    }

    /// Set the description.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Set the instructions.
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }
}

/// Default token budget of the tool declarations in the `codemode` section, as in the coding agent.
pub const DEFAULT_CODEMODE_INLINE_BUDGET: usize = 3000;
/// Characters per token when estimating the cost of a tool section.
const CHARS_PER_TOKEN: usize = 4;

const DESCRIPTION_INTRO: &str = "Run JavaScript that calls other tools. The input is raw JavaScript (not JSON, no code fence), run as an async function body in a QuickJS sandbox: top-level `await` and `return` work. No Node, file system, network, or timers.\n- `await tools.<name>({ ...args })` resolves to a string, or an object if the tool's declaration says so, and rejects with an Error on failure. A tool whose declaration returns an object resolves on failure too when it returned that object; check its fields. Calls still running when the script ends are cancelled.\n- The script survives a restart: it resumes where it was, without running finished calls again.\n- Optional first line: `// @options: {\"max_output_tokens\": 10000, \"timeout_ms\": 60000}`";

/// The code mode tool's description: the script environment and its globals, the same for every conversation.
pub fn codemode_description(models: bool) -> String {
    let globals = [
        "Globals:",
        "- `text(value)`, `image(dataUrlOrImageBlock)`, `console.log(...)`, and top-level `return` add output; `exit()` ends the script. With several text items, each starts with a `==> text N/M <==` line, and `console` lines follow the other output in one `<console_output>` block. `image()` also saves the image to a temp file and the result names its path.",
        "- `store(key, value)` and `load(key)` keep JSON values across codemode calls.",
        "- `ALL_TOOLS`, `await searchTools(query, { limit?, namespace? })`, `await describeTool(name)`, `await describeNamespace(name)`: find tools the `codemode` section does not list.",
    ]
    .join("\n");
    let mut parts = vec![DESCRIPTION_INTRO.to_owned(), globals];
    if models {
        parts.push(MODELS_DESCRIPTION.clone());
    }
    parts.push(
        "The `codemode` section of the system prompt lists the tools scripts can call, by namespace, as far as space allows."
            .to_owned(),
    );
    parts.join("\n\n")
}

/// What a script sees of a tool: its declaration. Tools without an output schema resolve to their text output.
pub fn declaration_of(tool: &ToolRegistration) -> ToolDeclaration {
    ToolDeclaration {
        name: tool.name.clone(),
        description: Some(tool.description.clone()),
        input_schema: Some(tool.parameters.clone()),
        output_schema: Some(
            tool.structured_output_schema
                .clone()
                .unwrap_or_else(|| json!({"type": "string"})),
        ),
    }
}

/// `toolSample` of a tool: its description and TypeScript declaration.
pub fn sample_of(tool: &ToolRegistration) -> String {
    render_tool_sample(&declaration_of(tool), None)
}

/// The namespace of a tool: the one with the longest prefix its name starts with.
pub fn namespace_of<'a>(
    name: &str,
    namespaces: &'a [CodemodeNamespace],
) -> Option<&'a CodemodeNamespace> {
    let mut found: Option<&CodemodeNamespace> = None;
    for namespace in namespaces {
        if name.starts_with(&namespace.prefix)
            && found.is_none_or(|current| namespace.prefix.len() > current.prefix.len())
        {
            found = Some(namespace);
        }
    }
    found
}

fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `### `id` (`raw name`)` followed by the tool's description and declaration.
fn render_tool_section(tool: &ToolRegistration) -> String {
    let id = pi_codemode::to_codemode_identifier(&tool.name);
    let heading = if id == tool.name {
        format!("### `{id}`")
    } else {
        format!("### `{id}` (`{}`)", tool.name)
    };
    format!("{heading}\n{}", sample_of(tool).trim())
}

struct CatalogEntry {
    name: String,
    section: String,
    cost: usize,
}

struct CatalogGroup<'a> {
    namespace: Option<&'a CodemodeNamespace>,
    entries: Vec<CatalogEntry>,
}

/// Pick the tool sections that fit the budget: in each round every group (tools without a namespace first, then
/// namespaces by name) places its cheapest remaining tool; a group whose next tool does not fit drops out while the
/// others continue. Every namespace is represented before any namespace is complete.
fn select_catalog(groups: &[CatalogGroup], budget: usize) -> BTreeSet<String> {
    // Stable sort by cost keeps registration order among equal costs, like `Array.prototype.sort`.
    let mut queues: Vec<std::collections::VecDeque<&CatalogEntry>> = groups
        .iter()
        .map(|group| {
            let mut entries: Vec<&CatalogEntry> = group.entries.iter().collect();
            entries.sort_by_key(|entry| entry.cost);
            entries.into_iter().collect()
        })
        .collect();
    let mut shown = BTreeSet::new();
    let mut remaining = budget;
    let mut active: Vec<usize> = (0..queues.len())
        .filter(|index| !queues[*index].is_empty())
        .collect();
    while !active.is_empty() {
        active.retain(|index| {
            let queue = &mut queues[*index];
            let next = queue[0];
            if next.cost > remaining {
                return false;
            }
            remaining -= next.cost;
            shown.insert(next.name.clone());
            queue.pop_front();
            !queue.is_empty()
        });
    }
    shown
}

/// The `codemode` section: the tools scripts can call, grouped by namespace, with their declarations as far as the
/// budget allows. `None` without callable tools.
pub fn codemode_section(
    tools: &[ToolRegistration],
    namespaces: &[CodemodeNamespace],
    budget: usize,
) -> Option<String> {
    if tools.is_empty() {
        return None;
    }
    let mut groups: Vec<(String, CatalogGroup)> = vec![(
        String::new(),
        CatalogGroup {
            namespace: None,
            entries: Vec::new(),
        },
    )];
    for tool in tools {
        let namespace = namespace_of(&tool.name, namespaces);
        let key = namespace
            .map(|namespace| format!("ns:{}", namespace.name))
            .unwrap_or_default();
        let index = match groups.iter().position(|(existing, _)| *existing == key) {
            Some(index) => index,
            None => {
                groups.push((
                    key,
                    CatalogGroup {
                        namespace,
                        entries: Vec::new(),
                    },
                ));
                groups.len() - 1
            }
        };
        let section = render_tool_section(tool);
        let cost = js_len(&section).div_ceil(CHARS_PER_TOKEN);
        groups[index].1.entries.push(CatalogEntry {
            name: tool.name.clone(),
            section,
            cost,
        });
    }
    let mut ordered: Vec<CatalogGroup> = groups.into_iter().map(|(_, group)| group).collect();
    // `localeCompare` in the original; byte order here.
    ordered.sort_by(|a, b| match (a.namespace, b.namespace) {
        (None, _) => std::cmp::Ordering::Less,
        (_, None) => std::cmp::Ordering::Greater,
        (Some(a), Some(b)) => a.name.cmp(&b.name),
    });
    let shown = select_catalog(&ordered, budget);

    let mut sections = vec!["Tools scripts can call (`await tools.<name>(args)`):".to_owned()];
    for CatalogGroup { namespace, entries } in &ordered {
        if entries.is_empty() {
            continue;
        }
        let visible: Vec<&CatalogEntry> = entries
            .iter()
            .filter(|entry| shown.contains(&entry.name))
            .collect();
        if let Some(namespace) = namespace {
            let listing = if visible.len() == entries.len() {
                ""
            } else if visible.is_empty() {
                " (tools not listed)"
            } else {
                " (some tools not listed)"
            };
            let description = namespace
                .description
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty());
            sections.push(match description {
                Some(description) => format!("## {}{listing}\n{description}", namespace.name),
                None => format!("## {}{listing}", namespace.name),
            });
        } else if visible.len() < entries.len() {
            sections.push("Some tools are not listed: find them with `searchTools()`.".to_owned());
        }
        for entry in visible {
            sections.push(entry.section.clone());
        }
    }
    Some(sections.join("\n\n"))
}
