//! State for the extension UI host surface — the regions an extension can
//! take over: header, footer, widgets around the editor, a custom editor
//! component, and the `custom` overlay.
//!
//! [`App`](crate::App) owns one [`ExtensionUi`] and exposes it through
//! `set_header` / `set_footer` / `prepend_header` / `append_footer` /
//! `set_widget` / `set_editor_component` / `open_custom`. The module also
//! owns the host-side layout: it renders the attached [`Component`]s to
//! [`StyledLine`]s and plans how many rows each region may occupy
//! (`plan_chrome`).
//!
//! # Layout contract
//!
//! Regions are laid out top to bottom in this order:
//!
//! ```text
//! prepended headers (insertion order)
//! header (single replacement slot)
//! message view
//! Above widgets (in insertion order)
//! editor region (custom non-overlay component → editor component → prompt)
//! Below widgets (in insertion order)
//! status bar
//! footer (single replacement slot)
//! appended footers (insertion order)
//! ```
//!
//! and the `custom` overlay (`CustomOptions::overlay`) is painted on top of
//! all of it. The same order is restated in `app.rs`, which owns the paint
//! calls.
//!
//! ## Extension hooks
//!
//! Extensions have four distinct footer / header surfaces:
//!
//! | Hook                  | Behaviour |
//! |-----------------------|-----------|
//! | `set_header`          | Replaces the built-in header entirely (extension is the only thing the user sees). |
//! | `prepend_header`      | Adds a row *above* the built-in header, leaving the built-in intact. |
//! | `set_footer`          | Replaces the built-in footer entirely. |
//! | `append_footer`       | Adds a row *below* the built-in footer (or the extension footer), in insertion order. |
//!
//! The `prepend_header` / `append_footer` pair mirrors upstream's
//! `ctx.ui.prependHeader` / `ctx.ui.appendFooter` (`packages/coding-agent/src/modes/interactive/extensions/ui.ts:30-94`),
//! which extensions use to surface a status indicator, a counter, or a
//! key reminder **without** losing the built-in UI. Each append/prepend
//! is keyed so re-registering under the same key replaces the previous
//! component and disposes it.
//!
//! # Layout contract
//!
//! Regions are laid out top to bottom in this order:
//!
//! ```text
//! header
//! message view
//! Above widgets (in insertion order)
//! editor region (custom non-overlay component → editor component → prompt)
//! Below widgets (in insertion order)
//! status bar
//! footer
//! ```
//!
//! and the `custom` overlay (`CustomOptions::overlay`) is painted on top of
//! all of it. The same order is restated in `app.rs`, which owns the paint
//! calls.
//!
//! Height budgeting (`plan_chrome`):
//!
//! * The status region (1 row, or 2 when the host supplied a working
//!   directory — LUM-1466) and at least one message row are reserved first;
//!   the message view therefore never disappears, however tall the extension
//!   regions are.
//! * The editor region is reserved **next**, before the header. The prompt is
//!   the one region the user cannot do anything without, and the header is the
//!   region that can be folded away (`Ctrl+O`, upstream's
//!   `app.tools.expand`) — with the hint list open the built-in header is 21
//!   rows, so letting it take the budget first left the
//!   editor with zero rows and the user typed blind on a 22/23-row terminal
//!   (`docs/PARITY_AND_TUI_AUDIT_LUM1260.md` §3.1, re-measured in
//!   `docs/TUI_INPUT_AND_LAYOUT_VERIFICATION.md` §3). Upstream's flex layout
//!   shrinks the flexible message area, never the fixed editor region.
//! * The remaining rows are handed to the rest of the chrome in render order —
//!   header, Above widgets, Below widgets, footer — each taking at most what
//!   its component asked for.
//! * Truncation is not the only answer for the *built-in* startup header:
//!   [`App`](crate::App) folds its hint list on a terminal that cannot hold the
//!   list, the composer and three transcript rows, and says so on one dim row
//!   (LUM-1266). The tail-dropping rule below still governs an extension header
//!   installed with `ctx.ui.setHeader`.
//! * The status region (1 row, or 2 when the host supplied a working
//!   directory — LUM-1466) and at least one message row are reserved first;
//!   the message view therefore never disappears, however tall the extension
//!   regions are.
//! * The editor region is reserved **next**, before the header. The prompt is
//!   the one region the user cannot do anything without, and the header is the
//!   region that can be folded away (`Ctrl+O`, upstream's
//!   `app.tools.expand`) — with the hint list open the built-in header is 21
//!   rows, so letting it take the budget first left the
//!   editor with zero rows and the user typed blind on a 22/23-row terminal
//!   (`docs/PARITY_AND_TUI_AUDIT_LUM1260.md` §3.1, re-measured in
//!   `docs/TUI_INPUT_AND_LAYOUT_VERIFICATION.md` §3). Upstream's flex layout
//!   shrinks the flexible message area, never the fixed editor region.
//! * The remaining rows are handed to the rest of the chrome in render order —
//!   header, Above widgets, Below widgets, footer — each taking at most what
//!   its component asked for.
//! * Truncation is not the only answer for the *built-in* startup header:
//!   [`App`](crate::App) folds its hint list on a terminal that cannot hold the
//!   list, the composer and three transcript rows, and says so on one dim row
//!   (LUM-1266, `docs/TUI_SHORT_VIEWPORT_AND_SCROLLBAR_LUM1266.md`). The
//!   tail-dropping rule below still governs an extension header installed with
//!   `ctx.ui.setHeader`.
//! * A region that does not fit in what is left is **truncated to the
//!   remaining rows (its tail is dropped)** and every later region renders
//!   nothing. This is the "truncate the tail" policy: upstream's `Container`
//!   renders every child and lets the terminal clip, which is the same
//!   observable result as long as the message view keeps its reserved row.
//!   The header keeps its first rows, so a squeezed header loses its
//!   onboarding line and then its last hints — not its title and first hints.
//!
//! # Widget ordering
//!
//! Widgets render in insertion order within their placement, and re-setting a
//! key moves it to the end of the sequence — upstream keeps an ordered `Map`
//! per placement and re-inserts on every `setWidget`
//! (`packages/coding-agent/src/modes/interactive/interactive-mode.ts:2188-2226`).
//! Setting a key again — under either placement — replaces the old component
//! after calling its `dispose`, and passing `None` clears it.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::Arc;

use crate::component::{
    Component, CustomBounds, CustomHandle, CustomOptions, OverlayShared, WidgetPlacement,
};
use crate::core::input_parse::Key;
use crate::utils::styled::StyledLine;

/// One widget slot, kept in insertion order.
struct WidgetEntry {
    key: String,
    placement: WidgetPlacement,
    component: Box<dyn Component>,
}

/// A keyed extension region (prepended header / appended footer), kept in
/// insertion order so multiple extensions can stack without colliding.
struct KeyedRegion {
    key: String,
    component: Box<dyn Component>,
}

/// One open `custom` session: an overlay on the stack, or the single
/// editor-region session (`options.overlay == false`).
struct CustomOverlay {
    id: u64,
    component: Option<Box<dyn Component>>,
    options: CustomOptions,
    /// `false` while temporarily hidden (`setHidden`).
    visible: Arc<AtomicBool>,
    result_tx: Option<mpsc::Sender<Option<String>>>,
    /// Visual stacking order, higher paints on top; bumped by `focus()`
    /// (upstream `focusOrder`).
    focus_order: u64,
    shared: Arc<OverlayShared>,
}

impl CustomOverlay {
    /// Not hidden and the component's own `visible(w, h)` agrees.
    fn is_visible(&self, size: (u16, u16)) -> bool {
        self.visible.load(Ordering::Relaxed)
            && self
                .component
                .as_ref()
                .is_none_or(|component| component.overlay_visible(size.0, size.1))
    }

    fn captures(&self) -> bool {
        self.options.overlay && !self.options.non_capturing
    }
}

/// Which overlay holds keyboard focus (upstream `focusedComponent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum FocusState {
    /// No explicit choice: the topmost visible capturing overlay, else the
    /// editor.
    #[default]
    Auto,
    /// The editor / prompt, after the focused overlay called `unfocus()`
    /// with nothing else to hand focus to.
    Editor,
    /// An explicit overlay (opened capturing, or `focus()`).
    Overlay(u64),
}

/// The extension UI regions attached to an [`App`](crate::App).
#[derive(Default)]
pub struct ExtensionUi {
    header: Option<Box<dyn Component>>,
    footer: Option<Box<dyn Component>>,
    editor_component: Option<Box<dyn Component>>,
    widgets: Vec<WidgetEntry>,
    /// Keyed regions rendered *above* the built-in header, in insertion
    /// order. Mirrors upstream's `ctx.ui.prependHeader`.
    prepended_headers: Vec<KeyedRegion>,
    /// Keyed regions rendered *below* the built-in footer, in insertion
    /// order. Mirrors upstream's `ctx.ui.appendFooter`.
    appended_footers: Vec<KeyedRegion>,
    /// Open `custom` sessions in open order (the stack).
    customs: Vec<CustomOverlay>,
    next_custom_id: u64,
    focus_counter: u64,
    focus: FocusState,
    /// Last terminal size the App painted, packed `width << 16 | height`,
    /// for `visible(termW, termH)` evaluation.
    terminal_size: AtomicU32,
}

impl ExtensionUi {
    /// An empty host surface: every region unset, no custom session.
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach or replace the header component, disposing the previous one.
    pub(crate) fn set_header(&mut self, component: Option<Box<dyn Component>>) {
        dispose_option(&mut self.header);
        self.header = component;
    }

    /// Drop the header component, disposing it.
    pub(crate) fn clear_header(&mut self) {
        dispose_option(&mut self.header);
    }

    /// Whether a header component is attached.
    pub fn has_header(&self) -> bool {
        self.header.is_some()
    }

    /// Attach or replace the footer component, disposing the previous one.
    pub(crate) fn set_footer(&mut self, component: Option<Box<dyn Component>>) {
        dispose_option(&mut self.footer);
        self.footer = component;
    }

    /// Drop the footer component, disposing it.
    pub(crate) fn clear_footer(&mut self) {
        dispose_option(&mut self.footer);
    }

    /// Whether a footer component is attached.
    pub fn has_footer(&self) -> bool {
        self.footer.is_some()
    }

    /// Attach or replace the custom editor component, disposing the previous
    /// one.
    pub(crate) fn set_editor_component(&mut self, component: Option<Box<dyn Component>>) {
        dispose_option(&mut self.editor_component);
        self.editor_component = component;
    }

    /// Drop the custom editor component, disposing it.
    pub(crate) fn clear_editor_component(&mut self) {
        dispose_option(&mut self.editor_component);
    }

    /// Whether a custom editor component is attached.
    pub fn has_editor_component(&self) -> bool {
        self.editor_component.is_some()
    }

    /// Set (or clear, with `None`) the widget registered under `key`.
    ///
    /// The key is looked up across both placements, so re-setting an existing
    /// key replaces its component — disposing the old one — and appends the
    /// new entry to the end of the insertion order.
    pub(crate) fn set_widget(
        &mut self,
        key: String,
        component: Option<Box<dyn Component>>,
        placement: WidgetPlacement,
    ) {
        self.remove_widget(&key);
        if let Some(component) = component {
            self.widgets.push(WidgetEntry {
                key,
                placement,
                component,
            });
        }
    }

    /// Remove the widget under `key` from either placement, disposing it.
    /// Returns whether a widget was removed.
    pub(crate) fn remove_widget(&mut self, key: &str) -> bool {
        let Some(index) = self.widgets.iter().position(|widget| widget.key == key) else {
            return false;
        };
        let mut entry = self.widgets.remove(index);
        entry.component.dispose();
        true
    }

    /// Remove every widget, disposing each.
    pub(crate) fn clear_widgets(&mut self) {
        for mut widget in self.widgets.drain(..) {
            widget.component.dispose();
        }
    }

    /// The registered widget keys, in insertion order, with their placements.
    pub fn widget_keys(&self) -> Vec<(String, WidgetPlacement)> {
        self.widgets
            .iter()
            .map(|widget| (widget.key.clone(), widget.placement))
            .collect()
    }

    /// Record the terminal size the App is painting, which
    /// [`Component::overlay_visible`] is evaluated against.
    pub(crate) fn note_terminal_size(&self, width: u16, height: u16) {
        self.terminal_size.store(
            u32::from(width) << 16 | u32::from(height),
            Ordering::Relaxed,
        );
    }

    fn size(&self) -> (u16, u16) {
        let packed = self.terminal_size.load(Ordering::Relaxed);
        ((packed >> 16) as u16, (packed & 0xffff) as u16)
    }

    /// Open a `custom` session, returning its handle.
    ///
    /// Overlays stack: opening one never closes another, and a capturing
    /// overlay takes focus (upstream `showOverlay`). The editor-region session
    /// (`overlay: false`) is unique: opening a second one closes the first as
    /// cancelled (`None` result) and disposes its component first.
    pub(crate) fn open_custom(
        &mut self,
        component: Box<dyn Component>,
        options: CustomOptions,
    ) -> CustomHandle {
        if !options.overlay {
            let existing: Vec<u64> = self
                .customs
                .iter()
                .filter(|c| !c.options.overlay)
                .map(|c| c.id)
                .collect();
            for id in existing {
                self.close_custom_by_id(id, None);
            }
        }
        let id = self.next_custom_id;
        self.next_custom_id += 1;
        self.focus_counter += 1;
        let visible = Arc::new(AtomicBool::new(true));
        let shared = Arc::new(OverlayShared::default());
        let (result_tx, result_rx) = mpsc::channel();
        self.customs.push(CustomOverlay {
            id,
            component: Some(component),
            options,
            visible: visible.clone(),
            result_tx: Some(result_tx),
            focus_order: self.focus_counter,
            shared: shared.clone(),
        });
        if options.overlay && !options.non_capturing {
            self.focus = FocusState::Overlay(id);
        }
        self.sync_focus_flags();
        CustomHandle::new(id, visible, shared, result_rx)
    }

    /// Close the most recently opened `custom` session, delivering `result`
    /// to its handle and disposing its component (exactly once). Returns
    /// whether a session was open.
    pub(crate) fn close_custom(&mut self, result: Option<String>) -> bool {
        match self.customs.last().map(|c| c.id) {
            Some(id) => self.close_custom_by_id(id, result),
            None => false,
        }
    }

    /// Close session `id` (upstream `OverlayHandle.hide`). Focus moves to the
    /// topmost visible capturing overlay, else the editor.
    pub(crate) fn close_custom_by_id(&mut self, id: u64, result: Option<String>) -> bool {
        let Some(index) = self.customs.iter().position(|c| c.id == id) else {
            return false;
        };
        let mut custom = self.customs.remove(index);
        if self.focus == FocusState::Overlay(id) {
            self.focus = FocusState::Auto;
        }
        custom.shared.focused.store(false, Ordering::Relaxed);
        if let Some(tx) = custom.result_tx.take() {
            // A closed receiver is not an error: the caller may have dropped
            // the handle without waiting for the result.
            let _ = tx.send(result);
        }
        if let Some(mut component) = custom.component.take() {
            component.dispose();
        }
        self.sync_focus_flags();
        true
    }

    /// Whether any `custom` session is open.
    pub fn custom_open(&self) -> bool {
        !self.customs.is_empty()
    }

    /// Whether a visible `custom` session owns input: the editor-region
    /// session, or a capturing overlay (a non-capturing overlay does not).
    pub fn custom_visible(&self) -> bool {
        let size = self.size();
        self.customs
            .iter()
            .any(|c| (!c.options.overlay || !c.options.non_capturing) && c.is_visible(size))
    }

    /// Ids of the open sessions in open order.
    pub fn custom_ids(&self) -> Vec<u64> {
        self.customs.iter().map(|c| c.id).collect()
    }

    /// The overlay that currently holds keyboard focus, if any (upstream
    /// `focusedComponent` restricted to overlays).
    pub fn focused_custom(&self) -> Option<u64> {
        let size = self.size();
        let capturing_visible = |c: &&CustomOverlay| c.captures() && c.is_visible(size);
        match self.focus {
            FocusState::Overlay(id) => {
                if let Some(custom) = self.customs.iter().find(|c| c.id == id) {
                    if custom.is_visible(size) {
                        return Some(id);
                    }
                }
            }
            FocusState::Editor => return None,
            FocusState::Auto => {}
        }
        self.customs
            .iter()
            .filter(capturing_visible)
            .max_by_key(|c| c.focus_order)
            .map(|c| c.id)
    }

    fn sync_focus_flags(&self) {
        let focused = self.focused_custom();
        for custom in &self.customs {
            custom
                .shared
                .focused
                .store(Some(custom.id) == focused, Ordering::Relaxed);
        }
    }

    /// Focus overlay `id` and bring it to the front (upstream
    /// `OverlayHandle.focus`). No-op for an unknown or hidden overlay.
    pub(crate) fn focus_custom(&mut self, id: u64) -> bool {
        let size = self.size();
        self.focus_counter += 1;
        let order = self.focus_counter;
        let Some(custom) = self
            .customs
            .iter_mut()
            .find(|c| c.id == id && c.options.overlay)
        else {
            return false;
        };
        if !custom.is_visible(size) {
            return false;
        }
        custom.focus_order = order;
        self.focus = FocusState::Overlay(id);
        self.sync_focus_flags();
        true
    }

    /// Release focus from overlay `id` (upstream `OverlayHandle.unfocus`):
    /// the next visible capturing overlay takes it, else the editor. No-op
    /// when `id` does not hold focus.
    pub(crate) fn unfocus_custom(&mut self, id: u64) -> bool {
        if self.focused_custom() != Some(id) {
            return false;
        }
        let size = self.size();
        let next = self
            .customs
            .iter()
            .filter(|c| c.id != id && c.captures() && c.is_visible(size))
            .max_by_key(|c| c.focus_order)
            .map(|c| c.id);
        self.focus = match next {
            Some(next) => FocusState::Overlay(next),
            None => FocusState::Editor,
        };
        self.sync_focus_flags();
        true
    }

    /// Hide or show overlay `id` (upstream `OverlayHandle.setHidden`):
    /// hiding the focused overlay hands focus on; showing a capturing overlay
    /// brings it to the front and focuses it.
    pub(crate) fn set_custom_hidden(&mut self, id: u64, hidden: bool) -> bool {
        let Some(custom) = self.customs.iter().find(|c| c.id == id) else {
            return false;
        };
        let was_hidden = !custom.visible.load(Ordering::Relaxed);
        custom.visible.store(!hidden, Ordering::Relaxed);
        let captures = custom.captures();
        if hidden {
            if self.focus == FocusState::Overlay(id) {
                self.focus = FocusState::Auto;
            }
        } else if was_hidden && captures {
            self.focus_custom(id);
        }
        self.sync_focus_flags();
        true
    }

    /// Whether session `id` is visible (not hidden, `visible()` true).
    pub fn custom_is_visible(&self, id: u64) -> bool {
        let size = self.size();
        self.customs
            .iter()
            .find(|c| c.id == id)
            .is_some_and(|c| c.is_visible(size))
    }

    /// Whether the focused overlay or editor-region component opted into key
    /// releases.
    pub fn wants_key_release(&self) -> bool {
        if let Some(id) = self.focused_custom() {
            return self
                .customs
                .iter()
                .find(|c| c.id == id)
                .and_then(|c| c.component.as_ref())
                .is_some_and(|component| component.wants_key_release());
        }
        let size = self.size();
        self.customs
            .iter()
            .filter(|c| !c.options.overlay && c.is_visible(size))
            .filter_map(|c| c.component.as_ref())
            .chain(self.editor_component.as_ref())
            .any(|component| component.wants_key_release())
    }

    /// Deliver a key *release* to whichever input owner opted into releases
    /// (the focused overlay, else the editor-region component). Returns
    /// whether a component received it.
    pub(crate) fn handle_key_release(&mut self, key: Key, raw: Option<&str>) -> bool {
        if let Some(id) = self.focused_custom() {
            if let Some(component) = self
                .customs
                .iter_mut()
                .find(|c| c.id == id)
                .and_then(|c| c.component.as_mut())
            {
                if component.wants_key_release() {
                    component.handle_input_with_raw(key, raw);
                    return true;
                }
            }
            return false;
        }
        let size = self.size();
        for custom in self
            .customs
            .iter_mut()
            .filter(|c| !c.options.overlay && c.is_visible(size))
        {
            if let Some(component) = custom.component.as_mut() {
                if component.wants_key_release() {
                    component.handle_input_with_raw(key, raw);
                    return true;
                }
            }
        }
        match self.editor_component.as_mut() {
            Some(component) if component.wants_key_release() => {
                component.handle_input_with_raw(key, raw);
                true
            }
            _ => false,
        }
    }

    /// Append a keyed component *below* the built-in footer, in insertion
    /// order. Passing `None` clears the component registered under `key`,
    /// disposing it. Re-registering an existing `key` replaces the previous
    /// component (disposing it) and moves it to the end of the sequence —
    /// the same rule upstream applies to widget keys.
    pub(crate) fn append_footer(&mut self, key: String, component: Option<Box<dyn Component>>) {
        let mut regions = std::mem::take(&mut self.appended_footers);
        regions = take_keyed(regions, &key);
        if let Some(component) = component {
            regions.push(KeyedRegion { key, component });
        }
        self.appended_footers = regions;
    }

    /// Drop the appended footer under `key`, disposing it. Returns whether
    /// a region was removed.
    pub(crate) fn remove_appended_footer(&mut self, key: &str) -> bool {
        let mut regions = std::mem::take(&mut self.appended_footers);
        let removed;
        (regions, removed) = take_keyed_returning(regions, key);
        self.appended_footers = regions;
        removed
    }

    /// Drop every appended footer, disposing each.
    pub(crate) fn clear_appended_footers(&mut self) {
        for mut region in self.appended_footers.drain(..) {
            region.component.dispose();
        }
    }

    /// The registered appended-footer keys, in insertion order.
    pub fn appended_footer_keys(&self) -> Vec<String> {
        self.appended_footers
            .iter()
            .map(|r| r.key.clone())
            .collect()
    }

    /// Prepend a keyed component *above* the built-in header, in insertion
    /// order. Same semantics as [`append_footer`] for the top of the frame.
    pub(crate) fn prepend_header(&mut self, key: String, component: Option<Box<dyn Component>>) {
        let mut regions = std::mem::take(&mut self.prepended_headers);
        regions = take_keyed(regions, &key);
        if let Some(component) = component {
            regions.push(KeyedRegion { key, component });
        }
        self.prepended_headers = regions;
    }

    /// Drop the prepended header under `key`, disposing it. Returns whether
    /// a region was removed.
    pub(crate) fn remove_prepended_header(&mut self, key: &str) -> bool {
        let mut regions = std::mem::take(&mut self.prepended_headers);
        let removed;
        (regions, removed) = take_keyed_returning(regions, key);
        self.prepended_headers = regions;
        removed
    }

    /// Drop every prepended header, disposing each.
    pub(crate) fn clear_prepended_headers(&mut self) {
        for mut region in self.prepended_headers.drain(..) {
            region.component.dispose();
        }
    }

    /// The registered prepended-header keys, in insertion order.
    pub fn prepended_header_keys(&self) -> Vec<String> {
        self.prepended_headers
            .iter()
            .map(|r| r.key.clone())
            .collect()
    }

    /// Route a key to the focused `custom` overlay, if any. Returns whether
    /// it consumed the key.
    ///
    /// `raw` is the sequence the terminal sent, forwarded to
    /// [`Component::handle_input_with_raw`](crate::Component::handle_input_with_raw)
    /// so a component that speaks upstream's `handleInput(data)` contract
    /// sees the bytes rather than a decoded chord.
    pub(crate) fn handle_overlay_input(&mut self, key: Key, raw: Option<&str>) -> bool {
        let Some(id) = self.focused_custom() else {
            return false;
        };
        match self
            .customs
            .iter_mut()
            .find(|c| c.id == id)
            .and_then(|c| c.component.as_mut())
        {
            Some(component) => component.handle_input_with_raw(key, raw),
            None => false,
        }
    }

    fn editor_session_mut(&mut self) -> Option<&mut Box<dyn Component>> {
        let size = self.size();
        self.customs
            .iter_mut()
            .find(|c| !c.options.overlay && c.is_visible(size))
            .and_then(|c| c.component.as_mut())
    }

    /// Route a key to the editor-region component: a non-overlay `custom`
    /// session if one is open and visible, otherwise the custom editor
    /// component. Returns whether it consumed the key.
    ///
    /// `raw` carries the same meaning as in
    /// [`ExtensionUi::handle_overlay_input`].
    pub(crate) fn handle_editor_input(&mut self, key: Key, raw: Option<&str>) -> bool {
        if let Some(component) = self.editor_session_mut() {
            if component.handle_input_with_raw(key, raw) {
                return true;
            }
        }
        match self.editor_component.as_mut() {
            Some(component) => component.handle_input_with_raw(key, raw),
            None => false,
        }
    }

    /// Route a paste to the focused `custom` overlay, if any. Returns whether
    /// it consumed the paste.
    ///
    /// The mirror of [`ExtensionUi::handle_overlay_input`] for the paste the
    /// driver decoded instead of the bytes upstream would have delivered: the
    /// component is handed the `ESC[200~` … `ESC[201~` frame, which is the
    /// `data` its `handleInput(data)` expects.
    pub(crate) fn handle_overlay_paste(&mut self, text: &str) -> bool {
        let Some(id) = self.focused_custom() else {
            return false;
        };
        match self
            .customs
            .iter_mut()
            .find(|c| c.id == id)
            .and_then(|c| c.component.as_mut())
        {
            Some(component) => component.handle_paste(text),
            None => false,
        }
    }

    /// Route a paste to the editor-region component: a non-overlay `custom`
    /// session if one is open and visible, otherwise the custom editor
    /// component. Returns whether it consumed the paste.
    ///
    /// The mirror of [`ExtensionUi::handle_editor_input`]; a component that
    /// declines lets the paste fall through to the caller's next layer,
    /// exactly as a declined key does.
    pub(crate) fn handle_editor_paste(&mut self, text: &str) -> bool {
        if let Some(component) = self.editor_session_mut() {
            if component.handle_paste(text) {
                return true;
            }
        }
        match self.editor_component.as_mut() {
            Some(component) => component.handle_paste(text),
            None => false,
        }
    }

    /// Render every attached component into its region's lines.
    pub(crate) fn frame(&self, width: u16) -> ExtensionFrame {
        ExtensionFrame {
            prepended_headers: self.keyed_lines(&self.prepended_headers, width),
            header: render_optional(self.header.as_deref(), width),
            above: self.placement_lines(WidgetPlacement::Above, width),
            below: self.placement_lines(WidgetPlacement::Below, width),
            footer: render_optional(self.footer.as_deref(), width),
            appended_footers: self.keyed_lines(&self.appended_footers, width),
            editor: self.editor_lines(width),
            overlays: self.overlay_layers(width),
            status: 1,
            tool_strip: 0,
            pending: 0,
        }
    }

    fn placement_lines(&self, placement: WidgetPlacement, width: u16) -> Vec<StyledLine> {
        let mut lines = Vec::new();
        for widget in self
            .widgets
            .iter()
            .filter(|widget| widget.placement == placement)
        {
            lines.extend(widget.component.render(width));
        }
        // Upstream `renderWidgetContainer` puts one `Spacer(1)` before the
        // widgets above the editor (`interactive-mode.ts:2511`); the container
        // below the editor has no spacer. The empty-above spacer
        // (`spacerWhenEmpty`) is not reproduced: the Rust composer draws its
        // own separation, and adding a row would shift every baseline frame.
        if placement == WidgetPlacement::Above && !lines.is_empty() {
            lines.insert(0, StyledLine::default());
        }
        lines
    }

    fn keyed_lines(&self, regions: &[KeyedRegion], width: u16) -> Vec<StyledLine> {
        let mut lines = Vec::new();
        for region in regions {
            lines.extend(region.component.render(width));
        }
        lines
    }

    /// Lines for the editor region, or `None` when the built-in prompt
    /// renders there.
    fn editor_lines(&self, width: u16) -> Option<Vec<StyledLine>> {
        let size = self.size();
        if let Some(component) = self
            .customs
            .iter()
            .find(|c| !c.options.overlay && c.is_visible(size))
            .and_then(|c| c.component.as_ref())
        {
            return Some(component.render(width));
        }
        self.editor_component
            .as_ref()
            .map(|component| component.render(width))
    }

    /// Visible overlays, back to front (ascending `focus_order`).
    fn overlay_layers(&self, width: u16) -> Vec<OverlayLayer> {
        let size = self.size();
        let focused = self.focused_custom();
        let mut layers: Vec<(u64, OverlayLayer)> = self
            .customs
            .iter()
            .filter(|c| c.options.overlay && c.is_visible(size))
            .filter_map(|c| {
                let component = c.component.as_ref()?;
                Some((
                    c.focus_order,
                    OverlayLayer {
                        lines: component.render(width),
                        options: c.options,
                        focused: Some(c.id) == focused,
                        shared: c.shared.clone(),
                    },
                ))
            })
            .collect();
        layers.sort_by_key(|(order, _)| *order);
        layers.into_iter().map(|(_, layer)| layer).collect()
    }
}

impl Drop for ExtensionUi {
    fn drop(&mut self) {
        dispose_option(&mut self.header);
        dispose_option(&mut self.footer);
        dispose_option(&mut self.editor_component);
        self.clear_widgets();
        self.clear_prepended_headers();
        self.clear_appended_footers();
        for mut custom in self.customs.drain(..) {
            if let Some(mut component) = custom.component.take() {
                component.dispose();
            }
        }
    }
}

/// Dispose a stored component and clear the slot.
fn dispose_option(slot: &mut Option<Box<dyn Component>>) {
    if let Some(mut component) = slot.take() {
        component.dispose();
    }
}

fn render_optional(component: Option<&dyn Component>, width: u16) -> Vec<StyledLine> {
    component
        .map(|component| component.render(width))
        .unwrap_or_default()
}

/// Remove the region under `key` from `regions`, disposing its component,
/// and return the remaining regions. The free-function form avoids the
/// `&mut self` + `&mut self.field` borrow-conflict that the equivalent
/// method runs into.
fn take_keyed(mut regions: Vec<KeyedRegion>, key: &str) -> Vec<KeyedRegion> {
    let Some(index) = regions.iter().position(|r| r.key == key) else {
        return regions;
    };
    let mut removed = regions.remove(index);
    removed.component.dispose();
    regions
}

/// Same as [`take_keyed`] but also reports whether a region was removed —
/// used by the `remove_*` accessors that return `bool`.
fn take_keyed_returning(regions: Vec<KeyedRegion>, key: &str) -> (Vec<KeyedRegion>, bool) {
    let Some(index) = regions.iter().position(|r| r.key == key) else {
        return (regions, false);
    };
    let mut regions = regions;
    let mut removed = regions.remove(index);
    removed.component.dispose();
    (regions, true)
}

/// The rendered lines of every extension region for one frame.
pub(crate) struct ExtensionFrame {
    /// Prepended-header lines, above the built-in header (insertion order).
    pub(crate) prepended_headers: Vec<StyledLine>,
    /// Header lines, above the message view.
    pub(crate) header: Vec<StyledLine>,
    /// `Above` widget lines, below the message view.
    pub(crate) above: Vec<StyledLine>,
    /// `Below` widget lines, below the editor region.
    pub(crate) below: Vec<StyledLine>,
    /// Footer lines, below the status bar.
    pub(crate) footer: Vec<StyledLine>,
    /// Appended-footer lines, below the built-in footer (insertion order).
    pub(crate) appended_footers: Vec<StyledLine>,
    /// Editor-region lines that replace the prompt, if any.
    pub(crate) editor: Option<Vec<StyledLine>>,
    /// Visible `custom` overlays, back to front.
    pub(crate) overlays: Vec<OverlayLayer>,
    /// Rows the built-in status bar asked for (1, or 2 when it has a
    /// location row to draw). The App sets this from
    /// [`crate::components::status::StatusBar::line_count`]; [`plan_chrome`] reserves
    /// exactly this many rows so a host that never supplies a working
    /// directory keeps the single-row geometry.
    pub(crate) status: u16,
    /// Rows the docked tool strip asked for (`0` while idle, `1` while a
    /// tool is running or the model is thinking). The App sets this from
    /// [`crate::App::tool_strip_state`] (`N2` in
    /// `docs/NANOPI_VS_PI_RUST_GAP_ANALYSIS.md`).
    pub(crate) tool_strip: u16,
    /// Rows the queued-messages block asked for (`0` when no prompt is
    /// queued). The App sets this from
    /// [`crate::components::message::MessageView::pending_block_rows`]; it is data driven
    /// for the same reason `status` is — an empty queue must keep the frame
    /// geometry it had before LUM-1469.
    pub(crate) pending: u16,
}

/// A visible `custom` overlay and the options that place it.
pub(crate) struct OverlayLayer {
    /// The component's rendered lines.
    pub(crate) lines: Vec<StyledLine>,
    /// Positioning options.
    pub(crate) options: CustomOptions,
    /// Whether this overlay holds keyboard focus.
    pub(crate) focused: bool,
    /// Where the painter reports bounds / focus back to the handle.
    pub(crate) shared: Arc<OverlayShared>,
}

impl OverlayLayer {
    /// Record the painted rectangle for `OverlayHandle.getBounds`.
    pub(crate) fn record_paint(&self, rect: Option<CustomBounds>) {
        self.shared.focused.store(self.focused, Ordering::Relaxed);
        *self.shared.bounds.lock().expect("overlay bounds lock") = rect;
    }
}

/// Rows each region of the frame may occupy.
pub(crate) struct ChromeLayout {
    /// Prepended-header rows (above the built-in header).
    pub(crate) prepended_headers: u16,
    /// Header rows.
    pub(crate) header: u16,
    /// `Above` widget rows.
    pub(crate) above: u16,
    /// Editor-region rows (at least one).
    pub(crate) editor: u16,
    /// `Below` widget rows.
    pub(crate) below: u16,
    /// Message-view rows (at least one whenever the terminal has two rows).
    pub(crate) message: u16,
    /// Rows reserved for the docked tool strip — `1` while a tool is
    /// running or the model is thinking, `0` otherwise (nanopi's
    /// `tui.rs:5305-5322` row that lights up the whole bottom bar;
    /// `N2` in `docs/NANOPI_VS_PI_RUST_GAP_ANALYSIS.md`).
    pub(crate) tool_strip: u16,
    /// Status-bar rows.
    pub(crate) status: u16,
    /// Footer rows.
    pub(crate) footer: u16,
    /// Appended-footer rows (below the built-in footer).
    pub(crate) appended_footers: u16,
    /// Queued-messages rows, directly above the editor region (upstream keeps
    /// its `pendingMessagesContainer` in the prompt area,
    /// `interactive-mode.ts:878-892`).
    pub(crate) pending: u16,
}

/// Split `total` rows between the message view, the status bar and the
/// extension regions.
///
/// See the module docs for the policy; the short version is "reserve the
/// status region ([`ExtensionFrame::status`] rows), the prompt and one
/// message row, then hand out the rest in render order, truncating the
/// tail".
///
/// `editor_min_rows` is the smallest number of rows the built-in prompt
/// needs to render its current buffer at the App's current width. Pass
/// `1` for the legacy single-row composer; pass
/// [`crate::Prompt::line_count`] when the prompt is wrapped so the
/// composer is allowed to grow before the header steals the rows. The
/// editor always gets at least `1` row — the prompt is never invisible.
pub(crate) fn plan_chrome(
    total: u16,
    frame: &ExtensionFrame,
    editor_min_rows: u16,
) -> ChromeLayout {
    // `frame.status` is the built-in status bar's own row count: 1, or 2 when
    // it draws upstream's `pwd` row above the stats row (LUM-1466).
    //
    // It yields the last row on a 1-row terminal, and one row stays with the
    // message view so it never vanishes — but only once the composer is
    // accounted for. Below three rows there is no room for both, and the two
    // things that give way are, in order, the transcript and then the status
    // bar: the composer is the only way to talk to the agent, so it is the
    // one region that may never be budgeted to zero (LUM-1260 fixed the same
    // starvation against the *header*; this is its terminal-size counterpart).
    let status = if total <= 1 {
        0
    } else {
        frame.status.max(1).min(total - 1)
    };
    let message_reserve = u16::from(total > status + 1);
    let mut budget = total.saturating_sub(status).saturating_sub(message_reserve);
    let mut take = |want: u16| {
        let got = want.min(budget);
        budget -= got;
        got
    };

    // The prompt is reserved before the header, not after it (LUM-1261).
    // Handing the budget to the header first let the 21-row startup legend
    // consume every row on a 22/23-row terminal, leaving `editor == 0`: the
    // composer was painted into a zero-height region and the user typed into
    // an invisible input (`docs/PARITY_AND_TUI_AUDIT_LUM1260.md` §3.1). The
    // header is foldable and the prompt is not, so the header is what gives
    // way — it is truncated (its tail dropped) instead of starving the
    // editor. The prompt always needs a row, and a component that renders
    // nothing would otherwise make the editor region disappear entirely.
    let editor = take(
        frame
            .editor
            .as_ref()
            .map_or(editor_min_rows.max(1), |lines| {
                lines_height(lines).max(editor_min_rows.max(1))
            }),
    );
    // The queued-messages block (LUM-1469) is budgeted immediately after the
    // composer: it is the second thing the reader cannot work without while a
    // turn is running (it is where their typed-ahead prompt shows up), and the
    // foldable header is what gives way when both cannot fit.
    let pending = take(frame.pending);
    // The docked tool strip (N2) sits between the editor block and the
    // status bar — it is `0` while idle so an idle session keeps the
    // pre-N2 geometry, and `1` while a turn is in flight so the busy
    // indicator gets a dedicated row.
    let tool_strip = take(frame.tool_strip);
    // Prepended headers sit above the built-in header. They are the most
    // expendable region (extension-decorated chrome the user can hide by
    // uninstalling the extension), so they truncate first when the frame
    // is squeezed.
    let prepended_headers = take(lines_height(&frame.prepended_headers));
    let header = take(lines_height(&frame.header));
    let above = take(lines_height(&frame.above));
    let below = take(lines_height(&frame.below));
    let footer = take(lines_height(&frame.footer));
    let appended_footers = take(lines_height(&frame.appended_footers));
    let used = prepended_headers
        + header
        + above
        + editor
        + below
        + tool_strip
        + footer
        + appended_footers
        + pending;
    ChromeLayout {
        prepended_headers,
        header,
        above,
        editor,
        below,
        message: total.saturating_sub(status + used),
        status,
        tool_strip,
        footer,
        appended_footers,
        pending,
    }
}

fn lines_height(lines: &[StyledLine]) -> u16 {
    u16::try_from(lines.len()).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::{Component, TextComponent};
    use crate::core::input_parse::{Key, KeyCode, KeyModifiers};
    use crate::utils::styled::plain_text;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A component that counts `dispose` calls and records keys it saw.
    struct Probe {
        lines: Vec<StyledLine>,
        consumes: bool,
        disposed: Arc<AtomicUsize>,
        seen: Arc<std::sync::Mutex<Vec<SeenKey>>>,
    }

    /// What a component was handed: the decoded chord, and the bytes it came
    /// from when the host still had them.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct SeenKey {
        key: Key,
        raw: Option<String>,
    }

    impl Probe {
        fn new(
            label: &str,
            consumes: bool,
        ) -> (Self, Arc<AtomicUsize>, Arc<std::sync::Mutex<Vec<SeenKey>>>) {
            let disposed = Arc::new(AtomicUsize::new(0));
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            (
                Self {
                    lines: TextComponent::new([label.to_string()]).render(10),
                    consumes,
                    disposed: disposed.clone(),
                    seen: seen.clone(),
                },
                disposed,
                seen,
            )
        }
    }

    impl Component for Probe {
        fn render(&self, _width: u16) -> Vec<StyledLine> {
            self.lines.clone()
        }

        fn handle_input_with_raw(&mut self, key: Key, raw: Option<&str>) -> bool {
            self.seen.lock().expect("lock").push(SeenKey {
                key,
                raw: raw.map(str::to_string),
            });
            self.consumes
        }

        fn dispose(&mut self) {
            self.disposed.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A component that only counts `dispose` calls.
    struct Counter {
        lines: Vec<StyledLine>,
        disposed: Arc<AtomicUsize>,
    }

    fn counter(label: &str) -> (Counter, Arc<AtomicUsize>) {
        let disposed = Arc::new(AtomicUsize::new(0));
        (
            Counter {
                lines: TextComponent::new([label.to_string()]).render(10),
                disposed: disposed.clone(),
            },
            disposed,
        )
    }

    impl Component for Counter {
        fn render(&self, _width: u16) -> Vec<StyledLine> {
            self.lines.clone()
        }

        fn dispose(&mut self) {
            self.disposed.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn key(c: char) -> Key {
        Key::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn line_texts(lines: &[StyledLine]) -> Vec<String> {
        lines.iter().map(|line| plain_text(line)).collect()
    }

    #[test]
    fn widgets_render_in_insertion_order_per_placement() {
        let mut ui = ExtensionUi::new();
        ui.set_widget(
            "a".into(),
            Some(Box::new(TextComponent::new(["A"]))),
            WidgetPlacement::Above,
        );
        ui.set_widget(
            "b".into(),
            Some(Box::new(TextComponent::new(["B"]))),
            WidgetPlacement::Below,
        );
        ui.set_widget(
            "c".into(),
            Some(Box::new(TextComponent::new(["C"]))),
            WidgetPlacement::Above,
        );

        let frame = ui.frame(20);
        // One leading spacer row, like upstream `renderWidgetContainer`.
        assert_eq!(line_texts(&frame.above), vec!["", "A", "C"]);
        assert_eq!(line_texts(&frame.below), vec!["B"]);
    }

    #[test]
    fn resetting_a_key_replaces_and_disposes_it() {
        let mut ui = ExtensionUi::new();
        let (first, disposed, _) = Probe::new("first", false);
        ui.set_widget("k".into(), Some(Box::new(first)), WidgetPlacement::Above);
        assert_eq!(disposed.load(Ordering::Relaxed), 0);

        // Re-setting under the *other* placement still replaces the key
        // (upstream removes it from both maps).
        ui.set_widget(
            "k".into(),
            Some(Box::new(TextComponent::new(["second"]))),
            WidgetPlacement::Below,
        );
        assert_eq!(disposed.load(Ordering::Relaxed), 1);
        let frame = ui.frame(20);
        assert!(frame.above.is_empty());
        assert_eq!(line_texts(&frame.below), vec!["second"]);

        assert!(ui.remove_widget("k"));
        assert!(!ui.remove_widget("k"));
        assert!(ui.frame(20).below.is_empty());
    }

    #[test]
    fn header_and_footer_replace_disposes_the_old_component() {
        let mut ui = ExtensionUi::new();
        let (first, disposed, _) = Probe::new("first", false);
        ui.set_header(Some(Box::new(first)));
        assert!(ui.has_header());
        ui.set_header(Some(Box::new(TextComponent::new(["second"]))));
        assert_eq!(disposed.load(Ordering::Relaxed), 1);
        ui.clear_header();
        assert!(!ui.has_header());
        assert!(ui.frame(20).header.is_empty());

        assert!(!ui.has_footer());
        ui.set_footer(Some(Box::new(TextComponent::new(["f"]))));
        assert!(ui.has_footer());
        ui.clear_footer();
        assert!(!ui.has_footer());
    }

    #[test]
    fn custom_close_disposes_once_and_delivers_the_result() {
        let mut ui = ExtensionUi::new();
        let (probe, disposed, _) = Probe::new("probe", true);
        let mut handle = ui.open_custom(Box::new(probe), CustomOptions::overlay());
        assert!(ui.custom_open());
        assert!(ui.custom_visible());
        assert_eq!(ui.frame(20).overlays.len(), 1);

        assert!(ui.close_custom(Some("done".into())));
        assert_eq!(disposed.load(Ordering::Relaxed), 1);
        assert!(!ui.custom_open());
        assert!(ui.frame(20).overlays.is_empty());
        assert_eq!(
            handle.try_recv_result(),
            Some(Some("done".to_string())),
            "the handle receives the close result"
        );

        // Closing again is a no-op and must not dispose a second time.
        assert!(!ui.close_custom(None));
        assert_eq!(disposed.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn replacing_an_open_editor_session_cancels_the_previous_one() {
        let mut ui = ExtensionUi::new();
        let (first, disposed, _) = Probe::new("first", false);
        let mut first_handle = ui.open_custom(Box::new(first), CustomOptions::default());
        let _second = ui.open_custom(
            Box::new(TextComponent::new(["second"])),
            CustomOptions::default(),
        );
        assert_eq!(disposed.load(Ordering::Relaxed), 1);
        assert_eq!(first_handle.try_recv_result(), Some(None));
    }

    /// Overlays stack instead of replacing each other.
    #[test]
    fn overlays_stack_and_the_newest_capturing_one_holds_focus() {
        let mut ui = ExtensionUi::new();
        let (first, disposed, first_seen) = Probe::new("first", true);
        let (second, _, second_seen) = Probe::new("second", true);
        let first_handle = ui.open_custom(Box::new(first), CustomOptions::overlay());
        let second_handle = ui.open_custom(Box::new(second), CustomOptions::overlay());
        assert_eq!(disposed.load(Ordering::Relaxed), 0);
        assert_eq!(ui.custom_ids(), vec![first_handle.id(), second_handle.id()]);
        assert_eq!(ui.frame(20).overlays.len(), 2);
        assert!(second_handle.is_focused());
        assert!(!first_handle.is_focused());

        let key = Key::new(KeyCode::Char('x'), KeyModifiers::default());
        assert!(ui.handle_overlay_input(key, None));
        assert_eq!(second_seen.lock().expect("lock").len(), 1);
        assert!(first_seen.lock().expect("lock").is_empty());
    }

    #[test]
    fn focus_unfocus_and_close_hand_focus_between_overlays() {
        let mut ui = ExtensionUi::new();
        let a = ui.open_custom(
            Box::new(TextComponent::new(["a"])),
            CustomOptions::overlay(),
        );
        let b = ui.open_custom(
            Box::new(TextComponent::new(["b"])),
            CustomOptions::overlay(),
        );
        assert_eq!(ui.focused_custom(), Some(b.id()));
        // focus() raises `a` above `b` and focuses it.
        assert!(ui.focus_custom(a.id()));
        assert_eq!(ui.focused_custom(), Some(a.id()));
        assert!(a.is_focused() && !b.is_focused());
        // `a` is now painted last (on top).
        let frame = ui.frame(10);
        assert_eq!(plain_text(&frame.overlays[1].lines[0]), "a");
        // unfocus() gives focus to the next capturing overlay...
        assert!(ui.unfocus_custom(a.id()));
        assert_eq!(ui.focused_custom(), Some(b.id()));
        // ...and to the editor when none is left.
        assert!(ui.close_custom_by_id(a.id(), None));
        assert_eq!(ui.focused_custom(), Some(b.id()));
        assert!(ui.unfocus_custom(b.id()));
        assert_eq!(ui.focused_custom(), None);
        let key = Key::new(KeyCode::Char('x'), KeyModifiers::default());
        assert!(!ui.handle_overlay_input(key, None));
        // unfocus() on an overlay without focus is a no-op.
        assert!(!ui.unfocus_custom(b.id()));
        let a = ui.open_custom(
            Box::new(TextComponent::new(["a"])),
            CustomOptions::overlay(),
        );
        // Closing the focused one falls back to the topmost capturing overlay.
        assert!(ui.focus_custom(b.id()));
        assert!(ui.close_custom_by_id(b.id(), None));
        assert_eq!(ui.focused_custom(), Some(a.id()));
    }

    #[test]
    fn set_hidden_moves_focus_and_restores_it_on_show() {
        let mut ui = ExtensionUi::new();
        let a = ui.open_custom(
            Box::new(TextComponent::new(["a"])),
            CustomOptions::overlay(),
        );
        let b = ui.open_custom(
            Box::new(TextComponent::new(["b"])),
            CustomOptions::overlay(),
        );
        assert!(ui.set_custom_hidden(b.id(), true));
        assert_eq!(ui.focused_custom(), Some(a.id()));
        assert_eq!(ui.frame(10).overlays.len(), 1);
        assert!(ui.set_custom_hidden(b.id(), false));
        assert_eq!(ui.focused_custom(), Some(b.id()));
        assert_eq!(ui.frame(10).overlays.len(), 2);
    }

    #[test]
    fn non_capturing_overlay_never_takes_focus_or_input() {
        let mut ui = ExtensionUi::new();
        let (base, _, base_seen) = Probe::new("base", true);
        let (hud, _, hud_seen) = Probe::new("hud", true);
        let base_handle = ui.open_custom(Box::new(base), CustomOptions::overlay());
        let hud_handle =
            ui.open_custom(Box::new(hud), CustomOptions::overlay().non_capturing(true));
        assert!(base_handle.is_focused());
        assert!(!hud_handle.is_focused());
        // Both are painted, only the capturing one gets keys.
        assert_eq!(ui.frame(10).overlays.len(), 2);
        let key = Key::new(KeyCode::Char('x'), KeyModifiers::default());
        assert!(ui.handle_overlay_input(key, None));
        assert_eq!(base_seen.lock().expect("lock").len(), 1);
        assert!(hud_seen.lock().expect("lock").is_empty());
        // focus() makes it focusable explicitly.
        let id = hud_handle.id();
        assert!(ui.focus_custom(id));
        assert!(ui.handle_overlay_input(key, None));
        assert_eq!(hud_seen.lock().expect("lock").len(), 1);
    }

    /// A component whose `visible(w, h)` depends on the terminal size.
    struct SizeGated {
        min_width: u16,
    }

    impl Component for SizeGated {
        fn render(&self, _width: u16) -> Vec<StyledLine> {
            TextComponent::new(["gated"]).render(10)
        }

        fn overlay_visible(&self, term_width: u16, _term_height: u16) -> bool {
            term_width >= self.min_width
        }
    }

    #[test]
    fn visible_callback_is_evaluated_against_the_current_terminal_size() {
        let mut ui = ExtensionUi::new();
        let base = ui.open_custom(
            Box::new(TextComponent::new(["base"])),
            CustomOptions::overlay(),
        );
        let gated = ui.open_custom(
            Box::new(SizeGated { min_width: 100 }),
            CustomOptions::overlay(),
        );
        ui.note_terminal_size(120, 30);
        assert_eq!(ui.frame(10).overlays.len(), 2);
        assert_eq!(ui.focused_custom(), Some(gated.id()));
        // Shrinking the terminal hides it and focus falls back, per frame.
        ui.note_terminal_size(80, 30);
        assert_eq!(ui.frame(10).overlays.len(), 1);
        assert_eq!(ui.focused_custom(), Some(base.id()));
        assert!(!ui.custom_is_visible(gated.id()));
        // Growing again brings it back and it regains focus.
        ui.note_terminal_size(120, 30);
        assert_eq!(ui.focused_custom(), Some(gated.id()));
    }

    /// A component that opts into key releases.
    struct ReleaseProbe {
        seen: Arc<std::sync::Mutex<Vec<Option<String>>>>,
        wants: bool,
    }

    impl Component for ReleaseProbe {
        fn render(&self, _width: u16) -> Vec<StyledLine> {
            Vec::new()
        }

        fn handle_input_with_raw(&mut self, _key: Key, raw: Option<&str>) -> bool {
            self.seen
                .lock()
                .expect("lock")
                .push(raw.map(str::to_string));
            true
        }

        fn wants_key_release(&self) -> bool {
            self.wants
        }
    }

    #[test]
    fn key_release_reaches_only_a_component_that_opted_in() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut ui = ExtensionUi::new();
        ui.open_custom(
            Box::new(ReleaseProbe {
                seen: seen.clone(),
                wants: false,
            }),
            CustomOptions::overlay(),
        );
        let key = Key::new(KeyCode::Char('a'), KeyModifiers::default());
        assert!(!ui.wants_key_release());
        assert!(!ui.handle_key_release(key, Some("\x1b[97;1:3u")));
        assert!(seen.lock().expect("lock").is_empty());

        let mut ui = ExtensionUi::new();
        ui.open_custom(
            Box::new(ReleaseProbe {
                seen: seen.clone(),
                wants: true,
            }),
            CustomOptions::overlay(),
        );
        assert!(ui.wants_key_release());
        assert!(ui.handle_key_release(key, Some("\x1b[97;1:3u")));
        assert_eq!(
            seen.lock().expect("lock").as_slice(),
            &[Some("\x1b[97;1:3u".to_string())]
        );
    }

    #[test]
    fn above_widgets_get_a_leading_spacer_below_widgets_do_not() {
        let mut ui = ExtensionUi::new();
        assert!(ui.frame(10).above.is_empty());
        ui.set_widget(
            "a".into(),
            Some(Box::new(TextComponent::new(["w"]))),
            WidgetPlacement::Above,
        );
        ui.set_widget(
            "b".into(),
            Some(Box::new(TextComponent::new(["v"]))),
            WidgetPlacement::Below,
        );
        let frame = ui.frame(10);
        assert_eq!(frame.above.len(), 2);
        assert!(frame.above[0].is_empty());
        assert_eq!(plain_text(&frame.above[1]), "w");
        assert_eq!(frame.below.len(), 1);
    }

    #[test]
    fn hidden_custom_is_not_rendered_or_fed_input() {
        let mut ui = ExtensionUi::new();
        let (probe, _, seen) = Probe::new("probe", true);
        let handle = ui.open_custom(Box::new(probe), CustomOptions::overlay());
        assert!(ui.handle_overlay_input(key('x'), None));
        handle.set_visible(false);
        assert!(!ui.custom_visible());
        assert!(ui.frame(20).overlays.is_empty());
        assert!(!ui.handle_overlay_input(key('y'), None));
        handle.set_visible(true);
        assert!(ui.handle_overlay_input(key('z'), None));
        assert_eq!(seen.lock().expect("lock").len(), 2);
    }

    #[test]
    fn input_routing_splits_overlay_and_editor_regions() {
        let mut ui = ExtensionUi::new();
        let (overlay, _, overlay_seen) = Probe::new("o", true);
        ui.open_custom(Box::new(overlay), CustomOptions::overlay());
        let (editor_hidden, _, editor_seen) = Probe::new("e", true);
        ui.set_editor_component(Some(Box::new(editor_hidden)));

        // An overlay component owns the key first; the editor component is
        // only consulted when the overlay declines it (which the App does by
        // falling through to the next layer).
        assert!(ui.handle_overlay_input(key('a'), None));
        assert!(editor_seen.lock().expect("lock").is_empty());
        assert_eq!(overlay_seen.lock().expect("lock").len(), 1);
        assert!(ui.handle_editor_input(key('b'), None));
        assert_eq!(editor_seen.lock().expect("lock").len(), 1);

        // A non-overlay session renders in the editor region and receives
        // input there.
        ui.close_custom(None);
        let (editor_custom, _, custom_seen) = Probe::new("c", true);
        ui.open_custom(Box::new(editor_custom), CustomOptions::default());
        assert!(!ui.handle_overlay_input(key('c'), None));
        assert!(ui.handle_editor_input(key('d'), None));
        assert_eq!(custom_seen.lock().expect("lock").len(), 1);
        let frame = ui.frame(20);
        assert!(frame.overlays.is_empty());
        assert_eq!(line_texts(&frame.editor.expect("editor lines")), vec!["c"]);
    }

    #[test]
    fn the_original_bytes_reach_the_component_in_both_regions() {
        // The reason this exists: a kitty key release and its press decode to
        // the same chord, so a component that only sees `Key` cannot answer
        // "was this a release?". The bytes have to survive the trip, in the
        // overlay region and the editor region alike.
        let mut ui = ExtensionUi::new();
        let (overlay, _, overlay_seen) = Probe::new("o", true);
        ui.open_custom(Box::new(overlay), CustomOptions::overlay());
        let (editor, _, editor_seen) = Probe::new("e", true);
        ui.set_editor_component(Some(Box::new(editor)));

        assert!(ui.handle_overlay_input(key('a'), Some("\x1b[97;1:3u")));
        assert!(ui.handle_editor_input(key('a'), Some("\x1b[97;1:1u")));

        assert_eq!(
            overlay_seen.lock().expect("lock").as_slice(),
            &[SeenKey {
                key: key('a'),
                raw: Some("\x1b[97;1:3u".to_string()),
            }]
        );
        assert_eq!(
            editor_seen.lock().expect("lock").as_slice(),
            &[SeenKey {
                key: key('a'),
                raw: Some("\x1b[97;1:1u".to_string()),
            }]
        );
    }

    #[test]
    fn a_component_that_cannot_name_the_bytes_is_told_so_rather_than_guessing() {
        // `None` means "the host did not have the sequence". Passing a
        // synthesised encoding instead would let a component answer
        // `isKeyRelease(data)` from a string nobody sent.
        let mut ui = ExtensionUi::new();
        let (probe, _, seen) = Probe::new("p", true);
        ui.open_custom(Box::new(probe), CustomOptions::overlay());
        assert!(ui.handle_overlay_input(key('a'), None));
        assert_eq!(
            seen.lock().expect("lock").as_slice(),
            &[SeenKey {
                key: key('a'),
                raw: None,
            }]
        );
    }

    #[test]
    fn editor_lines_fall_back_to_the_editor_component() {
        let mut ui = ExtensionUi::new();
        assert!(ui.frame(20).editor.is_none());
        ui.set_editor_component(Some(Box::new(TextComponent::new(["ed"]))));
        assert!(ui.has_editor_component());
        let frame = ui.frame(20);
        assert_eq!(line_texts(&frame.editor.expect("editor lines")), vec!["ed"]);
        ui.clear_editor_component();
        assert!(!ui.has_editor_component());
        assert!(ui.frame(20).editor.is_none());
    }

    fn frame_with(
        header: usize,
        above: usize,
        editor: Option<usize>,
        below: usize,
        footer: usize,
    ) -> ExtensionFrame {
        let lines = |count: usize| vec![TextComponent::new(["x"]).render(1)[0].clone(); count];
        ExtensionFrame {
            prepended_headers: Vec::new(),
            header: lines(header),
            above: lines(above),
            below: lines(below),
            footer: lines(footer),
            appended_footers: Vec::new(),
            editor: editor.map(lines),
            overlays: Vec::new(),
            status: 1,
            tool_strip: 0,
            pending: 0,
        }
    }

    /// [`frame_with`] plus a queued-messages block of `pending` rows
    /// (LUM-1469).
    fn frame_with_pending(pending: u16) -> ExtensionFrame {
        ExtensionFrame {
            pending,
            ..frame_with(0, 0, None, 0, 0)
        }
    }

    #[test]
    fn plan_chrome_reserves_status_and_one_message_row() {
        // No extension content: message takes everything but status + editor.
        let layout = plan_chrome(10, &frame_with(0, 0, None, 0, 0), 1);
        assert_eq!(
            (layout.header, layout.above, layout.editor, layout.below),
            (0, 0, 1, 0)
        );
        assert_eq!((layout.status, layout.footer), (1, 0));
        assert_eq!(layout.message, 8);
    }

    /// LUM-1469: the queued-messages block costs transcript rows, exactly the
    /// rows it asked for, and it sits between the composer and the header.
    #[test]
    fn plan_chrome_reserves_pending_rows_above_the_editor() {
        // 12 rows: 1 status + 1 composer + 3 pending leave 7 transcript rows.
        let layout = plan_chrome(12, &frame_with_pending(3), 1);
        assert_eq!((layout.editor, layout.pending), (1, 3));
        assert_eq!(
            (layout.header, layout.above, layout.below, layout.footer),
            (0, 0, 0, 0)
        );
        assert_eq!((layout.status, layout.message), (1, 7));
    }

    /// The composer is reserved first and the queued block next, so a header
    /// that cannot fit both is what shrinks — never the composer, and never a
    /// queued prompt whose only on-screen home is this block.
    #[test]
    fn plan_chrome_folds_the_header_before_dropping_the_pending_block() {
        let frame = ExtensionFrame {
            pending: 3,
            ..frame_with(8, 0, None, 0, 0)
        };
        // 6 rows: 1 status + 1 transcript leave 4 for chrome.
        let layout = plan_chrome(6, &frame, 1);
        assert_eq!((layout.editor, layout.pending), (1, 3));
        assert_eq!(layout.header, 0);
        assert_eq!(layout.message, 1);
    }

    #[test]
    fn plan_chrome_truncates_the_tail_when_the_chrome_overflows() {
        // 5 rows total: 1 status + 1 message leave 3 for chrome. The prompt
        // takes its reserved row first (it is the region the user cannot work
        // without), then the header takes the remaining 2 and the tail — the
        // Above/Below widgets and the footer — renders nothing.
        let layout = plan_chrome(5, &frame_with(10, 2, None, 2, 4), 1);
        assert_eq!((layout.editor, layout.header), (1, 2));
        assert_eq!((layout.above, layout.below), (0, 0));
        assert_eq!((layout.status, layout.footer), (1, 0));
        assert_eq!(layout.message, 1);
    }

    /// LUM-1261: the 21-row startup header must not push the composer off the
    /// screen. Measured defect (LUM-1260 §3.1 and re-measured in
    /// `docs/TUI_INPUT_AND_LAYOUT_VERIFICATION.md` §3): at 120×22 and 120×23 a
    /// typed draft never appeared in the PTY grid, because the header claimed
    /// all 21 budget rows and left `editor == 0`. At 24 rows the frame fits, so
    /// the header keeps every row there.
    #[test]
    fn the_startup_header_cannot_starve_the_prompt() {
        let header = 21u16;
        // 24 rows: everything fits — header intact, prompt, one message row.
        let layout = plan_chrome(24, &frame_with(header as usize, 0, None, 0, 0), 1);
        assert_eq!(
            (layout.header, layout.editor, layout.message, layout.status),
            (21, 1, 1, 1)
        );
        // 23 and 22 rows: the prompt and the message row survive; the header
        // is truncated by exactly the rows they needed.
        for total in [23u16, 22] {
            let layout = plan_chrome(total, &frame_with(header as usize, 0, None, 0, 0), 1);
            assert_eq!(
                (layout.header, layout.editor, layout.message, layout.status),
                (header - (24 - total), 1, 1, 1),
                "at {total} rows the prompt must stay on screen"
            );
            assert!(layout.editor >= 1, "at {total} rows the prompt vanished");
            assert!(layout.header >= 1, "at {total} rows the header vanished");
        }
    }

    #[test]
    fn plan_chrome_never_starves_the_composer() {
        // A header far taller than the terminal: the prompt keeps its row
        // whatever the header wants. The composer is the only way to talk to
        // the agent, so it is the one region that may never be budgeted to
        // zero — the transcript gives way before it does, and only once the
        // transcript is already at zero does the status bar follow.
        //
        // `54526e74e` introduced that ordering and left this test asserting
        // the previous one, where a 2-row terminal spent its single spare row
        // on the transcript and left the user with no input at all.
        for total in 2..24u16 {
            let layout = plan_chrome(total, &frame_with(22, 0, None, 0, 0), 1);
            assert_eq!(
                layout.editor, 1,
                "the composer keeps a row at total {total}"
            );
            assert_eq!(layout.status, 1.min(total), "total {total}");
            // Three rows is where the transcript gets a row back: below that
            // the composer takes the last one.
            if total >= 3 {
                assert!(layout.message >= 1, "total {total}");
            } else {
                assert_eq!(layout.message, 0, "total {total}");
            }
            // Nothing is budgeted past what exists.
            assert!(
                layout.header + layout.editor + layout.message + layout.status <= total,
                "the regions overran the frame at total {total}"
            );
        }
    }

    #[test]
    fn plan_chrome_keeps_the_editor_region_non_empty() {
        let layout = plan_chrome(4, &frame_with(0, 0, Some(0), 0, 0), 1);
        assert_eq!(layout.editor, 1);
        assert_eq!(layout.message, 2);
    }

    #[test]
    fn plan_chrome_grows_the_editor_for_a_wrapped_prompt() {
        // The prompt needs 3 rows; the chrome reserves them, even when the
        // header would otherwise claim all available space.
        let layout = plan_chrome(10, &frame_with(15, 0, None, 0, 0), 3);
        assert_eq!(layout.editor, 3, "the prompt got its three rows");
        assert!(
            layout.header <= 5,
            "the header gave way to the prompt (got {})",
            layout.header
        );
        assert!(layout.message >= 1);
    }

    #[test]
    fn tiny_terminals_do_not_panic() {
        for total in 0..4u16 {
            let layout = plan_chrome(total, &frame_with(3, 3, None, 3, 3), 1);
            let used = layout.header
                + layout.above
                + layout.editor
                + layout.below
                + layout.status
                + layout.footer
                + layout.message;
            assert_eq!(used, total, "total {total} must stay within the screen");
        }
    }

    #[test]
    fn drop_disposes_every_attached_component() {
        let (header, header_disposed) = counter("h");
        let (footer, footer_disposed) = counter("f");
        let (editor, editor_disposed) = counter("e");
        let (widget, widget_disposed) = counter("w");
        {
            let mut ui = ExtensionUi::new();
            ui.set_header(Some(Box::new(header)));
            ui.set_footer(Some(Box::new(footer)));
            ui.set_editor_component(Some(Box::new(editor)));
            ui.set_widget("w".into(), Some(Box::new(widget)), WidgetPlacement::Above);
            assert_eq!(header_disposed.load(Ordering::Relaxed), 0);
        }
        assert_eq!(header_disposed.load(Ordering::Relaxed), 1);
        assert_eq!(footer_disposed.load(Ordering::Relaxed), 1);
        assert_eq!(editor_disposed.load(Ordering::Relaxed), 1);
        assert_eq!(widget_disposed.load(Ordering::Relaxed), 1);
    }

    /// E5 — `append_footer` registers a keyed component below the built-in
    /// footer. Insertion order is preserved across multiple registrations.
    #[test]
    fn appended_footers_render_in_insertion_order_below_the_built_in_footer() {
        let mut ui = ExtensionUi::new();
        ui.set_footer(Some(Box::new(TextComponent::new(["built-in"]))));
        ui.append_footer("ext-a".into(), Some(Box::new(TextComponent::new(["a"]))));
        ui.append_footer("ext-b".into(), Some(Box::new(TextComponent::new(["b"]))));
        let frame = ui.frame(20);
        assert_eq!(line_texts(&frame.footer), vec!["built-in"]);
        assert_eq!(line_texts(&frame.appended_footers), vec!["a", "b"]);
        assert_eq!(ui.appended_footer_keys(), vec!["ext-a", "ext-b"]);
    }

    /// E5 — `prepend_header` registers a keyed component above the built-in
    /// header. Same insertion-order + key-replace rules as `append_footer`.
    #[test]
    fn prepended_headers_render_in_insertion_order_above_the_built_in_header() {
        let mut ui = ExtensionUi::new();
        ui.set_header(Some(Box::new(TextComponent::new(["built-in"]))));
        ui.prepend_header("ext-x".into(), Some(Box::new(TextComponent::new(["x"]))));
        ui.prepend_header("ext-y".into(), Some(Box::new(TextComponent::new(["y"]))));
        let frame = ui.frame(20);
        assert_eq!(line_texts(&frame.prepended_headers), vec!["x", "y"]);
        assert_eq!(line_texts(&frame.header), vec!["built-in"]);
        assert_eq!(ui.prepended_header_keys(), vec!["ext-x", "ext-y"]);
    }

    /// E5 — re-registering under an existing key disposes the previous
    /// component and moves the new one to the end of the sequence.
    #[test]
    fn append_footer_replace_disposes_the_previous_component() {
        let mut ui = ExtensionUi::new();
        let (first, disposed, _) = Probe::new("first", false);
        ui.append_footer("k".into(), Some(Box::new(first)));
        assert_eq!(disposed.load(Ordering::Relaxed), 0);

        // Re-setting under the same key replaces the component.
        ui.append_footer("k".into(), Some(Box::new(TextComponent::new(["second"]))));
        assert_eq!(disposed.load(Ordering::Relaxed), 1);
        let frame = ui.frame(20);
        assert_eq!(line_texts(&frame.appended_footers), vec!["second"]);

        // Passing `None` clears the component and disposes it.
        let (last, last_disposed, _) = Probe::new("last", false);
        ui.append_footer("k".into(), Some(Box::new(last)));
        ui.append_footer("k".into(), None);
        assert_eq!(last_disposed.load(Ordering::Relaxed), 1);
        assert!(
            ui.frame(20).appended_footers.is_empty(),
            "appending None clears the keyed region"
        );
        // The previous "second" component was already disposed when
        // "last" replaced it; passing None disposes "last" and leaves the
        // slot empty.
    }

    /// E5 — `remove_*` / `clear_*` dispose every registered component and
    /// leave the frame empty.
    #[test]
    fn remove_and_clear_dispose_keyed_components() {
        let mut ui = ExtensionUi::new();
        let (p1, p1d, _) = Probe::new("p1", false);
        let (p2, p2d, _) = Probe::new("p2", false);
        ui.prepend_header("p1".into(), Some(Box::new(p1)));
        ui.append_footer("a1".into(), Some(Box::new(p2)));
        assert!(ui.remove_prepended_header("p1"));
        assert!(ui.remove_appended_footer("a1"));
        assert_eq!(p1d.load(Ordering::Relaxed), 1);
        assert_eq!(p2d.load(Ordering::Relaxed), 1);
        assert!(!ui.remove_prepended_header("p1"));
        assert!(!ui.remove_appended_footer("a1"));

        // clear_* disposes every remaining component.
        let (q1, q1d, _) = Probe::new("q1", false);
        let (q2, q2d, _) = Probe::new("q2", false);
        ui.prepend_header("q1".into(), Some(Box::new(q1)));
        ui.append_footer("q2".into(), Some(Box::new(q2)));
        ui.clear_prepended_headers();
        ui.clear_appended_footers();
        assert_eq!(q1d.load(Ordering::Relaxed), 1);
        assert_eq!(q2d.load(Ordering::Relaxed), 1);
    }

    /// E5 — Drop disposes every keyed region so an uninstalling extension
    /// does not leak its component.
    #[test]
    fn drop_disposes_prepended_and_appended_regions() {
        let (ph, ph_disposed) = counter("ph");
        let (af, af_disposed) = counter("af");
        {
            let mut ui = ExtensionUi::new();
            ui.prepend_header("p".into(), Some(Box::new(ph)));
            ui.append_footer("a".into(), Some(Box::new(af)));
        }
        assert_eq!(ph_disposed.load(Ordering::Relaxed), 1);
        assert_eq!(af_disposed.load(Ordering::Relaxed), 1);
    }

    /// E5 — `plan_chrome` budgets the prepended / appended rows; on a
    /// squeezed frame the prepended regions truncate first, then the
    /// appended regions, then the foldable header.
    #[test]
    fn plan_chrome_budgets_prepended_and_appended_rows() {
        fn lines(count: usize) -> Vec<StyledLine> {
            (0..count)
                .map(|_| {
                    vec![crate::utils::styled::StyledSpan::new(
                        "x".to_string(),
                        Default::default(),
                    )]
                })
                .collect()
        }
        // 10 rows: 1 status + 1 composer + 3 pending leave 5 for chrome.
        // Prepended (3) + header (2) + footer (1) + appended (4) = 10 rows.
        let frame = ExtensionFrame {
            prepended_headers: lines(3),
            appended_footers: lines(4),
            ..frame_with(2, 0, None, 0, 1)
        };
        let layout = plan_chrome(10, &frame, 1);
        assert_eq!(layout.status, 1);
        assert_eq!(layout.editor, 1);
        assert_eq!(
            (
                layout.prepended_headers,
                layout.header,
                layout.footer,
                layout.appended_footers,
            ),
            (3, 2, 1, 1),
            "appended footers truncate first when the frame overflows"
        );
    }

    /// A component that takes pastes and records what it was given.
    struct PasteProbe {
        lines: Vec<StyledLine>,
        consumes: bool,
        pastes: Arc<std::sync::Mutex<Vec<String>>>,
    }

    fn paste_probe(
        label: &str,
        consumes: bool,
    ) -> (PasteProbe, Arc<std::sync::Mutex<Vec<String>>>) {
        let pastes = Arc::new(std::sync::Mutex::new(Vec::new()));
        (
            PasteProbe {
                lines: TextComponent::new([label.to_string()]).render(10),
                consumes,
                pastes: pastes.clone(),
            },
            pastes,
        )
    }

    impl Component for PasteProbe {
        fn render(&self, _width: u16) -> Vec<StyledLine> {
            self.lines.clone()
        }

        fn handle_paste(&mut self, text: &str) -> bool {
            self.pastes.lock().expect("lock").push(text.to_string());
            self.consumes
        }
    }

    /// A paste belongs to the component that owns the region, exactly as a
    /// key does — upstream delivers both through `handleInput(data)`, and a
    /// component that declines leaves the paste to the host's next layer.
    #[test]
    fn a_paste_reaches_the_component_owning_the_region() {
        let mut ui = ExtensionUi::new();
        let (overlay, overlay_pastes) = paste_probe("o", true);
        ui.open_custom(Box::new(overlay), CustomOptions::overlay());
        let (editor, editor_pastes) = paste_probe("e", true);
        ui.set_editor_component(Some(Box::new(editor)));

        assert!(ui.handle_overlay_paste("over"));
        assert!(ui.handle_editor_paste("edit"));
        assert_eq!(overlay_pastes.lock().expect("lock").as_slice(), &["over"]);
        assert_eq!(editor_pastes.lock().expect("lock").as_slice(), &["edit"]);

        // A non-overlay session renders in the editor region, so it — not the
        // overlay slot — is what a paste reaches.
        ui.close_custom(None);
        let (session, session_pastes) = paste_probe("s", true);
        ui.open_custom(Box::new(session), CustomOptions::default());
        assert!(!ui.handle_overlay_paste("nope"));
        assert!(ui.handle_editor_paste("into the session"));
        assert_eq!(
            session_pastes.lock().expect("lock").as_slice(),
            &["into the session"]
        );
    }

    /// A component with no paste hook (the trait's default) declines, so the
    /// paste falls through to whatever the host would route a key to.
    #[test]
    fn a_component_that_declines_a_paste_lets_it_through() {
        let mut ui = ExtensionUi::new();
        let (overlay, overlay_pastes) = paste_probe("o", false);
        ui.open_custom(Box::new(overlay), CustomOptions::overlay());
        assert!(
            !ui.handle_overlay_paste("dropped"),
            "a declined paste must not be reported as consumed"
        );
        assert_eq!(
            overlay_pastes.lock().expect("lock").as_slice(),
            &["dropped"]
        );

        // With no custom session and no editor component there is nothing to
        // offer it to.
        ui.close_custom(None);
        let mut bare = ExtensionUi::new();
        assert!(!bare.handle_overlay_paste("dropped"));
        assert!(!bare.handle_editor_paste("dropped"));
    }
}
