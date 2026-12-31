//! The reserved `__`-prefixed status channel.
//!
//! The extension host transports `ctx.ui.setWorkingMessage` and friends over
//! `setStatus` under reserved keys (`crates/pi-extensions/src/host.rs`), so
//! those writes arrive on the same channel as an ordinary
//! `ctx.ui.setStatus(key, text)` and must be split apart before they reach the
//! footer: a transport key has no business appearing in the status row.
//!
//! [`App::apply_reserved_status`] owns that split. It returns `true` for a
//! reserved key — known or not — so the caller knows the write was claimed and
//! must not fall through to the footer. An ordinary key returns `false` and is
//! painted as before.
//!
//! These tests are the boundary: they do not go through the JS host, they call
//! the split directly. The end-to-end JS path lives in
//! `crates/pi-coding-agent/tests/extension_ui.rs`.

use std::sync::Arc;

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig};

const WIDTH: u16 = 60;
const HEIGHT: u16 = 14;

fn faux_model() -> Model {
    Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: Api::Faux,
        label: Some("Faux".into()),
        context_window: 1024,
        max_output_tokens: 256,
    }
}

fn app() -> App {
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    App::new(
        &agent,
        AppConfig {
            session_id: "reserved-status".into(),
            ..AppConfig::default()
        },
    )
}

/// The bottom row of a full-height render — where an extension status lands.
///
/// The footer paints each status's *text*, never its key
/// (`extension_status_line` joins the map's values), so a leak assertion has to
/// look for the value an extension wrote, not the transport key's name.
fn footer(app: &App) -> String {
    app.render_snapshot(WIDTH, HEIGHT)
        .lines
        .last()
        .cloned()
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Claiming the channel
// ---------------------------------------------------------------------------

#[test]
fn ordinary_key_is_not_reserved() {
    let mut app = app();
    assert!(
        !app.apply_reserved_status("build", Some("ok")),
        "an ordinary key must fall through to `set_extension_status`"
    );
    // The caller's fall-through paints it, so the App is unchanged meanwhile.
    assert!(!app.status_data().extension_statuses.contains_key("build"));
}

#[test]
fn unknown_reserved_key_is_still_swallowed() {
    let mut app = app();
    assert!(
        app.apply_reserved_status("__not_a_known_key", Some("surprise")),
        "an unknown reserved key is still claimed — it must not leak to the footer"
    );
    assert!(
        !app.status_data()
            .extension_statuses
            .contains_key("__not_a_known_key"),
        "a reserved key must never enter the extension-status map"
    );
    assert!(
        !footer(&app).contains("surprise"),
        "the transport write must not be painted as a footer row: {:?}",
        footer(&app)
    );
}

#[test]
fn reserved_keys_never_reach_the_footer() {
    let mut app = app();
    app.apply_reserved_status("__working_message", Some("Cogitating"));
    app.apply_reserved_status("__hidden_thinking_label", Some("Hmm"));
    app.apply_reserved_status("__working_indicator", Some("[[\"a\",\"b\"]]"));
    let painted = footer(&app);
    for leaked in ["Cogitating", "Hmm", "[[\"a\",\"b\"]]"] {
        assert!(
            !painted.contains(leaked),
            "{leaked:?} leaked into the footer: {painted:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Driving the view
// ---------------------------------------------------------------------------

#[test]
fn working_message_write_lands_on_the_message_view() {
    let mut app = app();
    assert_eq!(app.messages().working_message(), None);

    assert!(app.apply_reserved_status("__working_message", Some("Cogitating")));
    assert_eq!(app.messages().working_message(), Some("Cogitating"));

    // `setWorkingMessage(null)` clears the override, restoring `"Working"`.
    assert!(app.apply_reserved_status("__working_message", None));
    assert_eq!(app.messages().working_message(), None);
}

#[test]
fn working_visible_write_lands_on_the_message_view() {
    let mut app = app();
    assert!(app.messages().working_visible(), "visible by default");

    assert!(app.apply_reserved_status("__working_visible", Some("false")));
    assert!(!app.messages().working_visible());

    assert!(app.apply_reserved_status("__working_visible", Some("true")));
    assert!(app.messages().working_visible());
}

#[test]
fn hidden_thinking_label_write_lands_on_the_message_view() {
    let mut app = app();
    assert_eq!(app.messages().hidden_thinking_label(), None);

    assert!(app.apply_reserved_status("__hidden_thinking_label", Some("Hmm...")));
    assert_eq!(app.messages().hidden_thinking_label(), Some("Hmm..."));

    assert!(app.apply_reserved_status("__hidden_thinking_label", None));
    assert_eq!(app.messages().hidden_thinking_label(), None);
}

#[test]
fn tools_expanded_write_lands_on_the_message_view() {
    let mut app = app();
    assert!(!app.messages().tools_expanded(), "collapsed by default");

    assert!(app.apply_reserved_status("__tools_expanded", Some("true")));
    assert!(app.messages().tools_expanded());

    assert!(app.apply_reserved_status("__tools_expanded", Some("false")));
    assert!(!app.messages().tools_expanded());
}

// ---------------------------------------------------------------------------
// The footer's own filter
// ---------------------------------------------------------------------------

#[test]
fn status_data_refuses_reserved_keys_on_its_own() {
    let mut app = app();
    // Belt and braces: even reaching `set_extension_status` directly (a caller
    // that skipped the reserved-channel split), a reserved key is refused.
    app.set_extension_status("__working_message", Some("LEAKED"));
    assert!(!app
        .status_data()
        .extension_statuses
        .contains_key("__working_message"));
    assert!(!footer(&app).contains("LEAKED"), "{:?}", footer(&app));

    // …while an ordinary key on the same call paints normally.
    app.set_extension_status("build", Some("ok"));
    assert!(footer(&app).contains("ok"), "{:?}", footer(&app));
}
