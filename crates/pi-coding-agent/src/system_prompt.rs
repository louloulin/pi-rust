//! System prompt assembly.
//!
//! Rust port of `packages/coding-agent/src/core/system-prompt.ts`. The
//! prompt is rebuilt from live state (which tools are registered, which
//! context files and skills the resource loader found) rather than being
//! a constant, so a project's `AGENTS.md` and skills reach the model.
//!
//! Two shapes, matching the TS builder:
//!
//! - `custom_prompt` set (from `~/.pi/agent/SYSTEM.md`): the custom text
//!   *replaces* the built-in prompt; only the appended text, project
//!   context, skills, and the working directory are added around it;
//! - otherwise the built-in coding-assistant prompt is emitted with the
//!   available-tools list, guidelines, pi documentation pointers, and the
//!   same trailing sections.
//!
//! ```
//! use pi_coding_agent::system_prompt::{build_system_prompt, SystemPromptOptions};
//!
//! let prompt = build_system_prompt(&SystemPromptOptions {
//!     cwd: "/work".into(),
//!     selected_tools: vec!["read".to_string(), "bash".to_string()],
//!     ..Default::default()
//! });
//! assert!(prompt.contains("Current working directory: /work"));
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::context_files::ContextFile;
use crate::skills::{format_skills_for_prompt, Skill, SkillReadTool};

/// Tools listed in the prompt when the caller passes no explicit set —
/// mirrors the TS default of `[read, bash, edit, write]`.
pub const DEFAULT_SELECTED_TOOLS: [&str; 4] = ["read", "bash", "edit", "write"];

/// Documentation locations advertised in the built-in prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiDocs {
    /// Path to the main README.
    pub readme: PathBuf,
    /// Path to the `docs/` directory.
    pub docs: PathBuf,
    /// Path to the `examples/` directory.
    pub examples: PathBuf,
}

/// One built-in tool's system-prompt contribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolPromptContribution {
    /// One-line summary shown in the `Available tools` list.
    pub snippet: &'static str,
    /// Guideline bullets contributed by the tool.
    pub guidelines: &'static [&'static str],
}

/// Prompt contributions of the built-in tools, ported verbatim from the
/// `*ToolSystemPromptContribution` constants in the TS tool modules.
pub const BUILTIN_TOOL_CONTRIBUTIONS: [(&str, ToolPromptContribution); 7] = [
    (
        "read",
        ToolPromptContribution {
            snippet: "Read file contents",
            guidelines: &["Use read to examine files instead of cat or sed."],
        },
    ),
    (
        "write",
        ToolPromptContribution {
            snippet: "Create or overwrite files",
            guidelines: &["Use write only for new files or complete rewrites."],
        },
    ),
    (
        "edit",
        ToolPromptContribution {
            snippet: "Make precise file edits with exact text replacement, including multiple disjoint edits in one call",
            guidelines: &[
                "Use edit for precise changes (edits[].oldText must match exactly)",
                "When changing multiple separate locations in one file, use one edit call with multiple entries in edits[] instead of multiple edit calls",
                "Each edits[].oldText is matched against the original file, not after earlier edits are applied. Do not emit overlapping or nested edits. Merge nearby changes into one edit.",
                "Keep edits[].oldText as small as possible while still being unique in the file. Do not pad with large unchanged regions.",
            ],
        },
    ),
    (
        "bash",
        ToolPromptContribution {
            snippet: "Execute bash commands (ls, grep, find, etc.)",
            // Upstream adds "You can inspect PI_* environment variables for
            // current model and session details." only when the session
            // metadata is exported. The bash tool here can export it (see
            // `BuiltinToolExecutor::session_environment`), but no session
            // owner fills that slot yet, so the claim would be false.
            guidelines: &[],
        },
    ),
    (
        "find",
        ToolPromptContribution {
            snippet: "Find files by glob pattern (respects .gitignore)",
            guidelines: &[],
        },
    ),
    (
        "grep",
        ToolPromptContribution {
            snippet: "Search file contents for patterns (respects .gitignore)",
            guidelines: &[],
        },
    ),
    (
        "ls",
        ToolPromptContribution {
            snippet: "List directory contents",
            guidelines: &[],
        },
    ),
];

/// The prompt contribution of a built-in tool, if it has one.
pub fn builtin_tool_contribution(tool: &str) -> Option<ToolPromptContribution> {
    BUILTIN_TOOL_CONTRIBUTIONS
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, contribution)| *contribution)
}

/// Build the `tool_snippets` / `prompt_guidelines` pair for a tool set.
///
/// Tools without a known contribution contribute nothing; the prompt
/// builder then leaves them out of the available-tools list, which is how
/// the TS side keeps extension tools from being described wrongly.
pub fn builtin_prompt_contributions(
    selected_tools: &[String],
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut snippets = BTreeMap::new();
    let mut guidelines = Vec::new();

    for tool in selected_tools {
        if let Some(contribution) = builtin_tool_contribution(tool) {
            snippets.insert(tool.clone(), contribution.snippet.to_string());
            guidelines.extend(contribution.guidelines.iter().map(|line| line.to_string()));
        }
    }

    (snippets, guidelines)
}

/// Build the `tool_snippets` / `prompt_guidelines` pair by walking live
/// [`AgentTool`](crate::tools::AgentTool) trait objects.
///
/// This is the extension-visible path that mirrors TS
/// `ToolDefinition.promptSnippet` / `promptGuidelines` (plan §6 P1-1).
/// Each tool's [`prompt_snippet`](crate::tools::AgentTool::prompt_snippet) and
/// [`prompt_guidelines`](crate::tools::AgentTool::prompt_guidelines) methods
/// drive the prompt; fields the tool did not declare fall back to the
/// static [`builtin_tool_contribution`] table so the seven built-in tools
/// keep their hand-curated copy without each of them having to override
/// the trait methods. Extension tools that override the trait methods
/// surface their customisation through this path.
pub fn tool_prompt_contributions_from(
    tools: &[crate::tools::DynAgentTool],
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut snippets = BTreeMap::new();
    let mut guidelines = Vec::new();

    for tool in tools {
        let name = tool.name().to_string();
        let fallback = builtin_tool_contribution(&name);
        // Per-field fallback: the static table seeds any field the trait
        // method left `None` / empty, so a tool that overrides only one
        // half still picks up the hand-curated copy for the other.
        let snippet = tool
            .prompt_snippet()
            .map(str::to_string)
            .or_else(|| fallback.map(|c| c.snippet.to_string()));
        let mut contributed: Vec<String> = tool
            .prompt_guidelines()
            .iter()
            .map(|line| line.to_string())
            .collect();
        if contributed.is_empty() {
            if let Some(c) = fallback {
                contributed = c.guidelines.iter().map(|g| g.to_string()).collect();
            }
        }
        if let Some(s) = snippet {
            snippets.insert(name, s);
        }
        guidelines.extend(contributed);
    }

    (snippets, guidelines)
}

/// Options for [`build_system_prompt`].
#[derive(Debug, Clone, Default)]
pub struct SystemPromptOptions {
    /// Custom prompt that replaces the built-in preamble, tools, rules, and docs.
    pub custom_prompt: Option<String>,
    /// Exact full prompt replacement (set by a `before_agent_start` handler).
    /// When present it is returned verbatim and no sections are built.
    pub force_system_prompt: Option<String>,
    /// Tool names to list. Defaults to [`DEFAULT_SELECTED_TOOLS`].
    pub selected_tools: Vec<String>,
    /// Selected tools whose declarations requests leave out. They are only
    /// reachable through another tool, so the tool list and rules skip them.
    pub hidden_tools: Vec<String>,
    /// One-line tool summaries, keyed by tool name.
    pub tool_snippets: BTreeMap<String, String>,
    /// Guideline bullets contributed by each tool, keyed by tool name.
    pub tool_guidelines: BTreeMap<String, Vec<String>>,
    /// Extra guideline bullets, appended to the tool-derived ones.
    pub prompt_guidelines: Vec<String>,
    /// Text appended after the prompt body (loader + `--append-system-prompt`).
    pub append_system_prompt: Option<String>,
    /// Additional XML-wrapped sections `(tag name, content)`, in order.
    pub sections: Vec<(String, String)>,
    /// Working directory, printed with forward slashes.
    pub cwd: PathBuf,
    /// Pre-loaded `AGENTS.md` / `CLAUDE.md` files.
    pub context_files: Vec<ContextFile>,
    /// Pre-loaded skills.
    pub skills: Vec<Skill>,
    /// Documentation roots; the documentation section is omitted when
    /// `None` (see [`pi_docs_paths`]).
    pub docs: Option<PiDocs>,
}

/// Ordered system prompt sections `(name, text)`. `preamble` is untagged;
/// every other section is wrapped in `<name>...</name>` so later updates can
/// be matched to it by name.
pub type SystemPromptSections = Vec<(String, String)>;

/// Whether `name` is a legal custom section name (`^[a-z][a-z0-9_-]*$`,
/// and not `preamble`).
pub fn is_valid_section_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        && name != "preamble"
}

/// Build the ordered, independently replaceable sections of the prompt.
///
/// Errors with the TS message when a custom section name is invalid.
pub fn build_system_prompt_sections(
    options: &SystemPromptOptions,
) -> Result<SystemPromptSections, String> {
    for (name, _) in &options.sections {
        if !is_valid_section_name(name) {
            return Err(format!("Invalid system prompt section name: {name}"));
        }
    }

    let selected: Vec<String> = if options.selected_tools.is_empty() {
        DEFAULT_SELECTED_TOOLS
            .iter()
            .map(|tool| tool.to_string())
            .collect()
    } else {
        options.selected_tools.clone()
    };
    let declared: Vec<String> = selected
        .iter()
        .filter(|tool| !options.hidden_tools.contains(tool))
        .cloned()
        .collect();

    // (name, raw content) in order; `preamble` is first.
    let mut prompt: Vec<(String, String)> = Vec::new();
    match options.custom_prompt.as_deref().filter(|c| !c.is_empty()) {
        Some(custom) => prompt.push(("preamble".to_string(), custom.to_string())),
        None => {
            prompt.push((
                "preamble".to_string(),
                "You are an expert coding assistant operating inside pi, a coding agent harness. You help users by reading files, executing commands, editing code, and writing new files.".to_string(),
            ));
            let visible: Vec<&String> = declared
                .iter()
                .filter(|tool| {
                    options
                        .tool_snippets
                        .get(tool.as_str())
                        .is_some_and(|s| !s.is_empty())
                })
                .collect();
            let tools_list = if visible.is_empty() {
                "(none)".to_string()
            } else {
                visible
                    .iter()
                    .map(|tool| format!("- {tool}: {}", options.tool_snippets[tool.as_str()]))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            prompt.push((
                "tools".to_string(),
                format!("{tools_list}\n\nIn addition to the tools above, you may have access to other custom tools depending on the project."),
            ));
            prompt.push(("rules".to_string(), render_guidelines(options, &declared)));
            if let Some(docs) = &options.docs {
                prompt.push(("docs".to_string(), render_docs(docs)));
            }
        }
    }

    if let Some(append) = options
        .append_system_prompt
        .as_deref()
        .filter(|text| !text.is_empty())
    {
        prompt.push(("addendum".to_string(), append.to_string()));
    }
    if !options.context_files.is_empty() {
        prompt.push((
            "project_context".to_string(),
            render_context_files(&options.context_files),
        ));
    }

    // A hidden reader is still reachable through another tool, so skills
    // stay but the hint names no tool.
    let skill_read_tool = ["read", "bash"]
        .iter()
        .find(|tool| declared.iter().any(|d| d == *tool))
        .map(|tool| match *tool {
            "read" => SkillReadTool::Read,
            _ => SkillReadTool::Bash,
        })
        .or_else(|| {
            ["read", "bash"]
                .iter()
                .any(|tool| selected.iter().any(|s| s == *tool))
                .then_some(SkillReadTool::Indirect)
        });
    if let Some(read_tool) = skill_read_tool {
        if !options.skills.is_empty() {
            let skills = format_skills_for_prompt(&options.skills, read_tool);
            let skills = skills.trim();
            if !skills.is_empty() {
                prompt.push(("skills".to_string(), skills.to_string()));
            }
        }
    }
    prompt.push((
        "cwd".to_string(),
        options.cwd.to_string_lossy().replace('\\', "/"),
    ));
    for (name, content) in &options.sections {
        if content.is_empty() {
            continue;
        }
        // A later section with an existing name replaces it in place.
        match prompt.iter_mut().find(|(existing, _)| existing == name) {
            Some(slot) => slot.1 = content.clone(),
            None => prompt.push((name.clone(), content.clone())),
        }
    }

    Ok(prompt
        .into_iter()
        .map(|(name, content)| {
            if name == "preamble" {
                (name, content)
            } else {
                let wrapped = format!("<{name}>\n{content}\n</{name}>");
                (name, wrapped)
            }
        })
        .collect())
}

/// Join non-empty sections with a blank line, as the transcript replays them.
pub fn render_system_prompt_sections(sections: &SystemPromptSections) -> String {
    sections
        .iter()
        .map(|(_, text)| text.as_str())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Build the system prompt text.
///
/// A `force_system_prompt` is returned verbatim. Custom sections with an
/// invalid name are dropped here; use [`build_system_prompt_sections`] to
/// get the error instead.
pub fn build_system_prompt(options: &SystemPromptOptions) -> String {
    if let Some(forced) = &options.force_system_prompt {
        return forced.clone();
    }
    let mut options = options.clone();
    options
        .sections
        .retain(|(name, _)| is_valid_section_name(name));
    match build_system_prompt_sections(&options) {
        Ok(sections) => render_system_prompt_sections(&sections),
        Err(_) => String::new(),
    }
}

/// Diff the sections the model currently has against the desired ones.
///
/// Returns a patch (`None` value = section removed), or `None` when nothing
/// changed.
pub fn diff_system_prompt_sections(
    previous: &BTreeMap<String, String>,
    current: &SystemPromptSections,
) -> Option<Vec<(String, Option<String>)>> {
    let mut patch = Vec::new();
    for (name, text) in current {
        if previous.get(name) != Some(text) {
            patch.push((name.clone(), Some(text.clone())));
        }
    }
    for name in previous.keys() {
        if !current.iter().any(|(n, _)| n == name) {
            patch.push((name.clone(), None));
        }
    }
    (!patch.is_empty()).then_some(patch)
}

/// The `project_context` section body.
fn render_context_files(context_files: &[ContextFile]) -> String {
    let mut parts = vec!["Project-specific instructions and guidelines:".to_string()];
    for file in context_files {
        parts.push(format!(
            "<project_instructions path=\"{}\">\n{}\n</project_instructions>",
            file.path.to_string_lossy(),
            file.content
        ));
    }
    parts.join("\n\n")
}

/// The `docs` section body.
fn render_docs(docs: &PiDocs) -> String {
    format!(
        "Pi documentation (read only when the user asks about pi itself, its SDK, extensions, themes, skills, or TUI):\n- Main documentation: {}\n- Additional docs: {}\n- Examples: {} (extensions, custom tools, SDK)\n- When reading pi docs or examples, resolve docs/... under Additional docs and examples/... under Examples, not the current working directory\n- When asked about: extensions (docs/extensions.md, examples/extensions/), themes (docs/themes.md), skills (docs/skills.md), prompt templates (docs/prompt-templates.md), TUI components (docs/tui.md), keybindings (docs/keybindings.md), SDK integrations (docs/sdk.md), custom providers (docs/custom-provider.md), adding models (docs/models.md), pi packages (docs/packages.md), environment variables (docs/environment-variables.md), MCP servers (docs/mcp.md), codemode scripts and non-LLM models such as classifiers and image models (docs/codemode.md)\n- When working on pi topics, read the docs and examples, and follow .md cross-references before implementing\n- Always read pi .md files completely and follow links to related docs (e.g., tui.md for TUI API details)",
        docs.readme.to_string_lossy(),
        docs.docs.to_string_lossy(),
        docs.examples.to_string_lossy()
    )
}

/// Tool-aware guidelines, de-duplicated and in first-seen order.
fn render_guidelines(options: &SystemPromptOptions, tools: &[String]) -> String {
    let mut guidelines: Vec<String> = Vec::new();
    let mut push = |guideline: &str| {
        let normalized = guideline.trim();
        if !normalized.is_empty() && !guidelines.iter().any(|g| g == normalized) {
            guidelines.push(normalized.to_string());
        }
    };

    let has = |tool: &str| tools.iter().any(|candidate| candidate == tool);
    let has_shell = has("bash") || has("powershell");
    let has_navigation = has("grep") || has("find") || has("ls");

    // Without the dedicated navigation tools, the shell is the only way
    // to explore the tree.
    if has_shell && !has_navigation {
        if has("bash") && has("powershell") {
            push("Use bash or PowerShell for file operations like listing, searching, and finding files");
        } else if has("powershell") {
            push("Use PowerShell for file operations like listing, searching, and finding files");
        } else {
            push("Use bash for file operations like ls, rg, find");
        }
    }

    for tool in tools {
        if let Some(rules) = options.tool_guidelines.get(tool) {
            for rule in rules {
                push(rule);
            }
        }
    }
    for guideline in &options.prompt_guidelines {
        push(guideline);
    }

    push("Be concise in your responses");
    push("Show file paths clearly when working with files");

    guidelines
        .iter()
        .map(|guideline| format!("- {guideline}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Resolve the documentation roots for the built-in prompt.
///
/// Upstream resolves them relative to the installed npm package. The Rust
/// binary looks, in order, at:
///
/// 1. `$PI_PACKAGE_DIR` (same override as upstream),
/// 2. `<exe dir>/../share/pi` (installed layout),
/// 3. `<exe dir>/../../..` — the `pi-rust` directory when running from
///    `target/<profile>/pi`.
///
/// The first candidate that has both a `README.md` and a `docs/` directory
/// wins; when none does the documentation section is omitted rather than
/// pointing the model at paths that do not exist.
pub fn pi_docs_paths() -> Option<PiDocs> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(dir) = std::env::var_os("PI_PACKAGE_DIR") {
        candidates.push(PathBuf::from(dir));
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join("..").join("share").join("pi"));
            if let Some(repo_dir) = exe_dir.parent().and_then(Path::parent) {
                candidates.push(repo_dir.to_path_buf());
            }
        }
    }

    for candidate in candidates {
        let docs_paths = PiDocs {
            readme: candidate.join("README.md"),
            docs: candidate.join("docs"),
            examples: candidate.join("examples"),
        };
        if docs_paths.readme.is_file() && docs_paths.docs.is_dir() {
            return Some(docs_paths);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::SkillSource;

    fn options() -> SystemPromptOptions {
        SystemPromptOptions {
            cwd: PathBuf::from("/work/project"),
            ..Default::default()
        }
    }

    fn skill(name: &str, description: &str) -> Skill {
        Skill {
            name: name.to_string(),
            description: description.to_string(),
            file_path: PathBuf::from(format!("/skills/{name}/SKILL.md")),
            base_dir: PathBuf::from(format!("/skills/{name}")),
            source: SkillSource::User,
            disable_model_invocation: false,
            source_info: crate::packages::SourceInfo::synthetic(
                format!("/skills/{name}/SKILL.md"),
                "local",
                crate::packages::SourceScope::User,
                None,
            ),
        }
    }

    #[test]
    fn default_prompt_lists_tools_and_guidelines() {
        let (snippets, guidelines) = builtin_prompt_contributions(
            &["read", "bash", "edit", "write", "find", "grep", "ls"]
                .iter()
                .map(|tool| tool.to_string())
                .collect::<Vec<_>>(),
        );

        let prompt = build_system_prompt(&SystemPromptOptions {
            selected_tools: snippets.keys().cloned().collect(),
            tool_snippets: snippets,
            prompt_guidelines: guidelines,
            ..options()
        });

        assert!(prompt.starts_with("You are an expert coding assistant operating inside pi"));
        assert!(prompt.contains("- read: Read file contents"));
        assert!(prompt.contains("- bash: Execute bash commands (ls, grep, find, etc.)"));
        assert!(prompt.contains("- ls: List directory contents"));
        assert!(prompt.contains("- Use read to examine files instead of cat or sed."));
        assert!(prompt.contains("- Be concise in your responses"));
        assert!(prompt.contains("- Show file paths clearly when working with files"));
        // Navigation tools are present, so the shell-exploration fallback
        // guideline must not be added.
        assert!(!prompt.contains("Use bash for file operations like ls, rg, find"));
        assert!(prompt.ends_with("<cwd>\n/work/project\n</cwd>"));
    }

    #[test]
    fn bash_only_selection_gets_the_exploration_guideline() {
        let (snippets, guidelines) =
            builtin_prompt_contributions(&["read".to_string(), "bash".to_string()]);

        let prompt = build_system_prompt(&SystemPromptOptions {
            selected_tools: vec!["read".to_string(), "bash".to_string()],
            tool_snippets: snippets,
            prompt_guidelines: guidelines,
            ..options()
        });

        assert!(prompt.contains("- Use bash for file operations like ls, rg, find"));
    }

    #[test]
    fn tools_without_a_snippet_are_hidden_and_none_is_reported() {
        let prompt = build_system_prompt(&SystemPromptOptions {
            selected_tools: vec!["custom_extension_tool".to_string()],
            ..options()
        });

        assert!(prompt.contains("<tools>\n(none)"));
    }

    #[test]
    fn default_tool_list_matches_the_ts_default() {
        let prompt = build_system_prompt(&options());
        assert!(prompt.contains("<tools>\n(none)"));
        assert!(prompt.contains("- Be concise in your responses"));
    }

    #[test]
    fn omits_the_documentation_section_without_docs() {
        let prompt = build_system_prompt(&options());
        assert!(!prompt.contains("Pi documentation"));
    }

    #[test]
    fn includes_the_documentation_section_with_docs() {
        let prompt = build_system_prompt(&SystemPromptOptions {
            docs: Some(PiDocs {
                readme: PathBuf::from("/pkg/README.md"),
                docs: PathBuf::from("/pkg/docs"),
                examples: PathBuf::from("/pkg/examples"),
            }),
            ..options()
        });

        assert!(prompt.contains("- Main documentation: /pkg/README.md"));
        assert!(prompt.contains("- Additional docs: /pkg/docs"));
        assert!(prompt.contains("- Examples: /pkg/examples (extensions, custom tools, SDK)"));
        assert!(prompt.contains("docs/skills.md"));
    }

    #[test]
    fn appends_project_context_files_after_the_prompt() {
        let prompt = build_system_prompt(&SystemPromptOptions {
            context_files: vec![ContextFile {
                path: PathBuf::from("/work/project/AGENTS.md"),
                content: "Be careful.".to_string(),
            }],
            ..options()
        });

        assert!(prompt.contains("<project_context>"));
        assert!(prompt.contains(
            "<project_instructions path=\"/work/project/AGENTS.md\">\nBe careful.\n</project_instructions>"
        ));
        assert!(prompt.contains("</project_context>"));
        // Context files come before the working-directory line.
        let context = prompt.find("<project_context>").unwrap();
        let cwd = prompt.find("<cwd>").unwrap();
        assert!(context < cwd);
    }

    #[test]
    fn appends_skills_only_when_a_reading_tool_is_available() {
        let skills = vec![skill("demo", "A demo skill.")];

        let with_read = build_system_prompt(&SystemPromptOptions {
            selected_tools: vec!["read".to_string()],
            skills: skills.clone(),
            ..options()
        });
        assert!(with_read.contains("<available_skills>"));
        assert!(with_read.contains("<name>demo</name>"));

        let without_reader = build_system_prompt(&SystemPromptOptions {
            selected_tools: vec!["edit".to_string()],
            skills,
            ..options()
        });
        assert!(!without_reader.contains("<available_skills>"));
    }

    #[test]
    fn append_system_prompt_lands_before_the_context_files() {
        let prompt = build_system_prompt(&SystemPromptOptions {
            append_system_prompt: Some("EXTRA RULES".to_string()),
            context_files: vec![ContextFile {
                path: PathBuf::from("/work/project/AGENTS.md"),
                content: "context".to_string(),
            }],
            ..options()
        });

        let extra = prompt.find("EXTRA RULES").unwrap();
        let context = prompt.find("<project_context>").unwrap();
        assert!(extra < context);
    }

    #[test]
    fn custom_prompt_replaces_the_builtin_body() {
        let prompt = build_system_prompt(&SystemPromptOptions {
            custom_prompt: Some("You are a custom agent.".to_string()),
            context_files: vec![ContextFile {
                path: PathBuf::from("/work/project/AGENTS.md"),
                content: "Be careful.".to_string(),
            }],
            skills: vec![skill("demo", "A demo skill.")],
            selected_tools: vec!["read".to_string()],
            ..options()
        });

        assert!(prompt.starts_with("You are a custom agent."));
        assert!(!prompt.contains("Available tools:"));
        assert!(prompt.contains("<project_context>"));
        assert!(prompt.contains("<available_skills>"));
        assert!(prompt.ends_with("<cwd>\n/work/project\n</cwd>"));
    }

    #[test]
    fn custom_prompt_gets_append_and_cwd() {
        let prompt = build_system_prompt(&SystemPromptOptions {
            custom_prompt: Some("Custom.".to_string()),
            append_system_prompt: Some("Appended.".to_string()),
            ..options()
        });

        assert_eq!(
            prompt,
            "Custom.\n\n<addendum>\nAppended.\n</addendum>\n\n<cwd>\n/work/project\n</cwd>"
        );
    }

    #[test]
    fn force_system_prompt_is_verbatim() {
        let prompt = build_system_prompt(&SystemPromptOptions {
            force_system_prompt: Some("FORCED".to_string()),
            ..options()
        });
        assert_eq!(prompt, "FORCED");
    }

    #[test]
    fn custom_sections_follow_cwd_and_names_are_validated() {
        let sections = build_system_prompt_sections(&SystemPromptOptions {
            sections: vec![("extra".to_string(), "hello".to_string())],
            ..options()
        })
        .expect("sections");
        let names: Vec<&str> = sections.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["preamble", "tools", "rules", "cwd", "extra"]);
        assert_eq!(sections[4].1, "<extra>\nhello\n</extra>");

        let err = build_system_prompt_sections(&SystemPromptOptions {
            sections: vec![("preamble".to_string(), "x".to_string())],
            ..options()
        });
        assert!(err.is_err());
    }

    #[test]
    fn diff_reports_changed_and_removed_sections() {
        let current = vec![("a".to_string(), "1".to_string())];
        let mut previous = BTreeMap::new();
        previous.insert("a".to_string(), "0".to_string());
        previous.insert("b".to_string(), "x".to_string());
        let patch = diff_system_prompt_sections(&previous, &current).expect("patch");
        assert_eq!(
            patch,
            vec![
                ("a".to_string(), Some("1".to_string())),
                ("b".to_string(), None)
            ]
        );
    }

    #[test]
    fn windows_style_paths_are_printed_with_forward_slashes() {
        let prompt = build_system_prompt(&SystemPromptOptions {
            cwd: PathBuf::from("C:\\work\\project"),
            ..options()
        });

        assert!(prompt.ends_with("<cwd>\nC:/work/project\n</cwd>"));
    }

    #[test]
    fn documentation_paths_are_resolved_from_the_environment_override() {
        let temp = std::env::temp_dir().join(format!("pi-docs-{}", std::process::id()));
        std::fs::create_dir_all(temp.join("docs")).expect("create docs");
        std::fs::write(temp.join("README.md"), "# pi").expect("write readme");

        // `PI_PACKAGE_DIR` is process-wide; keep the assertion scoped to
        // this temporary directory and restore the previous value.
        let previous = std::env::var_os("PI_PACKAGE_DIR");
        std::env::set_var("PI_PACKAGE_DIR", &temp);
        let resolved = pi_docs_paths();
        match previous {
            Some(value) => std::env::set_var("PI_PACKAGE_DIR", value),
            None => std::env::remove_var("PI_PACKAGE_DIR"),
        }

        let resolved = resolved.expect("resolves docs from PI_PACKAGE_DIR");
        assert_eq!(resolved.readme, temp.join("README.md"));
        assert_eq!(resolved.docs, temp.join("docs"));

        let _ = std::fs::remove_dir_all(&temp);
    }
}
