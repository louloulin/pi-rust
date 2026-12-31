// `fs.link`, `fs.truncate`, `fs.fchmod` — and the `cb` rule that every
// `fs` callback entry point shares. The differential probe for plan P6i.
//
// Everything happens inside one scratch directory whose path is erased from
// every recorded string, so the recording run and the host run can differ in
// working directory without any recorded value differing. What is recorded is
// shapes, codes and the exact spelling of error messages.

import * as fs from "node:fs";
import fsp from "node:fs/promises";
import { mkdtempSync, mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const SCRATCH = mkdtempSync(join(tmpdir(), "pi-p6i-"));
const p = (name) => join(SCRATCH, name);

/** Erase the scratch prefix so nothing cwd-dependent is ever recorded. */
const sub = (value) => {
  if (typeof value !== "string") return value;
  return value.split(SCRATCH).join("<S>").split(SCRATCH.split("/").pop()).join("<N>");
};

const attempt = (fn) => {
  try {
    const value = fn();
    return { ok: true, value: value === undefined ? "<undefined>" : sub(String(value)) };
  } catch (e) {
    return {
      ok: false, name: e.name, code: e.code ?? null, syscall: e.syscall ?? null,
      path: sub(e.path ?? null), message: sub(e.message ?? ""),
    };
  }
};

const attemptAsync = async (fn) => {
  try {
    const value = await fn();
    return { ok: true, value: value === undefined ? "<undefined>" : sub(String(value)) };
  } catch (e) {
    return {
      ok: false, name: e.name, code: e.code ?? null, syscall: e.syscall ?? null,
      path: sub(e.path ?? null), message: sub(e.message ?? ""),
    };
  }
};

const out = { statics: {}, link: {}, truncate: {}, fchmod: {}, callbackRequired: {} };

// --------------------------------------------------------------- statics
out.statics = {
  arity: {
    linkSync: fs.linkSync.length, link: fs.link.length, fspLink: fsp.link.length,
    truncateSync: fs.truncateSync.length, truncate: fs.truncate.length,
    fspTruncate: fsp.truncate.length,
    fchmodSync: fs.fchmodSync.length, fchmod: fs.fchmod.length,
  },
  // The shape fact this round is built around: `fs/promises` has no
  // `fchmod` at all. Publishing one would be a name node does not have.
  fspFchmodType: typeof fsp.fchmod,
  fspFchmodInPromises: "fchmod" in fsp,
  fsFchmodType: typeof fs.fchmodSync,
  // `close` and `rm` are the only two callback entry points that do not
  // require their callback; both report asynchronously instead. They are
  // recorded rather than probed because the async report is a throw from a
  // later tick, which is not a value a fixture can hold.
  publishedCount: Object.getOwnPropertyNames(fs).length,
  // The two entry points that answer a missing callback on a later tick
  // instead of throwing where the call stands. Recorded as a fact about
  // node rather than probed, for the reason in `callbackRequired` above.
  asyncCallbackExceptions: ["close", "rm"],
};

// ------------------------------------------------------------------ link
{
  writeFileSync(p("src.txt"), "shared");
  out.link.ok = attempt(() => {
    fs.linkSync(p("src.txt"), p("dst.txt"));
    return "created";
  });
  // The whole point of a hard link: one inode, two names.
  out.link.sameInode = attempt(() => String(fs.statSync(p("src.txt")).ino === fs.statSync(p("dst.txt")).ino));
  out.link.content = attempt(() => fs.readFileSync(p("dst.txt"), "utf8"));
  // Writing through one name is visible through the other.
  out.link.sameFile = attempt(() => {
    writeFileSync(p("dst.txt"), "rewritten");
    return fs.readFileSync(p("src.txt"), "utf8");
  });
  // `EEXIST` names the **source** in `err.path` on node, which is the one
  // surprising thing about this syscall and the reason the host decodes the
  // two arguments by name rather than by position.
  out.link.existing = attempt(() => {
    fs.linkSync(p("src.txt"), p("dst.txt"));
    return "created";
  });
  out.link.missingSource = attempt(() => {
    fs.linkSync(p("nope"), p("x"));
    return "created";
  });
  out.link.missingDestDir = attempt(() => {
    fs.linkSync(p("src.txt"), join(SCRATCH, "no-such-dir", "x"));
    return "created";
  });
  out.link.badExistingType = attempt(() => {
    fs.linkSync(1, 2);
    return "created";
  });
  out.link.badNewType = attempt(() => {
    fs.linkSync(p("src.txt"), null);
    return "created";
  });
  out.link.overExistingFile = attempt(() => {
    fs.linkSync(p("src.txt"), p("src.txt"));
    return "created";
  });
  out.link.promise = await attemptAsync(async () => {
    await fsp.link(p("src.txt"), p("promised.txt"));
    return String(fs.statSync(p("promised.txt")).ino === fs.statSync(p("src.txt")).ino);
  });
  out.link.callback = await new Promise((r) => {
    fs.link(p("src.txt"), p("called-back.txt"), function (err) {
      r({ argCount: arguments.length, err: err ? err.code : null, made: fs.existsSync(p("called-back.txt")) });
    });
  });
}

// ------------------------------------------------------------- truncate
{
  const t = p("t.txt");
  const fill = () => writeFileSync(t, "0123456789");
  out.truncate.noArgument = attempt(() => {
    fill(); fs.truncateSync(t); return String(fs.statSync(t).size);
  });
  out.truncate.explicit = attempt(() => {
    fill(); fs.truncateSync(t, 4); return String(fs.statSync(t).size);
  });
  out.truncate.grow = attempt(() => {
    fill(); fs.truncateSync(t, 20); return String(fs.statSync(t).size);
  });
  out.truncate.zero = attempt(() => {
    fill(); fs.truncateSync(t, 0); return String(fs.statSync(t).size);
  });
  out.truncate.beyondEnd = attempt(() => {
    fill(); fs.truncateSync(t, 99); return String(fs.statSync(t).size);
  });
  // A negative length is **not** refused — it truncates to nothing. This is
  // the one place the `len` grammar is three-valued and a `len == null` fold
  // would get `null` wrong.
  out.truncate.negative = attempt(() => {
    fill(); fs.truncateSync(t, -1); return String(fs.statSync(t).size);
  });
  out.truncate.undefinedExplicit = attempt(() => {
    fill(); fs.truncateSync(t, undefined); return String(fs.statSync(t).size);
  });
  out.truncate.nullLength = attempt(() => {
    fill(); fs.truncateSync(t, null); return String(fs.statSync(t).size);
  });
  out.truncate.nanLength = attempt(() => {
    fill(); fs.truncateSync(t, NaN); return String(fs.statSync(t).size);
  });
  out.truncate.fractionalLength = attempt(() => {
    fill(); fs.truncateSync(t, 2.5); return String(fs.statSync(t).size);
  });
  out.truncate.stringLength = attempt(() => {
    fill(); fs.truncateSync(t, "3"); return String(fs.statSync(t).size);
  });
  out.truncate.hugeLength = attempt(() => {
    fill(); fs.truncateSync(t, Number.MAX_SAFE_INTEGER); return String(fs.statSync(t).size);
  });
  // The syscall node names is `open`, not `truncate`: it implements the
  // by-path form as an `open(O_RDWR)` plus an `ftruncate(2)`.
  out.truncate.missing = attempt(() => {
    fs.truncateSync(p("nope"), 0);
    return "truncated";
  });
  out.truncate.onDirectory = attempt(() => {
    fs.truncateSync(SCRATCH, 0);
    return "truncated";
  });
  out.truncate.badPathType = attempt(() => {
    fs.truncateSync(3, 0);
    return "truncated";
  });
  out.truncate.returnsUndefined = attempt(() => fs.truncateSync(t, 1));
  out.truncate.readOnlyFd = attempt(() => {
    const fd = fs.openSync(t, "r");
    try { fs.ftruncateSync(fd, 0); return "truncated"; } finally { fs.closeSync(fd); }
  });
  out.truncate.unissuedFd = attempt(() => {
    fs.ftruncateSync(99999, 0);
    return "truncated";
  });
  out.truncate.promise = await attemptAsync(async () => {
    fill();
    await fsp.truncate(t, 2);
    return String(fs.statSync(t).size);
  });
  out.truncate.promiseNoLength = await attemptAsync(async () => {
    fill();
    await fsp.truncate(t);
    return String(fs.statSync(t).size);
  });
  out.truncate.promiseMissing = await attemptAsync(async () => {
    await fsp.truncate(p("nope"), 0);
    return "truncated";
  });
  out.truncate.callback = await new Promise((r) => {
    fill();
    fs.truncate(t, 3, function (err) {
      r({ argCount: arguments.length, err: err ? err.code : null, size: fs.statSync(t).size });
    });
  });
}

// --------------------------------------------------------------- fchmod
{
  const c = p("c.txt");
  writeFileSync(c, "x");
  const mode = () => (fs.statSync(c).mode & 0o7777).toString(8);
  // The mode is restored before every case: `aboveMask` leaves the file with
  // no permission bits, and the *next* `openSync` would then be `EACCES` —
  // which is a real answer, but not the one this block is asking about.
  const withFd = (fn) => {
    fs.chmodSync(c, 0o600);
    const fd = fs.openSync(c, "r+");
    try { return fn(fd); } finally { fs.closeSync(fd); }
  };
  out.fchmod.set = attempt(() => withFd((fd) => { fs.fchmodSync(fd, 0o600); return mode(); }));
  out.fchmod.setuid = attempt(() => withFd((fd) => { fs.fchmodSync(fd, 0o4755); return mode(); }));
  out.fchmod.setgid = attempt(() => withFd((fd) => { fs.fchmodSync(fd, 0o2755); return mode(); }));
  out.fchmod.sticky = attempt(() => withFd((fd) => { fs.fchmodSync(fd, 0o1777); return mode(); }));
  // A string is read as an **octal** literal here, not as a number.
  out.fchmod.stringMode = attempt(() => withFd((fd) => { fs.fchmodSync(fd, "700"); return mode(); }));
  out.fchmod.decimalStringMode = attempt(() => withFd((fd) => { fs.fchmodSync(fd, "493"); return mode(); }));
  // Above `0o7777` the kernel masks rather than refuses, so the file ends up
  // with no permission bits at all.
  out.fchmod.aboveMask = attempt(() => withFd((fd) => { fs.fchmodSync(fd, 0o100000); return mode(); }));
  out.fchmod.negative = attempt(() => withFd((fd) => { fs.fchmodSync(fd, -1); return mode(); }));
  out.fchmod.nanMode = attempt(() => withFd((fd) => { fs.fchmodSync(fd, NaN); return mode(); }));
  out.fchmod.booleanMode = attempt(() => withFd((fd) => { fs.fchmodSync(fd, true); return mode(); }));
  out.fchmod.nullMode = attempt(() => withFd((fd) => { fs.fchmodSync(fd, null); return mode(); }));
  out.fchmod.closedFd = attempt(() => {
    const fd = fs.openSync(c, "r");
    fs.closeSync(fd);
    fs.fchmodSync(fd, 0o600);
    return mode();
  });
  out.fchmod.unissuedFd = attempt(() => {
    fs.fchmodSync(99999, 0o600);
    return mode();
  });
  out.fchmod.readOnlyFd = attempt(() => {
    const fd = fs.openSync(c, "r");
    try { fs.fchmodSync(fd, 0o600); return mode(); } finally { fs.closeSync(fd); }
  });
  out.fchmod.onDirectoryFd = attempt(() => {
    mkdirSync(p("d"), { recursive: true });
    const fd = fs.openSync(p("d"), "r");
    try { fs.fchmodSync(fd, 0o700); return (fs.statSync(p("d")).mode & 0o7777).toString(8); }
    finally { fs.closeSync(fd); }
  });
  out.fchmod.returnsUndefined = attempt(() => withFd((fd) => fs.fchmodSync(fd, 0o600)));
  out.fchmod.callback = await new Promise((r) => {
    const fd = fs.openSync(c, "r+");
    fs.fchmod(fd, 0o640, function (err) {
      r({ argCount: arguments.length, err: err ? err.code : null, mode: mode() });
      fs.closeSync(fd);
    });
  });
  // The same syscall through the promise-shaped class, which is the only
  // way to reach it through `node:fs/promises`.
  out.fchmod.viaFileHandle = await attemptAsync(async () => {
    const handle = await fsp.open(c, "r+");
    try { await handle.chmod(0o604); return mode(); } finally { await handle.close(); }
  });
}

// ------------------------------------------------- the required `cb` rule
//
// Node requires the callback on every `fs` entry point that has one, and
// answers a missing one with `ERR_INVALID_ARG_TYPE` naming the *last*
// argument's value — which for `fs.open(path, flags)` is the flags string.
// The list is every callback form this host publishes, because the previous
// spelling fell back to the synchronous form and so answered all of them
// with a value instead of a throw.
{
  writeFileSync(p("cb.txt"), "x");
  mkdirSync(p("cbdir"), { recursive: true });
  const forms = {
    readFile: [p("cb.txt")],
    writeFile: [p("cb.txt"), "y"],
    appendFile: [p("cb.txt"), "y"],
    readdir: [SCRATCH],
    stat: [p("cb.txt")],
    lstat: [p("cb.txt")],
    // `flags` is last, so the message describes the flags string.
    open: [p("cb.txt"), "r"],
    // `close` and `rm` are the two exceptions and neither can appear here:
    // they do not throw synchronously, they report on a later tick, and a
    // fixture holds values rather than uncaught exceptions. They are
    // covered by `statics.asyncCallbackExceptions` below.
    fstat: [99],
    fsync: [99],
    fdatasync: [99],
    ftruncate: [99, 0],
    read: [99, Buffer.alloc(1), 0, 1, 0],
    write: [99, Buffer.alloc(1)],
    truncate: [p("cb.txt"), 1],
    fchmod: [99, 0o600],
    link: [p("cb.txt"), p("cb-link.txt")],
    mkdir: [p("cbdir")],
    unlink: [p("cb-link.txt")],
    rmdir: [p("cbdir")],
    rename: [p("cb.txt"), p("cb2.txt")],
    copyFile: [p("cb.txt"), p("cb3.txt")],
    realpath: [p("cb.txt")],
    access: [p("cb.txt")],
    chmod: [p("cb.txt"), 0o600],
    utimes: [p("cb.txt"), new Date(0), new Date(0)],
    symlink: ["t", p("cb-sym")],
    readlink: [p("cb-sym")],
  };
  for (const [name, args] of Object.entries(forms)) {
    out.callbackRequired[name] = attempt(() => {
      const value = fs[name](...args);
      // A host that ran the sync form would hand back a value here; node
      // never gets this far, so the distinction is the whole point.
      return "returned " + (value === undefined ? "undefined" : typeof value);
    });
  }
}

fs.rmSync(SCRATCH, { recursive: true, force: true });

export async function probe() {
  return out;
}
