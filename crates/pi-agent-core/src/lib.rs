//! `pi-agent-core` — stateful agent runtime.
//!
//! Stage 6 adds the WASM-bindgen exports (`wasm` module) so a JS host can
//! drive an `Agent` from the browser. Native and WASM builds share the same
//! `Agent` runtime — only the `wasm` module is gated behind the `wasm`
//! cargo feature.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod agent;
pub mod agent_loop;
pub mod events;
pub mod hooks;
pub mod queue;
pub mod retry;
pub mod state;
pub mod telemetry;
mod tool_batch;
mod tool_call;
pub mod tools;

#[cfg(feature = "wasm")]
pub mod wasm;

pub use agent::*;
pub use agent_loop::*;
pub use events::*;
pub use hooks::*;
pub use queue::*;
pub use retry::*;
pub use state::*;
pub use telemetry::{agent_error_type, api_name, stop_reason_name};

/// The streaming types [`AgentConfig`](state::AgentConfig) and
/// [`AgentOptions`](agent::AgentOptions) are built from, re-exported so a
/// crate that depends on `pi-agent-core` can name them.
///
/// `AgentConfig::stream_fn` is a public field of a `pi-ai` type. Without
/// this re-export every consumer would have to add a direct `pi-ai`
/// dependency just to *pass a function in*, which either duplicates the
/// dependency or — worse, and this is what it invites — has a host reach
/// around the agent crate and drive the loop itself, because the one type
/// it needs is unreachable from where it is allowed to live.
///
/// The rest of the list is the same reason applied to *implementing* one:
/// `StreamFn::stream_simple` names `SimpleStreamOptions`, `StreamError` and
/// `AssistantMessageEventStream` in its signature, so an implementor has to
/// name all three or the trait is not implementable from out here.
pub use pi_ai::{
    AssistantMessageEventStream, SharedStreamFn, SimpleStreamOptions, StreamError, StreamFn,
};
pub use tool_call::validate_tool_arguments;
pub use tools::*;
