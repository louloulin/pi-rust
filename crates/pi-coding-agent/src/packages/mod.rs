//! `pi packages` ecosystem — install / remove / list / version /
//! list-models / update-models.
//!
//! Mirrors the upstream `packages/coding-agent/src/package-manager-cli.ts`
//! and `docs/packages.md`: package specs are parsed in [`spec`], the
//! installed set lives in a JSON registry ([`registry`]), and
//! [`installer`] copies local packages or delegates remote sources to a
//! [`installer::PackageFetcher`]. [`commands`] is the CLI entry point
//! dispatched from `main.rs`. [`manager`] is the settings-backed package
//! manager behind `pi install` / `remove` / `update` / `list`.

pub mod commands;
pub mod ignore_rules;
pub mod installer;
pub mod manager;
pub mod manifest;
pub mod npm_version;
pub mod patterns;
pub mod registry;
pub mod resolver;
pub mod resources;
pub mod source_info;
pub mod spec;
pub mod updates;

pub use commands::{run, CommandError, PackageCommand};
pub use installer::{
    collect_extensions, install, remove, resolve_root, InstallError, PackageFetcher, RealFetcher,
    EXTENSIONS_DIR, PACKAGES_DIR,
};
pub use manifest::{read_pi_manifest, PiManifest};
pub use registry::{PackageEntry, Registry, RegistryError};
pub use resolver::{
    MissingSourceAction, PackageFilter, PackageSourceEntry, ResolvedPaths, ResolvedResource,
};
pub use resources::{
    npm_install_root, package_extension_files, read_pi_extensions, resolve_declared_packages,
    resolve_extension_entries, resolve_package_root, PackageResolution, PackageStatus,
};
pub use source_info::{
    PathMetadata, ResourceCollision, ResourceType, SourceInfo, SourceOrigin, SourceScope,
};
pub use spec::{PackageSpec, SpecError};
pub use updates::{PackageUpdate, UpdateKind};
