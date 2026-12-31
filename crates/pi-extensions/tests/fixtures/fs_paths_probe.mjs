// node:fs relative-path resolution — the differential probe for plan P6h.
//
// Everything recorded here is **cwd-independent on purpose**: the
// recording run and the host run necessarily have different working
// directories, so any absolute path in the baseline would be a
// guaranteed mismatch. The probe therefore only ever names relative
// paths, and asserts on the *shape* of what comes back — is it relative,
// does it start with the prefix I gave it, what does the error call the
// path.
//
// The property that actually broke is agreement: `path.resolve("x")`
// named one file while `fs.statSync("x")` opened another. That is a
// host self-consistency property, not a node-differential one, so it is
// asserted directly in `tests/fs_paths.rs` rather than recorded here.
// What this file records is everything node *does* have an opinion about.

import fs from "node:fs";
import fsp from "node:fs/promises";
import path from "node:path";

const capture = (fn) => {
  try {
    return { ok: true, value: fn() };
  } catch (e) {
    return { ok: false, code: e.code ?? null, syscall: e.syscall ?? null, path: e.path ?? null };
  }
};

export async function probe() {
  const result = {};

  // -- the round trip: a relative name is openable ------------------------
  //
  // Before P6h every one of these was `ENOENT`, because a bare filename's
  // parent is `""` and `""` has no canonical form. This is the fix.
  fs.writeFileSync("p6h-round.txt", "hi");
  result.roundTrip = {
    readBack: fs.readFileSync("p6h-round.txt", "utf8"),
    size: fs.statSync("p6h-round.txt").size,
    exists: fs.existsSync("p6h-round.txt"),
    inDir: fs.readdirSync(".").includes("p6h-round.txt"),
    promiseSize: null, // filled in below
  };
  result.roundTrip.promiseSize = (await fsp.stat("p6h-round.txt")).size;

  // -- a relative name and `path.resolve` name the same file --------------
  //
  // Recorded as a boolean, not a path: the two spellings of the same file
  // are what is being compared, and both are cwd-relative by construction.
  const viaPath = path.join(".", "p6h-round.txt");
  result.agreement = {
    statAgreesWithResolve: fs.statSync("p6h-round.txt").ino === fs.statSync(viaPath).ino,
    resolveIsAbsolute: path.isAbsolute(path.resolve("p6h-round.txt")),
  };

  // -- errors name the path the caller wrote ------------------------------
  //
  // Node reports the *spelled* path, not the resolved one. An extension
  // that compares `err.path` with what it passed in gets a match here,
  // and would get a mismatch from a host that resolved first.
  result.errors = {
    missingStat: capture(() => fs.statSync("p6h-missing.txt")),
    missingOpen: capture(() => fs.readFileSync("p6h-missing.txt")),
    missingRm: capture(() => fs.rmSync("p6h-missing.txt")),
    missingLink: capture(() => fs.readlinkSync("p6h-missing.txt")),
    // A nested relative name: the spelling must keep its directory part.
    nestedStat: capture(() => fs.statSync("no-such-dir/p6h-missing.txt")),
  };

  // -- `..` : node resolves it, this host refuses it ----------------------
  //
  // Recorded because the divergence is deliberate and a recorded baseline
  // is what keeps it deliberate. `FsConnector::resolve` rejects a `..`
  // component before resolving so that `allowed/../etc/passwd` is denied
  // rather than silently reinterpreted.
  result.parentDir = {
    stat: capture(() => fs.statSync("../p6h-missing.txt")),
  };

  // -- `symlink` stores its target verbatim -------------------------------
  //
  // The target is not a path this host opens: it is the string in the
  // inode, and the kernel resolves it against the *link's* directory. A
  // host that anchored it would produce a link that means something else
  // from anywhere but its own cwd.
  fs.symlinkSync("p6h-round.txt", "p6h-link");
  result.symlink = {
    readlink: fs.readlinkSync("p6h-link"),
    targetStayedRelative: !path.isAbsolute(fs.readlinkSync("p6h-link")),
    // And a link reached from another directory still means the same file,
    // which is the property anchoring would have broken.
    resolvesFromSubdir: (() => {
      fs.mkdirSync("p6h-sub", { recursive: true });
      return fs.readFileSync(path.join("p6h-sub", "..", "p6h-link"), "utf8");
    })(),
  };

  // -- `mkdtemp` and `glob` use the session directory ----------------------
  //
  // Both had a fallback that resolved against the *host process's*
  // directory rather than the session's, so both could answer about a
  // tree `process.cwd()` does not name.
  const made = fs.mkdtempSync("p6h-tmp-");
  result.mkdtemp = {
    // Node hands back the caller's own spelling plus six random
    // characters, with no `realpath` applied.
    stayedRelative: !path.isAbsolute(made),
    hasPrefix: made.startsWith("p6h-tmp-"),
    suffixLength: made.length - "p6h-tmp-".length,
    // …and it is really here, in this directory.
    landedHere: fs.readdirSync(".").includes(path.basename(made)),
  };
  result.glob = {
    // No `cwd` option: the default is the working directory.
    foundRoundTrip: fs.globSync("p6h-round.txt").length,
    // An explicit *relative* `cwd` is itself resolved against it.
    foundInSubdir: fs.globSync("p6h-link", { cwd: "p6h-sub" }).length,
  };

  // -- the `URL` form still works, and still reports the decoded path -----
  result.urlForm = capture(() => fs.statSync(new URL("file:///p6h-missing.txt")));

  // -- cleanup -------------------------------------------------------------
  fs.rmSync("p6h-round.txt", { force: true });
  fs.rmSync("p6h-link", { force: true });
  fs.rmSync("p6h-sub", { recursive: true, force: true });
  fs.rmSync(made, { recursive: true, force: true });
  return result;
}
