//! The Web-platform globals the host installs *after* the prelude.
//!
//! # What this module owns, and why it is not part of the prelude
//!
//! `PRELUDE_SOURCE` (`runtime/prelude.mjs`) is the skeleton an extension
//! depends on before any of its own source runs: the virtual-module values,
//! the SDK/`@earendil-works/*` namespaces, the `ctx.ui` component registry,
//! the ANSI helpers, and the `pi` global those assemble into.
//!
//! The Web-platform globals are a different thing. They are *ambient
//! classes* — `Blob`, `File`, `WebSocket`, `fetch`, the stream pair,
//! `Intl`, `Performance`/`Navigator`, `structuredClone`, `WebAssembly` —
//! that a Node/Bun extension reads as if the engine shipped them. QuickJS
//! ships none of them, so each is an installer IIFE that publishes one or
//! more `globalThis` names and bridges their behaviour back to Rust. They
//! used to sit at the tail of `prelude.mjs`; they now live here, one
//! fragment per family, assembled in Rust. The prelude keeps only the
//! skeleton, and a family that changes is a change to one file in
//! `runtime/web-globals/`.
//!
//! # How the fragments run, and why the order is load-bearing
//!
//! Each fragment is evaluated as its own script in the same context, right
//! after [`crate::runtime::PRELUDE_SOURCE`] and before any virtual module
//! installs. Top-level `const` / `let` in one script stays visible (and
//! mutable) to a later one in the same realm — the global declarative
//! record is shared across `eval` — and the fragments depend on that:
//!
//! * `binary` declares `__pi_binary_slot` / `__pi_binary_support`, which
//!   `websocket` and `clone` read bare (`WebSocket.send` reads a `Blob`'s
//!   bytes; `structuredClone` rebuilds a `Blob`).
//! * `binary`'s `Blob.prototype.stream` reads `__pi_readable_stream_class`,
//!   which `stream` declares. That read is inside a method body, so it only
//!   happens once an extension calls `.stream()` — which is always after
//!   every fragment has run.
//!
//! So the registry order is exactly the order the fragments had in the
//! prelude, and it is the only thing that decides it.

/// One ambient Web-platform installer the host evaluates at boot.
pub(crate) struct WebGlobal {
    /// A short name used in the boot error if the installer throws, so a
    /// broken fragment names itself instead of surfacing as a bare engine
    /// error.
    pub(crate) name: &'static str,
    /// The installer script. One or more `globalThis` names are published
    /// when it runs; it must be safe to evaluate with no arguments.
    pub(crate) installer: &'static str,
}

/// Every Web-platform installer, in the order it must run.
///
/// The order is the one the fragments carried in `prelude.mjs`, preserved
/// verbatim; see the module docs for the two cross-fragment bindings that
/// make it load-bearing.
pub(crate) fn registry() -> &'static [WebGlobal] {
    &[
        // `fetch` needs nothing but `host_fetch`; it goes first because it
        // is the first Web global in upstream-import order.
        WebGlobal {
            name: "fetch",
            installer: include_str!("../../runtime/web-globals/fetch.mjs"),
        },
        // `Intl` is `host_node_call`-backed (segment / plural / number /
        // locale / list ops) and reads no other fragment; its position
        // relative to the others is free, and it sits where it did in the
        // prelude.
        WebGlobal {
            name: "intl",
            installer: include_str!("../../runtime/web-globals/intl.mjs"),
        },
        // `Performance` / `Navigator` read the host's `performance` global
        // and `host_node_call`; no cross-fragment binding.
        WebGlobal {
            name: "performance",
            installer: include_str!("../../runtime/web-globals/performance.mjs"),
        },
        // `binary` declares the slots `websocket` and `clone` read, so it
        // must come before both — which the prelude's order already had.
        WebGlobal {
            name: "binary",
            installer: include_str!("../../runtime/web-globals/binary.mjs"),
        },
        // `stream` declares `__pi_readable_stream_class`, which `binary`'s
        // `Blob.prototype.stream` reads from inside a method body.
        WebGlobal {
            name: "stream",
            installer: include_str!("../../runtime/web-globals/stream.mjs"),
        },
        // `compression` extends the `TransformStream` class `stream`
        // declares and drives the host's `zlib` stream handles, so it lands
        // directly after `stream`. It reads no other fragment.
        WebGlobal {
            name: "compression",
            installer: include_str!("../../runtime/web-globals/compression.mjs"),
        },
        // `textCodec` extends `TransformStream` and reads `TextEncoder` /
        // `TextDecoder` inside its methods — the `node:util` globals, which
        // the host publishes after this list, which is why the two are read
        // lazily there and not at install. Position is therefore free; it
        // sits with `compression` because both are codec streams.
        WebGlobal {
            name: "textCodec",
            installer: include_str!("../../runtime/web-globals/text-codec-streams.mjs"),
        },
        // `messageChannel` extends `EventTarget` and builds its payloads
        // with `MessageEvent` / `structuredClone` — all three are
        // `globalThis` names by the time this runs (W1 and W6 landed before
        // it), so it reads no host import at all.
        WebGlobal {
            name: "messageChannel",
            installer: include_str!("../../runtime/web-globals/message-channel.mjs"),
        },
        // `websocket` reads `__pi_binary_support` (from `binary`) and the
        // `Event` / `EventTarget` / `Blob` globals; both are in place.
        WebGlobal {
            name: "websocket",
            installer: include_str!("../../runtime/web-globals/websocket.mjs"),
        },
        // `clone` (`structuredClone`) reads `__pi_binary_support` for its
        // `Blob` / `File` cases; it lands after `binary` for that reason.
        WebGlobal {
            name: "clone",
            installer: include_str!("../../runtime/web-globals/clone.mjs"),
        },
        // `WebAssembly` reads `node:buffer` from the virtual-module registry
        // at install time — which the host publishes *after* this list, so
        // the fragment resolves `Buffer` lazily inside its methods rather
        // than at install. Its position is therefore free; it goes last as
        // it did in the prelude.
        WebGlobal {
            name: "webassembly",
            installer: include_str!("../../runtime/web-globals/webassembly.mjs"),
        },
    ]
}
