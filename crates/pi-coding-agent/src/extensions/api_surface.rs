//! Stable API surface enumeration for [`required_api`] manifest checking.
//!
//! Mirrors the parity-tracking layer in
//! `packages/coding-agent/src/core/extensions/types.ts`. Every public
//! extension method, lifecycle event, and tool hook lives in exactly one
//! place in the Rust source; this module re-exports those names as a
//! stable, sorted list that the manifest validator compares against.
//!
//! ## Why a hand-curated list?
//!
//! The alternative — reflective enumeration of every `impl Trait for ...`
//! — would couple the contract to implementation noise (private helpers,
//! trait aliases, generated code). A flat list is easy to audit, easy
//! to diff against the upstream TS source, and easy to keep in sync with
//! `docs/API_STABILITY.md`.
//!
//! [`required_api`]: crate::extensions::required_api

use pi_extensions::{RUST_ONLY_EVENT_NAMES, UPSTREAM_EVENT_NAMES};

/// Every event name `pi.on` accepts, built from the two tables in
/// [`pi_extensions::events`] rather than repeated here.
///
/// The two tables are the single source of truth: `pi-extensions` owns
/// them because the shim's `UPSTREAM_EVENT_NAMES` array and the host's
/// `is_known_event_name` both read the same names, and a unit test in
/// that crate fails when the shim and the host drift. Copying the names
/// into a third list here is exactly the drift this avoids — a
/// `STABLE_API` entry named `lifecycle.beforeProviderRequest` would
/// validate a manifest that no `pi.on` call can ever match, because the
/// shim only accepts the snake_case spelling.
const EVENT_NAMES: &[&str] = &{
    let mut names: [&str; UPSTREAM_EVENT_NAMES.len() + RUST_ONLY_EVENT_NAMES.len()] =
        [""; UPSTREAM_EVENT_NAMES.len() + RUST_ONLY_EVENT_NAMES.len()];
    let mut i = 0;
    while i < UPSTREAM_EVENT_NAMES.len() {
        names[i] = UPSTREAM_EVENT_NAMES[i];
        i += 1;
    }
    let mut j = 0;
    while j < RUST_ONLY_EVENT_NAMES.len() {
        names[UPSTREAM_EVENT_NAMES.len() + j] = RUST_ONLY_EVENT_NAMES[j];
        j += 1;
    }
    names
};

/// One stable identifier for an extension-facing API. The strings are
/// the same names an extension manifest uses (`required_api: ["ui.setWidget", ...]`)
/// and the same names the JS shim surfaces through `pi.on(...)` /
/// `pi.ui.*`. They are sorted alphabetically.
pub const STABLE_API: &[&str] = &[
    // Sorted alphabetically (test `stable_api_is_sorted_and_unique`
    // enforces this). Names that share a prefix stay grouped.
    //
    // Event names are NOT listed here — they come from `EVENT_NAMES`
    // below, which is derived from the host's own event table. Only the
    // *methods* an extension may call are enumerated by hand, because
    // they have no single upstream table to copy from: `pi.*` methods
    // come from `ExtensionAPI`, `ui.*` from `ExtensionUIContext`, and
    // the Rust `ctx` object from `buildCtx` in the shim.
    "abort",
    "append_entry",
    "ctx.executeTool",
    "ctx.model",
    "ctx.sessionManager",
    "ctx.tools",
    "exec",
    "get_active_tools",
    "get_all_tools",
    "get_commands",
    "get_flag",
    "get_mcp_servers",
    "get_session_name",
    "get_settings",
    "get_thinking_level",
    "on",
    "register_command",
    "register_entry_renderer",
    "register_flag",
    "register_mcp_server",
    "register_message_renderer",
    "register_provider",
    "register_shortcut",
    "register_tool",
    "register_tool_renderer",
    "register_virtual_model",
    "send_message",
    "send_user_message",
    "set_active_tools",
    "set_label",
    "set_model",
    "set_session_name",
    "set_thinking_level",
    "ui.addAutocompleteProvider",
    "ui.confirm",
    "ui.custom",
    "ui.editor",
    "ui.getAllThemes",
    "ui.getEditorComponent",
    "ui.getEditorText",
    "ui.getTheme",
    "ui.getToolsExpanded",
    "ui.input",
    "ui.notify",
    "ui.pasteToEditor",
    "ui.select",
    "ui.setEditorComponent",
    "ui.setEditorText",
    "ui.setFooter",
    "ui.setHeader",
    "ui.setHiddenThinkingLabel",
    "ui.setStatus",
    "ui.setTheme",
    "ui.setTitle",
    "ui.setToolsExpanded",
    "ui.setWidget",
    "ui.setWorkingIndicator",
    "ui.setWorkingMessage",
    "ui.setWorkingVisible",
    "ui.theme",
    "unregister_mcp_server",
    "unregister_provider",
    "unregister_virtual_model",
];
/// True iff `name` is part of the stable API surface — either an event
/// name the host can deliver or a method the shim defines.
///
/// The event half is answered from [`EVENT_NAMES`], which is derived
/// from the host's own table, so `is_stable` can never accept an event
/// spelling that no `pi.on` call would match.
pub fn is_stable(name: &str) -> bool {
    STABLE_API.contains(&name) || EVENT_NAMES.contains(&name)
}

/// Sorted difference: every entry in `required` that is not part of
/// the stable surface. Empty means the manifest is satisfiable on this
/// build.
pub fn missing(required: &[String]) -> Vec<String> {
    let mut missing: Vec<String> = required
        .iter()
        .filter(|name| !is_stable(name))
        .cloned()
        .collect();
    missing.sort();
    missing
}

/// The checked-in coverage baseline (`scripts/extension_api_coverage_baseline.json`): for every
/// axis of upstream's extension API (`pi`, `ctx`, `ctx.ui`, `ctx.tool`, `event`, `modelRegistry`,
/// `providerConfig`, `sessionManager`, `tool`, `theme`, `component`), every member parsed out of
/// `core/extensions/types.ts` with its state: `covered`, `gap` (defined but answers a constant or
/// an unimplemented error) or `missing`.
///
/// `STABLE_API` above is the hand-curated list `required_api` manifests are checked against; this
/// is the complete member set, regenerated by `scripts/extension_api_coverage.py
/// --write-baseline` and gated by `--check` in CI, so it cannot rot the way a list does.
pub const COVERAGE_BASELINE_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../scripts/extension_api_coverage_baseline.json"
));

/// One upstream member this build does not fully implement.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnimplementedMember {
    /// Axis, for example `providerConfig` or `tool`.
    pub axis: String,
    /// Member name, as upstream spells it.
    pub member: String,
    /// `gap` (defined, but not really implemented) or `missing` (not defined).
    pub state: String,
}

impl std::fmt::Display for UnimplementedMember {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}.{}", self.state, self.axis, self.member)
    }
}

/// Every upstream extension API member that is not `covered` in the checked-in baseline, sorted
/// by axis then member. Empty means the build implements the whole upstream surface.
pub fn unimplemented_members() -> Vec<UnimplementedMember> {
    let baseline: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> =
        serde_json::from_str(COVERAGE_BASELINE_JSON)
            .expect("extension_api_coverage_baseline.json is generated and valid JSON");
    let mut out = Vec::new();
    for (axis, members) in baseline {
        for (member, state) in members {
            if state != "covered" {
                out.push(UnimplementedMember {
                    axis: axis.clone(),
                    member,
                    state,
                });
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_extensions::runtime::PRELUDE_SOURCE;

    #[test]
    fn coverage_baseline_lists_the_complete_upstream_member_set() {
        let baseline: std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<String, String>,
        > = serde_json::from_str(COVERAGE_BASELINE_JSON).expect("valid baseline");
        // Not a hand-picked subset: the whole `ExtensionAPI` interface (33 members) and every
        // `pi.on` event overload (41).
        assert_eq!(baseline["pi"].len(), 33);
        assert_eq!(baseline["event"].len(), 41);
        for member in [
            "getSettings",
            "registerToolRenderer",
            "registerVirtualModel",
            "unregisterVirtualModel",
            "registerMcpServer",
            "unregisterMcpServer",
            "getMcpServers",
        ] {
            assert_eq!(baseline["pi"][member], "covered", "pi.{member}");
        }
        assert_eq!(baseline["ctx.tool"]["executeTool"], "covered");
        assert_eq!(baseline["ctx.tool"]["tools"], "covered");
        assert_eq!(baseline["event"]["project_trust"], "covered");
    }

    #[test]
    fn unimplemented_members_report_what_is_still_missing() {
        let remaining = unimplemented_members();
        // The whole upstream surface is implemented, including the ToolDefinition callbacks
        // `prepareLoadout` / `reachesTools` and the classify / generateImages, ProviderConfig
        // headers / authHeader / refreshModels, buildSessionProjection and theme.style members.
        let names: Vec<String> = remaining.iter().map(|m| m.to_string()).collect();
        assert!(names.is_empty(), "{names:?}");
        for implemented in [
            "modelRegistry.classify",
            "modelRegistry.generateImages",
            "providerConfig.headers",
            "providerConfig.authHeader",
            "providerConfig.refreshModels",
            "sessionManager.buildSessionProjection",
            "theme.style",
            "tool.exposure",
            "tool.prepareLoadout",
            "tool.reachesTools",
        ] {
            assert!(
                !names.iter().any(|n| n.ends_with(implemented)),
                "{implemented} is covered: {names:?}"
            );
        }
        assert!(
            !names.iter().any(|n| n.contains("registerVirtualModel")),
            "{names:?}"
        );
        let mut sorted = remaining.clone();
        sorted.sort();
        assert_eq!(sorted, remaining);
    }

    #[test]
    fn stable_api_is_sorted_and_unique() {
        let mut sorted = STABLE_API.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, STABLE_API, "STABLE_API must be sorted and unique");
    }

    #[test]
    fn every_entry_is_recognised() {
        for name in STABLE_API {
            assert!(is_stable(name), "{name} must round-trip through is_stable");
        }
        for name in EVENT_NAMES {
            assert!(
                is_stable(name),
                "event {name} must round-trip through is_stable"
            );
        }
    }

    #[test]
    fn event_names_come_from_the_host_event_table() {
        // The two tables this module derives from are the same ones the
        // shim's `UPSTREAM_EVENT_NAMES` array and the host's
        // `is_known_event_name` read. A name accepted here must be one
        // the host can actually deliver.
        assert_eq!(
            EVENT_NAMES.len(),
            UPSTREAM_EVENT_NAMES.len() + RUST_ONLY_EVENT_NAMES.len()
        );
        for name in EVENT_NAMES {
            assert!(
                pi_extensions::is_known_event_name(name),
                "{name} is in EVENT_NAMES but the host cannot deliver it"
            );
        }
    }

    /// The camelCase spelling the shim uses for a `STABLE_API` method.
    ///
    /// `ui.setWidget` -> `setWidget`; `get_active_tools` -> `getActiveTools`.
    fn shim_method_name(stable_name: &str) -> String {
        let tail = match stable_name.split_once('.') {
            Some((_namespace, method)) => method,
            None => stable_name,
        };
        // `get_active_tools` -> `getActiveTools`; a `ui.setWidget` name is
        // already camelCase and passes through unchanged.
        let mut out = String::with_capacity(tail.len());
        let mut upper_next = false;
        for ch in tail.chars() {
            if ch == '_' {
                upper_next = true;
            } else if upper_next {
                out.extend(ch.to_uppercase());
                upper_next = false;
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn every_stable_method_exists_in_the_shim() {
        // The failure this pins is a `STABLE_API` entry with no shim
        // implementation behind it. Such an entry makes
        // `validate_required_api` tell a plugin author their dependency
        // is satisfied, and the first call then throws
        // `TypeError: ... is not a function` — a lie the author has no
        // way to see coming.
        for name in STABLE_API {
            let method = shim_method_name(name);
            // Three spellings: a method shorthand (`setWidget(`), an object
            // literal key (`setWidget:`), and an accessor (`get model()`),
            // which is how the two lazy `ctx` fields are defined so their
            // snapshot pull stays off the per-tool-call path.
            assert!(
                PRELUDE_SOURCE.contains(&format!("{method}("))
                    || PRELUDE_SOURCE.contains(&format!("{method}:"))
                    || PRELUDE_SOURCE.contains(&format!("get {method}(")),
                "STABLE_API lists {name} but the shim defines no `{method}`"
            );
        }
    }

    #[test]
    fn missing_returns_only_unknown_names() {
        let required = vec![
            "turn_start".to_string(),
            "ui.setWidget".to_string(),
            "ui.noSuchMethod".to_string(),
        ];
        let mut missing = missing(&required);
        missing.sort();
        assert_eq!(missing, vec!["ui.noSuchMethod".to_string()]);
    }

    #[test]
    fn empty_required_list_has_no_missing_entries() {
        assert!(missing(&[]).is_empty());
        // An empty string is not a stable name — `missing` surfaces it.
        assert_eq!(missing(&[String::new()]), vec![String::new()]);
    }

    #[test]
    fn unknown_name_is_reported() {
        assert!(!is_stable("ui.notARealMethod"));
        assert!(!is_stable("totally-made-up"));
    }

    #[test]
    fn no_entry_uses_a_dotted_lifecycle_alias() {
        // `lifecycle.beforeProviderRequest` reads like an event name but
        // the shim only accepts `before_provider_request`, so a manifest
        // declaring the dotted form validated against a name no `pi.on`
        // call can ever match. Event names must be the host's spelling.
        for name in STABLE_API {
            assert!(
                !name.starts_with("lifecycle."),
                "{name} is a dotted alias, not an event name the shim accepts"
            );
        }
    }

    #[test]
    fn stable_api_lists_every_top_level_api_method() {
        // The `ExtensionAPI` methods that aren't under the `ui.`
        // namespace, in the shim's camelCase spelling. Pinned as a
        // sorted list so adding a method is a deliberate test edit
        // (not silent drift).
        let expected = [
            "append_entry",
            "exec",
            "get_active_tools",
            "get_all_tools",
            "get_commands",
            "get_flag",
            "get_mcp_servers",
            "get_session_name",
            "get_settings",
            "get_thinking_level",
            "on",
            "register_command",
            "register_entry_renderer",
            "register_flag",
            "register_mcp_server",
            "register_message_renderer",
            "register_provider",
            "register_shortcut",
            "register_tool",
            "register_tool_renderer",
            "register_virtual_model",
            "send_message",
            "send_user_message",
            "set_active_tools",
            "set_label",
            "set_model",
            "set_session_name",
            "set_thinking_level",
            "unregister_mcp_server",
            "unregister_provider",
            "unregister_virtual_model",
        ];
        for name in expected {
            assert!(
                is_stable(name),
                "top-level ExtensionAPI method {name} must be in STABLE_API"
            );
        }
    }

    #[test]
    fn stable_api_lists_every_ui_method_the_shim_defines() {
        // `ExtensionUIContext` from
        // `packages/coding-agent/src/core/extensions/types.ts:130-283`.
        // The four `register*` methods on the upstream `pi` object are
        // deliberately absent: upstream declares them on
        // `ExtensionAPI`, not on `ExtensionUIContext`, and the shim puts
        // them on `_pi`.
        let expected = [
            "ui.addAutocompleteProvider",
            "ui.confirm",
            "ui.custom",
            "ui.editor",
            "ui.getAllThemes",
            "ui.getEditorComponent",
            "ui.getEditorText",
            "ui.getTheme",
            "ui.getToolsExpanded",
            "ui.input",
            "ui.notify",
            "ui.pasteToEditor",
            "ui.select",
            "ui.setEditorComponent",
            "ui.setEditorText",
            "ui.setFooter",
            "ui.setHeader",
            "ui.setHiddenThinkingLabel",
            "ui.setStatus",
            "ui.setTheme",
            "ui.setTitle",
            "ui.setToolsExpanded",
            "ui.setWidget",
            "ui.setWorkingIndicator",
            "ui.setWorkingMessage",
            "ui.setWorkingVisible",
            "ui.theme",
        ];
        for name in expected {
            assert!(is_stable(name), "{name} must be in STABLE_API");
        }
    }
}
