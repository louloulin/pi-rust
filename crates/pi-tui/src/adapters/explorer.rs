//! Phase 18 / P18.3 — `FilePicker` adapter over `ratatui_explorer::FileExplorer`.
//!
//! A browse-then-pick overlay: the explorer owns directory navigation
//! (arrow keys, `Enter` to descend) and we hand the confirmed path back
//! to the caller. This is deliberately *not* wired into `@`-completion —
//! completion is fuzzy-ranked text insertion, whereas `FileExplorer` is
//! directory navigation, so routing completion through it would regress
//! type-to-filter into click-through-every-level.
//!
//! Exposes:
//!
//! - `apply_chrome(theme)` rebuilds the explorer's `Theme` from pi-tui's
//!   `Theme`. Note: ratatui-explorer 0.3 has no public `set_theme` setter
//!   (the field is private); we rebuild via `FileExplorerBuilder`
//!   the way Martty does in `src/file_ref.rs:540-558`. We do this
//!   *once* per picker (e.g. when the overlay opens), not every
//!   frame, because rebuilding re-scans the directory and resets
//!   the selection.
//! - `render_ref(frame, area)` → `frame.render_widget_ref(...)`
//!   using the `unstable-widget-ref` feature
//!   (Martty `src/ui.rs:3486-3487`).
//! - `render_to_buffer(buf, area)` for the paint sites that only hold
//!   a `ratatui::buffer::Buffer` (pi-tui's overlay compositor does).
//! - `input(key)` that delegates to `FileExplorer::handle` and
//!   returns the selected path on `Enter` **only when the highlighted
//!   entry is a file**.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyEvent, KeyEventKind};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{FrameExt, WidgetRef};
use ratatui_explorer::{File as ExplFile, FileExplorer, FileExplorerBuilder, Theme as ExplTheme};

use crate::theme::{Theme, ThemeBg, ThemeColor};

/// Resolve a pi-tui `Theme` foreground slot to a `ratatui::style::Color`.
fn fg_to_ratatui(theme: &Theme, slot: ThemeColor) -> Color {
    match theme.fg_value(slot) {
        Some(v) => color_value_to_ratatui(v),
        None => Color::Reset,
    }
}

/// Resolve a pi-tui `Theme` background slot to a `ratatui::style::Color`.
fn bg_to_ratatui(theme: &Theme, slot: ThemeBg) -> Color {
    match theme.bg_value(slot) {
        Some(v) => color_value_to_ratatui(v),
        None => Color::Reset,
    }
}

fn color_value_to_ratatui(v: &crate::theme::ColorValue) -> Color {
    use crate::theme::ColorValue;
    match v {
        ColorValue::Reset => Color::Reset,
        ColorValue::Index(n) => Color::Indexed(*n),
        ColorValue::Hex(hex) => match crate::theme::hex_to_rgb(hex) {
            Ok((r, g, b)) => Color::Rgb(r, g, b),
            Err(_) => Color::Reset,
        },
        // `Theme::from_json` resolves `vars` references before this code
        // runs. If a value somehow escapes resolution, fall back to
        // `Color::Reset` rather than risk a runtime panic.
        ColorValue::Var(_) => Color::Reset,
    }
}

/// Per-frame theme rebuild (Martty `src/file_ref.rs:540-558`).
///
/// In ratatui-explorer 0.3 the explorer's theme is set at construction
/// time via the builder; there is no in-place setter. We rebuild the
/// theme every call and store the resulting `ExplTheme` for the next
/// `apply_chrome`, where it gets folded into a fresh explorer.
#[derive(Debug, Clone)]
pub struct FilePickerTheme {
    inner: ExplTheme,
}

impl FilePickerTheme {
    /// Build an `ExplTheme` from a pi-tui `Theme`.
    pub fn from_theme(theme: &Theme) -> Self {
        let fg_item = fg_to_ratatui(theme, ThemeColor::Text);
        let fg_dir = fg_to_ratatui(theme, ThemeColor::Accent);
        let bg_selected = bg_to_ratatui(theme, ThemeBg::SelectedBg);
        let fg_highlight = fg_to_ratatui(theme, ThemeColor::Accent);
        let fg_highlight_dir = fg_to_ratatui(theme, ThemeColor::Accent);
        let inner = ExplTheme::default()
            .with_item_style(Style::default().fg(fg_item))
            .with_dir_style(Style::default().fg(fg_dir).add_modifier(Modifier::BOLD))
            .with_highlight_item_style(
                Style::default()
                    .fg(fg_highlight)
                    .bg(bg_selected)
                    .add_modifier(Modifier::BOLD),
            )
            .with_highlight_dir_style(
                Style::default()
                    .fg(fg_highlight_dir)
                    .bg(bg_selected)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            );
        Self { inner }
    }

    /// Borrow the wrapped explorer theme.
    pub fn inner(&self) -> &ExplTheme {
        &self.inner
    }
}

/// Adapter over `ratatui_explorer::FileExplorer`.
///
/// Constructed via [`FilePicker::new`]. The explorer widget itself
/// owns the file system handle; we just rebuild its theme on
/// [`Self::apply_chrome`] (which is intentionally NOT every-frame in
/// 0.3 — see the type docs) and expose the small surface pi-tui needs.
pub struct FilePicker {
    inner: FileExplorer,
    /// The last theme we built. Held so a subsequent
    /// [`Self::rebuild_with_theme`] can re-construct the explorer
    /// without re-deriving the styles.
    cached_theme: Option<FilePickerTheme>,
    /// Most recently set cwd. Survives theme rebuilds so we can
    /// reconstruct the explorer with the same directory.
    cwd: PathBuf,
}

impl FilePicker {
    /// Build a picker rooted at `cwd`.
    pub fn new(cwd: &Path) -> Result<Self, String> {
        let built = FileExplorerBuilder::build_with_working_dir(cwd.to_path_buf())
            .map_err(|e| format!("FileExplorer::build_with_working_dir: {e}"))?;
        Ok(Self {
            inner: built,
            cached_theme: None,
            cwd: cwd.to_path_buf(),
        })
    }

    /// Build a picker from the given `FileExplorerBuilder` — for
    /// advanced callers (tests, custom `show_hidden` filters).
    ///
    /// The caller is expected to remember the `working_dir` they
    /// passed to the builder, because `FileExplorerBuilder::cwd`
    /// is a private field we cannot read back out. Use [`Self::new`]
    /// unless you genuinely need builder-level knobs (the builder's
    /// `files` / `show_hidden` / `constraints` settings only affect
    /// construction-time behaviour).
    pub fn from_builder(builder: FileExplorerBuilder) -> Result<Self, String> {
        let inner = builder
            .build()
            .map_err(|e| format!("FileExplorer::build: {e}"))?;
        // Conservative default: probe `pwd` only as a last resort.
        // Callers needing a specific cwd should chain
        // `picker.set_cwd(cwd)` after construction.
        Ok(Self {
            inner,
            cached_theme: None,
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        })
    }

    /// Borrow the underlying explorer (read-only).
    pub fn inner(&self) -> &FileExplorer {
        &self.inner
    }

    /// Borrow the underlying explorer (mutable). Most callers should
    /// prefer [`Self::input`] / [`Self::apply_chrome`].
    pub fn inner_mut(&mut self) -> &mut FileExplorer {
        &mut self.inner
    }

    /// Rebuild the explorer's theme from a pi-tui `Theme`.
    ///
    /// Mirrors Martty `src/file_ref.rs:540-558`. Because
    /// ratatui-explorer 0.3 has no public `set_theme`, we have to
    /// construct a fresh explorer; the cost is a directory re-scan
    /// and a reset of the selection. Call this once when the
    /// popover opens, not every frame.
    pub fn apply_chrome(&mut self, theme: &Theme) {
        let rebuilt = FilePickerTheme::from_theme(theme);
        // Rebuild the explorer with the new theme, preserving cwd.
        let cwd = self.cwd.clone();
        let new_explorer = FileExplorerBuilder::default()
            .working_dir(cwd.clone())
            .theme(rebuilt.inner.clone())
            .build()
            .unwrap_or_else(|_| {
                // Fall back to a fresh explorer if the rebuild fails
                // (the directory may have been removed mid-flight).
                FileExplorerBuilder::build_with_working_dir(cwd.clone())
                    .unwrap_or_else(|_| FileExplorer::new().expect("FileExplorer::new"))
            });
        self.inner = new_explorer;
        self.cached_theme = Some(rebuilt);
    }

    /// `render_widget_ref` entry point — uses the `unstable-widget-ref`
    /// feature added in `pi-rust/Cargo.toml`. Martty
    /// `src/ui.rs:3486-3487`.
    ///
    /// `Frame::render_widget_ref` returns `()` (the inner area
    /// handle is held internally by the frame's widget tree);
    /// ratatui 0.30's signature mutates the frame in-place and
    /// returns unit rather than a `Result`. The caller has already
    /// sized the layout rect, so there is nothing to recover.
    pub fn render_ref(&self, frame: &mut ratatui::Frame, area: ratatui::layout::Rect) {
        let widget = self.inner.widget();
        frame.render_widget_ref(widget, area);
    }

    /// Convenience: render to a `Buffer` directly (used by tests).
    pub fn render_to_buffer(&self, buf: &mut ratatui::buffer::Buffer, area: ratatui::layout::Rect) {
        self.inner.widget().render_ref(area, buf);
    }

    /// Feed a key event. Returns `Some(path)` when the user confirms a
    /// **file** (`Enter` on a file entry); otherwise returns `None`
    /// after consuming the event internally (scroll, navigate, etc.).
    ///
    /// `ratatui_explorer::Input` has no Enter variant — its crossterm
    /// mapping sends `KeyCode::Enter` to `Input::Right` ("descend into
    /// the highlighted directory"). So `Enter` on a directory must fall
    /// through to the library as a descent and report *no* pick;
    /// otherwise a caller that closes on `Some` could never drill into
    /// a directory.
    pub fn input(&mut self, key: KeyEvent) -> Option<PathBuf> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        // `FileExplorer::handle` expects `Into<Input>`, and
        // `Input: From<&Event>` — borrow the event so it goes through
        // the `&Event` arm rather than the bare `Event` arm (which
        // is not implemented in 0.3).
        let picked = if matches!(key.code, crossterm::event::KeyCode::Enter)
            && !self.current().path.is_dir()
        {
            Some(self.current().path.clone())
        } else {
            None
        };
        let _ = self.inner.handle(&Event::Key(key));
        picked
    }

    /// Currently highlighted file. `ratatui_explorer::FileExplorer`
    /// guarantees `current()` is always populated (`selected: usize`
    /// is bounded against `files.len()`), so we hand back a
    /// `&File` directly.
    pub fn current(&self) -> &ExplFile {
        self.inner.current()
    }

    /// Set the working directory (re-scans).
    pub fn set_cwd(&mut self, cwd: &Path) -> Result<(), String> {
        let cwd = cwd.to_path_buf();
        self.inner
            .set_cwd(cwd.clone())
            .map_err(|e| format!("FileExplorer::set_cwd: {e}"))?;
        self.cwd = cwd;
        Ok(())
    }

    /// Cached `Theme` (the last one fed to [`Self::apply_chrome`]).
    /// Useful for re-applying on rebuilds.
    pub fn cached_theme(&self) -> Option<&FilePickerTheme> {
        self.cached_theme.as_ref()
    }
}
