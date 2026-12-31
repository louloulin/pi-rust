//! `node:tty` — the terminal-type queries.
//!
//! # The one honest answer this host can give
//!
//! `process.stdout` / `process.stderr` declare `isTTY: false` (see
//! `builtins/process.rs`: the streams behind them are the host's log, not
//! the terminal the TUI owns), and `process.stdin` is not the extension's at
//! all. So `tty.isatty(fd)` reads those declarations rather than calling
//! `isatty(3)` — a syscall would answer about the *process's* fds, which are
//! the TUI's, not about anything an extension could write to.
//!
//! `ReadStream` / `WriteStream` are published and refuse construction: they
//! are the classes node hands `fs.createReadStream` under a `stdio` option,
//! and a version that constructed would have to read an fd nothing is
//! serving. Same standing failure mode as `console.table` — loud, not
//! silent.

use super::VirtualModule;

/// `node:tty` (and the bare alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:tty",
    aliases: &["tty"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:tty` publishes, `default` excluded.
pub(crate) const EXPORTS: &[&str] = &["isatty", "ReadStream", "WriteStream"];

const INSTALL_SCRIPT: &str = r#"
(() => {
  const __pi_tty_module = (() => {
  /** The declared TTY-ness of each standard fd, per the process module. */
  function fdIsTty(fd) {
    if (fd === 0) return false; // stdin belongs to the host terminal
    const stream = fd === 2 ? globalThis.process.stderr : globalThis.process.stdout;
    return stream !== null && stream !== undefined && stream.isTTY === true;
  }

  const mod = {
    isatty: function isatty(fd) {
      const numeric = Number(fd);
      if (!Number.isInteger(numeric)) {
        throw new TypeError(
          'The "fd" argument must be of type number. Received ' +
            (fd === null ? "null" : typeof fd),
        );
      }
      return fdIsTty(numeric);
    },
  };
  // Loud, in the house style: a constructor that can never work answers a
  // TypeError naming what it would need, which is an actionable refusal and
  // not a stream that silently reads nothing.
  class TtyStream {
    constructor(fd) {
      throw new TypeError(
        "node:tty ReadStream / WriteStream require a terminal the pi extension host does not serve; process.stdout and process.stderr are the writable surfaces here",
      );
    }
  }
  mod.ReadStream = class ReadStream extends TtyStream {};
  mod.WriteStream = class WriteStream extends TtyStream {};
    mod.default = mod;
    return mod;
  })();

  globalThis.__pi_virtual_modules["node:tty"] = __pi_tty_module;
  globalThis.__pi_virtual_modules["tty"] = __pi_tty_module;
})();
"#;
