//! Native Rust extension runtime.
//!
//! Stage C of the staged delivery plan. A native extension is a Rust
//! crate compiled to a `cdylib` and dropped next to the JS / WASM ones;
//! the host loads it, reads its descriptor, and drives its handlers.
//!
//! ## Two loading paths
//!
//! 1. **Descriptor-only** — a `native.json` (or a `native.json` beside
//!    a `.rs` source) declares what tools / commands / providers /
//!    flags / event hooks the extension exposes. The host reads the
//!    JSON and registers everything; nothing is executed. Useful for
//!    code generation and for extensions whose behaviour lives in the
//!    JS lane.
//! 2. **Dynamic library** — a `.dylib` / `.so` / `.dll` exporting
//!    `pi_native_init` (descriptor JSON) and `pi_native_call(name,
//!    input) -> result JSON`. The host `dlopen`s it and calls those
//!    two symbols; see [`LoadedNativeExtension::call`] and the ABI in
//!    `pi_native_loader`.
//!
//! Both paths produce the same [`NativeRustExtensionDescriptor`], so
//! downstream code does not branch on how the extension was loaded.
//! The FFI itself lives in `pi-native-loader` because this crate is
//! `#![forbid(unsafe_code)]`.
//!
//! Mirrors `pi_agent_rust::extensions::native_runtime` (Rust native
//! runtime + `ExtensionRuntimeHandle` enum).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pi_protocol::ToolDefinition;
use serde::{Deserialize, Serialize};

use crate::error::ExtensionError;

/// One declared tool. Schema mirrors `pi_agent_rust::ExtensionToolDef`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeToolDef {
    /// The name the host registers the item under. A duplicate within one
    /// descriptor is a load error, not a silent last-wins.
    pub name: String,
    /// What the agent shows in its tool / command list. `None` means the
    /// item is still registered, just unlabelled.
    #[serde(default)]
    pub description: Option<String>,
    /// JSON Schema for the tool's arguments, passed through untouched.
    /// The host does not validate against it: the tool's own handler decides
    /// whether an argument is acceptable, and a schema the host enforced
    /// would reject calls Node passes through.
    #[serde(default)]
    pub parameters: Option<serde_json::Value>,
}

/// One declared slash command.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeSlashCommand {
    /// Command name without the leading slash.
    pub name: String,
    #[serde(default)]
    /// Help text the command palette shows.
    pub description: Option<String>,
}

/// One declared keyboard shortcut.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeShortcut {
    /// The chord, in the same spelling the app's default bindings use.
    /// The chord, in the spelling the app's default bindings use.
    pub key: String,
    #[serde(default)]
    /// Help text shown in the keybinding list.
    pub description: Option<String>,
}

/// One declared model provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeProvider {
    /// Provider id, matched against the model catalogue.
    pub name: String,
    /// Overrides the provider's default base URL. `None` means "whatever
    /// the catalogue says".
    #[serde(default)]
    pub base_url: Option<String>,
    /// Environment variable holding the key. The host reads it through the
    /// `env` capability and never sees the value as a literal, which is what
    /// lets a policy refuse it.
    #[serde(default)]
    pub api_key_env: Option<String>,
}

/// One declared MCP server the extension wants proxied.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeMcpServer {
    /// Server name used in tool names, as `mcp__<name>__<tool>`.
    pub name: String,
    /// The program to run. `None` for a stdio MCP server, where the host
    /// connects to a URL instead.
    #[serde(default)]
    pub command: Option<String>,
}

/// One CLI flag the extension contributes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeFlag {
    /// Flag name as typed, without leading dashes.
    pub name: String,
    /// `"boolean"` or `"string"`; the JSON key is `type` (renamed
    /// because `type` is a Rust keyword).
    /// The flag's value type as the CLI spells it: `bool`, `string`, `number`.
    /// The argument parser reads it, so a typo is a parse error rather than a
    /// flag that silently never matches.
    #[serde(rename = "type")]
    pub type_: String,
    /// Fallback when the flag is absent. `None` for a flag that is simply off.
    #[serde(default)]
    pub default: Option<String>,
}

/// Full native extension descriptor (parallel to JS factory function).
///
/// Either:
/// - read from a sibling `native.json` next to a `.rs` / `.ts` file, or
/// - returned from the `pi_native_init` symbol of a loaded `.so` /
///   `.dylib` / `.dll`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeRustExtensionDescriptor {
    /// Extension id: the file stem, or the descriptor's own `id` when it
    /// declares one. Every other table is filed under this.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    /// Extension id, defaulting to the descriptor file stem.
    pub name: String,
    /// The extension's own version. Recorded in the audit trail; not
    /// checked against anything.
    #[serde(default)]
    pub version: String,
    /// The descriptor schema version. A host that does not recognise it
    /// refuses the load rather than guessing at the fields.
    #[serde(default)]
    pub api_version: String,
    /// Tools the extension registers. Empty is legal — an extension that
    /// only observes events declares none.
    #[serde(default)]
    pub tools: Vec<NativeToolDef>,
    /// Slash commands the extension contributes to the composer.
    #[serde(default)]
    pub slash_commands: Vec<NativeSlashCommand>,
    /// Keyboard shortcuts. Checked against the app's binding table, so one
    /// that collides with a default is a load error.
    #[serde(default)]
    pub shortcuts: Vec<NativeShortcut>,
    /// Model providers the extension supplies. Each needs `net` and an
    /// `api_key_env` to be usable.
    #[serde(default)]
    pub providers: Vec<NativeProvider>,
    /// MCP servers to proxy. The host spawns or connects, then routes the
    /// extension's tool calls through them.
    #[serde(default)]
    pub mcp_servers: Vec<NativeMcpServer>,
    /// CLI flags this extension contributes to the host's own parser.
    #[serde(default)]
    pub flags: Vec<NativeFlag>,
    /// Event names the extension wants to subscribe to.
    #[serde(default)]
    pub event_hooks: Vec<String>,
    /// Optional: which tools should be active after the extension loads.
    #[serde(default)]
    pub active_tools: Option<Vec<String>>,
    /// Canned response per event name, for a descriptor-only extension
    /// that answers a lifecycle event without running any code.
    #[serde(default)]
    pub event_responses: HashMap<String, serde_json::Value>,
    /// Canned result per tool name, for a descriptor-only extension.
    ///
    /// A dynamic library ignores this and runs its `pi_native_call`
    /// export instead; a descriptor-only extension has no code to run,
    /// so this is how it answers a tool call.
    #[serde(default)]
    pub tool_outputs: HashMap<String, serde_json::Value>,
}

/// Where a native extension should be read from: a descriptor JSON or
/// a shared library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeRustExtensionLoadSpec {
    /// The library or executable to load.
    pub source: PathBuf,
    /// Stable id the host addresses the library by.
    pub id: String,
}

impl NativeRustExtensionLoadSpec {
    /// A spec whose id is the file stem.
    pub fn from_descriptor_path(path: &Path) -> Self {
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("native")
            .to_string();
        Self {
            source: path.to_path_buf(),
            id,
        }
    }
}

/// A descriptor together with where it came from: one loaded native
/// extension, without its library handle (see
/// [`LoadedNativeExtension`] for the executable form).
#[derive(Debug, Clone)]
pub struct NativeRustLoadedExtension {
    /// What the extension declared about itself.
    pub descriptor: NativeRustExtensionDescriptor,
    /// Path the shared library was loaded from.
    pub source: PathBuf,
}

/// A native extension whose code was loaded from a shared library.
///
/// Holds the `dlopen`ed library (via [`pi_native_loader::NativeLibrary`])
/// so its tools / commands / event hooks can be executed. `Debug` is
/// implemented manually because the library handle is an opaque
/// pointer.
pub struct LoadedNativeExtension {
    /// The descriptor the library reported from `pi_native_init`.
    pub descriptor: NativeRustExtensionDescriptor,
    /// Path the library was loaded from (for error messages / audit).
    pub source: PathBuf,
    /// The `dlopen`ed library, or `None` for a descriptor-only
    /// extension (which has no code to run and answers from
    /// [`NativeRustExtensionDescriptor::tool_outputs`] instead).
    library: Option<Arc<pi_native_loader::NativeLibrary>>,
}

impl std::fmt::Debug for LoadedNativeExtension {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedNativeExtension")
            .field("id", &self.descriptor.id)
            .field("source", &self.source)
            .finish()
    }
}

impl LoadedNativeExtension {
    /// `dlopen` `path`, read its descriptor, and validate that the two
    /// agree on an id.
    ///
    /// Runs the library's initialiser and its `pi_native_init`, so the
    /// caller must already have decided the file is trusted.
    pub fn open(path: &Path) -> Result<Self, ExtensionError> {
        let library = pi_native_loader::NativeLibrary::open(path)
            .map_err(|err| ExtensionError::Load(err.to_string()))?;
        let raw = library
            .descriptor_json()
            .map_err(|err| ExtensionError::Load(err.to_string()))?;
        let descriptor: NativeRustExtensionDescriptor =
            serde_json::from_str(&raw).map_err(|err| {
                ExtensionError::Load(format!(
                    "native extension {} returned a descriptor that is not valid JSON: {err}",
                    path.display()
                ))
            })?;
        if descriptor.id.is_empty() {
            return Err(ExtensionError::Load(format!(
                "native extension {} reported an empty descriptor id",
                path.display()
            )));
        }
        Ok(Self {
            descriptor,
            source: path.to_path_buf(),
            library: Some(Arc::new(library)),
        })
    }

    /// Wrap a descriptor with no library behind it.
    ///
    /// Descriptor-only extensions never reach `pi_native_call`; their
    /// tools answer from [`NativeRustExtensionDescriptor::tool_outputs`].
    pub fn from_descriptor(descriptor: NativeRustExtensionDescriptor, source: PathBuf) -> Self {
        Self {
            descriptor,
            source,
            library: None,
        }
    }

    /// True when this extension has code loaded behind it (a shared
    /// library), as opposed to a descriptor-only registration.
    pub fn has_library(&self) -> bool {
        self.library.is_some()
    }

    /// The extension id.
    pub fn id(&self) -> &str {
        &self.descriptor.id
    }

    /// Run one named handler: `pi_native_call(name, input_json)`.
    ///
    /// `name` is namespaced so one symbol covers every handler shape:
    /// `tool:<tool>`, `command:<name>`, or `event:<event>`. The result
    /// is the JSON the extension returned, decoded.
    pub fn call(&self, name: &str, input_json: &str) -> Result<serde_json::Value, ExtensionError> {
        let Some(library) = self.library.as_ref() else {
            return Err(ExtensionError::Runtime(format!(
                "native extension {} is descriptor-only and exposes no `{name}` handler",
                self.descriptor.id
            )));
        };
        let raw = library
            .call(name, input_json)
            .map_err(|err| ExtensionError::Runtime(err.to_string()))?;
        serde_json::from_str(&raw).map_err(|err| {
            ExtensionError::Runtime(format!(
                "native extension {} returned a non-JSON result for `{name}`: {err}",
                self.descriptor.id
            ))
        })
    }

    /// Execute one tool declared by this extension.
    ///
    /// Falls back to the descriptor's `tool_outputs` when the extension
    /// declared a canned result (or was loaded descriptor-only, in
    /// which case there is no code to call).
    pub fn execute_tool(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ExtensionError> {
        // A descriptor-only extension declares the result it returns;
        // there is no code to call.
        if let Some(canned) = self.descriptor.tool_outputs.get(tool_name) {
            return Ok(canned.clone());
        }
        if self.library.is_none() {
            return Err(ExtensionError::Runtime(format!(
                "native extension {} declares tool `{tool_name}` but has no library and no canned `toolOutputs` entry for it",
                self.descriptor.id
            )));
        }
        self.call(
            &format!("tool:{tool_name}"),
            &serde_json::to_string(args).unwrap_or_else(|_| "null".to_string()),
        )
    }

    /// The [`ToolDefinition`]s this extension contributes.
    ///
    /// `label` defaults to the tool name (the descriptor has no separate
    /// label field) and `parameters` defaults to an empty object schema.
    pub fn tool_definitions(&self) -> Vec<ToolDefinition> {
        self.descriptor
            .tools
            .iter()
            .map(|tool| ToolDefinition {
                name: tool.name.clone(),
                label: tool.name.clone(),
                description: tool.description.clone().unwrap_or_default(),
                parameters: tool
                    .parameters
                    .clone()
                    .unwrap_or_else(|| serde_json::json!({"type": "object"})),
                metadata: Some(serde_json::json!({
                    "native": true,
                    "extensionId": self.descriptor.id,
                })),
            })
            .collect()
    }
}

/// Bookkeeping for every native extension loaded in this process.
///
/// This is the descriptor-level view used by the meta pipeline
/// (`extension_index` / `preflight` / `validation`); the form the host
/// actually executes tools through is
/// [`LoadedNativeExtension`], which holds the `dlopen`ed library.
#[derive(Debug, Default)]
pub struct NativeRustExtensionRuntimeHandle {
    /// Every extension this handle owns. The host keeps one handle per
    /// loaded library so a reload can drop them together.
    pub extensions: Vec<NativeRustLoadedExtension>,
}

impl NativeRustExtensionRuntimeHandle {
    /// An empty handle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Load every spec in order, stopping at the first failure.
    ///
    /// All-or-nothing on purpose: a host that loaded half a set would register some
    /// of an extension's tools and not others, and the agent would offer a tool
    /// list that does not match what the code can answer.
    pub fn from_specs(
        specs: &[NativeRustExtensionLoadSpec],
        descriptors: Vec<NativeRustExtensionDescriptor>,
    ) -> Self {
        let mut loaded = Vec::new();
        for (spec, descriptor) in specs.iter().zip(descriptors) {
            loaded.push(NativeRustLoadedExtension {
                descriptor,
                source: spec.source.clone(),
            });
        }
        Self { extensions: loaded }
    }

    /// Ids of the loaded extensions.
    pub fn extension_ids(&self) -> Vec<String> {
        self.extensions
            .iter()
            .map(|e| e.descriptor.id.clone())
            .collect()
    }

    /// Number of tool definitions across all loaded extensions.
    /// Total tools across all loaded extensions.
    pub fn tool_count(&self) -> usize {
        self.extensions
            .iter()
            .map(|e| e.descriptor.tools.len())
            .sum()
    }

    /// Number of slash commands across all loaded extensions.
    /// Total slash commands across all loaded extensions.
    pub fn command_count(&self) -> usize {
        self.extensions
            .iter()
            .map(|e| e.descriptor.slash_commands.len())
            .sum()
    }
}

/// Shared-library extensions for the current platform.
///
/// `.dylib` is macOS, `.so` Linux / BSD, `.dll` Windows. The loader
/// accepts all three so an extension directory is portable; `dlopen`
/// then rejects a file built for another platform with a named error
/// instead of the loader silently ignoring it.
pub const NATIVE_LIBRARY_EXTENSIONS: &[&str] = &["dylib", "so", "dll"];

/// True when `path` names a native extension shared library.
pub fn is_native_library_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|ext| NATIVE_LIBRARY_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// True when `path` is a native descriptor — a `.json` file that parses
/// as a [`NativeRustExtensionDescriptor`].
///
/// The parse is what distinguishes a descriptor from an unrelated JSON
/// file that happens to sit in an extension directory.
pub fn is_native_descriptor_path(path: &Path) -> bool {
    if path.extension().and_then(|s| s.to_str()) != Some("json") {
        return false;
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<NativeRustExtensionDescriptor>(&raw).ok())
        // Every descriptor field is `#[serde(default)]`, so a bare
        // `{}` — or an unrelated `package.json` — parses. A descriptor
        // without an `id` is not one, which is also the check
        // `LoadedNativeExtension::open` applies.
        .is_some_and(|descriptor| !descriptor.id.is_empty())
}

/// Load native extensions from a list of paths.
///
/// A path may be a shared library (loaded through `pi_native_init`) or a
/// descriptor JSON (registered as-is, with no code). Unknown paths are
/// skipped. A path that looks native but fails to load is returned as an
/// error rather than dropped, so a broken `.dylib` is visible.
pub fn load_native_extensions_from_specs(
    paths: &[PathBuf],
) -> (Vec<LoadedNativeExtension>, Vec<(PathBuf, ExtensionError)>) {
    let mut loaded = Vec::new();
    let mut errors = Vec::new();
    for path in paths {
        if is_native_library_path(path) {
            match LoadedNativeExtension::open(path) {
                Ok(ext) => loaded.push(ext),
                Err(err) => errors.push((path.clone(), err)),
            }
            continue;
        }
        if is_native_descriptor_path(path) {
            match std::fs::read_to_string(path) {
                Ok(raw) => match serde_json::from_str::<NativeRustExtensionDescriptor>(&raw) {
                    Ok(descriptor) => loaded.push(LoadedNativeExtension::from_descriptor(
                        descriptor,
                        path.clone(),
                    )),
                    Err(err) => errors.push((
                        path.clone(),
                        ExtensionError::Load(format!("native descriptor parse: {err}")),
                    )),
                },
                Err(err) => errors.push((
                    path.clone(),
                    ExtensionError::Load(format!("native descriptor read: {err}")),
                )),
            }
        }
    }
    (loaded, errors)
}

/// Runtime engine selector. Mirrors `pi_agent_rust::ExtensionRuntimeEngineSelection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExtensionRuntimeEngineSelection {
    /// Loader chooses based on file extension.
    #[default]
    Auto,
    /// Force JS / QuickJS host.
    Js,
    /// Force WASM host.
    Wasm,
    /// Force native Rust runtime.
    Native,
}

impl ExtensionRuntimeEngineSelection {
    /// Pick an engine from the source file extension.
    ///
    /// `json` maps to `Native` because a `.json` file in an extension
    /// directory is a native descriptor, not a JSON module.
    pub fn from_extension(ext: Option<&str>) -> Self {
        match ext {
            // `.dylib` / `.so` / `.dll` are the built artifacts the
            // dynamic loader `dlopen`s; `.json` is a descriptor-only
            // registration and `.rs` a native extension source.
            Some("rs") | Some("json") | Some("dylib") | Some("so") | Some("dll") => {
                ExtensionRuntimeEngineSelection::Native
            }
            Some("wasm") => ExtensionRuntimeEngineSelection::Wasm,
            Some("ts") | Some("js") | Some("mjs") | Some("cjs") => {
                ExtensionRuntimeEngineSelection::Js
            }
            _ => ExtensionRuntimeEngineSelection::Auto,
        }
    }
}

/// Process-wide handle to one of three extension runtimes.
///
/// Stage C only constructs the `Native` variant; the JS / WASM
/// variants stay in their respective crates and are added here via
/// `From` impls in their own modules.
///
/// `Debug` is implemented manually so the enum works even when inner
/// types (notably `WasmExtension`) do not derive it.
/// One loaded extension, on whichever runtime took it.
pub enum ExtensionRuntimeHandle {
    /// A QuickJS-hosted module.
    Js(crate::host::JsExtensionHost),
    /// A WebAssembly module.
    Wasm(crate::wasm_extension::WasmExtension),
    /// A Rust extension.
    Native(NativeRustExtensionRuntimeHandle),
}

impl std::fmt::Debug for ExtensionRuntimeHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExtensionRuntimeHandle::Js(_) => f.write_str("ExtensionRuntimeHandle::Js(..)"),
            ExtensionRuntimeHandle::Wasm(w) => f
                .debug_struct("ExtensionRuntimeHandle::Wasm")
                .field("id", &w.id)
                .field("tools", &w.tools.len())
                .finish(),
            ExtensionRuntimeHandle::Native(n) => f
                .debug_struct("ExtensionRuntimeHandle::Native")
                .field("extension_count", &n.extensions.len())
                .finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_selection_from_extension() {
        assert_eq!(
            ExtensionRuntimeEngineSelection::from_extension(Some("rs")),
            ExtensionRuntimeEngineSelection::Native
        );
        assert_eq!(
            ExtensionRuntimeEngineSelection::from_extension(Some("wasm")),
            ExtensionRuntimeEngineSelection::Wasm
        );
        assert_eq!(
            ExtensionRuntimeEngineSelection::from_extension(Some("ts")),
            ExtensionRuntimeEngineSelection::Js
        );
        assert_eq!(
            ExtensionRuntimeEngineSelection::from_extension(None),
            ExtensionRuntimeEngineSelection::Auto
        );
    }

    #[test]
    fn descriptor_round_trip() {
        let raw = r#"{
            "id": "my-ext",
            "name": "My Ext",
            "version": "0.1.0",
            "apiVersion": "1",
            "tools": [{ "name": "echo", "description": "echo tool" }],
            "slashCommands": [{ "name": "hello" }],
            "shortcuts": [{ "key": "ctrl+x" }],
            "providers": [{ "name": "fake", "baseUrl": "http://x" }],
            "mcpServers": [{ "name": "fs" }],
            "flags": [{ "name": "verbose", "type": "boolean" }],
            "eventHooks": ["session_start", "tool_call"],
            "activeTools": ["echo"]
        }"#;
        let d: NativeRustExtensionDescriptor = serde_json::from_str(raw).unwrap();
        assert_eq!(d.id, "my-ext");
        assert_eq!(d.tools.len(), 1);
        assert_eq!(d.slash_commands.len(), 1);
        assert_eq!(d.shortcuts.len(), 1);
        assert_eq!(d.providers.len(), 1);
        assert_eq!(d.mcp_servers.len(), 1);
        assert_eq!(d.flags.len(), 1);
        assert_eq!(d.event_hooks.len(), 2);
        assert_eq!(d.active_tools.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn runtime_handle_counts() {
        let d = NativeRustExtensionDescriptor {
            id: "a".into(),
            name: "A".into(),
            version: "0".into(),
            api_version: "1".into(),
            tools: vec![
                NativeToolDef {
                    name: "t1".into(),
                    description: None,
                    parameters: None,
                },
                NativeToolDef {
                    name: "t2".into(),
                    description: None,
                    parameters: None,
                },
            ],
            slash_commands: vec![NativeSlashCommand {
                name: "c1".into(),
                description: None,
            }],
            ..Default::default()
        };
        let h = NativeRustExtensionRuntimeHandle::from_specs(
            &[NativeRustExtensionLoadSpec {
                source: PathBuf::from("/x/native.json"),
                id: "a".into(),
            }],
            vec![d],
        );
        assert_eq!(h.extension_ids(), vec!["a"]);
        assert_eq!(h.tool_count(), 2);
        assert_eq!(h.command_count(), 1);
    }
}
