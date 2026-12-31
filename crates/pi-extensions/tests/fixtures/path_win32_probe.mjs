// `node:path.win32` differential probe.
//
// The same bytes run in two places: under `node` v24.16.0 (which recorded
// `path_win32_node24.json`) and inside this host, through a real extension
// that imports `node:path`. There is no accepted-divergence list for the
// path arithmetic — every recorded answer has to match byte for byte.
//
// Two things differ between the two runs, and both are about the working
// directory:
//
//   * Which directory it is. `resolve`, `relative` and `toNamespacedPath`
//     read it for relative arguments, and each run has its own scratch
//     directory. Values carrying it are marker-substituted (`<CWD>` /
//     `<CWD_PARENT>`).
//   * Which separators it is spelled with. Node's `win32.resolve` rewrites
//     `/` to `\` in its fast path *because the host is not Windows*, so on
//     macOS the working directory comes back as `\tmp\...` where a POSIX
//     probe would have seen `/tmp/...`. Both spellings are substituted
//     with the same marker, which is what lets one recording serve both.
//
// The POSIX probe has a third mechanism for `relative` — a `{ ups, tail }`
// shape encoding a result that is a bare run of `..` back to the root, whose
// length depends on how deep the working directory is. This probe has no
// such shape, and the reason is a property of `path.win32.relative` on a
// POSIX host rather than a simplification; see the note above `sub`.
import path from "node:path";

const w = path.win32;

const CWD_MARKER = "<CWD>";
const PARENT_MARKER = "<CWD_PARENT>";
const SEP = "\\";

function workingDirectory() {
  const fromHost = globalThis._pi_cwd;
  if (typeof fromHost === "string" && fromHost.length > 0) return fromHost;
  return process.cwd();
}

const cwd = workingDirectory().replace(/[\\/]+$/, "");
const cwdWindows = cwd.replace(/\//g, SEP);
const parentPosix = cwd.slice(0, cwd.lastIndexOf("/")) || "/";
const parentWindows = parentPosix.replace(/\//g, SEP);

// Replace one path with its marker, both as given and with its leading
// separator removed. `path.win32.resolve("C:foo")` answers
// `C:` + the working directory + `\foo` with no separator in front of the
// directory, so a whole-substring match alone would miss it.
function substitute(value, needle, needleWindows, marker) {
  if (!needle || needle === "/") return value;
  let out = value.split(needleWindows).join(marker).split(needle).join(marker);
  for (const bare of [stripLeading(needle), stripLeading(needleWindows)]) {
    if (!bare) continue;
    if (out === bare) return marker;
    if (out.startsWith(bare + SEP)) return marker + out.slice(bare.length);
  }
  return out;
}

function stripLeading(value) {
  return value.startsWith(SEP) ? value.slice(1) : value;
}

function sub(value) {
  if (typeof value !== "string") return value;
  return substitute(
    substitute(value, cwd, cwdWindows, CWD_MARKER),
    parentPosix,
    parentWindows,
    PARENT_MARKER,
  );
}

// No `{ups, tail}` correction is needed here, and the POSIX probe's version
// of it does not transfer. That probe has to encode a `relative` result that
// is a bare run of `..` back to the root, because its length depends on how
// deep the working directory is and the two runs sit at different depths.
//
// `path.win32.relative` cannot produce that shape from a mixed pair on a
// POSIX host. The working directory's Windows form is a *rootless* absolute
// path — `/var/folders/...` becomes `\var\folders\...`, with no drive and
// no UNC share — so the only other argument that shares a prefix with it is
// one that starts with the same rootless text, which means the caller would
// have to know this host's directory layout. Every portable mixed pair
// instead hits `relative`'s early return and answers the absolute argument
// unchanged, or answers the working directory with a marker in it. Both are
// compared byte for byte below, which is why there is no depth arithmetic
// in this probe at all.

// Every path shape the four root matchers have to agree on: a drive root,
// a drive-relative path, an absolute drive path, a UNC share with and
// without a tail, a UNC root that is the whole path, both device forms,
// the long-path prefix, a reserved name bare and behind a colon, mixed
// separators, dot segments at both ends, and a trailing separator on each.
const CASES = [
  "", ".", "..", "/", "//", "///", "\\", "\\\\", "\\\\\\",
  "a", "a/b", "a\\b", "a/b/", "a/b\\", "a\\b/", "/a/b", "\\a\\b", "\\a/b",
  "C:", "C:\\", "C:/", "C:\\\\", "C:\\a", "C:/a/b", "c:\\A\\B", "C:a\\b", "C:..\\a",
  "C:.", "C:.x", "C:\\a\\b\\", "C:/a/../b", "z:",
  "\\\\server", "\\\\server\\", "\\\\server\\share", "\\\\server\\share\\",
  "\\\\server\\share\\x", "//server/share", "//server/share/x", "//server//share",
  "\\\\?\\C:\\x", "\\\\?\\UNC\\server\\share\\x", "\\\\.\\COM1:x", "\\\\.\\pipe\\x",
  "\\\\?\\", "\\\\.\\",
  "a/./b", "a/../b", "a/b/..", "../a", "a//b", "a\\\\b", "..\\a", "a/..", "a/../..",
  "/..", "/../..", "foo/../..", "/foo/../../bar", "a/b/c/../../../d", "a/.", "./a",
  "file.txt", "a.b.c", ".hidden", "..hidden", "a.", "a..", "a.tar.gz", "a.b/c",
  "COM1:x", "COM1", "com1:X", "NUL:x", "CONx", "xCOM1", "LPT9y", "COM¹:x",
  "a\\b:", "a:b", "a:b:c", "a/b:", "..:", ".:",
  "\\\\?\\C:", "\\\\server\\share\\a\\..\\b", "\\\\server\\share\\.",
  "  a  ", "a b\\c d", "a\\b\\", "..\\..", "..\\..\\a",
];

const JOIN_CASES = [
  ["a", "b"], ["C:\\a", "b"], ["C:\\a", "C:\\b"], ["C:\\a", "D:\\b"],
  ["//server", "share"], ["//server/", "share"], ["\\\\server\\share", "x"],
  ["\\\\?\\C:\\", "x"], ["a", "b:"], ["a\\b", "c:"], ["COM1:", "x"],
  ["a", ""], ["", ""], [], ["a"], ["/"], ["\\"], ["//", "a"], ["///", "a"],
  ["a", "..", "b"], ["C:", "a"], ["C:\\", "a"], ["a", "COM1:x"], ["", "a", ""],
  ["//server/share", "x"], ["//?/C:", "x"], ["a", "b", "c", "d"],
];

const RESOLVE_CASES = [
  ["a", "b"], ["C:\\a", "b"], ["C:\\a", "C:\\b"], ["C:\\a", "D:\\b"],
  ["C:"], ["C:\\"], ["C:a"], ["\\\\server\\share\\x"], ["//server/share/x"],
  ["\\\\?\\C:\\x"], ["a", ".."], ["/", "a"], ["\\", "a"], ["", "a"],
  ["./a", "../b"], ["a", "", "b"], [], [""], ["."], ["..", "a"],
  ["\\\\.\\COM1:x"], ["a", "C:\\b"], ["\\\\server\\share", "x"], ["/a/b", "../../../c"],
  ["z:", "a"], ["C:\\a", ".."], ["x:y"],
];

const BASENAME_CASES = [
  ["a\\b\\c.txt"], ["a/b/c.txt"], ["C:\\a\\b.txt"], ["C:"], ["C:\\"],
  ["a\\b\\c.txt", ".txt"], ["a\\b\\c.txt", "txt"], ["a\\b\\c.txt", ".tar.gz"],
  ["a\\b\\c.txt", ""], ["a\\b\\c.txt", "a\\b\\c.txt"], ["\\"], [""], ["a\\"],
  ["\\\\server\\share"], ["//server/share"], [".hidden"], ["a."], ["C:.x"],
  ["a\\", ".txt"], ["a\\b", "b"], ["a\\b", "a\\b"], ["\\\\?\\C:\\x"],
];

const RELATIVE_CASES = [
  ["C:\\a", "C:\\b"], ["C:\\a", "c:\\b"], ["C:\\a\\b", "C:\\a\\c"], ["C:\\a", "C:\\a\\b\\c"],
  ["C:\\a\\b\\c", "C:\\a"], ["C:\\", "C:\\a"], ["C:\\a", "C:\\"], ["C:\\a", "D:\\b"],
  ["\\\\server\\share\\a", "\\\\server\\share\\b"],
  ["\\\\server\\share", "\\\\server\\share\\a"],
  ["C:\\a\\b", "C:\\a\\b"], ["C:\\a\\b\\", "C:\\a\\b\\"], ["C:\\a\\.\\b", "C:\\a\\b"],
  ["C:\\", "C:\\"], ["C:\\a", "C:\\a\\"], ["C:\\a\\", "C:\\a"],
  ["a", "b"], ["a\\b", "a\\b\\c"], ["C:\\a", "b"], ["a", "C:\\b"],
  ["C:\\", "C:\\a\\b\\c\\d"], ["C:\\a\\b\\c\\d", "C:\\"],
  ["\\\\server\\share\\a\\b", "\\\\server\\share\\a\\c"],
  ["C:\\a\\b", "C:\\A\\B"], ["C:\\A\\B", "C:\\a\\b\\c"],
  // Mixed pairs, where one side resolves against the working directory.
  ["", "C:\\b"], [".", "C:\\b"], ["a", "D:\\b"], ["a\\..\\..", "C:\\b"],
  ["..", "C:\\b"], ["a\\b\\..", "\\x"], ["a", "b"], ["", ""],
];

const TO_NAMESPACED_CASES = [
  "C:\\x", "C:\\", "C:", "//srv/sh", "//srv/sh/x", "\\\\?\\C:\\x", "\\\\.\\pipe\\x",
  "\\\\server\\share\\x", "a", "", "\\\\?\\UNC\\server\\share\\x", "C:/x",
];

const FORMAT_CASES = [
  { root: "C:\\", base: "a.txt" },
  { dir: "C:\\a", base: "b.txt" },
  { dir: "C:\\a", name: "b", ext: ".txt" },
  { name: "b", ext: ".txt" },
  { root: "C:\\", name: "b" },
  { dir: "C:\\", base: "a" },
  {},
  { dir: "C:\\a" },
  { root: "C:\\" },
  { root: "C:\\", dir: "", base: "", ext: "", name: "" },
  { root: "C:\\", dir: "", base: "", ext: ".txt", name: "b" },
  { root: "C:\\", dir: "", base: "", ext: "txt", name: "b" },
  { root: "C:\\", dir: "", base: "", ext: "", name: "b" },
  { root: "C:\\", dir: "C:\\a", base: "", ext: "", name: "" },
  { root: "C:\\", dir: "C:\\", base: "a", ext: "", name: "" },
  { root: "C:\\", base: "\\a.txt" },
  { root: "C:\\x", dir: "C:\\a", name: "b" },
  { ext: ".md", name: "readme" },
  { root: "\\\\server\\share\\", base: "a" },
];

export function __pi_path_win32_differential() {
  const out = {
    sep: w.sep,
    delimiter: w.delimiter,
    // The identity relations a package can branch on.
    win32_is_self: w.win32 === w,
    posix_is_module: w.posix === path,
    posix_is_module_posix: w.posix === path.posix,
    module_win32_is_win32: path.win32 === w,
    // `_makeLong` is Node's own name for `toNamespacedPath`.
    make_long_is_to_namespaced: w._makeLong === w.toNamespacedPath,
  };

  // `Function.length` is observable (`fn.length` is a common way to test
  // for an optional argument) so it is recorded rather than assumed.
  out.arity = {};
  for (const name of [
    "basename", "dirname", "extname", "format", "isAbsolute", "join",
    "normalize", "parse", "relative", "resolve", "toNamespacedPath",
  ]) {
    out.arity[name] = typeof w[name] === "function" ? w[name].length : typeof w[name];
  }

  out.normalize = CASES.map((value) => sub(w.normalize(value)));
  out.dirname = CASES.map((value) => sub(w.dirname(value)));
  out.extname = CASES.map((value) => sub(w.extname(value)));
  out.isAbsolute = CASES.map((value) => w.isAbsolute(value));
  out.parse = CASES.map((value) => {
    const parsed = w.parse(value);
    return {
      root: sub(parsed.root),
      dir: sub(parsed.dir),
      base: parsed.base,
      ext: parsed.ext,
      name: parsed.name,
    };
  });
  out.format = FORMAT_CASES.map((value) => sub(w.format(value)));
  out.join = JOIN_CASES.map((args) => sub(w.join(...args)));
  out.resolve = RESOLVE_CASES.map((args) => sub(w.resolve(...args)));
  out.basename = BASENAME_CASES.map((args) => sub(w.basename(...args)));
  out.relative = RELATIVE_CASES.map((args) => sub(w.relative(...args)));
  out.toNamespacedPath = TO_NAMESPACED_CASES.map((value) => sub(w.toNamespacedPath(value)));

  // The working-directory-reading calls on their own, so a divergence in
  // the fast path is reported as one line rather than smeared across the
  // matrices above.
  out.resolve_cwd = sub(w.resolve());
  out.resolve_empty = sub(w.resolve(""));
  out.resolve_dot = sub(w.resolve("."));
  out.resolve_parent = sub(w.resolve("..", "a"));
  return out;
}
