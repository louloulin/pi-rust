//! Upstream event-name table shared by the host and the JS shim.
//!
//! The plugin-facing API is `pi.on("<name>", handler)`. That name is what the
//! shim keys its handler map on, and what the host compares against when it
//! decides whether an event has any subscriber
//! ([`ExtensionRuntime::has_subscriber_for`](crate::ExtensionRuntime::has_subscriber_for)).
//! One name is a historical alias and two are port-only tags:
//!
//! * `session_end` — Stage 3 shipped the tag before the upstream name was
//!   settled; it is an alias of `session_shutdown`.
//! * `session_fork`, `user_message` — real `pi-protocol` events with no
//!   upstream counterpart, kept in [`RUST_ONLY_EVENT_NAMES`] so the upstream
//!   table stays a faithful copy of the reference TypeScript.
//!
//! Keeping the list here (instead of only in the shim) lets a test assert the
//! two sides agree, which is the same "the doc and the code cannot drift"
//! pattern `pi-rust/scripts/extension_event_coverage.py --check-doc` uses for
//! the parity document.

/// Every event name a plugin may pass to `pi.on`, in upstream declaration
/// order.
///
/// Mirrors the `UPSTREAM_EVENT_NAMES` array in `runtime/prelude.mjs`; a
/// unit test fails when the two drift. A second test re-derives the list
/// from the upstream checkout, so this constant cannot keep a name upstream
/// never had — which is exactly how `session_fork` stayed here for a while
/// after it was found to be a port-only event.
pub const UPSTREAM_EVENT_NAMES: [&str; 41] = [
    "project_trust",
    "resources_discover",
    "session_start",
    "session_info_changed",
    "session_before_switch",
    "session_before_fork",
    "session_before_compact",
    "session_compact",
    "session_compact_failed",
    "session_shutdown",
    "mcp_servers_change",
    "session_before_tree",
    "session_tree",
    "context",
    "context_with_system",
    "cache_warming_decision",
    "before_provider_request",
    "before_provider_headers",
    "after_provider_response",
    "provider_stream_event",
    "before_agent_start",
    "agent_start",
    "agent_end",
    "agent_before_settle",
    "agent_settled",
    "ui_prompt_start",
    "ui_prompt_end",
    "turn_start",
    "turn_end",
    "message_start",
    "message_update",
    "message_end",
    "tool_execution_start",
    "tool_execution_update",
    "tool_execution_end",
    "model_select",
    "thinking_level_select",
    "tool_call",
    "tool_result",
    "user_bash",
    "input",
];

/// Tags the Rust port added that upstream has no equivalent for.
///
/// `session_fork` is emitted by the interactive loop after a successful
/// `/tree` fork (`ExtensionEvent::SessionFork`); `user_message` predates
/// the fork event. Both are deliverable and subscribable, and neither is
/// spelled by any published extension, so they are deliberately absent from
/// [`UPSTREAM_EVENT_NAMES`].
pub const RUST_ONLY_EVENT_NAMES: [&str; 2] = ["session_fork", "user_message"];

/// Name aliases the shim and the host both resolve: the key is what a plugin
/// may write, the value is the canonical name the host emits.
pub const EVENT_ALIASES: [(&str, &str); 1] = [("session_end", "session_shutdown")];

/// Resolve a plugin-supplied event name to the canonical one.
///
/// Both `pi.on` and the host's `has_subscriber_for` go through this, so a
/// subscription and a delivery can never disagree about which key they use.
pub fn canonical_event_name(name: &str) -> &str {
    match EVENT_ALIASES.iter().find(|(alias, _)| *alias == name) {
        Some((_, canonical)) => canonical,
        None => name,
    }
}

/// Whether `name` is an event the host can deliver (upstream name, Rust-only
/// name, or alias).
pub fn is_known_event_name(name: &str) -> bool {
    let canonical = canonical_event_name(name);
    UPSTREAM_EVENT_NAMES.contains(&canonical) || RUST_ONLY_EVENT_NAMES.contains(&canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::PRELUDE_SOURCE;

    /// The names printed inside one of the prelude's event-name arrays.
    fn prelude_event_names(constant: &str) -> Vec<String> {
        let needle = format!("const {constant} = Object.freeze([");
        let start = PRELUDE_SOURCE
            .find(&needle)
            .unwrap_or_else(|| panic!("the prelude must declare {constant}"));
        let rest = &PRELUDE_SOURCE[start..];
        let end = rest.find("]);").expect("array must be closed");
        rest[..end]
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                let inner = line.strip_prefix('"')?;
                let (name, _) = inner.split_once('"')?;
                Some(name.to_string())
            })
            .collect()
    }

    /// Assert the prelude's copy of `constant` equals the Rust table.
    fn assert_tables_agree(constant: &str, rust: &[&str]) {
        let shim = prelude_event_names(constant);
        assert_eq!(
            shim.len(),
            rust.len(),
            "the prelude's {constant} lists {} names, Rust lists {}: {shim:?}",
            shim.len(),
            rust.len()
        );
        for (index, (shim_name, rust_name)) in shim.iter().zip(rust.iter()).enumerate() {
            assert_eq!(
                shim_name, rust_name,
                "{constant} name {index} differs: shim `{shim_name}` vs Rust `{rust_name}`"
            );
        }
    }

    #[test]
    fn prelude_and_rust_event_tables_agree() {
        assert_tables_agree("UPSTREAM_EVENT_NAMES", &UPSTREAM_EVENT_NAMES);
        assert_tables_agree("RUST_ONLY_EVENT_NAMES", &RUST_ONLY_EVENT_NAMES);
    }

    /// The upstream TypeScript this table claims to mirror, if a checkout of
    /// the parent repository is reachable from this crate.
    fn upstream_types_ts() -> Option<std::path::PathBuf> {
        let mut dir: &std::path::Path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        loop {
            let candidate = dir.join("packages/coding-agent/src/core/extensions/types.ts");
            if candidate.is_file() {
                return Some(candidate);
            }
            dir = dir.parent()?;
        }
    }

    /// Re-derive the upstream table from the reference TypeScript.
    ///
    /// Skipped when there is no checkout beside the crate, so the crate still
    /// tests standalone. When there is one, this is the gate that keeps
    /// [`UPSTREAM_EVENT_NAMES`] honest in both directions: a name here that
    /// upstream does not declare is an invented API, and an upstream name
    /// missing here is a gap a published extension can hit with a
    /// `TypeError`-shaped surprise (upstream would have made it a compile
    /// error).
    #[test]
    fn upstream_event_table_is_the_documented_extraction() {
        let Some(path) = upstream_types_ts() else {
            return;
        };
        let source = std::fs::read_to_string(&path).expect("read upstream types.ts");
        let mut upstream: Vec<&str> = source
            .lines()
            .filter_map(|line| {
                let start = line.find("event: \"")?;
                let rest = &line[start + "event: \"".len()..];
                let end = rest.find('"')?;
                Some(&rest[..end])
            })
            .collect();
        upstream.sort_unstable();
        upstream.dedup();

        let mut declared: Vec<&str> = UPSTREAM_EVENT_NAMES.to_vec();
        declared.sort_unstable();

        let invented: Vec<&&str> = declared
            .iter()
            .filter(|name| !upstream.contains(name))
            .collect();
        assert!(
            invented.is_empty(),
            "UPSTREAM_EVENT_NAMES declares {} name(s) upstream does not: {invented:?}",
            invented.len()
        );

        let missing: Vec<&&str> = upstream
            .iter()
            .filter(|name| !declared.contains(name))
            .collect();
        assert!(
            missing.is_empty(),
            "upstream declares {} event(s) this table omits: {missing:?}",
            missing.len()
        );
    }

    #[test]
    fn aliases_resolve_and_are_known() {
        assert_eq!(canonical_event_name("session_end"), "session_shutdown");
        assert_eq!(canonical_event_name("session_start"), "session_start");
        assert!(is_known_event_name("session_end"));
        assert!(is_known_event_name("user_message"));
        assert!(!is_known_event_name("not_an_event"));
    }
}
