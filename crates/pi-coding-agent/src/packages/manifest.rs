//! `package.json` `pi` manifest: port of `core/pi-manifest.ts`.

use std::fs;
use std::path::Path;

use super::source_info::ResourceType;

/// The resource arrays a package declares under `package.json` `pi`.
///
/// A field is `None` when absent or not an all-string array; an explicit
/// empty array is `Some(vec![])` (the package declares "nothing of this
/// type", which is different from "use the convention directory").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PiManifest {
    /// `pi.extensions`.
    pub extensions: Option<Vec<String>>,
    /// `pi.skills`.
    pub skills: Option<Vec<String>>,
    /// `pi.prompts`.
    pub prompts: Option<Vec<String>>,
    /// `pi.themes`.
    pub themes: Option<Vec<String>>,
}

impl PiManifest {
    /// The declared entries for one resource type.
    pub fn entries(&self, resource_type: ResourceType) -> Option<&Vec<String>> {
        match resource_type {
            ResourceType::Extensions => self.extensions.as_ref(),
            ResourceType::Skills => self.skills.as_ref(),
            ResourceType::Prompts => self.prompts.as_ref(),
            ResourceType::Themes => self.themes.as_ref(),
        }
    }
}

/// Upstream `readPiManifest`. `None` when the file is missing, unreadable,
/// not JSON, or has no object-valued `pi` field.
pub fn read_pi_manifest(package_json: &Path) -> Option<PiManifest> {
    let bytes = fs::read(package_json).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let pi = value.as_object()?.get("pi")?.as_object()?;

    let field = |key: &str| -> Option<Vec<String>> {
        let entries = pi.get(key)?.as_array()?;
        entries
            .iter()
            .map(|entry| entry.as_str().map(str::to_string))
            .collect()
    };
    Some(PiManifest {
        extensions: field("extensions"),
        skills: field("skills"),
        prompts: field("prompts"),
        themes: field("themes"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_all_four_arrays_and_ignores_malformed_ones() {
        let dir = std::env::temp_dir().join(format!("pi-manifest-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("package.json");
        fs::write(
            &path,
            r#"{"pi":{"extensions":["./a"],"skills":["s/*"],"prompts":[1],"themes":[]}}"#,
        )
        .unwrap();
        let manifest = read_pi_manifest(&path).unwrap();
        assert_eq!(manifest.extensions, Some(vec!["./a".to_string()]));
        assert_eq!(manifest.skills, Some(vec!["s/*".to_string()]));
        assert_eq!(manifest.prompts, None);
        assert_eq!(manifest.themes, Some(Vec::new()));
        fs::write(&path, r#"{"name":"x"}"#).unwrap();
        assert!(read_pi_manifest(&path).is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
