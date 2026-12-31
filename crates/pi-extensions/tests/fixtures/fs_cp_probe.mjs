// `fs.cp` against the host, one row per measured behaviour.
//
// Runs verbatim under node v24.16.0 (which recorded
// `fs_cp_node.json`) and inside this host, so every row is a
// differential rather than an expectation written from the
// implementation. The rows are the ones an implementation of the walk
// most easily gets backwards:
//
//   * the filter is a **truthiness** test, not a boolean one, and a
//     `Promise` is the single value `cpSync` refuses;
//   * a false **root** filter is a silent no-op, not an `ENOENT`;
//   * the two node implementations report the *same* refusal as two
//     different sentences on two different constructors;
//   * the callback form passes **two** arguments on success and one on
//     failure, and never runs synchronously.
//
// The scratch tree is rebuilt by `seed()` for every group, because most
// of these are destructive.

// The same file runs in two hosts. Under this one the modules come from
// `__pi_virtual_modules`, and under node the recorder injects the real
// ones on `globalThis` before importing — so neither side carries a
// branch the other has to agree with, and the fixture itself has no
// host-specific import at all.
const virtual = globalThis.__pi_virtual_modules;
const fs = virtual ? virtual["node:fs"] : globalThis.__nodeFs;
const fsp = virtual ? virtual["node:fs/promises"] : globalThis.__nodeFsp;
const path = virtual ? virtual["node:path"] : globalThis.__nodePath;

// Read inside `probe()` rather than at module scope: `import` is
// hoisted, so a top-level `const` here would be evaluated **before** the
// host's `globalThis.__PI_CP_ROOT = …` line runs, and every path in the
// probe would be built against `undefined`.
function root() {
  return globalThis.__PI_CP_ROOT;
}

function seed(name) {
  const base = root() + "/" + name;
  fs.rmSync(base, { recursive: true, force: true });
  fs.mkdirSync(base, { recursive: true });
  return base;
}

function tree(base) {
  fs.mkdirSync(base + "/dir", { recursive: true });
  fs.writeFileSync(base + "/dir/keep.txt", "k");
  fs.writeFileSync(base + "/dir/drop.txt", "d");
  fs.writeFileSync(base + "/top.txt", "t");
  return base;
}

/** The observable half of a failure, and nothing else. */
function shape(e) {
  if (!(e instanceof Error)) return { thrown: String(e) };
  return {
    name: e.constructor.name,
    code: e.code ?? null,
    syscall: e.syscall ?? null,
    message: e.message,
  };
}

async function attempt(fn) {
  try {
    await fn();
    return null;
  } catch (e) {
    return shape(e);
  }
}

export async function probe() {
  const out = {};

  // -- the filter is a truthiness test ------------------------------------
  {
    const cases = {
      true: () => true,
      false: () => false,
      undefined: () => undefined,
      null: () => null,
      number42: () => 42,
      number0: () => 0,
      text: () => "yes",
      emptyText: () => "",
      object: () => ({}),
      array: () => [],
    };
    out.filterTruthiness = {};
    for (const [key, filter] of Object.entries(cases)) {
      const src = tree(seed("ft-" + key));
      const dst = src + "-copy";
      const failure = await attempt(() => fsp.cp(src, dst, { recursive: true, filter }));
      out.filterTruthiness[key] = {
        copied: fs.existsSync(dst + "/dir/keep.txt"),
        failure,
      };
    }
  }

  // -- `cpSync` refuses exactly one value ----------------------------------
  {
    const src = tree(seed("promise"));
    out.promiseFilter = await attempt(() =>
      fsp.cp(src, src + "-copy", { recursive: true, filter: async () => true }),
    );
    const src2 = tree(seed("promise-sync"));
    out.promiseFilterSync = await attempt(() =>
      fs.cpSync(src2, src2 + "-copy", { recursive: true, filter: async () => true }),
    );
    // A thenable is not a promise to node and copies.
    const src3 = tree(seed("thenable"));
    out.thenable = await attempt(() =>
      fs.cpSync(src3, src3 + "-copy", { recursive: true, filter: () => ({ then() {} }) }),
    );
  }

  // -- a predicate's own throw passes through -----------------------------
  {
    const src = tree(seed("threw"));
    out.predicateThrew = await attempt(() =>
      fs.cpSync(src, src + "-copy", { recursive: true, filter: () => { throw new Error("boom"); } }),
    );
  }

  // -- a false root filter is a no-op --------------------------------------
  {
    const src = tree(seed("root-false"));
    out.rootFilterFalse = await attempt(() =>
      fs.cpSync(src, src + "-copy", { recursive: true, filter: () => false }),
    );
    out.rootFilterFalseCreated = fs.existsSync(src + "-copy");
    // …and a child-only rejection still copies the rest.
    const src2 = tree(seed("child-false"));
    fs.cpSync(src2, src2 + "-copy", {
      recursive: true,
      filter: (s) => !s.endsWith("drop.txt"),
    });
    out.childFilter = {
      kept: fs.existsSync(src2 + "-copy/dir/keep.txt"),
      dropped: fs.existsSync(src2 + "-copy/dir/drop.txt"),
    };
  }

  // -- the six refusals, in both forms ------------------------------------
  {
    const base = seed("refusals");
    const src = tree(base + "/src");
    const file = base + "/f.txt";
    fs.writeFileSync(file, "y");
    const asDir = base + "/asdir";
    fs.mkdirSync(asDir);
    const asFile = base + "/isfile";
    fs.writeFileSync(asFile, "z");

    out.refusals = {
      notRecursiveSync: await attempt(() => fs.cpSync(src, base + "/o1")),
      notRecursivePromise: await attempt(() => fsp.cp(src, base + "/o1")),
      sameSync: await attempt(() => fs.cpSync(src, src)),
      samePromise: await attempt(() => fsp.cp(src, src)),
      subdirSync: await attempt(() => fs.cpSync(src, src + "/sub")),
      subdirPromise: await attempt(() => fsp.cp(src, src + "/sub")),
      dirToNonDirSync: await attempt(() => fs.cpSync(src, file, { recursive: true })),
      dirToNonDirPromise: await attempt(() => fsp.cp(src, file, { recursive: true })),
      nonDirToDirSync: await attempt(() => fs.cpSync(file, asDir)),
      nonDirToDirPromise: await attempt(() => fsp.cp(file, asDir)),
      existsRootSync: await attempt(() => fs.cpSync(file, asFile, { force: false, errorOnExist: true })),
      existsRootPromise: await attempt(() => fsp.cp(file, asFile, { force: false, errorOnExist: true })),
      missingSync: await attempt(() => fs.cpSync(base + "/nope", base + "/o2", { recursive: true })),
      missingPromise: await attempt(() => fsp.cp(base + "/nope", base + "/o2", { recursive: true })),
      // `file + "/"` is deliberately **not** recorded. Node answers
      // `ENOTDIR` from `lstat`, because the kernel refuses a trailing
      // separator on a non-directory; this host's connector resolves a
      // path lexically through `Path::file_name`, which drops the
      // separator before the syscall, so the same call succeeds. The
      // connector is shared by every `fs` member and rewriting its
      // resolution for one of them would move the ground under the
      // other thirty. Recorded as a divergence in
      // `tests/fs_cp.rs::DIVERGENCES` instead — see `the_registered_…`.
    };
  }

  // -- `force: false` skipping, and `errorOnExist` needing it -------------
  {
    const base = seed("force");
    const file = base + "/f.txt";
    fs.writeFileSync(file, "y");
    const taken = base + "/taken";
    fs.writeFileSync(taken, "old");
    out.forceFalseFileOverFile = await attempt(() => fs.cpSync(file, taken, { force: false }));
    out.forceFalseKeptOld = fs.readFileSync(taken, "utf8") === "old";
    // `errorOnExist` on its own changes nothing: node only reads it when
    // `force` is false.
    const taken2 = base + "/taken2";
    fs.writeFileSync(taken2, "old");
    out.errorOnExistAlone = await attempt(() =>
      fs.cpSync(file, taken2, { errorOnExist: true }),
    );
    out.errorOnExistAloneCopied = fs.readFileSync(taken2, "utf8") === "y";
  }

  // -- file mode travels, directory mode does not (sync form) -------------
  {
    const base = seed("modes");
    const src = base + "/src";
    fs.mkdirSync(src);
    fs.writeFileSync(src + "/a.txt", "x");
    fs.chmodSync(src + "/a.txt", 0o640);
    fs.chmodSync(src, 0o750);
    fs.cpSync(src, base + "/dst", { recursive: true });
    out.syncModes = {
      file: (fs.statSync(base + "/dst/a.txt").mode & 0o777).toString(8),
      dir: (fs.statSync(base + "/dst").mode & 0o777).toString(8),
    };
  }

  // -- `verbatimSymlinks` --------------------------------------------------
  {
    const base = seed("links");
    const src = base + "/src";
    fs.mkdirSync(src);
    fs.writeFileSync(base + "/real.txt", "r");
    fs.symlinkSync("real.txt", src + "/rel");
    fs.cpSync(src, base + "/plain", { recursive: true });
    fs.cpSync(src, base + "/verbatim", { recursive: true, verbatimSymlinks: true });
    // The target is `real.txt` in both cases and node's default makes it
    // absolute against the **source** directory, so the discriminating
    // half is the leading separator and not the file name — comparing
    // basenames would call the two identical.
    out.verbatimSymlinks = {
      plain: fs.readlinkSync(base + "/plain/rel").startsWith("/") ? "absolute" : "verbatim",
      verbatim: fs.readlinkSync(base + "/verbatim/rel").startsWith("/") ? "absolute" : "verbatim",
    };
    // A dangling link *inside* a tree copies; one *at* the root does not.
    fs.symlinkSync("missing.txt", src + "/dangling");
    out.danglingInTree = await attempt(() =>
      fs.cpSync(src, base + "/dangling-copy", { recursive: true }),
    );
    out.danglingInTreeCopied = fs.existsSync(base + "/dangling-copy/dangling");
    const rootDangling = base + "/root-dangling";
    fs.symlinkSync(base + "/nowhere/../real.txt", rootDangling);
    out.danglingAtRoot = await attempt(() => fs.cpSync(rootDangling, base + "/root-copy"));
  }

  // -- the callback form ---------------------------------------------------
  {
    const src = tree(seed("cb"));
    const calls = [];
    let synchronous = true;
    await new Promise((resolve) => {
      fs.cp(src, src + "-copy", { recursive: true }, function () {
        calls.push({ count: arguments.length, values: Array.from(arguments).map((a) => (a === null ? null : a === undefined ? "undefined" : "value")) });
        synchronous = false;
        resolve();
      });
      synchronous = false;
    });
    out.callback = { ranSynchronously: false, success: calls };

    const failed = await new Promise((resolve) => {
      fs.cp(src, src, { recursive: true }, function () {
        resolve({ count: arguments.length, code: arguments[0] && arguments[0].code });
      });
    });
    out.callback.failure = failed;
  }

  // -- arity and argument grammar -----------------------------------------
  out.arity = { cpSync: fs.cpSync.length, cp: fs.cp.length, promiseCp: fsp.cp.length };
  out.validation = {};
  const grammarBase = seed("grammar");
  fs.writeFileSync(grammarBase + "/f.txt", "y");
  for (const [key, fn] of Object.entries({
    optionsString: () => fs.cpSync(grammarBase + "/f.txt", grammarBase + "/t", "nope"),
    optionsNull: () => fs.cpSync(grammarBase + "/f.txt", grammarBase + "/t", null),
    // An array **is** an object to node's check and is accepted; the row
    // is here because a `typeof !== "object"` guard written the obvious
    // way would also accept it, and one written as `!isPlainObject`
    // would not.
    optionsArray: () => fs.cpSync(grammarBase + "/f.txt", grammarBase + "/t", []),
    filterNumber: () => fs.cpSync(grammarBase + "/f.txt", grammarBase + "/t", { filter: 42 }),
    srcNumber: () => fs.cpSync(42, grammarBase + "/t"),
    destNumber: () => fs.cpSync(grammarBase + "/f.txt", 42),
    promiseSrcNumber: () => fsp.cp(42, grammarBase + "/t"),
  })) {
    out.validation[key] = await attempt(fn);
  }

  return out;
}
