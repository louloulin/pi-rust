//! Markdown rendering helpers used by the interactive mode layer.
//!
//! `pi-tui` is a leaf crate and does not depend on `pi-extensions`, so
//! any renderer that needs the JS host (e.g. Mermaid, which delegates
//! to `grok-mermaid` via `invoke_pure`) lives here in the
//! `pi-coding-agent` layer. The renderer trait is declared in `pi-tui`
//! (see `pi_tui::markdown::MermaidRenderer`); this module provides the
//! concrete adapter that bridges the trait to the JS host.

pub mod mermaid;
pub mod transformer;

pub use mermaid::{
    GrokMermaidRenderer, MermaidRendererError, GROK_MERMAID_ID, GROK_MERMAID_PATH,
    GROK_MERMAID_SOURCE,
};
pub use transformer::ExtensionMarkdownTransformer;
