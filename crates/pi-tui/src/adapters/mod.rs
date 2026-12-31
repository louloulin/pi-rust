//! Phase 18 adapter layer — thin wrappers around the third-party widgets
//! (`ratatui-textarea`, `ratatui-explorer`) that the composer and the `/files`
//! directory browser consume in place of the 4,581-line hand-rolled
//! `components/editor.rs` / 830-line `components/prompt.rs`.
//!
//! The two consumers are deliberately different kinds of surface:
//! `TextAreaBridge` backs the composer (fuzzy text entry), while `FilePicker`
//! backs the `/files` browser (directory navigation). `@`-path completion
//! stays with pi-tui's own ranking — completion is type-to-filter text
//! insertion, and `FileExplorer` has no filtering model to drive it.
//!
//! The wrappers intentionally expose *only* what downstream pi-tui code
//! needs (per-frame `set_style` / `set_cursor_style` / `apply_chrome`,
//! a `render_widget(&*inner, area)` shortcut, text accessors). They
//! deliberately do **not** re-implement keymaps, undo, yank, or
//! autocomplete — the underlying crate already provides them, and
//! shipping a second copy would have to track both APIs forever.
//!
//! Reference points:
//! - Martty `src/input/composer.rs:208-308` (`ComposerEditor`).
//! - Martty `src/ui.rs:3178-3188` (per-frame `set_style` + render).
//! - Martty `src/file_ref.rs:540-558` (per-frame `apply_chrome`).
//! - Martty `src/ui.rs:3486-3487` (`render_widget_ref`).

pub mod explorer;
pub mod textarea;
pub mod textarea_action;

pub use explorer::FilePicker;
pub use textarea::TextAreaBridge;
pub use textarea_action::{classify as classify_textarea_action, TextAreaAction};
