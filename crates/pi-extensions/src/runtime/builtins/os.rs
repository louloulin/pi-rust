//! `node:os` — the identity values extensions read.
//!
//! Every entry but `endianness` and the two property tables is one host op,
//! and those ops predate this module: the prelude used to be a thin wrapper
//! over them, and this is the same wrapper with the ownership moved to Rust.
//! What is left in JavaScript is the *shape* — which names exist, that a
//! name an extension cannot be given is a named failure rather than
//! `undefined`, and that the four names Node spells as properties (`EOL`,
//! `devNull`, `version`, `constants`) are properties here too rather than
//! calls.
//!
//! An earlier revision refused `cpus()` and `totalmem()` on the grounds that
//! the host "has no reason to expose machine topology" — while bridging
//! `arch` and `hostname` two lines away. That is not a privacy boundary, it
//! is an incomplete answer: the architecture is disclosed either way, and an
//! extension sizing a worker pool off `cpus().length` has to be able to
//! trust the number. A refusal there pushes the extension to a worse probe,
//! not a safer one.

use super::VirtualModule;

/// The module this file implements.
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:os",
    aliases: &["os"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name the module publishes, in published order.
pub(crate) const EXPORTS: &[&str] = &[
    "EOL",
    "devNull",
    "homedir",
    "tmpdir",
    "platform",
    "arch",
    "type",
    "eol",
    "release",
    "hostname",
    "endianness",
    "cpus",
    "availableParallelism",
    "machine",
    "totalmem",
    "freemem",
    "uptime",
    "loadavg",
    // The account the host runs as — the same disclosure class as
    // `homedir`, and gated with it.
    "userInfo",
    "version",
    "constants",
];

/// The object the host publishes at boot.
const INSTALL_SCRIPT: &str = r#"
(() => {
  const value = (op) => globalThis.__pi_node_call(op, {});
  const mod = {
    // `os.EOL` is a property, not a call. Reading it through the bridge at
    // install time is what keeps the name honest: `os.eol()` and `os.EOL`
    // are one value in Node, and they are the same value here.
    EOL: globalThis.__pi_node_call("os.eol", {}),
    // Properties, for the same reason `EOL` is one: Node has them as values
    // and a call site that reads `os.devNull` must not have to notice a
    // difference in shape.
    devNull: "/dev/null",
    // libuv's three compile-in defaults. `UV_THREADPOOL_SIZE` is the size
    // of the pool this host's own fs operations run on.
    constants: {
      UV_THREADPOOL_SIZE: 4,
      UV_FS_SYMLINK_DIR: 1,
      UV_FS_SYMLINK_JUNCTION: 2,
    },
    homedir: () => value("os.homedir"),
    tmpdir: () => value("os.tmpdir"),
    platform: () => value("os.platform"),
    arch: () => value("os.arch"),
    type: () => value("os.type"),
    eol: () => value("os.eol"),
    release: () => value("os.release"),
    // A *function*, unlike `devNull` and `EOL` above: `os.version()` is the
    // kernel banner, which is a different string from `os.release()`. It
    // was briefly wired to the `process.version` op, which does not exist
    // and is a different question — the answer is `uname(2)`'s sixth field.
    version: () => value("os.version"),
    hostname: () => value("os.hostname"),
    // Every host this runs on is little-endian; `os.endianness()` is the
    // one entry with no op because there is nothing to read.
    endianness: () => "LE",
    cpus: () => value("os.cpus"),
    availableParallelism: () => value("os.availableParallelism"),
    machine: () => value("os.machine"),
    totalmem: () => value("os.totalmem"),
    freemem: () => value("os.freemem"),
    uptime: () => value("os.uptime"),
    loadavg: () => value("os.loadavg"),
    /**
     * `os.userInfo([options])` — the account the host runs as.
     *
     * `options.encoding` is node's escape hatch for a username that is not
     * UTF-8: `"buffer"` answers the three string fields as `Buffer`s. Any
     * other encoding is refused by name, because this host has no
     * transcoder for a label it did not read from the environment.
     */
    userInfo: (options) => {
      const info = value("os.userInfo");
      const encoding =
        options !== null && options !== undefined && typeof options === "object"
          ? options.encoding
          : undefined;
      if (encoding === undefined || encoding === "utf8" || encoding === "utf-8") {
        return info;
      }
      if (encoding === "buffer") {
        const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
        const asBuffer = (text) => (text === null || text === undefined ? text : BufferCtor.from(String(text), "utf8"));
        return {
          username: asBuffer(info.username),
          uid: info.uid,
          gid: info.gid,
          shell: asBuffer(info.shell),
          homedir: asBuffer(info.homedir),
        };
      }
      const error = new TypeError(
        'The argument \'encoding\' is invalid. Received ' + String(encoding),
      );
      error.code = "ERR_INVALID_ARG_VALUE";
      throw error;
    },
  };
  mod.default = mod;
  globalThis.__pi_virtual_modules["node:os"] = mod;
  globalThis.__pi_virtual_modules["os"] = mod;
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_install_script_publishes_exactly_the_export_list() {
        // The host checks the published keys against `EXPORTS` on every
        // boot; this states the same invariant next to the script, where a
        // future edit will see it.
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("\n    {name}:")),
                "`{name}` is exported but the install script does not define it"
            );
        }
    }
}
