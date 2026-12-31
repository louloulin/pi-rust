//! Documentation-variant harness helpers (port of the pure parts of
//! `packages/evals/src/harness.ts`).
//!
//! The TS harness also drives a real agent session under `vitest-evals`. The
//! pieces ported here are the ones that decide *what* is run and verify it:
//! model selection, environment isolation, the `without_docs` prompt
//! transform and its verification, sandbox identity, and workspace seeding.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::plan::{DocumentationVariant, RunnerError};

/// Documentation evals intentionally exclude shell and unrestricted network tools.
pub const DOCUMENTATION_EVAL_TOOLS: [&str; 6] = ["read", "write", "edit", "grep", "find", "ls"];

/// A provider and model id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSelection {
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub id: String,
}

/// Prefer the explicit model, then trimmed `PI_PROVIDER` / `PI_MODEL`.
pub fn resolve_model_selection(
    explicit: Option<&ModelSelection>,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<ModelSelection, RunnerError> {
    let pick = |explicit: Option<&String>, name: &str| {
        explicit
            .cloned()
            .or_else(|| environment(name))
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    match (
        pick(explicit.map(|model| &model.provider), "PI_PROVIDER"),
        pick(explicit.map(|model| &model.id), "PI_MODEL"),
    ) {
        (Some(provider), Some(id)) => Ok(ModelSelection { provider, id }),
        _ => Err(RunnerError::new(
            "Select a harness model explicitly or set both PI_PROVIDER and PI_MODEL as defaults.",
        )),
    }
}

/// Restores the process environment when dropped.
#[derive(Debug)]
pub struct EnvironmentGuard {
    previous: BTreeMap<String, Option<String>>,
}

impl Drop for EnvironmentGuard {
    fn drop(&mut self) {
        for (name, value) in &self.previous {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

/// Remove `PI_EVAL_*` runner metadata and point `HOME`, `USERPROFILE`, and
/// `PI_CODING_AGENT_DIR` at an isolated directory until the guard drops.
pub fn apply_isolated_environment(home: &Path, agent_dir: &Path) -> EnvironmentGuard {
    let mut previous: BTreeMap<String, Option<String>> = BTreeMap::new();
    for (name, value) in std::env::vars() {
        if name.starts_with("PI_EVAL_") {
            previous.insert(name.clone(), Some(value));
            std::env::remove_var(&name);
        }
    }
    let overrides = [
        ("HOME", home.as_os_str()),
        ("USERPROFILE", home.as_os_str()),
        ("PI_CODING_AGENT_DIR", agent_dir.as_os_str()),
    ];
    for (name, value) in overrides {
        previous
            .entry(name.to_string())
            .or_insert_with(|| std::env::var(name).ok());
        std::env::set_var(name, value);
    }
    EnvironmentGuard { previous }
}

/// Parse `PI_EVAL_VARIANT`.
pub fn resolve_documentation_variant(
    value: Option<&str>,
) -> Result<DocumentationVariant, RunnerError> {
    match value {
        Some("without_docs") => Ok(DocumentationVariant::WithoutDocs),
        Some("with_docs") => Ok(DocumentationVariant::WithDocs),
        _ => Err(RunnerError::new(
            "PI_EVAL_VARIANT must be \"without_docs\" or \"with_docs\".",
        )),
    }
}

/// Remove the `<docs>` section from the default system prompt, failing
/// closed when its markers (or the trailing `<cwd>` section) are missing.
pub fn exclude_pi_documentation(default_prompt: &str) -> Result<String, RunnerError> {
    const START: &str = "\n<docs>\n";
    const END: &str = "\n</docs>";
    let start = default_prompt.find(START).ok_or_else(|| {
        RunnerError::new("Default Pi system prompt has no Pi documentation section.")
    })?;
    let end = default_prompt[start..]
        .find(END)
        .map(|offset| start + offset)
        .ok_or_else(|| {
            RunnerError::new("Default Pi system prompt has no complete Pi documentation section.")
        })?;
    match default_prompt.rfind("\n<cwd>\n") {
        Some(cwd) if cwd >= end => {}
        _ => {
            return Err(RunnerError::new(
                "Default Pi system prompt has no working-directory section.",
            ))
        }
    }
    Ok(format!(
        "{}{}",
        &default_prompt[..start],
        &default_prompt[end + END.len()..]
    ))
}

/// Check that the prompt that was sent matches the variant. A `None`
/// expectation disables verification.
pub fn verify_system_prompt<'a>(
    system_prompt: &'a str,
    name: &str,
    expected_pi_documentation: Option<bool>,
) -> Result<&'a str, RunnerError> {
    let Some(expected) = expected_pi_documentation else {
        return Ok(system_prompt);
    };
    if !system_prompt.contains("\n<rules>\n") {
        return Err(RunnerError::new(format!(
            "Pi system prompt lost its rules in the {name} eval variant."
        )));
    }
    let has_documentation = system_prompt.contains("\n<docs>\nPi documentation (read only");
    if has_documentation != expected {
        return Err(RunnerError::new(format!(
            "Pi system prompt does not match the {name} eval variant."
        )));
    }
    Ok(system_prompt)
}

fn parse_sandbox_id(
    environment: &dyn Fn(&str) -> Option<String>,
    name: &str,
) -> Result<Option<u32>, RunnerError> {
    match environment(name) {
        None => Ok(None),
        Some(value) => match value.parse::<u32>() {
            Ok(id) if id >= 1 => Ok(Some(id)),
            _ => Err(RunnerError::new(format!(
                "{name} must be a positive integer."
            ))),
        },
    }
}

/// Sandbox uid and gid from `PI_EVAL_SANDBOX_UID` / `PI_EVAL_SANDBOX_GID`.
pub fn resolve_sandbox_identity(
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<(u32, u32)>, RunnerError> {
    let uid = parse_sandbox_id(environment, "PI_EVAL_SANDBOX_UID")?;
    let gid = parse_sandbox_id(environment, "PI_EVAL_SANDBOX_GID")?;
    match (uid, gid) {
        (None, None) => Ok(None),
        (Some(uid), Some(gid)) => Ok(Some((uid, gid))),
        _ => Err(RunnerError::new(
            "Set both PI_EVAL_SANDBOX_UID and PI_EVAL_SANDBOX_GID, or neither.",
        )),
    }
}

/// Documentation harnesses only run inside the container sandbox.
pub fn require_container_sandbox(
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<(), RunnerError> {
    if environment("PI_EVAL_CONTAINER").as_deref() != Some("1")
        || resolve_sandbox_identity(environment)?.is_none()
    {
        return Err(RunnerError::new(
            "Documentation evals must run in the isolated container sandbox.",
        ));
    }
    Ok(())
}

/// Write fixture files into `workspace`, rejecting absolute or escaping paths.
pub fn seed_workspace(workspace: &Path, files: &[(&str, &str)]) -> Result<(), RunnerError> {
    for (name, content) in files {
        let relative = Path::new(name);
        if name.is_empty() || relative.is_absolute() {
            return Err(RunnerError::new(format!(
                "Invalid workspace fixture path: {name}"
            )));
        }
        let mut depth = 0i32;
        for component in relative.components() {
            match component {
                Component::ParentDir => depth -= 1,
                Component::Normal(_) => depth += 1,
                _ => {}
            }
            if depth < 0 {
                return Err(RunnerError::new(format!(
                    "Workspace fixture escapes the workspace: {name}"
                )));
            }
        }
        let path: PathBuf = workspace.join(relative);
        let io = |error: std::io::Error| RunnerError::new(format!("{}: {error}", path.display()));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io)?;
        }
        fs::write(&path, content).map_err(io)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_coding_agent::system_prompt::PiDocs;
    use pi_coding_agent::{build_system_prompt, SystemPromptOptions};
    use std::sync::Mutex;

    /// Tests that mutate the process environment must not interleave.
    static ENVIRONMENT: Mutex<()> = Mutex::new(());

    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        }
    }

    fn selection(provider: &str, id: &str) -> ModelSelection {
        ModelSelection {
            provider: provider.into(),
            id: id.into(),
        }
    }

    fn default_prompt() -> String {
        build_system_prompt(&SystemPromptOptions {
            cwd: PathBuf::from("/workspace"),
            selected_tools: DOCUMENTATION_EVAL_TOOLS
                .iter()
                .map(|tool| tool.to_string())
                .collect(),
            docs: Some(PiDocs {
                readme: PathBuf::from("/pi/README.md"),
                docs: PathBuf::from("/pi/docs"),
                examples: PathBuf::from("/pi/examples"),
            }),
            ..SystemPromptOptions::default()
        })
    }

    #[test]
    fn model_selection_prefers_explicit_then_trimmed_environment() {
        let env = env_of(&[("PI_PROVIDER", "openai-codex"), ("PI_MODEL", "gpt-5.6-sol")]);
        let explicit = selection("anthropic", "claude-opus-4-6");
        assert_eq!(
            resolve_model_selection(Some(&explicit), &env).unwrap(),
            explicit
        );
        let padded = env_of(&[
            ("PI_PROVIDER", " openai-codex "),
            ("PI_MODEL", " gpt-5.6-sol "),
        ]);
        assert_eq!(
            resolve_model_selection(None, &padded).unwrap(),
            selection("openai-codex", "gpt-5.6-sol")
        );
    }

    #[test]
    fn incomplete_model_selection_is_rejected() {
        for env in [
            &env_of(&[]) as &dyn Fn(&str) -> Option<String>,
            &env_of(&[("PI_PROVIDER", "openai-codex")]),
            &env_of(&[("PI_MODEL", "gpt-5.6-sol")]),
        ] {
            let error = resolve_model_selection(None, env).unwrap_err();
            assert!(error.0.contains("Select a harness model explicitly"));
        }
    }

    #[test]
    fn isolated_environment_removes_runner_metadata_and_restores() {
        let _lock = ENVIRONMENT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::env::set_var("PI_EVAL_VARIANT", "with_docs");
        std::env::set_var("PI_EVAL_ARTIFACT_DIR", "/tmp/artifacts");
        let old_home = std::env::var("HOME").ok();
        {
            let _guard = apply_isolated_environment(
                Path::new("/tmp/eval-home"),
                Path::new("/tmp/eval-agent"),
            );
            assert_eq!(std::env::var("HOME").unwrap(), "/tmp/eval-home");
            assert_eq!(std::env::var("USERPROFILE").unwrap(), "/tmp/eval-home");
            assert_eq!(
                std::env::var("PI_CODING_AGENT_DIR").unwrap(),
                "/tmp/eval-agent"
            );
            assert!(std::env::var("PI_EVAL_VARIANT").is_err());
            assert!(std::env::var("PI_EVAL_ARTIFACT_DIR").is_err());
        }
        assert_eq!(std::env::var("HOME").ok(), old_home);
        assert_eq!(std::env::var("PI_EVAL_VARIANT").unwrap(), "with_docs");
        std::env::remove_var("PI_EVAL_VARIANT");
        std::env::remove_var("PI_EVAL_ARTIFACT_DIR");
    }

    #[test]
    fn documentation_variant_is_parsed_strictly() {
        assert_eq!(
            resolve_documentation_variant(Some("without_docs")).unwrap(),
            DocumentationVariant::WithoutDocs
        );
        assert_eq!(
            resolve_documentation_variant(Some("with_docs")).unwrap(),
            DocumentationVariant::WithDocs
        );
        for value in [None, Some(""), Some("other")] {
            assert!(resolve_documentation_variant(value)
                .unwrap_err()
                .0
                .contains("PI_EVAL_VARIANT"));
        }
    }

    #[test]
    fn strips_only_the_documentation_routing_section() {
        let prompt = default_prompt();
        assert!(prompt.contains("\n<docs>\nPi documentation (read only"));
        assert!(prompt.contains("\n<rules>\n"));
        assert!(prompt.contains("\n<cwd>\n/workspace\n</cwd>"));
        assert!(prompt.contains("docs/models.md"));

        let stripped = exclude_pi_documentation(&prompt).unwrap();
        assert!(stripped.contains("\n<rules>\n"));
        assert!(stripped.contains("\n<cwd>\n/workspace\n</cwd>"));
        assert!(!stripped.contains("<docs>"));
        assert!(!stripped.contains("Pi documentation"));
        assert!(!stripped.contains("docs/models.md"));
        for path in ["/pi/README.md", "/pi/docs", "/pi/examples"] {
            assert!(!stripped.contains(path), "{path} leaked");
        }
    }

    #[test]
    fn verifies_the_prompt_that_was_sent() {
        let prompt = default_prompt();
        let stripped = exclude_pi_documentation(&prompt).unwrap();
        assert_eq!(
            verify_system_prompt(&stripped, "without_docs", Some(false)).unwrap(),
            stripped
        );
        assert_eq!(
            verify_system_prompt(&prompt, "with_docs", Some(true)).unwrap(),
            prompt
        );
        let error = verify_system_prompt(&prompt, "without_docs", Some(false)).unwrap_err();
        assert!(error.0.contains("does not match"));
        assert_eq!(
            verify_system_prompt("anything", "x", None).unwrap(),
            "anything"
        );
        assert!(verify_system_prompt("no rules", "x", Some(true))
            .unwrap_err()
            .0
            .contains("lost its rules"));
    }

    #[test]
    fn fails_closed_when_prompt_markers_are_missing() {
        let error = exclude_pi_documentation("Instructions").unwrap_err();
        assert!(error.0.contains("no Pi documentation section"));
        let error = exclude_pi_documentation("\n<docs>\nPi documentation\n</docs>").unwrap_err();
        assert!(error.0.contains("no working-directory section"));
        let error = exclude_pi_documentation("\n<docs>\nPi documentation").unwrap_err();
        assert!(error.0.contains("no complete Pi documentation section"));
    }

    #[test]
    fn documentation_harness_requires_the_container_sandbox() {
        let error = require_container_sandbox(&env_of(&[])).unwrap_err();
        assert!(error.0.contains("isolated container sandbox"));
        let only_container = env_of(&[("PI_EVAL_CONTAINER", "1")]);
        assert!(require_container_sandbox(&only_container).is_err());
        let sandboxed = env_of(&[
            ("PI_EVAL_CONTAINER", "1"),
            ("PI_EVAL_SANDBOX_UID", "65532"),
            ("PI_EVAL_SANDBOX_GID", "65532"),
        ]);
        assert!(require_container_sandbox(&sandboxed).is_ok());
    }

    #[test]
    fn sandbox_identity_needs_both_positive_ids() {
        assert_eq!(resolve_sandbox_identity(&env_of(&[])).unwrap(), None);
        let both = env_of(&[("PI_EVAL_SANDBOX_UID", "1"), ("PI_EVAL_SANDBOX_GID", "2")]);
        assert_eq!(resolve_sandbox_identity(&both).unwrap(), Some((1, 2)));
        assert!(resolve_sandbox_identity(&env_of(&[("PI_EVAL_SANDBOX_UID", "1")])).is_err());
        let zero = env_of(&[("PI_EVAL_SANDBOX_UID", "0"), ("PI_EVAL_SANDBOX_GID", "2")]);
        assert!(resolve_sandbox_identity(&zero)
            .unwrap_err()
            .0
            .contains("positive integer"));
    }

    #[test]
    fn seeds_workspace_files_and_rejects_escapes() {
        let directory = tempfile::tempdir().unwrap();
        seed_workspace(
            directory.path(),
            &[("fixtures/api.json", "{}"), ("a/../b.txt", "b")],
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(directory.path().join("fixtures/api.json")).unwrap(),
            "{}"
        );
        assert_eq!(
            fs::read_to_string(directory.path().join("b.txt")).unwrap(),
            "b"
        );
        assert!(seed_workspace(directory.path(), &[("/etc/passwd", "x")]).is_err());
        assert!(seed_workspace(directory.path(), &[("", "x")]).is_err());
        let error = seed_workspace(directory.path(), &[("../escape", "x")]).unwrap_err();
        assert!(error.0.contains("escapes the workspace"));
    }
}
