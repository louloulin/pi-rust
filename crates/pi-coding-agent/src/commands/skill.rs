//! `/skill:<name> [args]` — expand a skill into the prompt.
//!
//! Upstream `AgentSession._expandSkillCommand` (`agent-session.ts:2177`):
//! the skill file is read, its frontmatter stripped, and the body wrapped in a
//! `<skill name=… location=…>` block that tells the model where relative
//! references resolve; any arguments follow the block after a blank line. An
//! unknown skill passes the text through unchanged (it then reaches the model
//! verbatim, like any other unknown `/x`).
//!
//! Upstream expands unconditionally; the `enableSkillCommands` setting only
//! decides whether the `/skill:*` rows appear in autocomplete
//! (`interactive-mode.ts:805`). This port keeps that split.

use crate::skills::Skill;

/// Command prefix every skill command carries.
pub const SKILL_COMMAND_PREFIX: &str = "skill:";

/// Outcome of [`expand_skill_command`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillExpansion {
    /// Not a `/skill:` invocation, or no skill of that name: send as typed.
    NotASkill,
    /// The expanded prompt.
    Expanded(String),
    /// The skill exists but its file could not be read.
    ReadFailed {
        /// The skill's file.
        path: std::path::PathBuf,
        /// The I/O error text.
        error: String,
    },
}

/// Expand `/skill:<name> [args]` against `skills`.
pub fn expand_skill_command(text: &str, skills: &[Skill]) -> SkillExpansion {
    let Some(rest) = text
        .strip_prefix('/')
        .and_then(|r| r.strip_prefix(SKILL_COMMAND_PREFIX))
    else {
        return SkillExpansion::NotASkill;
    };
    let (name, args) = match rest.find(' ') {
        Some(index) => (&rest[..index], rest[index + 1..].trim()),
        None => (rest, ""),
    };
    let Some(skill) = skills.iter().find(|skill| skill.name == name) else {
        return SkillExpansion::NotASkill;
    };
    match std::fs::read_to_string(&skill.file_path) {
        Ok(content) => SkillExpansion::Expanded(skill_block(skill, &content, args)),
        Err(err) => SkillExpansion::ReadFailed {
            path: skill.file_path.clone(),
            error: err.to_string(),
        },
    }
}

/// The `<skill>` block for already-read file content.
pub fn skill_block(skill: &Skill, content: &str, args: &str) -> String {
    let body = crate::frontmatter::strip_frontmatter(content);
    let block = format!(
        "<skill name=\"{}\" location=\"{}\">\nReferences are relative to {}.\n\n{}\n</skill>",
        skill.name,
        skill.file_path.display(),
        skill.base_dir.display(),
        body.trim()
    );
    if args.is_empty() {
        block
    } else {
        format!("{block}\n\n{args}")
    }
}

/// The autocomplete rows for `skills` (`skill:<name>`, description).
pub fn skill_autocomplete_commands(skills: &[Skill]) -> Vec<pi_tui::autocomplete::SlashCommand> {
    skills
        .iter()
        .map(|skill| {
            let command = pi_tui::autocomplete::SlashCommand::new(format!(
                "{SKILL_COMMAND_PREFIX}{}",
                skill.name
            ));
            if skill.description.is_empty() {
                command
            } else {
                command.with_description(skill.description.clone())
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::SkillSource;

    fn skill(dir: &std::path::Path) -> Skill {
        Skill {
            name: "demo".to_string(),
            description: "Demo skill".to_string(),
            file_path: dir.join("SKILL.md"),
            base_dir: dir.to_path_buf(),
            source: SkillSource::User,
            disable_model_invocation: false,
            source_info: crate::packages::SourceInfo::synthetic(
                dir.join("SKILL.md"),
                "local",
                crate::packages::SourceScope::User,
                Some(dir.to_path_buf()),
            ),
        }
    }

    #[test]
    fn expands_a_known_skill_with_arguments() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("SKILL.md"),
            "---\nname: demo\ndescription: Demo skill\n---\nDo the thing.\n",
        )
        .expect("write");
        let skills = vec![skill(dir.path())];
        let SkillExpansion::Expanded(text) = expand_skill_command("/skill:demo fix it", &skills)
        else {
            panic!("expected an expansion");
        };
        assert!(text.starts_with("<skill name=\"demo\" location=\""));
        assert!(text.contains("References are relative to "));
        assert!(text.contains("\n\nDo the thing.\n</skill>"));
        assert!(text.ends_with("</skill>\n\nfix it"));
    }

    #[test]
    fn unknown_skills_and_other_text_pass_through() {
        let dir = tempfile::tempdir().expect("tempdir");
        let skills = vec![skill(dir.path())];
        assert_eq!(
            expand_skill_command("/skill:missing", &skills),
            SkillExpansion::NotASkill
        );
        assert_eq!(
            expand_skill_command("/demo", &skills),
            SkillExpansion::NotASkill
        );
    }
}
