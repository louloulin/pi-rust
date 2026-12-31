//! Sandboxed JavaScript execution where the only capability is calling injected tools.
//!
//! Rust port of the TypeScript package `@earendil-works/pi-codemode`, on an embedded QuickJS
//! (`rquickjs-core`). A script is an async function body; it sees `tools.<name>(args)`,
//! `ALL_TOOLS`, the output helpers `text`, `image`, `exit`, `console.*`, `store`/`load`, and the
//! configured globals, and nothing else: no timers, `fetch`, `process`, `require`, or modules.
//!
//! Where the VM runs is the only thing that differs between sandboxes:
//! - [`CodemodeSandbox::host`]: a dedicated OS thread per execution (the TypeScript worker host).
//! - [`CodemodeSandbox::inline`]: the calling task's thread, bounded by an interrupt budget.
//! - [`CodemodeSandbox::remote`]: another isolate behind an exchange; see [`runtime::remote`].
//!
//! See `pi-rust/docs/CODEMODE_PORT.md` for the design and the deviations from the TypeScript
//! package.

pub mod declarations;
pub mod identifier;
pub mod portable;
pub mod runtime;
pub mod source;
pub mod types;

pub use declarations::{
    render_declarations, render_tool_output_type, render_tool_sample, render_tool_signature,
    schema_to_type, ToolDeclaration, DEFAULT_INPUT_SCHEMA_MAX_CHARS,
};
pub use identifier::to_codemode_identifier;
pub use runtime::execution::{CodemodeRun, CodemodeSandbox, SandboxError};
pub use runtime::host::{HostOptions, WorkerExited};
pub use runtime::inline::{InlineOptions, DEFAULT_INTERRUPT_BUDGET};
pub use runtime::remote::{
    serve_codemode_remote, CodemodeRemote, RemoteExchange, RemoteMessage, RemoteOptions,
    RemoteReply, RemoteRequest, ServeOptions,
};
pub use source::{
    parse_codemode_source, CodemodeSourceError, CodemodeSourceOptions, ParsedCodemodeSource,
    CODEMODE_OPTIONS_PREFIX, CODEMODE_SOURCE_GRAMMAR,
};
pub use types::*;

/// Output one script may produce with `text()`, `image()`, and `console.*`: characters of text
/// and base64 image data, and items. Enforced by the prelude, which fails the script past them.
pub const MAX_OUTPUT_CHARS: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_ITEMS: usize = 100_000;
/// Limits of `store()`: characters of JSON per value and in total (keys count).
pub const MAX_STORE_VALUE_CHARS: usize = 256 * 1024;
pub const MAX_STORE_TOTAL_CHARS: usize = 1024 * 1024;
