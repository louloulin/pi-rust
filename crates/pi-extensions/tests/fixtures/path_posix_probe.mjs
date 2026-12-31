// `node:path` differential probe.
//
// The same bytes run in two places: under `node` (v24.16.0 recorded
// `path_posix_node.json`) and inside this host. One thing differs between
// the two runs — the working directory, which `path.resolve` and
// `path.relative` read for relative arguments — so the probe erases it
// before recording: any value carrying it is marker-substituted
// (`<CWD>` / `<CWD_PARENT>`), and a `relative` result that is a bare run of
// `..` back to the root (the one shape the markers cannot express) is
// recorded as `{ ups, tail }` with `ups` offset by the working directory's
// depth. Everything else is compared byte for byte.
import path from "node:path";

const CWD_MARKER = "<CWD>";
const PARENT_MARKER = "<CWD_PARENT>";

function workingDirectory() {
  const fromHost = globalThis._pi_cwd;
  if (typeof fromHost === "string" && fromHost.length > 0) return fromHost;
  return process.cwd();
}

const cwd = workingDirectory().replace(/\/+$/, "");
const parent = cwd.slice(0, cwd.lastIndexOf("/")) || "/";
const depth = cwd.split("/").filter(Boolean).length;

// Replace one path with its marker, both with and without the leading
// separator: `path.relative("/a", "b")` answers `".." + cwd + "/b"`, and
// once the leading `..` run is stripped the working directory is left with
// no separator in front of it, so a whole-substring match alone would miss
// it.
function substitute(value, needle, marker) {
  if (!needle || needle === "/") return value;
  let out = value.split(needle).join(marker);
  const bare = needle.startsWith("/") ? needle.slice(1) : needle;
  if (out === bare) return marker;
  if (out.startsWith(bare + "/")) return marker + out.slice(bare.length);
  return out;
}

function sub(value) {
  if (typeof value !== "string") return value;
  return substitute(substitute(value, cwd, CWD_MARKER), parent, PARENT_MARKER);
}

function isAbsolute(value) {
  return value.charCodeAt(0) === 47;
}

// A `relative` result is only depth-dependent when exactly one of its two
// arguments is absolute: then the other one is resolved against the working
// directory, which sits at a different depth in each run. A `tail` that
// still carries a marker has an absolute `ups` (the `..` run stops at the
// marker, not at the root); one that does not has to be measured against
// `depth`.
function shape(value) {
  let ups = 0;
  let rest = value;
  while (rest.startsWith("../")) {
    ups += 1;
    rest = rest.slice(3);
  }
  const tail = sub(rest);
  if (tail.indexOf(CWD_MARKER) === -1 && tail.indexOf(PARENT_MARKER) === -1) ups -= depth;
  return { ups: ups, tail: tail };
}

const STRING_CASES = {
  normalize: [
    "", ".", "/", "//", "///", "/a/b/", "/a/./b/../c//", "a/b/../../c", "../a", "a/..",
    "a/../..", "/..", "/../..", "a//b", "./", "..", "a/b////", "/a//b//", "/.", "/..",
    "a/.", "a/..b", "...", "a/.../b", ".hidden",
  ],
  dirname: [
    "", ".", "/", "//", "///", "/a", "/a/b", "a", "a/b", "a/", "a//", "/a/", "a/b/",
    "//a//", "///a", "a//b", "/a//b//", "/a/b/", "a.b", "/a.b/c",
  ],
  extname: [
    "", ".", "a", "a.", ".a", "a.txt", "/a/b/c.tar.gz", "a/b.c.", ".hidden", "a.hidden",
    "/a/b/.hidden.txt", "a/b/", "a/..", "a.b/c",
  ],
  isAbsolute: ["", "/", "a", "/a", "a/b", "//a", "///a", "/a/b"],
};

const ARGUMENT_CASES = {
  join: [
    ["a", "b"], ["/a", "b"], ["a/", "/b"], [""], ["", ""], ["a", ""], ["/"],
    ["a", "..", ".."], ["a", "../b"], ["/a", "/b"], ["a", "", "b"], ["./a", "./b"],
    ["a", "/b", "c"], ["//a", "b"],
  ],
  resolve: [
    ["a", "b"], ["/a", "b"], ["/a", "/b"], ["..", "a"], ["/", ".."], [""], ["a", "", "b"],
    ["/a", ""], [], ["./a", "../b"], ["/a/b", "../../../c"],
  ],
  basename: [
    ["a/b/c.txt"], ["a/b/c.txt", ".txt"], ["a/b/c.txt", "txt"], ["/", "/"], ["", ""],
    ["a/"], ["/a/"], ["a.b.c", ".c"], ["a/b/", ".txt"], ["//a", "//"], ["a.txt", "a.txt"],
  ],
  relative: [
    ["/a", "/b"], ["/a/b", "/a/c"], ["/a", "/a/b/c"], ["a", "b"], ["a/b", "a/b/c"],
    ["/a", "/a"], ["/a/b", "/a/b"], ["/a/b/c", "/a/x/y"], ["/a", "b"], ["a", "/b"],
    [".", "."], ["/a/b/", "/a/b/"], ["/a/./b", "/a/b"], ["", ""], ["/a", "/a/"],
    ["../a", "../b"],
  ],
};

const PARSE_CASES = [
  "/a/b/c.txt", "a/b/c.tar.gz", "/", "a", "/a/", ".hidden", "", "//a/b", "/a.b/c", "c:",
];

const FORMAT_CASES = [
  { root: "/", base: "a.txt" },
  { dir: "/a", base: "b.txt" },
  { dir: "/a", name: "b", ext: ".txt" },
  { name: "b", ext: ".txt" },
  { root: "/", name: "b" },
  { dir: "/", base: "a" },
  {},
  { dir: "/a" },
  { root: "/" },
  // The empty-`dir` cases: `dir` falls back to `root`, and a `dir` equal to
  // `root` is joined without a separator. These are the ones that decide
  // whether `format` is `dir + base` or `dir + "/" + base`.
  { root: "/", dir: "", base: "", ext: "", name: "" },
  { root: "/", dir: "", base: "", ext: ".txt", name: "b" },
  { root: "/", dir: "", base: "", ext: "txt", name: "b" },
  { root: "/", dir: "", base: "", ext: "", name: "b" },
  { root: "/", dir: "/a", base: "", ext: "", name: "" },
  { root: "/", dir: "/", base: "a", ext: "", name: "" },
  { root: "/", base: "/a.txt" },
  { root: "/x", dir: "/a", name: "b" },
  { ext: ".md", name: "readme" },
];

export function __pi_path_differential() {
  // `path.default` is deliberately absent: Node's ESM `default` for a
  // builtin is the module object, but the object itself carries no
  // `default` key, and this host does add one for CJS interop. That
  // divergence is asserted on its own in `tests/node_path.rs` rather than
  // being normalised away here.
  const out = {
    sep: path.sep,
    delimiter: path.delimiter,
    posix_is_module: path.posix === path,
  };

  for (const [name, cases] of Object.entries(STRING_CASES)) {
    out[name] = cases.map((value) => sub(path[name](value)));
  }
  for (const [name, cases] of Object.entries(ARGUMENT_CASES)) {
    out[name] = cases.map((args) => {
      const result = path[name](...args);
      if (name !== "relative") return sub(result);
      if (isAbsolute(args[0]) === isAbsolute(args[1])) return sub(result);
      return shape(result);
    });
  }
  out.parse = PARSE_CASES.map((value) => {
    const parsed = path.parse(value);
    return {
      root: sub(parsed.root),
      dir: sub(parsed.dir),
      base: parsed.base,
      ext: parsed.ext,
      name: parsed.name,
    };
  });
  out.format = FORMAT_CASES.map((value) => sub(path.format(value)));
  out.resolve_cwd = sub(path.resolve());
  out.resolve_parent = sub(path.resolve("..", "a"));
  out.resolve_parent_cwd = sub(path.resolve("..", "a", "..", "b"));
  return out;
}
