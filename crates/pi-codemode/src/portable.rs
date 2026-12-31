//! The portable subset: sandboxes that need no dedicated threads.
//!
//! The TypeScript `./portable` entry exists for runtimes without Node built-ins (Cloudflare
//! Workers, browsers). The Rust equivalent is the part of the crate that spawns no OS thread per
//! script: the in-thread sandbox ([`CodemodeSandbox::inline`]) and the remote sandbox
//! ([`CodemodeSandbox::remote`]) with [`serve_codemode_remote`]. Everything here is also exported
//! from the crate root; this module only names the subset.

pub use crate::identifier::to_codemode_identifier;
pub use crate::runtime::execution::{CodemodeRun, CodemodeSandbox, SandboxError};
pub use crate::runtime::inline::{InlineOptions, DEFAULT_INTERRUPT_BUDGET};
pub use crate::runtime::remote::{
    serve_codemode_remote, CodemodeRemote, RemoteExchange, RemoteMessage, RemoteOptions,
    RemoteReply, RemoteRequest, ServeOptions,
};
pub use crate::types::*;
