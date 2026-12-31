//! `ExtensionAPI` shape — the surface the host exposes to extensions.
//!
//! Mirrors `packages/coding-agent/src/extensions/types.ts` and the
//! canonical WIT contract at `docs/wit/extension.wit`.

use std::path::PathBuf;

use pi_protocol::{ExtensionEvent, ToolDefinition, UiRequest};

/// Canonical WIT schema (single source of truth) embedded at build time.
///
/// PRs that change the extension/host ABI MUST update
/// `docs/wit/extension.wit` first; `api.rs` and `host.rs` are derived
/// from this constant.
pub const WIT_SCHEMA: &str = include_str!("../../../docs/wit/extension.wit");

/// `world` name declared inside [`WIT_SCHEMA`].
pub const WIT_WORLD_NAME: &str = "pi-extension";

/// `package` declaration inside [`WIT_SCHEMA`].
pub const WIT_PACKAGE_NAME: &str = "pi:extension";

/// Methods an extension can call on the host.
#[derive(Debug, Clone, Default)]
pub struct ExtensionApiStub {
    _private: (),
}

/// One extension loaded from disk.
#[derive(Debug, Clone)]
pub struct ExtensionEntry {
    /// Absolute path of the extension source (or compiled `.wasm`).
    pub source: PathBuf,
    /// Resolved extension identifier.
    ///
    /// The source path, not the file stem: the id is the identity key
    /// for tool ownership, per-extension policy, the risk state and the
    /// kill switch, and eleven packages in a real `~/.pi/agent` ship an
    /// `index.ts`. See [`ExtensionSearchPaths::entry_for`](crate::ExtensionSearchPaths::entry_for).
    pub id: String,
    /// Optional display label.
    pub label: Option<String>,
    /// The installed package this entry belongs to, when it came from one.
    ///
    /// This is the boundary a relative import is allowed to reach, and it
    /// is deliberately wider than [`Self::source`]'s directory: a package
    /// that ships its entry under `dist/extensions/` imports its own
    /// helpers from `dist/src/`, and the four real packages that do this
    /// all resolve to paths *inside the package they ship from*. The
    /// security property is "an extension may read its own package and
    /// nothing above it", not "an extension may read the one directory its
    /// entry file happens to sit in" — npm's own boundary is the package
    /// root, and upstream has no containment at all (`jiti.import` is plain
    /// Node resolution), so this stays strictly stricter than the spec
    /// while still loading packages that ship on it.
    ///
    /// `None` for an extension the user placed as a loose file (a search-path
    /// walk, `-e path`), which keeps the tighter entry-directory boundary:
    /// a directory of loose scripts has no package to widen to.
    pub package_root: Option<PathBuf>,
}

/// Capability surface the extension has registered.
#[derive(Debug, Clone, Default)]
pub struct ExtensionCapabilities {
    /// Tools registered via `pi.registerTool`.
    pub tools: Vec<ToolDefinition>,
}

/// Bridge between the agent runtime and a loaded extension.
#[async_trait::async_trait]
pub trait ExtensionBridge: Send + Sync {
    /// Deliver an event to the extension. Returns `true` when the
    /// extension subscribed to that event.
    async fn deliver(&self, event: &ExtensionEvent) -> bool;

    /// Ask the extension to handle a UI request and resolve with the
    /// answer. Defaults to a deny/ignore answer.
    async fn ui_request(&self, _request: UiRequest) -> Option<pi_protocol::UiResponse> {
        None
    }
}
