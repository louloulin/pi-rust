//! Integration tests for the extension `required_api` manifest contract.
//!
//! Mirrors the loader behaviour in
//! `packages/coding-agent/src/core/extensions/runner.ts`: an extension's
//! manifest declares the API surface it depends on, and the loader
//! fail-fasts on the first entry that the running build does not
//! implement.
//!
//! The Rust side splits the work across two modules:
//!
//! * [`pi_coding_agent::extensions::api_surface`] owns the
//!   [`STABLE_API`](pi_coding_agent::extensions::api_surface::STABLE_API)
//!   list — the source of truth for "what is implemented in this build".
//! * [`pi_coding_agent::extensions::required_api`] owns the
//!   [`validate_required_api`](pi_coding_agent::extensions::required_api::validate_required_api)
//!   entry point that the extension loader calls before instantiating
//!   the JS host.
//!
//! These tests pin both together so a downstream `ts_api_parity` CI run
//! can rely on the contract.

#![cfg(not(target_arch = "wasm32"))]

use pi_coding_agent::extensions::api_surface::{is_stable, STABLE_API};
use pi_coding_agent::extensions::required_api::{validate_required_api, RequiredApiReport};

#[test]
fn stable_api_covers_every_deliverable_event() {
    // The event half of the surface is derived from the host's own table
    // (`pi_extensions::events`), so this test pins the derivation rather
    // than a second hand-written copy that could drift from it.
    for name in pi_extensions::UPSTREAM_EVENT_NAMES
        .iter()
        .chain(pi_extensions::RUST_ONLY_EVENT_NAMES.iter())
    {
        assert!(
            is_stable(name),
            "event {name} must be accepted by the manifest validator"
        );
    }
}

#[test]
fn a_dotted_event_alias_is_not_accepted() {
    // `lifecycle.beforeProviderRequest` was once listed here. The shim
    // only ever accepted `before_provider_request`, so that entry made
    // the validator promise an event name no `pi.on` call could match.
    for name in [
        "lifecycle.beforeProviderRequest",
        "lifecycle.beforeProviderHeaders",
        "lifecycle.afterProviderResponse",
        "lifecycle.beforeAgentStart",
        "lifecycle.agentSettled",
        "lifecycle.context",
    ] {
        assert!(
            !is_stable(name),
            "{name} is a dotted alias the shim cannot match; use the snake_case event name"
        );
    }
}

#[test]
fn an_event_name_upstream_never_had_is_rejected() {
    // `provider_stream` was invented: no `ExtensionEvent` variant, no shim
    // entry, no host deliverable (upstream's name is `provider_stream_event`).
    // Accepting it told a plugin author their dependency was satisfied for an
    // event that never fires.
    assert!(
        !is_stable("provider_stream"),
        "provider_stream does not exist upstream and must stay out of the surface"
    );
}

#[test]
fn upstream_cache_warming_and_provider_stream_events_are_stable() {
    // `cache_warming_decision` was once rejected as invented; upstream now
    // declares it (`ExtensionAPI.on("cache_warming_decision")`) and the cache
    // warmer emits it, so it must be on the surface.
    for name in ["cache_warming_decision", "provider_stream_event"] {
        assert!(is_stable(name), "{name} exists upstream and must be stable");
    }
}

#[test]
fn stable_api_covers_every_published_top_level_method() {
    // The TS `ExtensionAPI` methods that live directly on `pi`, not under
    // `ctx.ui`. The shim's `ExtensionAPI` object is the reference: a
    // name is listed here only when the shim actually defines it, so the
    // validator cannot promise a method whose first call throws.
    let expected_top_level = [
        "append_entry",
        "exec",
        "get_active_tools",
        "get_all_tools",
        "get_commands",
        "get_flag",
        "get_session_name",
        "get_thinking_level",
        "on",
        "register_command",
        "register_flag",
        "register_message_renderer",
        "register_provider",
        "register_shortcut",
        "register_tool",
        "send_message",
        "send_user_message",
        "set_active_tools",
        "set_model",
        "set_session_name",
        "set_thinking_level",
        "unregister_provider",
    ];
    for name in expected_top_level {
        assert!(
            is_stable(name),
            "ExtensionAPI top-level method {name} must be present in STABLE_API"
        );
    }
}

#[test]
fn stable_api_covers_every_published_ui_method() {
    // The TS `ExtensionUIContext` surface, minus the methods the shim
    // does not implement yet. Each omission is a real upstream method
    // and a real gap, tracked in `docs/PLAN_PI_EXT_RUST_NATIVE.md`.
    let expected_ui = [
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
    for name in expected_ui {
        assert!(
            is_stable(name),
            "ExtensionUIContext method {name} must be present in STABLE_API"
        );
    }
}

#[test]
fn a_ui_method_the_shim_lacks_is_reported_as_missing() {
    // These are genuine upstream `ExtensionUIContext` methods the shim
    // does not define. A manifest that declares one must be refused at
    // load time — the alternative is a `TypeError` at first call, in
    // the middle of a user session, with nothing in the log.
    for name in ["ui.onTerminalInput", "ui.registerMarkdownTransformer"] {
        let report = validate_required_api(&[name.to_string()]);
        assert!(
            !report.is_satisfied(),
            "{name} is not implemented and must be reported as missing"
        );
        assert_eq!(report.missing, vec![name.to_string()]);
    }
}

#[test]
fn a_register_method_is_not_a_ui_method() {
    // Upstream declares `registerShortcut` / `registerFlag` /
    // `registerMessageRenderer` / `registerEntryRenderer` on
    // `ExtensionAPI`, not on `ExtensionUIContext`. Listing them as
    // `ui.*` sent a plugin author to the wrong object.
    for name in [
        "ui.registerShortcut",
        "ui.registerFlag",
        "ui.registerMessageRenderer",
        "ui.registerEntryRenderer",
    ] {
        assert!(
            !is_stable(name),
            "{name} lives on `pi`, not `ctx.ui`; the `ui.` form is wrong"
        );
    }
    for name in [
        "register_shortcut",
        "register_flag",
        "register_message_renderer",
    ] {
        assert!(is_stable(name), "{name} is the real `pi` method");
    }
}

#[test]
fn the_session_view_fields_are_on_the_surface() {
    // `ctx.model` and `ctx.sessionManager` are the two `ExtensionContext`
    // fields whose absence was a `TypeError` in the installed corpus (47
    // and 41 files respectively). A manifest naming either must validate.
    for name in ["ctx.model", "ctx.sessionManager"] {
        assert!(is_stable(name), "{name} must be in STABLE_API");
        let report = validate_required_api(&[name.to_string()]);
        assert!(report.is_satisfied(), "{report}");
    }
}

#[test]
fn empty_required_api_loads_against_the_full_surface() {
    let report = validate_required_api(&[]);
    assert!(report.is_satisfied(), "{report}");
    assert_eq!(report.declared, Vec::<String>::new());
    assert!(report.missing.is_empty());
}

#[test]
fn mixed_real_and_unknown_entries_report_only_the_unknown() {
    let declared = vec![
        "turn_start".to_string(),
        "ui.setWidget".to_string(),
        "ui.notARealMethod".to_string(),
        "totally-made-up".to_string(),
    ];
    let report = validate_required_api(&declared);
    assert!(!report.is_satisfied());
    assert_eq!(
        report.missing,
        vec![
            "totally-made-up".to_string(),
            "ui.notARealMethod".to_string()
        ],
        "missing entries are sorted and contain only the unknown names"
    );
    assert_eq!(report.declared.len(), 4, "all declared entries survive");
}

#[test]
fn unknown_entries_drive_a_clear_error() {
    let report = validate_required_api(&["ui.noSuchMethod".to_string()]);
    let display = format!("{report}");
    assert!(
        display.contains("ui.noSuchMethod"),
        "the error must surface the missing entry name; got {display}"
    );
    let report: Box<dyn std::error::Error> = Box::new(report);
    assert!(
        report.source().is_none(),
        "RequiredApiReport is its own root cause"
    );
}

#[test]
fn stable_api_is_self_consistent() {
    // Defensive: every entry in STABLE_API must round-trip through
    // `is_stable` (a misspelled name would silently drop a method from
    // the manifest validator).
    for name in STABLE_API {
        assert!(is_stable(name), "{name} must round-trip through is_stable");
    }
    // The list must be sorted and de-duplicated — enforced by the
    // unit tests inside `api_surface`, but pinned here so a future
    // `pub const` shim that drops the sort still fails the contract
    // test.
    let mut sorted = STABLE_API.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted, STABLE_API);
}

#[test]
fn required_api_report_is_cloneable_and_comparable() {
    let report: RequiredApiReport = validate_required_api(&["ui.setWidget".to_string()]);
    let cloned = report.clone();
    assert_eq!(report, cloned);
}
