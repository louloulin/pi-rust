//! `node:process` — the process object, moved out of `runtime/prelude.mjs`.
//!
//! # What was here before
//!
//! The prelude owned the whole object: `env`, `platform`, `arch`, `pid`,
//! `cwd()`, `nextTick`, `version`, `versions`, `exitCode`, `stdout.write`,
//! `stderr.write` and `kill`. Every one of those was a thin wrapper over a
//! host op that already existed, and the object itself was the only place
//! the *shape* lived.
//!
//! # What the differential found
//!
//! `tests/fixtures/process_probe.mjs` runs verbatim here and under Node
//! v24.16.0, which recorded `tests/fixtures/process_node.json`. The recording
//! is why this module is bigger than the code it replaced:
//!
//! * **`process` is an `EventEmitter`.** `process.on("exit")` and
//!   `process.on("SIGINT")` are the corpus's way to hook a shutdown, and the
//!   prelude's object had no `on` at all, so `process.on(...)` was a
//!   `TypeError`. Node's process inherits from a prototype whose own
//!   prototype is `EventEmitter.prototype` — `process instanceof EventEmitter`
//!   is true and `'on' in process` is true while `Object.keys(process)`
//!   does *not* carry `on`. The install script rebuilds exactly that chain,
//!   which is why the EventEmitter methods work without becoming exports.
//! * **`nextTick` runs after the microtask queue, not before it.** In an ES
//!   module Node's order is `promise,tick`; `queueMicrotask` once gives
//!   `tick,promise`. The script hops twice, which is the same observable
//!   order: the first hop lands behind everything already queued *and*
//!   behind the promise, the second runs the callback.
//! * **`exitCode` starts `undefined`**, not `0`. Extensions branch on
//!   `process.exitCode === undefined` to tell "nothing set it" from "it was
//!   set to 0", and the prelude answered `0` from the first read.
//! * **`process.exit()` cannot exit.** Node terminates the process; this host
//!   is a daemon whose life is not an extension's to end. The call fires the
//!   `exit` listeners, records the request on the host log, and throws
//!   `ERR_PI_PROCESS_EXIT` — a named refusal rather than a silent return that
//!   would let an extension believe it had exited.
//! * **`emitWarning` is asynchronous and has an internal listener.** Node
//!   installs one `warning` listener at boot that prints to stderr only when
//!   the caller has not added one of its own, and `emitWarning` emits on the
//!   next tick. Copying that is what makes `listenerCount("warning") === 1`
//!   at boot, which is what Node answers.
//!
//! # Where the numbers come from
//!
//! * `rss` is the live resident set, read through `sysinfo` — the same
//!   quantity `uv_resident_set_memory` answers with, and unlike `getrusage`'s
//!   `ru_maxrss` it is not a high-water mark.
//! * `heapTotal` / `heapUsed` / `external` / `arrayBuffers` are QuickJS's own
//!   allocator accounting (`JS_ComputeMemoryUsage`, through the safe
//!   `Runtime::memory_usage`). It is refreshed by a background task because
//!   the only reachable accessor is `AsyncRuntime::memory_usage()`, which is
//!   `async`, while a host op is synchronous; the task wakes twice a second
//!   and the op reads the last snapshot. See [`EngineMemory`].
//! * `cpuUsage` / `resourceUsage` are `getrusage(2)`, which is what Node
//!   reads too (`uv_getrusage`). `resourceUsage`'s sixteen names are a
//!   rename of the sixteen `rusage` fields, not a second computation.
//! * `uptime` and `hrtime` are `CLOCK_MONOTONIC`, the clock Node's `uv_hrtime`
//!   uses, so `hrtime` values are comparable across the two runtimes.
//!
//! # What is deliberately absent
//!
//! `stdin`, `initgroups` / `setuid`-family, `dlopen`, `binding` and the
//! `_`-prefixed internals. `abort` / `umask` / `chdir` are published but
//! refuse by name: `abort` would kill a daemon other sessions are attached
//! to, and the other two are process-global mutations (`umask(2)` is an
//! `unsafe fn` in `nix`) that would move the ground under every other
//! extension. `stdin` is the host's, and `readline` already reports its
//! absence by name. `docs/NODE_BUILTINS.md` carries the list.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde_json::{json, Value};

use super::VirtualModule;

/// The module this file implements.
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:process",
    aliases: &["process"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every own name the module publishes, in Node's own-key order restricted
/// to the names this host answers.
///
/// The list is not Node's eighty-three. Names that need a facility this host
/// does not have (`stdin`, `abort`, `umask`, `chdir`, the `setuid` family,
/// `binding`, `dlopen`, `report`, the private `_`-prefixed internals) are
/// left out rather than stubbed, the same rule `node:os` follows for
/// `cpus()`. `on` / `once` / `emit` are absent on purpose: Node has them on
/// the prototype, not as own keys, and the install script gives this object
/// the same prototype.
pub(crate) const EXPORTS: &[&str] = &[
    "version",
    "versions",
    "arch",
    "platform",
    "release",
    "exitCode",
    "config",
    "uptime",
    "cpuUsage",
    "resourceUsage",
    "memoryUsage",
    "constrainedMemory",
    "availableMemory",
    "kill",
    "exit",
    "hrtime",
    "getuid",
    "geteuid",
    "getgid",
    "getegid",
    "getgroups",
    "allowedNodeEnvironmentFlags",
    "features",
    "emitWarning",
    "nextTick",
    "sourceMapsEnabled",
    "setSourceMapsEnabled",
    "getBuiltinModule",
    "stdin",
    "stdout",
    // Node's `abort` / `umask` / `chdir` are published as named refusals
    // rather than left out: an extension that calls one should learn why it
    // cannot, not that `process.chdir` is not a function. See the install
    // script for each refusal's reason.
    "abort",
    "umask",
    "chdir",
    "stderr",
    "env",
    "title",
    "argv",
    "execArgv",
    "pid",
    "ppid",
    "execPath",
    "debugPort",
    "argv0",
    "cwd",
];

/// QuickJS's allocator accounting, kept current by a background task.
///
/// Why a cache instead of a call: `JS_ComputeMemoryUsage` needs the runtime,
/// and the only handle this host has is `rquickjs_core::AsyncRuntime`, whose
/// `memory_usage` is `async` because it takes a lock. A host op is
/// synchronous and is often called *from inside* JS execution — the one
/// moment the runtime lock is held — so awaiting it there would deadlock.
/// The refresh task holds the lock only between JS calls, and the op reads
/// atomics.
#[derive(Debug, Default)]
pub(crate) struct EngineMemory {
    /// `JSMemoryUsage::malloc_size` — what the engine's allocator holds.
    heap_total: AtomicU64,
    /// `JSMemoryUsage::memory_used_size` — the live part of the above.
    heap_used: AtomicU64,
    /// `JSMemoryUsage::binary_object_size` — ArrayBuffers and typed arrays,
    /// which is the only engine-external allocation QuickJS accounts for.
    binary: AtomicU64,
}

impl EngineMemory {
    /// A snapshot with every field at zero, before the first refresh.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Record one `JS_ComputeMemoryUsage` result.
    pub(crate) fn store(&self, usage: &rquickjs_core::runtime::MemoryUsage) {
        // All three fields are `i64` in the bindings and are counts, so the
        // cast to `u64` cannot see a negative — but a zero-length `i64` is
        // not the same as a missing one, so the clamp is spelled out.
        let nonnegative = |value: i64| u64::try_from(value).unwrap_or(0);
        self.heap_total
            .store(nonnegative(usage.malloc_size), Ordering::Relaxed);
        self.heap_used
            .store(nonnegative(usage.memory_used_size), Ordering::Relaxed);
        self.binary
            .store(nonnegative(usage.binary_object_size), Ordering::Relaxed);
    }

    /// `(heapTotal, heapUsed, external, arrayBuffers)`.
    ///
    /// `external` and `arrayBuffers` are both the binary-object total: in a
    /// V8 runtime they are different pools, in QuickJS there is one, and
    /// answering a second number would mean inventing it.
    pub(crate) fn snapshot(&self) -> (u64, u64, u64, u64) {
        let binary = self.binary.load(Ordering::Relaxed);
        (
            self.heap_total.load(Ordering::Relaxed),
            self.heap_used.load(Ordering::Relaxed),
            binary,
            binary,
        )
    }
}

/// `process.memoryUsage()`.
///
/// `rss` is read live, because it is cheap and changes; the engine fields
/// come from the last [`EngineMemory`] refresh.
pub(crate) fn memory_usage(engine: &EngineMemory) -> Value {
    let (heap_total, heap_used, external, array_buffers) = engine.snapshot();
    json!({
        "rss": resident_set_bytes(),
        "heapTotal": heap_total,
        "heapUsed": heap_used,
        "external": external,
        "arrayBuffers": array_buffers,
    })
}

/// The live resident set of this process, in bytes.
///
/// The probe process is asked for one pid, so this reads one `/proc` entry
/// on Linux and one `task_info` on macOS — not a whole-machine scan.
fn resident_set_bytes() -> u64 {
    let mut system = sysinfo::System::new();
    let pid = sysinfo::Pid::from_u32(std::process::id());
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[pid]),
        true,
        sysinfo::ProcessRefreshKind::nothing().with_memory(),
    );
    system
        .process(pid)
        .map(|process| process.memory())
        .unwrap_or(0)
}

/// `process.availableMemory()` — the OS's reusable memory, in bytes.
pub(crate) fn available_memory() -> u64 {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    system.available_memory()
}

/// `process.uptime()` — seconds since this host's runtime was built.
///
/// Node measures from its own start. This host measures from the moment the
/// extension host was constructed, which is the closest moment it has to
/// its own start and is what an extension means by "how long has this been
/// running".
pub(crate) fn uptime(started: Instant) -> f64 {
    started.elapsed().as_secs_f64()
}

/// `process.hrtime()` — `(seconds, nanoseconds)` on `CLOCK_MONOTONIC`.
#[cfg(unix)]
pub(crate) fn hrtime() -> (i64, i64) {
    use nix::time::{clock_gettime, ClockId};
    match clock_gettime(ClockId::CLOCK_MONOTONIC) {
        Ok(now) => {
            let seconds = now.tv_sec();
            let nanoseconds = now.tv_nsec();
            (seconds, nanoseconds)
        }
        // A monotonic clock that cannot be read is not a state this host can
        // do anything about, and the only clock left is wall time, which can
        // go backwards. Zero is a fixed point; the caller's own arithmetic
        // still subtracts consistently as long as the clock keeps answering.
        Err(_) => (0, 0),
    }
}

/// `process.hrtime()` on platforms without `nix::time`.
#[cfg(not(unix))]
pub(crate) fn hrtime() -> (i64, i64) {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let elapsed = START.get_or_init(Instant::now).elapsed();
    (elapsed.as_secs() as i64, i64::from(elapsed.subsec_nanos()))
}

/// `process.cpuUsage()` — cumulative user and system CPU time, in
/// microseconds.
///
/// The base is `getrusage(RUSAGE_SELF)`, exactly Node's `uv_getrusage`, so a
/// caller that diffs two readings gets the same interval Node would report.
#[cfg(unix)]
pub(crate) fn cpu_usage() -> Value {
    match nix::sys::resource::getrusage(nix::sys::resource::UsageWho::RUSAGE_SELF) {
        Ok(usage) => {
            let ru = usage.as_ref();
            json!({
                "user": timeval_micros(ru.ru_utime.tv_sec, ru.ru_utime.tv_usec),
                "system": timeval_micros(ru.ru_stime.tv_sec, ru.ru_stime.tv_usec),
            })
        }
        Err(_) => json!({ "user": 0, "system": 0 }),
    }
}

/// `process.cpuUsage()` where `getrusage` is unreachable.
#[cfg(not(unix))]
pub(crate) fn cpu_usage() -> Value {
    json!({ "user": 0, "system": 0 })
}

/// `process.resourceUsage()` — Node's sixteen names over the sixteen
/// `rusage` fields.
///
/// `maxRSS` is normalized to kilobytes, which is what Node publishes:
/// `rusage.ru_maxrss` is bytes on macOS and kilobytes elsewhere.
#[cfg(unix)]
pub(crate) fn resource_usage() -> Value {
    match nix::sys::resource::getrusage(nix::sys::resource::UsageWho::RUSAGE_SELF) {
        Ok(usage) => {
            let ru = usage.as_ref();
            let max_rss = if cfg!(target_os = "macos") {
                ru.ru_maxrss / 1024
            } else {
                ru.ru_maxrss
            };
            json!({
                "userCPUTime": timeval_micros(ru.ru_utime.tv_sec, ru.ru_utime.tv_usec),
                "systemCPUTime": timeval_micros(ru.ru_stime.tv_sec, ru.ru_stime.tv_usec),
                "maxRSS": max_rss,
                "sharedMemorySize": ru.ru_ixrss,
                "unsharedDataSize": ru.ru_idrss,
                "unsharedStackSize": ru.ru_isrss,
                "minorPageFault": ru.ru_minflt,
                "majorPageFault": ru.ru_majflt,
                "swappedOut": ru.ru_nswap,
                "fsRead": ru.ru_inblock,
                "fsWrite": ru.ru_oublock,
                "ipcSent": ru.ru_msgsnd,
                "ipcReceived": ru.ru_msgrcv,
                "signalsCount": ru.ru_nsignals,
                "voluntaryContextSwitches": ru.ru_nvcsw,
                "involuntaryContextSwitches": ru.ru_nivcsw,
            })
        }
        Err(_) => zeroed_resource_usage(),
    }
}

/// `process.resourceUsage()` where `getrusage` is unreachable.
#[cfg(not(unix))]
pub(crate) fn resource_usage() -> Value {
    zeroed_resource_usage()
}

/// Node's sixteen resource names with every value at zero, for the platforms
/// where `getrusage` is not the path this host takes.
fn zeroed_resource_usage() -> Value {
    json!({
        "userCPUTime": 0,
        "systemCPUTime": 0,
        "maxRSS": 0,
        "sharedMemorySize": 0,
        "unsharedDataSize": 0,
        "unsharedStackSize": 0,
        "minorPageFault": 0,
        "majorPageFault": 0,
        "swappedOut": 0,
        "fsRead": 0,
        "fsWrite": 0,
        "ipcSent": 0,
        "ipcReceived": 0,
        "signalsCount": 0,
        "voluntaryContextSwitches": 0,
        "involuntaryContextSwitches": 0,
    })
}

/// A `timeval` as microseconds, the unit Node reports.
///
/// The two halves are passed as scalars because `tv_usec` is `i32` on macOS
/// and `i64` on Linux; `Into<i64>` accepts both.
#[cfg(unix)]
fn timeval_micros(seconds: i64, micros: impl Into<i64>) -> i64 {
    seconds * 1_000_000 + micros.into()
}

/// The names the install script defines, so a typo fails next to the script.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/node-errors.js"),
    "\n  // Read from the crate rather than typed twice, so `process.versions.pi`\n",
    "  // and the package cannot disagree.\n  const HOST_VERSION = \"",
    env!("CARGO_PKG_VERSION"),
    "\";\n",
    r#"
  const call = (op, args) => globalThis.__pi_node_call(op, args);
  const EventEmitter = globalThis.__pi_virtual_modules["node:events"].EventEmitter;

  const writeThroughHost = (level, chunk) => {
    if (typeof globalThis.host_log === "function") globalThis.host_log(level, String(chunk));
    return true;
  };

  // `env` is resolved per read rather than snapshotted at module init. The
  // shim is host-wide and evaluates before any extension is attributed to a
  // call, so an eager snapshot would be answered by the *global* policy —
  // a deployment denying `env` could not construct its own host — and it
  // would cache the whole environment for extensions the policy never got
  // to judge. Re-reading means `Capability::Env` is decided against the
  // extension that is actually asking.
  //
  // The overlay keeps `process.env.X = y` visible to later reads. It is only
  // ever merged into a read that has already passed the gate, so a refused
  // extension never sees another extension's writes either.
  const envOverlay = Object.create(null);

  // `execPath` / `argv0` / `argv` answer to the same `Env` capability as
  // `os.homedir`, so they are read lazily: an eager read here would fail the
  // *boot* for a host that withholds `env`, and a boot failure takes every
  // extension down instead of the one read that asked.
  let execInfo = null;
  const exec = () => (execInfo === null ? (execInfo = call("process.exec", {})) : execInfo);
  let argvCache = null;

  let sourceMaps = false;

  const mod = {
    version: "v0.0.0-pi-rust",
    versions: Object.freeze({ pi: HOST_VERSION }),
    arch: call("process.arch", {}),
    platform: call("process.platform", {}),
    release: Object.freeze({ name: "node", lts: "pi-rust" }),
    // Node leaves this undefined until something sets it; `0` is the exit
    // status that means "nothing asked for a status".
    exitCode: undefined,
    config: Object.freeze({ variables: Object.freeze({}), target_defaults: Object.freeze({}) }),
    uptime: function uptime() {
      return call("process.uptime", {});
    },
    cpuUsage: function cpuUsage(prevValue) {
      const now = call("process.cpuUsage", {});
      if (prevValue === undefined || prevValue === null) return now;
      if (typeof prevValue !== "object" || Array.isArray(prevValue)) {
        throw invalidArgType(
          'The "prevValue" argument must be of type object. Received ' + describe(prevValue),
        );
      }
      if (typeof prevValue.user !== "number") {
        throw invalidArgType(
          'The "prevValue.user" property must be of type number. Received ' + describe(prevValue.user),
        );
      }
      if (typeof prevValue.system !== "number") {
        throw invalidArgType(
          'The "prevValue.system" property must be of type number. Received ' + describe(prevValue.system),
        );
      }
      return { user: now.user - prevValue.user, system: now.system - prevValue.system };
    },
    resourceUsage: function resourceUsage() {
      return call("process.resourceUsage", {});
    },
    memoryUsage: function memoryUsage() {
      return call("process.memoryUsage", {});
    },
    // No cgroup limit is read, so Node's "unconstrained" answer of 0 is the
    // honest one; `availableMemory` is the OS's reusable memory.
    constrainedMemory: function constrainedMemory() {
      return 0;
    },
    availableMemory: function availableMemory() {
      return call("process.availableMemory", {});
    },
    // Node's `process.kill` can signal *any* process on the machine. The
    // host op is the only place that can be trusted to ask the kernel, and
    // it only does so for a pid this host itself spawned — so the shim
    // forwards and lets the host refuse. Doing the syscall here instead
    // would be an unmediated signalling primitive outside every gate the
    // plan installs on `pi.exec`.
    //
    // `this` is deliberately unused: the corpus does
    // `process.kill.bind(process)`
    // (`pi-background-tasks/dist/src/core/registry.js:566`), which rebinds
    // it, and Node's own `process.kill` does not read `this`.
    kill: (pid, signal) => {
      const target = Number(pid);
      if (!Number.isInteger(target)) {
        throw new TypeError('The "pid" argument must be an integer. Received ' + String(pid));
      }
      return call("process.kill", {
        pid: target,
        signal: signal === undefined ? "SIGTERM" : signal,
      });
    },
    // Node terminates the process here. This host is a daemon whose life an
    // extension does not own, so the request is recorded, the `exit`
    // listeners run exactly as Node runs them, and the call refuses by name
    // instead of returning as if it had worked.
    exit: function exit(code) {
      const exitCode = code === undefined ? 0 : Number(code);
      mod.exitCode = exitCode;
      try {
        mod.emit("exit", exitCode);
      } catch (_) {
        /* a throwing `exit` listener must not change the refusal */
      }
      writeThroughHost(
        "error",
        "process.exit(" + String(exitCode) + ") requested by an extension; the pi extension host keeps running\n",
      );
      const refusal = new Error("process.exit(" + String(exitCode) + ")");
      refusal.code = "ERR_PI_PROCESS_EXIT";
      refusal.exitCode = exitCode;
      throw refusal;
    },
    // Node aborts the process (SIGABRT, a core dump where enabled). This
    // host is a daemon other sessions are attached to, so the call refuses
    // by name instead.
    abort: function abort() {
      const refusal = new Error("process.abort() was called by an extension");
      refusal.code = "ERR_PI_PROCESS_ABORT";
      throw refusal;
    },
    // `umask` is process-global and both reading and writing it go through
    // `umask(2)` — `nix` marks that call `unsafe`, and this crate is
    // `#![forbid(unsafe_code)]`. A no-op would be worse than the refusal:
    // a caller that believes it relaxed the mode would go on to create
    // files under a mask it did not set.
    umask: function umask() {
      const refusal = new Error(
        "process.umask() is not available in the pi extension host: the umask is process-global and this host cannot read or set it without an unsafe call",
      );
      refusal.code = "ERR_PI_PROCESS_UMASK";
      throw refusal;
    },
    // `chdir` would move the *daemon*, changing what every other
    // extension's relative path resolves against, and the TUI's own cwd
    // with it. An extension's cwd is its `ToolContext.cwd`, which is what
    // `process.cwd()` answers above.
    chdir: function chdir() {
      const refusal = new Error(
        "process.chdir() is not available in the pi extension host: the working directory is the daemon's, and an extension's relative paths resolve from ToolContext.cwd",
      );
      refusal.code = "ERR_PI_PROCESS_CHDIR";
      throw refusal;
    },
    hrtime: Object.assign(
      function hrtime(time) {
        const now = call("process.hrtime", {});
        if (time === undefined || time === null) return [now.sec, now.nsec];
        if (!Array.isArray(time)) {
          throw invalidArgType(
            'The "time" argument must be an instance of Array. Received ' + describe(time),
          );
        }
        if (time.length !== 2) {
          throw outOfRange(
            'The value of "time" is out of range. It must be 2. Received ' + numberText(time.length),
          );
        }
        let sec = now.sec - time[0];
        let nsec = now.nsec - time[1];
        if (nsec < 0) {
          sec -= 1;
          nsec += 1e9;
        }
        return [sec, nsec];
      },
      {
        bigint: function hrtimeBigInt() {
          const now = call("process.hrtime", {});
          return BigInt(now.sec) * 1000000000n + BigInt(now.nsec);
        },
      },
    ),
    getuid: () => call("process.getuid", {}),
    geteuid: () => call("process.geteuid", {}),
    getgid: () => call("process.getgid", {}),
    getegid: () => call("process.getegid", {}),
    getgroups: () => call("process.getgroups", {}),
    // The host reads no `NODE_OPTIONS` flag at all, so the honest set is
    // empty: `allowedNodeEnvironmentFlags.has(x)` answering `true` would
    // promise behaviour that does not happen. It is still a real `Set`, so
    // the `.has` call sites in the ecosystem keep working.
    allowedNodeEnvironmentFlags: new Set(),
    features: Object.freeze({
      inspector: false,
      debug: false,
      uv: false,
      ipv6: true,
      // `node:tls` landed, so these three became true: the ALPN extension is
      // negotiated (`http2` requires it), SNI is sent from `servername`, and
      // the stacks are rustls rather than OpenSSL — which is what
      // `openssl_is_boringssl` being false already said. OCSP stapling is
      // still absent, so that one stays false.
      tls_alpn: true,
      tls_sni: true,
      tls_ocsp: false,
      tls: true,
      openssl_is_boringssl: false,
      cached_builtins: true,
      require_module: true,
      quic: false,
      // Node 24's value for the type-stripping build; this host transpiles
      // TypeScript through SWC and reports the same key.
      typescript: "strip",
    }),
    // Node emits the warning on the next tick, and its internal listener
    // prints only when the caller added none of its own
    // (`internal/process/warning.js`). Both halves are copied because they
    // are observable: `listenerCount("warning")` is 1 at boot in Node.
    emitWarning: function emitWarning(warning, type, code, ctor) {
      let detail;
      let warningType = type;
      let warningCode = code;
      let warningCtor = ctor;
      if (warningType !== null && typeof warningType === "object") {
        detail = warningType;
        warningType = undefined;
        warningCode = undefined;
      } else if (typeof warningType === "function") {
        warningCtor = warningType;
        warningType = undefined;
        warningCode = undefined;
      }
      if (typeof warningCode === "function") {
        warningCtor = warningCode;
        warningCode = undefined;
      }
      let emitted;
      if (typeof warning === "string") {
        emitted = new Error(warning);
        emitted.name = warningType || "Warning";
        if (warningCode) emitted.code = warningCode;
        if (detail && detail.detail !== undefined) emitted.detail = detail.detail;
      } else if (warning instanceof Error) {
        emitted = warning;
        if (warningType) emitted.name = warningType;
        if (warningCode && emitted.code === undefined) emitted.code = warningCode;
      } else {
        throw invalidArgType(
          'The "warning" argument must be of type string or an instance of Error. Received ' +
            describe(warning),
        );
      }
      // `ctor` names the constructor Node would use for the emitted value;
      // this host emits the `Error` itself, so the option is accepted and
      // not applied. See docs/NODE_BUILTINS.md.
      void warningCtor;
      mod.nextTick(doEmitWarning, emitted);
    },
    // `nextTick` runs after the microtask queue, not before it: in an ES
    // module Node answers `promise,tick` for a tick and a promise queued in
    // that order, and one `queueMicrotask` hop answers `tick,promise`. The
    // second hop is what puts the callback behind everything already
    // queued.
    nextTick: function nextTick(callback, ...args) {
      if (typeof callback !== "function") {
        throw invalidArgType(
          'The "callback" argument must be of type function. Received ' + describe(callback),
        );
      }
      __pi_schedule(() => __pi_schedule(() => callback.apply(null, args)));
    },
    setSourceMapsEnabled: function setSourceMapsEnabled(enabled) {
      if (typeof enabled !== "boolean") {
        throw invalidArgType(
          'The "enabled" argument must be of type boolean. Received ' + describe(enabled),
        );
      }
      sourceMaps = enabled;
    },
    getBuiltinModule: function getBuiltinModule(id) {
      if (typeof id !== "string") {
        throw invalidArgType(
          'The "id" argument must be of type string. Received ' + describe(id),
        );
      }
      const modules = globalThis.__pi_virtual_modules;
      if (Object.prototype.hasOwnProperty.call(modules, id)) return modules[id];
      const prefixed = id.startsWith("node:") ? id : "node:" + id;
      if (Object.prototype.hasOwnProperty.call(modules, prefixed)) return modules[prefixed];
      return undefined;
    },
    // The host's log is the stream behind both. `isTTY` is false because the
    // host owns the terminal: these are the recorded bytes, not a terminal
    // the extension can write to.
    stdout: { fd: 1, isTTY: false, write: (chunk) => writeThroughHost("info", chunk) },
    stderr: { fd: 2, isTTY: false, write: (chunk) => writeThroughHost("error", chunk) },
    /**
     * `process.stdin` — a readable that has already ended.
     *
     * The terminal belongs to the host: `pi-tui` reads it, and an extension
     * that consumed it would be competing with the composer. That is not a
     * reason to leave the name out, though — a process whose stdin is closed
     * (`/dev/null`, a cron job) hands out exactly this: a `Readable` that
     * ends immediately. So a package that attaches a listener, calls
     * `setEncoding` or asks `isTTY` behaves the way it would on a
     * stdin-less node process, instead of throwing on `undefined`.
     *
     * `readline` keeps its own, stronger answer — it reports
     * `ERR_READLINE_NO_INPUT` and offers the session UI dialog instead — so
     * the two do not disagree: this is "there is no input", and readline says
     * which channel to use instead.
     */
    stdin: (() => {
      const streamModule = globalThis.__pi_virtual_modules["node:stream"];
      const readable = new streamModule.Readable({
        read() {
          // EOF on the first read: there is no input to serve.
          this.push(null);
        },
      });
      readable.isTTY = false;
      readable.fd = 0;
      return readable;
    })(),
    title: "pi",
    execArgv: Object.freeze([]),
    pid: call("process.pid", {}),
    ppid: call("process.ppid", {}),
    debugPort: 9229,
    // The host sets `_pi_cwd` from the session's `ToolContext`; the bridge
    // `process.cwd` (the daemon's own directory) is only the fallback for
    // hosts that run without a session context.
    cwd: function cwd() {
      const contextCwd = globalThis._pi_cwd;
      if (typeof contextCwd === "string" && contextCwd.length > 0) return contextCwd;
      return call("process.cwd", {});
    },
  };

  const doEmitWarning = (warning) => {
    mod.emit("warning", warning);
  };

  const onWarning = (warning) => {
    if (mod.listenerCount("warning") > 1) return;
    const code = warning && warning.code ? " [" + warning.code + "]" : "";
    writeThroughHost(
      "error",
      "(node:" +
        String(mod.pid) +
        ") " +
        (warning && warning.name) +
        code +
        ": " +
        (warning && warning.message) +
        "\n",
    );
  };

  Object.defineProperty(mod, "env", {
    enumerable: true,
    configurable: true,
    get() {
      const live = call("process.env", {}) || {};
      // Always proxied, never a bare `live`: a write to an unwrapped copy
      // would land on an object the next read replaces, so
      // `env.X = y; env.X` would answer `undefined`.
      const inOverlay = (key) => Object.prototype.hasOwnProperty.call(envOverlay, key);
      return new Proxy(live, {
        set(target, key, value) {
          envOverlay[key] = String(value);
          return true;
        },
        // Deleting a variable this extension *set* removes it. Deleting one
        // of the host's is not honoured: the next read re-asks the host, so
        // the name comes back. Node unsets the real environment here, and
        // this host cannot — the environment belongs to the daemon, and
        // another extension may still be reading it.
        deleteProperty(target, key) {
          delete envOverlay[key];
          return true;
        },
        get(target, key) {
          if (inOverlay(key)) return envOverlay[key];
          return target[key];
        },
        // `has` / `getOwnPropertyDescriptor` / `ownKeys` consult the
        // overlay so an assignment is a real own property, which is what
        // Node's env proxy answers: `Object.keys(process.env)` lists a
        // variable the caller just set.
        has(target, key) {
          if (inOverlay(key)) return true;
          return key in target;
        },
        getOwnPropertyDescriptor(target, key) {
          if (inOverlay(key)) {
            return {
              value: envOverlay[key],
              writable: true,
              enumerable: true,
              configurable: true,
            };
          }
          return Object.getOwnPropertyDescriptor(target, key);
        },
        ownKeys(target) {
          const keys = Object.keys(target);
          for (const key of Object.keys(envOverlay)) {
            if (!keys.includes(key)) keys.push(key);
          }
          return keys;
        },
      });
    },
  });
  Object.defineProperty(mod, "sourceMapsEnabled", {
    enumerable: true,
    configurable: true,
    get: () => sourceMaps,
    set: (value) => mod.setSourceMapsEnabled(value),
  });
  Object.defineProperty(mod, "execPath", {
    enumerable: true,
    configurable: true,
    get: () => exec().execPath,
  });
  Object.defineProperty(mod, "argv0", {
    enumerable: true,
    configurable: true,
    get: () => exec().argv0,
  });
  Object.defineProperty(mod, "argv", {
    enumerable: true,
    configurable: true,
    get() {
      if (argvCache === null) argvCache = Object.freeze([exec().execPath]);
      return argvCache;
    },
  });

  // Node's process is an EventEmitter whose *prototype* is one, not the
  // EventEmitter prototype itself: `process instanceof EventEmitter` is
  // true, `'on' in process` is true, and `Object.keys(process)` has neither.
  // That is what lets `process.on("exit", …)` work without `on` becoming an
  // export of `node:process`.
  function process() {}
  const ProcessPrototype = Object.create(EventEmitter.prototype);
  Object.defineProperty(ProcessPrototype, "constructor", {
    value: process,
    writable: true,
    configurable: true,
  });
  Object.setPrototypeOf(mod, ProcessPrototype);

  // The `EventEmitter` constructor never runs on this object — the chain is
  // assembled by hand, the way Node assembles its own process prototype —
  // so the state its methods read is initialized here. Non-enumerable, so
  // these shim internals do not become exports of `node:process`.
  //
  // The three names and their order are node's (`_events`, `_eventsCount`,
  // `_maxListeners`), and they used to be `_listeners` / `_warned` /
  // `_maxListeners`, which meant `Object.getOwnPropertyNames(process)`
  // disagreed with node and `process._events` was `undefined` — the most
  // commonly read `EventEmitter` internal there is, and the one a
  // `process.on("warning")` extension or a `diagnostics_channel` subscriber
  // looks for. `_eventsCount` is the third of the three and is maintained
  // by `node:events` itself; it is declared here only because the
  // constructor did not run.
  Object.defineProperty(mod, "_events", {
    value: Object.create(null),
    writable: true,
    configurable: true,
  });
  Object.defineProperty(mod, "_eventsCount", {
    value: 0,
    writable: true,
    configurable: true,
  });
  Object.defineProperty(mod, "_maxListeners", {
    value:
      typeof __pi_event_emitter_default_max_listeners === "number"
        ? __pi_event_emitter_default_max_listeners
        : 10,
    writable: true,
    configurable: true,
  });

  mod.on("warning", onWarning);

  mod.default = mod;
  // Deliberately not frozen — see the note above
  // `globalThis.__pi_virtual_modules` in runtime/prelude.mjs.
  globalThis.__pi_virtual_modules["node:process"] = mod;
  globalThis.__pi_virtual_modules["process"] = mod;
  // `process` is a Node global, not just a module export: upstream examples
  // read `process.env` without importing anything. The prelude can no longer
  // install it because the object does not exist until this script runs.
  if (typeof globalThis.process === "undefined") {
    globalThis.process = mod;
  }
})();
"#
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_install_script_publishes_exactly_the_export_list() {
        for name in EXPORTS {
            let defined = INSTALL_SCRIPT.contains(&format!("\n    {name}:"))
                || INSTALL_SCRIPT.contains(&format!("Object.defineProperty(mod, \"{name}\""));
            assert!(
                defined,
                "`{name}` is exported but the install script does not define it"
            );
        }
    }

    #[test]
    fn the_engine_snapshot_reads_back_what_it_stored() {
        let memory = EngineMemory::new();
        assert_eq!(memory.snapshot(), (0, 0, 0, 0));
        memory
            .heap_total
            .store(4096, std::sync::atomic::Ordering::Relaxed);
        memory
            .heap_used
            .store(1024, std::sync::atomic::Ordering::Relaxed);
        memory
            .binary
            .store(64, std::sync::atomic::Ordering::Relaxed);
        let (total, used, external, buffers) = memory.snapshot();
        assert_eq!((total, used, external, buffers), (4096, 1024, 64, 64));
        assert!(used <= total);
    }

    #[test]
    fn uptime_is_monotonic_and_non_negative() {
        let started = Instant::now();
        let first = uptime(started);
        assert!(first >= 0.0);
        assert!(uptime(started) >= first);
    }

    #[test]
    fn the_memory_usage_keys_are_nodes() {
        let usage = memory_usage(&EngineMemory::new());
        let mut keys: Vec<&str> = usage
            .as_object()
            .expect("object")
            .keys()
            .map(|k| k.as_str())
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["arrayBuffers", "external", "heapTotal", "heapUsed", "rss"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn resource_usage_publishes_nodes_sixteen_names() {
        let usage = resource_usage();
        let object = usage.as_object().expect("object");
        assert_eq!(object.len(), 16);
        for name in [
            "userCPUTime",
            "systemCPUTime",
            "maxRSS",
            "sharedMemorySize",
            "unsharedDataSize",
            "unsharedStackSize",
            "minorPageFault",
            "majorPageFault",
            "swappedOut",
            "fsRead",
            "fsWrite",
            "ipcSent",
            "ipcReceived",
            "signalsCount",
            "voluntaryContextSwitches",
            "involuntaryContextSwitches",
        ] {
            assert!(object.contains_key(name), "`{name}` is missing");
        }
    }
}
