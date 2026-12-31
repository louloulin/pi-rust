//! Virtual modules whose behaviour the Rust host owns.
//!
//! A virtual module is a specifier the host answers without a file on
//! disk — `node:path`, `node:buffer`, `@earendil-works/pi-tui`. They used
//! to be built entirely by `runtime/prelude.mjs`; this module is where a
//! family lands once Rust owns it, and `prelude.mjs` shrinks by exactly
//! that family.
//!
//! Ownership here means three things, and all three are checked:
//!
//! * the *behaviour* is a Rust function, reached from JavaScript through
//!   the same `host_node_call` op table every other host operation uses;
//! * the *module object* is published by [`VirtualModule::install_script`],
//!   a Rust-owned literal the host evaluates once at boot;
//! * the *export list* is [`VirtualModule::exports`], and the host fails
//!   the boot if it disagrees with the names the script actually
//!   published. A family that grows an export and forgets the list is a
//!   load error, not a runtime `undefined`.
//!
//! The name is `builtins` rather than `virtual` because `virtual` is a
//! reserved word in Rust.

/// One virtual module a Rust implementation owns.
pub(crate) struct VirtualModule {
    /// The specifier the module is registered under, canonical form
    /// (`node:path`).
    pub(crate) specifier: &'static str,
    /// Bare aliases that resolve to the same value object (`path`).
    pub(crate) aliases: &'static [&'static str],
    /// Every name the module object publishes, `default` excluded: the
    /// host declares its own `default` when it builds the ESM facade.
    pub(crate) exports: &'static [&'static str],
    /// Script the host evaluates once at boot. It must publish the module
    /// object under [`Self::specifier`] and every alias in
    /// `globalThis.__pi_virtual_modules`.
    pub(crate) install_script: &'static str,
}

impl VirtualModule {
    /// The canonical specifier and every alias, in registration order.
    pub(crate) fn specifiers(&self) -> impl Iterator<Item = &'static str> + '_ {
        std::iter::once(self.specifier).chain(self.aliases.iter().copied())
    }
}

pub(crate) mod assert;
pub(crate) mod async_hooks;
pub(crate) mod buffer;
pub(crate) mod child_process;
pub(crate) mod console_module;
pub(crate) mod constants;
pub(crate) mod crypto;
pub(crate) mod diagnostics_channel;
pub(crate) mod dns;
pub(crate) mod events;
pub(crate) mod fs;
pub(crate) mod http;
pub(crate) mod http2;
pub(crate) mod https;
pub(crate) mod module;
pub(crate) mod net;
pub(crate) mod os;
pub(crate) mod path;
pub(crate) mod path_win32;
pub(crate) mod perf_hooks;
pub(crate) mod process;
pub(crate) mod querystring;
pub(crate) mod readline;
pub(crate) mod sqlite;
pub(crate) mod stream;
pub(crate) mod string_decoder;
pub(crate) mod test;
pub(crate) mod timers;
pub(crate) mod tls;
pub(crate) mod tty;
pub(crate) mod typebox;
pub(crate) mod url;
pub(crate) mod url_whatwg;
pub(crate) mod util;
pub(crate) mod v8;
pub(crate) mod vm;
pub(crate) mod worker_threads;
pub(crate) mod zlib;

/// Every module Rust owns, in boot order.
///
/// The order is the order they install in, not alphabetical, and it is the
/// only thing that decides it: an install script may reach for another
/// module through `globalThis.__pi_virtual_modules`, so a module that reads
/// one has to come after it. `node:buffer` is therefore ahead of `crypto`,
/// `string_decoder` and `zlib`, which read its `Buffer` while they install.
/// The prelude runs before all of them, so the modules it still owns
/// (`node:events`, `node:timers`, …) are always available to a script here,
/// and `node:buffer`'s own script reads none of them — it publishes
/// `globalThis.Buffer` itself, because the prelude can no longer install a
/// constructor that does not exist yet at that point.
pub(crate) fn registry() -> &'static [VirtualModule] {
    &[
        constants::MODULE,
        os::MODULE,
        path::MODULE,
        url::MODULE,
        buffer::MODULE,
        // `node:events` is what the stream / readline / fs / child_process
        // fragments read out of the registry while they install, so it is
        // the one module whose position the others depend on.
        events::MODULE,
        // `node:stream` and `node:readline` are classes in a fragment, but
        // they read `node:buffer` and `node:events` at install time, so the
        // order above is load-bearing.
        stream::MODULE,
        // `node:stream/promises` shares `node:stream`'s fragment, and the
        // install loop evaluates a fragment once per module that names it —
        // so this second evaluation rebuilds the classes and rewrites
        // `node:stream` itself. It therefore has to sit *immediately* after
        // `stream::MODULE`, before `node:net` reads `Duplex` out of the
        // registry: a later slot would leave `net.Socket` extending the
        // discarded class, and `socket instanceof stream.Duplex` would be
        // false.
        stream::PROMISES_MODULE,
        readline::MODULE,
        // `node:net` reads `node:stream`'s `Duplex` (which `Socket`
        // subclasses) and `node:buffer`'s `Buffer` while its fragment
        // evaluates, so it lands after both for the same reason `fs` does.
        net::MODULE,
        // `node:dns` reads nothing out of the registry — it is a shim over a
        // single `dns.lookup` host op — so its position is free; it sits
        // beside `node:net`, whose dial shares the same system resolver.
        dns::MODULE,
        dns::PROMISES_MODULE,
        // `node:timers` reads the host globals the prelude installed and
        // `node:async_hooks` reads nothing at all, so neither has a
        // position constraint beyond landing after the prelude.
        timers::MODULE,
        timers::PROMISES_MODULE,
        async_hooks::MODULE,
        // `node:worker_threads` reads nothing out of the registry — it is
        // the main-thread surface and a throwing `Worker` constructor — so
        // its position is free; it sits with the other host-capability
        // modules rather than in ecosystem-import order.
        worker_threads::MODULE,
        crypto::MODULE,
        string_decoder::MODULE,
        zlib::MODULE,
        util::MODULE,
        // `node:process` reads `node:events` while it installs — it is an
        // EventEmitter whose prototype chain ends there — so it has to come
        // after the prelude has published `node:events`.
        process::MODULE,
        // `node:assert` reads `node:util`'s `inspect` and `types` while it
        // installs, so it has to come after `util` — which is the only reason
        // it is not simply alphabetical.
        assert::MODULE,
        assert::STRICT_MODULE,
        // `node:fs` reads `node:buffer` (Rust-owned, ahead of it) and
        // `node:events` (prelude-owned, therefore installed before any
        // module here) while its fragment evaluates, which is why it comes
        // after `buffer` and not where its alphabet would put it.
        fs::MODULE,
        fs::PROMISES_MODULE,
        // `node:child_process` reads `node:buffer` and `node:events` from
        // the registry while its fragment evaluates, so it lands after
        // `buffer` for the same reason `fs` does.
        child_process::MODULE,
        // `node:http` reads `node:buffer` (for the response body it hands
        // to the host) and `node:events` (all four of its Node classes are
        // `EventEmitter`s) out of the registry while its fragment
        // evaluates, so the only constraint is that it lands after both --
        // which is the same reason `child_process` above sits where it does.
        // `node:http` is the family a pi extension reaches for to park an
        // OAuth callback, so it goes next to the other two host-side-effect
        // modules rather than in the order the ecosystem imports them.
        http::MODULE,
        module::MODULE,
        // `node:https` reads `node:http` out of the registry while its
        // fragment evaluates — the whole module is the wrapper — so it
        // lands directly after `http`. `node:vm` reads nothing at all, so
        // its position is free and it sits with the other refused modules.
        https::MODULE,
        vm::MODULE,
        // `node:perf_hooks` reads the host's `globalThis.performance` — a
        // prelude-installed global, therefore already in place — and touches
        // no other module, so its position is free. It goes after `vm` with
        // the other lightweight surfaces.
        perf_hooks::MODULE,
        // `node:v8` reads `Buffer` (a prelude global) and `process` (Rust-owned
        // above), never another registry entry, so its position is free too.
        v8::MODULE,
        // `typebox` is not a `node:*` builtin but follows the same three
        // layers: the module object, the export list and the specifier
        // identity are all Rust-owned. It reads no other module out of the
        // registry -- the only host global it needs is `__pi_node_call` --
        // so its position is free, and it goes last because the SDK
        // namespace in the prelude re-exports its `Type`.
        typebox::MODULE,
        // The legacy query-string codec. `URLSearchParams` answers a
        // different contract, and the differences are observable: custom
        // separator / equator, `maxKeys`, and `+`-is-a-space on decode.
        querystring::MODULE,
        // `node:sqlite` reads `Buffer` (a prelude/registry global, installed
        // ahead of it) inside its methods, so its position is free.
        sqlite::MODULE,
        // `node:tls` reads the `net` module's `Socket` at install time, so it
        // lands after `net` — the same load-bearing ordering `node:https`
        // has against `node:http`.
        tls::MODULE,
        // `node:http2` reads `node:events` and `node:buffer` at install time,
        // both long since registered.
        http2::MODULE,
        // `node:test` reads `console` and `process` inside its methods, both
        // installed ahead of it, so its position is free.
        test::MODULE,
        // The subpaths over fragments other modules own: util's value
        // predicates, the WHATWG stream re-export, the console, and the two
        // small ones.
        util::TYPES_MODULE,
        stream::WEB_MODULE,
        console_module::MODULE,
        tty::MODULE,
        diagnostics_channel::MODULE,
    ]
}

/// The Rust-owned module registered under `specifier`, if any.
pub(crate) fn module_for(specifier: &str) -> Option<&'static VirtualModule> {
    registry()
        .iter()
        .find(|module| module.specifiers().any(|known| known == specifier))
}
