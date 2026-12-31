//! Message view — renders the conversation log (user / assistant /
//! tool) on screen and folds incremental assistant updates into the
//! last in-flight assistant block.
//!
//! The component is terminal-agnostic: the [`render_lines`](MessageView::render_lines)
//! method produces a sequence of pre-wrapped text lines for a given
//! width, and the [`MessageView::render_to_buffer`] method writes the
//! lines into a `ratatui::buffer::Buffer` for snapshot tests.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use pi_protocol::{StopReason, ToolCall, ToolResult};

use std::boxed::Box as StdBox;

use crate::component::{Component, TextComponent};
use crate::components::markdown::{MarkdownMessageKind, MarkdownTransformer, MermaidRenderer};
use crate::components::BoxLayout;
use crate::styles::SelectListStyles;
use crate::theme::{Theme, ThemeBg, ThemeColor};
use crate::utils::styled::{
    plain_text, themed_text, write_plain_row, write_styled_line_hyperlinked, SpanStyle, StyledLine,
    StyledSpan,
};
use crate::utils::width::{columns, grapheme_columns, is_cjk_break};

/// Logical role — drives the visual prefix and the message-view
/// rendering. Mirrors the `user` / `assistant` / `tool` distinction the
/// TS message components make, plus [`Role::Info`] for command-reference
/// blocks that must not read as user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// User-typed prompt.
    User,
    /// Assistant response.
    Assistant,
    /// Tool call + result block.
    Tool,
    /// System / command output block (slash-command help, `/hotkeys`).
    ///
    /// Rendered with an info prefix so the reader can tell it apart from a
    /// user prompt: before this variant existed `/help`'s body shared the
    /// composer's `> ` prefix (LUM-1238 §15.4).
    Info,
    /// Free-form notice block — used by the version-update / package-update
    /// notifications and any future driver-anchored banner.
    ///
    /// A notice does not get a per-line prefix; the caller pre-builds the
    /// styled lines (typically a [`crate::components::DynamicBorder`] on
    /// top, a bold header, an instruction line, an optional markdown body,
    /// and a closing border) and the role carries them in
    /// [`MessageItem::notice_lines`].
    Notice,
    /// Branch summary produced by an automatic summarization pass
    /// (`/branch`, `/tree-summary`). Wrapped in
    /// `Box(paddingX, 1, bg("customMessageBg"))` with a `[branch]` label and
    /// an expand/collapse affordance — mirrors TS
    /// `packages/coding-agent/src/modes/interactive/components/custom-message.ts:48-58`.
    BranchSummary,
    /// Compaction summary produced by `/compact` or the auto-compaction
    /// trigger. Same chrome as [`Role::BranchSummary`] but with a
    /// `[compaction]` label and a token-count line.
    CompactionSummary,
    /// Skill invocation record — an extension called a registered skill
    /// (`/skill foo`). Same chrome with a `[skill] <name>` label.
    SkillInvocation,
}

/// Lifecycle of a tool execution; drives the background slot the
/// message renderer stamps on tool blocks (`toolPendingBg` /
/// `toolSuccessBg` / `toolErrorBg` in upstream's theme).
///
/// Defaults to [`ToolStatus::Success`] on every [`MessageItem`] —
/// callers that build a finalized tool block keep their existing
/// rendering without an explicit `with_tool_status(Success)`. Drivers
/// flip to [`ToolStatus::Pending`] between `ToolExecutionStart` and
/// `ToolExecutionEnd`, and back to success / error based on the
/// `is_error` flag upstream's `toolCallStatus` slot reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ToolStatus {
    /// Call is in flight (`ToolPendingBg` background).
    Pending,
    /// Call finished without raising (`ToolSuccessBg` background).
    #[default]
    Success,
    /// Call raised an error (`ToolErrorBg` background).
    Error,
}

impl ToolStatus {
    /// Resolve the upstream `toolCallStatus` → [`crate::theme::ThemeBg`]
    /// mapping. Mirrors `Box(paddingX, 1, theme.bg(slot, …))` in the
    /// TS reference — the slot is applied uniformly across the whole
    /// tool block body via [`crate::utils::styled::paint_bg_lines`].
    pub fn bg_slot(self) -> ThemeBg {
        match self {
            ToolStatus::Pending => ThemeBg::ToolPendingBg,
            ToolStatus::Success => ThemeBg::ToolSuccessBg,
            ToolStatus::Error => ThemeBg::ToolErrorBg,
        }
    }
}

/// Label a collapsed thinking block renders in place of its text
/// (upstream's `hiddenThinkingLabel` default,
/// `packages/coding-agent/src/modes/interactive/components/assistant-message.ts:30`).
pub const HIDDEN_THINKING_LABEL: &str = "Thinking...";

/// Word painted after the spinner glyph in the in-flight assistant header
/// (upstream's `defaultWorkingMessage`,
/// `packages/coding-agent/src/modes/interactive/interactive-mode.ts:411`).
pub const WORKING_LABEL: &str = "Working";

/// Lines a collapsed tool block previews by default.
///
/// Upstream's `FALLBACK_PREVIEW_LINES`
/// (`packages/coding-agent/src/modes/interactive/components/tool-execution.ts:40`),
/// applied as `lines.slice(0, FALLBACK_PREVIEW_LINES)` at `:163` — the **head**
/// of the result, with the reveal hint appended after it. Override it per view
/// with [`MessageView::with_tool_preview_lines`] /
/// [`MessageView::set_tool_preview_lines`] (the driver maps a user setting onto
/// those).
pub const TOOL_PREVIEW_LINES: usize = 10;

/// The `… (+M lines, Ctrl+O to expand)` line a collapsed tool block shows.
///
/// Kept as a free function so the renderer and any driver-side hint agree on
/// the wording. The chord is **resolved from the live keybindings**
/// (`key_hint_or`, upstream's `keyHint`), not hardcoded: a `keybindings.json`
/// override for `app.tools.expand` moves both the key that folds the block
/// and the text that advertises it, and an explicitly unbound id drops the
/// chord instead of pointing at a dead key (LUM-1447). `app.tools.expand`
/// lives in the coding-agent's `app.*` table, so the shipped default stands
/// in when only the bare `pi-tui` registry is installed — the same fallback
/// `Editor::matches_app_exit` uses for `app.exit`.
pub fn tool_fold_hint(hidden: usize) -> String {
    format!(
        "… (+{hidden} lines, {})",
        crate::components::keybindings::key_hint_or("app.tools.expand", "Ctrl+O", "to expand")
    )
}

/// A driver-rendered tool block: a call header plus the result body.
///
/// The split exists so folding can keep the header visible. Requirement 1 of
/// the audit slice is about the *result*: "工具结果超过 N 行时只渲染最后 N 行"
/// — dropping the call line would hide which tool ran, so [`ToolBlock::header`]
/// is never folded and only [`ToolBlock::body`] is.
pub struct ToolBlock {
    /// Call-summary lines (e.g. `bash ls .`), always shown.
    pub header: Vec<StyledLine>,
    /// Result lines; folded to the tail preview when collapsed.
    pub body: Vec<StyledLine>,
}

impl ToolBlock {
    /// A block from its two halves.
    pub fn new(header: Vec<StyledLine>, body: Vec<StyledLine>) -> Self {
        Self { header, body }
    }

    /// True when there is nothing to paint.
    pub fn is_empty(&self) -> bool {
        self.header.is_empty() && self.body.is_empty()
    }
}

impl std::fmt::Debug for ToolBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolBlock")
            .field("header", &self.header.len())
            .field("body", &self.body.len())
            .finish()
    }
}

/// Driver-supplied rich renderer for tool blocks.
///
/// The interactive driver (`pi-coding-agent`) owns the renderer family in
/// `tools/render.rs`; `pi-tui` must not depend on that crate (the dependency
/// runs the other way). So the driver implements this trait and hands the App
/// the **already styled** lines, and the App only decides how many of those
/// lines a collapsed preview keeps. That is the interface the audit calls
/// for: "App 接受已渲染的带样式的行 + 折叠预览行数".
///
/// Both halves are keyed by the provider tool-call id, exactly like the
/// renderer session the driver wraps.
pub trait ToolBlockRenderer: Send {
    /// Feed the call arguments at execution start.
    ///
    /// A stateful renderer uses this to cache derived state (the write
    /// highlight cache, the read language) before the result arrives; the
    /// returned summary lines are not shown by the live log, which keeps its
    /// own `[tool:…]` streaming header until the result lands.
    fn begin_tool(&mut self, call: &ToolCall);

    /// Render a finished result into a [`ToolBlock`], or `None` when the tool
    /// has no rich presentation (the App then falls back to the plain
    /// `[tool:…] args → result` body).
    ///
    /// `width` is the message viewport width in cells, for renderers that
    /// size a block against the terminal (inline images).
    fn finish_tool(&mut self, result: &ToolResult, width: u16) -> Option<ToolBlock>;
}

/// One entry in the rendered message log.
#[derive(Debug, Clone, PartialEq)]
pub struct MessageItem {
    /// Role this entry represents.
    pub role: Role,
    /// Plain text body. For `Role::Tool` the body is the formatted
    /// call / result pair.
    pub text: String,
    /// Reasoning / "thinking" text streamed before the body. Empty when the
    /// provider sent none. Rendered above [`MessageItem::text`] (collapsed to
    /// [`HIDDEN_THINKING_LABEL`] when [`MessageView::hide_thinking`] is set)
    /// and only ever populated on assistant items.
    pub thinking: String,
    /// True while an assistant message is still streaming (the TUI
    /// shows a caret indicator).
    pub streaming: bool,
    /// Lifecycle status of a tool block; drives the
    /// `ToolPendingBg` / `ToolSuccessBg` / `ToolErrorBg` background slot
    /// the message renderer paints on the block (`Box(paddingX, 1,
    /// theme.bg(slot, …))` upstream). Defaults to [`ToolStatus::Success`]
    /// so callers that build a finished tool item — the historical default
    /// before this field existed — keep their byte-identical rendering.
    /// Drivers flip it to [`ToolStatus::Pending`] on `ToolExecutionStart`
    /// and back to [`ToolStatus::Success`] / [`ToolStatus::Error`] on
    /// `ToolExecutionEnd`, matching upstream's `toolCallStatus` slot.
    pub tool_status: ToolStatus,
    /// Pre-rendered, already-styled call header for a tool block.
    ///
    /// The driver's [`ToolBlockRenderer`] supplies it alongside
    /// [`MessageItem::tool_lines`]. It is always painted (never folded) so a
    /// collapsed block still says which tool ran; `None` keeps the plain
    /// `[tool:…]` text as the whole block.
    pub tool_header: Option<Vec<StyledLine>>,
    /// Pre-rendered, already-styled result lines for a tool block.
    ///
    /// `pi-tui` cannot depend on the crate that owns the rich tool renderers
    /// (`pi-coding-agent`), so the driver renders the block and hands the
    /// lines over through [`ToolBlockRenderer`]. When present these replace
    /// the result half of [`MessageItem::text`]; `None` keeps the single-line
    /// `[tool:…]` format.
    pub tool_lines: Option<Vec<StyledLine>>,
    /// Per-block expand override.
    ///
    /// `None` follows [`MessageView::tools_expanded`]. A click on the block
    /// sets `Some(...)`; a global [`MessageView::toggle_tools_expanded`]
    /// clears every override again so one chord really does toggle all.
    pub tool_expanded: Option<bool>,
    /// True when the tool's own renderer owns the outer shell.
    ///
    /// A tool registered with `renderShell: "self"` returns a component that
    /// draws its own frame, padding and background
    /// (`packages/coding-agent/src/modes/interactive/components/tool-execution.ts:129`).
    /// The host must then keep its hands off that block: no `ToolPendingBg` /
    /// `ToolSuccessBg` / `ToolErrorBg` stamp, no two-cell role prefix, and no
    /// fold — folding would slice a border the renderer painted in half, and
    /// the prefix would indent it. Defaults to `false`, which is upstream's
    /// `renderShell: "default"` and every tool that never opted in.
    pub tool_self_shell: bool,
    /// Pre-built styled lines for a notice block (Update Available /
    /// Package Updates Available / driver-defined banners).
    ///
    /// Only meaningful when [`MessageItem::role`] is [`Role::Notice`];
    /// ignored for every other role. The render path returns the lines
    /// verbatim — no prefix, no wrap — so the caller is responsible for
    /// whatever margins, borders and colour slots the notice needs.
    pub notice_lines: Option<Vec<StyledLine>>,
    /// Stop reason a finalized assistant message ended with.
    ///
    /// Mirrors upstream's `stop_reason` field on the assistant message
    /// (`packages/coding-agent/src/modes/interactive/components/assistant-message.ts`,
    /// the trailing glyph / label rendered under the body when the model
    /// finished abnormally). When `Some`, the renderer appends a one-line
    /// tail after the body so the reader can tell at a glance whether the
    /// turn ended cleanly (`Stop` / `ToolUse`) or hit a guard rail
    /// (`MaxTokens` / `Aborted` / `Error` / `Empty`); `None` keeps the
    /// historical "no tail" behaviour for backwards compatibility.
    pub stop_reason: Option<StopReason>,
    /// Model id that produced this assistant block (e.g. `"gpt"` /
    /// `"lumos/deepseek-v4.1-flash"`). Set by the driver on
    /// `MessageStart`; the renderer does NOT prefix the body with it
    /// (that matches upstream — TS does not emit `[model]`) but the
    /// status bar / overlay surfaces can still read it for chips.
    pub assistant_model: Option<String>,
    /// Wall-clock duration of a finished tool call, in milliseconds.
    ///
    /// nanopi-style tool panels end with a `Took Xs` row (`docs/NANOPI_VS_PI_RUST_GAP_ANALYSIS.md`,
    /// §2.4 / N3) so the reader can see how long the call ran at a glance
    /// without parsing the body. The Rust port mirrors that — when `Some`
    /// and the block has finished (status != Pending) the renderer appends
    /// one trailing line; `None` keeps the historical "no footer"
    /// behaviour for callers that never observed the call's start.
    pub elapsed_ms: Option<u64>,
}

impl MessageItem {
    /// Convenience constructor for a user prompt.
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            text: text.into(),
            thinking: String::new(),
            streaming: false,
            tool_status: ToolStatus::Success,
            tool_header: None,
            tool_lines: None,
            tool_expanded: None,
            tool_self_shell: false,
            notice_lines: None,
            stop_reason: None,
            elapsed_ms: None,
            assistant_model: None,
        }
    }

    /// Convenience constructor for a finalized assistant message.
    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            text: text.into(),
            thinking: String::new(),
            streaming: false,
            tool_status: ToolStatus::Success,
            tool_header: None,
            tool_lines: None,
            tool_expanded: None,
            tool_self_shell: false,
            notice_lines: None,
            stop_reason: None,
            elapsed_ms: None,
            assistant_model: None,
        }
    }

    /// Convenience constructor for an in-flight assistant block (used
    /// when a `MessageStart` arrives and before `MessageEnd`).
    pub fn assistant_streaming() -> Self {
        Self {
            role: Role::Assistant,
            text: String::new(),
            thinking: String::new(),
            streaming: true,
            tool_status: ToolStatus::Success,
            tool_header: None,
            tool_lines: None,
            tool_expanded: None,
            tool_self_shell: false,
            notice_lines: None,
            stop_reason: None,
            elapsed_ms: None,
            assistant_model: None,
        }
    }

    /// Convenience constructor for a tool execution block.
    pub fn tool(text: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            text: text.into(),
            thinking: String::new(),
            streaming: false,
            tool_status: ToolStatus::Success,
            tool_header: None,
            tool_lines: None,
            tool_expanded: None,
            tool_self_shell: false,
            notice_lines: None,
            stop_reason: None,
            elapsed_ms: None,
            assistant_model: None,
        }
    }

    /// Convenience constructor for an in-flight tool block (the
    /// status-painted `ToolPendingBg` slot is shown until the call ends).
    pub fn tool_pending(text: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            text: text.into(),
            thinking: String::new(),
            streaming: false,
            tool_status: ToolStatus::Pending,
            tool_header: None,
            tool_lines: None,
            tool_expanded: None,
            tool_self_shell: false,
            notice_lines: None,
            stop_reason: None,
            elapsed_ms: None,
            assistant_model: None,
        }
    }

    /// Convenience constructor for a tool block that failed.
    pub fn tool_error(text: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            text: text.into(),
            thinking: String::new(),
            streaming: false,
            tool_status: ToolStatus::Error,
            tool_header: None,
            tool_lines: None,
            tool_expanded: None,
            tool_self_shell: false,
            notice_lines: None,
            stop_reason: None,
            elapsed_ms: None,
            assistant_model: None,
        }
    }

    /// Set the tool lifecycle status (builder form).
    pub fn with_tool_status(mut self, status: ToolStatus) -> Self {
        self.tool_status = status;
        self
    }

    /// Set the tool lifecycle status in place.
    pub fn set_tool_status(&mut self, status: ToolStatus) {
        self.tool_status = status;
    }

    /// Set the stop reason a finalized assistant message ended with
    /// (builder form).
    pub fn with_stop_reason(mut self, reason: StopReason) -> Self {
        self.stop_reason = Some(reason);
        self
    }

    /// Set the stop reason in place.
    pub fn set_stop_reason(&mut self, reason: StopReason) {
        self.stop_reason = Some(reason);
    }

    /// Record the wall-clock duration of a finished tool call
    /// (builder form).
    ///
    /// nanopi-style tool panels end with a `Took Xs` row — when the driver
    /// saw both `ToolExecutionStart` and `ToolExecutionEnd` for this call
    /// it passes the measured `Duration` in here and the renderer paints
    /// the footer. `None` keeps the historical "no footer" rendering for
    /// callers that never saw the start (driver skip, re-attached stream).
    pub fn with_elapsed_ms(mut self, elapsed_ms: u64) -> Self {
        self.elapsed_ms = Some(elapsed_ms);
        self
    }

    /// Record the wall-clock duration in place. See
    /// [`Self::with_elapsed_ms`] for the rationale.
    pub fn set_elapsed_ms(&mut self, elapsed_ms: u64) {
        self.elapsed_ms = Some(elapsed_ms);
    }

    /// Build a notice block from already-styled lines.
    ///
    /// `lines` are rendered verbatim — no prefix, no wrap — so the caller
    /// builds the layout it wants (typically a [`crate::components::DynamicBorder`]
    /// on top, a bold header, an instruction line, an optional markdown
    /// body, and a closing border) using the theme slots it needs.
    pub fn notice(lines: Vec<StyledLine>) -> Self {
        Self {
            role: Role::Notice,
            text: String::new(),
            thinking: String::new(),
            streaming: false,
            tool_status: ToolStatus::Success,
            tool_header: None,
            tool_lines: None,
            tool_expanded: None,
            tool_self_shell: false,
            notice_lines: Some(lines),
            stop_reason: None,
            elapsed_ms: None,
            assistant_model: None,
        }
    }
}

/// One in-flight tool call, keyed by its provider call id.
///
/// Mirrors upstream's `pendingTools: Map<string, ToolExecutionComponent>`
/// (`packages/coding-agent/src/modes/interactive/interactive-mode.ts:430`):
/// the map is what makes a streamed tool call produce *one* transcript block
/// instead of one per delta. `index` points back into the rendered item list.
#[derive(Debug, Clone)]
struct ToolStream {
    /// Index of the call's [`MessageItem`] in `MessageView::items`.
    index: usize,
    /// Tool name; empty until the first delta or execution start names it.
    name: String,
    /// JSON arguments collected so far.
    args: String,
    /// True between execution start and end.
    running: bool,
}

/// Which queue a not-yet-delivered prompt belongs to. Mirrors the
/// `streamingBehavior` upstream passes to `session.prompt` — `"steer"`
/// for input submitted with Enter while a turn streams, `"followUp"`
/// for the explicit `app.message.followUp` chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingMessageKind {
    /// Injected ahead of a follow-up (upstream `"steer"`).
    Steer,
    /// Delivered after every steering message (upstream `"followUp"`).
    FollowUp,
}

/// Label a steering prompt renders under in the queued-messages block.
/// Verbatim upstream (`interactive-mode.ts:4373`).
///
/// Upstream has no `i18n` table for this block (unlike the startup header), so
/// the Rust port keeps the literal English labels rather than inventing a
/// translation pair the reference implementation does not have.
pub const PENDING_STEER_LABEL: &str = "Steering: ";
/// Label a follow-up prompt renders under (upstream `interactive-mode.ts:4378`).
pub const PENDING_FOLLOW_UP_LABEL: &str = "Follow-up: ";
/// Lead-in glyph of the queued-messages hint row (upstream `interactive-mode.ts:4382`).
pub const PENDING_HINT_LEAD: &str = "\u{21b3} ";
/// Hint copy that follows the `app.message.dequeue` chord (upstream
/// `interactive-mode.ts:4382`).
pub const PENDING_HINT_TEXT: &str = "to edit all queued messages";

/// Header that paints above an in-flight assistant message.
///
/// Upstream keeps the in-flight label in `app.workingMessage`, defaulting to
/// `"Working"` (`interactive-mode.ts:411,2144`), and an extension replaces it
/// with `ctx.ui.setWorkingMessage(message)`
/// (`interactive-mode.ts:2319-2324`). The Rust port keeps the same copy and
/// the glyph advances in lock-step with [`crate::components::loader::Spinner`]:
/// the App sets the current frame on the [`MessageView`] before each
/// [`MessageView::render_styled_lines_with_links`] call so the reader sees
/// the same animation as the busy spinner in the footer.
pub fn working_header_line(spinner_frame: char) -> Vec<StyledSpan> {
    working_header_line_with_label(spinner_frame, WORKING_LABEL)
}

/// [`working_header_line`] with an extension-supplied label
/// (`ctx.ui.setWorkingMessage`). Only the word between the glyph and the
/// trailing space changes; the styling matches the default row.
pub fn working_header_line_with_label(spinner_frame: char, label: &str) -> Vec<StyledSpan> {
    vec![StyledSpan::new(
        format!("{spinner_frame} {label} "),
        SpanStyle::fg(ThemeColor::Dim),
    )]
}

/// Phase 21 (C3.6) — tail line appended under a finalized assistant
/// block when the provider reported an abnormal `StopReason`.
///
/// Upstream paints a small status row directly under the body so the
/// reader can tell at a glance whether the turn ended cleanly or hit a
/// guard rail. The Rust port mirrors the same six arms:
///   - [`StopReason::Stop`] and [`StopReason::ToolUse`] are the "happy"
///     arms: the model ended its turn normally (text or a tool call),
///     so no tail is painted — this is what callers observe for >99% of
///     turns today.
///   - [`StopReason::MaxTokens`] is a red `⚠ max_tokens` warning so the
///     reader can immediately see why the response cut off.
///   - [`StopReason::Aborted`] is a dim `⏹ aborted` so the cancellation
///     is visible without looking like an error.
///   - [`StopReason::Error`] is a red `✗ error` — the provider reported
///     a generation failure.
///   - [`StopReason::Empty`] is a dim `(empty response)` — the model
///     finished its turn with no content, which usually means a routing
///     or configuration issue.
///
/// The glyph + label combination is fixed (no theme lookup) so the tail
/// is cheap to render and recognisable across themes. The colours follow
/// the upstream convention: red = bad, dim = informational.
pub fn stop_reason_tail_line(reason: StopReason) -> Vec<StyledSpan> {
    match reason {
        StopReason::Stop | StopReason::ToolUse => Vec::new(),
        StopReason::MaxTokens => vec![StyledSpan::new(
            "⚠ max_tokens",
            SpanStyle::fg(ThemeColor::Error).bold(),
        )],
        StopReason::Aborted => vec![StyledSpan::new("⏹ aborted", SpanStyle::fg(ThemeColor::Dim))],
        StopReason::Error => vec![StyledSpan::new("✗ error", SpanStyle::fg(ThemeColor::Error))],
        StopReason::Empty => vec![StyledSpan::new(
            "(empty response)",
            SpanStyle::fg(ThemeColor::Dim),
        )],
    }
}

/// Phase N3 — [`MessageItem::elapsed_ms`] footer line.
///
/// nanopi paints a `Took Xs` row at the end of every finished tool block
/// (`docs/NANOPI_VS_PI_RUST_GAP_ANALYSIS.md`, §2.4 / N3). The Rust port
/// mirrors that: when the driver measures a `Duration` and stamps it via
/// [`MessageItem::with_elapsed_ms`], the renderer appends one trailing
/// row so the reader can tell at a glance how long the call ran.
///
/// Formatting is upstream `formatToolDuration` (`render-utils.ts:118`):
///   * `<60s`    → `Took 0.2s` / `Took 12.4s` (one decimal).
///   * `<60min`  → `Took 4m 32s`.
///   * otherwise → `Took 1h 12m 5s`.
pub fn took_footer_line(elapsed_ms: u64) -> Vec<StyledSpan> {
    let text = if elapsed_ms < 60_000 {
        format!("Took {:.1}s", elapsed_ms as f64 / 1000.0)
    } else {
        let total_s = elapsed_ms / 1_000;
        let mins = total_s / 60;
        let secs = total_s % 60;
        if mins < 60 {
            format!("Took {mins}m {secs}s")
        } else {
            format!("Took {}h {}m {secs}s", mins / 60, mins % 60)
        }
    };
    vec![StyledSpan::new(
        text,
        SpanStyle::fg(ThemeColor::Dim).italic(),
    )]
}

/// Phase 21 (C3.6) — [`MessageView::item_lines`] call site for the
/// stop-reason tail.
///
/// Appends at most one [`StyledLine`] to `out`: a single row that
/// combines the assistant-message prefix (`"  "`, the same column the
/// body uses so the tail aligns with the bullet) with the spans
/// returned by [`stop_reason_tail_line`]. Skips silently when:
///   - the role is not Assistant (only assistant blocks carry a stop
///     reason — tool / user / notice blocks have their own status row);
///   - the item is still streaming (the `working_header_line` already
///     tells the reader the turn is in flight, and a stop reason is not
///     yet known);
///   - the stop reason resolves to an empty tail ([`StopReason::Stop`]
///     / [`StopReason::ToolUse`] — the two "happy" arms).
///
/// Keeping this in a dedicated helper means the markdown path and the
/// plain-text path share the exact same tail semantics, and a future
/// change (e.g. an icon glyph swap) lands in one place.
fn append_stop_reason_tail(
    out: &mut Vec<StyledLine>,
    item: &MessageItem,
    prefix: &str,
    prefix_style: SpanStyle,
) {
    if item.role != Role::Assistant || item.streaming {
        return;
    }
    let Some(reason) = item.stop_reason else {
        return;
    };
    let tail_spans = stop_reason_tail_line(reason);
    if tail_spans.is_empty() {
        return;
    }
    let mut line: StyledLine = Vec::new();
    if !prefix.is_empty() {
        line.push(StyledSpan::new(prefix.to_string(), prefix_style));
    }
    line.extend(tail_spans);
    out.push(line);
}

/// Phase 12 — render one CustomMessage item (branch summary, compaction
/// summary, or skill invocation).
///
/// The shape mirrors upstream `custom-message.ts:48-58`:
/// `<bold [kind]> <name>` on the first row, then a body. The body is the
/// raw `text` field of [`MessageItem`]; the embedder passes either a
/// multi-line markdown blob or a one-line token count.
///
/// The rows are wrapped to `text_width` columns, prefixed with the same
/// empty string the other custom-message blocks use (the `Box(paddingX, 1, …)`
/// wrapper is the chrome), and have the `CustomMessageText` colour slot
/// applied through [`BoxLayout::with_bg`] at the call site. The label's
/// `[kind]` token is bold so the reader can spot the family of the block
/// in the transcript.
pub(crate) fn custom_message_lines(item: &MessageItem, text_width: usize) -> Vec<StyledLine> {
    let (label, _name) = match item.role {
        Role::BranchSummary => ("[branch]", ""),
        Role::CompactionSummary => ("[compaction]", ""),
        Role::SkillInvocation => ("[skill]", ""),
        _ => return Vec::new(),
    };
    let mut lines: Vec<StyledLine> = Vec::new();
    let mut header = StyledLine::new();
    header.push(StyledSpan::new(
        format!("{label} "),
        SpanStyle::fg(ThemeColor::CustomMessageLabel).bold(),
    ));
    lines.push(header);
    for raw in item.text.lines() {
        let wrapped = wrap_text_columns(raw, text_width);
        for (idx, segment) in wrapped.iter().enumerate() {
            let mut row = StyledLine::new();
            if idx == 0 && raw.is_empty() {
                row.push(StyledSpan::new(String::new(), SpanStyle::PLAIN));
            } else {
                row.push(StyledSpan::new(
                    segment.clone(),
                    SpanStyle::fg(ThemeColor::CustomMessageText),
                ));
            }
            lines.push(row);
        }
        if wrapped.is_empty() {
            // Preserve a blank line for empty source lines so consecutive
            // `\n`s stay as consecutive blank rows.
            lines.push(StyledLine::new());
        }
    }
    if lines.len() == 1 {
        // Empty body — at least one content row so the bg slot has a row
        // to paint, otherwise the slot disappears and the reader sees
        // nothing.
        lines.push(StyledLine::new());
    }
    lines
}

/// Greedy width-aware wrap that splits on whitespace boundaries when
/// possible. Used by [`custom_message_lines`] so branch / compaction bodies
/// fit the viewport exactly like upstream's `wordWrapLine`.
fn wrap_text_columns(text: &str, max: usize) -> Vec<String> {
    if max == 0 || text.is_empty() {
        return vec![text.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_cols = 0usize;
    for word in text.split_whitespace() {
        let word_cols = columns(word);
        // Single word longer than the budget — hard-cut.
        if word_cols > max {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            let mut remaining = word;
            while columns(remaining) > max {
                let (prefix, _) = crate::utils::width::prefix_columns(remaining, max);
                out.push(prefix.to_string());
                remaining = &remaining[prefix.len()..];
            }
            current.push_str(remaining);
            current_cols = columns(remaining);
            continue;
        }
        let sep = if current.is_empty() { 0 } else { 1 };
        if current_cols + sep + word_cols > max {
            out.push(std::mem::take(&mut current));
            current.push_str(word);
            current_cols = word_cols;
        } else {
            if sep > 0 {
                current.push(' ');
                current_cols += 1;
            }
            current.push_str(word);
            current_cols += word_cols;
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Everything about the *view* — as opposed to the item — that decides how an
/// item lays out. Compared before a cached layout is reused, so a theme swap
/// or a fold-state change can never serve lines painted under the old rules.
///
/// The three animation fields are here even though only a streaming item
/// reads them: an item that is streaming is never served from *its* cache
/// (see [`ItemLines`]), but that only helps if the frame around it is rebuilt.
/// During a turn the spinner advances on the same beat the streaming text
/// grows, so this costs nothing that was not already being paid; when the
/// turn ends the spinner resets and stops moving, so an idle session does not
/// invalidate anything.
#[derive(Debug, Clone, PartialEq)]
struct ViewKnobs {
    markdown: bool,
    hide_thinking: bool,
    hidden_thinking_label: Option<String>,
    tools_expanded: bool,
    tool_preview_lines: usize,
    spinner_frame: char,
    working_message: Option<String>,
    working_visible: bool,
    output_pad: u16,
}

/// One item's layout at one width, kept between frames.
///
/// An entry is reused while nothing has touched its item since the frame it
/// was built in (see [`MessageView::touch`]); the check is two integer
/// compares, never a walk over the item.
#[derive(Debug)]
struct ItemLines {
    text_width: usize,
    hyperlinks: bool,
    lines: Arc<Vec<StyledLine>>,
}

/// The whole log laid out at one `(width, hyperlinks)` pair.
///
/// Per item it keeps an `Arc` to that item's lines, so rebuilding the frame
/// after a streaming delta is a pointer copy for every item that did not
/// change — which is all of them except the one being streamed into.
#[derive(Debug)]
struct ViewLayout {
    /// Per item, in log order.
    items: Vec<Arc<Vec<StyledLine>>>,
    /// `(start, end)` line range of every item, exclusive end — the same
    /// ranges [`MessageView::item_line_ranges`] has always returned.
    ranges: Vec<(usize, usize)>,
    /// Lines the items actually contribute. `0` both for an empty log and
    /// for a log of empty blocks (a self-owned tool shell whose renderer has
    /// not answered yet), which is the case the blank row below exists for.
    laid_out: usize,
    /// Total rendered lines. A log that lays out nothing still counts as one
    /// blank row, which is what the line-oriented API has always reported.
    total: usize,
}

/// Why a slot may keep an item's lines: the item was last changed at or
/// before the revision the slot was built at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Touched {
    /// One item, by index.
    One(usize),
    /// Every item (`clear`, a global fold toggle, a theme swap).
    All,
}

impl ViewLayout {
    /// Lines `[start, end)` of the log, cloning only what it returns.
    ///
    /// This is what keeps a frame O(viewport) instead of O(transcript): the
    /// per-item layout already happened, so painting walks the ranges and
    /// copies just the rows that will be drawn.
    fn slice(&self, start: usize, end: usize) -> Vec<StyledLine> {
        if self.laid_out == 0 {
            // A log that lays out nothing is one blank row (see `total`).
            return if start == 0 && end > 0 {
                vec![Vec::new()]
            } else {
                Vec::new()
            };
        }
        let start = start.min(self.laid_out);
        let end = end.min(self.laid_out);
        if start >= end {
            return Vec::new();
        }
        let mut out: Vec<StyledLine> = Vec::with_capacity(end - start);
        for (index, (from, to)) in self.ranges.iter().enumerate() {
            if *to <= start {
                continue;
            }
            if *from >= end {
                break;
            }
            let lo = start.max(*from) - *from;
            let hi = end.min(*to) - *from;
            out.extend(self.items[index][lo..hi].iter().cloned());
        }
        out
    }

    /// Every line of the log.
    fn all_lines(&self) -> Vec<StyledLine> {
        self.slice(0, self.total)
    }
}

/// The log laid out at one width: the frame plus the per-item layouts it was
/// built from.
#[derive(Debug)]
struct WidthSlot {
    width: u16,
    hyperlinks: bool,
    knobs: ViewKnobs,
    /// [`MessageView::items_rev`] as of the last build.
    built_at_rev: u64,
    /// Per-item layouts at this width, aligned with the item list by index.
    items: Vec<ItemLines>,
    frame: Option<Arc<ViewLayout>>,
}

/// The per-width caches.
///
/// The App asks for the log's line count at the full viewport width (to
/// decide whether the scrollbar column is reserved) and then paints at one
/// column less — two widths per frame, every frame. A single cached frame
/// would thrash between them; separate slots let each width keep its work.
/// Four is comfortably above the two the App uses (the extras come from
/// one-off exports), and eviction frees the slots a dead width was holding.
#[derive(Debug, Default)]
struct LayoutCache {
    slots: Vec<WidthSlot>,
}

/// Width slots kept at once. Two are live on every App frame; the cap only
/// bounds the memory a dead width keeps around.
const LAYOUT_SLOT_CAP: usize = 4;

/// Conversation log rendered by the TUI. Holds an ordered list of
/// [`MessageItem`] entries and supports incremental updates so the
/// TUI redraws only the tail while the assistant streams.
#[derive(Debug)]
pub struct MessageView {
    items: Vec<MessageItem>,
    /// In-flight tool calls, keyed by call id. See [`ToolStream`].
    tool_streams: HashMap<String, ToolStream>,
    /// Finished tool blocks, keyed by call id, holding the item index.
    ///
    /// Populated by [`MessageView::finish_tool_execution_with_lines`] so an
    /// asynchronous renderer (the extension `renderResult` path) can still
    /// find the row after the stream entry is retired. Bounded by
    /// [`MessageView::forget_finished_tool`], which the driver calls once the
    /// extension renderer has answered — without that this would keep every
    /// tool row of the session alive.
    finished_tools: HashMap<String, usize>,
    /// Scroll offset — lines from the bottom. `0` means pinned to the
    /// tail (latest message visible).
    scroll_from_bottom: usize,
    /// True once the reader scrolled away from the tail. While detached,
    /// appended items and streaming deltas must not move the viewport —
    /// otherwise scrolling back to read earlier output would be
    /// impossible during a long turn. Upstream calls this
    /// "follow the tail" and flips it in `alt-screen` scroll handling
    /// (`packages/tui/src/keybindings.ts:160-165`).
    detached: bool,
    /// Width of the most recent [`MessageView::render_styled_lines`] call.
    /// Together with `last_render_lines` it lets an append work out how many
    /// lines it added, so a detached viewport can stay anchored to the text
    /// the reader is looking at.
    last_render_width: AtomicU16,
    /// Line count of the most recent render (`0` before the first one).
    last_render_lines: AtomicUsize,
    /// When true, assistant bodies are rendered through
    /// [`crate::components::markdown::render_markdown`] instead of the plain-text
    /// path. Off by default so existing callers and snapshots keep their
    /// byte-identical output.
    markdown: bool,
    /// When true, markdown link labels render as OSC 8 hyperlinks and drop
    /// the inline `(url)` suffix. Off by default; the driver turns it on from
    /// [`crate::terminal::capabilities::hyperlinks_supported`] via
    /// `AppConfig::hyperlinks`.
    hyperlinks: bool,
    /// Optional Mermaid renderer. When set, ```mermaid fences in assistant
    /// bodies route through [`crate::components::markdown::render_markdown_with_mermaid`]
    /// (P2-7). `None` keeps the legacy code-block rendering so existing
    /// callers and snapshots stay byte-identical.
    ///
    /// `pi-tui` does not depend on `pi-extensions`; the driver injects an
    /// `Arc<dyn MermaidRenderer>` at construction time. The renderer is
    /// always called from the render thread, so no further synchronisation
    /// is required — the trait is `Send + Sync`.
    mermaid: Option<Arc<dyn MermaidRenderer>>,
    /// The extension markdown transformer chain, bridged to the JS host by
    /// the driver (`pi.registerMarkdownTransformer`). `None` — the shape of
    /// every session without a registering extension — costs one `Option`
    /// check per assistant body; `Some` runs before the markdown renderer
    /// sees the text, which is where upstream puts the chain
    /// (`markdown-transform.ts:3-11`).
    ///
    /// Like the Mermaid renderer this is an `Arc` with no meaningful
    /// equality, so [`MessageView::set_markdown_transformer`] drops the
    /// cached layouts instead of leaving the frame to compare it.
    markdown_transformer: Option<Arc<dyn MarkdownTransformer>>,
    /// Cached theme palette, refreshed whenever the App calls
    /// [`MessageView::set_theme`]. Mermaid rendering is theme-aware, so we
    /// need the live palette at render time, not a snapshot taken at
    /// injection. Stored as `Arc` to keep cloning cheap across the render
    /// loop.
    theme: Option<Arc<Theme>>,
    /// When true, an assistant item's thinking text is collapsed to a single
    /// [`HIDDEN_THINKING_LABEL`] line instead of being shown. False by
    /// default, matching upstream's `hideThinkingBlock`
    /// (`packages/coding-agent/src/core/settings-manager.ts:962`), so reasoning
    /// is visible unless the reader hides it with `app.thinking.toggle`.
    hide_thinking: bool,
    /// Prompts the user submitted while a turn was in flight, waiting to be
    /// delivered once it ends. Upstream keeps two queues
    /// (`session.getSteeringMessages()` / `getFollowUpMessages()`) and shows
    /// them in a container above the editor
    /// (`updatePendingMessagesDisplay`, `interactive-mode.ts:4366-4385`); the
    /// port renders the same block through [`MessageView::pending_lines`] and
    /// `App::paint_pending_block`.
    pending_steering: Vec<String>,
    /// See [`MessageView::pending_steering`].
    pending_follow_up: Vec<String>,
    /// Whether tool blocks render expanded. False by default: a tool result
    /// can be thousands of lines, so the collapsed preview is the safe first
    /// impression. Toggled by `app.tools.expand` (Ctrl+O).
    tools_expanded: bool,
    /// `outputPad` setting: `0` renders messages flush (no role prefix, full
    /// width); any other value keeps the default one-column-per-side chrome.
    output_pad: u16,
    /// Lines a collapsed tool block previews. See [`TOOL_PREVIEW_LINES`].
    tool_preview_lines: usize,
    /// The current frame of the busy spinner, painted as the first glyph of
    /// the in-flight assistant header. The App sets this before each render
    /// so the reader sees the same animation as the footer's busy spinner.
    /// Defaults to [`SPINNER_FRAMES[0]`] so pre-render snapshots stay stable.
    spinner_frame: char,
    /// Override for the word after the spinner glyph in the in-flight
    /// assistant header. `None` renders upstream's default `Working`
    /// (`assistant-message.ts`'s `workingLabel`); an extension sets it with
    /// `ctx.ui.setWorkingMessage(...)`.
    working_message: Option<String>,
    /// Whether the in-flight assistant header renders at all.
    /// `ctx.ui.setWorkingVisible(false)` hides it *without* reserving a
    /// row, so the transcript closes up by one line — upstream's
    /// `app.isWorkingVisible` (`interactive-mode.ts:2326-2330`).
    working_visible: bool,
    /// Override for the collapsed-thinking line. `None` follows
    /// [`HIDDEN_THINKING_LABEL`]; an extension sets it with
    /// `ctx.ui.setHiddenThinkingLabel(...)`.
    hidden_thinking_label: Option<String>,
    /// Bumped by every mutation that can change what an item lays out to.
    /// The layout cache compares it against the revision each width slot was
    /// built at. See [`MessageView::touch`].
    items_rev: AtomicU64,
    /// For each item, the [`MessageView::items_rev`] value right after the
    /// mutation that last touched it. A slot may reuse an item's cached lines
    /// when this is at or below the revision the slot was built at — an
    /// O(1) check that stands in for what would otherwise be a walk over the
    /// item's text for every item, every frame.
    changed_rev: Vec<u64>,
    /// The [`MessageView::items_rev`] of the last mutation that touched every
    /// item at once.
    all_changed_rev: u64,
    /// The per-width layouts and the frames built from them.
    ///
    /// Behind a `Mutex` rather than a `RefCell` so the view keeps its `Send`
    /// and `Sync`: a TUI widget has no business deciding an embedder cannot
    /// move it between threads. The lock is taken once per layout query — a
    /// handful of nanoseconds — and never held while an item is rendered.
    layout_cache: Mutex<LayoutCache>,
    /// Kitty image ids whose anchor the last themed paint put on screen.
    ///
    /// A kitty placement outlives the text cells under it, so an image that
    /// scrolls out of the viewport (or is cleared) stays visible until it is
    /// deleted. The next paint compares and sends `a=d,d=i` for every id that
    /// vanished (see [`MessageView::render_to_buffer_impl`]).
    painted_kitty_ids: Mutex<Vec<u32>>,
}

impl Default for MessageView {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            tool_streams: HashMap::new(),
            finished_tools: HashMap::new(),
            scroll_from_bottom: 0,
            detached: false,
            last_render_width: AtomicU16::new(0),
            last_render_lines: AtomicUsize::new(0),
            markdown: false,
            hyperlinks: false,
            hide_thinking: false,
            mermaid: None,
            markdown_transformer: None,
            theme: None,
            pending_steering: Vec::new(),
            pending_follow_up: Vec::new(),
            tools_expanded: false,
            output_pad: 1,
            tool_preview_lines: TOOL_PREVIEW_LINES,
            spinner_frame: crate::components::loader::SPINNER_FRAMES[0],
            working_message: None,
            working_visible: true,
            hidden_thinking_label: None,
            items_rev: AtomicU64::new(0),
            changed_rev: Vec::new(),
            all_changed_rev: 0,
            layout_cache: Mutex::new(LayoutCache::default()),
            painted_kitty_ids: Mutex::new(Vec::new()),
        }
    }
}

impl Clone for MessageView {
    fn clone(&self) -> Self {
        Self {
            items: self.items.clone(),
            tool_streams: self.tool_streams.clone(),
            finished_tools: self.finished_tools.clone(),
            scroll_from_bottom: self.scroll_from_bottom,
            detached: self.detached,
            last_render_width: AtomicU16::new(self.last_render_width.load(Ordering::Relaxed)),
            last_render_lines: AtomicUsize::new(self.last_render_lines.load(Ordering::Relaxed)),
            markdown: self.markdown,
            hyperlinks: self.hyperlinks,
            hide_thinking: self.hide_thinking,
            mermaid: self.mermaid.clone(),
            markdown_transformer: self.markdown_transformer.clone(),
            theme: self.theme.clone(),
            pending_steering: self.pending_steering.clone(),
            pending_follow_up: self.pending_follow_up.clone(),
            tools_expanded: self.tools_expanded,
            output_pad: self.output_pad,
            tool_preview_lines: self.tool_preview_lines,
            spinner_frame: self.spinner_frame,
            working_message: self.working_message.clone(),
            working_visible: self.working_visible,
            hidden_thinking_label: self.hidden_thinking_label.clone(),
            // A clone shares the items but not what has been laid out for
            // them: the copy starts with an empty cache, which is always
            // correct and costs one rebuild.
            items_rev: AtomicU64::new(self.items_rev.load(Ordering::Relaxed)),
            changed_rev: self.changed_rev.clone(),
            all_changed_rev: self.all_changed_rev,
            layout_cache: Mutex::new(LayoutCache::default()),
            painted_kitty_ids: Mutex::new(Vec::new()),
        }
    }
}

impl MessageView {
    /// Construct an empty view.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enable/disable markdown rendering for assistant bodies (builder form).
    pub fn with_markdown(mut self, enabled: bool) -> Self {
        self.markdown = enabled;
        self
    }

    /// Whether assistant bodies are rendered as markdown.
    pub fn markdown(&self) -> bool {
        self.markdown
    }

    /// Enable/disable markdown rendering for assistant bodies in place.
    pub fn set_markdown(&mut self, enabled: bool) {
        self.markdown = enabled;
    }

    /// Enable/disable OSC 8 hyperlinks for markdown links (builder form).
    pub fn with_hyperlinks(mut self, enabled: bool) -> Self {
        self.hyperlinks = enabled;
        self
    }

    /// Whether markdown links render as OSC 8 hyperlinks.
    pub fn hyperlinks(&self) -> bool {
        self.hyperlinks
    }

    /// Enable/disable OSC 8 hyperlinks in place.
    pub fn set_hyperlinks(&mut self, enabled: bool) {
        self.hyperlinks = enabled;
    }

    /// Inject a Mermaid renderer (P2-7). Pass `None` to revert to the
    /// plain code-block rendering for ```mermaid fences. Builder form.
    pub fn with_mermaid(mut self, renderer: Option<Arc<dyn MermaidRenderer>>) -> Self {
        self.mermaid = renderer;
        self.invalidate_layout();
        self
    }

    /// Inject a Mermaid renderer in place. See [`Self::with_mermaid`].
    pub fn set_mermaid(&mut self, renderer: Option<Arc<dyn MermaidRenderer>>) {
        self.mermaid = renderer;
        // Mermaid fences lay out inside the item, so every cached item was
        // built under the old renderer. The cache compares view knobs by
        // value; the renderer is an `Arc` with no meaningful equality, so it
        // says so here instead.
        self.invalidate_layout();
    }

    /// Builder form of [`Self::set_markdown_transformer`].
    pub fn with_markdown_transformer(
        mut self,
        transformer: Option<Arc<dyn MarkdownTransformer>>,
    ) -> Self {
        self.markdown_transformer = transformer;
        self
    }

    /// Inject the extension markdown transformer chain in place.
    ///
    /// Bodies lay out through the chain before the markdown renderer sees
    /// them, so every cached item was built under the old transformer —
    /// same reasoning as [`Self::set_mermaid`], same invalidation.
    pub fn set_markdown_transformer(&mut self, transformer: Option<Arc<dyn MarkdownTransformer>>) {
        self.markdown_transformer = transformer;
        self.invalidate_layout();
    }

    /// Refresh the cached theme palette (P2-7). The renderer is theme-aware
    /// so the App pushes the live palette on every theme change, including
    /// hot-reload (批次 2). `None` reverts to the default dark palette.
    pub fn set_theme(&mut self, theme: Option<Arc<Theme>>) {
        self.theme = theme;
        // Mermaid fences route through the palette (see `set_mermaid`).
        self.invalidate_layout();
    }

    /// Builder form of [`Self::set_theme`].
    pub fn with_theme(mut self, theme: Option<Arc<Theme>>) -> Self {
        self.theme = theme;
        self.invalidate_layout();
        self
    }

    /// Whether assistant thinking blocks are collapsed (builder form).
    pub fn with_hide_thinking(mut self, hidden: bool) -> Self {
        self.hide_thinking = hidden;
        self
    }

    /// Whether assistant thinking blocks are collapsed.
    pub fn hide_thinking(&self) -> bool {
        self.hide_thinking
    }

    /// Whether assistant thinking blocks are shown. The inverse of
    /// [`MessageView::hide_thinking`], matching the upstream boolean
    /// (`hideThinkingBlock = false` means "visible").
    pub fn thinking_visible(&self) -> bool {
        !self.hide_thinking
    }

    /// Collapse or show assistant thinking blocks in place. Takes effect on
    /// the next render; the transcript items themselves are untouched, so the
    /// text survives a collapse / expand round trip.
    pub fn set_hide_thinking(&mut self, hidden: bool) {
        self.hide_thinking = hidden;
    }

    /// Show or collapse assistant thinking blocks in place.
    pub fn set_thinking_visible(&mut self, visible: bool) {
        self.hide_thinking = !visible;
    }

    /// Update the busy spinner frame used by the in-flight assistant header.
    /// The App calls this from [`App::render_to_buffer`] right after
    /// [`App::tick_busy_feedback`] advances the cursor, so the working
    /// header always carries the same glyph as the footer's busy indicator.
    pub fn set_spinner_frame(&mut self, frame: char) {
        self.spinner_frame = frame;
    }

    /// The busy spinner frame this view will paint into the working header.
    pub fn spinner_frame(&self) -> char {
        self.spinner_frame
    }

    /// The word after the spinner glyph in the in-flight assistant header,
    /// or `None` while the upstream default [`WORKING_LABEL`] applies.
    pub fn working_message(&self) -> Option<&str> {
        self.working_message.as_deref()
    }

    /// Replace the in-flight header's label
    /// (`ctx.ui.setWorkingMessage(message)`). `None` restores the upstream
    /// default, matching upstream's `workingMessage = undefined`
    /// (`interactive-mode.ts:2434`).
    pub fn set_working_message(&mut self, message: Option<String>) {
        self.working_message = message;
    }

    /// Builder form of [`MessageView::set_working_message`].
    pub fn with_working_message(mut self, message: Option<String>) -> Self {
        self.working_message = message;
        self
    }

    /// Whether the in-flight assistant header renders at all.
    pub fn working_visible(&self) -> bool {
        self.working_visible
    }

    /// Show or hide the in-flight header
    /// (`ctx.ui.setWorkingVisible(visible)`). Hiding does not blank the row —
    /// it is dropped, so the transcript closes up by one line exactly as
    /// upstream's `clearStatusIndicator("working")` does
    /// (`interactive-mode.ts:2151-2161`).
    pub fn set_working_visible(&mut self, visible: bool) {
        self.working_visible = visible;
    }

    /// The collapsed-thinking label, or `None` while the upstream default
    /// [`HIDDEN_THINKING_LABEL`] applies.
    pub fn hidden_thinking_label(&self) -> Option<&str> {
        self.hidden_thinking_label.as_deref()
    }

    /// Replace the collapsed-thinking label
    /// (`ctx.ui.setHiddenThinkingLabel(label)`). `None` restores
    /// [`HIDDEN_THINKING_LABEL`], matching upstream's
    /// `label ?? defaultHiddenThinkingLabel`
    /// (`interactive-mode.ts:2173`).
    pub fn set_hidden_thinking_label(&mut self, label: Option<String>) {
        self.hidden_thinking_label = label;
    }

    /// Whether tool blocks render expanded (builder form).
    pub fn with_tools_expanded(mut self, expanded: bool) -> Self {
        self.tools_expanded = expanded;
        self
    }

    /// Whether tool blocks render expanded when they carry no per-block
    /// override.
    pub fn tools_expanded(&self) -> bool {
        self.tools_expanded
    }

    /// Set the global expand state in place. Does not touch per-block
    /// overrides; use [`MessageView::toggle_tools_expanded`] for the chord so
    /// one press really toggles every block.
    pub fn set_tools_expanded(&mut self, expanded: bool) {
        self.tools_expanded = expanded;
    }

    /// Apply the `outputPad` setting (TS `getOutputPad`: `0` stays `0`,
    /// everything else is `1`). `0` drops the role prefix and the two-column
    /// chrome so messages use the full width. The layout cache compares the
    /// knob, so the next frame re-wraps.
    pub fn set_output_pad(&mut self, pad: u16) {
        self.output_pad = u16::from(pad != 0);
    }

    /// The effective `outputPad` (`0` or `1`).
    pub fn output_pad(&self) -> u16 {
        self.output_pad
    }

    /// Flip the global expand state and clear every per-block override.
    ///
    /// Clearing is what makes the chord "toggle all blocks" rather than
    /// "toggle the default for blocks nobody clicked": after it, every block
    /// follows the new global value. Returns the new global state so the
    /// driver can echo it in the status bar, matching upstream's
    /// `setToolsExpanded`.
    pub fn toggle_tools_expanded(&mut self) -> bool {
        self.tools_expanded = !self.tools_expanded;
        for item in &mut self.items {
            item.tool_expanded = None;
        }
        self.touch(Touched::All);
        self.tools_expanded
    }

    /// Lines a collapsed tool block previews (builder form).
    pub fn with_tool_preview_lines(mut self, lines: usize) -> Self {
        self.tool_preview_lines = lines;
        self
    }

    /// Lines a collapsed tool block previews.
    pub fn tool_preview_lines(&self) -> usize {
        self.tool_preview_lines
    }

    /// Set the collapsed preview height in place.
    pub fn set_tool_preview_lines(&mut self, lines: usize) {
        self.tool_preview_lines = lines;
    }

    /// Flip one tool block's expand state, taking the current effective state
    /// as the starting point.
    ///
    /// Returns the block's new state, or `None` when `index` is not a tool
    /// block (an out-of-range index, a user/assistant message). This is the
    /// mouse-click path: a click toggles the block under the pointer and
    /// leaves every other block alone.
    pub fn toggle_tool_at(&mut self, index: usize) -> Option<bool> {
        let global = self.tools_expanded;
        let item = self.items.get_mut(index)?;
        if item.role != Role::Tool {
            return None;
        }
        let next = !item.tool_expanded.unwrap_or(global);
        item.tool_expanded = Some(next);
        self.touch(Touched::One(index));
        Some(next)
    }

    /// Index of the item whose rendered block covers `line` at `width`.
    ///
    /// Uses the exact line accounting of the renderer, so the hit test and
    /// the painted transcript cannot disagree. Used by the App's mouse
    /// handling to find the tool block under a click.
    pub fn item_index_at_line(&self, line: usize, width: u16) -> Option<usize> {
        self.item_line_ranges(width)
            .iter()
            .position(|(start, end)| line >= *start && line < *end)
    }

    /// Number of items in the log.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// True when the log has no items.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Borrow the items.
    pub fn items(&self) -> &[MessageItem] {
        &self.items
    }

    /// Append a finalized message to the log.
    pub fn push(&mut self, item: MessageItem) {
        self.items.push(item);
        self.touch_last();
        self.repin_if_following();
    }

    /// Replace the last message in the log with `item`. Useful when a
    /// driver mutates the most recent item in place (e.g. flipping a
    /// tool call from `Pending` to `Success` / `Error`).
    ///
    /// Panics if the log is empty — callers should check `is_empty()`
    /// first, or seed the log with a sentinel item.
    pub fn replace_last(&mut self, item: MessageItem) {
        let idx = self.items.len() - 1;
        self.items[idx] = item;
        self.touch(Touched::One(idx));
        self.repin_if_following();
    }

    /// Drop every item from the log. `/clear` uses this.
    pub fn clear(&mut self) {
        self.items.clear();
        self.tool_streams.clear();
        self.finished_tools.clear();
        self.scroll_from_bottom = 0;
        self.detached = false;
        self.pending_steering.clear();
        self.pending_follow_up.clear();
        self.touch(Touched::All);
    }

    /// Queue a prompt the user submitted while a turn was in flight.
    /// Nothing is ever dropped: the text is rendered as a dim
    /// `Steering:` / `Follow-up:` line until the driver delivers it.
    pub fn push_pending(&mut self, kind: PendingMessageKind, text: impl Into<String>) {
        match kind {
            PendingMessageKind::Steer => self.pending_steering.push(text.into()),
            PendingMessageKind::FollowUp => self.pending_follow_up.push(text.into()),
        }
        self.repin_if_following();
    }

    /// Number of queued (not yet delivered) prompts.
    pub fn pending_len(&self) -> usize {
        self.pending_steering.len() + self.pending_follow_up.len()
    }

    /// True when no prompt is queued.
    pub fn pending_is_empty(&self) -> bool {
        self.pending_len() == 0
    }

    /// Queued prompts in delivery order: every steering message first
    /// (FIFO), then every follow-up (FIFO). Upstream builds the same order
    /// when it restores the queues to the editor
    /// (`[...steering, ...followUp]`).
    pub fn pending(&self) -> Vec<(PendingMessageKind, &str)> {
        self.pending_steering
            .iter()
            .map(|text| (PendingMessageKind::Steer, text.as_str()))
            .chain(
                self.pending_follow_up
                    .iter()
                    .map(|text| (PendingMessageKind::FollowUp, text.as_str())),
            )
            .collect()
    }

    /// Rows the queued-messages block occupies for the current queues: the
    /// blank spacer row upstream inserts, one row per queued prompt, and the
    /// `… to edit all queued messages` hint row. Zero when nothing is queued,
    /// so a host with an empty queue keeps the frame geometry it had before
    /// LUM-1469.
    ///
    /// Upstream builds the same shape in `updatePendingMessagesDisplay`
    /// (`interactive-mode.ts:4366-4385`: `Spacer(1)`, one `TruncatedText` per
    /// steering prompt, same for follow-ups, then the hint).
    pub fn pending_block_rows(&self) -> u16 {
        if self.pending_is_empty() {
            0
        } else {
            u16::try_from(self.pending_len() + 2).unwrap_or(u16::MAX)
        }
    }

    /// Upstream's queued-messages block, as styled lines: a blank spacer, one
    /// line per queued prompt (`Steering: …` then `Follow-up: …`, the same
    /// delivery order as [`MessageView::pending`]), then the
    /// `↳ <chord> to edit all queued messages` hint.
    ///
    /// Every line is dim and **one row tall**: upstream renders each entry
    /// through `TruncatedText(text, 1, 0)`, which keeps only the text before
    /// the first newline and clips the rest to the available width. The clip
    /// mark is added by the painter
    /// ([`crate::utils::styled::write_styled_line_ellipsized`]), so a queued draft
    /// that does not fit is marked rather than silently cut (LUM-1412).
    ///
    /// `dequeue_chord` is the resolved `app.message.dequeue` display text; an
    /// empty string means the reader unbound the chord, and the hint then
    /// drops the dead chord instead of advertising it.
    pub fn pending_lines(&self, dequeue_chord: &str) -> Vec<StyledLine> {
        if self.pending_is_empty() {
            return Vec::new();
        }
        let dim = SpanStyle::fg(ThemeColor::Dim);
        let mut lines: Vec<StyledLine> = Vec::with_capacity(self.pending_len() + 2);
        // Upstream's `Spacer(1)`: one blank row separates the block from the
        // transcript tail.
        lines.push(Vec::new());
        for (kind, text) in self.pending() {
            let label = match kind {
                PendingMessageKind::Steer => PENDING_STEER_LABEL,
                PendingMessageKind::FollowUp => PENDING_FOLLOW_UP_LABEL,
            };
            let mut line = String::with_capacity(label.len() + text.len());
            line.push_str(label);
            line.push_str(text.split('\n').next().unwrap_or(""));
            lines.push(vec![StyledSpan::new(line, dim)]);
        }
        let hint = if dequeue_chord.is_empty() {
            format!("{PENDING_HINT_LEAD}{PENDING_HINT_TEXT}")
        } else {
            format!("{PENDING_HINT_LEAD}{dequeue_chord} {PENDING_HINT_TEXT}")
        };
        lines.push(vec![StyledSpan::new(hint, dim)]);
        lines
    }

    /// Remove and return the next queued prompt, steering before follow-up.
    pub fn take_next_pending(&mut self) -> Option<String> {
        let next = if !self.pending_steering.is_empty() {
            Some(self.pending_steering.remove(0))
        } else if !self.pending_follow_up.is_empty() {
            Some(self.pending_follow_up.remove(0))
        } else {
            None
        };
        if next.is_some() {
            self.repin_if_following();
        }
        next
    }

    /// Remove the first queued prompt whose text is `text` (steering first,
    /// then follow-up). Returns whether a row was removed.
    ///
    /// Used when the agent loop drains a prompt the App handed to its live
    /// queues: the row leaves the queued block as the prompt enters the
    /// transcript.
    pub fn remove_pending_text(&mut self, text: &str) -> bool {
        let removed = if let Some(index) = self.pending_steering.iter().position(|t| t == text) {
            self.pending_steering.remove(index);
            true
        } else if let Some(index) = self.pending_follow_up.iter().position(|t| t == text) {
            self.pending_follow_up.remove(index);
            true
        } else {
            false
        };
        if removed {
            self.repin_if_following();
        }
        removed
    }

    /// Remove and return every queued prompt in delivery order (steering
    /// then follow-up).
    pub fn take_all_pending(&mut self) -> Vec<(PendingMessageKind, String)> {
        let mut out: Vec<(PendingMessageKind, String)> = self
            .pending_steering
            .drain(..)
            .map(|text| (PendingMessageKind::Steer, text))
            .collect();
        out.extend(
            self.pending_follow_up
                .drain(..)
                .map(|text| (PendingMessageKind::FollowUp, text)),
        );
        if !out.is_empty() {
            self.repin_if_following();
        }
        out
    }

    /// Drop every queued prompt without delivering it.
    pub fn clear_pending(&mut self) {
        if self.pending_is_empty() {
            return;
        }
        self.pending_steering.clear();
        self.pending_follow_up.clear();
        self.repin_if_following();
    }

    /// Re-pin to the tail unless the reader scrolled away.
    ///
    /// A detached viewport measures its scroll offset from the tail, so an
    /// append would otherwise slide the visible text upwards by exactly the
    /// number of lines it added. Add that many lines back so the reader keeps
    /// looking at the same content while the turn streams on.
    fn repin_if_following(&mut self) {
        if !self.detached {
            self.scroll_from_bottom = 0;
            return;
        }
        let width = self.last_render_width.load(Ordering::Relaxed);
        let before = self.last_render_lines.load(Ordering::Relaxed);
        if before == 0 {
            // Nothing rendered yet, so there is no viewport to anchor.
            return;
        }
        let after = self.line_count(width);
        self.scroll_from_bottom = self
            .scroll_from_bottom
            .saturating_add(after.saturating_sub(before));
    }

    /// Append a text delta to the trailing assistant block. If the
    /// last item is not an in-flight assistant, a new streaming
    /// assistant block is created and the delta is appended to it.
    pub fn append_assistant_delta(&mut self, delta: &str) {
        match self.items.last_mut() {
            Some(item) if item.role == Role::Assistant && item.streaming => {
                item.text.push_str(delta);
            }
            _ => {
                let mut item = MessageItem::assistant_streaming();
                item.text.push_str(delta);
                self.items.push(item);
            }
        }
        self.touch_last();
        self.repin_if_following();
    }

    /// Append a thinking / reasoning delta to the trailing assistant block.
    ///
    /// Thinking arrives interleaved with text in the same assistant message
    /// (Anthropic's extended thinking, OpenAI reasoning deltas), so the delta
    /// joins the trailing in-flight assistant item when there is one and
    /// otherwise opens a fresh streaming item — the same rule
    /// [`MessageView::append_assistant_delta`] uses, which is what keeps the
    /// streamed order of thinking / text / thinking intact.
    pub fn append_thinking_delta(&mut self, delta: &str) {
        match self.items.last_mut() {
            Some(item) if item.role == Role::Assistant && item.streaming => {
                item.thinking.push_str(delta);
            }
            _ => {
                let mut item = MessageItem::assistant_streaming();
                item.thinking.push_str(delta);
                self.items.push(item);
            }
        }
        self.touch_last();
        self.repin_if_following();
    }

    /// Start a new streaming assistant block — used when the TUI sees
    /// a `MessageStart` event for a new turn.
    ///
    /// The model id is stashed on [`MessageItem::assistant_model`] for
    /// status-bar / overlay chips; the body itself stays empty, matching
    /// upstream — TS never prefixes an assistant block with `[model]`.
    pub fn begin_assistant_stream(&mut self, model: &str) {
        // A new assistant message starts a fresh tool-call batch. Any stream
        // still open here belongs to an aborted / never-executed call, so it
        // is dropped rather than leaking into the next message.
        self.tool_streams.clear();
        let mut item = MessageItem::assistant_streaming();
        item.assistant_model = Some(model.to_string());
        self.items.push(item);
        self.touch_last();
        self.repin_if_following();
    }

    /// Finalize the trailing streaming assistant block — converts the
    /// placeholder into a non-streaming assistant item. If the last
    /// item is not streaming, the call is a no-op.
    pub fn end_assistant_stream(&mut self) {
        // The streaming assistant block is not necessarily the last item:
        // a message that streams tool-call arguments opens its tool blocks
        // (`begin_tool_stream`) *after* the assistant block, before
        // `MessageEnd`. Checking only the tail left such a block streaming
        // forever, so its `▍` caret stayed painted after the turn ended.
        let Some(index) = self
            .items
            .iter()
            .rposition(|item| item.role == Role::Assistant && item.streaming)
        else {
            return;
        };
        self.items[index].streaming = false;
        self.touch(Touched::One(index));
    }

    /// Record the stop reason on the most recent assistant block.
    ///
    /// A turn that ends abnormally (`Aborted` / `MaxTokens` / `Error` /
    /// `Empty`) owes the reader a tail; the renderer appends it from
    /// [`MessageItem::stop_reason`]. Clean endings (`Stop` / `ToolUse`)
    /// produce an empty tail, so this is safe to call for every turn.
    pub fn set_last_assistant_stop_reason(&mut self, reason: StopReason) {
        if let Some(item) = self
            .items
            .iter_mut()
            .rev()
            .find(|item| item.role == Role::Assistant)
        {
            item.set_stop_reason(reason);
            self.touch(Touched::All);
        }
    }

    /// Append a tool execution block.
    pub fn push_tool(&mut self, name: &str, args: &str, result: &str, is_error: bool) {
        self.push(MessageItem::tool(format_tool(name, args, result, is_error)));
    }

    /// Append a tool execution block whose result body is `lines` (already
    /// styled by the driver's [`ToolBlockRenderer`]).
    ///
    /// Used by tests and by callers that render out of band; the live path is
    /// [`MessageView::finish_tool_execution_with_lines`].
    pub fn push_tool_styled(&mut self, text: impl Into<String>, lines: Vec<StyledLine>) {
        let mut item = MessageItem::tool(text);
        item.tool_lines = Some(lines);
        self.push(item);
    }

    /// [`MessageView::push_tool_styled`] with a separate, always-visible call
    /// header.
    pub fn push_tool_block(
        &mut self,
        text: impl Into<String>,
        header: Vec<StyledLine>,
        body: Vec<StyledLine>,
    ) {
        let mut item = MessageItem::tool(text);
        item.tool_header = Some(header);
        item.tool_lines = Some(body);
        self.push(item);
    }
    /// Start (or look up) the streamed tool-call block for `call_id`.
    ///
    /// The first `ToolCallDelta` for a call carries its provider id and name;
    /// later deltas carry only argument fragments, and the execution / result
    /// events are keyed by the same id. Routing all of them through this map
    /// is what keeps one call to one block, mirroring upstream's `pendingTools`
    /// (`packages/coding-agent/src/modes/interactive/interactive-mode.ts:430`).
    ///
    /// `name` is ignored when the block already exists (the first delta names
    /// it). Returns `true` when a new block was appended.
    pub fn begin_tool_stream(&mut self, call_id: &str, name: Option<&str>) -> bool {
        if self.tool_streams.contains_key(call_id) {
            // A provider may name the call on a later fragment; fill the
            // name in rather than opening a second block.
            let update = {
                let stream = self
                    .tool_streams
                    .get_mut(call_id)
                    .expect("contains_key checked above");
                if stream.name.is_empty() {
                    name.filter(|n| !n.is_empty()).map(|n| {
                        stream.name = n.to_string();
                        (
                            stream.index,
                            streaming_tool_text(&stream.name, &stream.args, stream.running),
                        )
                    })
                } else {
                    None
                }
            };
            if let Some((index, text)) = update {
                self.items[index].text = text;
                self.touch(Touched::One(index));
                self.repin_if_following();
            }
            return false;
        }
        let name = name.unwrap_or("").to_string();
        self.items
            .push(MessageItem::tool(streaming_tool_text(&name, "", false)));
        let index = self.items.len() - 1;
        self.tool_streams.insert(
            call_id.to_string(),
            ToolStream {
                index,
                name,
                args: String::new(),
                running: false,
            },
        );
        self.touch_last();
        self.repin_if_following();
        true
    }

    /// Append an argument fragment to an existing streamed tool call.
    ///
    /// Returns `false` when `call_id` is unknown, so the caller can decide
    /// whether to open the block first (upstream always has an id on every
    /// delta; this port's [`ToolCallDelta`](pi_agent_core::AgentEvent) only
    /// carries one on the first, so a stray fragment is dropped rather than
    /// creating an anonymous second block).
    pub fn append_tool_stream_args(&mut self, call_id: &str, delta: &str) -> bool {
        let Some(stream) = self.tool_streams.get_mut(call_id) else {
            return false;
        };
        stream.args.push_str(delta);
        let (index, name, args) = (stream.index, stream.name.clone(), stream.args.clone());
        self.items[index].text = streaming_tool_text(&name, &args, stream.running);
        self.touch(Touched::One(index));
        self.repin_if_following();
        true
    }

    /// Mark a streamed tool call as executing, creating the block when the
    /// provider never streamed deltas for it (upstream's
    /// `tool_execution_start` branch creates the component if missing,
    /// `interactive-mode.ts:3325-3345`).
    pub fn start_tool_execution(&mut self, call_id: &str, name: &str, args: &str) {
        match self.tool_streams.get_mut(call_id) {
            Some(stream) => {
                if stream.name.is_empty() && !name.is_empty() {
                    stream.name = name.to_string();
                }
                if stream.args.is_empty() && !args.is_empty() {
                    stream.args = args.to_string();
                }
                stream.running = true;
                let (index, name, args) = (stream.index, stream.name.clone(), stream.args.clone());
                self.items[index].text = streaming_tool_text(&name, &args, true);
            }
            None => {
                self.items
                    .push(MessageItem::tool(streaming_tool_text(name, args, true)));
                let index = self.items.len() - 1;
                self.tool_streams.insert(
                    call_id.to_string(),
                    ToolStream {
                        index,
                        name: name.to_string(),
                        args: args.to_string(),
                        running: true,
                    },
                );
            }
        }
        self.touch(Touched::All);
        self.repin_if_following();
    }

    /// Attach the driver's styled call header to an in-flight tool block.
    ///
    /// The extension renderer path cannot answer synchronously the way
    /// [`ToolBlockRenderer::begin_tool`] does: running a JS `renderCall`
    /// crosses into QuickJS, which only the driver's async loop can await. So
    /// the driver renders the call on a later tick and writes the header back
    /// through here while the block is still pending.
    ///
    /// Returns `false` when the call id is unknown — the block may already
    /// have finished (a very fast tool), in which case the result path owns
    /// the header and this write must not resurrect anything.
    pub fn attach_tool_header(&mut self, call_id: &str, header: Vec<StyledLine>) -> bool {
        let Some(stream) = self.tool_streams.get(call_id) else {
            return false;
        };
        let index = stream.index;
        self.items[index].tool_header = Some(header);
        self.touch(Touched::One(index));
        self.repin_if_following();
        true
    }

    /// Attach the driver's styled result body to a *finished* tool block.
    ///
    /// The counterpart of [`MessageView::attach_tool_header`] for the other
    /// half of a row: an extension `renderResult` runs in QuickJS, so it lands
    /// a tick or more after [`MessageView::finish_tool_execution_with_lines`]
    /// already painted the built-in body. The call id is looked up in the
    /// finished map rather than in `tool_streams`, because finishing retires
    /// the stream entry.
    ///
    /// Returns `false` for a call id that is neither in flight nor finished —
    /// a session that reloaded in between — so a stale write cannot invent a
    /// row.
    pub fn attach_tool_body(&mut self, call_id: &str, body: Vec<StyledLine>) -> bool {
        let Some(index) = self
            .finished_tool_index(call_id)
            .or_else(|| self.tool_streams.get(call_id).map(|stream| stream.index))
        else {
            return false;
        };
        self.items[index].tool_lines = Some(body);
        self.touch(Touched::One(index));
        self.repin_if_following();
        true
    }

    /// Record that the extension tool for `call_id` owns its outer shell
    /// (`renderShell: "self"`).
    ///
    /// The driver learns the decision from the renderer's answer and writes
    /// it here before the body lands, so the block is rendered with no role
    /// prefix, no status background and no fold. Returns `false` for a call
    /// id that is neither in flight nor finished.
    pub fn set_tool_self_shell(&mut self, call_id: &str, self_shell: bool) -> bool {
        let Some(index) = self
            .finished_tool_index(call_id)
            .or_else(|| self.tool_streams.get(call_id).map(|stream| stream.index))
        else {
            return false;
        };
        self.items[index].tool_self_shell = self_shell;
        self.touch(Touched::One(index));
        self.repin_if_following();
        true
    }

    /// The item index of a finished tool block, looked up by call id.
    ///
    /// The finished map is what makes a late `renderResult` writable; see
    /// [`MessageView::attach_tool_body`].
    fn finished_tool_index(&self, call_id: &str) -> Option<usize> {
        self.finished_tools.get(call_id).copied()
    }

    /// The tool name an in-flight block was started with, or `None` when the
    /// call id is unknown.
    ///
    /// The driver needs it to ask the extension host for the right renderer
    /// after the `ToolExecutionStart` event has already been consumed.
    pub fn tool_stream_name(&self, call_id: &str) -> Option<String> {
        self.tool_streams
            .get(call_id)
            .map(|stream| stream.name.clone())
            .filter(|name| !name.is_empty())
    }

    /// Every in-flight tool call id, in the order the blocks were appended.
    ///
    /// The frame loop walks this to render the extension components for calls
    /// that are still streaming (their `renderResult` has not landed yet).
    pub fn pending_tool_ids(&self) -> Vec<String> {
        let mut ids: Vec<(usize, String)> = self
            .tool_streams
            .iter()
            .map(|(id, stream)| (stream.index, id.clone()))
            .collect();
        ids.sort_by_key(|(index, _)| *index);
        ids.into_iter().map(|(_, id)| id).collect()
    }

    /// Finish a tool call: write its result into the *same* block the deltas
    /// and execution start used, then retire the mapping (upstream's
    /// `tool_execution_end` updates and `pendingTools.delete`s,
    /// `interactive-mode.ts:3349-3362`).
    pub fn finish_tool_execution(
        &mut self,
        call_id: &str,
        duration_ms: u64,
        result: &str,
        is_error: bool,
    ) {
        self.finish_tool_execution_with_lines(call_id, duration_ms, result, is_error, None);
    }

    /// [`MessageView::finish_tool_execution`] with the driver's rich body.
    ///
    /// `styled` is what the driver's [`ToolBlockRenderer`] returned for this
    /// result; `None` (or an unrenderable tool) keeps the plain
    /// `[tool:…] args → result` body. The rich lines and the plain body are
    /// stored together so `/transcript`, copy and search keep working off the
    /// text while the screen paints the styled body. The block's header is
    /// stored separately from its body so a collapsed preview can keep the
    /// call summary on screen (requirement 1 folds the *result*).
    pub fn finish_tool_execution_with_lines(
        &mut self,
        call_id: &str,
        duration_ms: u64,
        result: &str,
        is_error: bool,
        styled: Option<ToolBlock>,
    ) {
        let _ = duration_ms;
        let (header, body) = match styled {
            Some(block) => (Some(block.header), Some(block.body)),
            None => (None, None),
        };
        let index = match self.tool_streams.remove(call_id) {
            Some(stream) => {
                let index = stream.index;
                self.items[index].text = format_tool(&stream.name, &stream.args, result, is_error);
                self.items[index].tool_header = header;
                self.items[index].tool_lines = body;
                self.items[index].tool_expanded = None;
                self.items[index].elapsed_ms = Some(duration_ms);
                index
            }
            // No start event for this id (synthetic / replayed turn): keep
            // the standalone block the previous implementation produced.
            None => {
                let mut item = MessageItem::tool(format_tool("", "", result, is_error));
                item.tool_header = header;
                item.tool_lines = body;
                item.elapsed_ms = Some(duration_ms);
                self.push(item);
                self.items.len() - 1
            }
        };
        // Remember where the row landed so a late asynchronous renderer can
        // still write into it; see [`MessageView::attach_tool_body`].
        self.finished_tools.insert(call_id.to_string(), index);
        self.touch(Touched::One(index));
        self.repin_if_following();
    }

    /// Forget a finished tool block's index.
    ///
    /// Called by the driver once no asynchronous renderer can still want it —
    /// without this `finished_tools` would hold one entry per tool call for
    /// the life of the session.
    pub fn forget_finished_tool(&mut self, call_id: &str) -> bool {
        self.finished_tools.remove(call_id).is_some()
    }

    /// Push a free-form info message — used by `/help`, slash
    /// command output, and TUI-side notices.
    ///
    /// Shares the user prefix (`> `) for backwards compatibility with the
    /// inline notices the App has always printed this way; command-reference
    /// blocks that must not read as user input go through
    /// [`MessageView::push_info_block`].
    pub fn push_info(&mut self, text: impl Into<String>) {
        self.push(MessageItem {
            role: Role::User,
            text: text.into(),
            thinking: String::new(),
            streaming: false,
            tool_status: ToolStatus::Success,
            tool_header: None,
            tool_lines: None,
            tool_expanded: None,
            tool_self_shell: false,
            notice_lines: None,
            stop_reason: None,
            elapsed_ms: None,
            assistant_model: None,
        });
    }

    /// Push a system info block — a command-reference body such as `/help`
    /// or `/hotkeys`.
    ///
    /// Distinct from [`MessageView::push_info`], which pushes a user-role
    /// row: the block carries role [`Role::Info`], so it renders on the
    /// `CustomMessageBg` box with the `CustomMessageText` body colour
    /// instead of the user-message palette. Neither role draws a gutter —
    /// upstream `custom-message.ts` and `user-message.ts` both prefix
    /// their bodies with nothing, and the box padding is the only chrome.
    /// (Before the TS-parity pass this block used a `· ` prefix,
    /// LUM-1238 §15.4.)
    pub fn push_info_block(&mut self, text: impl Into<String>) {
        self.push(MessageItem {
            role: Role::Info,
            text: text.into(),
            thinking: String::new(),
            streaming: false,
            tool_status: ToolStatus::Success,
            tool_header: None,
            tool_lines: None,
            tool_expanded: None,
            tool_self_shell: false,
            notice_lines: None,
            stop_reason: None,
            elapsed_ms: None,
            assistant_model: None,
        });
    }

    /// Push a pre-styled notice block — Update Available, Package Updates
    /// Available, or any other driver-built banner.
    ///
    /// Mirrors upstream's `showNewVersionNotification` /
    /// `showPackageUpdateNotification`
    /// (`packages/coding-agent/src/modes/interactive/interactive-mode.ts:4285-4330`):
    /// the caller composes the lines (border, header, instruction, optional
    /// body, closing border) with the colours it wants and the message
    /// view paints them verbatim — no prefix, no wrap.
    pub fn push_notice(&mut self, lines: Vec<StyledLine>) {
        self.push(MessageItem::notice(lines));
    }

    /// Build and push the standard "Update Available" notice.
    ///
    /// Renders two `DynamicBorder` dividers around a bold `Update Available`
    /// header, the `pi update` action line, the release notes body (if any)
    /// and a changelog link — matching
    /// [`showNewVersionNotification`](https://github.com/badlogic/pi-mono/blob/main/packages/coding-agent/src/modes/interactive/interactive-mode.ts#L4285).
    pub fn push_update_notice(
        &mut self,
        version: &str,
        note: Option<&str>,
        changelog_url: &str,
        app_name: &str,
        width: u16,
    ) {
        let lines = build_update_notice_lines(version, note, changelog_url, app_name, width);
        self.push(MessageItem::notice(lines));
    }

    /// Build and push the standard "Package Updates Available" notice.
    ///
    /// Renders the same border + header + instruction pattern as
    /// [`MessageView::push_update_notice`], then a bullet list of out-of-date
    /// package names — matching
    /// [`showPackageUpdateNotification`](https://github.com/badlogic/pi-mono/blob/main/packages/coding-agent/src/modes/interactive/interactive-mode.ts#L4314).
    pub fn push_package_update_notice(&mut self, packages: &[String], app_name: &str, width: u16) {
        let lines = build_package_update_notice_lines(packages, app_name, width);
        self.push(MessageItem::notice(lines));
    }

    /// True when the log is currently pinned to the tail. The TUI
    /// re-pins whenever it appends a new item or a delta.
    pub fn is_pinned_to_bottom(&self) -> bool {
        self.scroll_from_bottom == 0
    }

    /// Whether the viewport follows the tail: new items and streaming
    /// deltas re-pin it to the bottom. False once the reader scrolled
    /// away (see [`MessageView::set_following`]).
    pub fn is_following(&self) -> bool {
        !self.detached
    }

    /// Follow or stop following the tail.
    ///
    /// `false` keeps the current viewport where it is while the log keeps
    /// growing; `true` snaps back to the tail immediately. The App drives
    /// this from its scroll keys.
    pub fn set_following(&mut self, following: bool) {
        self.detached = !following;
        if following {
            self.scroll_from_bottom = 0;
        }
    }

    /// Scroll up by one line (away from the tail).
    pub fn scroll_up(&mut self) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_add(1);
        self.detached = true;
    }

    /// Scroll down by one line (toward the tail).
    pub fn scroll_down(&mut self) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(1);
        self.detached = self.scroll_from_bottom != 0;
    }

    /// Pin to the tail.
    pub fn scroll_to_bottom(&mut self) {
        self.scroll_from_bottom = 0;
        self.detached = false;
    }

    /// Pin to the head.
    ///
    /// Uses [`usize::MAX`] as "scrolled to the very top" sentinel, which
    /// the render path clamps against the real line count. Callers that
    /// need to scroll back down from here should prefer
    /// [`MessageView::set_scroll_from_bottom`] with a count computed from
    /// [`MessageView::line_count`].
    pub fn scroll_to_top(&mut self) {
        self.scroll_from_bottom = usize::MAX;
        self.detached = true;
    }

    /// Current scroll offset (lines from the bottom). `0` means
    /// pinned.
    pub fn scroll_offset(&self) -> usize {
        self.scroll_from_bottom
    }

    /// Set the scroll offset explicitly (lines back from the tail).
    ///
    /// `0` re-attaches the viewport to the tail; any other value detaches
    /// it. Used by the App, which clamps the value against the real line
    /// count for the current width.
    pub fn set_scroll_from_bottom(&mut self, offset: usize) {
        self.scroll_from_bottom = offset;
        self.detached = offset != 0;
    }

    /// Number of rendered lines at `width`.
    ///
    /// The App uses this to clamp scrolling and to size a page (one
    /// viewport height) without duplicating the layout. It answers from the
    /// cached frame, so it costs nothing beyond a cache check — the log is
    /// *not* laid out again just to be counted, which it used to be.
    pub fn line_count(&self, width: u16) -> usize {
        self.layout(width, self.hyperlinks).total
    }

    /// Render the log into a flat vector of pre-wrapped lines,
    /// prepending a one-character role prefix to each line. The TUI
    /// slices the returned vector into the visible viewport.
    pub fn render_lines(&self, width: u16) -> Vec<String> {
        self.render_styled_lines(width)
            .iter()
            .map(|line| plain_text(line))
            .collect()
    }
    /// Themed variant of [`MessageView::render_lines`].
    ///
    /// The visible text is identical to the plain render; the user body uses
    /// `userMessageText` (`user-message.ts:48`), the assistant body `text`, the
    /// tool body `toolOutput` (`tool-execution.ts:165`), the user/tool prefixes
    /// `accent`/`muted`, and the streaming caret `dim`. When markdown is
    /// enabled (see [`MessageView::with_markdown`]) the assistant body is
    /// rendered by [`crate::components::markdown::render_markdown`] instead and carries the
    /// `mdHeading` / `mdCode` / … slots.
    pub fn render_lines_themed(&self, width: u16, styles: &SelectListStyles<'_>) -> Vec<String> {
        let theme = styles.theme();
        self.render_styled_lines(width)
            .iter()
            .map(|line| themed_text(line, theme))
            .collect()
    }

    /// Render the log as theme-slot spans, one line per entry, wrapping at
    /// `width`.
    ///
    /// This is the single layout implementation behind [`render_lines`] (plain
    /// text), [`render_lines_themed`] (ANSI strings) and the App's themed
    /// buffer path. Markdown links follow [`MessageView::hyperlinks`].
    ///
    /// [`render_lines`]: MessageView::render_lines
    /// [`render_lines_themed`]: MessageView::render_lines_themed
    pub fn render_styled_lines(&self, width: u16) -> Vec<StyledLine> {
        self.render_styled_lines_with_links(width, self.hyperlinks)
    }

    /// [`MessageView::render_styled_lines`] with an explicit hyperlink
    /// capability, overriding [`MessageView::hyperlinks`].
    ///
    /// Materialises the whole log. The layout itself is cached (see
    /// [`MessageView::layout`]), so a caller on a frame path that only needs
    /// the visible window should use [`MessageView::visible_lines`] instead:
    /// it copies just the rows it returns.
    pub fn render_styled_lines_with_links(&self, width: u16, hyperlinks: bool) -> Vec<StyledLine> {
        self.layout(width, hyperlinks).all_lines()
    }

    /// `(start, end)` line ranges of every item in the rendered log, in
    /// render order.
    ///
    /// Built from the exact same [`MessageView::item_lines`] the renderer
    /// paints, so a hit test on a screen row cannot disagree with what is
    /// drawn there. `end` is exclusive, matching `slice` ranges.
    pub fn item_line_ranges(&self, width: u16) -> Vec<(usize, usize)> {
        self.layout(width, self.hyperlinks).ranges.clone()
    }

    /// The view-level knobs a cached layout was built under.
    fn view_knobs(&self) -> ViewKnobs {
        ViewKnobs {
            markdown: self.markdown,
            hide_thinking: self.hide_thinking,
            hidden_thinking_label: self.hidden_thinking_label.clone(),
            tools_expanded: self.tools_expanded,
            tool_preview_lines: self.tool_preview_lines,
            spinner_frame: self.spinner_frame,
            working_message: self.working_message.clone(),
            working_visible: self.working_visible,
            output_pad: self.output_pad,
        }
    }

    /// Record that what an item lays out to may have changed.
    ///
    /// Every mutator in this file calls one of the `touch_*` helpers — this
    /// is the layout cache's invalidation signal, so a mutator that skips it
    /// leaves the transcript rendering its previous frame. `Touched::One`
    /// lets a rebuild keep every other item's cached layout, which is what
    /// makes a streaming delta cost one item's layout instead of the
    /// transcript's.
    fn touch(&mut self, touched: Touched) {
        let rev = self.items_rev.fetch_add(1, Ordering::Relaxed) + 1;
        match touched {
            Touched::One(index) => {
                if index >= self.changed_rev.len() {
                    self.changed_rev.resize(index + 1, 0);
                }
                self.changed_rev[index] = rev;
            }
            Touched::All => {
                self.changed_rev.clear();
                self.all_changed_rev = rev;
            }
        }
    }

    /// The revision of the mutation that last touched item `index`, or
    /// `u64::MAX` when there is no record — a missing record must read as
    /// "changed", never as "clean".
    fn item_last_changed_rev(&self, index: usize) -> u64 {
        self.changed_rev.get(index).copied().unwrap_or(u64::MAX)
    }

    /// [`MessageView::touch`] for the last item in the log (empty log: every
    /// item, which is none — a no-op mark that still advances the revision).
    fn touch_last(&mut self) {
        self.touch(match self.items.len() {
            0 => Touched::All,
            n => Touched::One(n - 1),
        });
    }

    /// Drop every cached layout, item-level ones included.
    ///
    /// For the two settings the frame's knob comparison cannot see — the
    /// theme and the Mermaid renderer are `Arc`s whose identity, not content,
    /// decides whether a cached line is still valid.
    fn invalidate_layout(&mut self) {
        *self.layout_cache.lock() = LayoutCache::default();
    }

    /// The log laid out at `width`, reusing the previous frame whenever
    /// nothing that could change it has moved.
    ///
    /// This is the whole point of the cache. The App asks for the log's line
    /// count, its scrollbar geometry, its "cut above" hint and its visible
    /// window every frame — sixteen full layouts of the entire transcript at
    /// 120×40 before this existed, and at two different widths to boot (the
    /// scrollbar decision runs at the full width, the paint at one column
    /// less), which is why a session with a few hundred turns took tens of
    /// milliseconds per keystroke. Answers now come from one cached frame per
    /// width: `O(1)` for the counts, and only the rows being painted are
    /// copied.
    ///
    /// A frame is reused when the width, the hyperlink capability, the
    /// view-level knobs, the item count and the revision all match. Otherwise
    /// it rebuilds — and the rebuild still keeps every item whose `changed_rev`
    /// predates the frame being replaced, so a streaming delta costs that one
    /// item's layout plus an integer compare per other item, not the
    /// transcript's.
    ///
    /// A streaming item is never reused from cache: its text grows every
    /// frame, and it is also the one item whose layout depends on the
    /// animation state (`spinner_frame`, `working_message`, `working_visible`)
    /// carried in [`ViewKnobs`].
    fn layout(&self, width: u16, hyperlinks: bool) -> Arc<ViewLayout> {
        let text_width = text_width_for(width, self.output_pad);
        let knobs = self.view_knobs();
        let items_rev = self.items_rev.load(Ordering::Relaxed);
        let all_changed_rev = self.all_changed_rev;

        let mut cache = self.layout_cache.lock();
        // Most-recently-used first; the App's two widths stay warm.
        if let Some(index) = cache
            .slots
            .iter()
            .position(|slot| slot.width == width && slot.hyperlinks == hyperlinks)
        {
            let slot = &cache.slots[index];
            if let Some(frame) = slot.frame.as_ref() {
                if slot.knobs == knobs
                    && slot.built_at_rev == items_rev
                    && frame.items.len() == self.items.len()
                {
                    let frame = Arc::clone(frame);
                    if index != 0 {
                        let slot = cache.slots.remove(index);
                        cache.slots.insert(0, slot);
                    }
                    drop(cache);
                    self.last_render_width.store(width, Ordering::Relaxed);
                    self.last_render_lines.store(frame.total, Ordering::Relaxed);
                    return frame;
                }
            }
        }

        // Take the slot (fresh if this width is not cached yet), dropping the
        // least-recently-used one past the cap.
        let slot_index = match cache
            .slots
            .iter()
            .position(|slot| slot.width == width && slot.hyperlinks == hyperlinks)
        {
            Some(index) => {
                let slot = cache.slots.remove(index);
                cache.slots.insert(0, slot);
                0
            }
            None => {
                cache.slots.insert(
                    0,
                    WidthSlot {
                        width,
                        hyperlinks,
                        knobs: knobs.clone(),
                        built_at_rev: items_rev,
                        items: Vec::new(),
                        frame: None,
                    },
                );
                if cache.slots.len() > LAYOUT_SLOT_CAP {
                    cache.slots.pop();
                }
                0
            }
        };

        let slot = &mut cache.slots[slot_index];
        // The revision this slot's per-item caches were validated at. Items
        // untouched since then keep their lines; anything touched after must
        // be laid out again.
        let validated_at = slot.built_at_rev;
        // A knob change invalidates every item in the slot: their lines were
        // built under the old rules (a folded tool block, a collapsed
        // thinking block, a different spinner glyph).
        if slot.knobs != knobs {
            slot.items.clear();
        }
        // An item removed from the log shifts every index after it, so drop
        // the tail of the per-item cache rather than let an entry answer for
        // a different item.
        slot.items.truncate(self.items.len());
        slot.knobs = knobs.clone();
        slot.built_at_rev = items_rev;

        let mut items: Vec<Arc<Vec<StyledLine>>> = Vec::with_capacity(self.items.len());
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(self.items.len());
        let mut total = 0usize;
        for (index, item) in self.items.iter().enumerate() {
            // The item may keep its lines when nothing has touched it since
            // this slot last built: `changed_rev[i]` is the revision of the
            // item's last mutation, so at-or-before the frame being replaced
            // means the cached lines were laid out from the current item.
            let reusable = slot.items.get(index).filter(|cached| {
                cached.text_width == text_width
                    && cached.hyperlinks == hyperlinks
                    && !item.streaming
                    && self.item_last_changed_rev(index) <= validated_at
                    && all_changed_rev <= validated_at
            });
            let lines = match reusable {
                Some(cached) => Arc::clone(&cached.lines),
                None => {
                    let lines = Arc::new(self.item_lines(item, text_width, hyperlinks));
                    let entry = ItemLines {
                        text_width,
                        hyperlinks,
                        lines: Arc::clone(&lines),
                    };
                    if index < slot.items.len() {
                        slot.items[index] = entry;
                    } else {
                        slot.items.push(entry);
                    }
                    lines
                }
            };
            let start = total;
            total += lines.len();
            ranges.push((start, total));
            items.push(lines);
        }

        // Queued prompts are **not** part of the log: they render in the
        // composer-adjacent block ([`MessageView::pending_lines`]), exactly
        // where upstream keeps `pendingMessagesContainer`
        // (`interactive-mode.ts:878-892`). Before LUM-1469 they were appended
        // here, at the tail of the transcript, which made a not-yet-sent
        // prompt scrollable, selectable transcript content. A log that lays
        // out nothing still reports one blank row, which is what every
        // line-oriented caller has always sized against.
        let laid_out = total;
        if total == 0 {
            total = 1;
        }

        // Width, hyperlink capability and knobs live on the owning
        // [`WidthSlot`]; the frame only carries what its readers use.
        let frame = Arc::new(ViewLayout {
            items,
            ranges,
            laid_out,
            total,
        });
        slot.frame = Some(Arc::clone(&frame));
        drop(cache);

        self.last_render_width.store(width, Ordering::Relaxed);
        self.last_render_lines.store(frame.total, Ordering::Relaxed);
        frame
    }

    /// `(item_index, start, end)` ranges for every tool block in the log,
    /// in render order.
    ///
    /// Upstream wraps a folded tool block in a `MouseRegion` so a click on
    /// the body toggles `tool_expanded` (`packages/tui/src/components/tool-execution.ts:115-126`).
    /// The Rust port pairs [`MessageView::item_line_ranges`] with this
    /// helper to lay out the matching click rectangles — the App's hit
    /// test walks the ranges here before falling through to selection.
    /// `end` is exclusive, matching `slice` ranges.
    pub fn tool_block_ranges(&self, width: u16) -> Vec<(usize, usize, usize)> {
        let ranges = self.item_line_ranges(width);
        let mut out = Vec::new();
        for (idx, (start, end)) in ranges.into_iter().enumerate() {
            if matches!(self.items.get(idx).map(|i| &i.role), Some(Role::Tool)) && end > start {
                out.push((idx, start, end));
            }
        }
        out
    }

    /// The styled lines one item contributes to the log.
    ///
    /// This is the single per-item layout implementation behind
    /// [`MessageView::render_styled_lines_with_links`],
    /// [`MessageView::item_line_ranges`] and the App's hit testing. Thinking
    /// precedes the body inside an assistant item, matching upstream's ordered
    /// `message.content` walk (`assistant-message.ts:106-160`); a
    /// whitespace-only thinking block is skipped, exactly like upstream's
    /// `content.thinking.trim()`.
    fn item_lines(
        &self,
        item: &MessageItem,
        text_width: usize,
        hyperlinks: bool,
    ) -> Vec<StyledLine> {
        // Notice blocks are returned verbatim — no prefix, no wrap — so the
        // caller-supplied border / header / body composition lands on screen
        // unchanged. An empty notice still renders as a single blank row so
        // the viewport's tail spacing stays correct.
        if item.role == Role::Notice {
            return item.notice_lines.clone().unwrap_or_default();
        }
        // `outputPad = 0`: no role prefix and no reserved side columns.
        let chrome: usize = if self.output_pad == 0 { 0 } else { 2 };
        // Phase 12 — three new `CustomMessage` variants share the same
        // `customMessageBg` slot and the same `Box(paddingX, 1, …)` chrome as
        // upstream, but each carries its own label line (Phase 12 phase
        // matrix). Render them here so the rest of the pipeline (prefix,
        // wrap, bg stamp) stays untouched.
        if matches!(
            item.role,
            Role::BranchSummary | Role::CompactionSummary | Role::SkillInvocation
        ) {
            let lines = custom_message_lines(item, text_width);
            let child: StdBox<dyn Component> = StdBox::new(TextComponent::from_lines(lines));
            let boxed = BoxLayout::new(vec![child])
                .with_padding_xy(0, 1)
                .with_bg(ThemeBg::CustomMessageBg);
            // A1 — paint the bg across the full viewport width
            // (`text_width + 2`), matching the user/tool/info path.
            let width = u16::try_from(text_width.saturating_add(chrome)).unwrap_or(u16::MAX);
            return boxed.render(width);
        }
        let (prefix, prefix_style, body_style) = match item.role {
            // TS pi-tui paints the user message through
            // `Box(outputPad, 1, bg("userMessageBg"))` + `Markdown` with
            // no per-line prefix (`packages/coding-agent/src/modes/interactive/components/user-message.ts`).
            // The Rust port previously emitted `> ` here, but that label
            // is not present upstream and the user explicitly asked for
            // a single input box instead of a chevron column, so the
            // prefix is gone.
            Role::User => (
                "",
                SpanStyle::fg(ThemeColor::Accent),
                SpanStyle::fg(ThemeColor::UserMessageText),
            ),
            Role::Assistant => (
                if chrome == 0 { "" } else { "  " },
                SpanStyle::PLAIN,
                SpanStyle::fg(ThemeColor::Text),
            ),
            // Tool rows keep the `* ` marker — that is a Rust-side
            // affordance the user finds useful when scanning the
            // transcript and is not part of the upstream render. A
            // `renderShell: "self"` block opts out: its renderer owns the
            // framing, so a host prefix would indent the frame it drew.
            Role::Tool if item.tool_self_shell => {
                ("", SpanStyle::PLAIN, SpanStyle::fg(ThemeColor::ToolOutput))
            }
            Role::Tool => (
                if chrome == 0 { "" } else { "* " },
                SpanStyle::fg(ThemeColor::Muted),
                SpanStyle::fg(ThemeColor::ToolOutput),
            ),
            // TS `custom-message.ts` does not prefix its body either —
            // the box padding is the only chrome.
            Role::Info => (
                "",
                SpanStyle::fg(ThemeColor::Muted),
                SpanStyle::fg(ThemeColor::CustomMessageText),
            ),
            // Notice blocks returned verbatim above; this branch is
            // unreachable but the match has to cover every variant.
            Role::Notice => unreachable!("notice items short-circuit at the top of item_lines"),
            // Phase 12 — the three CustomMessage variants are short-circuited
            // above; this catch-all keeps the match exhaustive.
            Role::BranchSummary | Role::CompactionSummary | Role::SkillInvocation => {
                unreachable!("custom messages short-circuit above")
            }
        };

        let mut out: Vec<StyledLine> = Vec::new();
        if item.role == Role::Assistant && !item.thinking.trim().is_empty() {
            out.extend(self.thinking_lines(
                &item.thinking,
                text_width,
                prefix,
                prefix_style,
                hyperlinks,
            ));
        }

        if self.markdown && item.role == Role::Assistant {
            // The transformer chain runs before the renderer sees the body,
            // exactly where upstream puts it (the Markdown component's
            // `transform` option). The `None` arm is the common case and
            // copies nothing: the borrow of the item goes straight through.
            let transformed;
            let body: &str = match self.markdown_transformer.as_ref() {
                Some(transformer) => {
                    transformed = transformer.transform_markdown(
                        &item.text,
                        MarkdownMessageKind::Assistant,
                        item.streaming,
                        text_width,
                    );
                    &transformed
                }
                None => &item.text,
            };
            out.extend(markdown_lines(
                body,
                text_width,
                prefix,
                prefix_style,
                item.streaming,
                hyperlinks,
                self.mermaid.as_deref(),
                self.theme.as_deref(),
            ));
            // Phase 21 (C3.6) — append the stop-reason tail for finalized
            // assistant blocks so the reader sees at a glance whether the
            // turn ended cleanly (no tail for Stop/ToolUse) or hit a guard
            // rail (warning row for MaxTokens/Aborted/Error/Empty).
            append_stop_reason_tail(&mut out, item, prefix, prefix_style);
            return out;
        }

        let mut lines = if item.role == Role::Tool {
            self.tool_body_lines(item, text_width, prefix, prefix_style, body_style)
        } else {
            plain_lines(&item.text, text_width, prefix, prefix_style, body_style)
        };

        // TS pi-tui paints a one-line "~ Working" header above any
        // assistant message that is still streaming, with a spinner
        // glyph as its first character. The Rust port keeps that
        // affordance here: it prepends a single dim row to streaming
        // assistant items so the reader can tell the answer is in
        // flight. The glyph follows [`crate::components::loader::Spinner`]
        // — the App sets the current frame on this view right before
        // rendering, so the header animates in lock-step with the
        // footer's busy spinner.
        //
        // `ctx.ui.setWorkingVisible(false)` clears upstream's working
        // indicator outright (`interactive-mode.ts:2151-2161`), so the port
        // drops the row rather than blanking it: the transcript closes up by
        // one line exactly as it does upstream.
        if item.role == Role::Assistant && item.streaming && self.working_visible {
            lines.insert(
                0,
                working_header_line_with_label(
                    self.spinner_frame,
                    self.working_message.as_deref().unwrap_or(WORKING_LABEL),
                ),
            );
        }
        if item.role == Role::Assistant && item.streaming {
            // The streaming caret `▍` always lands on the **last body
            // line**, not on the synthetic Working row we just
            // inserted above the body. Walking from the tail keeps
            // both the working header and the caret intact even when
            // an assistant body spans multiple wrap rows.
            if let Some(last) = lines
                .iter_mut()
                .rev()
                .find(|line| !line.iter().all(|span| span.text.trim().is_empty()))
            {
                last.push(StyledSpan::new(" ▍", SpanStyle::fg(ThemeColor::Dim)));
            }
        }

        // TS pi-tui wraps every user / custom message in a
        // `Box(paddingX, 1, theme.bg("userMessageBg", …))`. The Rust port
        // keeps the existing prefix + wrap behaviour (a Box container
        // would change the wrap width) and paints the same visual
        // effect by stamping the configured background slot onto every
        // span of every line, including the rows that prefix a blank
        // line above and below the body. Tool panels render their own
        // chrome and intentionally stay unstamped.
        //
        // Tool blocks get the same treatment, but the slot is chosen
        // from [`MessageItem::tool_status`] so a pending call carries
        // `ToolPendingBg`, a successful call `ToolSuccessBg`, and a
        // failed call `ToolErrorBg`. Upstream wraps tool panels in
        // the same `Box(paddingX, 1, theme.bg(slot, …))` pattern.
        // TS pi-tui wraps every user / custom / tool message in a
        // `Box(paddingX, paddingY, theme.bg(slot, …))`. The Rust port
        // delegates that whole pattern to [`BoxLayout`] so the bg slot,
        // padding, and `bgFn` are owned by one wrapper instead of being
        // stamped span-by-span via [`paint_bg_lines`]. The result is the
        // same cell-level paint (BoxLayout's `paint_bg` helper sets the
        // same `style.bg` per span), but the slot selection becomes a
        // declaration in one place.
        let bg_slot = match item.role {
            Role::User => Some(ThemeBg::UserMessageBg),
            Role::Info => Some(ThemeBg::CustomMessageBg),
            // A self-owned shell paints its own background; stamping the
            // status slot on top would tint a frame the renderer already
            // coloured (upstream adds no `Box` in this mode either,
            // `tool-execution.ts:107`).
            Role::Tool if item.tool_self_shell => None,
            Role::Tool if lines.is_empty() => None,
            Role::Tool => Some(item.tool_status.bg_slot()),
            // Phase 12 — BranchSummary / CompactionSummary / SkillInvocation
            // all share the `customMessageBg` slot.
            Role::BranchSummary | Role::CompactionSummary | Role::SkillInvocation => {
                Some(ThemeBg::CustomMessageBg)
            }
            _ => None,
        };
        if let Some(slot) = bg_slot {
            let child: StdBox<dyn Component> = StdBox::new(TextComponent::from_lines(lines));
            let boxed = BoxLayout::new(vec![child])
                .with_padding_xy(0, 1)
                .with_bg(slot);
            // A1 — paint the bg across the **full** render width, not
            // `text_width`. `text_width_for` (line 2304) trims 2 cells for
            // upstream's `Box(1, …)` padding; the lines were built against
            // that smaller wrap width, but the bg fill should extend to the
            // original viewport width (`text_width + 2`) so the block reads
            // as one continuous tinted band.
            let paint_width = text_width.saturating_add(chrome);
            let width = u16::try_from(paint_width).unwrap_or(u16::MAX);
            out.extend(boxed.render(width));
        } else {
            out.extend(lines);
            // Phase 21 (C3.6) — finalize assistant blocks: append the
            // stop-reason tail after the body so a finished `MaxTokens`
            // / `Aborted` / `Error` / `Empty` turn ends with a one-line
            // status row. Streaming assistant blocks are skipped (the
            // `working_header_line` above already conveys "in flight");
            // `Stop` / `ToolUse` produce no tail by design.
            append_stop_reason_tail(&mut out, item, prefix, prefix_style);
        }
        out
    }

    /// The lines of a tool block: an always-visible header followed by the
    /// result body, the latter folded to the collapsed preview when neither
    /// the per-block override nor [`MessageView::tools_expanded`] says
    /// otherwise.
    ///
    /// When the driver supplied [`MessageItem::tool_header`] /
    /// [`MessageItem::tool_lines`] those styled lines are used verbatim
    /// (prefix added, inline-image rows left alone) and only the body is
    /// folded; otherwise the plain `[tool:…]` block is laid out as before.
    /// Folding is a *head* slice (upstream's `lines.slice(0, FALLBACK_PREVIEW_LINES)`
    /// keeps the top), followed by the [`tool_fold_hint`] line so the reader
    /// knows how many lines are hidden and how to reveal them.
    fn tool_body_lines(
        &self,
        item: &MessageItem,
        text_width: usize,
        prefix: &str,
        prefix_style: SpanStyle,
        body_style: SpanStyle,
    ) -> Vec<StyledLine> {
        // A self-owned shell whose renderer produced nothing yet paints
        // nothing at all. Upstream sets `hideComponent` and returns `[]`
        // (`tool-execution.ts:397-399`), so an empty self-rendered row takes
        // no layout space rather than falling back to the plain `[tool:...]`
        // line the transcript keeps for copy and search.
        if item.tool_self_shell && item.tool_header.is_none() && item.tool_lines.is_none() {
            return Vec::new();
        }
        // The header (the call summary the renderer styled) is never folded:
        // a collapsed block must still say which tool ran. Only the result
        // body below it is head-sliced.
        let mut out: Vec<StyledLine> = match &item.tool_header {
            Some(header) => prefix_styled_lines(header, prefix, prefix_style),
            None => Vec::new(),
        };
        let full = match &item.tool_lines {
            Some(lines) => prefix_styled_lines(lines, prefix, prefix_style),
            // No driver renderer: the whole plain `[tool:…] args → result`
            // line is both header and body, exactly as before this slice.
            None if item.tool_header.is_none() => {
                plain_lines(&item.text, text_width, prefix, prefix_style, body_style)
            }
            None => Vec::new(),
        };
        // A self-owned shell is never folded: the lines are the renderer's
        // own layout, and a head slice would cut its frame in half and
        // strand the fold hint inside a box the renderer drew. Upstream
        // routes a self shell straight through `selfRenderContainer`
        // (`tool-execution.ts:245-270`) with no preview slice at all.
        let expanded = item.tool_self_shell || item.tool_expanded.unwrap_or(self.tools_expanded);
        if expanded || full.len() <= self.tool_preview_lines {
            out.extend(full);
        } else {
            let hidden = full.len() - self.tool_preview_lines;
            out.reserve(self.tool_preview_lines + 1);
            out.extend(full.into_iter().take(self.tool_preview_lines));
            out.push(vec![
                StyledSpan::new(prefix, prefix_style),
                StyledSpan::new(tool_fold_hint(hidden), SpanStyle::fg(ThemeColor::Muted)),
            ]);
        }
        // Phase N3 — `Took Xs` footer. Appended *after* the fold hint so
        // the row sits at the bottom of the block in both expanded and
        // collapsed states — matching nanopi's `tui.rs` tool panel layout.
        // Skipped while the call is still pending (no measured duration
        // yet — and a footer that overlaps the pending-bg slot would be
        // visually inconsistent).
        // A self-owned shell owns its whole frame, footer included; the
        // `Took Xs` row is a Rust-side affordance the renderer did not ask
        // for and would sit outside the box it drew.
        if let Some(ms) = item.elapsed_ms {
            if item.tool_status != ToolStatus::Pending && !item.tool_self_shell {
                let mut line: StyledLine = Vec::new();
                if !prefix.is_empty() {
                    line.push(StyledSpan::new(prefix.to_string(), prefix_style));
                }
                line.extend(took_footer_line(ms));
                out.push(line);
            }
        }
        out
    }

    /// The lines the message view shows for a viewport of `width` ×
    /// `height`, together with the index of the first one in the full
    /// rendered log.
    ///
    /// This is the single source of truth for the visible window:
    /// [`MessageView::render_to_buffer`] draws it and the [`App`](crate::App)
    /// maps pointer coordinates onto it for text selection, so a rendered
    /// row and a selectable row can never drift apart.
    pub fn visible_lines(&self, width: u16, height: u16) -> (usize, Vec<StyledLine>) {
        self.visible_lines_with_links(width, height, self.hyperlinks)
    }

    /// [`MessageView::visible_lines`] with an explicit hyperlink capability.
    ///
    /// The caller must pass the same capability it draws with, or selection
    /// and search would map columns against a different link rendering than
    /// the screen shows.
    pub fn visible_lines_with_links(
        &self,
        width: u16,
        height: u16,
        hyperlinks: bool,
    ) -> (usize, Vec<StyledLine>) {
        let frame = self.layout(width, hyperlinks);
        let total = frame.total;
        // `scroll_to_top`'s sentinel is `usize::MAX`, so the sum has to saturate:
        // without it a direct caller of this public API panics in a debug build
        // (found by LUM-1455's transcript test, which pins the viewport to the
        // head). A saturated skip is `0`, which is exactly "the first line".
        let skip = total.saturating_sub((height as usize).saturating_add(self.scroll_from_bottom));
        let start = skip.min(total);
        let end = (start + height as usize).min(total);
        // Only the rows in the window are copied: the frame already holds
        // every line, so this is O(viewport) regardless of log length.
        (start, frame.slice(start, end))
    }

    /// Render the trailing `height` lines of the log into a
    /// `ratatui::buffer::Buffer`. Used by the [`App`](crate::App) and
    /// by the snapshot tests in `tests/snapshot.rs`.
    pub fn render_to_buffer(&self, area: ratatui::layout::Rect, buf: &mut ratatui::buffer::Buffer) {
        self.render_to_buffer_impl(area, buf, None, false);
    }

    /// Themed variant of [`MessageView::render_to_buffer`]: every written cell
    /// carries the [`Style`](ratatui::style::Style) for its span's theme slot,
    /// so the App's buffer path consumes the theme without ANSI strings.
    pub fn render_to_buffer_themed(
        &self,
        area: ratatui::layout::Rect,
        buf: &mut ratatui::buffer::Buffer,
        theme: &Theme,
    ) {
        self.render_to_buffer_impl(area, buf, Some(theme), self.hyperlinks);
    }

    /// [`MessageView::render_to_buffer_themed`] with an explicit hyperlink
    /// capability: markdown links render as OSC 8 sequences when `hyperlinks`
    /// is true and as the inline `(url)` fallback when it is false.
    pub fn render_to_buffer_themed_with_links(
        &self,
        area: ratatui::layout::Rect,
        buf: &mut ratatui::buffer::Buffer,
        theme: &Theme,
        hyperlinks: bool,
    ) {
        self.render_to_buffer_impl(area, buf, Some(theme), hyperlinks);
    }

    fn render_to_buffer_impl(
        &self,
        area: ratatui::layout::Rect,
        buf: &mut ratatui::buffer::Buffer,
        theme: Option<&Theme>,
        hyperlinks: bool,
    ) {
        let (start, mut lines) = self.visible_lines_with_links(area.width, area.height, hyperlinks);
        let image_rows = theme.is_some() && self.markdown;
        if image_rows {
            self.fit_image_rows(area.width, hyperlinks, start, &mut lines);
        }
        for (row, line) in lines.iter().enumerate() {
            let y = area.y + row as u16;
            if y >= area.y + area.height {
                break;
            }
            match theme {
                Some(theme) => write_styled_line_hyperlinked(
                    buf, area.x, y, area.width, line, theme, hyperlinks,
                ),
                None => {
                    write_plain_row(buf, area.x, y, area.width, &plain_text(line));
                }
            }
        }
        if image_rows {
            self.delete_vanished_kitty_images(area, buf, &lines);
        }
    }

    /// Make the inline-image rows of a viewport window drawable.
    ///
    /// The viewport is a window onto the transcript, so it can cut an image:
    ///
    /// * **Top** — a kitty image whose anchor row scrolled above the window
    ///   would otherwise vanish while its reserved rows are still visible. The
    ///   first visible row becomes the anchor again, cropped to the rows still
    ///   showing (`crop_kitty_image_line`, upstream `layout.ts`).
    /// * **Bottom** — a kitty anchor whose rows run past the window is cropped
    ///   to the rows that fit, so the picture never paints over the composer.
    /// * An iTerm2 image cannot be cropped; when its rows above the anchor are
    ///   cut off the anchor row is left blank instead of drawing outside the
    ///   window.
    fn fit_image_rows(&self, width: u16, hyperlinks: bool, start: usize, lines: &mut [StyledLine]) {
        use crate::terminal::image::{crop_kitty_image_line, image_line_geometry, is_image_line};
        let height = lines.len();
        if height == 0 {
            return;
        }
        // Top: the window opens inside a kitty image's reserved rows.
        if start > 0 && lines[0].is_empty() {
            const LOOKBACK: usize = 256;
            let from = start.saturating_sub(LOOKBACK);
            let above = self.layout(width, hyperlinks).slice(from, start);
            if let Some((offset, anchor)) = above
                .iter()
                .enumerate()
                .rev()
                .take_while(|(_, line)| line.is_empty() || is_image_line(&plain_text(line)))
                .find(|(_, line)| !line.is_empty())
            {
                let text = plain_text(anchor);
                let geometry = image_line_geometry(&text);
                let hidden = (above.len() - offset) as u32;
                if geometry.kitty_image_id.is_some() && hidden < geometry.rows {
                    let visible = (geometry.rows - hidden).min(height as u32);
                    let cropped = crop_kitty_image_line(&text, hidden, visible);
                    if cropped != text {
                        lines[0] = vec![StyledSpan::new(cropped, SpanStyle::PLAIN)];
                    }
                }
            }
        }
        for row in 0..height {
            let line = &lines[row];
            if !line.iter().any(|span| span.text.contains('\u{1b}')) {
                continue;
            }
            let text = plain_text(line);
            if !is_image_line(&text) {
                continue;
            }
            let geometry = image_line_geometry(&text);
            if geometry.kitty_image_id.is_some() {
                let room = (height - row) as u32;
                if geometry.rows > room {
                    let cropped = crop_kitty_image_line(&text, 0, room);
                    lines[row] = vec![StyledSpan::new(cropped, SpanStyle::PLAIN)];
                }
            } else if geometry.rows_above as usize > row {
                lines[row] = Vec::new();
            }
        }
    }

    /// Delete the kitty placements of images that left the viewport.
    ///
    /// The delete commands ride in the symbol of the first ordinary cell of
    /// the message area. That cell's symbol then differs from the previous
    /// frame's, so `ratatui`'s diff is guaranteed to print it — this is the
    /// only way to emit bytes for something that is *no longer* in the
    /// buffer. Its width is forced to the glyph's own, so the diff's column
    /// accounting is unchanged.
    fn delete_vanished_kitty_images(
        &self,
        area: ratatui::layout::Rect,
        buf: &mut ratatui::buffer::Buffer,
        lines: &[StyledLine],
    ) {
        use crate::terminal::image::{delete_kitty_image_placements, kitty_image_ids};
        use ratatui::buffer::CellDiffOption;
        let mut current: Vec<u32> = Vec::new();
        for line in lines {
            if line.iter().any(|span| span.text.contains('\u{1b}')) {
                for id in kitty_image_ids(&plain_text(line)) {
                    if !current.contains(&id) {
                        current.push(id);
                    }
                }
            }
        }
        let vanished: String = {
            let mut painted = self.painted_kitty_ids.lock();
            let gone = painted
                .iter()
                .filter(|id| !current.contains(id))
                .map(|id| delete_kitty_image_placements(*id))
                .collect();
            *painted = current;
            gone
        };
        if vanished.is_empty() {
            return;
        }
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                let Some(cell) = buf.cell_mut((x, y)) else {
                    continue;
                };
                if matches!(cell.diff_option, CellDiffOption::Skip) {
                    continue;
                }
                let width = match cell.diff_option {
                    CellDiffOption::ForcedWidth(width) => width,
                    _ => std::num::NonZeroU16::new(
                        u16::try_from(columns(cell.symbol())).unwrap_or(1).max(1),
                    )
                    .unwrap_or(std::num::NonZeroU16::MIN),
                };
                let symbol = format!("{vanished}{}", cell.symbol());
                cell.set_symbol(&symbol);
                cell.set_diff_option(CellDiffOption::ForcedWidth(width));
                return;
            }
        }
    }

    /// Render an assistant item's thinking text at `width`: a single collapsed
    /// [`HIDDEN_THINKING_LABEL`] line when [`MessageView::hide_thinking`] is
    /// set, otherwise the reasoning itself.
    ///
    /// The visible form is laid out exactly like the body (markdown when
    /// [`MessageView::markdown`] is on, wrapped plain text otherwise) and then
    /// recoloured into the `thinkingText` slot with italics, which mirrors
    /// upstream passing `color` / `italic` overrides to the thinking
    /// `Markdown` component (`assistant-message.ts:147-158`).
    fn thinking_lines(
        &self,
        thinking: &str,
        width: usize,
        prefix: &str,
        prefix_style: SpanStyle,
        hyperlinks: bool,
    ) -> Vec<StyledLine> {
        let style = SpanStyle::fg(ThemeColor::ThinkingText).italic();
        if self.hide_thinking {
            return vec![vec![
                StyledSpan::new(prefix, prefix_style),
                StyledSpan::new(
                    self.hidden_thinking_label
                        .as_deref()
                        .unwrap_or(HIDDEN_THINKING_LABEL),
                    style,
                ),
            ]];
        }
        let mut lines = if self.markdown {
            // Upstream renders the visible thinking section through the same
            // transformer chain under the `assistant-thinking` message type
            // (`assistant-message.ts` builds a second Markdown component for
            // it), so the chain sees it here too.
            let transformed;
            let body: &str = match self.markdown_transformer.as_ref() {
                Some(transformer) => {
                    transformed = transformer.transform_markdown(
                        thinking,
                        MarkdownMessageKind::AssistantThinking,
                        false,
                        width,
                    );
                    &transformed
                }
                None => thinking,
            };
            markdown_lines(
                body,
                width,
                prefix,
                prefix_style,
                false,
                hyperlinks,
                self.mermaid.as_deref(),
                self.theme.as_deref(),
            )
        } else {
            plain_lines(thinking, width, prefix, prefix_style, style)
        };
        // Recolour every body span (everything after the role prefix).
        // Inline-image rows stay verbatim: they are escape sequences, so
        // prefixing or restyling them would corrupt the picture.
        let verbatim = if self.markdown {
            image_row_mask(&lines)
        } else {
            vec![false; lines.len()]
        };
        for (idx, line) in lines.iter_mut().enumerate() {
            if verbatim[idx] {
                continue;
            }
            for span in line.iter_mut().skip(1) {
                span.style.fg = Some(ThemeColor::ThinkingText);
                span.style.italic = true;
            }
        }
        lines
    }
}

/// Format a finished tool call exactly like [`MessageView::push_tool`].
///
/// Kept as a free function so the streaming path
/// ([`MessageView::finish_tool_execution`]) and the one-shot path
/// ([`MessageView::push_tool`]) cannot drift apart.
fn format_tool(name: &str, args: &str, result: &str, is_error: bool) -> String {
    if is_error {
        let mut text = format!("[tool:{name}] error");
        if !result.is_empty() {
            let _ = write!(text, ": {result}");
        }
        text
    } else {
        let mut text = format!("[tool:{name}]");
        if !args.is_empty() {
            let _ = write!(text, " {args}");
        }
        if !result.is_empty() {
            let _ = write!(text, " → {result}");
        }
        text
    }
}

/// The text of an in-flight tool block: `[tool:name] args` while streaming,
/// `[tool:name] args (running)` once execution starts.
fn streaming_tool_text(name: &str, args: &str, running: bool) -> String {
    let mut text = format!("[tool:{name}]");
    if !args.is_empty() {
        text.push(' ');
        text.push_str(args);
    }
    if running {
        text.push_str(" (running)");
    }
    text
}

/// Text width left for a body after the two-cell role prefix (`"> "` / `"* "`).
fn text_width_for(width: u16, output_pad: u16) -> usize {
    let chrome = if output_pad == 0 { 0 } else { 2 };
    (width as usize).saturating_sub(chrome).max(1)
}

/// Prepend the role prefix to pre-rendered, already-styled lines.
///
/// Inline-image rows — the escape sequence itself and the blank rows an image
/// was told to occupy — pass through **verbatim**, for the same reason
/// [`markdown_lines`] does: prefixing an escape sequence corrupts it, and
/// writing into an image's rows would draw the prefix over the picture.
fn prefix_styled_lines(
    lines: &[StyledLine],
    prefix: &str,
    prefix_style: SpanStyle,
) -> Vec<StyledLine> {
    let verbatim = image_row_mask(lines);
    lines
        .iter()
        .enumerate()
        .map(|(idx, line)| {
            if verbatim[idx] {
                return line.clone();
            }
            let mut spans: StyledLine = vec![StyledSpan::new(prefix, prefix_style)];
            spans.extend(line.iter().cloned());
            spans
        })
        .collect()
}

/// Wrap `body` and prepend the role prefix to every line, without the
/// streaming caret (the caller owns caret placement so the plain and
/// markdown paths agree). Shares [`wrap_text`] with the markdown fallback, so
/// a thinking block and a plain body wrap identically.
fn plain_lines(
    body: &str,
    width: usize,
    prefix: &str,
    prefix_style: SpanStyle,
    body_style: SpanStyle,
) -> Vec<StyledLine> {
    let wrapped = wrap_text(body, width);
    if wrapped.is_empty() {
        return vec![vec![StyledSpan::new(prefix, prefix_style)]];
    }
    wrapped
        .into_iter()
        .map(|line| {
            vec![
                StyledSpan::new(prefix, prefix_style),
                StyledSpan::new(line, body_style),
            ]
        })
        .collect()
}

/// Render an assistant body through the markdown renderer, prepending the
/// role prefix to every line and appending the streaming caret to the last
/// line. A whitespace-only body falls back to a single prefixed blank line
/// (matching the plain-text path).
///
/// A line the markdown renderer produced as an inline-image row — a kitty or
/// iTerm2 escape sequence, plus the blank rows that image occupies — is passed
/// through **verbatim**: prefixing an escape sequence would corrupt it, and
/// writing text into the rows an image was told to occupy would draw the role
/// prefix over the picture. A streaming body whose last line belongs to such
/// an image gets no caret for the same reason.
#[allow(clippy::too_many_arguments)]
fn markdown_lines(
    body: &str,
    width: usize,
    prefix: &str,
    prefix_style: SpanStyle,
    streaming: bool,
    hyperlinks: bool,
    mermaid: Option<&dyn MermaidRenderer>,
    theme: Option<&Theme>,
) -> Vec<StyledLine> {
    let lines = if let (Some(renderer), Some(theme)) = (mermaid, theme) {
        crate::components::markdown::render_markdown_with_mermaid(
            body,
            theme,
            width,
            Some(renderer),
        )
    } else {
        crate::components::markdown::render_markdown_with_links(body, width, hyperlinks)
    };
    if lines.is_empty() {
        return vec![vec![StyledSpan::new(prefix, prefix_style)]];
    }
    let verbatim = image_row_mask(&lines);
    let last = lines.len() - 1;
    lines
        .into_iter()
        .enumerate()
        .map(|(idx, line)| {
            if verbatim[idx] {
                return line;
            }
            let mut spans: StyledLine = vec![StyledSpan::new(prefix, prefix_style)];
            spans.extend(line);
            if streaming && idx == last {
                spans.push(StyledSpan::new(" ▍", SpanStyle::fg(ThemeColor::Dim)));
            }
            spans
        })
        .collect()
}

/// Which rendered lines are part of an inline-image block.
///
/// A run of consecutive lines that are blank or image escape remains verbatim
/// as soon as one of its lines is an escape, so the iTerm2 shape (blank rows,
/// then the sequence on the last) is kept intact just like the kitty shape
/// (the sequence first, the reserved rows after).
fn image_row_mask(lines: &[StyledLine]) -> Vec<bool> {
    let is_image: Vec<bool> = lines
        .iter()
        .map(|line| crate::terminal::image::is_image_line(&plain_text(line)))
        .collect();
    let mut verbatim = vec![false; lines.len()];
    let mut i = 0usize;
    while i < lines.len() {
        let mut j = i;
        let mut has_image = false;
        while j < lines.len() && (is_image[j] || lines[j].is_empty()) {
            has_image |= is_image[j];
            j += 1;
        }
        if has_image {
            verbatim[i..j].fill(true);
        }
        i = if j == i { i + 1 } else { j };
    }
    verbatim
}

/// Split `text` at its hard line boundaries, losing nothing.
///
/// A lone `\n`, a lone `\r` and the `\r\n` pair each count as exactly one
/// break, mirroring upstream's `text.split(/\r\n|\r|\n/)`
/// (`packages/tui/src/utils.ts:850`). Splitting on `\n` alone would leave a
/// stray `\r` on every CRLF row, and splitting on both characters separately
/// would invent an empty row between the two halves of a `\r\n`.
fn split_hard_lines(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut idx = 0usize;
    while idx < bytes.len() {
        // Only ASCII bytes can be line breaks, and they can never appear as a
        // UTF-8 continuation byte, so slicing here is always on a char
        // boundary.
        match bytes[idx] {
            b'\r' => {
                out.push(&text[start..idx]);
                idx += if bytes.get(idx + 1) == Some(&b'\n') {
                    2
                } else {
                    1
                };
                start = idx;
            }
            b'\n' => {
                out.push(&text[start..idx]);
                idx += 1;
                start = idx;
            }
            _ => idx += 1,
        }
    }
    out.push(&text[start..]);
    out
}

/// Word-aware wrap that prefers to break at word boundaries and
/// falls back to hard-wrapping at `width` when a single word is longer
/// than the available space.
///
/// Hard line breaks survive: the body is split into source lines first and each
/// one is wrapped on its own, so a newline the author wrote is a layout
/// instruction instead of whitespace to collapse. Upstream does the same
/// (`wrapTextWithAnsi`, `packages/tui/src/utils.ts:843-866`), which is why the
/// `/help` legend — 20-odd pre-laid-out rows — no longer collapses into one
/// paragraph (LUM-1259 §2.5).
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for source_line in split_hard_lines(text) {
        lines.extend(wrap_single_line(source_line, width));
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Wrap one hard line.
///
/// A line that already fits is returned **verbatim**, keeping the indentation
/// and column alignment its author laid out — the same early return upstream's
/// `wrapSingleLine` makes (`packages/tui/src/utils.ts:873-876`). That early
/// return is what keeps a command-reference row such as
/// `"  /help     show this help text"` intact; the word-wrap below only ever
/// runs on a row that is genuinely too wide, and then it keeps the row's own
/// leading indent on its first output line (upstream's continuation lines are
/// flush left as well).
fn wrap_single_line(line: &str, width: usize) -> Vec<String> {
    if line.is_empty() {
        return vec![String::new()];
    }
    if width == 0 || display_width(line) <= width {
        return vec![line.to_string()];
    }
    if line.trim().is_empty() {
        // A run of indentation wider than the row is still a blank row; the
        // word-wrap has nothing to lay out (upstream returns `[line.trimEnd()]`
        // here, i.e. `[""]`).
        return vec![String::new()];
    }
    let indent: String = line.chars().take_while(|ch| ch.is_whitespace()).collect();
    let lines = wrap_words(line, width);
    match lines.split_first() {
        Some((first, rest)) if !indent.is_empty() => {
            let mut out = Vec::with_capacity(lines.len());
            out.push(format!("{indent}{first}"));
            out.extend(rest.iter().cloned());
            out
        }
        _ => lines,
    }
}

/// The word-wrap itself: greedily fill rows up to `width` **columns**
/// ([`crate::width`]), collapsing whitespace runs to a single space, with a
/// hard break for a word that is wider than the row.
///
/// Every CJK character is its own wrap token and carries no separator: a
/// script without inter-word spaces allows a break between any two adjacent
/// characters (upstream's second wrap-opportunity rule,
/// `splitIntoTokensWithAnsi` in `packages/tui/src/utils.ts:786`). Without it a
/// whole CJK sentence is one "word", so it could only ever be force-broken
/// instead of filling each row to the column budget.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let text = text.trim_start();
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;

    for word in split_words(text) {
        for (token, glue) in word_tokens(word) {
            let token_width = display_width(token);
            if token_width > width && !glue {
                // Flush whatever we have, then hard-wrap the long word.
                if !current.is_empty() {
                    lines.push(std::mem::take(&mut current));
                    current_width = 0;
                }
                for chunk in hard_wrap(token, width) {
                    lines.push(chunk);
                }
                continue;
            }
            // A CJK token is glued to its neighbours; everything else is a
            // fresh word and takes one separating space.
            let sep = if current.is_empty() || glue { 0 } else { 1 };
            if current_width + sep + token_width > width && !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                current.push_str(token);
                current_width = token_width;
            } else {
                if sep == 1 {
                    current.push(' ');
                    current_width += 1;
                }
                current.push_str(token);
                current_width += token_width;
            }
        }
    }

    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Split one whitespace-delimited word into `(token, is_cjk_char)` wrap
/// tokens.
///
/// Every CJK character becomes a token of its own — its boundary is a legal
/// break — while a run of non-CJK characters stays a single token, exactly
/// like upstream's `splitIntoTokensWithAnsi` (`packages/tui/src/utils.ts:786`)
/// flushes its pending word when it meets a CJK grapheme.
fn word_tokens(word: &str) -> Vec<(&str, bool)> {
    let mut out: Vec<(&str, bool)> = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in word.char_indices() {
        if !is_cjk_break(ch) {
            continue;
        }
        if start < idx {
            out.push((&word[start..idx], false));
        }
        out.push((&word[idx..idx + ch.len_utf8()], true));
        start = idx + ch.len_utf8();
    }
    if start < word.len() {
        out.push((&word[start..], false));
    }
    out
}

/// Split text into non-whitespace runs. The wrap function joins the
/// runs with a single ASCII space, so collapsing whitespace runs to
/// their own words produces the wrong output (e.g. `"a   b"` becomes
/// `"a   b"` instead of `"a b"`).
fn split_words(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut in_ws = bytes
        .first()
        .map(|b| b.is_ascii_whitespace())
        .unwrap_or(false);

    for (idx, byte) in bytes.iter().enumerate() {
        let ws = byte.is_ascii_whitespace();
        if ws != in_ws {
            if !in_ws {
                out.push(&text[start..idx]);
            }
            start = idx;
            in_ws = ws;
        }
    }
    if !in_ws && start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// Columns a string occupies — the crate-wide width rule
/// ([`crate::width`]). A CJK ideograph is two columns, an emoji two, a
/// combining mark none.
fn display_width(s: &str) -> usize {
    columns(s)
}

fn hard_wrap(word: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    for cluster in unicode_segmentation::UnicodeSegmentation::graphemes(word, true) {
        let glyph_width = grapheme_columns(cluster);
        // A single glyph wider than the row is emitted on its own row rather
        // than preceded by an empty one (upstream's `breakLongWord` does the
        // same: a 2-column glyph in a 1-column row overflows by one and is
        // still drawn, because no terminal can render it any narrower).
        // Iterating grapheme clusters keeps a ZWJ emoji or a base + mark
        // together on one row.
        if !current.is_empty() && current_width + glyph_width > width {
            out.push(std::mem::take(&mut current));
            current_width = 0;
        }
        current.push_str(cluster);
        current_width += glyph_width;
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Build the styled lines for an "Update Available" notice — a
/// [`crate::components::DynamicBorder`] divider, the bold "Update Available"
/// header, the `pi update` action line, an optional markdown release-note
/// body, the changelog link, and a closing border.
///
/// Mirrors
/// [`showNewVersionNotification`](https://github.com/badlogic/pi-mono/blob/main/packages/coding-agent/src/modes/interactive/interactive-mode.ts#L4285).
fn build_update_notice_lines(
    version: &str,
    note: Option<&str>,
    changelog_url: &str,
    app_name: &str,
    width: u16,
) -> Vec<StyledLine> {
    let mut out: Vec<StyledLine> = Vec::new();
    let w = width.max(1);
    let warning = ThemeColor::Warning;
    let accent = ThemeColor::Accent;
    let muted = ThemeColor::Muted;

    // Top divider.
    out.push(divider_line(w, warning));

    // Header line: bold "Update Available" (warning-coloured).
    out.push(vec![StyledSpan::new(
        "Update Available".to_string(),
        SpanStyle::fg(warning).bold(),
    )]);

    // Instruction line: "New version <v> is available. Run <app> update".
    let instruction = format!("New version {version} is available. Run ");
    let action = format!("{app_name} update");
    out.push(vec![
        StyledSpan::new(instruction, SpanStyle::fg(muted)),
        StyledSpan::new(action, SpanStyle::fg(accent)),
    ]);

    // Optional release-note body (rendered as plain wrapped text — the
    // TS path uses Markdown but the port keeps the simple form to avoid
    // a hard dependency on the markdown renderer for an offline notice).
    if let Some(note) = note.map(str::trim).filter(|note| !note.is_empty()) {
        out.push(blank_styled_line());
        for wrapped in wrap_text(note, w as usize) {
            out.push(vec![StyledSpan::new(wrapped, SpanStyle::fg(muted))]);
        }
        out.push(blank_styled_line());
    }

    // Changelog link line.
    out.push(vec![
        StyledSpan::new("Changelog: ".to_string(), SpanStyle::fg(muted)),
        StyledSpan::new(changelog_url.to_string(), SpanStyle::fg(accent)),
    ]);

    // Closing divider.
    out.push(divider_line(w, warning));
    out
}

/// Build the styled lines for a "Package Updates Available" notice.
///
/// Mirrors
/// [`showPackageUpdateNotification`](https://github.com/badlogic/pi-mono/blob/main/packages/coding-agent/src/modes/interactive/interactive-mode.ts#L4314):
/// border, bold header, "Package updates are available. Run `<app> update
/// --extensions`" instruction, a `- pkg` bullet list, and a closing border.
fn build_package_update_notice_lines(
    packages: &[String],
    app_name: &str,
    width: u16,
) -> Vec<StyledLine> {
    let mut out: Vec<StyledLine> = Vec::new();
    let w = width.max(1);
    let warning = ThemeColor::Warning;
    let accent = ThemeColor::Accent;
    let muted = ThemeColor::Muted;

    out.push(divider_line(w, warning));
    out.push(vec![StyledSpan::new(
        "Package Updates Available".to_string(),
        SpanStyle::fg(warning).bold(),
    )]);
    let instruction = "Package updates are available. Run ".to_string();
    let action = format!("{app_name} update --extensions");
    out.push(vec![
        StyledSpan::new(instruction, SpanStyle::fg(muted)),
        StyledSpan::new(action, SpanStyle::fg(accent)),
    ]);
    if !packages.is_empty() {
        out.push(vec![StyledSpan::new(
            "Packages:".to_string(),
            SpanStyle::fg(muted),
        )]);
        for pkg in packages {
            out.push(vec![StyledSpan::new(
                format!("- {pkg}"),
                SpanStyle::fg(muted),
            )]);
        }
    }
    out.push(divider_line(w, warning));
    out
}

/// One row of `─` glyphs in `color`, used by both notice builders.
fn divider_line(width: u16, color: ThemeColor) -> StyledLine {
    let w = width.max(1) as usize;
    vec![StyledSpan::new("─".repeat(w), SpanStyle::fg(color))]
}

/// One empty styled line — used to separate the header / body / link rows
/// of an Update Available notice.
fn blank_styled_line() -> StyledLine {
    vec![StyledSpan::new(String::new(), SpanStyle::PLAIN)]
}

/// Stamp every span of `lines` with the given background slot.
///
/// Used by [`MessageView::item_lines`] to match the upstream TS visual:
/// every user / custom-message body is wrapped in a `Box(paddingX, 1,
/// theme.bg(slot, …))`, which paints the entire block (including its
/// padding rows) with that background. The Rust port keeps its
/// prefix-and-wrap pipeline intact and applies the same effect at the
/// span level so the rendered bytes carry the right SGR codes.
///
/// Phase 6 / G7: this helper is now invoked through [`BoxLayout::with_bg`]
/// (see [`MessageView::item_lines`]); kept here as a single-line shortcut
/// for the few callers that only need a span-level stamp without a layout
/// wrapper (e.g. status-bar segments painted directly into a styled line).
#[allow(dead_code)]
fn paint_bg_lines(lines: &mut [StyledLine], slot: ThemeBg) {
    for line in lines.iter_mut() {
        for span in line.iter_mut() {
            span.style.bg = Some(slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_lines_includes_role_prefix() {
        let mut view = MessageView::new();
        view.push(MessageItem::user("hi"));
        view.push(MessageItem::assistant("hello"));
        let lines = view.render_lines(40);
        // The user block no longer carries a `> ` prefix (TS parity), and the
        // `Box(…, 1, …)` chrome brackets it with one bg-painted pad row.
        assert_eq!(lines[0].trim_end(), "");
        assert!(lines[1].starts_with("hi"));
        assert_eq!(lines[2].trim_end(), "");
        assert!(lines[3].starts_with("  "));
    }

    #[test]
    fn output_pad_zero_drops_the_role_prefix_and_uses_full_width() {
        let mut view = MessageView::new();
        view.push(MessageItem::assistant("hello"));
        view.set_output_pad(0);
        assert_eq!(view.output_pad(), 0);
        let lines = view.render_lines(40);
        assert!(lines.iter().any(|line| line.starts_with("hello")));
        view.set_output_pad(7);
        assert_eq!(view.output_pad(), 1);
        let lines = view.render_lines(40);
        assert!(lines.iter().any(|line| line.starts_with("  hello")));
    }

    #[test]
    fn a_late_renderer_can_still_write_into_a_finished_tool_block() {
        let mut view = MessageView::new();
        view.start_tool_execution("call-1", "widget", "{\"target\":\"a\"}");
        view.finish_tool_execution_with_lines("call-1", 12, "done", false, None);

        // The App painted the plain body; the extension's `renderResult`
        // lands a tick later and must find the row by call id even though the
        // stream entry is retired.
        assert!(view.attach_tool_body(
            "call-1",
            vec![vec![StyledSpan::new("RICH", SpanStyle::PLAIN)]]
        ));
        let item = view
            .items()
            .iter()
            .find(|item| item.role == Role::Tool)
            .expect("the tool row");
        let lines = item.tool_lines.as_ref().expect("body attached");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].iter().any(|span| span.text.contains("RICH")));

        // A call id the view never saw is a refusal, not a new row: a stale
        // write must not invent a block.
        assert!(!view.attach_tool_body(
            "never-seen",
            vec![vec![StyledSpan::new("X", SpanStyle::PLAIN)]]
        ));
        assert_eq!(view.len(), 1);
    }

    #[test]
    fn a_finished_tool_is_forgotten_once_no_renderer_can_want_it() {
        let mut view = MessageView::new();
        view.start_tool_execution("call-9", "widget", "{}");
        view.finish_tool_execution_with_lines("call-9", 3, "ok", false, None);
        assert!(view.forget_finished_tool("call-9"));
        // Forgotten means a later async write has nowhere to land, which is
        // the point: the row is complete and the map must not grow forever.
        assert!(!view.attach_tool_body(
            "call-9",
            vec![vec![StyledSpan::new("LATE", SpanStyle::PLAIN)]]
        ));
        assert!(!view.forget_finished_tool("call-9"));
    }

    #[test]
    fn an_in_flight_tool_header_is_writable_by_call_id() {
        let mut view = MessageView::new();
        view.start_tool_execution("call-3", "widget", "{}");
        assert_eq!(view.tool_stream_name("call-3").as_deref(), Some("widget"));
        assert_eq!(view.pending_tool_ids(), vec!["call-3".to_string()]);
        assert!(view.attach_tool_header(
            "call-3",
            vec![vec![StyledSpan::new("HDR", SpanStyle::PLAIN)]]
        ));
        // A finished block is not in `tool_streams`, so its header is written
        // by the result path; the in-flight-only write must refuse it.
        view.finish_tool_execution_with_lines("call-3", 1, "r", false, None);
        assert!(!view.attach_tool_header("call-3", vec![]));
        assert!(view.pending_tool_ids().is_empty());
    }

    #[test]
    fn streaming_assistant_appends_deltas_in_place() {
        let mut view = MessageView::new();
        view.begin_assistant_stream("gpt");
        view.append_assistant_delta("hel");
        view.append_assistant_delta("lo");
        view.end_assistant_stream();
        assert_eq!(view.len(), 1);
        let item = &view.items()[0];
        assert_eq!(item.text, "hello");
        assert_eq!(item.assistant_model.as_deref(), Some("gpt"));
        assert!(!item.streaming);
    }

    #[test]
    fn clear_resets_state() {
        let mut view = MessageView::new();
        view.push(MessageItem::user("a"));
        view.push(MessageItem::assistant("b"));
        view.clear();
        assert!(view.is_empty());
    }

    /// `scroll_to_top` stores `usize::MAX`; the visible window must resolve that
    /// sentinel to the head of the log instead of overflowing on the sum
    /// (LUM-1455 — a direct caller of this public API used to panic in a debug
    /// build).
    #[test]
    fn visible_lines_accept_the_scroll_to_top_sentinel() {
        let mut view = MessageView::new();
        for index in 0..40 {
            view.push(MessageItem::tool(format!("tool {index}")));
        }
        view.scroll_to_top();
        let total = view.line_count(40);
        assert!(total > 10);

        // Every tool block now opens with a `Box(…, 1, …)` pad row, so row 0
        // is blank and the first block's header lands on row 1.
        let (start, lines) = view.visible_lines(40, 10);
        assert_eq!(start, 0, "the sentinel means the top of the log");
        assert_eq!(lines.len(), 10);
        assert_eq!(plain_text(&lines[0]).trim_end(), "");
        assert!(
            plain_text(&lines[1]).contains("tool 0"),
            "{:?}",
            plain_text(&lines[1])
        );
    }

    #[test]
    fn push_tool_formats_call_and_result() {
        let mut view = MessageView::new();
        view.push_tool("read", "{\"path\":\"x\"}", "ok", false);
        assert!(view.items()[0].text.contains("[tool:read]"));
        assert!(view.items()[0].text.contains("{\"path\":\"x\"}"));
        assert!(view.items()[0].text.contains("→ ok"));
    }

    #[test]
    fn push_tool_error_uses_killed_message() {
        let mut view = MessageView::new();
        view.push_tool("read", "", "boom", true);
        assert!(view.items()[0].text.contains("error"));
        assert!(!view.items()[0].text.contains("→ "));
    }

    #[test]
    fn wrap_preserves_blank_lines() {
        let view = MessageView::new();
        let lines = view.render_lines(20);
        // Empty view yields one empty line.
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0], "");
    }

    #[test]
    fn hard_wraps_long_word() {
        let mut view = MessageView::new();
        view.push(MessageItem::user("x".repeat(50)));
        let lines = view.render_lines(10);
        // The first line fits at most 8 chars ("x" repeated), so the
        // body is broken across multiple lines. With the prefix gone
        // every content line is just the body itself; the two blank
        // `Box(…, 1, …)` pad rows bracket them.
        let content: Vec<&String> = lines.iter().filter(|l| !l.trim_end().is_empty()).collect();
        assert!(content.iter().all(|l| l.starts_with("x")));
        assert!(content.len() >= 5);
    }

    #[test]
    fn wrap_text_keeps_hard_line_breaks() {
        // The regression LUM-1259 §2.5 pinned: a pre-laid-out block must not be
        // re-flowed into one paragraph.
        let lines = wrap_text("a\nb\nc", 40);
        assert_eq!(lines, vec!["a", "b", "c"]);
    }

    #[test]
    fn wrap_text_splits_crlf_and_lone_cr_once() {
        assert_eq!(wrap_text("a\r\nb", 40), vec!["a", "b"]);
        assert_eq!(wrap_text("a\rb", 40), vec!["a", "b"]);
        // A trailing break is a real (empty) last row, matching upstream's
        // `split(/\r\n|\r|\n/)`.
        assert_eq!(wrap_text("a\n", 40), vec!["a", ""]);
    }

    #[test]
    fn wrap_text_keeps_blank_separator_rows() {
        let lines = wrap_text("head\n\ntail", 40);
        assert_eq!(lines, vec!["head", "", "tail"]);
    }

    #[test]
    fn wrap_text_passes_a_row_that_fits_through_verbatim() {
        // Indentation and the column run between command and description are
        // layout, not whitespace to collapse (upstream's `wrapSingleLine`
        // early return).
        let row = "  /help     show this help text";
        assert_eq!(wrap_text(row, 40), vec![row]);
    }

    #[test]
    fn wrap_text_wraps_an_over_long_row_and_keeps_its_indent() {
        let lines = wrap_text("  alpha beta gamma delta", 12);
        assert_eq!(lines, vec!["  alpha beta", "gamma delta"]);
        assert!(lines.iter().all(|line| display_width(line) <= 12));
    }

    #[test]
    fn wrap_text_of_a_whitespace_line_wider_than_the_row_is_blank() {
        assert_eq!(wrap_text("      ", 2), vec![""]);
        // …while one that fits is kept as-is.
        assert_eq!(wrap_text("    ", 4), vec!["    "]);
    }

    #[test]
    fn wrap_text_empty_input_is_one_blank_row() {
        assert_eq!(wrap_text("", 20), vec![""]);
    }

    /// Build a view with one tool block whose rich body is `count` styled
    /// lines, so the fold / expand assertions can count exact lines.
    fn view_with_tool_body(count: usize) -> MessageView {
        let mut view = MessageView::new();
        view.start_tool_execution("call-1", "bash", "{\"command\":\"echo hi\"}");
        let header = vec![vec![StyledSpan::new(
            "bash echo hi",
            SpanStyle::fg(ThemeColor::ToolTitle),
        )]];
        let body: Vec<StyledLine> = (0..count)
            .map(|idx| {
                vec![StyledSpan::new(
                    format!("body-{idx}"),
                    SpanStyle::fg(ThemeColor::ToolOutput),
                )]
            })
            .collect();
        view.finish_tool_execution_with_lines(
            "call-1",
            3,
            "body",
            false,
            Some(ToolBlock::new(header, body)),
        );
        view
    }

    #[test]
    fn collapsed_tool_block_keeps_the_header_head_and_a_hint() {
        let view = view_with_tool_body(20);
        let lines = view.render_lines(40);
        // Header + the head preview + the fold hint + the `Took Xs` footer,
        // between the two `Box(…, 1, …)` pad rows.
        assert_eq!(lines.len(), 5 + TOOL_PREVIEW_LINES);
        assert_eq!(lines[0].trim_end(), "");
        assert_eq!(lines[lines.len() - 1].trim_end(), "");
        // A1 — `BoxLayout::with_bg` now pads each row to the full width so the
        // tool bg fills every cell; the content comparison ignores the
        // trailing fill span.
        assert_eq!(lines[1].trim_end(), "* bash echo hi");
        // The preview is the *head* — upstream's `lines.slice(0, FALLBACK_PREVIEW_LINES)`
        // (`tool-execution.ts:163`) — and the hint follows the body.
        let preview: Vec<String> = lines[2..2 + TOOL_PREVIEW_LINES]
            .iter()
            .map(|s| s.trim_end().to_string())
            .collect();
        assert_eq!(
            preview,
            vec![
                "* body-0", "* body-1", "* body-2", "* body-3", "* body-4", "* body-5", "* body-6",
                "* body-7", "* body-8", "* body-9"
            ]
        );
        assert_eq!(
            lines[2 + TOOL_PREVIEW_LINES].trim_end(),
            "* … (+10 lines, Ctrl+O to expand)"
        );
        // Rich styling survives the fold, on both the header and the body.
        let styled = view.render_styled_lines(40);
        assert!(styled[1]
            .iter()
            .any(|span| span.style.fg == Some(ThemeColor::ToolTitle)));
        assert!(styled[2]
            .iter()
            .any(|span| span.style.fg == Some(ThemeColor::ToolOutput)));
    }

    #[test]
    fn a_self_owned_shell_keeps_the_prefix_background_and_fold_off() {
        let mut view = view_with_tool_body(20);
        assert!(view.set_tool_self_shell("call-1", true));
        let lines = view.render_lines(40);
        // The renderer owns the frame: no host `Box` pad rows, no `* `
        // gutter, no fold hint, and no `Took Xs` footer.
        assert_eq!(lines.len(), 1 + 20);
        assert_eq!(lines[0], "bash echo hi");
        assert_eq!(lines[1], "body-0");
        assert_eq!(lines[lines.len() - 1], "body-19");
        assert!(!lines.iter().any(|line| line.contains("Ctrl+O")));
        assert!(!lines.iter().any(|line| line.contains("Took")));
        // The host must not stamp a status background over the renderer's own
        // frame; a self shell paints none of its own here.
        let styled = view.render_styled_lines(40);
        assert!(
            styled.iter().flatten().all(|span| span.style.bg.is_none()),
            "a self-owned shell must not be tinted by the host"
        );
    }

    #[test]
    fn an_empty_self_owned_shell_takes_no_layout_space() {
        let mut view = MessageView::new();
        view.start_tool_execution("call-empty", "framed", "{}");
        assert!(view.set_tool_self_shell("call-empty", true));
        view.finish_tool_execution_with_lines("call-empty", 1, "ok", false, None);
        // No renderer lines yet: the row collapses to the view's single
        // blank fallback rather than the `[tool:…]` text, matching upstream's
        // `hideComponent` (`tool-execution.ts:397-399`).
        assert_eq!(view.render_lines(40), vec![String::new()]);
    }

    #[test]
    fn setting_a_tool_shell_on_an_unknown_call_id_is_a_no_op() {
        let mut view = MessageView::new();
        assert!(!view.set_tool_self_shell("never-seen", true));
        assert!(!view.set_tool_self_shell("never-seen", false));
    }

    #[test]
    fn tool_preview_lines_is_injectable_and_a_short_block_never_folds() {
        let mut view = view_with_tool_body(3);
        view.set_tool_preview_lines(10);
        assert_eq!(view.tool_preview_lines(), 10);
        let lines = view.render_lines(40);
        // Header + 3 body lines + the `Took Xs` footer, no fold hint, between
        // the two `Box(…, 1, …)` pad rows: the block fits the preview.
        assert_eq!(lines.len(), 7);
        assert!(!lines.iter().any(|line| line.contains("Ctrl+O")));
    }

    #[test]
    fn toggle_tools_expanded_reveals_every_line_and_clears_overrides() {
        let mut view = view_with_tool_body(20);
        assert!(!view.tools_expanded());
        // A per-block click expands just this block …
        assert_eq!(view.toggle_tool_at(0), Some(true));
        // Header + every body line + the `Took Xs` footer + the two
        // `Box(…, 1, …)` pad rows.
        assert_eq!(view.render_lines(40).len(), 24);
        // … the chord then toggles every block: global collapse wins, and the
        // overrides are cleared so the next chord really is global.
        assert!(view.toggle_tools_expanded());
        assert_eq!(view.render_lines(40).len(), 24);
        assert!(!view.toggle_tools_expanded());
        assert_eq!(view.render_lines(40).len(), 5 + TOOL_PREVIEW_LINES);
        assert!(view.toggle_tools_expanded());
        assert_eq!(view.render_lines(40).len(), 24);
    }

    #[test]
    fn toggle_tool_at_ignores_non_tool_items() {
        let mut view = MessageView::new();
        view.push(MessageItem::user("hello"));
        assert_eq!(view.toggle_tool_at(0), None);
        assert_eq!(view.toggle_tool_at(99), None);
    }

    #[test]
    fn item_index_at_line_maps_rows_to_items() {
        let mut view = MessageView::new();
        view.push(MessageItem::user("hello"));
        view.push(MessageItem::assistant("one\ntwo"));
        let ranges = view.item_line_ranges(40);
        assert_eq!(ranges.len(), 2);
        assert_eq!(view.item_index_at_line(0, 40), Some(0));
        assert_eq!(view.item_index_at_line(ranges[1].0, 40), Some(1));
        assert_eq!(view.item_index_at_line(ranges[1].1 - 1, 40), Some(1));
        assert_eq!(view.item_index_at_line(999, 40), None);
    }

    /// LUM-1469: the queued-messages block is upstream's `Spacer(1)` +
    /// one row per prompt + the hint row — zero rows when nothing is queued.
    #[test]
    fn pending_block_rows_follow_the_queue() {
        let mut view = MessageView::new();
        assert_eq!(view.pending_block_rows(), 0);
        assert!(view.pending_lines("Alt+Up").is_empty());
        view.push_pending(PendingMessageKind::Steer, "steer me");
        assert_eq!(view.pending_block_rows(), 3);
        view.push_pending(PendingMessageKind::FollowUp, "then me");
        assert_eq!(view.pending_block_rows(), 4);
        view.take_all_pending();
        assert_eq!(view.pending_block_rows(), 0);
    }

    /// The block's shape: blank spacer, `Steering:` rows, `Follow-up:` rows,
    /// then the hint — the order upstream builds (`interactive-mode.ts:4370-4383`).
    #[test]
    fn pending_lines_render_labels_then_the_dequeue_hint() {
        let mut view = MessageView::new();
        view.push_pending(PendingMessageKind::FollowUp, "follow me");
        view.push_pending(PendingMessageKind::Steer, "steer me");
        let lines = view.pending_lines("Alt+Up");
        let text: Vec<String> = lines.iter().map(|line| plain_text(line)).collect();
        assert_eq!(text[0], "");
        // Steering first, whatever the insertion order (delivery order).
        assert_eq!(text[1], "Steering: steer me");
        assert_eq!(text[2], "Follow-up: follow me");
        assert_eq!(text[3], "\u{21b3} Alt+Up to edit all queued messages");
    }

    /// A queued draft is one row: only the text before the first newline is
    /// kept, exactly like upstream's `TruncatedText(text, 1, 0)`.
    #[test]
    fn pending_lines_keep_only_the_first_line_of_a_draft() {
        let mut view = MessageView::new();
        view.push_pending(PendingMessageKind::Steer, "first\nsecond\nthird");
        let lines = view.pending_lines("Alt+Up");
        assert_eq!(plain_text(&lines[1]), "Steering: first");
        assert_eq!(lines.len(), 3);
    }

    /// An unbound `app.message.dequeue` must not leave a dead chord on the
    /// hint row (the rule LUM-1447 set for every other hint surface).
    #[test]
    fn the_dequeue_hint_drops_an_unbound_chord() {
        let mut view = MessageView::new();
        view.push_pending(PendingMessageKind::Steer, "queued");
        let lines = view.pending_lines("");
        assert_eq!(
            plain_text(lines.last().expect("hint row")),
            "\u{21b3} to edit all queued messages"
        );
    }

    /// The layout cache's contract, pinned end to end: a knob move after a
    /// cached frame must be served fresh, a mutation must only rewrite the
    /// item it touched, and the two widths the App alternates between must
    /// never contaminate each other. A mutator that skips invalidation makes
    /// the first assertion fail; a stale per-item entry makes the second.
    #[test]
    fn a_cached_frame_is_never_served_after_what_decides_layout_moves() {
        let body = "## Heading\n\nA **marked** up paragraph long enough to wrap at forty columns.";
        let mut view = MessageView::new().with_markdown(true);
        view.push(MessageItem::assistant(body));
        view.push(MessageItem::tool(
            (0..20)
                .map(|n| format!("tool output line {n}"))
                .collect::<Vec<_>>()
                .join("\n"),
        ));

        // Warm the cache at both widths, then move a knob the frame carries:
        // markdown off must change what the assistant item lays out to.
        let markdown_on = view.render_styled_lines(80);
        let _narrow = view.render_styled_lines(40);
        view.set_markdown(false);
        let markdown_off = view.render_styled_lines(80);
        assert_ne!(
            markdown_on, markdown_off,
            "a knob move must invalidate the cached frame"
        );

        // Moving the knob back restores the original frame byte for byte —
        // the same slot is reused, not re-laid-out from scratch.
        view.set_markdown(true);
        assert_eq!(markdown_on, view.render_styled_lines(80));

        // A mutation rewrites only its item: warm again, append a delta to
        // the streaming item, and the untouched item's lines stay identical.
        view.begin_assistant_stream("faux");
        view.append_assistant_delta("tail text appended by the stream. ");
        let before = view.render_styled_lines(80);
        let first_before = before[0].clone();
        view.append_assistant_delta("more prose so the last item wraps differently.");
        let after = view.render_styled_lines(80);
        assert_ne!(before, after, "a delta must invalidate its item");
        assert_eq!(
            first_before, after[0],
            "the untouched head item must be byte-identical"
        );

        // Clear drops every item: the next frame must not let an entry keyed
        // by index answer for a different item's lines.
        view.clear();
        view.push(MessageItem::user("fresh"));
        let cleared = view.render_styled_lines(80);
        assert!(
            cleared
                .iter()
                .any(|line| plain_text(line).contains("fresh")),
            "after clear the log must lay out its new contents"
        );

        // The two widths the App alternates between (full width for the
        // scrollbar, one column less for the paint) stay independent: each
        // must equal what a fresh view produces at that width.
        let warm_80 = view.render_styled_lines(80);
        let warm_40 = view.render_styled_lines(40);
        let mut fresh = MessageView::new();
        fresh.push(MessageItem::user("fresh"));
        assert_eq!(warm_80, fresh.render_styled_lines(80));
        assert_eq!(warm_40, fresh.render_styled_lines(40));
    }

    /// A stub transformer that prefixes every body it sees with the slot
    /// kind it was invoked for, so an assertion can tell the assistant path
    /// from the thinking path without reading the body.
    #[derive(Debug)]
    struct PrefixTransformer {
        marker: &'static str,
    }

    impl crate::components::markdown::MarkdownTransformer for PrefixTransformer {
        fn transform_markdown(
            &self,
            markdown: &str,
            kind: crate::components::markdown::MarkdownMessageKind,
            _is_streaming: bool,
            _available_width: usize,
        ) -> String {
            format!("{}:{}:{}", self.marker, kind.as_str(), markdown)
        }
    }

    /// The chain sits between the item and the markdown renderer on both
    /// paths that read it — the assistant body and the visible thinking
    /// section — and swapping it invalidates the cached frame, because the
    /// transformer is an `Arc` the knob comparison cannot see.
    #[test]
    fn a_markdown_transformer_runs_before_the_renderer_on_both_markdown_paths() {
        let mut view = MessageView::new().with_markdown(true);
        view.push(MessageItem::assistant("body text"));
        let plain = view.render_styled_lines(80);

        // The body passes through the chain before the renderer: the
        // marker and the assistant kind are both in the drawn text.
        view.set_markdown_transformer(Some(Arc::new(PrefixTransformer { marker: "xform" })));
        let transformed = view.render_styled_lines(80);
        assert_ne!(plain, transformed, "a registered transformer must show");
        assert!(
            transformed
                .iter()
                .any(|line| plain_text(line).contains("xform:assistant:body text")),
            "the body renders the transformer's output, got {transformed:?}"
        );

        // The visible thinking section goes through the same chain under
        // the `assistant-thinking` kind, which is what upstream names that
        // slot in the transform context.
        let mut thinking_view = MessageView::new().with_markdown(true);
        let mut item = MessageItem::assistant("answer");
        item.thinking = "reasoning text".to_string();
        thinking_view.push(item);
        thinking_view
            .set_markdown_transformer(Some(Arc::new(PrefixTransformer { marker: "xform" })));
        let thinking = thinking_view.render_styled_lines(80);
        assert!(
            thinking
                .iter()
                .any(|line| plain_text(line).contains("xform:assistant-thinking:reasoning text")),
            "the thinking section renders through the chain too, got {thinking:?}"
        );

        // Swapping the transformer for a different one must move the frame:
        // the Arc has no value equality, so the setter invalidates the
        // cache instead.
        view.set_markdown_transformer(Some(Arc::new(PrefixTransformer { marker: "other" })));
        let swapped = view.render_styled_lines(80);
        assert!(
            swapped
                .iter()
                .any(|line| plain_text(line).contains("other:assistant:body text")),
            "the new transformer's output, not the cached old one"
        );

        // Removing it restores the untransformed frame byte for byte.
        view.set_markdown_transformer(None);
        assert_eq!(plain, view.render_styled_lines(80));
    }

    /// A stub renderer handing one fixed diagram back, the shape the
    /// driver's `GrokMermaidRenderer` presents through the trait.
    #[derive(Debug)]
    struct FixedMermaid {
        art: crate::components::markdown::MermaidArt,
    }

    impl MermaidRenderer for FixedMermaid {
        fn render_mermaid(
            &self,
            _source: &str,
            available_width: usize,
            _theme: &Theme,
        ) -> Option<crate::components::markdown::MermaidArt> {
            if self.art.width <= available_width {
                Some(self.art.clone())
            } else {
                None
            }
        }
    }

    /// The renderer is injected on the live view — the join the
    /// interactive loop makes at startup — and a ```mermaid fence in an
    /// assistant body then draws the diagram instead of the fence text.
    /// This is the view-level half of the seam: the component-level
    /// wrapping lives in `tests/markdown_mermaid.rs`.
    #[test]
    fn an_injected_mermaid_renderer_replaces_the_fence_in_an_assistant_body() {
        let body = "before\n\n```mermaid\ngraph TD; A-->B;\n```\n\nafter";
        let mut view = MessageView::new().with_markdown(true);
        view.set_theme(Some(Arc::new(
            crate::theme::builtin_theme("dark", crate::theme::ColorMode::TrueColor)
                .expect("builtin theme"),
        )));
        view.push(MessageItem::assistant(body));

        // Without the renderer the fence body is the text on screen.
        let plain = view.render_styled_lines(80);
        assert!(
            plain
                .iter()
                .any(|line| plain_text(line).contains("graph TD")),
            "the fence body renders as a code block"
        );

        // With it, the diagram rows replace the fence body and the
        // surrounding prose stays.
        view.set_mermaid(Some(Arc::new(FixedMermaid {
            art: crate::components::markdown::MermaidArt {
                plain: vec!["╭─╮".to_string(), "│A│".to_string(), "╰─╯".to_string()],
                styled: vec![
                    vec![crate::components::markdown::MermaidSpan::border("╭─╮")],
                    vec![crate::components::markdown::MermaidSpan::border("│A│")],
                    vec![crate::components::markdown::MermaidSpan::border("╰─╯")],
                ],
                width: 3,
                warnings: Vec::new(),
            },
        })));
        let drawn = view.render_styled_lines(80);
        assert!(
            drawn.iter().any(|line| plain_text(line).contains("│A│")),
            "the diagram draws in place of the fence, got {drawn:?}"
        );
        assert!(
            !drawn
                .iter()
                .any(|line| plain_text(line).contains("graph TD")),
            "the fence body no longer renders"
        );
        assert!(
            drawn.iter().any(|line| plain_text(line).contains("before"))
                && drawn.iter().any(|line| plain_text(line).contains("after")),
            "the prose around the fence is untouched"
        );
    }
}
