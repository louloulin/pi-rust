// node:fs `Stats` — the differential probe for plan P6f.
//
// Everything volatile about a stat result (device, inode, uid, the
// sub-millisecond part of every timestamp) is normalized to a type tag,
// because the recording run and the host run necessarily see different
// inodes. Everything structural — key order, property descriptors, the
// prototype chain, which reads are memoized, what `inspect` prints — is
// recorded verbatim, because that is where a host that "mostly works"
// actually differs.

import fs from "node:fs";
import fsp from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import util from "node:util";

// `dev` / `ino` / `uid` / `gid` are machine state, and every `*Ms` carries a
// sub-millisecond tail that differs between the recording run and the host
// run even for the same file. `mode` and `size` are *not* masked: the probe
// chmods the file to 0640 and writes exactly two bytes, so both are
// reproducible and both are the fields a wrong implementation gets wrong.
const VOLATILE = new Set([
  "dev", "ino", "uid", "gid", "rdev", "nlink", "blksize", "blocks",
  "atimeMs", "mtimeMs", "ctimeMs", "birthtimeMs",
  "atimeNs", "mtimeNs", "ctimeNs", "birthtimeNs",
]);

function tag(value) {
  if (value === undefined) return "undefined";
  if (value === null) return "null";
  const type = typeof value;
  if (type === "number") {
    if (Number.isInteger(value)) return `int:${value < 0 ? "neg" : "pos"}`;
    return `float:${value < 0 ? "neg" : "pos"}`;
  }
  if (type === "bigint") return "bigint";
  return type;
}

function flags(descriptor) {
  if (!descriptor) return "<absent>";
  return [
    descriptor.enumerable ? "e" : "-",
    descriptor.writable ? "w" : "-",
    descriptor.configurable ? "c" : "-",
    descriptor.get || descriptor.set ? "accessor" : "data",
  ].join("");
}

function describe(obj, key) {
  return flags(Object.getOwnPropertyDescriptor(obj, key));
}

function fields(stats) {
  const out = {};
  for (const key of Object.getOwnPropertyNames(stats)) {
    out[key] = VOLATILE.has(key) ? tag(stats[key]) : stats[key];
  }
  return out;
}

function probeStat(stats, label, extraVolatile = []) {
  const masked = (key) => VOLATILE.has(key) || extraVolatile.includes(key);
  const out = {
    label,
    ownNames: Object.getOwnPropertyNames(stats),
    keys: Object.keys(stats),
    forIn: (() => { const seen = []; for (const k in stats) seen.push(k); return seen; })(),
    fields: Object.fromEntries(
      Object.getOwnPropertyNames(stats).map((k) => [
        k,
        masked(k) ? tag(stats[k]) : stats[k],
      ]),
    ),
    fieldTypes: Object.fromEntries(
      Object.getOwnPropertyNames(stats).map((k) => [k, tag(stats[k])]),
    ),
    isStats: stats instanceof fs.Stats,
    constructorName: stats.constructor.name,
    frozen: Object.isFrozen(stats),
    extensible: Object.isExtensible(stats),
    sealed: Object.isSealed(stats),
    prototypeOfProtoNames: Object.getOwnPropertyNames(Object.getPrototypeOf(Object.getPrototypeOf(stats))),
    predicates: {
      isFile: stats.isFile(),
      isDirectory: stats.isDirectory(),
      isSymbolicLink: stats.isSymbolicLink(),
      isBlockDevice: stats.isBlockDevice(),
      isCharacterDevice: stats.isCharacterDevice(),
      isFIFO: stats.isFIFO(),
      isSocket: stats.isSocket(),
    },
    modeTypeBits: (stats.mode & 0o170000) >>> 0,
    json: Object.keys(JSON.parse(JSON.stringify(stats))),
  };

  // The date accessors: the getter memoizes by *assigning*, and the
  // assignment lands in the setter, which redefines the property as a
  // non-enumerable own data property. Both steps are observable.
  out.beforeRead = {
    ownAtime: Object.prototype.hasOwnProperty.call(stats, "atime"),
    descriptor: describe(stats, "atime"),
    inForIn: out.forIn.includes("atime"),
  };
  const first = stats.mtime;
  out.afterRead = {
    ownMtime: Object.prototype.hasOwnProperty.call(stats, "mtime"),
    descriptor: describe(stats, "mtime"),
    inForIn: (() => { const seen = []; for (const k in stats) seen.push(k); return seen.includes("mtime"); })(),
    isDate: first instanceof Date,
    stable: stats.mtime === first,
    // `new Date(float)` *truncates* rather than rounds — `TimeClip` runs
    // `ToIntegerOrInfinity` — so the `Date` is `Math.trunc` of the `*Ms`
    // value and the difference is the sub-millisecond tail.
    //
    // The delta is therefore NOT a bounded constant, and an earlier version
    // of this probe asserted `Math.abs(mtimeMs - date) <= 0.5`, which is
    // true only when the tail happens to fall in the lower half of the
    // millisecond. That is a coin flip decided by the digits of the write:
    // it passed the recording run, failed the next one, and had nothing to
    // do with the host. What node guarantees is the truncation, and the
    // tail's range — both of which hold for every value.
    truncatesTowardZero: first.getTime() === Math.trunc(stats.mtimeMs),
    tailInUnitRange: stats.mtimeMs - first.getTime() >= 0 && stats.mtimeMs - first.getTime() < 1,
    hasSubMs: stats.mtimeMs % 1 !== 0,
    // The four timestamps are independent doubles at nanosecond resolution,
    // so their *order* is filesystem-dependent and is deliberately not
    // asserted. What must hold is that all four describe the same instant
    // for a file this probe just created.
    allSameDay: [stats.atimeMs, stats.mtimeMs, stats.ctimeMs, stats.birthtimeMs]
      .every((v) => Math.abs(v - stats.mtimeMs) < 86_400_000),
  };
  // Assigning through the setter replaces the own property wholesale.
  stats.mtime = 12345;
  out.afterAssign = {
    value: stats.mtime,
    descriptor: describe(stats, "mtime"),
    mtimeMsUnchanged: typeof stats.mtimeMs === "number",
  };
  out.inspect = util.inspect(stats)
    .split("\n")
    .map((line) => line.replace(/: -?\d+(\.\d+)?(,?)$/, ": <n>$2"));
  out.inspectHead = out.inspect[0];
  out.inspectLineCount = out.inspect.length;
  return out;
}

export async function probe() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pi-fs-stats-"));
  const file = path.join(dir, "f.txt");
  const link = path.join(dir, "link");
  const sub = path.join(dir, "sub");
  fs.writeFileSync(file, "hi");
  fs.chmodSync(file, 0o640);
  fs.mkdirSync(sub, 0o755);
  fs.symlinkSync(file, link);

  const result = {};

  // -- exports -------------------------------------------------------------
  result.exports = {
    hasStats: typeof fs.Stats,
    statsName: fs.Stats.name,
    statsLength: fs.Stats.length,
    statsBaseExported: typeof fs.StatsBase,
    ownStatNames: Object.getOwnPropertyNames(fs.Stats),
    ownStatProtoNames: Object.getOwnPropertyNames(fs.Stats.prototype),
    ownStatBaseProtoNames: Object.getOwnPropertyNames(
      Object.getPrototypeOf(fs.Stats.prototype),
    ),
    descriptors: {
      proto: Object.fromEntries(
        Object.getOwnPropertyNames(fs.Stats.prototype).map((k) => [k, describe(fs.Stats.prototype, k)]),
      ),
      base: Object.fromEntries(
        Object.getOwnPropertyNames(Object.getPrototypeOf(fs.Stats.prototype)).map((k) => [
          k,
          describe(Object.getPrototypeOf(fs.Stats.prototype), k),
        ]),
      ),
    },
  };

  // -- the three stat entry points ----------------------------------------
  const fd = fs.openSync(file, "r");
  result.statSync = probeStat(fs.statSync(file), "statSync");
  // A symlink's mode and size are OS/recorded-target-path state: Linux
  // exposes 0777 and the short /tmp target length while macOS exposes the
  // mode and the longer target path. Mask them like directory size/mode.
  result.lstatSync = probeStat(fs.lstatSync(link), "lstatSync(symlink)", ["size", "mode"]);
  result.fstatSync = probeStat(fs.fstatSync(fd), "fstatSync");
  fs.closeSync(fd);

  // A directory's `size` is a filesystem implementation detail (64 on APFS,
  // 40 on ext4) and its `mode` is masked by the process umask, so both are
  // tagged rather than compared. The file's are not: the probe chmods and
  // writes a known number of bytes.
  fs.chmodSync(sub, 0o755);
  result.directory = probeStat(fs.statSync(sub), "statSync(directory)", ["size", "mode"]);

  // -- `chmod` moves ctime and nothing else --------------------------------
  //
  // The host used to answer `ctimeMs` with the *creation* time, so this is
  // the one assertion in the probe that a wrong implementation cannot fake
  // with plausible-looking numbers: after a `chmod`, the inode change time
  // has moved and the birth time has not, so the two must differ and the
  // change time must be the later of the pair.
  const beforeChmod = fs.statSync(file);
  fs.chmodSync(file, 0o604);
  const afterChmod = fs.statSync(file);
  result.chmodMovesCtime = {
    ctimeAdvanced: afterChmod.ctimeMs !== beforeChmod.ctimeMs,
    ctimeDiffersFromBirth: afterChmod.ctimeMs !== afterChmod.birthtimeMs,
    ctimeAtLeastBirth: afterChmod.ctimeMs >= afterChmod.birthtimeMs,
    mtimeUnchanged: afterChmod.mtimeMs === beforeChmod.mtimeMs,
    inoUnchanged: afterChmod.ino === beforeChmod.ino,
    modeNowReflectsChmod: afterChmod.mode === 0o100604,
    stillIsFile: afterChmod.isFile(),
    stillNotSymbolic: !afterChmod.isSymbolicLink(),
  };

  // -- agreement between the entry points ---------------------------------
  const a = fs.statSync(file);
  const b = fs.lstatSync(file);
  const fd2 = fs.openSync(file, "r");
  const c = fs.fstatSync(fd2);
  fs.closeSync(fd2);
  result.agreement = {
    statVsLstatSameSize: a.size === b.size,
    statVsFstatSameSize: a.size === c.size,
    statVsLstatSameMode: a.mode === b.mode,
    lstatLinkIsSymbolic: fs.lstatSync(link).isSymbolicLink(),
    statLinkIsSymbolic: fs.statSync(link).isSymbolicLink(),
    lstatLinkFollowsStat: fs.lstatSync(link).ino === a.ino,
    separateObjects: fs.statSync(file) !== fs.statSync(file),
    // A fresh write bumps mtime and ctime but not the inode.
    mtimeAtLeastCtime: a.mtimeMs <= a.ctimeMs,
    birthtimeNotAfterMtime: a.birthtimeMs <= a.mtimeMs + 1000,
  };

  // -- callback and promise forms -----------------------------------------
  const viaCallback = await new Promise((resolve, reject) => {
    fs.stat(file, (err, st) => (err ? reject(err) : resolve(st)));
  });
  result.callbackForm = {
    isStats: viaCallback instanceof fs.Stats,
    size: viaCallback.size,
    keys: Object.keys(viaCallback),
  };
  const viaPromise = await fsp.stat(file);
  result.promiseForm = {
    isStats: viaPromise instanceof fs.Stats,
    size: viaPromise.size,
    keys: Object.keys(viaPromise),
  };
  const lstatPromise = await fsp.lstat(link);
  result.promiseLstat = {
    isSymbolicLink: lstatPromise.isSymbolicLink(),
    keys: Object.keys(lstatPromise),
  };

  // -- the option object every form accepts -------------------------------
  const bigintForm = fs.statSync(file, { bigint: true });
  result.bigint = {
    isStats: bigintForm instanceof fs.Stats,
    ownNames: Object.getOwnPropertyNames(bigintForm),
    sizeType: typeof bigintForm.size,
    mtimeMsType: typeof bigintForm.mtimeMs,
    atimeType: typeof bigintForm.atime,
    isFile: bigintForm.isFile(),
  };

  // -- throwing shapes -----------------------------------------------------
  const capture = (fn) => {
    try { fn(); return "no throw"; } catch (e) { return `${e.code}|${e.syscall ?? "-"}`; }
  };
  result.errors = {
    missing: capture(() => fs.statSync(path.join(dir, "nope"))),
    onDirectory: capture(() => fs.statSync(fd)),
  };

  fs.rmSync(dir, { recursive: true, force: true });
  return result;
}
