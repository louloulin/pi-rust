// `fs/promises.open` -> `FileHandle`, `fs.opendir` -> `Dir`, and `Dirent` —
// the differential probe for plan P6e.
//
// Everything happens inside one scratch directory whose path is erased from
// every recorded string, so the recording run and the host run can differ in
// working directory without any recorded value differing. What is recorded is
// shapes, codes and the exact spelling of error messages.

import fsp from "node:fs/promises";
import * as fs from "node:fs";
import { mkdtempSync, mkdirSync, writeFileSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const SCRATCH = mkdtempSync(join(tmpdir(), "pi-p6e-"));

/** Erase the scratch prefix so nothing cwd-dependent is ever recorded. */
const sub = (value) => {
  if (typeof value !== "string") return value;
  return value.split(SCRATCH).join("<S>").split(SCRATCH.split("/").pop()).join("<NAME>");
};

/// Synchronous attempt. A `FileHandle` method that rejects is a *promise*
/// rejection, not a throw, so the async cases below need their own wrapper —
/// recording `ok: true, value: <pending promise>` would both hide the failure
/// and let it escape as an unhandled rejection.
const attempt = (fn) => {
  try {
    return { ok: true, value: fn() };
  } catch (e) {
    return {
      ok: false, name: e.name, code: e.code ?? null, syscall: e.syscall ?? null,
      message: sub(e.message ?? ""),
    };
  }
};

const attemptAsync = async (fn) => {
  try {
    return { ok: true, value: await fn() };
  } catch (e) {
    return {
      ok: false, name: e.name, code: e.code ?? null, syscall: e.syscall ?? null,
      message: sub(e.message ?? ""),
    };
  }
};

const P = {
  plain: join(SCRATCH, "plain.txt"),
  empty: join(SCRATCH, "empty.txt"),
  text: join(SCRATCH, "text.txt"),
  dir: join(SCRATCH, "sub"),
  link: join(SCRATCH, "link.txt"),
  binary: join(SCRATCH, "weird.bin"),
};
writeFileSync(P.plain, "hello world");
writeFileSync(P.empty, "");
writeFileSync(P.text, "line one\nline two\nline three\n");
writeFileSync(P.binary, "\u0000\u00ff\ufeffbinary");
mkdirSync(P.dir);
writeFileSync(join(P.dir, "inner.txt"), "inner");
symlinkSync(P.plain, P.link);

const STAT_TYPES = [
  "dev", "ino", "mode", "nlink", "uid", "gid", "rdev", "size", "blksize",
  "blocks", "atimeMs", "mtimeMs", "ctimeMs", "birthtimeMs",
  "atime", "mtime", "ctime", "birthtime",
];

const statShape = (s) => {
  const out = {
    isFile: s.isFile(), isDirectory: s.isDirectory(), isSymbolicLink: s.isSymbolicLink(),
    isFIFO: s.isFIFO(), isCharacterDevice: s.isCharacterDevice(),
    isBlockDevice: s.isBlockDevice(), isSocket: s.isSocket(),
  };
  for (const key of STAT_TYPES) out[key] = typeof s[key];
  return out;
};

const direntShape = (d) => ({
  name: d.name,
  parentPath: d.parentPath === undefined ? "<undefined>" : sub(d.parentPath),
  hasPath: d.path !== undefined,
  pathEqualsParentPath: d.path === d.parentPath,
  isFile: d.isFile(), isDirectory: d.isDirectory(), isSymbolicLink: d.isSymbolicLink(),
  isBlockDevice: d.isBlockDevice(), isCharacterDevice: d.isCharacterDevice(),
  isFIFO: d.isFIFO(), isSocket: d.isSocket(),
  tag: Object.prototype.toString.call(d),
});

// The prototype members this host does not implement, and why.
//
// `getAsyncId` needs `AsyncResource` wiring, `readableWebStream` needs web
// streams, and `sync` needs node's thread-pool handle. `processReadResult`
// and `readSyncRecursive` are `Dir` internals with no public contract.
//
// They are filtered out of the recorded member lists rather than stubbed,
// and the reason is the direction the failure would go in: a host that
// published a name which throws looks *more* compatible than one that
// omits it, because `typeof fh.sync === "function"` matches node. The
// absence is the honest surface, and the gap is a row in
// `docs/NODE_BUILTINS.md` and an assertion in
// `src/runtime/builtins/fs.rs` -- so publishing one of these names later is
// a change that has to touch three places, which is the point.
//
// The full node lists are recorded alongside the filtered ones, so the
// fixture shows what was left out and not only what was compared.
const FILE_HANDLE_GAPS = new Set(["getAsyncId", "readableWebStream", "sync"]);
const DIR_GAPS = new Set(["processReadResult", "readSyncRecursive"]);

const without = (names, gaps) => names.filter((name) => !gaps.has(name)).sort();

export async function __pi_fs_handles_differential() {
  const result = { statics: {}, fileHandle: {}, dir: {}, dirent: {} };

  // `FileHandle` is deliberately *not* probed off the module: node does not
  // export it there (`fs.FileHandle` is `undefined`), so a host that published
  // it would be inventing a divergence. The class is reached the way node
  // reaches it — through `open()`.
  const probeHandle = await fsp.open(P.plain, "r");
  const probeDir = await fsp.opendir(P.dir);
  result.statics = {
    fsFileHandleIsUndefined: typeof fs.FileHandle === "undefined",
    fsDirIsFunction: typeof fs.Dir === "function",
    promisesOpen: typeof fsp.open,
    promisesOpendir: typeof fsp.opendir,
    handleCtorName: probeHandle.constructor.name,
    dirCtorName: probeDir.constructor.name,
    handleProtoMembers: without(
      Object.getOwnPropertyNames(Object.getPrototypeOf(probeHandle)),
      FILE_HANDLE_GAPS,
    ),
    dirProtoMembers: without(
      Object.getOwnPropertyNames(Object.getPrototypeOf(probeDir)),
      DIR_GAPS,
    ),
    // The gap lists themselves, recorded rather than only applied. They are
    // the one part of the proto recording that is identical on both sides
    // by construction -- they are constants in this file -- and that is the
    // point: the fixture now names what is missing, so a host that grew one
    // of these members has to change the recorded gap list to keep passing,
    // and changing it is the reviewable act.
    handleProtoGaps: [...FILE_HANDLE_GAPS].sort(),
    dirProtoGaps: [...DIR_GAPS].sort(),
    // Node's own property *names*, not a count. `FileHandle` has exactly
    // four -- three `EventEmitter` internals and a bound `close` -- which
    // is what forces the descriptor number into a `WeakMap` rather than
    // onto the instance. `Dir` has none at all, own properties or symbols.
    //
    // `handleOwnSymbols` is deliberately **not** recorded: node's six are
    // private to its own implementation (`kFd`, `kRefs`, ...), so any host
    // would report a different list and the comparison would be about
    // private names rather than about anything an extension can reach.
    handleOwnNames: Object.getOwnPropertyNames(probeHandle).sort(),
    dirOwnNames: Object.getOwnPropertyNames(probeDir).sort(),
    dirOwnSymbols: Object.getOwnPropertySymbols(probeDir).map(String).sort(),
    // `FileHandle` is an `EventEmitter` on node, and that is observable
    // through `instanceof` — so it is recorded rather than assumed.
    handleIsEventEmitter: probeHandle instanceof (await import("node:events")).EventEmitter,
    dirIsEventEmitter: probeDir instanceof (await import("node:events")).EventEmitter,
    handleTag: Object.prototype.toString.call(probeHandle),
    dirTag: Object.prototype.toString.call(probeDir),
    handleHasAsyncDispose: typeof probeHandle[Symbol.asyncDispose] === "function",
    dirHasAsyncDispose: typeof probeDir[Symbol.asyncDispose] === "function",
    dirPathIsAccessor: typeof Object.getOwnPropertyDescriptor(
      Object.getPrototypeOf(probeDir), "path",
    ).get === "function",
  };
  await probeHandle.close();
  await probeDir.close();

  // -- FileHandle ---------------------------------------------------------
  const handle = await fsp.open(P.plain, "r");
  result.fileHandle.fd = { type: typeof handle.fd, isNumber: Number.isInteger(handle.fd) };
  result.fileHandle.tag = Object.prototype.toString.call(handle);
  // node does not export `FileHandle`, so there is no class to test
  // `instanceof` against; the constructor name is what is observable.
  result.fileHandle.instanceof = handle.constructor.name;
  result.fileHandle.stat = statShape(await handle.stat());
  result.fileHandle.readFileText = await handle.readFile("utf-8");
  result.fileHandle.readFileBufferIsBuffer =
    Buffer.isBuffer(await handle.readFile());
  result.fileHandle.readFileLength = (await handle.readFile()).length;
  // `read` moves the descriptor's own position, so this is the byte after
  // the file `readFile` just consumed — which is what makes the two
  // distinguishable if a port implements `readFile` over the path.
  result.fileHandle.readAfterReadFile = await attemptAsync(async () => {
    const buf = Buffer.alloc(8);
    const r = await handle.read(buf, 0, 8, null);
    return { bytesRead: r.bytesRead, text: buf.toString("utf-8") };
  });
  result.fileHandle.truncateThenStat = await (async () => {
    const h = await fsp.open(P.empty, "r+");
    await h.truncate(0);
    const s = await h.stat();
    await h.close();
    return s.size;
  })();
  result.fileHandle.chmodShape = await (async () => {
    const h = await fsp.open(P.plain, "r");
    const before = (await h.stat()).mode & 0o7777;
    const applied = await attemptAsync(() => h.chmod(0o600));
    const after = (await h.stat()).mode & 0o7777;
    await h.close();
    return { before: (before & 0o777).toString(8), applied, after: (after & 0o777).toString(8) };
  })();
  result.fileHandle.utimesShape = await (async () => {
    const h = await fsp.open(P.plain, "r");
    const applied = await attemptAsync(() => h.utimes(new Date(1000000), new Date(2000000)));
    const s = await h.stat();
    await h.close();
    return { applied, mtimeMs: s.mtimeMs };
  })();
  result.fileHandle.datasync = await attemptAsync(() => handle.datasync());
  result.fileHandle.fsync = await attemptAsync(() => handle.fsync());
  result.fileHandle.doubleClose = await attemptAsync(() => handle.close());
  result.fileHandle.useAfterClose = await attemptAsync(() => handle.stat());
  result.fileHandle.fdAfterClose = attempt(() => handle.fd);
  result.fileHandle.writeToReadOnly = await (async () => {
    const h = await fsp.open(P.plain, "r");
    const out = await attemptAsync(() => h.write(Buffer.from("x"), 0, 1, 0));
    await h.close();
    return out;
  })();
  result.fileHandle.asyncDispose = typeof handle[Symbol.asyncDispose];
  result.fileHandle.writeAndReadBack = await (async () => {
    const h = await fsp.open(join(SCRATCH, "rw.txt"), "w+");
    await h.write(Buffer.from("abcdef"), 0, 6, 0);
    const buf = Buffer.alloc(6);
    const read = await h.read(buf, 0, 6, 0);
    const text = await h.readFile("utf-8");
    await h.close();
    return { bytesRead: read.bytesRead, text };
  })();

  result.fileHandle.argumentErrors = {
    badPath: (await attemptAsync(() => fsp.open(42))).code,
    missingPath: (await attemptAsync(() => fsp.open())).code,
    badFlags: (await attemptAsync(() => fsp.open(P.plain, "nope"))).code,
    badFlagsNumber: (await attemptAsync(() => fsp.open(P.plain, 1 << 30))).code,
  };
  result.fileHandle.numericFlags = await (async () => {
    const h = await fsp.open(P.plain, fs.constants.O_RDONLY);
    const text = await h.readFile("utf-8");
    await h.close();
    return text;
  })();
  result.fileHandle.readLines = await (async () => {
    const h = await fsp.open(P.text, "r");
    const out = [];
    for await (const line of h.readLines()) out.push(line);
    await h.close();
    return out;
  })();

  // -- Dir ----------------------------------------------------------------
  const dir = await fsp.opendir(P.dir);
  result.dir.path = sub(dir.path);
  result.dir.tag = Object.prototype.toString.call(dir);
  result.dir.instanceof = dir instanceof fs.Dir;
  result.dir.readSyncShape = dir.readSync();
  result.dir.readShape = await attemptAsync(async () => {
    const d = await fsp.opendir(P.dir);
    const first = await d.read();
    const rest = [];
    for (let e = await d.read(); e !== null; e = await d.read()) rest.push(e.name);
    await d.close();
    return { first: direntShape(first), rest };
  });
  // Exhausting the iterator closes the handle on node, so the read that
  // follows is a refusal rather than a null. That is the observable that
  // tells `for await` and an explicit `read` loop are not the same thing.
  result.dir.iterate = await attemptAsync(async () => {
    const d = await fsp.opendir(P.dir);
    const seen = [];
    for await (const entry of d) seen.push(entry.name);
    return { seen, afterIterationRead: await d.read() };
  });
  result.dir.close = await attemptAsync(() => dir.close());
  result.dir.doubleClose = await attemptAsync(() => dir.close());
  result.dir.readAfterClose = await attemptAsync(() => dir.read());
  result.dir.readSyncAfterClose = await attempt(() => dir.readSync());
  result.dir.pathAfterClose = attempt(() => dir.path);
  result.dir.iterateAfterClose = await attemptAsync(async () => {
    const d = await fsp.opendir(P.dir);
    await d.close();
    const seen = [];
    for await (const entry of d) seen.push(entry.name);
    return seen;
  });
  result.dir.syncOpendir = attempt(() => {
    const d = fs.opendirSync(P.dir);
    const names = [];
    for (;;) { const e = d.readSync(); if (e === null) break; names.push(e.name); }
    d.closeSync();
    return names.sort();
  });
  result.dir.opendirNotADirectory = (await attemptAsync(() => fsp.opendir(P.plain))).code;
  result.dir.opendirMissing = (await attemptAsync(() => fsp.opendir(join(SCRATCH, "nope")))).code;

  // -- Dirent -------------------------------------------------------------
  const d2 = await fsp.opendir(SCRATCH);
  const raw = [];
  for (let e = await d2.read(); e !== null; e = await d2.read()) raw.push(e);
  await d2.close();
  const entries = raw.map(direntShape);
  entries.sort((a, b) => (a.name < b.name ? -1 : 1));
  raw.sort((a, b) => (a.name < b.name ? -1 : 1));
  result.dirent.entries = entries;
  // The cross-check needs the live `Dirent` objects, not the recorded shapes:
  // `isDirectory` does not survive being flattened to a boolean.
  result.dirent.readdirWithFileTypesMatches = await (async () => {
    const viaDir = raw.map((e) => [e.name, e.isDirectory(), e.isSymbolicLink()]);
    const viaReaddir = fs
      .readdirSync(SCRATCH, { withFileTypes: true })
      .map((e) => [e.name, e.isDirectory(), e.isSymbolicLink()])
      .sort((a, b) => (a[0] < b[0] ? -1 : 1));
    return { same: JSON.stringify(viaDir) === JSON.stringify(viaReaddir), viaReaddir };
  })();

  // One scrub at the exit. A few recorded values are raw `Dirent` and `Dir`
  // objects rather than shapes, and a value that escaped an explicit `sub()`
  // above would otherwise make the recording depend on which temporary
  // directory the process happened to be handed.
  return JSON.parse(sub(JSON.stringify(result)));
}
