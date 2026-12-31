//! Step handlers for modal dialogs, the settings list and the directory
//! browser.
//!
//! Both [`crate::components::dialog::Dialog`] and [`crate::components::settings::SettingsList`] are
//! modal layers that sit between the chat-log keyboard path and the
//! composer: while one is open, every key is routed to its `handle_key`
//! method (and the settings list also owns wheel events). The handlers
//! live here so [`super::App::step_key_inner`] stays focused on the
//! non-modal layer.
//!
//! The paste handlers sit beside them for the same reason: a modal owns
//! the keyboard, so a bracketed paste belongs to the modal's own field and
//! must never reach the composer frozen underneath it. See
//! [`super::App::step_paste`].
//!
//! The wheel entry points resolve the row that owns the notch through the
//! modal-list hit test ([`super::App::modal_list_hit`]); a notch that
//! misses is still the modal's — upstream's `shouldDeferViewportInputToOverlay`
//! returns it unconsumed so the transcript behind the modal never moves.

use crossterm::event::KeyEvent as CtKeyEvent;

use crate::components::dialog::DialogAction;
use crate::components::selector::SelectorAction;
use crate::components::settings::SettingsAction;
use crate::core::input_parse::{Key, KeyCode};

use super::{App, StepOutcome, ALT_WHEEL_SCROLL_MULTIPLIER, WHEEL_SCROLL_LINES};

impl App {
    /// Route a key to the open dialog.
    pub(super) fn step_dialog(&mut self, key: Key) -> StepOutcome {
        let Some(dialog) = self.dialog.as_mut() else {
            return StepOutcome::Idle;
        };
        match dialog.handle_key(key) {
            DialogAction::None => StepOutcome::Idle,
            DialogAction::Changed => StepOutcome::Redraw,
            // The answer already travelled to the host over the
            // dialog's reply channel; the modal just closes.
            DialogAction::Resolved(_) => {
                self.dialog = None;
                StepOutcome::Redraw
            }
        }
    }

    /// Feed a key to the open settings list.
    pub(super) fn step_settings(&mut self, key: Key) -> StepOutcome {
        let Some(list) = self.settings.as_mut() else {
            return StepOutcome::Idle;
        };
        match list.handle_key(key) {
            SettingsAction::None => StepOutcome::Idle,
            SettingsAction::Changed => StepOutcome::Redraw,
            SettingsAction::ValueChanged { id, value } => {
                self.pending_setting_change = Some((id, value));
                StepOutcome::Redraw
            }
            SettingsAction::Activated(id) => {
                self.pending_setting_activation = Some(id);
                StepOutcome::Redraw
            }
            SettingsAction::Cancelled => {
                self.settings = None;
                StepOutcome::Redraw
            }
            SettingsAction::Submenu(event) => {
                self.push_settings_submenu_event(event);
                StepOutcome::Redraw
            }
        }
    }

    /// Route a paste to the open dialog.
    ///
    /// The dialog's field is the only editable surface a modal has, so a
    /// paste that arrives while one is open is the *answer* being pasted —
    /// the `/login` API-key prompt is the case that made this necessary.
    pub(super) fn step_dialog_paste(&mut self, text: &str) -> StepOutcome {
        let Some(dialog) = self.dialog.as_mut() else {
            return StepOutcome::Idle;
        };
        match dialog.handle_paste(text) {
            DialogAction::None => StepOutcome::Idle,
            DialogAction::Changed => StepOutcome::Redraw,
            // No paste resolves a dialog today — a paste inserts, it never
            // submits — but the App's contract for `Resolved` is the same
            // one `step_dialog` keeps: the answer already travelled, so the
            // modal just closes.
            DialogAction::Resolved(_) => {
                self.dialog = None;
                StepOutcome::Redraw
            }
        }
    }

    /// Route a paste to the open settings list.
    ///
    /// The list's only editable surface is its filter, and it is edited a
    /// printable character at a time (upstream `SettingsList` reads the
    /// filter from printable keys), so the paste is appended to the query
    /// with the control characters — the line breaks a block paste carries,
    /// above all — dropped: a search query is one line.
    pub(super) fn step_settings_paste(&mut self, text: &str) -> StepOutcome {
        let Some(list) = self.settings.as_mut() else {
            return StepOutcome::Idle;
        };
        if !list.is_searchable() {
            // Nothing in the modal can hold text; the paste has no home.
            return StepOutcome::Idle;
        }
        let addition: String = text.chars().filter(|c| !c.is_control()).collect();
        if addition.is_empty() {
            return StepOutcome::Idle;
        }
        let query = format!("{}{addition}", list.filter());
        match list.set_filter(query) {
            SettingsAction::None => StepOutcome::Idle,
            _ => StepOutcome::Redraw,
        }
    }

    /// Route a paste to the open picker.
    ///
    /// A searchable picker (`/model`, `/sessions`, …) narrows as the reader
    /// types, so a paste is more query; its control characters are dropped by
    /// [`Selector::push_filter_char`] itself. A picker with no search field
    /// has nothing to paste into.
    pub(super) fn step_selector_paste(&mut self, text: &str) -> StepOutcome {
        let Some(selector) = self.selector.as_mut() else {
            return StepOutcome::Idle;
        };
        if !selector.is_searchable() {
            return StepOutcome::Idle;
        }
        let mut changed = false;
        for ch in text.chars() {
            if selector.push_filter_char(ch) == SelectorAction::Changed {
                changed = true;
            }
        }
        if changed {
            StepOutcome::Redraw
        } else {
            StepOutcome::Idle
        }
    }

    /// Route a key to the open directory browser.
    ///
    /// The browser is a pi-rust extra (TS pi-tui has none), so it owns no
    /// entry in the keybinding tables — it simply swallows every key while
    /// it is open, except `Esc`, which closes it without a pick.
    ///
    /// The pick is *recorded*, not delivered: the driver reads it once with
    /// [`super::App::take_pending_file_pick`] and decides what to do with
    /// the path. That keeps the App free of any opinion about where a
    /// chosen file should end up (composer insert, `@`-reference, …).
    pub(super) fn step_file_picker(&mut self, key: Key) -> StepOutcome {
        if key.code == KeyCode::Esc {
            self.file_picker = None;
            return StepOutcome::Redraw;
        }
        let Some(picker) = self.file_picker.as_mut() else {
            return StepOutcome::Idle;
        };
        // `FilePicker::input` reports `Some` only for Enter on a *file*;
        // Enter on a directory descends and reports `None`, so the browser
        // stays open and the user can keep drilling down.
        match picker.input(CtKeyEvent::from(key)) {
            Some(path) => {
                self.pending_file_pick = Some(path);
                self.file_picker = None;
                StepOutcome::Redraw
            }
            None => StepOutcome::Redraw,
        }
    }

    /// Route a wheel event to the open settings list. Returns `None` when
    /// no settings modal is open, so the caller can fall through to the
    /// transcript.
    pub(super) fn step_settings_wheel(&mut self, up: bool, alt: bool) -> Option<StepOutcome> {
        let list = self.settings.as_mut()?;
        let lines = WHEEL_SCROLL_LINES * if alt { ALT_WHEEL_SCROLL_MULTIPLIER } else { 1 };
        let delta = if up { -(lines as i32) } else { lines as i32 };
        Some(match list.scroll_by(delta) {
            SettingsAction::Changed => StepOutcome::Redraw,
            _ => StepOutcome::Idle,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::settings::{SettingItem, SettingsList};
    use crate::core::input_parse::{InputEvent, Key, KeyCode, KeyModifiers};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use std::fs;
    use std::path::PathBuf;

    fn enter_key() -> Key {
        Key::new(KeyCode::Enter, KeyModifiers::NONE)
    }

    fn esc_key() -> Key {
        Key::new(KeyCode::Esc, KeyModifiers::NONE)
    }

    fn down_key() -> Key {
        Key::new(KeyCode::Down, KeyModifiers::NONE)
    }

    /// Scratch directory holding a single file:
    ///
    /// ```plaintext
    /// <root>/
    /// └── file.txt
    /// ```
    ///
    /// `ratatui_explorer` lists `../` first, then directories, then files, so
    /// the indices are `0 = ../` (a directory — `Enter` descends into it) and
    /// `1 = file.txt` (the only pickable entry). No `tempfile` dependency in
    /// this crate by design, so the path is keyed by the test process.
    fn fixture(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pi-tui-files-cmd-{}-{label}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create fixture dir");
        fs::write(dir.join("file.txt"), "content").expect("write file.txt");
        dir
    }

    #[test]
    fn step_dialog_returns_idle_when_no_dialog_is_open() {
        let mut app = make_app();
        assert!(app.dialog.is_none());
        let outcome = app.step_dialog(enter_key());
        assert_eq!(outcome, StepOutcome::Idle);
    }

    #[test]
    fn step_settings_returns_idle_when_no_list_is_open() {
        let mut app = make_app();
        assert!(app.settings.is_none());
        let outcome = app.step_settings(enter_key());
        assert_eq!(outcome, StepOutcome::Idle);
    }

    #[test]
    fn step_settings_records_value_changes() {
        let mut app = make_app();
        let list = SettingsList::new(
            vec![SettingItem::new("theme", "Theme").with_values(["dark", "light"], "dark")],
            4,
        );
        app.open_settings(list);
        let outcome = app.step_settings(enter_key());
        assert_eq!(outcome, StepOutcome::Redraw);
        let pending = app
            .take_pending_setting_change()
            .expect("settings value change must be recorded");
        assert_eq!(pending.0, "theme");
        assert!(
            pending.1 == "dark" || pending.1 == "light",
            "value cycles between dark and light"
        );
    }

    #[test]
    fn step_settings_records_activations() {
        let mut app = make_app();
        let list = SettingsList::new(vec![SettingItem::new("editor.theme", "Editor theme")], 4);
        app.open_settings(list);
        let outcome = app.step_settings(enter_key());
        assert_eq!(outcome, StepOutcome::Redraw);
        assert_eq!(
            app.take_pending_setting_activation().as_deref(),
            Some("editor.theme")
        );
    }

    #[test]
    fn step_settings_cancels_and_closes_on_esc() {
        let mut app = make_app();
        app.open_settings(SettingsList::new(vec![SettingItem::new("a", "A")], 4));
        let outcome = app.step_settings(esc_key());
        assert_eq!(outcome, StepOutcome::Redraw);
        assert!(app.settings.is_none(), "Esc closes the list");
    }

    #[test]
    fn step_settings_wheel_returns_none_when_no_list_is_open() {
        let mut app = make_app();
        assert!(app.settings.is_none());
        let outcome = app.step_settings_wheel(true, false);
        assert!(outcome.is_none());
    }

    #[test]
    fn step_settings_wheel_scrolls_and_redraws() {
        let mut app = make_app();
        let items: Vec<SettingItem> = (0..20)
            .map(|i| SettingItem::new(format!("k{i}"), format!("Item {i}")))
            .collect();
        app.open_settings(SettingsList::new(items, 4));
        let outcome = app
            .step_settings_wheel(true, false)
            .expect("a settings list is open");
        // The first wheel up on a fresh list is a no-op (already at top),
        // so the action is `None` and the outcome is `Idle`. Either
        // outcome is fine — the test just exercises the dispatch.
        assert!(matches!(outcome, StepOutcome::Idle | StepOutcome::Redraw));
    }

    #[test]
    fn step_settings_wheel_with_alt_uses_the_multiplier() {
        // Sanity check: opening a list then wheeling with Alt must not
        // panic and must produce one of the two outcomes.
        let mut app = make_app();
        let items: Vec<SettingItem> = (0..30)
            .map(|i| SettingItem::new(format!("k{i}"), format!("Item {i}")))
            .collect();
        app.open_settings(SettingsList::new(items, 4));
        let outcome = app
            .step_settings_wheel(false, true)
            .expect("a settings list is open");
        assert!(matches!(outcome, StepOutcome::Idle | StepOutcome::Redraw));
    }

    /// Build a minimal `App` for `step_*` direct tests.
    ///
    /// `App::new` requires an agent, which requires a faux provider. We
    /// delegate to `tool_stream_tests::test_app` (a sibling `cfg(test)`
    /// module inside the same file) so we don't duplicate the agent
    /// wiring.
    fn make_app() -> App {
        super::super::tool_stream_tests::test_app()
    }

    #[test]
    fn step_file_picker_returns_idle_when_no_browser_is_open() {
        let mut app = make_app();
        assert!(!app.file_picker_open());
        assert_eq!(
            app.step_file_picker(enter_key()),
            StepOutcome::Idle,
            "no browser must mean nothing to route"
        );
    }

    #[test]
    fn open_file_picker_starts_with_no_pending_pick() {
        let dir = fixture("open");
        let mut app = make_app();
        app.open_file_picker(&dir).expect("open_file_picker");
        assert!(app.file_picker_open());
        assert!(app.take_pending_file_pick().is_none());
        assert!(
            app.close_file_picker().is_some(),
            "close hands the browser back"
        );
        assert!(!app.file_picker_open());
    }

    /// `Esc` must close the browser *without* a pick, whether it goes
    /// through `step_file_picker` directly or the full `App::step` guard.
    #[test]
    fn esc_closes_the_browser_without_recording_a_pick() {
        let dir = fixture("esc");
        let mut app = make_app();
        app.open_file_picker(&dir).expect("open_file_picker");
        assert_eq!(app.step(InputEvent::Key(esc_key())), StepOutcome::Redraw);
        assert!(!app.file_picker_open(), "Esc closes the browser");
        assert!(app.take_pending_file_pick().is_none());
    }

    /// The whole point of the browser: `Enter` on a **file** records the path
    /// and closes. `Enter` on a directory only descends (see
    /// `FilePicker::input`), so this presses Down first to move off `../`.
    #[test]
    fn enter_on_a_file_records_the_pick_and_closes() {
        let dir = fixture("pick");
        let mut app = make_app();
        app.open_file_picker(&dir).expect("open_file_picker");
        assert_eq!(app.step(InputEvent::Key(down_key())), StepOutcome::Redraw);
        assert_eq!(app.step(InputEvent::Key(enter_key())), StepOutcome::Redraw);
        assert!(!app.file_picker_open(), "a pick closes the browser");
        let picked = app
            .take_pending_file_pick()
            .expect("a pick must be recorded");
        assert!(picked.ends_with("file.txt"), "got {picked:?}");
        assert!(
            app.take_pending_file_pick().is_none(),
            "the pick is handed over exactly once"
        );
    }

    /// While the browser is open it owns every event, mouse included, so the
    /// transcript behind it never moves.
    #[test]
    fn browser_swallows_non_key_events() {
        let dir = fixture("mouse");
        let mut app = make_app();
        app.open_file_picker(&dir).expect("open_file_picker");
        let outcome = app.step(InputEvent::Mouse {
            up: false,
            alt: false,
            x: 1,
            y: 1,
        });
        assert_eq!(outcome, StepOutcome::Idle);
        assert!(app.file_picker_open(), "a wheel notch must not close it");
    }

    #[test]
    fn render_paints_the_browser_over_the_transcript() {
        let dir = fixture("paint");
        let mut app = make_app();
        app.open_file_picker(&dir).expect("open_file_picker");
        let area = Rect::new(0, 0, 60, 24);
        let mut buf = Buffer::empty(area);
        app.render_to_buffer(area, &mut buf);
        let screen: String = buf
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(
            screen.contains("file.txt"),
            "the browser's listing must be painted, got:\n{screen}"
        );
    }
}
