//! Where a resource came from: port of `core/source-info.ts` plus the
//! `PathMetadata` / `ResourceCollision` shapes of `core/package-manager.ts`
//! and `core/diagnostics.ts`.

use std::path::{Path, PathBuf};

/// Prefix of built-in tool and extension paths, such as `builtin:read`.
pub const BUILTIN_PATH_PREFIX: &str = "builtin:";

/// Which settings file (or the command line) a resource was enabled from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceScope {
    /// `~/.pi/agent/settings.json`.
    User,
    /// `<cwd>/.pi/settings.json`.
    Project,
    /// A one-run source (`-e`, `--skill`, ...).
    Temporary,
}

impl SourceScope {
    /// The upstream string (`"user"`, `"project"`, `"temporary"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Temporary => "temporary",
        }
    }
}

/// Whether the resource came from a package or from a top-level setting /
/// directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceOrigin {
    /// Contributed by an installed package.
    Package,
    /// A top-level settings entry, auto-discovered directory or CLI path.
    TopLevel,
}

impl SourceOrigin {
    /// The upstream string (`"package"`, `"top-level"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Package => "package",
            Self::TopLevel => "top-level",
        }
    }
}

/// Upstream `SourceInfo`: provenance attached to skills, prompt templates,
/// themes and extensions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    /// The resource file.
    pub path: PathBuf,
    /// `npm:foo`, `git:...`, `local`, `auto`, `cli`, `builtin`, ...
    pub source: String,
    /// Scope the resource was enabled from.
    pub scope: SourceScope,
    /// Package or top-level.
    pub origin: SourceOrigin,
    /// Directory relative paths in the resource resolve against.
    pub base_dir: Option<PathBuf>,
}

impl SourceInfo {
    /// Upstream `createSyntheticSourceInfo`.
    pub fn synthetic(
        path: impl Into<PathBuf>,
        source: impl Into<String>,
        scope: SourceScope,
        base_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            path: path.into(),
            source: source.into(),
            scope,
            origin: SourceOrigin::TopLevel,
            base_dir,
        }
    }

    /// Upstream `createSourceInfo(path, metadata)`.
    pub fn from_metadata(path: impl Into<PathBuf>, metadata: &PathMetadata) -> Self {
        Self {
            path: path.into(),
            source: metadata.source.clone(),
            scope: metadata.scope,
            origin: metadata.origin,
            base_dir: metadata.base_dir.clone(),
        }
    }
}

/// Upstream `PathMetadata`: what the package manager knows about a
/// resolved path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathMetadata {
    /// The configured source string, or `local` / `auto` / `cli` / `builtin`.
    pub source: String,
    /// Scope the entry came from.
    pub scope: SourceScope,
    /// Package or top-level.
    pub origin: SourceOrigin,
    /// Directory relative paths resolve against.
    pub base_dir: Option<PathBuf>,
    /// Root of the package that contributed the path.
    pub package_root: Option<PathBuf>,
}

impl PathMetadata {
    /// A top-level entry (not from a package).
    pub fn top_level(source: &str, scope: SourceScope) -> Self {
        Self {
            source: source.to_string(),
            scope,
            origin: SourceOrigin::TopLevel,
            base_dir: None,
            package_root: None,
        }
    }
}

/// The four resource kinds a package can contribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceType {
    /// Extension entry points.
    Extensions,
    /// Skill files / directories.
    Skills,
    /// Prompt template files.
    Prompts,
    /// Theme JSON files.
    Themes,
}

impl ResourceType {
    /// Every resource type, in upstream's order.
    pub const ALL: [ResourceType; 4] = [
        ResourceType::Extensions,
        ResourceType::Skills,
        ResourceType::Prompts,
        ResourceType::Themes,
    ];

    /// The plural key used in `package.json` `pi` manifests, settings and
    /// convention directories.
    pub fn key(self) -> &'static str {
        match self {
            Self::Extensions => "extensions",
            Self::Skills => "skills",
            Self::Prompts => "prompts",
            Self::Themes => "themes",
        }
    }

    /// The singular name used in collision diagnostics.
    pub fn singular(self) -> &'static str {
        match self {
            Self::Extensions => "extension",
            Self::Skills => "skill",
            Self::Prompts => "prompt",
            Self::Themes => "theme",
        }
    }
}

/// Upstream `ResourceCollision`: two resources claimed one name; the winner
/// stays, the loser is dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceCollision {
    /// Which kind of resource collided.
    pub resource_type: ResourceType,
    /// Skill name, command name, prompt name or theme name.
    pub name: String,
    /// The path that kept the name.
    pub winner_path: PathBuf,
    /// The path that lost it.
    pub loser_path: PathBuf,
    /// Source label of the winner (`npm:foo`, `local`, ...).
    pub winner_source: Option<String>,
    /// Source label of the loser.
    pub loser_source: Option<String>,
}

/// Whether `path` names no file (`builtin:mcp`, `<inline:foo>`).
pub fn is_synthetic_path(path: &str) -> bool {
    path.starts_with(BUILTIN_PATH_PREFIX) || path.starts_with('<')
}

/// `target` is `root` or lies under it (component-wise).
pub fn is_under_path(target: &Path, root: &Path) -> bool {
    target == root || target.starts_with(root)
}
