//! Extension lifecycle events that fire *inside* an agent run.
//!
//! [`ExtensionEventMapper`](crate::extensions::events::ExtensionEventMapper)
//! covers the events that fall out of the agent's synchronous
//! [`AgentEvent`](pi_agent_core::AgentEvent) fan-out (`turn_start`,
//! `message_update`, …). The events here are different: upstream delivers
//! them as **request/response** hooks around the run
//! (`packages/coding-agent/src/core/extensions/runner.ts`), so a plugin can
//! rewrite the conversation (`context`), replace the system prompt
//! (`before_agent_start`), or observe the provider request boundary.
//!
//! The synchronous fan-out cannot await a plugin's answer, so these ride
//! [`LifecycleHooks`], the async seam `pi-agent-core` invokes at the matching
//! loop points. This module implements that trait on top of the loaded
//! [`ExtensionRuntime`] and owns the `ExtensionEvent` construction, because
//! the JS host lives in this crate.
//!
//! ## Fidelity notes
//!
//! * `before_provider_request` / `before_provider_headers`: the Rust
//!   `StreamFn` takes a typed `Context` and the `pi-ai` adapters build their
//!   own HTTP request, so neither a replacement payload nor a mutated header
//!   map has anywhere to go. The events are constructed and delivered with
//!   the data this port has; handler return values are folded in where they
//!   *can* be applied and otherwise documented as gaps. See
//!   `docs/LUM1432_EXTENSION_EVENTS.md` §3.
//! * `context`: upstream chains handlers (each sees the previous rewrite).
//!   The shim's `_pi_dispatch` feeds each handler's `messages` forward into
//!   the next handler's event, so the last non-null `messages` result is the
//!   end of the chain.
//! * `after_provider_response`: the adapters do not surface the HTTP status,
//!   so the event carries `200` when a stream was established and `0` when
//!   the call failed.
//! * `agent_settled`: emitted on the error path too, so cleanup handlers
//!   always run; `aborted` is the real flag (last stop reason or a fired
//!   cancel token). The event fan-out no longer maps it, so it is delivered
//!   exactly once.
//! * `before_agent_start`: payload carries `messageType` (always `user`),
//!   `images`, and a minimal `systemPromptOptions` (real `selectedTools` and
//!   `cwd`; the rest empty). `{ message }` results are injected after the
//!   prompt as user messages, `{ systemPrompt }` replaces the prompt, and
//!   edits to `systemPromptOptions.sections` / `appendSystemPrompt` are
//!   appended to the base prompt. `sendMessage({ triggerTurn })` runs do not
//!   fire the event.
//! * `message_end`, `turn_end`: delivered here (not by the event fan-out) so
//!   their return values apply: a same-role `message` replaces the assistant
//!   content; `{ entries, continue }` forces one more request and
//!   `custom_message` entries join the context. Other entry kinds need the
//!   session store and are not applied. `messageEntryId` /
//!   `toolResultEntryIds` are not provided.
//! * `agent_before_settle` / `context_with_system`: emitted by the agent
//!   facade / loop; see `LifecycleHooks`.
//! * `provider_stream_event`: emitted by the agent loop for every stream
//!   event. Upstream's `data` is the raw provider event; the `pi-ai` adapters
//!   normalise internally and expose none, so `data` is the normalised
//!   `AssistantMessageEvent` (`type`-tagged). `provider` / `api` / `model`
//!   identify the call.
//! * `cache_warming_decision`: emitted by the cache warmer
//!   (`agent_session::cache_warming`) before each refresh.

use std::sync::Arc;

use async_trait::async_trait;
use pi_agent_core::{
    boundary_entries_to_messages, BeforeAgentStartInput, BeforeAgentStartOutput, BoundaryResult,
    LifecycleHooks, TurnEndInfo,
};
use pi_protocol::{
    AgentActivityOutcome, AssistantMessage, CompactReason, Content, ExtensionEvent, ExtensionImage,
    Message, Role, StopReason, UiPromptKind,
};

use crate::compaction::{prepare_compaction, Compaction, CompactionSettings};

use crate::extensions::events::assistant_to_message;
use crate::extensions::wiring::ExtensionRuntime;

/// `AgentActivityOutcome` of a finished turn.
fn outcome_of(stop: StopReason) -> AgentActivityOutcome {
    match stop {
        StopReason::Aborted => AgentActivityOutcome::Aborted,
        StopReason::Error => AgentActivityOutcome::Error,
        _ => AgentActivityOutcome::Completed,
    }
}

/// Upstream `BoundaryContextPreview` for a message list.
fn boundary_context(messages: &[Message]) -> serde_json::Value {
    let list = serde_json::to_value(messages).unwrap_or(serde_json::Value::Null);
    serde_json::json!({
        "contextEntries": [],
        "contextMessages": list.clone(),
        "llmMessages": list,
        "pendingMessages": [],
        "canContinue": messages
            .last()
            .map(|message| message.role != Role::Assistant)
            .unwrap_or(false),
    })
}

/// Fold boundary handler results the way upstream `emitBoundary` does: the
/// last defined `entries` and `continue` win.
fn fold_boundary(results: &[serde_json::Value]) -> BoundaryResult {
    let mut folded = BoundaryResult::default();
    for result in results {
        if let Some(entries) = result.get("entries").and_then(|v| v.as_array()) {
            folded.entries = entries.clone();
        }
        if let Some(value) = result.get("continue").and_then(|v| v.as_bool()) {
            folded.continue_run = value;
        }
    }
    folded
}

/// Render `systemPromptOptions` edits (extra sections, `appendSystemPrompt`)
/// onto the base prompt. `None` when the handlers changed nothing.
fn render_option_edits(base: &str, options: Option<&serde_json::Value>) -> Option<String> {
    let options = options?;
    let mut extra = String::new();
    if let Some(append) = options.get("appendSystemPrompt").and_then(|v| v.as_str()) {
        if !append.is_empty() {
            extra.push_str("\n\n");
            extra.push_str(append);
        }
    }
    if let Some(sections) = options.get("sections").and_then(|v| v.as_object()) {
        for (name, body) in sections {
            if let Some(body) = body.as_str().filter(|body| !body.is_empty()) {
                extra.push_str(&format!("\n\n<{name}>\n{body}\n</{name}>"));
            }
        }
    }
    if extra.is_empty() {
        None
    } else {
        Some(format!("{base}{extra}"))
    }
}

/// [`LifecycleHooks`] backed by the loaded JS extensions.
///
/// The runtime is held by `Arc` so the hooks can be installed on an `Agent`
/// that outlives the load pass; a process with no extensions never installs
/// one, so every method is skipped entirely.
#[derive(Clone)]
pub struct ExtensionLifecycleHooks {
    runtime: Arc<ExtensionRuntime>,
}

impl std::fmt::Debug for ExtensionLifecycleHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionLifecycleHooks")
            .field("active", &self.runtime.has_any_subscriber())
            .finish()
    }
}

impl ExtensionLifecycleHooks {
    /// Wrap a loaded runtime.
    pub fn new(runtime: Arc<ExtensionRuntime>) -> Self {
        Self { runtime }
    }

    /// Deliver one event and return its dispatch summary, if any handler ran.
    async fn dispatch(&self, event: &ExtensionEvent) -> Option<pi_extensions::DispatchOutcome> {
        self.runtime.dispatch_event(event).await
    }
}

#[async_trait]
impl LifecycleHooks for ExtensionLifecycleHooks {
    async fn before_agent_start(&self, prompt: &str, system_prompt: &str) -> Option<String> {
        self.before_agent_start_run(&BeforeAgentStartInput {
            prompt: prompt.to_string(),
            images: Vec::new(),
            system_prompt: system_prompt.to_string(),
            tool_names: Vec::new(),
        })
        .await
        .system_prompt
    }

    async fn before_agent_start_run(
        &self,
        input: &BeforeAgentStartInput,
    ) -> BeforeAgentStartOutput {
        // Upstream `emitBeforeAgentStart`: handlers see the prompt options
        // (mutable sections), `{ message }` results accumulate, and a
        // `{ systemPrompt }` result replaces the whole prompt for the run.
        // The port keeps the system prompt as a rendered string, so the
        // options are a minimal normalized object (selected tools and cwd are
        // real; sections and `appendSystemPrompt` edits are appended to the
        // base prompt when no handler overrides the whole prompt).
        let event = ExtensionEvent::BeforeAgentStart {
            message_type: "user".to_string(),
            prompt: input.prompt.clone(),
            images: input.images.iter().map(ExtensionImage::from).collect(),
            system_prompt: input.system_prompt.clone(),
            system_prompt_options: serde_json::json!({
                "selectedTools": input.tool_names,
                "hiddenTools": [],
                "toolSnippets": {},
                "toolGuidelines": {},
                "promptGuidelines": [],
                "appendSystemPrompt": "",
                "sections": {},
                "cwd": self.runtime.cwd(),
                "contextFiles": [],
                "skills": [],
            }),
        };
        let Some(outcome) = self.dispatch(&event).await else {
            return BeforeAgentStartOutput::default();
        };
        let mut output = BeforeAgentStartOutput::default();
        let mut entries = Vec::new();
        for result in &outcome.results {
            if let Some(message) = result.get("message").filter(|m| m.is_object()) {
                entries.push(serde_json::json!({
                    "type": "custom_message",
                    "content": message.get("content").cloned().unwrap_or(serde_json::Value::Null),
                }));
            }
            if let Some(prompt) = result.get("systemPrompt").and_then(|v| v.as_str()) {
                output.system_prompt = Some(prompt.to_string());
            }
        }
        output.messages = boundary_entries_to_messages(&entries);
        if output.system_prompt.is_none() {
            output.system_prompt = render_option_edits(
                &input.system_prompt,
                outcome
                    .event
                    .as_ref()
                    .and_then(|event| event.get("systemPromptOptions")),
            );
        }
        output
    }

    async fn message_end(&self, message: &AssistantMessage) -> Option<Vec<Content>> {
        if !self.runtime.has_subscriber_for("message_end") {
            return None;
        }
        let event = ExtensionEvent::MessageEnd {
            message: assistant_to_message(message),
        };
        let outcome = self.dispatch(&event).await?;
        // Upstream `emitMessageEnd`: the last replacement wins and must keep
        // the original role.
        let mut replaced = None;
        for result in &outcome.results {
            let Some(replacement) = result.get("message") else {
                continue;
            };
            if replacement.get("role").and_then(|v| v.as_str()) != Some("assistant") {
                self.runtime.report_error(
                    "",
                    "message_end",
                    "message_end handlers must return a message with the same role",
                );
                continue;
            }
            if let Some(content) = replacement
                .get("content")
                .and_then(|v| serde_json::from_value::<Vec<Content>>(v.clone()).ok())
            {
                replaced = Some(content);
            }
        }
        replaced
    }

    async fn turn_end(&self, turn: &TurnEndInfo) -> BoundaryResult {
        if !self.runtime.has_subscriber_for("turn_end") {
            return BoundaryResult::default();
        }
        let event = ExtensionEvent::TurnEnd {
            turn_index: turn.turn_index,
            message: assistant_to_message(&turn.message),
            tool_results: turn.tool_results.clone(),
            entries: Vec::new(),
            continue_run: false,
            context: boundary_context(&turn.context_messages),
            outcome: outcome_of(turn.message.stop_reason),
        };
        match self.dispatch(&event).await {
            Some(outcome) => fold_boundary(&outcome.results),
            None => BoundaryResult::default(),
        }
    }

    async fn agent_before_settle(
        &self,
        outcome: AgentActivityOutcome,
        messages: &[Message],
    ) -> BoundaryResult {
        if !self.runtime.has_subscriber_for("agent_before_settle") {
            return BoundaryResult::default();
        }
        let event = ExtensionEvent::AgentBeforeSettle {
            entries: Vec::new(),
            continue_run: false,
            context: boundary_context(messages),
            outcome,
        };
        match self.dispatch(&event).await {
            Some(outcome) => fold_boundary(&outcome.results),
            None => BoundaryResult::default(),
        }
    }

    async fn context_with_system(
        &self,
        system_prompt: &str,
        messages: Vec<Message>,
    ) -> (String, Vec<Message>) {
        if !self.runtime.has_subscriber_for("context_with_system") {
            return (system_prompt.to_string(), messages);
        }
        let mut full = Vec::with_capacity(messages.len() + 1);
        full.push(Message {
            role: Role::System,
            content: vec![Content::text(system_prompt)],
            model: None,
        });
        full.extend(messages.iter().cloned());
        let event = ExtensionEvent::ContextWithSystem { messages: full };
        let Some(outcome) = self.dispatch(&event).await else {
            return (system_prompt.to_string(), messages);
        };
        // The shim feeds each handler's `messages` into the next one, so the
        // last parsable result is the end of the chain.
        let rewritten = outcome
            .results
            .iter()
            .filter_map(|result| result.get("messages"))
            .filter_map(|value| serde_json::from_value::<Vec<Message>>(value.clone()).ok())
            .next_back();
        let Some(mut rewritten) = rewritten else {
            return (system_prompt.to_string(), messages);
        };
        // Providers read the prompt from the leading system message. A
        // handler that dropped it keeps the original prompt here (upstream
        // reports the same mistake and sends a prompt-less request).
        let prompt = match rewritten.first() {
            Some(first) if first.role == Role::System => {
                let first = rewritten.remove(0);
                first
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Text(text) => Some(text.text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            _ => {
                self.runtime.report_error(
                    "",
                    "context_with_system",
                    "Handler removed the leading system message; keeping the run's system prompt.",
                );
                system_prompt.to_string()
            }
        };
        (prompt, rewritten)
    }

    async fn context(&self, messages: Vec<Message>) -> Vec<Message> {
        let event = ExtensionEvent::Context {
            messages: messages.clone(),
        };
        let Some(outcome) = self.dispatch(&event).await else {
            return messages;
        };
        let mut current = messages;
        for result in &outcome.results {
            let Some(replacement) = result.get("messages") else {
                continue;
            };
            // A handler that returns the event's own `messages` array (the
            // documented no-op) must not be treated as a rewrite failure.
            if let Ok(parsed) = serde_json::from_value::<Vec<Message>>(replacement.clone()) {
                current = parsed;
            }
        }
        current
    }

    async fn agent_settled(&self) {
        self.agent_settled_with(false).await;
    }

    async fn agent_settled_with(&self, aborted: bool) {
        let event = ExtensionEvent::AgentSettled { aborted };
        self.dispatch(&event).await;
    }

    async fn before_provider_request(&self, payload: serde_json::Value) -> serde_json::Value {
        let event = ExtensionEvent::BeforeProviderRequest {
            payload: payload.clone(),
        };
        let Some(outcome) = self.dispatch(&event).await else {
            return payload;
        };
        // Upstream replaces the payload with the last non-undefined return.
        // The Rust provider adapters take a typed `Context`, so the caller has
        // nowhere to put a replacement yet; returning it keeps the seam honest
        // about what the handlers answered even though the loop ignores it.
        outcome
            .results
            .iter()
            .rfind(|result| !result.is_null())
            .cloned()
            .unwrap_or(payload)
    }

    async fn before_provider_headers(
        &self,
        headers: serde_json::Map<String, serde_json::Value>,
    ) -> serde_json::Map<String, serde_json::Value> {
        let event = ExtensionEvent::BeforeProviderHeaders {
            headers: headers.clone(),
        };
        let outcome = self.dispatch(&event).await;
        // Upstream handlers mutate `headers` in place and only the mutation
        // matters; the shim does not echo the event object back yet, so this
        // returns the input unchanged. Documented gap.
        let _ = outcome;
        headers
    }

    async fn after_provider_response(&self, ok: bool) {
        let event = ExtensionEvent::AfterProviderResponse {
            status: if ok { 200 } else { 0 },
            headers: serde_json::Map::new(),
        };
        self.dispatch(&event).await;
    }

    fn wants_provider_stream_events(&self) -> bool {
        self.runtime.has_subscriber_for("provider_stream_event")
    }

    async fn provider_stream_event(
        &self,
        provider: &str,
        api: &str,
        model: &str,
        event: serde_json::Value,
    ) {
        let event = ExtensionEvent::ProviderStreamEvent {
            provider: provider.to_string(),
            api: api.to_string(),
            model: model.to_string(),
            data: event,
        };
        self.dispatch(&event).await;
    }
}

/// What `session_before_compact` handlers decided (upstream
/// `SessionBeforeCompactResult`).
#[derive(Debug)]
pub enum BeforeCompact {
    /// No handler objected: run the built-in summarization.
    Proceed,
    /// A handler returned `{ cancel: true }`.
    Cancel,
    /// A handler returned `{ compaction }`: use it instead of summarizing.
    Custom(Compaction),
}

/// Dispatch `session_before_compact` and fold the answer the way upstream's
/// runner does: the first `cancel: true` stops the compaction, otherwise the
/// last handler result wins and its `compaction` replaces the built-in
/// summary.
///
/// A custom `compaction` names `firstKeptEntryId`, a session entry id the
/// port's message-based compaction has no use for; the retained tail is the
/// one the built-in cut point would keep for `history`. `usage` and `details`
/// other than `readFiles` / `modifiedFiles` are not carried.
pub async fn before_compact(
    runtime: Option<&Arc<ExtensionRuntime>>,
    reason: CompactReason,
    will_retry: bool,
    custom_instructions: Option<&str>,
    history: &[Message],
    settings: CompactionSettings,
) -> BeforeCompact {
    let Some(runtime) = runtime else {
        return BeforeCompact::Proceed;
    };
    let event = ExtensionEvent::SessionBeforeCompact {
        reason,
        will_retry,
        custom_instructions: custom_instructions.map(str::to_string),
    };
    let Some(outcome) = runtime.dispatch_event(&event).await else {
        return BeforeCompact::Proceed;
    };
    let mut last: Option<&serde_json::Value> = None;
    for result in outcome.results.iter().filter(|result| result.is_object()) {
        if result.get("cancel").and_then(|v| v.as_bool()) == Some(true) {
            return BeforeCompact::Cancel;
        }
        last = Some(result);
    }
    let Some(custom) = last.and_then(|result| result.get("compaction")) else {
        return BeforeCompact::Proceed;
    };
    let Some(summary) = custom.get("summary").and_then(|v| v.as_str()) else {
        runtime.report_error(
            "",
            "session_before_compact",
            "compaction result needs a string `summary`",
        );
        return BeforeCompact::Proceed;
    };
    let Some(preparation) = prepare_compaction(history, settings) else {
        return BeforeCompact::Proceed;
    };
    let files = |key: &str| -> Vec<String> {
        custom
            .get("details")
            .and_then(|details| details.get(key))
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    BeforeCompact::Custom(Compaction {
        summary: summary.to_string(),
        retained_tail: history[preparation.first_kept_index..].to_vec(),
        tokens_before: custom
            .get("tokensBefore")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(preparation.tokens_before),
        usage: pi_protocol::Usage::default(),
        read_files: files("readFiles"),
        modified_files: files("modifiedFiles"),
    })
}

/// Dispatch `user_bash` and return a handler-supplied `{ result }`, if any
/// (upstream `emitUserBash`).
///
/// The first handler that returns something wins; it must be exactly one of
/// `{ operations }` or `{ result }`. `operations` carries JS functions that
/// cannot cross into the Rust executor, so it is reported as unsupported and
/// the command runs locally. A bad shape is reported the same way.
pub async fn user_bash_override(
    runtime: &ExtensionRuntime,
    command: &str,
    exclude_from_context: bool,
    cwd: &str,
) -> Option<serde_json::Value> {
    let event = ExtensionEvent::UserBash {
        command: command.to_string(),
        exclude_from_context,
        cwd: cwd.to_string(),
    };
    let outcome = runtime.dispatch_event(&event).await?;
    let answer = outcome.results.iter().find(|result| !result.is_null())?;
    let has_result = answer.get("result").is_some_and(|v| v.is_object());
    let has_operations = answer.get("operations").is_some();
    match (has_result, has_operations) {
        (true, false) => answer.get("result").cloned(),
        (false, true) => {
            runtime.report_error(
                "",
                "user_bash",
                "user_bash `operations` overrides are not supported by this runtime; running locally",
            );
            None
        }
        _ => {
            runtime.report_error(
                "",
                "user_bash",
                "Invalid user_bash handler result: return undefined for local execution or exactly one valid { operations } or { result } object",
            );
            None
        }
    }
}

/// Emit `ui_prompt_start` / `ui_prompt_end` around a blocking dialog.
///
/// Upstream's runner brackets every blocking `ctx.ui.*` prompt
/// (`runner.ts:457-482`). The Rust prompt surface is the
/// [`UiHandler`](pi_extensions::UiHandler) the host calls, so
/// [`TuiUiHandler`](crate::extensions::ui_bridge) forwards the two edges
/// here. The pair is purely observational — nothing consumes its result — so
/// it is a separate trait from [`LifecycleHooks`] rather than another method
/// the agent loop would have to call.
#[async_trait]
pub trait UiPromptObserver: Send + Sync {
    /// A blocking prompt is about to be shown.
    async fn prompt_started(&self, kind: UiPromptKind, title: Option<&str>);

    /// The blocking prompt was answered (or cancelled).
    async fn prompt_finished(&self, kind: UiPromptKind, title: Option<&str>);
}

#[async_trait]
impl UiPromptObserver for ExtensionLifecycleHooks {
    async fn prompt_started(&self, kind: UiPromptKind, title: Option<&str>) {
        let event = ExtensionEvent::UiPromptStart {
            kind,
            title: title.map(str::to_string),
        };
        self.dispatch(&event).await;
    }

    async fn prompt_finished(&self, kind: UiPromptKind, title: Option<&str>) {
        let event = ExtensionEvent::UiPromptEnd {
            kind,
            title: title.map(str::to_string),
        };
        self.dispatch(&event).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_extensions::{ExtensionEntry, JsExtensionHost};

    /// Load one extension source into a real QuickJS host and wrap it in a
    /// runtime that reports exactly `subscribed`.
    async fn hooks_for(
        tag: &str,
        source: &str,
        subscribed: &[&str],
    ) -> (ExtensionLifecycleHooks, JsExtensionHost) {
        let dir = std::env::temp_dir().join(format!("pi-lifecycle-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("extension.js");
        std::fs::write(&file, source).expect("write extension");
        let host = JsExtensionHost::new().await.expect("host");
        host.load(
            ExtensionEntry {
                source: file.clone(),
                id: tag.to_string(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load");
        let _ = std::fs::remove_dir_all(&dir);
        let runtime = Arc::new(ExtensionRuntime::for_test(host.clone(), subscribed));
        (ExtensionLifecycleHooks::new(runtime), host)
    }

    fn text_message(text: &str) -> Message {
        Message {
            role: pi_protocol::Role::User,
            content: vec![pi_protocol::Content::text(text)],
            model: None,
        }
    }

    /// `context` really reaches the JS handler and its `messages` result
    /// becomes the list the provider would receive.
    #[tokio::test]
    async fn context_rewrite_is_applied() {
        let (hooks, _host) = hooks_for(
            "context",
            r#"
module.exports = function (pi) {
  pi.on("context", function (event) {
    var msgs = event.messages.slice();
    msgs.push({ role: "user", content: [{ type: "text", text: "CTX-MARKER" }] });
    return { messages: msgs };
  });
};
"#,
            &["context"],
        )
        .await;

        let rewritten = hooks.context(vec![text_message("original")]).await;
        assert_eq!(rewritten.len(), 2, "the handler appended one message");
        let tail = rewritten.last().expect("tail");
        match tail.content.first() {
            Some(pi_protocol::Content::Text(text)) => assert_eq!(text.text, "CTX-MARKER"),
            other => panic!("unexpected {:?}", other),
        }
    }

    /// A handler that returns nothing must leave the message list alone.
    #[tokio::test]
    async fn context_without_result_keeps_messages() {
        let (hooks, _host) = hooks_for(
            "context-noop",
            "module.exports = function (pi) { pi.on('context', function () {}); };\n",
            &["context"],
        )
        .await;
        let original = vec![text_message("keep me")];
        assert_eq!(hooks.context(original.clone()).await, original);
    }

    /// `before_agent_start`'s `systemPrompt` replaces the run's prompt.
    #[tokio::test]
    async fn before_agent_start_overrides_the_system_prompt() {
        let (hooks, _host) = hooks_for(
            "before-agent-start",
            r#"
module.exports = function (pi) {
  pi.on("before_agent_start", function (event) {
    return { systemPrompt: "OVERRIDDEN:" + event.prompt };
  });
};
"#,
            &["before_agent_start"],
        )
        .await;

        let prompt = hooks.before_agent_start("hello", "base prompt").await;
        assert_eq!(prompt.as_deref(), Some("OVERRIDDEN:hello"));
    }

    /// `agent_settled` reaches the handler after a run.
    #[tokio::test]
    async fn agent_settled_fires() {
        let (hooks, host) = hooks_for(
            "agent-settled",
            r#"
module.exports = function (pi) {
  pi.on("agent_settled", function () { pi.appendEntry("settled-entry", { ok: true }); });
};
"#,
            &["agent_settled"],
        )
        .await;

        hooks.agent_settled().await;
        let log = host.log();
        assert!(
            log.entries
                .iter()
                .any(|entry| entry.custom_type == "settled-entry"),
            "the settled handler must have run: {:?}",
            log.entries.len()
        );
    }

    /// The provider-boundary events are constructed and delivered with the
    /// payload the port has.
    #[tokio::test]
    async fn provider_boundary_events_reach_the_handler() {
        let (hooks, host) = hooks_for(
            "provider-boundary",
            r#"
module.exports = function (pi) {
  pi.on("before_provider_request", function (event) {
    pi.appendEntry("saw-request", { model: event.payload && event.payload.model });
  });
  pi.on("before_provider_headers", function () { pi.appendEntry("saw-headers", {}); });
  pi.on("after_provider_response", function (event) {
    pi.appendEntry("saw-response", { status: event.status });
  });
};
"#,
            &[
                "before_provider_request",
                "before_provider_headers",
                "after_provider_response",
            ],
        )
        .await;

        let payload = serde_json::json!({ "model": { "id": "faux" } });
        hooks.before_provider_request(payload).await;
        hooks.before_provider_headers(serde_json::Map::new()).await;
        hooks.after_provider_response(true).await;

        let log = host.log();
        let kinds: Vec<&str> = log
            .entries
            .iter()
            .map(|entry| entry.custom_type.as_str())
            .collect();
        assert!(kinds.contains(&"saw-request"), "{kinds:?}");
        assert!(kinds.contains(&"saw-headers"), "{kinds:?}");
        assert!(kinds.contains(&"saw-response"), "{kinds:?}");
    }

    /// `provider_stream_event` reaches a subscriber with the call identity and
    /// the `type`-tagged stream event, and is skipped when nobody subscribed.
    #[tokio::test]
    async fn provider_stream_events_reach_a_subscriber() {
        let (hooks, host) = hooks_for(
            "provider-stream",
            r#"
module.exports = function (pi) {
  pi.on("provider_stream_event", function (event) {
    pi.appendEntry("saw-stream", {
      provider: event.provider, api: event.api, model: event.model,
      type: event.data && event.data.type, delta: event.data && event.data.delta,
    });
  });
};
"#,
            &["provider_stream_event"],
        )
        .await;
        assert!(hooks.wants_provider_stream_events());
        hooks
            .provider_stream_event(
                "anthropic",
                "anthropic-messages",
                "claude-x",
                serde_json::json!({ "type": "text_delta", "delta": "hi" }),
            )
            .await;
        let log = host.log();
        let entry = log
            .entries
            .iter()
            .find(|entry| entry.custom_type == "saw-stream")
            .expect("handler ran");
        assert_eq!(entry.data["provider"], "anthropic");
        assert_eq!(entry.data["api"], "anthropic-messages");
        assert_eq!(entry.data["model"], "claude-x");
        assert_eq!(entry.data["type"], "text_delta");
        assert_eq!(entry.data["delta"], "hi");

        let (silent, _host) = hooks_for(
            "provider-stream-none",
            "module.exports = function () {};",
            &[],
        )
        .await;
        assert!(!silent.wants_provider_stream_events());
    }

    /// `ui_prompt_start` / `ui_prompt_end` bracket a blocking dialog.
    #[tokio::test]
    async fn ui_prompt_edges_reach_the_handler() {
        let (hooks, host) = hooks_for(
            "ui-prompt",
            r#"
module.exports = function (pi) {
  pi.on("ui_prompt_start", function (event) {
    pi.appendEntry("prompt-start", { kind: event.kind });
  });
  pi.on("ui_prompt_end", function (event) {
    pi.appendEntry("prompt-end", { kind: event.kind });
  });
};
"#,
            &["ui_prompt_start", "ui_prompt_end"],
        )
        .await;

        hooks
            .prompt_started(UiPromptKind::Confirm, Some("Trust?"))
            .await;
        hooks
            .prompt_finished(UiPromptKind::Confirm, Some("Trust?"))
            .await;

        let log = host.log();
        let kinds: Vec<&str> = log
            .entries
            .iter()
            .map(|entry| entry.custom_type.as_str())
            .collect();
        assert_eq!(kinds, vec!["prompt-start", "prompt-end"]);
    }
}
