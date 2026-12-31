// `node:url` differential probe.
//
// The same bytes run under `node` v24.16.0 (which recorded
// `url_posix_node.json`) and inside this host. Two things differ between
// the runs and the probe erases both before recording:
//
//   * the working directory — `pathToFileURL` resolves a relative argument
//     against it, so every result carrying it is marker-substituted the
//     same way `path_posix_probe.mjs` does;
//   * the platform name inside `ERR_INVALID_FILE_URL_HOST`'s message
//     (`darwin` / `linux` / `win32`), which becomes `<PLATFORM>`.
//
// Everything else — including the error *messages* — is compared, so a
// port that answers the right thing with the wrong error still fails.
import url from "node:url";

const CWD_MARKER = "<CWD>";
const CWD_PARENT_MARKER = "<CWD_PARENT>";
const PLATFORM_MARKER = "<PLATFORM>";

function workingDirectory() {
  const fromHost = globalThis._pi_cwd;
  if (typeof fromHost === "string" && fromHost.length > 0) return fromHost;
  return process.cwd();
}

const cwd = workingDirectory().replace(/\/+$/, "");
const parent = cwd.slice(0, cwd.lastIndexOf("/")) || "/";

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
  return substitute(substitute(value, cwd, CWD_MARKER), parent, CWD_PARENT_MARKER);
}

function normaliseMessage(message) {
  return String(message)
    .split("darwin")
    .join(PLATFORM_MARKER)
    .split("linux")
    .join(PLATFORM_MARKER)
    .split("win32")
    .join(PLATFORM_MARKER);
}

function attempt(run) {
  try {
    return { ok: true, value: sub(run()) };
  } catch (err) {
    return {
      ok: false,
      name: err && err.name ? err.name : "Error",
      code: err && typeof err.code === "string" ? err.code : null,
      message: normaliseMessage(err && err.message ? err.message : err),
    };
  }
}

const FILE_URL_TO_PATH_CASES = [
  "file:///a/b",
  "file:///a%20b",
  "file:///a%2Fb",
  "file:///a%2fb",
  "file:///a%zzb",
  "file:///a%b",
  "file://localhost/a/b",
  "file://LOCALHOST/a/b",
  "file://host/a/b",
  "file://",
  "file:///",
  "file://///",
  "file:///a?b",
  "file:///a#b",
  "file:///a%23b",
  "file:///a%3Fb",
  "file:///%C3%A9",
  "file:///a/../b",
  "file:///a/./b",
  "file:///a//b",
  "FILE:///a/b",
  "file:/a/b",
  "file:a",
  "file:////a",
  "file:///a\\b",
  "file:///a+b",
  "file:///a%2Bb",
  "file:///a%00b",
  "file:///a b",
  "file:b",
  "file:./a",
  "file:..",
  "file:",
  "file://?q",
  "file://#h",
  "file://a",
  "file://a/b",
  "file://./a",
  "file:///a/%2e%2e/b",
  "file:///a/%2E/b",
  "file:///a%FFb",
  "file:///a%2",
  "file:///a%",
  "file:///%2e%2e",
  "file:///a/..",
  "file:///a/.",
  "file:///../a",
  "file:///%2F",
  "file:///?q#h",
  "file:///a\\..\\b",
  "file:///a/%2E%2E/b",
  "file:///%2E/b",
  "file:///%2e%2e/b",
  "file:///a/b/..",
  "file:///a/b/.",
  "file:///%2E%2E",
  "file:///.",
  "file:///..",
  "file:///a/./",
  "http://x/",
  "/a/b",
  "not a url",
  "",
];

const PATH_TO_FILE_URL_CASES = [
  "/a/b",
  "/a b/c",
  "/a%b",
  "/a#b",
  "/a?b",
  "/a{b}",
  "/a<b>",
  "/a`b",
  '/a"b',
  "/a\\b",
  "/a/b/",
  "/",
  "/a/../b",
  "/a/./b",
  "/a//b",
  "/\u00e9/\u00fc",
  "/a\tb",
  "/a\nb",
  "//a/b",
  "/a|b",
  "/a^b",
  "/a[b]",
  "/a~b",
  "/a'b",
  "/a!b",
  "/a:b",
  "/a@b",
  "/a;b",
  "/a=b",
  "/a,b",
  "/a+b",
  "/a$b",
  "/a&b",
  "a/b",
  ".",
  "",
  "./a",
  "../a",
];

export function __pi_url_differential() {
  return {
    fileURLToPath: FILE_URL_TO_PATH_CASES.map((input) =>
      attempt(() => url.fileURLToPath(input)),
    ),
    pathToFileURL: PATH_TO_FILE_URL_CASES.map((input) =>
      attempt(() => {
        const result = url.pathToFileURL(input);
        return typeof result === "string" ? sub(result) : sub(result.href);
      }),
    ),
  };
}
