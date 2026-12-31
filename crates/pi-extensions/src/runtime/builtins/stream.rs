//! `node:stream` — owned by Rust, with the stream classes left in one
//! JavaScript fragment.
//!
//! # What is Rust here, and what the move changed
//!
//! The stream classes are a state machine over live values (chunks,
//! listeners, callbacks), so what moves is the same contract as
//! [`super::events`]:
//!
//! * the object itself ([`INSTALL_SCRIPT`], evaluated once at boot);
//! * the export list ([`EXPORTS`], checked name-for-name against what the
//!   script published);
//! * the `node:stream` / `stream` identity.
//!
//! `node:stream/promises` is a second [`VirtualModule`] over the *same*
//! fragment ([`PROMISES_MODULE`]): its `pipeline` and `finished` are the
//! functions [`MODULE`] already publishes, differing only in whether a
//! trailing callback is supplied, so the subpath adds a name rather than a
//! second implementation.
//!
//! The fragment's header records why the module exists at all: `gracious-fs`
//! (through `proper-lockfile`) does `require('stream').Stream`, and before
//! this module existed the bare name resolved to the npm package
//! `readable-stream`, four modules away from the real failure. On Node,
//! `require('stream')` is always the builtin; that invariant now holds here
//! too.
//!
//! # Why the classes stay a JavaScript fragment
//!
//! `Stream` / `Readable` / `Writable` / `Duplex` / `Transform` extend
//! `EventEmitter` and are extended in turn by extension code; their
//! instances carry live callbacks (`write(chunk, cb)`, `_read`, `_write`),
//! live buffers and a prototype chain the ecosystem monkey-patches. The
//! JSON bridge cannot carry a live function, and that half of the reason
//! has not changed. The other half was written against rquickjs 0.12.2 and
//! is stale: 0.14 *can* give a Rust value a Node-shaped prototype chain.
//! `Class::instance_proto` takes any live JavaScript object as the
//! prototype, so `instanceof`, inherited methods and the real `node:events`
//! listener accounting all come with it rather than being re-implemented —
//! the mechanism is pinned by a test in `pi-extensions-ffi`. What actually
//! blocks the move is this crate's own `#![forbid(unsafe_code)]`, because
//! `JsClass` requires an `unsafe impl JsLifetime`. That is a sized piece of
//! work on the same axis as `fs.Stats` and `fs/promises.open`, not a wall.

use super::VirtualModule;

/// `node:stream` (and the bare `stream` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:stream",
    aliases: &["stream"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// `node:stream/promises` (and the bare `stream/promises` alias).
///
/// It shares [`INSTALL_SCRIPT`] with [`MODULE`] — the promise helpers are the
/// same functions the callback form is, so there is no second implementation
/// to keep in sync, only a second name to publish them under.
/// `node:stream/web` — the WHATWG stream classes as a module.
///
/// The classes are the host's *globals* (installed by the web-globals
/// fragment, which runs before any virtual module installs), so this subpath
/// is a re-export and not a second implementation. Node's own `stream/web`
/// is exactly that relationship in reverse — the globals are `stream/web`
/// — and identity is what a caller can check: `ReadableStream ===
/// (await import("node:stream/web")).ReadableStream` holds on node and here.
pub(crate) const WEB_MODULE: VirtualModule = VirtualModule {
    specifier: "node:stream/web",
    aliases: &["stream/web"],
    exports: WEB_EXPORTS,
    install_script: WEB_INSTALL_SCRIPT,
};

/// Every name `node:stream/web` publishes, `default` excluded.
pub(crate) const WEB_EXPORTS: &[&str] = &[
    "ReadableStream",
    "ReadableStreamDefaultReader",
    "ReadableStreamDefaultController",
    "WritableStream",
    "WritableStreamDefaultWriter",
    "WritableStreamDefaultController",
    "TransformStream",
    "TransformStreamDefaultController",
    "ByteLengthQueuingStrategy",
    "CountQueuingStrategy",
];

const WEB_INSTALL_SCRIPT: &str = r#"
(() => {
  const __pi_stream_web_module = (() => {
  const mod = {};
  for (const name of ["ReadableStream", "ReadableStreamDefaultReader",
      "ReadableStreamDefaultController", "WritableStream",
      "WritableStreamDefaultWriter", "WritableStreamDefaultController",
      "TransformStream", "TransformStreamDefaultController",
      "ByteLengthQueuingStrategy", "CountQueuingStrategy"]) {
    const value = globalThis[name];
    // A missing class stays missing rather than becoming `undefined`: an
    // export that answers undefined fails the import, which names the
    // surface, where an undefined member would fail at first use.
    if (typeof value !== "function") continue;
    mod[name] = value;
  }
    mod.default = mod;
    return mod;
  })();

  globalThis.__pi_virtual_modules["node:stream/web"] = __pi_stream_web_module;
  globalThis.__pi_virtual_modules["stream/web"] = __pi_stream_web_module;
})();
"#;

pub(crate) const PROMISES_MODULE: VirtualModule = VirtualModule {
    specifier: "node:stream/promises",
    aliases: &["stream/promises"],
    exports: PROMISES_EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:stream` publishes.
///
/// `addAbortSignal` is published as a named thrower rather than omitted, so a
/// caller that probes for it gets the host's own explanation instead of
/// `undefined is not a function`.
pub(crate) const EXPORTS: &[&str] = &[
    "Stream",
    "Readable",
    "Writable",
    "Duplex",
    "Transform",
    "PassThrough",
    "pipeline",
    "finished",
    "addAbortSignal",
    "getDefaultHighWaterMark",
    "isDisturbed",
    "getDefaultAutoDestroy",
    // The state probes the corpus calls: `isDestroyed` / `isErrored` /
    // `isReadable` / `destroy` are how an extension checks a stream it was
    // handed without keeping its own bookkeeping.
    "isDestroyed",
    "isErrored",
    "isReadable",
    "destroy",
];

/// Every name `node:stream/promises` publishes.
pub(crate) const PROMISES_EXPORTS: &[&str] = &["pipeline", "finished"];

/// The module object and its alias.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/stream-module.js"),
    "\n})();\n"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_export_list_matches_the_script() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}:")),
                "`{name}` is declared but the fragment does not publish it"
            );
        }
        assert_eq!(EXPORTS.len(), 16);
    }

    /// The fragment reads `Buffer` and `EventEmitter` out of the registry
    /// instead of the prelude's lexical scope, which is what makes it a
    /// Rust-owned script rather than a prelude section.
    #[test]
    fn the_fragment_reads_the_registry() {
        assert!(INSTALL_SCRIPT.contains("globalThis.__pi_virtual_modules[\"node:buffer\"].Buffer"));
        assert!(INSTALL_SCRIPT
            .contains("globalThis.__pi_virtual_modules[\"node:events\"].EventEmitter"));
        assert!(!INSTALL_SCRIPT.contains("__pi_buffer_ctor"));
    }

    #[test]
    fn the_fragment_registers_both_specifiers() {
        for specifier in ["node:stream", "stream"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }

    /// The promise form is a second name for the same functions, so it
    /// registers a second specifier pair in the shared fragment and declares
    /// only the two helpers it actually publishes.
    #[test]
    fn the_promises_module_shares_the_fragment() {
        assert_eq!(PROMISES_MODULE.install_script, INSTALL_SCRIPT);
        assert_eq!(PROMISES_EXPORTS.len(), 2);
        for name in PROMISES_EXPORTS {
            assert!(
                EXPORTS.contains(name),
                "`{name}` is published by `node:stream/promises` but not `node:stream`"
            );
        }
        for specifier in ["node:stream/promises", "stream/promises"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }
}
