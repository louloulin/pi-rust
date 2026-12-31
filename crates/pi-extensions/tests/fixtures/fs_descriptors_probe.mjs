
// The `node:fs` descriptor differential probe.
//
// Recorded on node v24.16.0 by a throwaway script and replayed inside the
// host by `tests/fs_descriptors.rs`. The same body runs in both, so every
// number in `fs_descriptors_node.json` is something the host is asked the
// same question about.
//
// What is recorded and why:
//
// * the arity of each of the twelve names, because `.length` is the only
//   place a wrong argument count shows up and an extension can read it;
// * the flag grammar as a code-or-ok table — the *codes* are the contract
//   (`ERR_INVALID_ARG_VALUE` for a bad spelling, `EEXIST` for `wx` on an
//   existing file) and the messages are node's internal wording, so only
//   the former is recorded;
// * the numeric form, because `O_CREAT` is `0o1000` and `O_TRUNC` is
//   `0o2000` here, which is the opposite order to the textbook listing and
//   is exactly the kind of constant worth pinning;
// * `EBADF` for a number no process hands out, with `err.path === undefined`
//   recorded alongside it because node's bad-descriptor error has no `path`
//   at all and a host that rendered `''` would differ;
// * `fstatSync`'s own-key list, which is where the `Stats` surface shows.
//
// Everything is written inside one scratch directory under the process's
// own cwd and removed at the end, so the probe leaves nothing behind and
// two runs cannot collide.

import fs from "node:fs";
import path from "node:path";

const scratch = path.join(globalThis._pi_cwd ?? process.cwd(), ".fs-desc-probe");

/** Run `fn`, folding either the value or the throwable into one shape. */
function attempt(fn) {
  try {
    return { ok: true, value: fn() };
  } catch (error) {
    return {
      ok: false,
      name: error.name,
      code: typeof error.code === "string" ? error.code : null,
      syscall: typeof error.syscall === "string" ? error.syscall : null,
      hasPath: error.path !== undefined,
    };
  }
}

function fresh() {
  fs.rmSync(scratch, { recursive: true, force: true });
  fs.mkdirSync(scratch, { recursive: true });
}

export function probe() {
  fresh();
  const out = {};

  out.arity = {};
  for (const name of [
    "openSync", "closeSync", "fstatSync", "fsyncSync", "fdatasyncSync", "ftruncateSync",
    "open", "close", "fstat", "fsync", "fdatasync", "ftruncate",
    "readSync", "writeSync", "Stats", "Dirent",
  ]) {
    out.arity[name] = typeof fs[name] === "function" ? fs[name].length : typeof fs[name];
  }

  out.promisesOpen = typeof fs.promises.open;
  out.promisesFileHandle = typeof fs.promises.open === "function" ? "function" : null;

  out.flags = {};
  const flagList = [
    "r", "rs", "r+", "rs+", "sr+", "w", "wx", "w+", "wx+", "a", "ax", "a+", "ax+", "as",
    "", "+", "x", "r++", "rw", "ar", "a+s", "as+", "s+r", "z", "rz", "wa", "q+", "1", "r+x",
  ];
  for (const [index, flags] of flagList.entries()) {
    // Indexed rather than named after the flag: `""` and `"1"` sanitise to
    // the same file name, and two rows sharing a target would make the
    // second one read the first one's leftovers.
    const target = path.join(scratch, "flag-" + index + ".txt");
    const result = attempt(() => {
      const fd = fs.openSync(target, flags);
      const kind = typeof fd;
      fs.closeSync(fd);
      return kind;
    });
    out.flags[flags] = result.ok ? { ok: true, fdType: result.value } : result;
  }

  out.numericFlags = {};
  for (const [label, value] of [
    ["O_RDONLY", fs.constants.O_RDONLY],
    ["O_WRONLY", fs.constants.O_WRONLY],
    ["O_RDWR", fs.constants.O_RDWR],
    ["O_WRONLY|O_CREAT|O_TRUNC", fs.constants.O_WRONLY | fs.constants.O_CREAT | fs.constants.O_TRUNC],
    ["O_RDWR|O_CREAT|O_APPEND", fs.constants.O_RDWR | fs.constants.O_CREAT | fs.constants.O_APPEND],
    ["O_DIRECTORY", fs.constants.O_DIRECTORY],
  ]) {
    const target = path.join(scratch, "num-" + label.replace(/[^a-z]/gi, "") + ".txt");
    const result = attempt(() => {
      const fd = fs.openSync(target, value);
      fs.closeSync(fd);
      return true;
    });
    out.numericFlags[label] = result.ok ? { ok: true } : result;
  }
  out.constantsValues = {
    O_RDONLY: fs.constants.O_RDONLY,
    O_WRONLY: fs.constants.O_WRONLY,
    O_RDWR: fs.constants.O_RDWR,
    O_CREAT: fs.constants.O_CREAT,
    O_EXCL: fs.constants.O_EXCL,
    O_TRUNC: fs.constants.O_TRUNC,
    O_APPEND: fs.constants.O_APPEND,
  };

  out.badFd = {};
  for (const [name, call] of [
    ["fstatSync", () => fs.fstatSync(9999)],
    ["closeSync", () => fs.closeSync(9999)],
    ["fsyncSync", () => fs.fsyncSync(9999)],
    ["ftruncateSync", () => fs.ftruncateSync(9999, 0)],
  ]) {
    out.badFd[name] = attempt(call);
  }

  const subject = path.join(scratch, "subject.txt");
  fs.writeFileSync(subject, "hello");
  const fd = fs.openSync(subject, "r");
  const stats = fs.fstatSync(fd);
  out.fstat = {
    ownKeys: Object.keys(stats).sort(),
    protoKeys: Object.getOwnPropertyNames(Object.getPrototypeOf(stats)).sort(),
    size: stats.size,
    isFile: stats.isFile(),
    isDirectory: stats.isDirectory(),
    isSymbolicLink: stats.isSymbolicLink(),
    isBlockDevice: stats.isBlockDevice(),
    isCharacterDevice: stats.isCharacterDevice(),
    isFIFO: stats.isFIFO(),
    isSocket: stats.isSocket(),
  };
  fs.closeSync(fd);

  // The third argument is a file mode, not an options object.
  const modeFd = fs.openSync(path.join(scratch, "mode.txt"), "w", 0o600);
  out.mode = (fs.fstatSync(modeFd).mode & 0o777).toString(8);
  fs.closeSync(modeFd);

  out.flagsNonString = {};
  for (const [label, value] of [["null", null], ["true", true], ["object", {}]]) {
    out.flagsNonString[label] = attempt(() => {
      const handle = fs.openSync(path.join(scratch, "x.txt"), value);
      fs.closeSync(handle);
      return true;
    });
  }

  // A closed descriptor is not live: the number node issued stays in
  // node's table as a name, and reusing it must be refused here too.
  const reused = fs.openSync(path.join(scratch, "reuse.txt"), "w+");
  fs.closeSync(reused);
  out.afterClose = attempt(() => fs.fstatSync(reused));

  fs.rmSync(scratch, { recursive: true, force: true });
  return out;
}
