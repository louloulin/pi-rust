//! The `/llama` manager screens (upstream `extensions/llama/ui.ts`).
//!
//! Two layers:
//!
//! * [`LlamaView`] is a `pi_tui` [`Component`]: one framed screen at a time
//!   (model list, option list, Hugging Face search, status, progress). It
//!   never awaits; user decisions leave it as [`ViewEvent`]s on a channel.
//!   [`LlamaViewHandle`] is the cloneable, `Send + Sync` wrapper a host mounts.
//! * [`LlamaUi`] is the async driver over a handle: `show_models`, `select`,
//!   `confirm`, `connection_error`, `search_models` (500 ms debounce, per-query
//!   cache, in-flight search cancelled by newer input), `show_status`, and
//!   [`LlamaUi::run_with_progress`] (stop key -> confirm -> cancel).
//!
//! The screens are built from `pi_tui::SelectList` and
//! `pi_tui::InputComponent`; key decisions go through the configurable
//! `tui.select.*` keybindings.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use pi_tui::{
    components::input::InputComponent, fuzzy_filter, get_keybindings, Component, InputEvent, Key,
    SelectItem, SelectList, SelectListLayoutOptions, SelectListTheme, SpanStyle, StyledLine,
    StyledSpan, ThemeColor,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio_util::sync::CancellationToken;

use super::client::{LlamaModelInfo, LlamaProgress, OnProgress};
use super::huggingface::HuggingFaceModel;

/// Value of the "Download model…" row (cannot collide with a model id).
const DOWNLOAD_VALUE: &str = "\0download";
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(500);
const PROGRESS_BAR_WIDTH: usize = 40;
const MIN_QUERY_LEN: usize = 2;
const SEARCH_MAX_VISIBLE: usize = 10;

/// What the model screen resolved to.
#[derive(Debug, Clone, PartialEq)]
pub enum LlamaManagerAction {
    /// Load or unload this model.
    Model(Box<LlamaModelInfo>),
    /// Start a Hugging Face download.
    Download,
    /// Leave the manager.
    Close,
}

/// A user decision reported by the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewEvent {
    /// A model row was chosen (its id).
    Model(String),
    /// "Download model…" was chosen.
    Download,
    /// The model screen was cancelled.
    Close,
    /// An option list resolved (`None` = cancelled).
    Choice(Option<String>),
    /// The search query changed (already trimmed, at least 2 characters).
    SearchQuery(String),
    /// The search screen resolved (`None` = cancelled).
    SearchPicked(Option<String>),
    /// The cancel key was pressed on the progress screen.
    ProgressStop,
}

/// What the progress screen shows.
#[derive(Debug, Clone, PartialEq)]
pub struct ProgressState {
    /// Screen title.
    pub title: String,
    /// Model being loaded or downloaded.
    pub model: String,
    /// Latest progress report.
    pub progress: LlamaProgress,
}

/// `32k` style context size, from runtime metadata or the launch arguments.
pub fn context_label(model: &LlamaModelInfo) -> Option<String> {
    let format = |n: u64| {
        if n >= 1000 {
            format!("{}k", (n as f64 / 1000.0).round() as u64)
        } else {
            n.to_string()
        }
    };
    let meta = model.meta.as_ref();
    if let Some(n) = meta
        .and_then(|m| m.n_ctx)
        .filter(|n| *n > 0)
        .or_else(|| meta.and_then(|m| m.n_ctx_train).filter(|n| *n > 0))
    {
        return Some(format(n));
    }
    model.status.args.windows(2).find_map(|pair| {
        matches!(pair[0].as_str(), "--ctx-size" | "-c" | "-ctx")
            .then(|| pair[1].parse::<u64>().ok().filter(|n| *n > 0))
            .flatten()
            .map(format)
    })
}

/// The dim second column of a model row.
pub fn model_description(model: &LlamaModelInfo) -> String {
    let mut details: Vec<String> = Vec::new();
    let loaded = matches!(model.status.value.as_str(), "loaded" | "sleeping");
    if loaded {
        details.push("loaded".to_string());
    } else if model.status.value != "unloaded" {
        details.push(model.status.value.clone());
    }
    if loaded {
        if let Some(context) = context_label(model) {
            details.push(format!("{context} context"));
        }
    }
    details.join(" \u{b7} ")
}

/// `1.2M` / `45k` / `812` download counts.
pub fn compact_count(value: u64) -> String {
    let one_decimal = |n: f64, big: bool, suffix: &str| {
        if big {
            format!("{:.0}{suffix}", n)
        } else {
            format!("{:.1}{suffix}", n)
        }
    };
    if value >= 1_000_000 {
        one_decimal(value as f64 / 1_000_000.0, value >= 10_000_000, "M")
    } else if value >= 1_000 {
        one_decimal(value as f64 / 1_000.0, value >= 100_000, "k")
    } else {
        value.to_string()
    }
}

/// Loaded models first, then by id.
pub fn sort_models(models: &[LlamaModelInfo]) -> Vec<LlamaModelInfo> {
    let mut sorted = models.to_vec();
    sorted.sort_by(|a, b| {
        let loaded = |m: &LlamaModelInfo| u8::from(m.status.value == "loaded");
        loaded(b).cmp(&loaded(a)).then_with(|| a.id.cmp(&b.id))
    });
    sorted
}

fn model_items(sorted: &[LlamaModelInfo]) -> Vec<SelectItem> {
    let mut items: Vec<SelectItem> = sorted
        .iter()
        .map(|m| SelectItem::new(m.id.clone(), m.id.clone()).with_description(model_description(m)))
        .collect();
    items.push(
        SelectItem::new(DOWNLOAD_VALUE, "Download model\u{2026}")
            .with_description("Hugging Face owner/repository[:quant]"),
    );
    items
}

/// `owner/repo` or `owner/repo:quant` typed verbatim (no spaces).
pub fn is_exact_model_reference(query: &str) -> bool {
    let Some((owner, rest)) = query.split_once('/') else {
        return false;
    };
    let (repo, quant) = match rest.split_once(':') {
        Some((repo, quant)) => (repo, Some(quant)),
        None => (rest, None),
    };
    let clean = |s: &str| !s.is_empty() && !s.chars().any(char::is_whitespace);
    clean(owner)
        && !owner.contains('/')
        && clean(repo)
        && quant.is_none_or(|q| clean(q) && !q.contains(':'))
}

/// The bar line of the progress screen.
pub fn progress_bar(ratio: f64) -> String {
    let ratio = ratio.clamp(0.0, 1.0);
    let filled = (ratio * PROGRESS_BAR_WIDTH as f64).round() as usize;
    format!(
        "{}{} {}%",
        "\u{2588}".repeat(filled),
        "\u{2500}".repeat(PROGRESS_BAR_WIDTH - filled),
        (ratio * 100.0).round() as u32
    )
}

fn line(text: impl Into<String>, style: SpanStyle) -> StyledLine {
    vec![StyledSpan::new(text.into(), style)]
}

fn frame(width: u16, title: &str, body: Vec<StyledLine>, footer: Option<&str>) -> Vec<StyledLine> {
    let border = line(
        "\u{2500}".repeat(usize::from(width)),
        SpanStyle::fg(ThemeColor::Accent),
    );
    let mut out = vec![border.clone()];
    for title_line in title.lines() {
        out.push(line(
            format!(" {title_line}"),
            SpanStyle::fg(ThemeColor::Accent).bold(),
        ));
    }
    out.extend(body);
    if let Some(footer) = footer {
        out.push(Vec::new());
        out.push(line(format!(" {footer}"), SpanStyle::fg(ThemeColor::Dim)));
    }
    out.push(border);
    out
}

fn matches_binding(key: Key, id: &str) -> bool {
    get_keybindings().matches(&InputEvent::Key(key), id)
}

/// Hugging Face search screen state.
struct SearchScreen {
    input: InputComponent,
    results: Vec<HuggingFaceModel>,
    filtered: Vec<HuggingFaceModel>,
    selected: usize,
    query: String,
    status: String,
}

impl SearchScreen {
    fn new() -> Self {
        let mut input = InputComponent::new();
        input.focused = true;
        Self {
            input,
            results: Vec::new(),
            filtered: Vec::new(),
            selected: 0,
            query: String::new(),
            status: "Type at least 2 characters".to_string(),
        }
    }

    fn refilter(&mut self) {
        self.filtered = if self.query.is_empty() {
            self.results.clone()
        } else {
            let keep: Vec<String> = fuzzy_filter(&self.results, &self.query, |m| m.id.clone())
                .into_iter()
                .map(|m| m.id.clone())
                .collect();
            self.results
                .iter()
                .filter(|m| keep.contains(&m.id))
                .cloned()
                .collect()
        };
        self.selected = self.selected.min(self.filtered.len().saturating_sub(1));
    }

    fn render(&self, width: u16) -> Vec<StyledLine> {
        let mut body = vec![
            line(
                " Model name or owner/repository[:quant]",
                SpanStyle::fg(ThemeColor::Dim),
            ),
            Vec::new(),
        ];
        body.extend(self.input.render(width));
        body.push(Vec::new());
        let total = self.filtered.len();
        let start = self
            .selected
            .saturating_sub(SEARCH_MAX_VISIBLE / 2)
            .min(total.saturating_sub(SEARCH_MAX_VISIBLE));
        let end = (start + SEARCH_MAX_VISIBLE).min(total);
        for (index, model) in self.filtered.iter().enumerate().take(end).skip(start) {
            let details = format!("{} downloads", compact_count(model.downloads));
            if index == self.selected {
                body.push(line(
                    format!("\u{2192} {}  {details}", model.id),
                    SpanStyle::fg(ThemeColor::Accent),
                ));
            } else {
                body.push(vec![
                    StyledSpan::new(format!("  {}", model.id), SpanStyle::PLAIN),
                    StyledSpan::new(format!("  {details}"), SpanStyle::fg(ThemeColor::Muted)),
                ]);
            }
        }
        if start > 0 || end < total {
            body.push(line(
                format!("  ({}/{total})", self.selected + 1),
                SpanStyle::fg(ThemeColor::Dim),
            ));
        }
        if total == 0 || self.status == SEARCHING {
            body.push(line(
                format!("  {}", self.status),
                SpanStyle::fg(ThemeColor::Dim),
            ));
        }
        body
    }
}

const SEARCHING: &str = "Searching Hugging Face\u{2026}";

enum Screen {
    Loading,
    Models {
        server_url: String,
        list: SelectList,
    },
    Choice {
        title: String,
        list: SelectList,
    },
    Search(SearchScreen),
    Status {
        title: String,
        message: String,
    },
    Progress(ProgressState),
}

/// The framed screen currently shown. See the module docs.
pub struct LlamaView {
    screen: Screen,
    events: UnboundedSender<ViewEvent>,
}

impl LlamaView {
    fn new(events: UnboundedSender<ViewEvent>) -> Self {
        Self {
            screen: Screen::Loading,
            events,
        }
    }

    fn emit(&self, event: ViewEvent) {
        let _ = self.events.send(event);
    }
}

impl Component for LlamaView {
    fn render(&self, width: u16) -> Vec<StyledLine> {
        let muted = SpanStyle::fg(ThemeColor::Muted);
        match &self.screen {
            Screen::Loading => frame(
                width,
                "llama.cpp models",
                vec![line(" Loading\u{2026}", muted), Vec::new()],
                None,
            ),
            Screen::Models { server_url, list } => {
                let mut body = vec![
                    line(format!(" {server_url}"), SpanStyle::fg(ThemeColor::Dim)),
                    Vec::new(),
                ];
                body.extend(list.render(width));
                frame(
                    width,
                    "llama.cpp models",
                    body,
                    Some("Enter load/unload/download \u{2022} Esc close"),
                )
            }
            Screen::Choice { title, list } => {
                let mut body = vec![Vec::new()];
                body.extend(list.render(width));
                frame(width, title, body, Some("Enter select \u{2022} Esc cancel"))
            }
            Screen::Search(search) => frame(
                width,
                "Download model",
                {
                    let mut body = vec![Vec::new()];
                    body.extend(search.render(width));
                    body
                },
                Some("Enter select \u{2022} Esc back"),
            ),
            Screen::Status { title, message } => frame(
                width,
                title,
                vec![Vec::new(), line(format!(" {message}"), muted)],
                None,
            ),
            Screen::Progress(state) => {
                let mut body = vec![
                    line(format!(" {}", state.model), SpanStyle::fg(ThemeColor::Text)),
                    Vec::new(),
                    line(format!(" {}", state.progress.message), muted),
                ];
                if let Some(ratio) = state.progress.ratio {
                    body.push(line(
                        format!(" {}", progress_bar(ratio)),
                        SpanStyle::fg(ThemeColor::Accent),
                    ));
                }
                if let Some(detail) = &state.progress.detail {
                    body.push(line(format!(" {detail}"), SpanStyle::fg(ThemeColor::Dim)));
                }
                frame(width, &state.title, body, Some("Esc stop"))
            }
        }
    }

    fn handle_input(&mut self, key: Key) -> bool {
        match &mut self.screen {
            Screen::Models { list, .. } | Screen::Choice { list, .. } => list.handle_input(key),
            Screen::Progress(_) => {
                if matches_binding(key, "tui.select.cancel") {
                    self.emit(ViewEvent::ProgressStop);
                    true
                } else {
                    false
                }
            }
            Screen::Search(search) => {
                if matches_binding(key, "tui.select.up") {
                    if !search.filtered.is_empty() {
                        search.selected = search
                            .selected
                            .checked_sub(1)
                            .unwrap_or(search.filtered.len() - 1);
                    }
                    return true;
                }
                if matches_binding(key, "tui.select.down") {
                    if !search.filtered.is_empty() {
                        search.selected = (search.selected + 1) % search.filtered.len();
                    }
                    return true;
                }
                if matches_binding(key, "tui.select.confirm") {
                    let picked = if is_exact_model_reference(&search.query) {
                        Some(search.query.clone())
                    } else {
                        search.filtered.get(search.selected).map(|m| m.id.clone())
                    };
                    if let Some(picked) = picked {
                        self.emit(ViewEvent::SearchPicked(Some(picked)));
                    }
                    return true;
                }
                if matches_binding(key, "tui.select.cancel") {
                    self.emit(ViewEvent::SearchPicked(None));
                    return true;
                }
                search.input.handle_input(key);
                let query = search.input.get_value().trim().to_string();
                if query != search.query {
                    search.query = query.clone();
                    if query.chars().count() < MIN_QUERY_LEN {
                        search.status = "Type at least 2 characters".to_string();
                        search.refilter();
                    } else {
                        self.emit(ViewEvent::SearchQuery(query));
                    }
                }
                true
            }
            Screen::Loading | Screen::Status { .. } => false,
        }
    }
}

/// Cloneable, thread-safe wrapper a host mounts as a `Component`.
#[derive(Clone)]
pub struct LlamaViewHandle {
    inner: Arc<Mutex<LlamaView>>,
}

impl LlamaViewHandle {
    fn with<R>(&self, f: impl FnOnce(&mut LlamaView) -> R) -> R {
        f(&mut self.inner.lock())
    }
}

impl Component for LlamaViewHandle {
    fn render(&self, width: u16) -> Vec<StyledLine> {
        self.inner.lock().render(width)
    }

    fn handle_input(&mut self, key: Key) -> bool {
        self.inner.lock().handle_input(key)
    }
}

type SearchFuture =
    std::pin::Pin<Box<dyn Future<Output = Result<Vec<HuggingFaceModel>, String>> + Send>>;

/// Outcome of [`LlamaUi::run_with_progress`].
#[derive(Debug, PartialEq)]
pub enum ProgressOutcome<T> {
    /// The user stopped the operation (after confirming).
    Cancelled,
    /// The operation finished.
    Completed(T),
}

/// The async driver over a [`LlamaView`].
pub struct LlamaUi {
    handle: LlamaViewHandle,
    events: UnboundedReceiver<ViewEvent>,
    models: HashMap<String, LlamaModelInfo>,
    search_cache: HashMap<String, Vec<HuggingFaceModel>>,
}

impl LlamaUi {
    /// A view to mount and the driver that talks to it.
    pub fn new() -> (LlamaViewHandle, LlamaUi) {
        let (tx, rx) = unbounded_channel();
        let handle = LlamaViewHandle {
            inner: Arc::new(Mutex::new(LlamaView::new(tx))),
        };
        let ui = LlamaUi {
            handle: handle.clone(),
            events: rx,
            models: HashMap::new(),
            search_cache: HashMap::new(),
        };
        (handle, ui)
    }

    fn set_screen(&mut self, screen: Screen) {
        // Decisions made on the previous screen are stale now.
        while self.events.try_recv().is_ok() {}
        self.handle.with(|view| view.screen = screen);
    }

    fn list(items: Vec<SelectItem>, layout: Option<SelectListLayoutOptions>) -> SelectList {
        let list = SelectList::new(
            items.clone(),
            items.len().min(12),
            SelectListTheme::default(),
        );
        match layout {
            Some(layout) => list.with_layout(layout),
            None => list,
        }
    }

    /// The model list (loaded first) with the download row.
    pub async fn show_models(
        &mut self,
        server_url: &str,
        models: &[LlamaModelInfo],
    ) -> LlamaManagerAction {
        let sorted = sort_models(models);
        self.models = sorted.iter().map(|m| (m.id.clone(), m.clone())).collect();
        let mut list = Self::list(
            model_items(&sorted),
            Some(SelectListLayoutOptions {
                min_primary_column_width: Some(36),
                max_primary_column_width: Some(56),
                ..SelectListLayoutOptions::default()
            }),
        );
        let on_select = self.handle.inner.lock().events.clone();
        let on_cancel = on_select.clone();
        list.on_select = Some(Box::new(move |item| {
            let _ = on_select.send(if item.value == DOWNLOAD_VALUE {
                ViewEvent::Download
            } else {
                ViewEvent::Model(item.value)
            });
        }));
        list.on_cancel = Some(Box::new(move || {
            let _ = on_cancel.send(ViewEvent::Close);
        }));
        self.set_screen(Screen::Models {
            server_url: server_url.to_string(),
            list,
        });
        loop {
            match self.events.recv().await {
                Some(ViewEvent::Model(id)) => {
                    if let Some(model) = self.models.get(&id) {
                        return LlamaManagerAction::Model(Box::new(model.clone()));
                    }
                }
                Some(ViewEvent::Download) => return LlamaManagerAction::Download,
                Some(ViewEvent::Close) | None => return LlamaManagerAction::Close,
                Some(_) => {}
            }
        }
    }

    /// A titled option list; `None` when cancelled.
    pub async fn select(&mut self, title: &str, options: &[&str]) -> Option<String> {
        let items = options.iter().map(|o| SelectItem::new(*o, *o)).collect();
        let mut list = Self::list(items, None);
        let on_select = self.handle.inner.lock().events.clone();
        let on_cancel = on_select.clone();
        list.on_select = Some(Box::new(move |item| {
            let _ = on_select.send(ViewEvent::Choice(Some(item.value)));
        }));
        list.on_cancel = Some(Box::new(move || {
            let _ = on_cancel.send(ViewEvent::Choice(None));
        }));
        self.set_screen(Screen::Choice {
            title: title.to_string(),
            list,
        });
        loop {
            match self.events.recv().await {
                Some(ViewEvent::Choice(choice)) => return choice,
                None => return None,
                Some(_) => {}
            }
        }
    }

    /// Yes/No.
    pub async fn confirm(&mut self, title: &str, message: &str) -> bool {
        self.select(&format!("{title}\n{message}"), &["Yes", "No"])
            .await
            .as_deref()
            == Some("Yes")
    }

    /// "llama.cpp unavailable": retry or close.
    pub async fn connection_error(&mut self, server_url: &str, message: &str) -> ConnectionChoice {
        let title = format!("llama.cpp unavailable\n{server_url}\n\n{message}");
        match self.select(&title, &["Retry", "Close"]).await.as_deref() {
            Some("Retry") => ConnectionChoice::Retry,
            _ => ConnectionChoice::Close,
        }
    }

    /// A non-interactive screen.
    pub fn show_status(&mut self, title: &str, message: &str) {
        self.set_screen(Screen::Status {
            title: title.to_string(),
            message: message.to_string(),
        });
    }

    /// The Hugging Face search screen. Returns the chosen `owner/repo[:quant]`
    /// (the typed text when it is one, else the selected hit); `None` when
    /// cancelled. A query is searched 500 ms after the last keystroke, results
    /// are cached per lowercase query, and a newer query drops the search in
    /// flight.
    pub async fn search_models<F>(&mut self, search: F) -> Option<String>
    where
        F: Fn(String) -> SearchFuture,
    {
        self.set_screen(Screen::Search(SearchScreen::new()));
        let mut debounce: Option<(String, tokio::time::Instant)> = None;
        let mut in_flight: Option<(String, SearchFuture)> = None;
        loop {
            let deadline = debounce.as_ref().map(|(_, at)| *at);
            tokio::select! {
                event = self.events.recv() => match event {
                    Some(ViewEvent::SearchPicked(picked)) => return picked,
                    None => return None,
                    Some(ViewEvent::SearchQuery(query)) => {
                        debounce = None;
                        in_flight = None;
                        if let Some(cached) = self.search_cache.get(&query.to_lowercase()).cloned() {
                            self.apply_search(&query, Ok(cached));
                        } else {
                            self.handle.with(|view| {
                                if let Screen::Search(s) = &mut view.screen {
                                    s.status = SEARCHING.to_string();
                                    s.refilter();
                                }
                            });
                            debounce = Some((query, tokio::time::Instant::now() + SEARCH_DEBOUNCE));
                        }
                    }
                    Some(_) => {}
                },
                _ = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() => {
                    if let Some((query, _)) = debounce.take() {
                        in_flight = Some((query.clone(), search(query)));
                    }
                }
                result = async { in_flight.as_mut().unwrap().1.as_mut().await }, if in_flight.is_some() => {
                    let (query, _) = in_flight.take().unwrap();
                    if let Ok(results) = &result {
                        self.search_cache.insert(query.to_lowercase(), results.clone());
                    }
                    self.apply_search(&query, result);
                }
            }
        }
    }

    fn apply_search(&mut self, query: &str, result: Result<Vec<HuggingFaceModel>, String>) {
        self.handle.with(|view| {
            let Screen::Search(s) = &mut view.screen else {
                return;
            };
            if s.query != query {
                return;
            }
            match result {
                Ok(results) => {
                    s.status = if results.is_empty() {
                        "No GGUF models found".to_string()
                    } else {
                        String::new()
                    };
                    s.results = results;
                    s.selected = 0;
                }
                Err(message) => {
                    s.results = Vec::new();
                    s.status = message;
                }
            }
            s.refilter();
        });
    }

    /// Run `run` while the progress screen shows its reports. The cancel key
    /// asks `cancel_title`/`cancel_message`; on yes, `cancel` runs, the token
    /// fires, and the run is awaited before returning
    /// [`ProgressOutcome::Cancelled`]. A run error is returned as `Err`.
    pub async fn run_with_progress<T, Fut, Cancel, CancelFut>(
        &mut self,
        title: &str,
        model: &str,
        initial_message: &str,
        cancel_prompt: (&str, &str),
        run: impl FnOnce(CancellationToken, OnProgress) -> Fut,
        cancel: Cancel,
    ) -> Result<ProgressOutcome<T>, String>
    where
        Fut: Future<Output = Result<T, String>>,
        Cancel: FnOnce() -> CancelFut,
        CancelFut: Future<Output = Result<(), String>>,
    {
        let token = CancellationToken::new();
        let state = ProgressState {
            title: title.to_string(),
            model: model.to_string(),
            progress: LlamaProgress {
                message: initial_message.to_string(),
                ratio: None,
                detail: None,
            },
        };
        let handle = self.handle.clone();
        let on_progress: OnProgress = Arc::new({
            let title = title.to_string();
            let model = model.to_string();
            move |progress| {
                handle.with(|view| {
                    if matches!(view.screen, Screen::Progress(_)) {
                        view.screen = Screen::Progress(ProgressState {
                            title: title.clone(),
                            model: model.clone(),
                            progress,
                        });
                    }
                });
            }
        });
        let mut settled = Box::pin(run(token.clone(), on_progress));
        self.set_screen(Screen::Progress(state));
        loop {
            tokio::select! {
                result = &mut settled => return result.map(ProgressOutcome::Completed),
                event = self.events.recv() => {
                    if event != Some(ViewEvent::ProgressStop) {
                        continue;
                    }
                }
            }
            let stop = tokio::select! {
                result = &mut settled => return result.map(ProgressOutcome::Completed),
                stop = self.confirm(cancel_prompt.0, cancel_prompt.1) => stop,
            };
            if !stop {
                // Back to the progress screen; the next report repaints it.
                let again = ProgressState {
                    title: title.to_string(),
                    model: model.to_string(),
                    progress: LlamaProgress {
                        message: initial_message.to_string(),
                        ratio: None,
                        detail: None,
                    },
                };
                self.set_screen(Screen::Progress(again));
                continue;
            }
            let cancelled = cancel().await;
            token.cancel();
            let _ = (&mut settled).await;
            return cancelled.map(|()| ProgressOutcome::Cancelled);
        }
    }
}

/// Result of [`LlamaUi::connection_error`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionChoice {
    /// Try the server again.
    Retry,
    /// Leave the manager.
    Close,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llama::client::{LlamaMeta, LlamaStatus};
    use pi_tui::input::KeyCode;
    use pi_tui::{styled::plain_text, KeyModifiers};

    fn model(id: &str, status: &str) -> LlamaModelInfo {
        LlamaModelInfo {
            id: id.into(),
            status: LlamaStatus {
                value: status.into(),
                ..LlamaStatus::default()
            },
            ..LlamaModelInfo::default()
        }
    }

    fn key(code: KeyCode) -> Key {
        Key::new(code, KeyModifiers::NONE)
    }

    fn text(handle: &LlamaViewHandle) -> String {
        handle
            .render(80)
            .iter()
            .map(|l| plain_text(l))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn type_text(handle: &mut LlamaViewHandle, value: &str) {
        for c in value.chars() {
            handle.handle_input(Key::char(c));
        }
    }

    #[test]
    fn descriptions_and_labels() {
        let mut loaded = model("a", "loaded");
        loaded.meta = Some(LlamaMeta {
            n_ctx: Some(32768),
            n_ctx_train: None,
            size: None,
        });
        assert_eq!(model_description(&loaded), "loaded \u{b7} 33k context");
        assert_eq!(model_description(&model("b", "unloaded")), "");
        assert_eq!(model_description(&model("c", "loading")), "loading");
        let mut args = model("d", "sleeping");
        args.status.args = vec!["-c".into(), "800".into()];
        assert_eq!(model_description(&args), "loaded \u{b7} 800 context");
        assert_eq!(compact_count(812), "812");
        assert_eq!(compact_count(1500), "1.5k");
        assert_eq!(compact_count(250_000), "250k");
        assert_eq!(compact_count(1_200_000), "1.2M");
    }

    #[test]
    fn loaded_models_sort_first() {
        let sorted = sort_models(&[
            model("z", "loaded"),
            model("a", "unloaded"),
            model("b", "loaded"),
        ]);
        let ids: Vec<_> = sorted.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["b", "z", "a"]);
    }

    #[test]
    fn exact_references() {
        assert!(is_exact_model_reference("owner/repo"));
        assert!(is_exact_model_reference("owner/repo:Q4_K_M"));
        assert!(!is_exact_model_reference("repo"));
        assert!(!is_exact_model_reference("a/b c"));
        assert!(!is_exact_model_reference("a/b:c:d"));
        assert!(is_exact_model_reference("a/b/c"));
    }

    #[test]
    fn progress_bar_is_clamped() {
        assert!(progress_bar(0.5).ends_with(" 50%"));
        assert_eq!(
            progress_bar(2.0)
                .chars()
                .filter(|c| *c == '\u{2588}')
                .count(),
            PROGRESS_BAR_WIDTH
        );
        assert!(progress_bar(-1.0).ends_with(" 0%"));
    }

    #[tokio::test]
    async fn model_list_selects_a_model_and_the_download_row() {
        let (mut handle, mut ui) = LlamaUi::new();
        let models = [model("zeta", "unloaded"), model("alpha", "loaded")];
        let driver = tokio::spawn(async move {
            let first = ui.show_models("http://h:1", &models).await;
            let second = ui.show_models("http://h:1", &models).await;
            let third = ui.show_models("http://h:1", &models).await;
            (first, second, third)
        });
        tokio::task::yield_now().await;
        let shown = text(&handle);
        assert!(shown.contains("llama.cpp models") && shown.contains("http://h:1"));
        assert!(shown.find("alpha").unwrap() < shown.find("zeta").unwrap());
        assert!(shown.contains("Download model"));
        handle.handle_input(key(KeyCode::Enter));
        tokio::task::yield_now().await;
        // Second screen: go to the last row (download) with Up (wraps).
        handle.handle_input(key(KeyCode::Up));
        handle.handle_input(key(KeyCode::Enter));
        tokio::task::yield_now().await;
        handle.handle_input(key(KeyCode::Esc));
        let (first, second, third) = driver.await.unwrap();
        assert!(matches!(first, LlamaManagerAction::Model(m) if m.id == "alpha"));
        assert_eq!(second, LlamaManagerAction::Download);
        assert_eq!(third, LlamaManagerAction::Close);
    }

    #[tokio::test]
    async fn confirm_and_connection_error_use_option_lists() {
        let (mut handle, mut ui) = LlamaUi::new();
        let driver = tokio::spawn(async move {
            let yes = ui.confirm("Unload model?", "m").await;
            let no = ui.confirm("Unload model?", "m").await;
            let retry = ui
                .connection_error("http://h:1", "Could not connect to the server.")
                .await;
            let close = ui.connection_error("http://h:1", "x").await;
            (yes, no, retry, close)
        });
        tokio::task::yield_now().await;
        assert!(text(&handle).contains("Unload model?"));
        handle.handle_input(key(KeyCode::Enter));
        tokio::task::yield_now().await;
        handle.handle_input(key(KeyCode::Esc));
        tokio::task::yield_now().await;
        assert!(text(&handle).contains("llama.cpp unavailable") || text(&handle).contains("Retry"));
        handle.handle_input(key(KeyCode::Enter));
        tokio::task::yield_now().await;
        handle.handle_input(key(KeyCode::Down));
        handle.handle_input(key(KeyCode::Enter));
        let (yes, no, retry, close) = driver.await.unwrap();
        assert!(yes);
        assert!(!no);
        assert_eq!(retry, ConnectionChoice::Retry);
        assert_eq!(close, ConnectionChoice::Close);
    }

    fn hit(id: &str, downloads: u64) -> HuggingFaceModel {
        HuggingFaceModel {
            id: id.into(),
            downloads,
        }
    }

    #[tokio::test]
    async fn search_debounces_caches_and_picks_a_hit() {
        let (mut handle, mut ui) = LlamaUi::new();
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = calls.clone();
        let driver = tokio::spawn(async move {
            let picked = ui
                .search_models(move |query| {
                    seen.lock().push(query);
                    Box::pin(async {
                        Ok(vec![
                            hit("owner/qwen-gguf", 1500),
                            hit("owner/other-gguf", 3),
                        ])
                    })
                })
                .await;
            (picked, ui)
        });
        tokio::task::yield_now().await;
        assert!(text(&handle).contains("Type at least 2 characters"));
        type_text(&mut handle, "qw");
        tokio::task::yield_now().await;
        assert!(text(&handle).contains("Searching Hugging Face"));
        type_text(&mut handle, "en");
        tokio::task::yield_now().await;
        assert!(calls.lock().is_empty(), "still inside the debounce window");
        tokio::time::sleep(SEARCH_DEBOUNCE + Duration::from_millis(10)).await;
        assert_eq!(*calls.lock(), ["qwen"]);
        let shown = text(&handle);
        assert!(shown.contains("owner/qwen-gguf") && shown.contains("1.5k downloads"));
        assert!(
            !shown.contains("owner/other-gguf"),
            "fuzzy filter drops non-matches"
        );
        handle.handle_input(key(KeyCode::Enter));
        let (picked, _) = driver.await.unwrap();
        assert_eq!(picked.as_deref(), Some("owner/qwen-gguf"));
    }

    #[tokio::test]
    async fn search_prefers_a_typed_reference_and_reports_errors() {
        let (mut handle, mut ui) = LlamaUi::new();
        let driver = tokio::spawn(async move {
            let failed = ui
                .search_models(|_| Box::pin(async { Err("rate limited".to_string()) }))
                .await;
            let typed = ui
                .search_models(|_| Box::pin(async { Ok(Vec::new()) }))
                .await;
            (failed, typed)
        });
        tokio::task::yield_now().await;
        type_text(&mut handle, "abc");
        tokio::time::sleep(SEARCH_DEBOUNCE + Duration::from_millis(10)).await;
        assert!(text(&handle).contains("rate limited"));
        handle.handle_input(key(KeyCode::Esc));
        tokio::task::yield_now().await;
        type_text(&mut handle, "me/model:Q8_0");
        handle.handle_input(key(KeyCode::Enter));
        let (failed, typed) = driver.await.unwrap();
        assert_eq!(failed, None);
        assert_eq!(typed.as_deref(), Some("me/model:Q8_0"));
    }

    #[tokio::test]
    async fn progress_shows_reports_and_completes() {
        let (handle, mut ui) = LlamaUi::new();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let outcome = {
            let handle = handle.clone();
            ui.run_with_progress(
                "Downloading model",
                "owner/repo:Q4",
                "Starting\u{2026}",
                ("Stop download?", "owner/repo:Q4"),
                |_token, on_progress| async move {
                    on_progress(LlamaProgress {
                        message: "Downloading".into(),
                        ratio: Some(0.5),
                        detail: Some("1 GB".into()),
                    });
                    let shown = text(&handle);
                    assert!(
                        shown.contains("Downloading")
                            && shown.contains("50%")
                            && shown.contains("1 GB")
                    );
                    let _ = release_tx.send(());
                    Ok::<_, String>(7)
                },
                || async { Ok(()) },
            )
            .await
        };
        drop(release_rx);
        assert_eq!(outcome, Ok(ProgressOutcome::Completed(7)));
    }

    #[tokio::test]
    async fn stop_key_confirms_then_cancels_the_run() {
        let (mut handle, mut ui) = LlamaUi::new();
        let cancelled = Arc::new(Mutex::new(false));
        let flag = cancelled.clone();
        let driver = tokio::spawn(async move {
            ui.run_with_progress(
                "Loading model",
                "m",
                "Starting\u{2026}",
                ("Stop loading?", "m"),
                |token, _| async move {
                    token.cancelled().await;
                    Err::<(), _>("Cancelled".to_string())
                },
                move || async move {
                    *flag.lock() = true;
                    Ok(())
                },
            )
            .await
        });
        tokio::task::yield_now().await;
        assert!(text(&handle).contains("Starting"));
        handle.handle_input(key(KeyCode::Esc));
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        assert!(text(&handle).contains("Stop loading?"));
        handle.handle_input(key(KeyCode::Enter));
        let outcome = driver.await.unwrap();
        assert_eq!(outcome, Ok(ProgressOutcome::Cancelled));
        assert!(*cancelled.lock());
    }
}
