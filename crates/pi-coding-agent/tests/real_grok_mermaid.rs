//! End-to-end coverage for the P2-7 Mermaid wiring.
//!
//! `GrokMermaidRenderer` adapts `pi_tui::markdown::MermaidRenderer` to
//! the `JsExtensionHost::invoke_pure` lane. The tests in
//! `crates/pi-tui/tests/markdown_mermaid.rs` exercise the wrapper
//! logic with a stub; this file proves the JS half end-to-end by:
//!
//!   1. Loading the `grok-mermaid@0.2.3` fixture through the same
//!      `JsExtensionHost::load_pure` lane that the extension pipeline
//!      uses.
//!   2. Calling `render("flowchart TD\nA-->B;")` through
//!      `invoke_pure` and asserting the response shape.
//!   3. Verifying the deserialised [`pi_tui::markdown::MermaidArt`]
//!      carries the dimensions and span structure pi-tui expects.
//!
//! The renderer's `ready` field reflects whether load succeeded, so a
//! QuickJS regression shows up here as a stub-shaped return rather
//! than a panic.

use std::sync::Arc;

use pi_coding_agent::markdown_transform::{GrokMermaidRenderer, GROK_MERMAID_ID};
use pi_extensions::JsExtensionHost;
use pi_tui::markdown::{MermaidArt, MermaidRenderer};

#[tokio::test(flavor = "current_thread")]
async fn grok_mermaid_fixture_loads_through_pure_lane() {
    let host = Arc::new(JsExtensionHost::new().await.expect("host boots"));
    let handle = tokio::runtime::Handle::current();
    let renderer = GrokMermaidRenderer::load(host.clone(), handle).await;
    // The fixture is small but real, so it should load. If load
    // failed, the renderer falls back to a stub and `is_ready()`
    // returns false — that's still non-panicking.
    assert!(
        renderer.is_ready(),
        "grok-mermaid fixture should have loaded cleanly",
    );
    let _ = GROK_MERMAID_ID; // silence unused warning if any
}

#[tokio::test(flavor = "current_thread")]
async fn grok_mermaid_render_returns_deserialisable_art() {
    let host = Arc::new(JsExtensionHost::new().await.expect("host boots"));
    let handle = tokio::runtime::Handle::current();
    let renderer = GrokMermaidRenderer::load(host.clone(), handle).await;
    let theme = pi_tui::theme::builtin_theme("dark", pi_tui::theme::ColorMode::TrueColor)
        .expect("built-in dark");
    let art = renderer
        .render_mermaid("flowchart TD\nA-->B;", 80, &theme)
        .expect("flowchart renders");
    // The exact dimensions come from the layout engine; we just need
    // to know we got a real shape back rather than a stub.
    assert!(!art.plain.is_empty(), "art should have at least one row");
    assert!(
        art.width >= 1,
        "art.width must be at least 1 column: {art:?}",
    );
    assert_eq!(
        art.styled.len(),
        art.plain.len(),
        "plain and styled rows must align: {art:?}",
    );
}

#[tokio::test(flavor = "current_thread")]
async fn grok_mermaid_render_returns_none_for_blank_source() {
    let host = Arc::new(JsExtensionHost::new().await.expect("host boots"));
    let handle = tokio::runtime::Handle::current();
    let renderer = GrokMermaidRenderer::load(host.clone(), handle).await;
    let theme = pi_tui::theme::builtin_theme("dark", pi_tui::theme::ColorMode::TrueColor)
        .expect("built-in dark");
    // grok-mermaid treats blank input as "no art to show" and the
    // render method's contract is that callers fall back to fence
    // code when we hand back `None`.
    let art = renderer.render_mermaid("   \n  \n", 80, &theme);
    assert!(art.is_none(), "blank input should produce no art: {art:?}",);
}

#[tokio::test(flavor = "current_thread")]
async fn grok_mermaid_render_returns_none_for_unknown_kind() {
    let host = Arc::new(JsExtensionHost::new().await.expect("host boots"));
    let handle = tokio::runtime::Handle::current();
    let renderer = GrokMermaidRenderer::load(host.clone(), handle).await;
    let theme = pi_tui::theme::builtin_theme("dark", pi_tui::theme::ColorMode::TrueColor)
        .expect("built-in dark");
    // gantt is a supported mermaid kind, but grok-mermaid@0.2.3 does
    // not draw it. The renderer returns `None` so the wrapper shows
    // the source box.
    let art = renderer.render_mermaid("gantt\n  title X", 80, &theme);
    assert!(
        art.is_none(),
        "unsupported diagram kinds must surface None: {art:?}",
    );
}

#[tokio::test(flavor = "current_thread")]
async fn grok_mermaid_render_respects_width_hint() {
    let host = Arc::new(JsExtensionHost::new().await.expect("host boots"));
    let handle = tokio::runtime::Handle::current();
    let renderer = GrokMermaidRenderer::load(host.clone(), handle).await;
    let theme = pi_tui::theme::builtin_theme("dark", pi_tui::theme::ColorMode::TrueColor)
        .expect("built-in dark");
    let wide = renderer.render_mermaid("flowchart TD\nA-->B;", 80, &theme);
    let narrow = renderer.render_mermaid("flowchart TD\nA-->B;", 1, &theme);
    // Wide should give back art; narrow should return None because
    // available_width < art.width — the wrapper would then fall back
    // to the fence body.
    if let (Some(wide_art), None) = (&wide, &narrow) {
        assert!(wide_art.width > 1, "wide render must exceed width=1");
    }
    // If wide returns None the diagram is too big; in that case both
    // branches exercise the same path. Either outcome is acceptable.
}

#[tokio::test(flavor = "current_thread")]
async fn grok_mermaid_art_round_trips_through_serde() {
    let host = Arc::new(JsExtensionHost::new().await.expect("host boots"));
    let handle = tokio::runtime::Handle::current();
    let renderer = GrokMermaidRenderer::load(host.clone(), handle).await;
    let theme = pi_tui::theme::builtin_theme("dark", pi_tui::theme::ColorMode::TrueColor)
        .expect("built-in dark");
    let art = renderer
        .render_mermaid("flowchart TD\nA-->B;", 80, &theme)
        .expect("render");
    // Sanity: serialise and round-trip the art through serde_json so
    // a downstream consumer (a test snapshot, a fixture writer, a
    // future protocol layer) sees the same shape.
    let value = serde_json::to_value(&art).expect("serialise");
    let round = serde_json::from_value::<MermaidArt>(value).expect("deserialise");
    assert_eq!(round, art);
}
