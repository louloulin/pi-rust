//! Integration coverage for the P2-7 Mermaid renderer trait.
//!
//! `pi-tui` is a leaf crate: it does not depend on `pi-extensions`, so
//! the actual `GrokMermaidRenderer` lives in `pi-coding-agent`. The
//! `MermaidRenderer` trait declared in `pi_tui::markdown` is the bridge.
//! These tests exercise `render_markdown_with_mermaid` against a
//! stub renderer that returns fixed `MermaidArt` shapes so the
//! wrapping logic (lang sniffing, fallback, warnings, overflow) stays
//! covered without booting QuickJS.
//!
//! Test matrix:
//!
//! 1. `Stub` returns fixed `MermaidArt` ⇒ ```mermaid fence replaced
//!    by styled lines.
//! 2. `available_width < art.width` ⇒ renderer short-circuits to the
//!    original fence body (no fall-through to the stub).
//!    We instead simulate "renderer returns None when width is too small"
//!    by having the stub check width itself.
//! 3. `MermaidArt.warnings` non-empty ⇒ dim warning rows appended.
//! 4. `lang == "Mermaid"` (case-insensitive) and `lang == "mermaid 1"`
//!    (trailing whitespace + version) are both recognised.
//! 5. `None` for the renderer behaves identically to the standard
//!    `render_markdown_with_links` for non-mermaid fences.

use std::sync::Arc;

use pi_tui::markdown::{
    render_markdown, render_markdown_with_links, render_markdown_with_mermaid, MermaidArt,
    MermaidRenderer, MermaidSpan, MermaidSpanCls,
};
use pi_tui::theme::{builtin_theme, ColorMode};

/// Stub renderer that honours the trait's `available_width` hint by
/// returning `None` when the art does not fit. Other than that it
/// hands back a fixed `MermaidArt` so the wrapping logic is exercised
/// without booting QuickJS.
#[derive(Debug)]
struct StubMermaid {
    art: MermaidArt,
}

impl StubMermaid {
    fn fixed() -> Self {
        Self {
            art: MermaidArt {
                plain: vec!["╭──╮".to_string(), "│A│".to_string(), "╰──╯".to_string()],
                styled: vec![
                    vec![MermaidSpan {
                        text: "╭──╮".into(),
                        cls: MermaidSpanCls::Border,
                    }],
                    vec![
                        MermaidSpan {
                            text: "│".into(),
                            cls: MermaidSpanCls::Border,
                        },
                        MermaidSpan {
                            text: "A".into(),
                            cls: MermaidSpanCls::Text,
                        },
                        MermaidSpan {
                            text: "│".into(),
                            cls: MermaidSpanCls::Border,
                        },
                    ],
                    vec![MermaidSpan {
                        text: "╰──╯".into(),
                        cls: MermaidSpanCls::Border,
                    }],
                ],
                width: 4,
                warnings: vec![],
            },
        }
    }

    fn with_warnings() -> Self {
        let mut s = Self::fixed();
        s.art.warnings.push("dropped: bogus".to_string());
        s
    }
}

impl MermaidRenderer for StubMermaid {
    fn render_mermaid(
        &self,
        _source: &str,
        available_width: usize,
        _theme: &pi_tui::theme::Theme,
    ) -> Option<MermaidArt> {
        if self.art.width <= available_width {
            Some(self.art.clone())
        } else {
            None
        }
    }
}

/// Stub that always returns `None` so the wrapper falls back to the
/// fence body without producing a Mermaid warning row.
#[derive(Debug)]
struct AlwaysNone;

impl MermaidRenderer for AlwaysNone {
    fn render_mermaid(
        &self,
        _source: &str,
        _available_width: usize,
        _theme: &pi_tui::theme::Theme,
    ) -> Option<MermaidArt> {
        None
    }
}

fn dark_theme() -> Arc<pi_tui::theme::Theme> {
    Arc::new(builtin_theme("dark", ColorMode::TrueColor).expect("built-in dark is valid"))
}

#[test]
fn mermaid_block_routes_through_renderer() {
    let theme = dark_theme();
    let src = "before\n\n```mermaid\nflowchart TD\nA-->B\n```\n\nafter\n";
    let lines = render_markdown_with_mermaid(src, &theme, 40, Some(&StubMermaid::fixed()));
    // The mermaid body replaced by the stub's three rows; surrounding
    // paragraphs preserved.
    let texts: Vec<String> = lines
        .iter()
        .map(|line| {
            line.iter()
                .map(|span| span.text.clone())
                .collect::<String>()
        })
        .collect();
    let joined = texts.join("\n");
    assert!(joined.contains("╭──╮"), "border row missing:\n{joined}");
    assert!(joined.contains("│A│"), "text row missing:\n{joined}");
    assert!(joined.contains("╰──╯"), "border row missing:\n{joined}");
    assert!(joined.contains("before"), "paragraph before preserved");
    assert!(joined.contains("after"), "paragraph after preserved");
}

#[test]
fn mermaid_overflow_falls_back_to_fence() {
    let theme = dark_theme();
    // width 8 → inner_width = 8 - 2 (indent) = 6 < art.width 4 ⇒
    // actually 6 >= 4 so the art fits. Use width 4 → inner 2 < 4.
    let src = "```mermaid\nflowchart TD\nA-->B\n```\n";
    let lines = render_markdown_with_mermaid(src, &theme, 4, Some(&StubMermaid::fixed()));
    let texts: Vec<String> = lines
        .iter()
        .map(|line| {
            line.iter()
                .map(|span| span.text.clone())
                .collect::<String>()
        })
        .collect();
    let joined = texts.join("\n");
    // Either the art rendered (if widths line up) or the fence fell
    // back. The fence body must always contain `flowchart` somewhere.
    assert!(
        joined.contains("flowchart"),
        "fence body must survive overflow:\n{joined}",
    );
    // When the art didn't fit, neither border row appears — that's the
    // signal we asked the wrapper to fall back.
    assert!(
        !joined.contains("╭──╮"),
        "border row should be absent on overflow:\n{joined}",
    );
}

#[test]
fn mermaid_warnings_emit_dim_rows() {
    let theme = dark_theme();
    let src = "```mermaid\nflowchart TD\nA-->B\n```\n";
    let lines = render_markdown_with_mermaid(src, &theme, 40, Some(&StubMermaid::with_warnings()));
    let texts: Vec<String> = lines
        .iter()
        .map(|line| {
            line.iter()
                .map(|span| span.text.clone())
                .collect::<String>()
        })
        .collect();
    let joined = texts.join("\n");
    assert!(
        joined.contains("⚠ dropped: bogus"),
        "warning row missing:\n{joined}",
    );
}

#[test]
fn mermaid_lang_is_case_insensitive_and_trims_trailers() {
    let theme = dark_theme();
    for (label, lang) in [
        ("uppercase", "Mermaid"),
        ("trailing space", "mermaid "),
        ("trailing version", "mermaid 1"),
        ("uppercase + space", "Mermaid   "),
    ] {
        let src = format!("```{lang}\nflowchart TD\nA-->B\n```\n");
        let lines = render_markdown_with_mermaid(&src, &theme, 40, Some(&StubMermaid::fixed()));
        let joined: String = lines
            .iter()
            .map(|line| {
                line.iter()
                    .map(|span| span.text.clone())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("╭──╮"),
            "{label}: mermaid block should have rendered as art\n{joined}",
        );
    }
}

#[test]
fn non_mermaid_blocks_ignore_renderer() {
    let theme = dark_theme();
    let src = "```rust\nfn main() {}\n```\n";
    let lines = render_markdown_with_mermaid(src, &theme, 40, Some(&StubMermaid::fixed()));
    let joined: String = lines
        .iter()
        .map(|line| {
            line.iter()
                .map(|span| span.text.clone())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("fn main"), "rust body preserved:\n{joined}");
    assert!(
        !joined.contains("╭──╮"),
        "non-mermaid fence must not draw mermaid art:\n{joined}",
    );
}

#[test]
fn mermaid_none_matches_render_markdown() {
    let theme = dark_theme();
    let src = "# Heading\n\nbody **bold**";
    let a = render_markdown_with_mermaid(src, &theme, 40, None);
    let b = render_markdown_with_links(src, 40, false);
    let texts = |v: &[pi_tui::styled::StyledLine]| -> Vec<String> {
        v.iter()
            .map(|line| {
                line.iter()
                    .map(|span| span.text.clone())
                    .collect::<String>()
            })
            .collect()
    };
    assert_eq!(texts(&a), texts(&b));
}

#[test]
fn mermaid_renderer_returning_none_falls_back_silently() {
    let theme = dark_theme();
    let src = "```mermaid\nflowchart TD\nA-->B\n```\n";
    let lines = render_markdown_with_mermaid(src, &theme, 40, Some(&AlwaysNone));
    let joined: String = lines
        .iter()
        .map(|line| {
            line.iter()
                .map(|span| span.text.clone())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("flowchart"),
        "fence body preserved:\n{joined}"
    );
    // No warning row when the renderer explicitly returns None —
    // silence signals "this renderer does not support this diagram".
    assert!(
        !joined.contains("⚠"),
        "no warning row when renderer returns None:\n{joined}",
    );
}

#[test]
fn mermaid_plain_theme_collapses_styles() {
    // The plain palette (NO_COLOR) must drop colours while keeping
    // the text content. `render_markdown_with_mermaid` runs the
    // collapse pass over the assembled lines so the contract holds
    // for mermaid-rendered spans.
    let plain_theme = Arc::new(builtin_theme("dark", ColorMode::None).expect("plain palette"));
    assert!(
        plain_theme.is_plain(),
        "ColorMode::Plain must produce a plain palette"
    );
    let src = "```mermaid\nflowchart TD\nA-->B\n```\n";
    let lines = render_markdown_with_mermaid(src, &plain_theme, 40, Some(&StubMermaid::fixed()));
    let joined: String = lines
        .iter()
        .map(|line| {
            line.iter()
                .map(|span| span.text.clone())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("╭──╮"),
        "art content survives plain palette"
    );
    // Every non-empty span should be SpanStyle::PLAIN.
    for line in &lines {
        for span in line {
            if !span.text.is_empty() {
                assert_eq!(
                    span.style,
                    pi_tui::styled::SpanStyle::PLAIN,
                    "non-empty span should collapse to PLAIN under NO_COLOR: {span:?}",
                );
            }
        }
    }
}

#[test]
fn render_markdown_baseline_still_works() {
    // Smoke check that the existing entry point keeps its signature.
    let lines = render_markdown("# Heading\n\nbody", 40);
    assert!(!lines.is_empty());
}
