//! RPC mode — JSON-RPC 2.0 over stdio (Stage 12 of the Rust port).
//!
//! `pi --rpc` (and `pi rpc`) turns the binary into a headless service an
//! editor, host process, or remote controller can drive:
//!
//! * **stdin** — one JSON-RPC 2.0 request or notification per line
//!   (NDJSON, LF framing; blank lines ignored).
//! * **stdout** — one JSON object per line: a [`protocol::Response`] for
//!   every request, and a notification carrying the agent events the
//!   `json-events` print mode emits.
//!
//! The wire types live in [`protocol`], the error-code mapping in
//! [`error`], the event translation in [`events`] (shared with
//! `print_mode`), and the read/dispatch/event loop in [`server`].
//!
//! # Method set
//!
//! | method                 | params                     | result |
//! |------------------------|----------------------------|--------|
//! | `prompt`               | `{ "text": "…" }`          | `{ "turn", "stopReason" }` after `turn_end` |
//! | `abort`                | –                          | `{ "aborted": bool }` |
//! | `getState` / `get_state` | –                        | `{ "model", "messages", "sessionId", "thinkingLevel" }` |
//! | `setModel` / `set_model` | `{ "model": "provider/id" }` or `{ "provider", "modelId" }` | `{ "model" }` |
//!
//! Unknown methods answer `-32601`, bad params `-32602`, internal failures
//! `-32603`, malformed JSON `-32700`, and a second `prompt` while a turn
//! is in flight `-32000`.
//!
//! # Client usage
//!
//! [`client::RpcClient`] is the Rust counterpart of the upstream
//! `rpc-client.ts`: it spawns `pi --rpc`, writes requests, pairs each
//! response to its `id`, and streams the `event` notifications to
//! callbacks or the [`client::RpcClient::events`] log. The integration
//! tests in `tests/rpc.rs` are built on it, so an embedder gets the same
//! client the tests exercise.
//!
//! ```no_run
//! use std::time::Duration;
//! use pi_coding_agent::rpc::{RpcClient, RpcClientOptions};
//!
//! let options = RpcClientOptions::new("target/debug/pi");
//! let mut client = RpcClient::spawn(&options).expect("spawn pi --rpc");
//! let result = client.prompt("hello").expect("one turn"); // response paired by id
//! let state = client.get_state().expect("state");          // {"model", "messages", "sessionId", "thinkingLevel"}
//! for event in client.events() {
//!     println!("{} / {}", event["type"], event["turn"]);
//! }
//! client.close_stdin();                                     // EOF → server drains and exits 0
//! let status = client.wait_for_exit(Duration::from_secs(30)).expect("exit");
//! assert_eq!(status.code(), Some(0));
//! # let _ = result;
//! ```
//!
//! Events also stream to [`client::RpcClient::on_event`] callbacks while a
//! [`client::RpcClient::call`] is waiting, which is what
//! `prompt_returns_response_and_streams_events` asserts. This client speaks
//! only this stdio protocol — the `pi-protocol` / `pi-client` framing and
//! unix-socket transport are a separate line.
//!
//! # Concurrency
//!
//! [`run_rpc_server`] runs one prompt at a time. A second `prompt` while one
//! is in flight is queued when it names a `streamingBehavior` (upstream
//! semantics) and refused otherwise (`-32000 busy` in JSON-RPC). `steer` /
//! `follow_up` push onto the agent's live queues, so steering lands at the
//! next turn boundary of the run in flight.
//!
//! # Extensions
//!
//! Extensions see the same lifecycle as in the TUI (agent / turn / message /
//! tool events, `input`, `before_agent_start`, `context`, tool hooks,
//! session events), `/name` prompts run extension commands, and
//! `ctx.ui.*` travels as `extension_ui_request` lines answered by
//! `extension_ui_response` (see [`extension_ui`]).
//!
//! stdin EOF drains the in-flight turn and exits 0; a closed stdout
//! (`EPIPE`) exits without panicking. Only JSON reaches stdout —
//! diagnostics go to stderr.

#![deny(missing_docs)]

pub mod client;
pub mod envelope;
pub mod error;
pub mod events;
pub mod extension_ui;
pub mod protocol;
pub mod server;

pub use client::{ClientMessage, RpcClient, RpcClientError, RpcClientOptions, StdinMode};
pub use envelope::{Dialect, COMMANDS as UPSTREAM_COMMANDS};
pub use error::{codes, JsonRpcError};
pub use events::agent_event_to_json;
pub use extension_ui::RpcExtensionUi;
pub use protocol::{Incoming, Notification, Request, Response, JSONRPC_VERSION};
pub use server::{run_rpc_server, run_rpc_server_with_session, RpcServerError, RpcStartupSession};

use crate::session_store::StorageKind;
use pi_agent_core::tools::ToolExecutor;
use pi_agent_core::ThinkingLevel;
use pi_ai::models::Models;
use pi_ai::stream::SharedStreamFn;
use pi_protocol::Model;
use std::path::PathBuf;
use std::sync::Arc;

use crate::extensions::wiring::ExtensionRuntime;
use crate::prompt_templates::PromptTemplate;
use crate::skills::Skill;
use crate::tool_permission::PermissionMode;

/// Inputs for [`run_rpc_server`].
pub struct RpcServerOptions {
    /// Model the agent starts with. `setModel` may switch it later.
    pub model: Model,
    /// Model catalog used to resolve `setModel` arguments.
    pub models: Models,
    /// Streaming implementation driving the agent (the faux provider in
    /// tests, a real provider adapter in production).
    pub stream_fn: SharedStreamFn,
    /// System prompt prepended to every turn.
    pub system_prompt: String,
    /// Session id reported by `getState` — opaque to this stage.
    pub session_id: String,
    /// Tool executor the agent loop dispatches model tool calls to.
    /// The `pi` binary passes
    /// [`default_executor`](crate::tool_executor::default_executor);
    /// tests inject a scripted executor.
    pub tool_executor: Arc<dyn ToolExecutor>,
    /// Prompt templates loaded at startup. A `prompt` request whose text
    /// is `/<name> [args]` and matches a template is expanded into the
    /// template body before the turn starts.
    pub prompt_templates: Vec<PromptTemplate>,
    /// Thinking level for the agent, or `None` to resolve it from the saved
    /// `modelThinkingLevels["provider/modelId"]` entry the way the binary
    /// would. Clamped to what the model can honour before it is applied.
    pub thinking_level: Option<ThinkingLevel>,
    /// Tool-call permission mode for this session.
    ///
    /// An RPC client is a program, not a human: there is no frame loop to
    /// render an approval modal, so the gate installed here has no bridge
    /// and refuses gated calls with an explanation. A client that wants the
    /// tools has to say so up front with `--yolo`.
    pub permission_mode: PermissionMode,
    /// Session store root `new_session` / `switch_session` / `export_html`
    /// write into. `None` means those verbs answer "no session directory
    /// configured" instead of guessing: an RPC client that did not name a
    /// directory must not have files appear in the developer's `$HOME`.
    pub session_dir: Option<PathBuf>,
    /// Session backend the verbs in the row above use. JSONL is upstream's
    /// default; SQLite is what an explicit `--storage sqlite` selects.
    pub storage: StorageKind,
    /// Working directory recorded in a fresh session header and used as the
    /// `cwd` of an exported HTML document.
    pub cwd: String,
    /// System prompt, kept for `export_html`'s `systemPrompt` field.
    pub system_prompt_for_export: Option<String>,
    /// Registered tool definitions, kept for `export_html`'s `tools` field.
    pub tool_definitions: Vec<pi_protocol::ToolDefinition>,
    /// The loaded extensions. Drives the lifecycle events, the tool hooks,
    /// `/command` dispatch, the `input` chain and `get_commands`.
    /// [`ExtensionRuntime::empty`] for a run without extensions.
    pub extensions: Arc<ExtensionRuntime>,
    /// The extension UI port the extensions were loaded with, when they
    /// were loaded with one. The server attaches it to stdout once the wire
    /// dialect is known and routes `extension_ui_response` lines to it.
    pub extension_ui: Option<Arc<RpcExtensionUi>>,
    /// Skills loaded for this run: `/skill:<name>` expands to the skill body
    /// and `get_commands` lists them.
    pub skills: Vec<Skill>,
    /// Slot the built-in tools read the session metadata from (`PI_*` shell
    /// variables, the non-vision image note). Shared with the executor the
    /// extension load built; the server keeps it current.
    pub session_environment: crate::tool_executor::SessionEnvironmentSlot,
    /// The provider router, so a resumed session's saved model is restored
    /// only when it still has credentials. `None` skips the check.
    pub router: Option<crate::provider::ProviderRouter>,
}

/// Outcome of a completed RPC session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RpcOutcome {
    /// Number of non-empty stdin lines the server processed.
    pub requests: u64,
    /// Completed turns (including turns ended by `abort`).
    pub turns: u32,
}
