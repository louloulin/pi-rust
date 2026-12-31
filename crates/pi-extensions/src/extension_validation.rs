//! Extension descriptor validation.
//!
//! Mirrors `pi_agent_rust::extension_validation`. Catches the small
//! set of descriptor-level invariants that are easy to break and
//! expensive to debug at load time.
//!
//! ## When to call
//!
//! Right after `serde_json::from_str` deserialises a native
//! descriptor (or a JS one with a manifest block). Errors carry
//! enough context for the loader to surface a precise diagnostic.

use crate::native_runtime::{NativeRustExtensionDescriptor, NativeSlashCommand, NativeToolDef};

#[derive(Debug, Clone, PartialEq, Eq)]
/// A descriptor invariant that does not hold.
pub enum ValidationError {
    /// The descriptor has no id.
    EmptyId,
    /// The descriptor has no display name.
    EmptyName,
    /// A tool is missing or has a blank name.
    EmptyToolName {
        /// Position of the offending tool in the manifest.
        tool_index: usize,
    },
    /// A tool has no description — it cannot be shown to a model.
    EmptyToolDescription {
        /// Position of the offending tool in the manifest.
        tool_index: usize,
    },
    /// A slash command is missing or has a blank name.
    EmptySlashName {
        /// Position of the offending slash command in the manifest.
        slash_index: usize,
    },
    /// Two tools share a name; dispatch would be ambiguous.
    DuplicateToolName {
        /// Tool name that appears more than once.
        name: String,
    },
    /// Two slash commands share a name.
    DuplicateSlashName {
        /// Slash command name that appears more than once.
        name: String,
    },
    /// Two shortcuts bind the same key.
    DuplicateShortcut {
        /// Keybinding that appears more than once.
        key: String,
    },
    /// A shortcut has no key.
    EmptyShortcutKey,
    /// The descriptor has no version.
    VersionMissing,
    /// The descriptor declares no `apiVersion` to gate against.
    ApiVersionMissing,
}

impl ValidationError {
    /// Stable name for logs and test assertions.
    pub fn label(&self) -> &'static str {
        match self {
            ValidationError::EmptyId => "empty_id",
            ValidationError::EmptyName => "empty_name",
            ValidationError::EmptyToolName { .. } => "empty_tool_name",
            ValidationError::EmptyToolDescription { .. } => "empty_tool_description",
            ValidationError::EmptySlashName { .. } => "empty_slash_name",
            ValidationError::DuplicateToolName { .. } => "duplicate_tool_name",
            ValidationError::DuplicateSlashName { .. } => "duplicate_slash_name",
            ValidationError::DuplicateShortcut { .. } => "duplicate_shortcut",
            ValidationError::EmptyShortcutKey => "empty_shortcut_key",
            ValidationError::VersionMissing => "version_missing",
            ValidationError::ApiVersionMissing => "api_version_missing",
        }
    }

    /// Human-readable detail, including the offending index or name.
    pub fn reason(&self) -> String {
        match self {
            ValidationError::EmptyId => "descriptor.id is empty".into(),
            ValidationError::EmptyName => "descriptor.name is empty".into(),
            ValidationError::EmptyToolName { tool_index } => {
                format!("tool[{tool_index}].name is empty")
            }
            ValidationError::EmptyToolDescription { tool_index } => {
                format!("tool[{tool_index}].description is empty")
            }
            ValidationError::EmptySlashName { slash_index } => {
                format!("slash_command[{slash_index}].name is empty")
            }
            ValidationError::DuplicateToolName { name } => {
                format!("tool name `{name}` declared more than once")
            }
            ValidationError::DuplicateSlashName { name } => {
                format!("slash command name `{name}` declared more than once")
            }
            ValidationError::DuplicateShortcut { key } => {
                format!("shortcut key `{key}` declared more than once")
            }
            ValidationError::EmptyShortcutKey => "shortcut key is empty".into(),
            ValidationError::VersionMissing => "descriptor.version is missing".into(),
            ValidationError::ApiVersionMissing => "descriptor.api_version is missing".into(),
        }
    }
}

/// Check every descriptor invariant, returning the first violation.
pub fn validate_descriptor(d: &NativeRustExtensionDescriptor) -> Result<(), ValidationError> {
    if d.id.trim().is_empty() {
        return Err(ValidationError::EmptyId);
    }
    if d.name.trim().is_empty() {
        return Err(ValidationError::EmptyName);
    }
    if d.version.trim().is_empty() {
        return Err(ValidationError::VersionMissing);
    }
    if d.api_version.trim().is_empty() {
        return Err(ValidationError::ApiVersionMissing);
    }

    validate_tools(&d.tools)?;
    validate_slash(&d.slash_commands)?;
    validate_shortcuts(&d.shortcuts)?;
    Ok(())
}

fn validate_tools(tools: &[NativeToolDef]) -> Result<(), ValidationError> {
    let mut seen: Vec<&str> = Vec::with_capacity(tools.len());
    for (i, t) in tools.iter().enumerate() {
        if t.name.trim().is_empty() {
            return Err(ValidationError::EmptyToolName { tool_index: i });
        }
        match t.description.as_deref() {
            Some(s) if !s.trim().is_empty() => {}
            _ => return Err(ValidationError::EmptyToolDescription { tool_index: i }),
        }
        if seen.contains(&t.name.as_str()) {
            return Err(ValidationError::DuplicateToolName {
                name: t.name.clone(),
            });
        }
        seen.push(&t.name);
    }
    Ok(())
}

fn validate_slash(slash: &[NativeSlashCommand]) -> Result<(), ValidationError> {
    let mut seen: Vec<&str> = Vec::with_capacity(slash.len());
    for (i, s) in slash.iter().enumerate() {
        let name = s.name.trim();
        if name.is_empty() {
            return Err(ValidationError::EmptySlashName { slash_index: i });
        }
        if seen.contains(&s.name.as_str()) {
            return Err(ValidationError::DuplicateSlashName {
                name: s.name.clone(),
            });
        }
        seen.push(&s.name);
    }
    Ok(())
}

fn validate_shortcuts(
    shortcuts: &[crate::native_runtime::NativeShortcut],
) -> Result<(), ValidationError> {
    let mut seen: Vec<&str> = Vec::with_capacity(shortcuts.len());
    for s in shortcuts {
        if s.key.trim().is_empty() {
            return Err(ValidationError::EmptyShortcutKey);
        }
        if seen.contains(&s.key.as_str()) {
            return Err(ValidationError::DuplicateShortcut { key: s.key.clone() });
        }
        seen.push(&s.key);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_runtime::{
        NativeRustExtensionDescriptor, NativeShortcut, NativeSlashCommand, NativeToolDef,
    };

    fn base_descriptor() -> NativeRustExtensionDescriptor {
        NativeRustExtensionDescriptor {
            id: "demo".into(),
            name: "Demo".into(),
            version: "0.1.0".into(),
            api_version: "1".into(),
            ..Default::default()
        }
    }

    #[test]
    fn valid_descriptor_passes() {
        let d = base_descriptor();
        assert!(validate_descriptor(&d).is_ok());
    }

    #[test]
    fn empty_id_fails() {
        let mut d = base_descriptor();
        d.id = "".into();
        assert_eq!(validate_descriptor(&d), Err(ValidationError::EmptyId));
    }

    #[test]
    fn duplicate_tool_name_fails() {
        let mut d = base_descriptor();
        d.tools.push(NativeToolDef {
            name: "echo".into(),
            description: Some("Echo".into()),
            parameters: None,
        });
        d.tools.push(NativeToolDef {
            name: "echo".into(),
            description: Some("Echo again".into()),
            parameters: None,
        });
        assert_eq!(
            validate_descriptor(&d),
            Err(ValidationError::DuplicateToolName {
                name: "echo".into()
            })
        );
    }

    #[test]
    fn empty_tool_name_fails_with_index() {
        let mut d = base_descriptor();
        d.tools.push(NativeToolDef {
            name: "".into(),
            description: Some("Anonymous".into()),
            parameters: None,
        });
        match validate_descriptor(&d) {
            Err(ValidationError::EmptyToolName { tool_index }) => assert_eq!(tool_index, 0),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn duplicate_shortcut_fails() {
        let mut d = base_descriptor();
        d.shortcuts.push(NativeShortcut {
            key: "ctrl+x".into(),
            description: Some("first".into()),
        });
        d.shortcuts.push(NativeShortcut {
            key: "ctrl+x".into(),
            description: Some("second".into()),
        });
        assert_eq!(
            validate_descriptor(&d),
            Err(ValidationError::DuplicateShortcut {
                key: "ctrl+x".into()
            })
        );
    }

    #[test]
    fn empty_slash_name_fails() {
        let mut d = base_descriptor();
        d.slash_commands.push(NativeSlashCommand {
            name: "".into(),
            description: Some("anon".into()),
        });
        match validate_descriptor(&d) {
            Err(ValidationError::EmptySlashName { slash_index }) => assert_eq!(slash_index, 0),
            other => panic!("unexpected: {other:?}"),
        }
    }
}
