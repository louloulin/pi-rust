# `node:*` builtin virtual modules

Upstream pi runs extensions on Node (or Bun), so its examples and the
extensions in the wild import Node builtins directly:

```
node:path (43)  node:fs (28)  node:fs/promises (18)  node:os (16)
node:crypto (15)  node:child_process (14)  node:url (8)  node:buffer (1)
node:util (12)  node:zlib (1)  node:module (1)  node:readline (1)
node:events (0)  ← added by the shim, see below

`node:http` is not in that list because no upstream pi example imports it —
it is bridged for the extensions *in the wild* that park a callback listener
(the OAuth code exchange is a GET on localhost), which is the same reason
`node:net` is here at 0 import sites.

The `pi` Rust port embeds QuickJS, which has no operating-system surface
of its own. This document describes the subset that is bridged, how it is
shaped, and what is deliberately missing.

## How the bridge works

```
extension ESM import                shim                          host (Rust)
──────────────────────────────────────────────────────────────────────────────
import { readFileSync }             __pi_import("node:fs")        —
  from "node:fs";            ─────▶ returns the module object     —
readFileSync(p, "utf8")             fs.readFileSync → __pi_node_call("fs.readFile", {path})
                             ─────────────────────────────────▶ host_node_call(op, argsJson)
                                                                    ↓
                                                              std::fs::read(..)
                            envelope as a JSON string       ◀─────────────────
  returns string / Buffer   {"ok":true,"value":{"base64":"…"}}
                            {"ok":false,"code":"ENOENT", …}

decoder.write(bytes)                string_decoder.write → __pi_node_call(op, args, payload)
                             ─────────────────────────────────▶ host_node_call(op, argsJson, u8)
                                                                    ↓  &bytes[..] — no copy
                                                       string_decoder::write(..)
                            envelope as a JSON string       ◀─────────────────
  returns string            {"ok":true,"value":{"text":"…","state":{…}}}
```

Key properties:

- **One host import.** `host_node_call(op, argsJson[, payload])` is the *only*
  native entry point for all of `node:fs` / `node:os` / `node:buffer` /
  `node:crypto` / `node:zlib` / `node:process` / `node:child_process` /
  `node:string_decoder`.
  Native-only, like every other host import in `src/host.rs` (a `wasm32` binding would need
  to reimplement the op table). `node:child_process`'s `spawn` additionally
  uses two async host imports — `host_child_read(handle, stream)` and
  `host_child_wait(handle)` — because a live child outlives the call that
  created it.
- **Some modules are pure JS.** `node:util`, `node:module`, `node:readline`
  and `node:events` add no op at all: they are implemented entirely inside the
  prelude, over the same map (and, for `question`, the existing `host_ui_input`
  dialog). A module only earns a host op when it needs something the JS
  side cannot do — the filesystem, entropy, a child process.
- **Some modules are Rust.** `node:path`, `node:url`, `node:os`,
  `node:constants`, `node:crypto`, `node:net`, `node:buffer`,
  `node:string_decoder`, `node:zlib`, `node:util`, `node:assert` and
  `node:process` are owned by
  `src/runtime/builtins/`; the host evaluates their
  install scripts after the prelude and seals the registry once they have
  published, checking each published key set against the export list Rust
  declares. See
  [`node:path`](#nodepath-and-path), [`node:url`](#nodeurl-and-url),
  [`node:os`](#nodeos), [`node:constants`](#nodeconstants),
  [`node:crypto`](#nodecrypto), [`node:net`](#nodenet-and-net),
  [`node:zlib`](#nodezlib),
  [`node:string_decoder`](#nodestring_decoder-and-string_decoder),
  [`node:util`](#nodeutil), [`node:assert`](#nodeassert),
  [`node:process`](#nodeprocess-and-the-process-global), and the sixth-round
  families [`node:events`](#nodeevents), [`node:stream`](#nodestream),
  [`node:readline`](#nodereadline), [`node:module`](#nodemodule),
  [`node:timers`](#nodetimers-and-nodetimerspromises) and
  [`node:async_hooks`](#nodeasync_hooks).
- **Bytes travel as bytes.** `argsJson` carries the arguments, and the
  optional third argument is a real `Uint8Array` the host borrows in place
  (`&[u8]` straight out of the engine's storage) rather than re-encoding.
  The difference is not a constant factor: a 4 KiB `string_decoder.write()`
  is a pointer hand-off instead of a 4096-element JSON array. The argument is
  *optional*, so every op that only needs JSON keeps calling the bridge with
  two — and an op that needs bytes and gets none says so with a named
  `ERR_INVALID_ARG_TYPE` rather than quietly reading an empty slice.
- **Errors are values.** The bridge never throws: it returns
  `{"ok":false,"code","message","syscall","path"}` and the shim turns
  that into a Node-shaped `Error` (`err.code === "ENOENT"`) so
  extension code can branch exactly as it does on Node.
- **Sync is the source of truth.** The bridge is a blocking call, so
  `node:fs/promises` and the callback forms are thin wrappers over the
  same sync functions; they resolve/queue on the microtask queue but do
  the I/O inline.
- **`require` works too.** Both module formats resolve through the same
  virtual module map, so CJS-compiled TS extensions
  (`require("node:fs")`) see the identical surface.
- **`Buffer` and `process` are globals.** Upstream code uses them
  without importing; the shim installs them only when the name is free.

## Supported surface

### `node:path` (and `path`)

The first module to move out of the prelude and into Rust.
`src/runtime/builtins/path.rs` is a transcription of Node's own
`lib/path.js` (POSIX) rather than an approximation of it; its
`install_script` publishes the module object into
`globalThis.__pi_virtual_modules` at boot, and `host_node_call` carries one
op per function (`path.join`, `path.normalize`, `path.resolve`,
`path.dirname`, `path.basename`, `path.extname`, `path.isAbsolute`,
`path.relative`, `path.parse`, `path.format`).

Argument validation stays in JavaScript on purpose: the bridge reports
failures as an `Error` carrying a `code`, while Node throws a `TypeError`
for a non-string path, so the op is only ever handed strings.

`resolve` / `relative` need a working directory, which only the host knows.
The install script passes `globalThis._pi_cwd` (the host's
`ToolContext.cwd`); Rust falls back to its own `current_dir()` when that is
absent, and resolves a relative `to` against it the way Node does.

`tests/node_path.rs` replays `fixtures/path_posix_node.json` — Node
v24.16.0's own output for `fixtures/path_posix_probe.mjs` — through a real
extension import, with no accepted-divergence list. The three behaviours
the JavaScript version got wrong (`dirname("//a//")` is `"//"`,
`extname("a/..")` is `""`, `relative("/a", "b")` resolves `b`) are all in
that corpus.

#### `path.win32`

`src/runtime/builtins/path_win32.rs` ports the `win32` object literal in
the same file (lines 184–1222 of Node v24.16.0's `lib/path.js`). It is a
second Rust file rather than a flag on the one above because Node does not
share a body between its two flavours either: `resolve`, `normalize`,
`dirname` and `parse` each carry their own inline root matcher and the four
disagree in load-bearing ways. `resolve` recognises only `X:` as a device
root and has no reserved-name branch; `normalize` has one plus a bare-UNC
early return; `dirname` and `parse` each offset a UNC root differently and
carry their own `len <= 2` / `len === 3` exits. Folding them into one
shared matcher gives `resolve` behaviour it does not have, so they are
transcribed separately here too.

Eleven more ops carry the `path.win32.` prefix
(`join`, `normalize`, `resolve`, `dirname`, `basename`, `extname`,
`isAbsolute`, `relative`, `parse`, `format`, `toNamespacedPath`). They are
string maths over the caller's own arguments and cost no capability, the
same as the POSIX half.

`path.win32` and `path.posix` are wired to each other the way Node wires
them, because packages compare the identities: `path.win32.posix ===
path.posix` and `path.win32.win32 === path.win32`. `win32._makeLong` is
Node's own alias for `toNamespacedPath` and is published as such.

Two behaviours cannot match Node on a POSIX host, and both are reproduced
rather than papered over:

* `resolve()` with no arguments (or only `""` / `"."`) returns the working
  directory with every `/` rewritten to `\`, because the `!isWindows` guard
  is satisfied. On macOS `path.win32.resolve()` answers
  `\private\tmp`; on Windows it answers `C:\private\tmp`.
* `resolve` consults `process.env["=C:"]` for a per-drive current directory
  before falling back to `process.cwd()`. That variable is set by
  `cmd.exe`, so on this platform it is always absent and Node falls back
  too — the two agree here and would not on a real Windows host.

`tests/path_win32.rs` replays `fixtures/path_win32_node24.json` — Node
v24.16.0's output for `fixtures/path_win32_probe.mjs` — through a real
extension import, again with no accepted-divergence list. The corpus is 92
paths across five single-argument functions plus `join`, `resolve`,
`basename`, `relative`, `toNamespacedPath` and `format` matrices, and it
also records the identity relations, `Function.length` for all eleven
functions, and the `resolve` fast path. The cases are chosen around the
four root matchers rather than around ordinary paths.

**Not bridged:** `path.win32.matchesGlob` (and `path.posix.matchesGlob`).
Node v24's objects carry it; it is a lazy
`require('internal/fs/glob')` rather than path arithmetic, and neither
flavour has it here. Tracked as its own gap rather than silently dropped.

### `node:url` (and `url`)

Three exports, in two files:

| Export | Owner |
|---|---|
| `fileURLToPath`, `pathToFileURL` | `src/runtime/builtins/url.rs` — a port of Node's own `url` internals |
| `URL`, `URLSearchParams` | `src/runtime/builtins/url_whatwg.rs` over the `url` crate; the classes are `runtime/url-class.js` |

`URL` and `URLSearchParams` were a ~690-line hand-written JavaScript
implementation in `runtime/util-module.js` until the move: its own scheme
table, authority splitter, relative resolver and percent-encoder. That is
the URL Standard, and the `url` crate is that standard's reference Rust
implementation — already in the dependency graph for `WebSocket`'s
one-line `Url::parse`. The hand-written copy could only ever agree with
Node on the cases its author happened to test. The crate took over the
algorithm; the classes stayed JavaScript because registering a Rust class
needs `unsafe` and this crate is `#![forbid(unsafe_code)]`, the same
boundary `node:buffer` and `node:events` draw.

`url` implements the standard directly, so the bulk of the behaviour comes
from it rather than from here: default-port collapsing, the scheme
setter's special/non-special state machine, opaque origins serialising as
`null`, IDNA, and the form-urlencoded codec `URLSearchParams` parses and
serialises with. Six rules it does not carry, each closed in
`url_whatwg.rs` with a test of its own:

| Rule | What `url` does | What Node does |
|---|---|---|
| `port` setter | `set_port` takes an `Option<u16>`, so the caller must already have decided what the string meant | The port state buffers digits and **stops at the first non-digit**: `u.port = "8080abc"` is `http://x:8080/` |
| `protocol = "file"` | Refuses any URL carrying an authority (it reads "has an authority" as "has a `://`") | Refuses only when the URL has credentials or a non-null port, so `u.protocol = "file"` on `http://x/a` is `file://x/a` |
| `hostname` setter | Accepts `other.example:8080` and silently drops the port | A port separator is a host-parse failure, so the setter is a no-op |
| `href` with an empty query or fragment | Reports `"?"` / `"#"` | Reports `""` — the href keeps the delimiter, the getter does not repeat it |
| `pathname` on a cannot-be-a-base URL | Percent-encodes into the path | No-op: there is no path state to write to |
| `pathname = ""` on a hostless non-special URL | An empty path, serialising as `non-spec:` | One empty segment, serialising as `non-spec:/` |

`tests/url_whatwg.rs` replays `fixtures/url_whatwg_node.json` — Node
v24.16.0's own output for `fixtures/url_whatwg_probe.mjs`, which covers
the ten getters over 59 inputs, the nine setters over every recorded input
and value, base resolution, the two statics, and the whole
`URLSearchParams` surface — through a real extension import. **There is no
accepted-divergence list.** The probe's lists deliberately contain
duplicates, because the value-taking `delete(name, value)` form (added to
the standard in 2023) removes every pair matching *both* halves, and that
is invisible on a list with no duplicates.

### `node:url` string helpers

The second module to move into Rust (`src/runtime/builtins/url.rs`), for
the same reason as `path`: both exports are string maths. The prelude's
version was a regex over the href plus `encodeURIComponent`, and it
disagreed with Node in four ways that matter:

| Behaviour | Node | the prelude answered |
|---|---|---|
| `pathToFileURL("a/b")` | resolves against `process.cwd()` | `TypeError: must be an absolute path` |
| `fileURLToPath("file://host/a")` | `TypeError` `ERR_INVALID_FILE_URL_HOST` | `"//host/a"` |
| `fileURLToPath("file:///a%b")` | `URIError: URI malformed` | `"/a%b"` (silent fallback) |
| `fileURLToPath("file:///a/../b")` | `"/b"` — the URL parser removes dot segments | `"/a/../b"` |

The port follows Node's own `url` internals: split the scheme, treat `\` as
a separator, take the authority, refuse anything but the empty or
`localhost` host, then run the URL parser's path normalisation (which is
not `path.normalize` — empty segments survive, and a `.`/`..` segment that
ends the path leaves a trailing separator). `%2F` / `%2f` is refused
*before* decoding; anything else containing `%` goes through a strict
`decodeURIComponent`.

`pathToFileURL` percent-encodes the resolved path over a byte set measured
from Node rather than assumed: letters, digits and
`!$&'()*+,-.:;=@_/` pass through, and everything else — including `~`, `[`,
`]`, `^`, `|`, `\` and `%` — is escaped. `encodeURIComponent`, which the
prelude used, does not escape `[`, `]`, `^` or `|`, so the two disagreed
on ordinary filenames.

One deliberate divergence remains: `url.default === url` (see
[`node:path`](#nodepath-and-path)).

The second one this file used to record is gone. `pathToFileURL` returned
`{href, toString, toJSON}` because the host had no URL class of its own;
it now returns a real `URL`, and `tests/node_url.rs` asserts `instanceof`,
`pathname` and `origin` on it — answers the old literal could not give.

`tests/node_url.rs` replays `fixtures/url_posix_node.json` — Node v24.16.0's
own output for `fixtures/url_posix_probe.mjs` — through a real extension
import, with no accepted-divergence list. The probe erases the working
directory and the platform name inside `ERR_INVALID_FILE_URL_HOST`'s
message; error messages, codes and error constructors are compared.

### `node:fs` (and `node:fs/promises`)

| Node API | Bridge op | Notes |
|---|---|---|
| `readFileSync` / `readFile` / `promises.readFile` | `fs.readFile` | Returns a `Buffer`; a string when `encoding` is given (or the options argument is a string). Only `r` / `rs` / `r+` flags are accepted. |
| `writeFileSync` / `writeFile` / `promises.writeFile` | `fs.writeFile` | `data` may be a string (with `encoding`), `Buffer`, typed array or array of bytes. Truncates. |
| `appendFileSync` / `appendFile` / `promises.appendFile` | `fs.appendFile` | Creates the file when missing. |
| `existsSync` | `fs.exists` | Follows symlinks, like Node. |
| `readdirSync` / `readdir` / `promises.readdir` | `fs.readdir` | `{withFileTypes: true}` yields `Dirent`-shaped objects (`name`, `isFile()`, `isDirectory()`, `isSymbolicLink()`). Sorted by name (Node leaves the order unspecified). |
| `statSync` / `lstatSync` / `promises.stat` / `promises.lstat` | `fs.stat`, `fs.lstat` | Returns a real `fs.Stats` (see below). The `path` argument goes through node's `getValidatedPath` grammar, so a descriptor number is an `ERR_INVALID_ARG_TYPE` rather than a plausible `ENOENT`. |
| `symlinkSync` / `symlink` / `promises.symlink` | `fs.symlink` | `target` is stored verbatim and never resolved, so a relative target and a dangling link are both created without complaint. `type` (`'dir'` / `'file'` / `'junction'`) is validated and otherwise ignored. |
| `readlinkSync` / `readlink` / `promises.readlink` | `fs.readlink` | Returns the string in the inode, unresolved — a link made with a relative target reads back relative. `{encoding: 'buffer'}` is honoured. |
| `linkSync` / `link` / `promises.link` | `fs.link` | A **hard** link: `std::fs::hard_link` behind the scope check on *both* ends. Node names the two arguments `existingPath` / `newPath` and so does the op, because the error envelope puts the **source** in `err.path` (`EEXIST: file already exists, link '<src>' -> '<dst>'`) — reading them positionally would blame the destination for a missing source. A link that checks only its destination hands the extension a second name for a file it was never granted. |
| `mkdirSync` / `mkdir` / `promises.mkdir` | `fs.mkdir` | `{recursive: true}` → `create_dir_all`. |
| `rmSync` / `rm` / `promises.rm` | `fs.rm` | `{recursive, force}` honoured. |
| `unlinkSync` / `unlink` / `promises.unlink` | `fs.unlink` | Files only (like Node). |
| `rmdirSync` / `rmdir` / `promises.rmdir` | `fs.rmdir` | Empty directories only. |
| `renameSync` / `rename` / `promises.rename` | `fs.rename` | |
| `copyFileSync` / `copyFile` / `promises.copyFile` | `fs.copyFile` | `COPYFILE_*` flags are accepted but ignored (always overwrite). |
| `realpathSync` / `realpath` / `promises.realpath` | `fs.realpath` | Canonicalises, like Node. |
| `accessSync` / `access` / `promises.access` | `fs.exists` | **Only checks existence**; `R_OK`/`W_OK`/`X_OK` are not probed and `mode` is ignored. |
| `createReadStream(path[, options])` | `fs.readFile` | `Readable`-shaped stream (also exported as `fs.ReadStream`): `on("open"/"data"/"end"/"close"/"error")`, `setEncoding`, `pause`/`resume`, `read`, `pipe`, `[Symbol.asyncIterator]`, `path`, `bytesRead`, `readableEnded`. The file is read up front and replayed, so a `data` listener attached a tick later cannot lose output. `encoding` (a string, or `{encoding}`) decodes the remainder in one pass, so a multi-byte character split across chunks is not corrupted; `start`/`end` are byte offsets with `end` inclusive; only read flags are accepted. `fd` is `null` (there is no descriptor) and `options.fd` is ignored. |
| `createWriteStream(path[, options])` | `fs.writeFile` (`w`) / `fs.appendFile` (`a`) | `Writable`-shaped stream (also exported as `fs.WriteStream`): `write(chunk[, encoding][, cb])`, `end([chunk][, encoding][, cb])`, `destroy([err])`, `cork`/`uncork` (no-ops), `on("open"/"ready"/"finish"/"close"/"error")`, `path`, `bytesWritten`, `writableEnded`, `writableFinished`, `destroyed`. Chunks are accepted into memory and flushed in **one** write on `end()`, so `write()` (and its callback) means "buffered" and only `finish` / the `end()` callback / `close` mean "on disk". Only the `w` (truncate) and `a` (append) flags are accepted; `encoding` defaults to `utf8` and only applies to string chunks. `fd` is `null`. |
| `globSync(pattern[, options])` | `fs.glob` | `globset` + `walkdir`. `pattern` may be a string or an array; `cwd`, `withFileTypes`, `exclude` (a function, applied shim-side) are honoured. Matches come back sorted (Node leaves the order unspecified); dotfiles are excluded unless the pattern names a `.` segment. `withFileTypes` yields `{ name, parentPath }` where `parentPath` is an absolute directory in the caller's own spelling, like Node. |
| `glob(pattern[, options])` | `fs.glob` | Callback form of `globSync`. |
| `promises.glob(pattern[, options])` | `fs.glob` | Async *generator* (not a promise), like Node: `for await (const match of fsp.glob(...))`. |
| `chmodSync` / `chmod` / `promises.chmod` | `fs.chmod` | `mode` is `0..=0o7777`; the resolved path still goes through the scope check. |
| `truncateSync` / `truncate` / `promises.truncate` | `fs.truncate` | By path. The **syscall it reports is `open`**, not `truncate`: node implements it as `open(O_RDWR)` then `ftruncate(2)`, so a missing file is `ENOENT: no such file or directory, open '<p>'` and a directory is `EISDIR: illegal operation on a directory, open '<p>'`. `len` is three-valued — `undefined` → 0, `null` → `ERR_INVALID_ARG_TYPE` (**not** the same answer, so it cannot be a `len == null` fold), a non-integer → `ERR_OUT_OF_RANGE` "It must be an integer", and a **negative** length truncates to 0 rather than being refused. `promises.truncate.length` is 1, not 2. |
| `fchmodSync` / `fchmod` | `fs.fchmod` | `chmod` through a descriptor; the op is the one `FileHandle.chmod` already used, so this is an entry point and not a second implementation. Works on a **read-only** descriptor — it needs no write permission. `mode` has three error classes for one argument: a non-integer number → `ERR_OUT_OF_RANGE` "It must be an integer"; a negative number → `ERR_OUT_OF_RANGE` "It must be >= 0 && <= 4294967295"; a string must match `/^[0-7]+$/` (no `0o` prefix, no sign, no whitespace) or it is `ERR_INVALID_ARG_VALUE`. `null` is described as **undefined** — node coalesces the two. Above `0o7777` the kernel masks rather than refuses, so `0o100000` leaves the file mode `0`. **No upper bound is enforced, and there is none to enforce**: on v24.16.0 node itself aborts the process for a mode above `INT32_MAX` (`node_file.cc:2905` asserts `args[1]->IsInt32()`). There is deliberately **no `promises.fchmod`** — `typeof fsp.fchmod === "undefined"` and `"fchmod" in fsp === false`; the promise-shaped spelling of the same syscall is `FileHandle.chmod`. |
| `utimesSync` / `utimes` / `promises.utimes` | `fs.utimes` | `filetime`; `atime`/`mtime` are `Date`s or seconds (floats, negatives included). |
| `mkdtempSync` / `mkdtemp` / `promises.mkdtemp` | `fs.mkdtemp` | `tempfile`; the directory is created with mode `0700` like `uv_fs_mkdtemp`, and the returned string is the caller's prefix with the random suffix appended (no `realpath`). |
| `opendirSync` / `opendir` / `promises.opendir` / `fs.Dir` | `fs.opendir` / `fs.dirread` / `fs.dirclose` | A live directory stream, not a listing. `Dir.read()` / `Dir.readSync()` answer one `Dirent` or `null`; `Dir.entries()` and `for await (const e of dir)` are async generators over the same cursor, and the `for await` form **closes the handle** when the loop ends (an explicit `while` loop does not). `Dir.close()` / `closeSync()` twice rejects with `ERR_DIR_CLOSED`, `path` is a get **and** set accessor, and `await using` works through `Symbol.asyncDispose`. `options.bufferSize` is accepted and ignored (it hints at the same single-entry read). |
| `promises.open` (→ `FileHandle`) / `FileHandle` | `fs.open` + the descriptor family | Node's `promises.open` resolves to a `FileHandle` **object**, not a descriptor number, so this is a class rather than a `promisify`. See below. `fs.open(path, flags, mode, callback)` still answers a number, as on node. |
| `fs.constants` | `fs.constants` (boot) | The platform's own 55-key table, read from `nix`'s `libc` at boot rather than transcribed. The macOS values are pinned by `tests/fixtures/fs_constants_node.json`; a Linux run needs its own recording. |

Callback forms exist for `readFile`, `writeFile`, `appendFile`, `readdir`,
`stat`, `lstat`, `mkdir`, `rm`, `unlink`, `rmdir`, `rename`, `copyFile`,
`realpath` and `access`; callbacks fire on the microtask queue, never
synchronously.

**Rust-owned** (`src/runtime/builtins/fs.rs` + `runtime/fs-module.js`, as of
2026-10-02). Every side effect above was already Rust (`src/host.rs`'s op table
over `src/fs_connector.rs`, where the path scope check, the ownership check, the
atomic tmp+rename write and the `max_write_bytes` ceiling live); what moved is
the module object and the validation in front of it. The fragment keeps only
what the JSON bridge cannot carry: the option grammar
(`undefined` vs `null` vs `"utf8"` vs `{ encoding }`, and Node's
`ERR_INVALID_ARG_TYPE` text), the `Stats` / `Dirent` shapes (`Date` objects and
predicate methods), and the `ReadStream` / `WriteStream` shells. The shells were
originally justified by a 0.12.2-era claim — that `rquickjs-core` had no
`Class`-free way to give a Rust value a Node-shaped prototype chain over
`node:events` — which the 2026-10-03 audit disproved: `Class::instance_proto`
takes any live JavaScript object as the prototype, so `instanceof`, inherited
methods and the real `node:events` accounting all come with it (pinned by a test
in `pi-extensions-ffi`). The obstacle is narrower and different —
`JsClass` requires an `unsafe impl JsLifetime`, which meets this crate's
`#![forbid(unsafe_code)]` — so moving these shells to Rust is a known, sized
step on the `fs.Stats` / `fs/promises.open` axis rather than an engine gap. The
two specifiers are one script registered
twice (`node:fs` 74 exports, `node:fs/promises` 24), so the boot export check
runs against both. The fragment is 2873 lines (P6e added the two handle
classes, +1446; P6i added the `link` / `truncate` / `fchmod` family and a
hand-written `fs.open`, +259).

**Error messages are Node's, and getting there fixed the whole family.**
Until P6i every `fs` failure in this host reported its own diagnostic instead
of Node's: `fs_error` rebuilt the `io::Error` with `Error::new(..)`, which
drops `raw_os_error()`, and passed the connector's `Display` as the message.
The consequences were not cosmetic. `raw_os_error()` gone meant any errno
without a coarse `ErrorKind` fell through to the `EIO` default — opening a
directory is errno 21, so `fs.truncateSync(dir)` answered `EIO` where Node
says `EISDIR`. And the message itself read
`ENOENT: host_fs_read: open \`/private/var/folders/.../x\`: No such file or
directory (os error 2), open '<path>'`: a sentence about this host's
internals, carrying a canonicalised path the caller never wrote, in the place
an extension author looks for their own. `errno_code` and the new
`errno_message` now carry the original error through, the latter with
libuv's lowercase `uv_strerror` prose, and `link` is the one syscall rendered
with both of its arguments. No prior differential had compared an `fs` error
`message`, which is why this survived twenty-nine rounds — the fix was found
by running a comparison over the whole family rather than over the three new
members.

`globSync` is the one place where the host re-derives the caller's spelling: the
pattern's literal prefix is resolved through the connector for the scope check,
but matches are matched and reported against the *caller's* prefix (so a `cwd`
under `/var/...` stays `/var/...` even though the connector resolved it to
`/private/var/...` on macOS). `mkdtemp` splits the prefix textually the way
`uv_fs_mkdtemp` does — `/tmp/foo/` means an empty name inside `/tmp/foo/`, not
the name `foo` — and appends the random suffix to the caller's string.

`watch` is bridged (2026-10-03, plan P6a). `src/fs_watch.rs` owns the event
source through `notify 8.2` — inotify / FSEvents / `ReadDirectoryChangesW` — and
folds `notify::EventKind` into node's two event types (`Create` / `Remove` /
`Modify(Name)` → `"rename"`, every other `Modify` → `"change"`, `Access`
dropped), and reports `filename` the way node does: base name for a
non-recursive watch, path relative to the watched directory for
`{ recursive: true }`. The prelude's fragment holds the `FSWatcher` shape
(node's four prototype methods are *enumerable*, anonymous and zero-arity, which
a `class` body cannot produce), the `encoding` option deciding string vs
`Buffer` filenames, and the `AbortSignal` wiring; one `await
host_fs_watch_next` loop per watcher drains the queue, exactly the pump
`host_ws_next` runs for `WebSocket`. Gated on `Capability::FsRead` like the rest
of the `fs.` family, so a watcher's events follow the same policy decision
that `fs.readdir` does. Differential gate: `tests/fs_watch.rs` (static surface,
recorded on node v24.16.0) plus a live delivery test for the part that is not
recordable — the event *sequence* is the platform's coalescing, not either
implementation's rule.

`fs.Stats` is a class, not a bag of fields (2026-10-03, plan P6f). Node's is
fourteen data fields on the instance, four **memoizing** date accessors on
`Stats.prototype`, and seven predicates reading `mode` on `StatsBase.prototype`
— and `fs.Stats` itself is a deprecation shim (`name === "deprecated"`,
`length === 14`). The split follows the bridge: `src/fs_stats.rs` derives the
fourteen numbers from a `Metadata` and knows nothing about the class, while
`runtime/fs-module.js` owns the shape and builds the object with
`Object.create(Stats.prototype)`. Two details are load-bearing and were both
measured rather than designed:

- **Field order is the fragment's job.** `serde_json` is not built with
  `preserve_order`, so the object arrives with its keys alphabetised no matter
  what the `json!` macro lists. `Object.keys`, `JSON.stringify` and
  `util.inspect` all preserve insertion order and all three are things
  extensions read, so the order lives in the fragment's `STAT_FIELDS` and is
  checked against the Rust side's `FIELD_NAMES` by
  `the_field_order_is_written_down_once`.
- **Memoizing changes the shape.** The getter is
  `this.atime = dateFromMs(this.atimeMs)`, and the setter lands in
  `Object.defineProperty(this, 'atime', {value, writable: true})`, so after
  one read the own descriptor is `[-w-]` — `enumerable` *and* `configurable`
  both false — and the field disappears from `for...in`.

`ctimeMs` is the **inode change time**, not the creation time: they used to be
the same value on this host, which made `chmod` invisible, since `chmod` moves
`ctime` and nothing else. The timestamp arithmetic is node's
`seconds as f64 * 1000.0 + nanoseconds as f64 / 1e6` rather than
`as_secs_f64() * 1000.0`, which is a different double.

**Relative paths are anchored against the session's directory** (2026-10-03,
plan P6h). `fs.statSync("x.txt")` used to fail with `ENOENT` on every host:
the connector canonicalises a path's *parent* to run the scope check, and a
bare filename's parent is `""`, which has no canonical form. The worse half was
quieter — `path.resolve("src/x.ts")` and `process.cwd()` both named the
session's directory while `fs.readFileSync("src/x.ts")` opened whatever the
*host process* was sitting in, so an extension could stat one file and read
another with the scope check looking at the same wrong path.

`src/fs_paths.rs` owns it. A path argument arrives as one `NodePath` carrying
both forms: the caller's spelling (what `err.path` reports, exactly as node
does) and the anchored one (what the connector, the scope check and the
per-extension ownership check all operate on). `NodePath` derefs to the
anchored form, so the twenty-odd connector call sites did not change shape.

Three details are load-bearing and all three were found by the gate rather
than designed:

- **The anchor is a join, not `path::resolve`.** `path::resolve` is right
  there and would have been the obvious reuse, but it normalises, and
  normalising collapses `..` — which would defeat the connector's `..`
  refusal *before* the scope check ever saw the attempt. `..` is still
  refused, still a deliberate divergence from node.
- **`symlink`'s `target` is not anchored.** It is the string that goes in the
  inode, and the kernel resolves it against the *link's* directory. Anchoring
  it produces a link that works where it was made and means something else
  everywhere else — a bug that passes a local test. `node_arg_path_unanchored`
  decodes a `file:` URL and stops.
- **`globSync` and `mkdtempSync` had fallbacks that reached past the session.**
  With no `cwd` option and with a bare prefix respectively, both resolved `.`
  against the host process's directory. Neither takes a path the anchoring
  pass sees, so both needed fixing on their own.

Differential gate: `tests/fs_paths.rs` (recorded on node v24.16.0, recorded
**twice and diffed** so the baseline is a contract rather than a snapshot) plus
host-only assertions for the two things node has no opinion about — that
`path.resolve` and `fs.statSync` name the same file, and that a relative path
into an extension's own declared root is not refused.

Real descriptors are bridged (2026-10-03, plan P6c). `src/fs_descriptors.rs`
owns the handles: a monotonic counter starting at 1 and a map of `std::fs::File`
behind it, so a descriptor is a number this host issued rather than a kernel fd
— `closeSync(1)` cannot reach the host's own stdout. Node's flag grammar is a
transcribed table of the fifteen strings node accepts, not a character parser,
because the grammar is not character-wise: `as+` is legal and `a+s` is not,
`sr+` is legal and `s+r` is not. The numeric form is supported for the `O_*`
bits in `fs.constants`, and a value carrying a bit outside that set is refused
rather than approximated. Every open goes through the connector — a
create-capable one through `resolve_for_create`, an update one through
`resolve` — so a descriptor is only ever as powerful as the scope check that
issued it. `op_capability` is the one table in the host whose entry depends on
its arguments: `fs.open` is charged `FsWrite` when its flags can change the
file and `FsRead` when they cannot, which is why `op_capability` takes `args`.

`fs/promises.open` was deliberately absent through P6d — on node it resolves to
a `FileHandle`, and publishing a bare number there would have been a promise
resolving to something no `FileHandle` caller can use. P6e gives it the class
instead (see below); the refusal was a decision about *what* to publish, not
about whether to publish. `callbackify` now carries node's own arity per call
site, because node's is not `fn.length + 1` — `fs.close` reports 1, `fs.fsync`
reports 2, `fs.open` reports 4.

Differential gate: `tests/fs_descriptors.rs` — the flag grammar (30 spellings,
each with its own target file so two rows cannot share one), the numeric form,
`EBADF` for a number this host never issued and for one already closed, the
`mode` argument, and `fstatSync`'s key list. One gap is accepted and named: the
eight inode fields node's `Stats` publishes and `std::fs::Metadata` does not
expose portably — the same gap `statSync` has carried since P2, now visible on
this path.

`readSync` / `writeSync` / `read` / `write` are native (plan P6d). They are the
only `fs.*` ops that write *into* a buffer the caller owns, so they are the only
ones that run the host's payload channel backwards. Two decisions are worth
stating because both were originally recorded here as facts about the engine and
both were wrong:

* **No new engine API was needed.** This file previously said the writable
  accessor was impossible because "`rquickjs` exposes only an immutable one".
  rquickjs 0.14's `TypedArray::as_raw` is a **safe** `fn`. The single `unsafe`
  step — its `NonNull<[u8]>` to a `&mut [u8]` — lives in `pi-extensions-ffi`,
  which is the crate whose whole job is to hold it.
* **No second host import.** The four ops go through the existing
  `host_node_call`, so they share its admit gate, capability axis
  (`fs.readSync` → `FsRead`, `fs.writeSync` → `FsWrite`), ownership check, risk
  charge and error envelope with every other `fs.*` op. The direction is chosen
  by `fills_payload(op)` in `src/fs_descriptors.rs`, and a unit test asserts
  that table against `is_descriptor_op` so the two cannot drift.

The import's payload parameter is a `Value`, not a `TypedArray<u8>`. That is not
a style choice: `TypedArray::<u8>::from_object` tests the *element type*, so
binding the payload as one rejects an `Int8Array` or a `DataView` in the
argument binding itself — before any host code runs, and so with no way to raise
the `ERR_INVALID_ARG_TYPE` node raises for them. `view_window` in
`pi-extensions-ffi` is the classification node's contract actually needs, and it
reads `.buffer` / `.byteOffset` / `.byteLength` so that a view onto the middle of
its backing store is narrowed to its own window rather than the whole store.

Differential gate: `tests/fs_buffer_io.rs` — **zero** accepted divergences. It
records what each call actually moved as hex, not just a count, because a host
that filled the wrong storage while reporting the right count would pass a
count-only gate. Four measured rules it pins, each of which contradicts the
obvious reading:

| rule | measurement |
| --- | --- |
| a positioned read is `pread(2)` and does **not** move the file offset, so a following `position: null` read still starts at 0 | `seek`+`read` moves it to 5 and the following read returns `FGH` where node returns `ABC` |
| `null` for `offset` means "the whole buffer" and **discards** an explicit `length` | `writeSync(fd, b4, null, 1)` writes 4 bytes |
| a `null` / `undefined` `length` means *different things* per direction: the rest of the buffer for a write, **zero** for a read | `readSync(fd, b8, 0, null)` returns 0 |
| `writeSync` is overloaded on the second argument's **type**, and an unknown encoding falls back to utf8 rather than throwing | `writeSync(fd, "ab", null, "bogus-enc")` writes `6162` |

Node reports `writeSync` arity **5** and `write` arity **6** (the first guess of
3 was wrong), and both `read`'s and `write`'s callbacks take **three**
arguments — `(err, bytesWritten, data)`, with the failure path still passing the
data and a `0` count.

Not yet native: `readv` / `writev` on a raw descriptor, and `fs.watchFile` /
`fs.unwatchFile` (stat-polling).

`fs.FileHandle` and `fs.Dir` are classes now (2026-10-03, plan P6e). This is the
member the member axis put at the top of its list for twenty-five rounds, and
the reason it stayed there is the interesting part: `fs/promises.open` on node
resolves to a **`FileHandle` object**, not to a descriptor number, so a
`promisify(openSync)` would have been a promise resolving to something every
`FileHandle` caller cannot use. The honest answer was a class, and a class needs
somewhere to live.

**Shape in JavaScript, resource in Rust** — the same split the two stream shells
draw, and for the same stated reason: rquickjs 0.14 registering a Rust class
requires the `unsafe impl JsLifetime` that `JsClass` demands, and this crate is
`#![forbid(unsafe_code)]`. What the class *wraps* did not have that excuse. A
`std::fs::File` and a `std::fs::ReadDir` are kernel resources, and they are in
Rust: `src/fs_descriptors.rs` holds the `File`s and the new `src/fs_dir.rs`
holds the `ReadDir`s, both in `AtomicU64`-keyed tables borrowed by the op table
rather than owned by it, and both cleared from the host's `Drop`. So
`FileHandle`'s eighteen members and `Dir`'s seven are JavaScript, and the
descriptors behind them are not.

`Dirent` is the one shape built **once**. `readdirSync(path, {withFileTypes:
true})` and `opendir(path).read()` return the same class on node, and an
extension that compares the two is checking that they agree — so both go through
one `fs_dir::Dirent` and one `to_json`, and the alternative (two hand-written
JSON literals) would be two implementations that agree until someone adds an
eighth predicate to one of them. `parentPath` is the caller's spelling, not the
resolved path: `opendir("./sub")` yields `parentPath: "./sub"` on every entry,
which on macOS is a different string from the `/private/var/...` the kernel
walked to.

Four behaviours here were measured rather than designed, and each contradicts
the obvious reading:

| behaviour | measurement |
| --- | --- |
| `readFile` reads from the **cursor**, not from the path | after `readFile("utf-8")` has consumed an 11-byte file, a second `readFile()` resolves to an empty buffer, not to the file again |
| a positioned read is `pread(2)` and does **not** move the cursor | `write` then a positioned `read` returns all six bytes rather than none |
| `close()` is **idempotent** on `FileHandle` and **not** on `Dir` | two closes resolve twice; `Dir.close()` twice is `ERR_DIR_CLOSED` |
| `for await (const e of dir)` **closes the handle**, an explicit `read` loop does not | after the loop, the next `read()` is `ERR_DIR_CLOSED` |

The `close` asymmetry is node's own and it has a source shape: a `FileHandle`
wraps a refcounted `FileHandleRef` whose close is "drop my reference", while
`Dir` flips a boolean and a second close is a use-after-close. Reproducing one
as the other would make either a leak or a spurious rejection.

Three implementation details are load-bearing and were all caught by the
differential rather than designed:

- **The descriptor lives in a `WeakMap`, not on the instance.** Node's
  `Object.getOwnPropertyNames(handle)` is exactly
  `["_events", "_eventsCount", "_maxListeners", "close"]` — four names — and a
  port that stored `this.fd` would have five. Node's `close` is an **own**
  property (a bound `FileHandleRef` closure), so it is assigned in the
  constructor rather than declared on the prototype. `Dir` has zero own names.
- **`__pi_read_window` indexes from `fs.readSync(fd, buffer, …)`, where the
  buffer is `arguments[1]` — but `FileHandle.read`'s buffer is `arguments[0]`.**
  Passing `arguments` unshifts every index by one: `(buffer, 0, 6, 0)` was read
  as offset 6 / length 0 and pulled zero bytes out of a six-byte file. The fix
  is a spliced hole: `__pi_read_window([undefined, ...arguments], buffer)`.
- **A void op answers `null` over the bridge, and node resolves to
  `undefined`.** Not the same value: `JSON.stringify` *drops* a key whose value
  is `undefined` and *keeps* one whose value is `null`, so the two halves of the
  family were two different fixtures. `voidOp()` is where the handle versions
  catch up with `closeSync` / `chmodSync` / `utimesSync`.

P6e also added `fchmod` / `futimes` / `fchown` to `src/fs_descriptors.rs` (the
three `FileHandle` methods that need a descriptor rather than a path). `fchown`
uses `nix::unistd::fchown` rather than `libc::fchown` — `AsRawFd` is a safe
trait, so this is the crate-boundary rule (`#![forbid(unsafe_code)]`) doing its
job, not a preference.

Differential gate: `tests/fs_handles.rs` (327-line probe, recorded on node
v24.16.0). **Two accepted divergences**, and they are a
`is_accepted_divergence` predicate rather than prose, for the reason
`node_string_decoder.rs` has one — a list that only ever grows is not a
differential. The predicate names two exact paths and the test asserts they
*still occur*, so a fix that made the host match node would fail until someone
deletes the predicate and decides whether the reason still holds.

1. `fileHandle/argumentErrors/badFlagsNumber` — node hands a numeric `flags`
   of `1 << 30` straight to `uv_fs_open` → `open(2)`, which refuses it with
   `EACCES`; this host answers `ERR_INVALID_ARG_VALUE`, because
   `OpenOptions` cannot carry an arbitrary `O_*` bitmask and forwarding one
   would need `libc::open`. **Deliberate posture**: the flag table's own rule is
   that a bit which is not honoured is refused rather than dropped, and a caller
   that asked for a directory descriptor and got a file descriptor is worse off
   than one that was told no.
2. `fileHandle/fsync/message` — node says `handle.fsync is not a function` (V8
   names the receiver and the property), QuickJS says `not a function`. Adding
   an `fsync` would make `typeof fh.fsync === "function"` true where node's is
   false, which is a **larger** divergence than the message: node's
   `FileHandle` has `datasync` and no `fsync`, and that is a common
   misremembering this probe exists to catch.

**Five declared gaps** — members that are *absent* rather than stubbed, recorded
in the fixture so that publishing one of them is a change that has to show up:
`FileHandle.prototype`'s `getAsyncId` / `readableWebStream` / `sync`, and
`Dir.prototype`'s `processReadResult` / `readSyncRecursive`. A test in
`src/runtime/builtins/fs.rs` asserts they are still absent, so they cannot be
quietly filled in.

### `node:buffer`

`Buffer` is a real `Uint8Array` subclass, so indexing, `length`,
iteration, `instanceof` and `Buffer.isBuffer` behave like Node. The module
object and the install script that builds the class are Rust-owned
(`src/runtime/builtins/buffer.rs`); the prelude contains no `Buffer` at all
any more, and the class installs `globalThis.Buffer` itself.

The whole published surface is there: the eleven statics (`from`, `alloc`,
`allocUnsafe`, `allocUnsafeSlow`, `byteLength`, `compare`, `concat`,
`copyBytesFrom`, `isBuffer`, `isEncoding`, `of`) plus `poolSize`, the
ninety-six own names of `Buffer.prototype` — including the variable-width
`readUIntLE` / `readIntLE` / `writeUIntLE` / `writeIntLE` family and the
deprecated `*Slice` / `*Write` pairs, which are the *same function objects*
Node publishes — and `SlowBuffer`, a plain function whose prototype chain is
rewired to `Uint8Array`, which is why `SlowBuffer.from("ab")` is `0000`.

| Concern | Owner |
|---|---|
| The seven codecs | `buffer.encode` / `buffer.decode` in Rust. UTF-8 has to run the other way round than it looks: the prelude's `TextEncoder` is built on `Buffer.from`, so calling it from here would recurse, and the Rust side is the decoder that writes U+FFFD for a lone surrogate. |
| Widths, byte order, floats, BigInt | `DataView`, which is the engine's and exact. What is *not* delegated is the judgement around it — which of two bad arguments is named, and in which order — because that is the module's contract. |
| Search | `buffer.indexOf` over a slice comparison, with both buffers packed into one payload and the seam declared in `spans`: one `Uint8Array.set` per side rather than a base64 round trip. |
| `compare` | `Ord for [u8]`, which is lexicographic with the shorter prefix first — Node's memcmp-with-length, spelled in `std`. |
| `byteLength`, `isAscii`, `isUtf8` | `buffer.byteLength`, `u8::is_ascii` and `str::from_utf8`, without materialising bytes a `toString` would. |

`fixtures/buffer_probe.mjs` runs verbatim here and under Node v24.16.0, and
`tests/node_buffer.rs` compares all 2,243 recorded leaves across twelve
groups. Eight rules are whitelisted, each with a cause: a four-gigabyte
`Buffer.alloc`, the `Blob` / `File` re-exports (QuickJS ships neither),
`allocUnsafe`'s uninitialized memory, and four throws whose *prose* is the
engine's. The test's module docs list them.

Three measured rules that the probe is the only record of, because they are
what a hand-written implementation gets wrong:

- **`write` and `fill` shift their arguments, and only when it helps.** A
  string in the `offset` position is the *encoding*; `write(string)` is
  exactly `utf8Write(string, 0, length)` and reads no encoding at all, which
  is why `write("hi", 0, "utf8", "nope")` returns `2`; and only a string
  *value* makes `fill` shift, so `fill(7, "utf8")` is an offset type error.
- **An `ERR_OUT_OF_RANGE` separates the received value and not the bound**,
  so a single message can hold both spellings: `Buffer.alloc(2 ** 53)` is
  `>= 0 && <= 9007199254740991. Received 9_007_199_254_740_992`.
- **`subarray` must not go through the species constructor.** `BufferBase`'s
  constructor is `(value, encodingOrOffset, length)`, so the engine's
  `subarray` asks for `new BufferBase(sharedArrayBuffer, 0, 1)`, `sourceOf`
  answers a one-byte `Uint8Array` *view*, and `super(view)` then copies it.
  The result has the right prototype and a plausible offset, and is
  detached. The view is built by hand instead, and `slice` is `subarray`, as
  it is in Node.

### `node:os`

`homedir()`, `tmpdir()`, `platform()`, `arch()`, `type()`, `release()`,
`hostname()`, `endianness()`, `EOL`.

The module object is Rust-owned (`src/runtime/builtins/os.rs`); the ops
themselves (`os.homedir`, `os.tmpdir`, `os.platform`, `os.arch`, `os.type`,
`os.eol`, `os.release`, `os.hostname`) are unchanged and keep their
capability gates — `homedir` / `hostname` / `release` are `Capability::Env`,
the rest are ungated. `EOL` is read through `os.eol` at install time so the
property and the call are one value, as they are in Node.
`os.cpus()` and `os.totalmem()` are still refused by name: the host has no
reason to expose machine topology.

### `node:constants`

The `O_*` open flags, the `SIGHUP` family and the `S_IF*` mode bits — pure
data, so the data is in Rust (`src/runtime/builtins/constants.rs`) and
reaches JavaScript as one `constants.table` op that the install script turns
into properties. The values are POSIX, which is the assumption the
prelude's table made; the difference is that they are now in the place that
owns them, and `tests/node_builtins.rs` asserts the published key set, so a
name cannot disappear quietly.

Still here because `graceful-fs` — which `proper-lockfile` requires, which
`@llmgates_api/pi-llmgates-provider` requires — opens its lstat through
`fs.openSync(path, constants.O_RDONLY | constants.O_SYMLINK)`.

### `node:net` (and `net`)

`isIP` / `isIPv4` / `isIPv6` and `BlockList` — address classification and the
set an extension was told to refuse. The module is Rust-owned
(`src/runtime/builtins/net.rs`); the prelude's ~320 lines are gone.

Almost none of the new code is address arithmetic, because that is not the
part that was wrong. `std::net` owns it:

| Concern | Owner |
|---|---|
| Accept / reject a literal | `Ipv4Addr::from_str` / `Ipv6Addr::from_str`. Measured against Node v24.16.0 over 28 boundary spellings with zero disagreement, including the two a hand-rolled parser usually gets wrong: a leading-zero octal spelling (`01.2.3.4` is rejected, as on Node) and a dotted quad that would make a ninth group. An empty `%` zone, an over-long group and a bare `:::` are likewise refused in lockstep. |
| Range comparison | `Ord` on `IpAddr`. A rule's `start` / `end` compare directly, so `start ≤ end` is the standard library's answer. |
| Prefix containment | `ipnet` (2.12.2, already in `Cargo.lock` via `reqwest` → `hyper-util`, promoted to a direct dependency — zero new packages). `Ipv4Net::contains` is `network() <= addr <= broadcast()`, which is the same predicate as "the first `prefix_len` bits agree" without the hand-rolled byte masking. |
| Text rendering | `Display` (RFC 5952) plus four lines, see below. |

`Display` and Node disagree in exactly one place, and it is worth the
sentence because it is not a general rule: for a v4-*compatible* address Node
prints the dotted form, `std` prints hex. Fitted over 708 Node renderings
(every zero-run length × every offset, plus 600 pseudo-random addresses), the
rule is narrow — **the dotted form is used only when the longest zero run is
the first six groups**. So `::102:304` renders as `::1.2.3.4`, while `::1`
(seven zero groups), `::` and `::2` (eight) stay compressed. Implementing the
general "v4-compatible if the first six groups are zero" rule would be wrong
on two thirds of the cases.

So the Rust that is genuinely this module's is the *contract*, not the
arithmetic: the validation order, the error text, the IPv4-mapped fallback
and the `rules` / `toJSON` / `fromJSON` text form.

**The validation order is a contract, and it is not the obvious one.** Each
method was measured by handing it two simultaneously invalid arguments and
recording which one it names:

```text
addAddress  address-type → family-type → family-value → address-parse
addRange    start-type   → family-type → family-value → start-parse
            → end-type → end-parse → start ≤ end
addSubnet   network-type → family-type → family-value → network-parse
            → prefix-type → prefix-integer → prefix-range
check       address-type → family-type   (and then never throws)
```

Two of those are counter-intuitive, and the prelude had both backwards:
the *address* is type-checked before the *family*, and `addSubnet` parses
the network **before** it looks at the prefix — so `addSubnet("bogus", "24")`
is `ERR_INVALID_ADDRESS`, not `ERR_INVALID_ARG_TYPE`. Only a differential
finds this: an extension that passes a computed prefix and a computed
network gets the wrong error and cannot tell which of its two expressions is
bad. `check` is the exception that proves the rule — it validates the two
argument types and then returns `false` for an unknown family or an
unparseable address rather than throwing, exactly as Node does.

The prelude also never checked that `family` was a *string*, and its
`invalidArgType` prose was wrong too: it carried an extra `type ` prefix, and
it substituted an `util.inspect` dump where Node names the constructor
(`Received an instance of Object` vs `Received type Object { … }`). Since
these errors are the module's
observable contract, the prelude's `util.inspect` string-quoting rule was
corrected at the same time — Node picks the first of `'`, `"`, `` ` `` the
string does not contain, in that order, so `inspect("a'b")` is `"a'b"` and
`inspect("a'b\"c")` is `` `a'b"c` ``. `tests/node_builtins.rs` pins it.

**The IPv4-mapped fallback is bidirectional, and the prelude had it
one-way.** A v4 rule answers a `::ffff:10.0.0.1` query, and an IPv6 rule
written `::ffff:10.0.0.0/120` answers a `10.0.0.1` query with the prefix
rebased by 96 (`/24`). Only the `::ffff:0:0/96` prefix counts as mapped:
`64:ff9b::/96` (NAT64) and `::10.0.0.1` (v4-*compatible*) are distinct
families to Node and are not remapped.

`isIP` / `isIPv4` / `isIPv6` are one `net.isIP` op resolved at install time,
so the three functions are the same parse. `BlockList`'s state is held in
Rust behind the `net.addRule` / `net.check` / `net.rulesText` /
`net.fromJSON` ops; all five are ungated pure functions — a block list is a
value, not a privileged operation. The rquickjs `Class` route was evaluated
and rejected: `JsClass` requires an `unsafe trait JsLifetime` implementation, and
`pi-extensions` is `#![forbid(unsafe_code)]` (the derive would also have
added `rquickjs-macro` to the lockfile). The `__pi_node_call` op table is
the pattern `string_decoder` already established, so the choice is
consistency rather than a workaround.

`rules` reads back the network **unmasked**, because Node prints it as it was
given: `addSubnet("172.16.5.5", 12)` reads back as `172.16.5.5/12`, not
`172.16.0.0/12`.

`tests/node_net.rs` replays `fixtures/net_probe.mjs` — which runs verbatim
here and under Node — against `fixtures/net_node.json` (Node v24.16.0, 372
rows over seven groups plus the published shape).

**A Node crash, not reproduced.** `SocketAddressBlockListWrap::AddSubnet`
reaches a V8 `CHECK` (`args[1]->IsInt32()`) for any prefix that is a
JavaScript integer but not an int32 Smi, so `addSubnet("1.2.3.0", -0)`,
`addSubnet("1.2.3.0", 1e2)` and `addSubnet("1.2.3.0", 1n)` abort the Node
process rather than throwing. The probe cannot record them; this host accepts
the integer-valued prefix, and the divergence is asserted by name in
`an_integer_valued_prefix_that_node_would_crash_on_is_accepted_here`.

#### The socket half

`Socket`, `Server`, `SocketAddress`, `createServer`, `connect` and
`createConnection` are the other half of the same module, and they are the
part that moves bytes. The class bodies are `runtime/net-module.js`; the
socket itself is [`src/net_tcp.rs`](../../src/net_tcp.rs). `Socket` is a
`node:stream` `Duplex` subclass rather than a re-implementation of one, so
`pipe()`, `for await`, `read()` and the backpressure accounting are
inherited rather than rebuilt.

Six host imports, and the split between them is the design:

| Import | What it owns |
|---|---|
| `host_net_connect(options, onEvent)` | Outbound. Returns `(handle, receiver)` immediately and dials on its own thread. |
| `host_net_listen(options, onEvent)` | Bind and start accepting. Returns `(serverId, port)`. |
| `host_net_socket(handle, op, arg)` | Everything a connected socket does on request: `write`, `end`, `pause`, `resume`, `setNoDelay`, `setKeepAlive`, `setTypeOfService`, `setTimeout`, `destroy`. |
| `host_net_info(handle)` | The synchronous getter backing `readyState`, `pending`, `bytesRead`, `localAddress` and the rest. |
| `host_net_server(id, op)` | `address` / `connections` / `close` for a listener. |
| `host_net_attach(handle, onEvent)` | Hands an **accepted** connection's buffered events to the `Function` that now belongs to its `Socket`. |

**Why `connect` returns before it connects.** Node's `connect` hands back a
`Socket` that is still *opening*, and that is not a detail of timing: it is
what every synchronous getter on the result reports. Measured on node
v24.16.0, straight after `net.connect(...)` the socket has `readyState ===
"opening"`, `pending === true`, and no local or remote address; all three
change when the `connect` event arrives. The same call would also put
`getaddrinfo` and the `SYN` on the engine's own thread, so a name that takes
a second to resolve would stall every other extension in the process for
that second. So the handle comes back at once, `OPENING` and pending, and
the `Connected` or `Error` that settles it arrives as an event like every
other.

**Why an accepted connection needs its own channel.** The two connections
are built in opposite orders. An outbound socket's dispatcher exists before
the socket does, because `host_net_connect` is already holding the
`Function`. An accepted one is the other way round — the `Socket` is built
in JavaScript *after* the `Accepted` event — so its events cannot ride the
listener's channel: the listener would deliver them to a `Server` that has
no case for them, and the socket would never see the byte it was handed.
The channel is therefore created with the connection and *buffered* until
`host_net_attach` claims it, which is what preserves the order the
transport saw rather than the order JavaScript happened to be ready in.

**The `errno` is negated on purpose.** Node does not report the number the C
library sets; it reports what `uv_translate_sys_error` produced, and that
function returns the negation so a failure can never be confused with a
success the caller ignored. Measured on node v24.16.0, a refused connection
to loopback port 1 reports `errno === -61` where the raw `os error 61` is
what `std` hands back. An extension that writes `if (err.errno < 0)` is
checking precisely that this is a failure.

**A pipe's `syscall` is `listen`, not `bind`.** This is the one place the
two address families genuinely disagree, and node is not generalising from
the TCP case. Measured on node v24.16.0, `listen("/taken")` reports
`syscall === "listen"` while `listen(0, "127.0.0.1")` on a taken port
reports `syscall === "bind"`. Both messages still end in the address, so a
handler matching on `code` is unaffected. A pipe's message also has no
`:0` on the end and carries the system's own description of the errno
instead: `listen EADDRINUSE: address already in use /tmp/taken`.

`tests/net_tcp.rs` replays `fixtures/net_tcp_probe.mjs` — which runs
verbatim here and under Node — against `fixtures/net_tcp_node.json` (node
v24.16.0). Every case is loopback: each connection is to a port this same
run just bound, and the one refusal is to port `1`. A differential that
needed the internet would be one nobody runs.

### `node:dns` (and `node:dns/promises`)

`lookup` is `getaddrinfo(3)` — the same system resolver `node:net`'s dial
already uses (`net_tcp::dial`), reached through one host op over
`ToSocketAddrs`. No DNS client, no resolver crate, no packet encoder: the
crate question the host asks everywhere ("is there a crate, and is it
reachable at build time") answers *yes, the standard library* here, so the
only new dependency is none.

`lookup(hostname[, options])` resolves a name to every address the system
resolver returns, deduplicated, family-filtered by `options.family` (0 = any,
4 or 6 to pin one). `options.all` picks the shape: `true` gives
`[{ address, family }, …]`, false gives the first as `{ address, family }`.
An IP literal never reaches a resolver — `lookup("127.0.0.1")` answers from
the parse. A name that does not resolve rejects with Node's
`getaddrinfo ENOTFOUND <name>`, `code: "ENOTFOUND"`.

The two spellings differ the way Node's do: `node:dns` is callback-style and
carries the three `hints` flags (`ADDRCONFIG` = 1024, `ALL` = 256,
`V4MAPPED` = 2048) and a `promises` property; `node:dns/promises` is the same
surface promise-style, minus those four names. The 24 `getaddrinfo` error
codes (`NODATA` / `NOTFOUND` / `SERVFAIL` / …) are published with the values
Node v24.16.0 carries, on both modules.

**The record-query half is a named failure, not a guess.** `resolve4`,
`resolve6`, `resolveMx`, `resolveTxt`, `resolveSrv`, `resolveSoa`,
`resolveCname`, `resolveNs`, `resolvePtr`, `resolveNaptr`, `resolveCaa`,
`resolveTlsa`, `resolveAny`, `reverse`, `lookupService`, `getServers`,
`setServers` and the `Resolver` class are published so the import shape
matches, and each throws a message naming the missing backend. Those are DNS
wire queries (`A` / `MX` / `TXT` / `SOA`), which need a DNS client the offline
registry does not carry; answering one with a `getaddrinfo` result would be a
plausible-shaped lie — the same reasoning that keeps the missing `node:crypto`
half refused rather than faked.

Two recorded divergences. `lookup`'s callback form runs the callback on the
microtask queue rather than synchronously, so a synchronous caller sees
Node's ordering. And `setDefaultResultOrder` records the order a caller reads
back through `getDefaultResultOrder` but cannot reorder the system resolver,
which does not reorder — `verbatim` is the only order it can honour.

The consumer that pulled this module in is `pi-web-access`, which calls
`lookup` with `{ all: true }` to run its SSRF check against every address a
hostname resolves to.

### `node:string_decoder` (and `string_decoder`)

`StringDecoder` — incremental decoding of a byte stream into text, which is
not the same thing as decoding each chunk on its own. The whole state machine
is in Rust (`src/runtime/builtins/string_decoder.rs`): the hold-back rule,
the decoders, the encoding table and the `end()` flush all cross the bridge
once per `write` and come back as four small numbers.

| Node API | Bridge op | Notes |
|---|---|---|
| `new StringDecoder([encoding])` | `string_decoder.encodings` (install time) | The encoding table is data in Rust, so an accepted alias is decided in one place. `iso-8859-1`, `latin-1`, `utf16`, `utf-16`, `unicode` and a name with a trailing space all throw `TypeError` `ERR_UNKNOWN_ENCODING`, as they do on Node. `base64url` is accepted, as it is on Node — the shim refused it. |
| `write(buf)` | `string_decoder.write` | **A string argument is returned verbatim** and does not touch the decoder's state, exactly as Node's `write` does (`if (typeof buf === 'string') return buf;`). It is not UTF-8 encoded first. Anything else must be a `Buffer` / `TypedArray` / `DataView` or it throws `TypeError` `ERR_INVALID_ARG_TYPE`. |
| `end([buf])` | `string_decoder.end` | Only `undefined` means "no argument", so `end(null)` throws the same `ERR_INVALID_ARG_TYPE` `write(null)` does. `end("a string")` returns the string and flushes. |
| `text(buf, offset)` | `string_decoder.reset` + `string_decoder.write` | A **method** in Node, under its own "undocumented legacy stuff" heading: it drops the pending character and re-reads `buf` from `offset`. The shim had a getter answering `undefined`, so `typeof decoder.text` was `"undefined"` and a caller that used it got a `TypeError`. |
| `lastNeed` / `lastTotal` / `lastChar` | — | Served from the cached state, so reading them costs no bridge call. |

Three encodings carry state, for three different reasons:

- **UTF-8** holds the start of a character the buffer cut in half. Which
  trailing bytes are held is a function of the last non-continuation byte,
  and Node does *not* apply a strict validator's second-byte range: measured
  over all 128 lead bytes, `0xC0`–`0xF7` are held (`0xC0`/`0xC1` are never
  valid leads and `0xF5`–`0xF7` are past U+10FFFF, and both are held
  anyway) while `0x80`–`0xBF` and `0xF8`–`0xFF` are not. Refusing to hold the
  three out-of-range leads would change `lastNeed` / `lastTotal`.
- **UTF-16LE** holds the low half of a code unit, and `end()` **drops** the
  orphan byte rather than replacing it — measured, and the one place it
  disagrees with UTF-8.
- **`base64` / `base64url`** hold a *whole partial group*: they render in
  3-byte groups, so `write([1,2,3,4])` answers `"AQID"`, reports
  `lastNeed === 2`, and `end()` answers `"BA=="`. `base64url` is unpadded.
  A per-`write` renderer gets this wrong, and nothing else in the module
  would notice. `hex` renders a byte at a time and never holds.

`lastChar` is a four-byte window, not a mirror of the pending bytes, and it
is written **positionally and partially**: the bytes of the character in
progress go in at their offsets, only as many as that `write` supplied, and
nothing is cleared when the character completes. Measured, a UTF-8 decoder
fed `0xF0` then `0x9F 0x98 0x8D` reports `[240, 159, 152, 141]` afterwards
and keeps reporting it through `end()` and any later ASCII; a UTF-16LE
decoder that has just completed `AB` and is handed `0x44` reports
`[0x44, 0x42, 0, 0]`, because offset 1 still holds the `0x42`.

`node:string_decoder` is CommonJS upstream, so its ESM `default` export is
`module.exports` — `{ StringDecoder }`, not the class — and it is
**non-enumerable**, so the generated ESM facade does not republish it as a
named export.

**Recorded divergence.** `lastChar` on a `base64` / `base64url` decoder is a
C++ buffer artifact whose contents depend on how the same bytes were split
across `write` calls, not only on the bytes: writing `1..=6` in one call
leaves the window `0,0,0,0`, while writing `4` then `2` leaves it
`4,5,6,0`. The accessor is under an "Everything below this line is
undocumented legacy stuff" heading in Node's own `lib/string_decoder.js` and
has no documented meaning, and the documented surface is identical in both
cases. This host reports the pending group, which is what Node reports for a
single write of any length. `tests/node_string_decoder.rs` carries this as
its one accepted divergence, with a predicate narrow enough that a wrong
`lastChar` for a single-write row is still a failure.

Everything else is differential: `tests/fixtures/sd_probe.mjs` runs verbatim
in the host and in `node`, and `tests/node_string_decoder.rs` compares the
two against a baseline recorded from Node v24.16.0 — the 128-entry hold
table, 56 chunked round-trips, the truncation and invalid-sequence cases,
150 group-encoding rows, the sticky window, the string passthrough, the
`end()` argument shapes and the `text()` method.

### `node:crypto`

The module object, the whole argument contract and the algorithm table are
Rust-owned (`src/runtime/builtins/crypto.rs`, 679 lines); the ops behind
them are the same `host_node_call` family every other builtin uses. Four
ops were added for the parts JavaScript cannot do:

| op | job |
|---|---|
| `crypto.params` | read once at boot: the two algorithm name lists (`getHashes()` and the narrower WebCrypto one) and the two integer bounds Node's validators need |
| `crypto.randomBytes` | entropy from `getrandom` (`/dev/urandom`; no fallback PRNG on purpose) |
| `crypto.randomInt` | Node's rejection sampler over 48 bits (`RAND_MAX = 2^48-1`), not an `Int32` |
| `crypto.randomUUID` | 16 bytes, RFC 4122 version/variant bits fixed in Rust, canonical text rendered in Rust |
| `crypto.digest` / `crypto.hmac` | one-shot digest / RFC 2104 MAC |
| `crypto.sign` / `crypto.verify` | RSA PKCS#1 v1.5 sign / verify over a digest (`crate::signing`) |
| `crypto.cipher` | AES-128/192/256 in CBC, CTR and GCM (`crate::cipher`), one pure function of the whole buffered input so the streaming shim can recompute-and-slice |

Published surface: `randomBytes`, `randomInt`, `randomUUID`,
`getRandomValues`, `createHash`, `createHmac`, `getHashes`, `subtle`,
`webcrypto` (and `webcrypto === crypto`), plus the cipher and signing
families: `Cipheriv`, `Decipheriv`, `createCipheriv`, `createDecipheriv`,
`getCiphers`, `Sign`, `Verify`, `createSign`, `createVerify`, `sign`,
`verify`.

- `createHash(algorithm)` accepts every name in `crypto.getHashes()` —
  MD5, SHA-1 and the sha2 family (`md5`, `sha1`, `sha224`, `sha256`,
  `sha384`, `sha512`, plus the `sha-256` / `SHA-256` spellings).
  `update(data[, encoding])` chains; `digest([encoding])` returns a
  `Buffer` by default, a string for `hex` / `base64` / …. An unknown name
  fails at *construction*, with Node's `Error: Digest method not
  supported` (no `code`) — not at `digest()`.
- `createHmac(algorithm, key[, {encoding}])` has the same `update` /
  `digest` shape (LUM-1181). `key` is a string (UTF-8 unless
  `options.encoding` says otherwise) or any `BufferSource`; RFC 2104 is
  applied in Rust over the same primitives, so keys longer than the block
  are hashed first. Node's error for an unknown name here is different
  from `createHash`'s: `TypeError` with `ERR_CRYPTO_INVALID_DIGEST`.
- `getHashes()` is generated from the Rust algorithm table
  (`crate::digest::NAMES`), so it cannot advertise something the host
  cannot compute — a test asserts the two lists are the same set.
- `getRandomValues(typedArray)` fills in place and rejects with a real
  `DOMException`: `TypeMismatchError` (code 17) for float / `DataView`
  views, `QuotaExceededError` (code 22) past the 65,536-byte per-call
  quota. `instanceof DOMException` holds because the engine provides the
  class (quickjs-ng installs it with `atob`); the `Error` branch is a
  fallback for an engine without it.
- `randomBytes(size)` follows Node's `assertSize` exactly: the argument
  must be of type number, not `NaN`, in `0..=2147483647`, and is then
  truncated toward zero — so `randomBytes("5")`, `randomBytes(-1)` and
  `randomBytes(NaN)` all throw `ERR_INVALID_ARG_TYPE` /
  `ERR_OUT_OF_RANGE` instead of being coerced.
- `subtle.digest(name | {name}, data)` resolves to an `ArrayBuffer`;
  argument validation runs before the algorithm check, as in Node. Its
  algorithm registry is `sha-1` / `sha-256` / `sha-384` / `sha-512` only,
  hyphen required — see above.
- The finalized-object rule is Node's, and the two classes differ:
  `Hash.digest()` twice throws `ERR_CRYPTO_HASH_FINALIZED`
  ("Digest already called") where `Hmac.digest()` twice answers an empty
  digest. `update` after finalization throws for both.

`getHashes()` publishes exactly `crate::digest::NAMES`: `md5`, `sha1`,
`sha224`, `sha256`, `sha384`, `sha512`. Every one of them computes — the
list is generated from the backend table, not maintained beside it.

**`subtle`'s registry is neither the same set nor the same spelling.** It
is narrower (`md5` and `sha224` are refused with `NotSupportedError:
Unrecognized algorithm name`, though `createHash` accepts both) and it
*requires* the hyphen: `subtle.digest("sha-256", …)` and `"SHA-256"` work
while `subtle.digest("sha256", …)` is a rejection, the opposite of
`createHash`. `crate::digest::WEBCRYPTO_NAMES` carries that second list,
and the differential asserts it is a strict subset of the first — the host
answered both of those rejections before, which is a compatibility bug in
the direction that matters.

- The cipher surface is the AES modes the host implements: `createCipheriv` /
  `createDecipheriv` over `aes-128-cbc`, `aes-192-cbc`, `aes-256-cbc`, the
  same three `ctr`, and the same three `gcm` — `getCiphers()` returns exactly
  those nine names. `update` / `final` stream, but the op underneath is a
  pure function of the *whole* buffered input, so the shim recomputes and
  emits the delta; a partial prefix is always a prefix of the final answer.
  GCM's tag is a separate `getAuthTag()` / `setAuthTag()`; a tag that does
  not verify is refused at `final()`. The refusal codes are Node's, measured
  not guessed: bad key length is a `RangeError`, bad IV a `TypeError`, a
  wrong GCM tag is `ERR_CRYPTO_INVALID_AUTH_TAG`, and CBC's padding failures
  carry the OpenSSL strings (`ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH` /
  `ERR_OSSL_BAD_DECRYPT`).
- The signing surface is RSA PKCS#1 v1.5: `createSign` / `createVerify`
  (`update` then `sign` / `verify`, both key and signature accepted as PEM or
  a `KeyObject`-shaped `{key}`) and the one-shot `sign` / `verify`. The
  digest names come from `crate::digest`; an unknown one is a `TypeError`
  with `ERR_CRYPTO_INVALID_DIGEST`, matching `createHmac` rather than
  `createHash`.

The remaining gap is the key-object / curve / X.509 families and the
`subtle` operations that need that key-object model (`importKey`, `sign`,
`encrypt`, …) — HMAC is reachable through `createHmac`, not through
`subtle`. The AES ciphers and RSA PKCS#1 v1.5 signing have *left* this list;
they are bridged now, on the `aes` / `cbc` / `ctr` / `aes-gcm` and `rsa`
crates.

The differential is real, not a paraphrase: `tests/fixtures/crypto_probe.mjs`
runs verbatim in the host and under Node v24.16.0, and
`tests/node_crypto.rs` compares the host's live probe output against
`tests/fixtures/crypto_node.json`. Every rule above was written because the
recording disagreed with the prelude, and the accepted divergences are a
handful of named predicates, not a blanket allowlist.

One of those predicates was *removed* rather than added, and the way it was
removed is the point. MD5 was refused on the stated grounds that "there is
no MD5 crate in the offline registry". That was false: `md-5` resolves from
the local cache, and every crate it needs (`digest`, `crypto-common`,
`block-buffer`, `generic-array`, `typenum`) was already in `Cargo.lock`
through `sha1`/`sha2`, so it added one package. The divergence row had been
sitting next to real boundaries and reading like one. The lesson is now the
module's stated rule: before writing a primitive, the question is not "can
I write this" but "is there a crate, and is it reachable at build time" —
and the second half has to be *tested*, not inferred from what the lockfile
happened to list. `tests/web_globals.rs` keeps the
RFC 4231 / RFC 2202 vectors and the PKCE case end to end.

### `node:zlib`

The module object and the whole validation layer are Rust-owned
(`src/runtime/builtins/zlib.rs`); the ops behind them are unchanged. One
`zlib.params` op, read once at boot, hands the install script the level and
CRC bounds, the `options.params` id set, and the entire `constants` table.

The whole compression surface the repo uses is bridged. zstd comes from the
`zstd = 0.13` crate (it also compresses `pi-session`'s payload column); the
gzip/deflate family (LUM-1131) is `flate2` — the `miniz_oxide` DEFLATE core,
the implementation Firefox ships — plus `crc32fast` for the gzip trailer and
`zlib.crc32`, behind Node's container staging and error codes in
`crates/pi-extensions/src/deflate.rs`. The staging is local on purpose: Node
reports the *first* thing wrong with an input in zlib's order, and an
extension branching on `err.code` sees that order. Nothing is faked: the
invariants are checked against Python `zlib` fixtures in
`tests/zlib_deflate.rs`.

| Node API | Bridge op | Notes |
|---|---|---|
| `zstdCompressSync(data[, options])` | `zlib.zstdCompress` | `data` may be a string (utf8), `Buffer`, typed array or `ArrayBuffer`; returns a `Buffer`. The level comes from `options.params[constants.ZSTD_c_compressionLevel]` and **only** from there — `options.level` is ignored, which is what Node does and what the prelude got wrong. The default is zstd's 3. |
| `zstdDecompressSync(data)` | `zlib.zstdDecompress` | Returns a `Buffer`. A non-zstd input throws an `Error` whose `code` is Node's `ZSTD_error_*` name (`ZSTD_error_prefix_unknown` for a frame with an unknown descriptor) instead of taking the host down. |
| `deflateSync(data[, options])` | `zlib.deflate` | zlib container (RFC 1950: 2-byte header + DEFLATE + Adler-32). The header's `FLEVEL` byte reflects the level as zlib writes it (`0x01` for 0-1, `0x9C` for the default, `0xDA` for 9); the compressed body is `miniz_oxide`'s, so it decodes to the same bytes with any zlib but is not bit-identical to zlib's own output. |
| `inflateSync(data)` | `zlib.inflate` | Accepts stored, fixed-Huffman and dynamic-Huffman blocks, concatenated members and `Z_SYNC_FLUSH` padding. A preset-dictionary header (`FDICT`) throws `Z_STREAM_ERROR`. |
| `deflateRawSync(data[, options])` | `zlib.deflateRaw` | Raw DEFLATE, no header/trailer. |
| `inflateRawSync(data)` | `zlib.inflateRaw` | Raw DEFLATE. |
| `gzipSync(data[, options])` | `zlib.gzip` | gzip container (RFC 1952). The header is reproducible: `MTIME = 0`, `OS = 0xFF`, no name/comment fields, and `XFL` is zlib's (`4` for levels 0-1, `0` for the default, `2` for 9). |
| `gunzipSync(data)` | `zlib.gunzip` | Tolerates `FEXTRA` / `FNAME` / `FCOMMENT` / `FHCRC` (it skips and verifies them), then checks the CRC-32 and `ISIZE` trailer — this is what `doom-overlay/wad-finder.ts` calls. |
| `crc32(data[, value])` | `zlib.crc32` | CRC-32/ISO-HDLC. Returns an unsigned 32-bit integer (`crc32("") === 0`, `crc32("123456789") === 3421780262`); the second argument continues a previous checksum, so `crc32(b, crc32(a)) === crc32(a ++ b)`. `crc32fast` backs both this and the gzip trailer. |
| `constants.ZSTD_c_compressionLevel` | — | `100`, the `zstd.h` parameter id `openai-codex-responses.ts` passes through. |
| `constants` (all 106 names) | `zlib.params` (boot only) | 44 zlib names as a Rust table — `flate2` implements DEFLATE but does not re-export zlib's C `Z_*` set as a Rust enum — and **62 zstd names read off the `zstd-sys` enums** that `zstd::zstd_safe::zstd_sys` re-exports (`ZSTD_cParameter`, `ZSTD_dParameter`, `ZSTD_strategy`, `ZSTD_EndDirective`, `ZSTD_ErrorCode`). `ZSTD_CLEVEL_DEFAULT` is the one Node name absent: it is not a zstd constant but a value Node computes, and the host reaches the same 3 through `zstd::DEFAULT_COMPRESSION_LEVEL`. |
| `options.level` (gzip/deflate) | — | Measured, and not the obvious rule: the value must be of *type* number (`"3"` is a `TypeError`, and so is `null` — only `undefined` means "absent"), must be finite, and the **raw** value must be in `-1..=9` (`-1.5` is out of range even though truncating it would give the in-range `-1`). `NaN` is accepted and means zlib's default. Anything else truncates **toward zero**, so `-0.5` compresses as level 0. |

**The byte argument is a gate, not a `Buffer.from` call.** Node accepts a
string (read as UTF-8), a `Buffer`, any `TypedArray`, a `DataView` or an
`ArrayBuffer` — and nothing else. A plain `Array` is *not* accepted even
though `Buffer.from` takes one, which is the hole the prelude fell through:
`zlib.deflateSync([1, 2, 3])` threw nothing here and is an
`ERR_INVALID_ARG_TYPE` on Node. `crc32` names its argument `data` and omits
`ArrayBuffer` from the message; everything else names it `buffer`.

**`options.params` is validated per key.** Every value must be a number or a
boolean (a string, an object, an array, a bigint, `null` and `undefined` are
all `TypeError`s; `NaN` and an infinity are accepted and mean the default
frame), and an id outside zstd's parameter set is
`RangeError` / `ERR_ZSTD_INVALID_PARAM`. This backend is level-only: it
honours `ZSTD_c_compressionLevel` and accepts the rest without applying them.
A frame produced that way is still a valid, decompressible zstd frame — the
parameters left alone change its window declaration and ratio, not whether
anything can read it — so refusing the call would be the worse divergence.

**`crc32`'s seed is validated in Node's order** — type, then integer, then
range — which is observable: `-1` is an integer and therefore a *range* error,
while `1.5` is in range and therefore an *integer* error. The prelude did
`Number(value) >>> 0` and accepted all of them.

**Error staging matches zlib's.** A stream that has not started is a
`Z_BUF_ERROR` "unexpected end of file"; a stream that starts and is *not* what
it claims is a `Z_DATA_ERROR` "incorrect header check" / "unknown compression
method". The magic is read before the rest of the length is known, so
`gunzipSync(Buffer.from("hello"))` is `Z_DATA_ERROR` even though five bytes is
fewer than a gzip header, and the zlib container's header checksum is checked
*before* the compression method (`00 00` is "unknown compression method",
`de ad` is "incorrect header check"). `err.code` is what an extension branches
on, so this staging is the module's contract rather than its prose.

**`ZSTD_getErrorName()` → `ZSTD_error_*` is derived, not written.** The
`zstd` crate surfaces a failure as an `io::Error` whose message is the
library's error prose and discards the numeric code, so the direction has to
go through the prose. `zlib::zstd_error_code` builds its table by asking the
library what each `ZSTD_ErrorCode` variant prints (zstd encodes error `N` as
`(0 - N)`, so `get_error_name` will name it) — all 28 codes resolve, where a
hand-written predecessor covered seven and answered `ZSTD_error_GENERIC` for
the rest.

**A Node crash, not reproduced.** `zlib.crc32(data, -0)` reaches a V8 `CHECK`
— `args[1]->IsUint32()` in `node::CRC32` — and aborts the process rather than
throwing. `-0` is an integer, it is in range, and it is what `Math.trunc`
produces for a negative fraction, so a caller chaining CRCs can reach it. The
probe cannot record it; this host answers 0. Same class of defect as
`node:net`'s `addSubnet`, and for the same reason: the C++ layer asserts a
representation the JavaScript layer never checked.

`tests/node_zlib.rs` (8 tests) replays `fixtures/zlib_probe.mjs` — which runs
verbatim here and under Node — against `fixtures/zlib_node.json` (Node
v24.16.0: 234 rows over eight groups plus the published shape), and
`fixtures/zlib_node_constants.json` pins all 106 published constants against
Node's own.

Not provided: the async/callback forms, the eleven streaming classes and their
`create*` constructors, `unzipSync`'s header sniffing, the Brotli family, and
every gzip/deflate option other than `level` (`windowBits`, `memLevel`,
`strategy`, `dictionary`, `finishFlush`). Each of the first three needs the
event-loop integration `docs` records this host as not having; nothing in the
repo calls any of them.

### `node:process` (also the `process` global)

Owned by `src/runtime/builtins/process.rs`. The object is a real
`EventEmitter`: the install script builds
`ProcessPrototype = Object.create(EventEmitter.prototype)` and hangs the
own-key exports off it, so `process instanceof EventEmitter` is `true` and
`'on' in process` is `true` while `on` is *not* an own key — the same shape
Node publishes. `EXPORTS` is the 43 own names below, in Node's own-key
order; boot compares the published key set item by item and fails startup
on any mismatch.

| Group | Names |
|---|---|
| Identity | `version` `versions` `arch` `platform` `release` `config` `pid` `ppid` `execPath` `execArgv` `argv0` `argv` `title` `debugPort` `cwd()` |
| Clocks | `uptime()` `hrtime()` (`hrtime.bigint()`) |
| Counters | `cpuUsage(prev?)` `resourceUsage()` `memoryUsage()` `constrainedMemory()` `availableMemory()` |
| Signals / exit | `kill(pid, signal?)` `exit(code?)` `emitWarning(...)` `nextTick(fn, ...args)` |
| Credentials | `getuid` `geteuid` `getgid` `getegid` `getgroups` |
| Env / flags | `env` (Proxy) `allowedNodeEnvironmentFlags` `features` |
| Streams | `stdout` `stderr` (write-only, fd 1 / fd 2) |
| Module helpers | `getBuiltinModule(name)` `sourceMapsEnabled` `setSourceMapsEnabled(bool)` |
| Named refusals | `abort()` `umask()` `chdir()` |

Ops, all through `host_node_call`: `process.cwd` `process.env` `process.pid`
`process.ppid` `process.platform` `process.arch` `process.kill` `process.exec`
`process.uptime` `process.hrtime` `process.cpuUsage` `process.resourceUsage`
`process.memoryUsage` `process.availableMemory` `process.getuid` /
`geteuid` / `getgid` / `getegid` / `getgroups`. Capability gates:
`process.kill` is `Capability::Exec`; `process.env`, `process.exec` and the
five credential ops are `Capability::Env`; the identity, clock and counter
ops (`cwd` / `platform` / `arch` / `pid` / `ppid` / `uptime` / `hrtime` /
`cpuUsage` / `resourceUsage` / `memoryUsage` / `availableMemory`) are
ungated because they touch no outside world.

Where the numbers come from:

- `memoryUsage().rss` is `sysinfo`'s live resident set (not `getrusage`'s
  `ru_maxrss`, which is a high-water mark); `heapTotal` / `heapUsed` /
  `external` / `arrayBuffers` are QuickJS's own allocator accounting from
  `JS_ComputeMemoryUsage`, published through `Runtime::memory_usage`. That
  accessor is `async` and a host op is synchronous, so a background task
  refreshes an `EngineMemory` snapshot twice a second and the op reads the
  last one; the first read is primed before the prelude runs, so
  `memoryUsage()` is populated from the very first call.
- `cpuUsage` / `resourceUsage` are `getrusage(2)` (`nix::resource`), the same
  source as Node's `uv_getrusage`. `resourceUsage` renames the sixteen
  `rusage` fields rather than recomputing anything; `ru_maxrss` is bytes on
  macOS and KiB on Linux, which the shim normalizes.
- `uptime` / `hrtime` are `CLOCK_MONOTONIC` (`nix::time`), the clock
  `uv_hrtime` uses, so the values are comparable with Node's.

Divergences recorded by `tests/node_process.rs` (the probe runs verbatim
under Node v24.16.0 and is compared leaf by leaf):

| Path | Why it cannot be closed |
|---|---|
| `/credentials/groupsSorted` | `nix 0.29` compiles `getgroups` / `getgrouplist` out on Apple targets; macOS answers with the primary group only |
| `/identity/allowedFlagsHasNoWarnings` | Node's set is built from the real CLI flags; this host has no `NODE_OPTIONS` pipeline, so `allowedNodeEnvironmentFlags` is an empty `Set` |
| `/present/stdin/*` and `/standardStreams/stdinIsUndefined` | `stdin` belongs to the host terminal, and `pi-tui` owns it; `readline` reports the absence by name |

`process.exit()` fires the `exit` listeners, records the request on the host
log, and then throws `ERR_PI_PROCESS_EXIT`: this host is a daemon whose life
is not an extension's to end, so the refusal is named rather than silent.
`abort` / `umask` / `chdir` refuse the same way — `abort` would kill other
sessions' daemon, and the other two would move process-global state under
every other extension.

### `node:child_process`

The six upstream examples that hold a `ChildProcess` handle import this
directly, so the buffered `pi.exec` bridge is not enough: `spawn` returns
an object whose `stdout` / `stderr` emit `data`, whose `close` fires once
the child is reaped, and whose `kill()` terminates it.

| Node API | Bridge op | Notes |
|---|---|---|
| `execSync(command[, options])` | `child_process.runSync` | Shell command (`/bin/sh -c` on unix, `cmd.exe /C` on Windows). Returns a `Buffer`, or a string when `encoding` is set. Throws on a non-zero exit with `status` / `signal` / `stdout` / `stderr` / `pid` / `output` (`truncated-tool.ts` branches on `err.status === 1`). |
| `execFileSync(file[, args][, options])` | `child_process.runSync` | No shell. Same return shape as `execSync`. |
| `spawnSync(command[, args][, options])` | `child_process.runSync` | No shell by default (`{shell: true}` opts in). Never throws: a spawn failure becomes `{error, status: null, signal: null, pid: 0}`, and `output` is `[null, stdout, stderr]`. |
| `exec(command[, options], callback)` | `child_process.runSync` | Runs through the shell; callback is `(error, stdout, stderr)` on the microtask queue. Default encoding `utf8`. |
| `exec(command[, options])` | `child_process.spawn` + `host_child_read` / `host_child_wait` | **Callback-less form.** Returns a `ChildProcess` exactly as `spawn` does, and runs through the shell. `notify.ts:38` calls `execFile("powershell.exe", [...])` with no callback, so this shape is a real corpus requirement, not a hypothetical. |
| `execFile(file[, args][, options], callback)` | `child_process.runSync` | No shell. |
| `execFile(file[, args][, options])` | `child_process.spawn` + `host_child_read` / `host_child_wait` | **Callback-less form**, no shell. Same `ChildProcess` return as above. |
| `promisify(exec)` / `promisify(execFile)` | via `child_process.runSync` | The `util.promisify.custom` symbol is installed on both, so it resolves `{stdout, stderr}` and rejects with `error.stdout` / `error.stderr` — `mac-system-theme.ts` does `const { stdout } = await promisify(exec)(…)`. |
| `spawn(command[, args][, options])` | `child_process.spawn` + `host_child_read` / `host_child_wait` | Returns a `ChildProcess`: `pid`, `killed`, `exitCode`, `signalCode`, `stdin` (a write-only pipe by default, `null` for `"ignore"` / `"inherit"`), `stdout` / `stderr` (`on("data")` / `on("end")` / `setEncoding`), `on("exit")` / `on("close")` / `on("error")`, `kill()`, `ref()` / `unref()`. |
| `fork(modulePath[, args][, options])` | `child_process.spawn` | Runs `modulePath` under `options.execPath` (default `node` from PATH). No IPC channel: `send` throws `ERR_IPC_CHANNEL_CLOSED`, `connected` is `false`, `message` never fires. |

Options: `cwd`, `env` (replaces the environment, like Node), `shell`,
`encoding`, `maxBuffer`, `timeout`, `input`, `stdio`. `stdio` accepts
`"pipe"` / `"ignore"` / `"inherit"` plus the positional array form; a
stream or `"ipc"` entry throws. `detached` is accepted and ignored.

The child is polled by a host task and each pipe drained by its own reader
task, so a command that writes more than a pipe buffer cannot deadlock
(`child_process_honours_cwd_env_and_drains_large_output`).

**The callback-less `exec` / `execFile` forms are streaming, not buffered.**
Node returns a live `ChildProcess` there and the buffered
`(error, stdout, stderr)` result exists only when a callback was passed, so
this shim routes the no-callback form through `child_process.spawn` rather
than `runSync` — `runSync` has no handle to hand back. Two consequences
worth knowing: a non-zero exit arrives as `close` with a non-null `code`
rather than as a throw, and `maxBuffer` has to be counted shim-side on that
path (see below).

`maxBuffer` is read by the `runSync` op, so it applies there directly to the
buffered forms (`exec` / `execFile` with a callback, `execSync` /
`execFileSync` / `spawnSync`). On the streaming forms it is a different
story, and the split is deliberate:

| form | `maxBuffer` | why |
|---|---|---|
| callback-less `exec` / `execFile` | enforced shim-side | Node enforces it here: the child is killed once the buffer fills, `close` reports a signal, and no `error` event fires. A partial prefix is delivered first (60 of 10000 bytes at `maxBuffer: 50`). The default is 1 MiB. |
| `spawn` | **not** enforced | Node does not enforce it on `spawn` either — a 40 KB child with `maxBuffer: 50` runs to completion and emits all 40 KB. This host has no pipe to close the way Node closes it, so a cap here would invent a behaviour Node does not have. |

The signal differs on the enforced path: Node closes the pipe so the child
sees `SIGPIPE`, this host can only send `SIGKILL`, and the delivered value
is the one the host actually sent.

**Rust-owned** (`src/runtime/builtins/child_process.rs` +
`runtime/child_process-module.js`, as of 2026-10-02). The 705-line module block
moved out of the prelude verbatim; the only edits were reading `Buffer` and
`EventEmitter` through `globalThis.__pi_virtual_modules` (a fragment is an
independent `eval`, so prelude lexical bindings are not available to it) and
appending the two registry lines. The Rust side owns the 8-name export list
(`exec`, `execFile`, `execSync`, `execFileSync`, `spawn`, `spawnSync`,
`ChildProcess`, `fork`) and the boot check, while the behaviour underneath is
still the host's `host_child_read` / `host_child_wait`. `fork` stays a named
throw: Node's `fork` needs an IPC channel plus the worker layer, which lands with
`worker_threads`.


### `node:util`

**Rust-owned** (`src/runtime/builtins/util.rs` + `runtime/util-module.js`).
The export list is `Object.keys(require("node:util"))` on Node v24.16.0 —
34 names, compared name for name by `the_export_list_is_nodes` at start-up
and by a unit test, so a name cannot appear or vanish quietly. Six things are
in Rust because they are data or grammars: the 56-name `styleText` palette,
the 43-row `util.types` predicate table, the errno table, Node's VT/OSC
escape pattern (compiled by `regex`), the 31-name signal table behind
`convertProcessSignalToExitCode`, and the whole MIME grammar behind
`MIMEType` / `MIMEParams`. Twelve host ops carry them — ten new, plus the two the escape pattern and
the table reader already had (`util.stripVT`, `util.params`):
(`util.signalExitCode`, `util.errnoException`, `util.hostPortException`,
`util.mimeParse`, `util.mimeParams`, `util.mimeToken`, `util.mimeQuoted`,
`util.mimeEncode`, `util.mimeUnescape`, `util.asciiLower`), all `None` in
`op_capability` — pure computation over the caller's own strings.

The rest is the `runtime/util-module.js` fragment, and the split is not
aesthetic: the bridge is JSON in and JSON out, so anything that has to look
at a *live* value (`Received type number (42)`, a Proxy, a `Map`, a class,
`util.promisify.custom`), return one (`parseArgs` echoes the caller's option
specs inside `values`), or return text JSON cannot hold (`diff` reports lone
surrogates, one UTF-16 unit per entry) has to stay where the value is.
`tests/node_util.rs` runs `fixtures/util_probe.mjs` verbatim here and under
Node and compares 2,871 leaves. Four divergences are accepted, each with a
predicate that fails if the divergence stops being real, and all four are
engine boundaries rather than unfinished work: `isProxy` (a live value cannot
cross the bridge), a settled promise's value (V8 promise hooks), a generator
prototype's `toStringTag` under `showHidden`, and V8's own
`Object.defineProperty` rejection sentence.

The upstream examples import `promisify` (`mac-system-theme.ts`), and the
evals reporters use `stripVTControlCharacters` / `styleText`.

| Node API | Notes |
|---|---|
| `format` / `formatWithOptions` | `%s %d %i %f %j %o %O %c %%`; extra arguments are appended (strings verbatim, everything else inspected). Output matches Node v22 for the cases covered by `node_util_surface_matches_node`. |
| `inspect(value[, options])` | `depth`, `colors`, `showHidden`, `maxArrayLength`, `maxStringLength`, `sorted` (boolean **or comparator** — Node sorts the rendered entries, so a comparator sees `"a: 2"`), `compact`, `breakLength`, `customInspect`; `Map` / `Set` / `Date` / `RegExp` / `Error` (stack) / typed arrays / `ArrayBuffer` (hex dump) / `DataView` / `Buffer` / boxed primitives (`[Number: 7]`) / class instances / `Object.create(null)` / functions with own properties. Own **symbol** keys are listed (`{ [Symbol(k)]: 1 }`), accessor properties render as `[Getter]` / `[Setter]` / `[Getter/Setter]` without being read, and only a value that closes a cycle is numbered (`<ref *N>` / `[Circular *N]`) — two properties pointing at one object print it twice, as Node does. `inspect.custom` and `inspect.defaultOptions` are wired. |
| `promisify(fn)` | Honours `fn[util.promisify.custom]`. |
| `callbackify(fn)` | Honours `fn[util.callbackify.custom]`; callbacks fire on the host microtask queue. |
| `inherits(ctor, superCtor)` | Sets `super_`, the prototype chain and `Object.setPrototypeOf(ctor, superCtor)`. |
| `deprecate(fn, msg[, code])` | Reports the first use through `host_log("warn", …)` (`[CODE] DeprecationWarning: …`). |
| `stripVTControlCharacters(str)` | Node's own VT/OSC pattern. |
| `styleText(format, text[, options])` | Node's `[open, close]` palette, one escape per style, closes reversed. |
| `types` | The full Node 24 predicate set, generated from one Rust table of `Object.prototype.toString` tags. The six boxed-primitive predicates add a JavaScript `instanceof Boolean\|Number\|String\|Symbol\|BigInt` guard, because a tag cannot tell `true` from `Object(true)`. `isProxy` / `isModuleNamespaceObject` / `isCryptoKey` / `isKeyObject` are `false`-only because no such objects exist in this runtime. |
| `isDeepStrictEqual` | Prototype-aware for `Object.create(null)` and class instances, unordered for `Map` / `Set`, `NaN` equal, `0 !== -0`, own enumerable string **and** symbol keys. |
| `debuglog` / `debug` | Enabled by `NODE_DEBUG` (section name or `*`); output goes to `host_log("debug", …)`. |
| `isArray`, `toUSVString`, `_extend` | The three helpers Node 24 still exports. `isArray` is Node's deprecated wrapper around `Array.isArray`. The fifteen names Node dropped (`log`, `isBoolean`, `isBuffer`, `isDate`, `isError`, `isFunction`, `isNull`, `isNullOrUndefined`, `isNumber`, `isObject`, `isPrimitive`, `isRegExp`, `isString`, `isSymbol`, `isUndefined`) are **not** re-added: an extension that imports one now gets a link-time `does not provide an export named …`, which is what Node says. |
| `parseArgs` | Full contract: `strict` / `allowPositionals` / `tokens`, short-option grouping (`-abc`), `--k=v`, `--no-k`, negative-option names, and Node's `Option` name in every error (`--f <value>` names the *declared* short, not a derived one). |
| `parseEnv` | `env-file` parsing with the `NODE_OPTIONS`-style rules and Node's `ERR_INVALID_ARG_VALUE` messages. |
| `diff` | Node's Myers diff, not an LCS: `O(ND)` with a backtrack and a reverse, `actual === expected` short-circuits to `[]`, and lone surrogates survive as lone surrogates. |
| `MIMEType` / `MIMEParams` | The grammar is Rust's; the classes are live `Map` shells that defer their first parse the way Node's do. `type` / `subtype` are ASCII-lowercased (`İ` is not), the parameter list is parsed by `#parse`, and the constructor is where Node throws on a malformed list. |
| `convertProcessSignalToExitCode(signal)` | `128 + number` for a name in the 31-name table; `undefined` for `null` / `undefined`; `ERR_INVALID_ARG_VALUE` listing the names in `os.constants.signals` order otherwise. |
| `getSystemErrorName` / `getSystemErrorMessage` / `getSystemErrorMap` | Read the Rust errno table (`_errnoException` / `_exceptionWithHostPort` build the matching `Error`). |
| `getCallSites([options])` | Parses the caller's own stack; returns `{functionName, scriptId, scriptName, lineNumber, columnNumber, column}`. |
| `aborted` / `transferableAbortSignal` / `transferableAbortController` | Built on the prelude's `AbortController` / `AbortSignal`. `aborted` is async, so a bad argument is a **rejected** promise, not a throw. |
| `setTraceSigInt(fn)` | Accepted and returns `undefined`: the TUI owns SIGINT, so the handler is never installed. |
| `TextEncoder` / `TextDecoder` | `encode` / `encodeInto`; decoding labels `utf-8`, `utf-16le` and `windows-1252` (canonical for `latin1` / `ascii`), BOM stripping. Also installed as globals when the engine lacks them (QuickJS does). |

Not covered: nothing. Every name Node 24.16.0 exports is exported here, and
the export gate fails the build rather than letting a name go missing.
`getCallSite` (singular) is not a Node export and is not provided.

### `node:assert` (and `node:assert/strict`, `assert`, `assert/strict`)

**Rust-owned** (`src/runtime/builtins/assert.rs` + `runtime/assert-module.js`).
The export list is `Object.keys(require("node:assert"))` on Node v24.16.0 —
22 names, plus the 22-name `strict` surface whose loose comparators are the
strict ones **by identity** (`strict.equal === strict.strictEqual`), compared
name for name at start-up and by a unit test.

The split is not "which half is bigger", it is the one bridge rule from the
top of this document: **a live value cannot cross the JSON op**. So

- the **comparators** (`isDeepEqual` / `isDeepStrictEqual` /
  `isPartialStrictEqual`) stay in the JS fragment. They read `Reflect.ownKeys`,
  property descriptors, `Symbol` identity, `-0` vs `0`, sparse-array holes,
  boxed primitives and `Error.cause` cycles — every one of which the bridge
  would have flattened before Rust saw it;
- the **message pipeline** is Rust. `myers_diff` (with its `backtrack`),
  `print_myers_diff`, `print_simple_myers_diff`, `simple_diff`,
  `stacked_diff`, `check_operator` and `readable_operator` take two
  already-inspected strings and return one string, which is exactly the shape
  the bridge is good at. One op carries them, `assert.errDiff`, registered
  `None` in `op_capability` (pure computation over the caller's own strings);
- the **classes** (`AssertionError`, `Assert`, `CallTracker`) stay in the
  fragment because they have to hold the live `actual` / `expected` on the
  error object.

Two rows are engine boundaries rather than unfinished work, and both are
registered as *rules* (not an allowlist) by `ACCEPTED_DIVERGENCES` in
`tests/assert_module.rs`, which also compares the expected path set for
equality — so closing a rule or opening a new divergence turns the gate red:

| Divergence | Why |
|---|---|
| `assert.ok(false)` with no message prints `false == true`, where Node prints `The expression evaluated to a falsy value:\n\n  assert.ok(false)`. | Node extracts the **call-site source**; QuickJS exposes no call-site source. `false == true` is Node's own fallback for the same lookup failure, so this is Node's shape without Node's input, not a different sentence. |
| A deep-equality failure between an `Error` and a plain object prints QuickJS's single `<anonymous>` stack frame, where Node prints four V8 frames with `file:///…:153:6`. | A `stack` is the engine's. The contract (an error prints as `Error: x` followed by its frames) holds on both; synthesising V8's frames would mean inventing line numbers. |

Two `util.inspect` bugs that the assert gate found are fixed, and they were
not assert bugs at all — `console.log` hit them too: consecutive holes in a
sparse array now merge into `<3 empty items>` (Node's `formatArray` →
`formatSpecialArray` two-stage walk), and `Error` inspection now accepts
`instanceof Error`, because `AssertionError` compares two `Error`s by copying
them onto plain objects whose prototype is `Error.prototype` — which
`Object.prototype.toString` calls `[object Object]`, so the old branch
printed `Error {}` where Node prints `[Error: x]`.


### `node:module`

Rust-owned fragment (`src/runtime/builtins/module.rs` + `runtime/module-module.js`,
147 lines, sixth round). No host op is involved — the fragment reads
`globalThis.__pi_virtual_modules` directly. Upstream uses every shape of it:
`doom-overlay/doom-engine.ts:6,64` and `core/extensions/loader.ts:76` read
`createRequire(import.meta.url)`, `chord/src/node/bundle-loader.ts:177` passes a
*path* and then gates package names on `isBuiltin(specifier)` (`:180`, `:206`),
`tui/src/native-module-path.ts:5,15` calls `require.resolve(…)` inside a
`try`/`catch`, and `tui/test/native-platform.test.ts:59,85` mocks a native addon
by writing `new Module(path)` into `require.cache`.

| Node API | Notes |
|---|---|
| `createRequire(from)` / `Module.createRequire` | `from` may be a string or an object with an `href` (`import.meta.url` is a `file://` URL string). The returned `require` resolves **the bridged virtual modules** — the builtins and the `@earendil-works/*` / `typebox` SDK modules — and consults the shared `Module._cache`; anything else throws an `Error` with `code: "MODULE_NOT_FOUND"` and `requireStack: [from]`. |
| `require.resolve(specifier)` | Returns the specifier itself for a resolvable module (a virtual module has no disk path to canonicalize) and throws the same `MODULE_NOT_FOUND` otherwise. |
| `require.cache` | *Is* `Module._cache` — one store, so a mocked module is visible from either handle. |
| `builtinModules` / `isBuiltin(specifier)` | Derived from the virtual module map, i.e. they answer "what can this host resolve?": `node:fs`, `node:module`, `node:readline` … are `true`, `node:stream` and `node:http` are `true`; a name this host does not bridge (`node:worker_threads`) is `false` where Node says `true`. `isBuiltin` accepts the bare and `node:` forms. |
| `Module` | `new Module(id[, parent])` with `id` / `path` / `filename` / `exports` / `loaded` / `children` / `paths` / `require(specifier)`; statics `createRequire` / `isBuiltin` / `builtinModules` / `_cache`. |

`registerHooks(specifier)` is covered — see below. Not covered:
`register` (node's async variant, whose hooks run on a dedicated loader
thread this host has no counterpart for — its only corpus reference is
synckit's Yarn-PnP path inside a `worker_threads` worker, neither of which
applies here), `syncBuiltinESMExports`, `runMain`, `wrap`,
`findSourceMap` / `SourceMap`, and the internal `_load` /
`_resolveFilename` / `_extensions` machinery. Requiring a path that exists
on disk does **not** work: the virtual-module sandbox is the point, and
widening it is a separate decision.

| `registerHooks(hooks)` | Installs synchronous `resolve` / `load` hooks that the Rust loader calls from inside module resolution — rquickjs hands `Resolver::resolve` / `Loader::load` the engine's `Ctx`, which is precisely what makes calling back into JavaScript possible there. The hooks see node's own shape: `(specifier, context, nextResolve)` / `(url, context, nextLoad)`, answering `{ url }` / `{ source }`. A `file://` URL answer is decoded to the path this host names modules by, and canonicalised, so the URL and path spellings of one file reach one engine module. `nextResolve` / `nextLoad` defer to this host's own resolution (lazy: the hook returns the call's result and the loader runs the default path for the name it was given). An async hook is refused with `TypeError` — this loader's callback is synchronous, and a promise dropped into it would resolve to nothing. |


### `node:events`

`EventEmitter` plus the promise helpers, Rust-owned since the sixth round
(`src/runtime/builtins/events.rs` + `runtime/events-module.js`, 451 lines).
The registry installs it before `stream` / `readline` / `fs` / `child_process`,
because those fragments read `EventEmitter` out of `__pi_virtual_modules` while
they evaluate — that order is a contract, not a convention. **Zero of
the 69 upstream example extensions import it** — the two places in the
upstream codebase that do (`core/event-bus.ts`, `http-dispatcher.ts`) are
host modules an extension cannot reach. It is bridged because the
compatibility criterion is "an extension that runs on pi TS must not break
on pi-rust", and on Node this module exists.

The important property is that there is **one** `Emitter` class, not one
per consumer. `ReadStream` / `WriteStream` (`node:fs`), `ReadableLike` /
`WritableLike` / `ChildProcess` (`node:child_process`) and `Interface`
(`node:readline`) all extend it, so `child.stdout instanceof EventEmitter`
is true and a stream an extension did not construct carries Node's full
event surface.

| Node API | Notes |
|---|---|
| `on` / `once` / `prependListener` / `prependOnceListener` / `off` / `emit` | `prepend*` run before anything already attached; a `once` listener detaches **before** it is invoked, so re-emitting its own event does not recurse. `emit` snapshots the listener array. |
| `listeners` / `rawListeners` / `listenerCount` / `eventNames` | `listeners` unwraps the `once` wrapper and hands back the original function; `rawListeners` does not. |
| `removeAllListeners([type])` | Emits `removeListener` once per removed listener, for the no-argument form too. |
| `newListener` / `removeListener` | `newListener` fires **before** the listener is attached, so `listenerCount(type)` reads 0. Attaching the `removeListener` observer is itself an `on()` call and shows up in `newListener` — Node does the same. |
| `setMaxListeners` / `getMaxListeners` | Validated by type and **range**, not integrality: `1.5` is stored and returned verbatim, `-1` / `NaN` / `Infinity` throw a `RangeError` with `code === "ERR_OUT_OF_RANGE"`, a non-number throws a `TypeError`. Exceeding the cap warns once per event type and still attaches. |
| `emit("error", …)` with no listener | Throws the `Error` as-is. A non-`Error` payload is rendered with `util.inspect` first, so a string throws `Unhandled error. ('oops')` — exactly what Node says, quotes included. |
| `once(emitter, name[, options])` | Resolves with the emission's argument array. A bad emitter or event name **rejects** rather than throwing synchronously, because a caller that only wrote `.catch()` is handling Node's contract. Awaiting `error` itself is a normal await, not a failure; an `error` before the target event rejects the promise. |
| `on(emitter, name[, options])` | Async iterator over every emission, buffered so an emission that arrives before `next()` is not lost. An `error` emission throws out of the iterator. |
| `getEventListeners` / `addAbortListener` | `addAbortListener` returns a `Symbol.dispose` disposable, so the `using` form works. |

Not covered: the `setMaxListeners` **static** (the instance method is there;
Node also has `EventEmitter.setMaxListeners(n)`, which sets the default for
every emitter — this shim has no such global default, `defaultMaxListeners` is
a read-only 10). `captureRejections` exists as a static and is `false`; setting
it `true` is not implemented and does not cause an error.

The `once` / `on` promise helpers are available both as module exports and as
statics on the class, matching Node.

### `node:readline`

Rust-owned since the sixth round (`src/runtime/builtins/readline.rs` +
`runtime/readline-module.js`, 298 lines). The sync subset: `createInterface`
over a stream-like `input` — any object with
`on("data")` / `on("end")`, which is exactly the `child.stdout` shape
`node:child_process` returns. That is the shape the TUI's own tools use:
`core/tools/grep.ts:169` and `core/tools/find.ts:217` do
`createInterface({ input: child.stdout })` +
`rl.on("line", …)` + `rl.close()`, and the `rpc-extension-ui.ts:521` example
does the same over a spawned agent's stdout with `terminal: false`.
`git-merge-and-resolve.ts:37` and `core/session-manager.ts:698` iterate a file
stream with `for await (const line of rl)` — the latter passing
`crlfDelay: Infinity`, which the pending-CR handling below matches without a
timer. The `process.stdin` callers (`packages/ai/src/cli.ts:48`,
`core/main.ts:283`, `rpc-example.ts:46`) are the ones that take the UI-dialog
path.

| Node API | Notes |
|---|---|
| `createInterface({ input, output?, terminal? })` | Also accepts the deprecated positional form `(input, output, terminal)`. Lines split on `\n`, `\r\n` and a lone `\r`; a CRLF pair straddling two chunks is still one break (the pending CR is remembered instead of using Node's 100 ms `crlfDelay` timer). `close` fires on `rl.close()` and on input `end`. |
| `rl.on("line", …)` / `rl.on("close", …)` / `rl.pause()` / `rl.resume()` / `rl.write(data)` | `Interface` is an `EventEmitter`; `write` feeds `data` through the same splitter (how a caller simulates typing). |
| `for await (const line of rl)` | Reads the internal queue, then waits; `close()` (or input `end`) settles every pending consumer with `done: true` instead of leaving the promise hanging. |
| `rl.question(query[, options][, callback])` | Resolves (or calls back) with the next line, `null` when the input ends first. With no `input`, the query goes to the session UI (`host_ui_input`, the channel `ctx.ui.input` uses). |
| `rl.setPrompt` / `getPrompt` / `prompt()` | The prompt is written to `output` when there is one, else to `host_log`. |

Branches that **fail instead of pretending**: `terminal: true` →
`ERR_READLINE_TTY_UNSUPPORTED` (there is no TTY in the embedded engine, and the
host owns stdin); no `input` and no session UI → `ERR_READLINE_NO_INPUT`; a
non-stream `input` → `ERR_INVALID_ARG_TYPE`; `question` after `close()` →
`ERR_USE_AFTER_CLOSE`.

Not covered: `emitKeypressEvents`, `cursorTo` / `moveCursor` / `clearLine` /
`clearScreenDown`, `getCursorPos`, and the `readline/promises` entry point.

### `node:stream`

Rust-owned fragment (`src/runtime/builtins/stream.rs` + `runtime/stream-module.js`,
1204 lines, sixth round). Two modules over one fragment. `node:stream` publishes
twelve names: the five classes (`Stream` / `Readable` / `Writable` / `Duplex` /
`Transform`, with `PassThrough` as the transform alias),
`getDefaultHighWaterMark` / `getDefaultAutoDestroy` / `isDisturbed`, `pipeline` /
`finished`, and `addAbortSignal` as a named throw so a probing caller gets the
host's own explanation instead of `undefined is not a function`.
`node:stream/promises` republishes `pipeline` / `finished` — the *same* function
objects, not a second implementation — under the subpath.

| Node API | Notes |
|---|---|
| `new Readable({ read, objectMode, encoding, highWaterMark, autoDestroy })` | `push` / `unshift` / `read` / `pipe` / `pause` / `resume`, `on("data" \| "end" \| "error" \| "readable")`, and `Symbol.asyncIterator`, so `for await` works. |
| `new Writable({ write, final, objectMode, encoding })` | `write` / `end` / `cork` / `uncork`, `on("drain" \| "finish" \| "error" \| "close")`. |
| `new Transform({ transform, flush })` / `new PassThrough()` | Duplex over the same two halves; `pipe` chains them. |
| `Readable.from(source, options)` | Arrays and (async) iterables; the source is pulled on demand. |
| `pipeline(…streams[, callback])` | Real. Wires the chain with `pipe`, destroys every stream in it when one fails, and settles when the tail is done; the callback form returns the destination, the promise form resolves. |
| `finished(stream[, options][, callback])` | Real. Settles on `end` / `finish` / `close` and rejects on `error`, including for a stream that had already failed before it was awaited. |
| `addAbortSignal` | Named throw: it hangs an abort listener off a *process-wide* registry this host has no equivalent of. |

Not covered: `compose`, `stream/web` (`ReadableStream` / `WritableStream` are
web globals, tracked separately), and byte-exact `highWaterMark` backpressure
accounting.

### `node:timers` (and `node:timers/promises`)

Rust-owned fragment (`src/runtime/builtins/timers.rs` + `runtime/timers-module.js`,
70 lines, sixth round). Seven exports plus the promise helpers:

| Node API | Notes |
|---|---|
| `setTimeout` / `clearTimeout` / `setInterval` / `clearInterval` / `setImmediate` / `clearImmediate` | The real timer functions: they arrive at the host's `host_timer_after` / `host_timer_clear` registry, so they fire on the timer queue, not as microtasks. `setImmediate` is a zero-delay timer (recorded divergence: one QuickJS runtime has no check phase). |
| `setTimeout(cb, ms, ...args)` | Extra arguments are forwarded to the callback. |
| `promises.setTimeout(ms, value, { signal })` / `promises.setImmediate(value, { signal })` | Resolve with `value`; an aborted `signal` rejects with an `AbortError` built by the fragment. The reason is the engine's `DOMException` when `globalThis.DOMException` exists (it does: quickjs-ng installs it with `atob`), else an `Error` with the same `name` and `code: 20`. |

Not covered: `timers/promises`' `scheduler.wait()` / `scheduler.yield()`, and the
`ref` / `unref` methods on the timer handles.

### `node:async_hooks`

Rust-owned fragment (`src/runtime/builtins/async_hooks.rs` +
`runtime/async_hooks-module.js`, 69 lines, sixth round). One export:
`AsyncLocalStorage`, with `run` / `getStore` / `enterWith` / `exit` / `disable`
implemented as a per-instance store stack (enter for the duration of the
callback, restore on the way out) — the request-scoping shape `pi-ai` and
`pi-coding-agent` use. `AsyncResource` is bridged too (bind a callback to a
named resource, `bind` for the `eventEmitter.on(fn)` shorthand).
`createHook` / `executionAsyncId` are omitted rather than faked: a hook that
never fires would make a tracing extension report that it observed nothing,
instead of telling it that nothing observed. The one corpus reference to
`createHook` is `pi-lens`'s `installHandleTracker()`, which runs only under
`DEBUG_HANDLES_ENABLED` — a debug-only handle-leak tracker that a partial
implementation would silently report "no leaks" for, which is exactly the
"published and wrong is worse than absent" case.

### `node:http` (and `http`)

Rust-owned (`src/runtime/builtins/http.rs` + `runtime/http-module.js` +
`src/http_server.rs`, eighth round, 2026-10-02). The **server half only**:
`createServer` binds a real port, accepts, parses a request line, and writes a
real response. The socket is `tiny_http 0.12` — a blocking, thread-oriented
HTTP/1.1 server, which is why there is one OS thread per *server* rather than
per connection.

| Node API | Bridge | Notes |
|---|---|---|
| `http.createServer([handler])` | `host_http_listen` | Returns a `Server`; `handler` is registered as the `request` listener. |
| `server.listen(port \| options[, host][, cb])` | `host_http_listen` | `port: 0` binds an ephemeral port; the bound port is what `server.address().port` reports. A refused bind arrives as an `error` event, with `err.code` set to the Node-shaped code (`EADDRINUSE`, `EACCES`, `EADDRNOTAVAIL`, or `ERR_PI_HTTP_LISTEN_FAILED`). The gate is `Capability::Http`, the same axis `fetch` answers to. |
| `server.close([cb])` | `host_http_close` | Stops accepting, releases the port, and emits `close`. Idempotent: closing a server that never bound emits `close` on a microtask rather than throwing. |
| `server.address()` / `getConnections(cb)` / `ref()` / `unref()` / `closeAllConnections()` | — | `address()` is `{address, family, port}` while listening and `null` after `close`. `ref` / `unref` are no-ops (a callback server is bound for the life of the extension, which is what `unref()` asks for). |
| `IncomingMessage` | descriptor JSON from the accept thread | `method` / `url` / `httpVersion` / `headers` (lowercased, repeated values joined with `", "`, `set-cookie` kept as an array) / `rawHeaders` / `remoteAddress` via `req.socket` / `complete`; `on("data")` / `on("end")` / `on("close")` / `setEncoding` / `read()` / `resume()` / `pause()`. |
| `ServerResponse` | `host_http_respond` | `statusCode` (200), `setHeader` / `appendHeader` / `getHeader(s)` / `getHeaderNames()` / `hasHeader` / `removeHeader` / `writeHead(status[, reason][, headers])` / `write` / `end`, then `finish` and `close`. Every header mutation after `end` throws `ERR_HTTP_HEADERS_SENT`; `write` after `end` throws `ERR_STREAM_WRITE_AFTER_END`. |
| `http.validateHeaderName(name)` / `http.validateHeaderValue(name, value)` | — | Node's own errors: `ERR_INVALID_HTTP_TOKEN` and `ERR_HTTP_INVALID_HEADER_VALUE`. |
| `http.STATUS_CODES` / `http.METHODS` / `http.maxHeaderSize` / `http.maxIdleHTTPParsers` / `http.setMaxIdleHTTPParsers` | `http.constants` | Node's 63 status codes and 35 methods verbatim; `maxHeaderSize` is `16384`. |
| `http.get` / `http.request` / `http.Agent` / `http.globalAgent` / `http.ClientRequest` / `http.OutgoingMessage` | — | **Not implemented.** Every name is still published, so `typeof http.get === "function"` holds and `import http from "node:http"` works; using one throws `ERR_PI_HTTP_CLIENT_UNSUPPORTED` naming `fetch()` as the replacement. |

**Why the client half is absent rather than stubbed.** An outbound request
is the same side effect an inbound listener is — both are network egress or
ingress under `Capability::Http` — and this host already ships the egress half
as the `fetch` global, backed by the workspace's `reqwest` stack and
TLS-capable. A second client over a second TLS configuration would be a second
answer to the same question with two sets of divergence rules. The names
exist so the *import* works and the failure is a named error an extension can
catch, rather than a `TypeError: http.get is not a function` from somewhere
deeper in a stack trace.

**What the request body costs.** The host buffers the whole body (8 MiB, then
`413`) so it can cross the JSON boundary to JavaScript. There is therefore no
streaming request body, and a handler that registers `on("data")` after an
`await` gets the buffered value on registration rather than from the socket —
the delivery is listener-driven, not microtask-driven, because this host has
no event loop to drain a microtask between host calls.

**What the response costs.** `res.write()` accumulates and `res.end(chunk)`
appends; the response reaches the socket in one host call. Repeated header
fields are merged into one line at the wire (`set-cookie` excepted, as every
HTTP stack does), so `appendHeader` reads back to a client as the single
comma-joined value Node sends. A handler that never answers is bounded by the
host's 120 s response timeout and the connection is closed with `504` — the
same reason `server.close()` cannot hang: it drops the pending responders, so
a handler parked on an unanswered response wakes immediately.

Tests: `tests/node_http.rs` binds a real port and talks to it with `reqwest`
(the request the handler saw, the response the client got, the port released
after `close`), plus the capability refusal, the client-half named errors and
the constant tables. The socket is not something a differential against Node
can settle, so this file asserts on effects rather than on a recorded Node
baseline.

### `node:https` (and `https`)

Rust-owned (`src/runtime/builtins/https.rs` + `runtime/https-module.js`). A
Node-shaped wrapper over `node:http`, so a bundled extension's
`https.get(url, { headers }, cb)` links. The whole module is the wrapper: the
fragment reads `node:http` out of the registry while it installs, which is why
it lands directly after `http` in the boot order.

| Node API | Bridge | Notes |
|---|---|---|
| `https.request(options[, cb])` / `https.get(url[, options][, cb])` | `node:http`'s path | A string or `URL` is normalized to `{protocol, hostname, port, path}`; a caller-supplied `options` object overrides those fields. `request` forces `protocol: "https:"` when none was given. `get` is `request` plus an immediate `end()`. Both end in `node:http`'s client refusal below. |
| `https.createServer` | — | Throws: the host binds plain HTTP with no TLS listener. The message names `node:http.createServer` as what the host does offer. |
| `https.globalAgent` | — | A throwing `Proxy`: there is no HTTPS client to configure, and the message points at the global `fetch()`. |

**Why the whole client half refuses.** This host has no raw-socket outbound
client; `fetch` already answers that question over the workspace's `reqwest`
stack with TLS. The names exist so the *import* links and the failure is a
named error an extension can catch, matching `node:http`'s client half rather
than a `TypeError` from deeper in a bundle.

### `node:vm` (and `vm`)

Rust-owned (`src/runtime/builtins/vm.rs` + `runtime/vm-module.js`). Disabled,
in the reference implementation's form: the module object exists so imports
link, every entry point that would run code throws with the reason, and
`createContext` is inert (it returns the sandbox it was handed).

| Node API | Bridge | Notes |
|---|---|---|
| `vm.createContext(sandbox)` | — | Inert: returns `sandbox \|\| {}`. The caller gets its own object back, with no context wrapped around it. |
| `vm.runInContext` / `runInNewContext` / `runInThisContext` / `new vm.Script(...)` | — | All throw `node:vm.<name> is not available in this pi extension host: the runtime does not run nested script contexts.` |

**Why the names exist at all.** The extension host already runs extension code
inside one sandbox; a nested `vm` context would either break out of it or be a
second host nobody asked for, so neither is offered. What real dependents need
at *load* time is only the names — a bundle that sees `import vm from "node:vm"`
fails wholesale when the specifier is missing, for a dependency the extension
may never exercise at runtime.

### `node:perf_hooks` (and `perf_hooks`)

Rust-owned (`src/runtime/builtins/perf_hooks.rs` +
`runtime/perf-hooks-module.js`). The performance clock plus the telemetry
surface a bundled extension imports at load time.

| Node API | Bridge | Notes |
|---|---|---|
| `performance` | the host's own `globalThis.performance` | The same instance, so `performance.now()` here and the bare global are one clock, and both agree with `process.hrtime`. |
| `constants` | `{}` | Node's `perf_hooks.constants` is an empty object for the timing surface; a package reading a member gets `undefined`, as on Node. |
| `PerformanceObserver` | — | Inert: `observe()` collects nothing, `disconnect()` has nothing to release, `takeRecords()` answers `[]`. Harmless, because a caller that never receives an entry sees the same thing it sees on Node when nothing matched. |
| `monitorEventLoopDelay([options])` | — | Throws: the host does not sample event-loop delay. The message points at `performance.now()` for wall-clock timing. |

**Why the observer is inert but the monitor refuses.** A `PerformanceObserver`
that never fires is indistinguishable from one whose filter matched nothing —
a benign no-op. `monitorEventLoopDelay` hands back a live histogram of
event-loop occupancy, and the only honest answer this host has is that it does
not sample the loop; a frozen zero would be a silent lie in a metrics path.
The refusal is also the degradation path: dependents that can live without it
wrap the call in `try`/`catch` (`pi-lens` does, and logs "event-loop occupancy
telemetry disabled").

### `node:v8` (and `v8`)

Rust-owned (`src/runtime/builtins/v8.rs` + `runtime/v8-module.js`). The two
halves a bundled extension imports: real serialization, live heap statistics,
and one refusal.

| Node API | Bridge | Notes |
|---|---|---|
| `v8.serialize(value)` / `v8.deserialize(buffer)` | — | JSON over UTF-8, the reference implementation's form: `serialize` is `Buffer.from(JSON.stringify(value), "utf8")`, `deserialize` is `JSON.parse` over the decoded bytes. Real round-trip, not a stub. |
| `v8.getHeapStatistics()` | `process.memoryUsage()` | V8's field names (`total_heap_size`, `used_heap_size`, `heap_size_limit`, `external_memory`, …) over the host's live numbers. The counters Node keeps but this host does not measure (`malloced_memory`, `total_global_handles_size`, …) answer `0`. |
| `v8.writeHeapSnapshot([path])` | — | Throws: the runtime does not expose the engine heap format, and returning a path it never wrote would be a lie. The message points at `process.memoryUsage()`. |

**Why the refusal is safe.** Writing a V8 heap snapshot means reading the
engine's own heap format, which this host has no access to. Dependents that
probe it wrap the call in `try`/`catch` — `pi-lens` does, and falls back to
"no snapshot" — so the refusal lands on an existing fallback path rather than
breaking the extension.

Tests: `tests/module_fingerprint.rs` pins the whole Rust-owned surface (every
specifier, alias and export) against `docs/VIRTUAL_MODULE_MANIFEST.txt`, so a
module cannot be added, dropped or have an export removed without the change
appearing in a diff for a reviewer to see.

### `node:querystring` (and `querystring`)

The legacy query-string codec. `URLSearchParams` answers a different
contract, and the differences are the reason the module exists here: custom
separator / equator (`parse("a;b", ";", "=")`), `maxKeys` (a cap of `0`
answers an empty object, a negative one means no cap), repeated keys becoming
arrays, and `unescape` treating `+` as a space — the one behaviour a caller
means when it reaches for this module instead of the WHATWG helpers.

| Node API | Notes |
|---|---|
| `parse(qs[, sep][, eq][, options])` | Plain object; values are strings or arrays of them. |
| `stringify(obj[, sep][, eq][, options])` | Arrays repeat the key; `undefined` values are skipped. |
| `escape` / `encode` | Node's table: `A-Z a-z 0-9 - _ . ! ~ * ' ( )` unescaped, the rest hex-encoded as UTF-8. |
| `unescape` / `decode` | `decodeURIComponent` plus `+`-is-a-space. |

Tests: `tests/module_fingerprint.rs` pins the export list.

### `node:console` (and `console`)

The same console instance the `util` fragment installs as the global,
published as a module — not a second implementation. The methods are bound
copies of the global's own (walking the prototype: they are `Console`
class methods, not instance properties), `Console` is the class, and the
default export is the global instance itself, so
`import console from "node:console"; console === globalThis.console` holds
as it does on node. Registered after `node:util` in the registry because the
global has to exist first.

Tests: `tests/module_fingerprint.rs`.

### `node:tty` (and `tty`)

| Node API | Bridge | Notes |
|---|---|---|
| `tty.isatty(fd)` | `process.stdout` / `process.stderr` | Reads the streams' own `isTTY` declarations (`false` — the host's log is behind them, not the terminal the TUI owns), and answers `false` for fd 0, which belongs to the host terminal. |
| `ReadStream` / `WriteStream` | — | Constructing throws: they are the classes node hands `fs.createReadStream` under a `stdio` option, and a version that constructed would read an fd nothing is serving. Loud rather than silent, the standing rule. |

Tests: `tests/module_fingerprint.rs`.

### `node:diagnostics_channel` (and `diagnostics_channel`)

Named pub/sub. `channel(name)` answers a `Channel` with `subscribe` /
`unsubscribe` / `publish`; `hasSubscribers(name)` answers without
constructing; `tracingChannel(names)` derives the `start` / `end` /
`asyncStart` / `asyncEnd` names. A throwing subscriber is skipped rather
than propagated — a diagnostics handler that crashes must not take the
instrumented code down with it.

The channels carry what extensions publish. Node's own internals publish
through them (`http`, `module`); this host has no instrumented internals, so
there is nothing on those channels to receive — which is visible to a
subscriber as "no events", the truthful state.

Tests: `tests/module_fingerprint.rs`.

### `node:sqlite` (and `sqlite`)

Rust-owned (`src/sqlite.rs` over `rusqlite` + `runtime/sqlite-module.js`).
The engine is the same bundled SQLite the session store uses, so a database
this host writes is one `pi-session` — and any other SQLite reader — can
open; the test reads the file back with a second connection rather than
through the host.

| Node API | Bridge | Notes |
|---|---|---|
| `new DatabaseSync(path[, options])` | `sqlite.open` | `path` as a string, `Buffer` or `URL`; `:memory:` is an in-memory database. |
| `db.exec(sql)` | `sqlite.exec` | One or more statements, rows discarded. |
| `db.prepare(sql)` | `sqlite.prepare` | Prepares once so a syntax error reports at `prepare`, where node reports it. The handle carries the SQL rather than a borrowed statement (see the module header). |
| `db.close()` / `db.open()` / `db.isOpen` | `sqlite.close` / `sqlite.open` | A closed database refuses further calls with `ERR_INVALID_STATE`, which is node's answer. |
| `stmt.run(...)` | `sqlite.query` | `{changes, lastInsertRowid}`. |
| `stmt.get(...)` | `sqlite.query` | The row, or `undefined` — node's "no row". |
| `stmt.all(...)` / `stmt.iterate(...)` | `sqlite.query` | `iterate` is an array iterator: the rows are materialised by the op, and a "lazy" cursor over them would be a promise the host cannot keep. |
| `stmt.sourceSQL` | — | The SQL as written. |
| `setReadBigInts` / `setAllowBareNamedParameters` | — | Recorded and readable back. `setReadBigInts(true)` does **not** change the returned numbers: integers cross as JSON numbers, exact to 2^53. |
| `createFunction` / `createSession` / `backup` | — | Absent: each needs a callback into the engine from inside SQLite's own call, which the JSON op boundary does not have. |

Parameters bind positionally, or by name from a **single object** argument —
node's rule, and the reason `get({ id: 1 })` and `get(1)` are different
bindings. A `Uint8Array` parameter is a BLOB and a BLOB comes back as a
`Uint8Array`.

Capability: `FsWrite`. Opening a database is opening a file, and `open` may
create it — an op that can `DELETE` must not be admitted by a read grant.

Tests: `tests/node_sqlite.rs`.

### `node:test` (and `test`)

Rust-owned (`src/runtime/builtins/test.rs` + `runtime/test-module.js`). A
**runner**: `test(name, fn)` calls `fn` and awaits a promise it returns,
`describe` / `it` nest, and the four hooks run in node's order around them.
The module object is the `test` function with every other name attached —
node's own shape, so `import test from "node:test"` is a callable and
`import { describe }` works.

| Node API | Notes |
|---|---|
| `test` / `it` / `describe` | Synchronous or async bodies; a failure prints its stack and sets `process.exitCode = 1`. |
| `before` / `after` / `beforeEach` / `afterEach` | Filed against the suite that is open when they are registered. |
| `test.skip` / `test.todo` | Reported as skipped / todo, and their bodies do not run. |
| `test.only` | Runs everything: this host owns no command line to filter from. |
| `mock.fn` / `mock.method` | Call recording, `mockImplementation`, `restore`. |
| `mock.timers`, `snapshot`, `t.assert.snapshot` | Absent — see the fragment header. |
| TAP output, `--test-reporter`, per-test child processes | Not implemented: the summary goes to `console`, which is the host's log. |

An extension that imports it now **loads** — twelve references in the corpus
do so at module scope, and the import alone used to fail the package at link
time.

Tests: `tests/node_test_runner.rs`.

### `node:tls` (and `tls`)

Rust-owned (`src/net_tcp.rs`'s TLS dial over `rustls` + `runtime/tls-module.js`).
The client half: `connect()` completes a real handshake, and the socket is the
`net` fragment's `Socket` with `encrypted` set, so the read / write / `end` /
`destroy` / event machinery is the one that already exists rather than a second
copy.

| Node API | Bridge | Notes |
|---|---|---|
| `tls.connect(options[, listener])` | `host_net_connect` with a `tls` block | Also the positional `(port[, host][, listener])` spelling. `servername` (SNI) defaults to `host`. |
| `tls.TLSSocket` | — | The returned socket's class; `instanceof` and `instanceof net.Socket` both hold. |
| `tls.getCiphers()` | `tls.ciphers` | The suite names come from the provider, not from a list typed into the fragment. |
| `tls.DEFAULT_MIN_VERSION` / `DEFAULT_MAX_VERSION` | — | `"TLSv1.2"` / `"TLSv1.3"`, the versions this rustls build negotiates. |
| `rejectUnauthorized: false` | — | Honoured: the host builds a verifier that accepts any certificate, which is node's own option for a self-signed endpoint. |
| `createServer` / `Server` / `createSecureContext` / `getPeerCertificate` | — | Absent, not stubbed: no corpus caller serves TLS, and a `createSecureContext` that accepted an options bag rustls does not read would misreport the connection's ciphers. |

**Why this lives in `net_tcp.rs` rather than beside it.** The connection loop
there is poll-based and synchronous — `Stream::read` delegates to
`std::io::Read` and `WouldBlock` is the loop's normal case — and
`rustls::StreamOwned` is the one rustls type that answers through those same
`std` traits. A `tokio-rustls` stream is async-only and would need a second
connection loop with its own copy of the half-open, pause, timeout and event
semantics. `Stream` is an enum of transports precisely so a third variant
slots in.

Tests: `tests/node_tls.rs` — a handshake, a byte round trip and the cipher
list, against a real `rustls` server.

### `node:http2` (and `http2`)

Rust-owned (`src/http2_client.rs` over `h2` + `runtime/http2-module.js`). The
client half: one thread per session drives the `h2` connection, streams
multiplex over it, and each stream's events reach JavaScript on the same
live-callback channel `node:net` uses.

| Node API | Bridge | Notes |
|---|---|---|
| `http2.connect(authority[, options])` | `host_http2_connect` | The scheme decides TLS; `https://` negotiates ALPN `h2` and fails rather than downgrading. |
| `session.request(headers[, {endStream}])` | `http2.request` | The pseudo-headers are the request line — `:method` / `:path` / `:scheme` / `:authority` are lifted into the request, the rest travel as headers. |
| `stream.write` / `stream.end` / `stream.close` | `http2.write` / `http2.end` / `http2.reset` | `close(code)` sends RST_STREAM with that reason. |
| `session.close()` | `http2.close` | |
| `connect` / `response` / `data` / `end` / `error` / `close` / `goaway` | — | Response headers cross as the flat `rawHeaders` array, because HTTP/2 header names repeat and an object would collapse them. |
| `createServer` / `pushStream` / session tuning | — | Absent: nothing in the corpus serves HTTP/2, and a `settings` bag that was accepted and ignored would misreport what the connection agreed to. |

Tests: `tests/node_http2.rs` — a request/response over a real `h2` server, two
streams multiplexed on one session, and a `404` delivered as a *response*
rather than an error.

## Globals

`process` and `Buffer` are installed globally (they are Node globals, not just
module exports), plus the web-platform names below. Every install is guarded
with `typeof globalThis.X === "undefined"`, so an engine that grows its own
implementation keeps it, and re-evaluating the shim is idempotent.

| Global | Coverage |
|---|---|
| `process`, `Buffer` | See the module sections above. |
| `TextEncoder` / `TextDecoder` | From `node:util`, installed when the engine lacks them. |
| `fetch` / `Headers` / `Request` / `Response` | Backed by `host_fetch`; see [`EXTENSIONS.md`](EXTENSIONS.md#fetch-global). |
| `atob(string)` / `btoa(string)` | Strict Latin-1 binary-string codec: one code unit per byte, `InvalidCharacterError` above `0xFF`, and `atob` rejects a length that is not a multiple of four or a character outside the base64 alphabet (whitespace is stripped first, as the spec requires). |
| `crypto` | the `webcrypto` export of `node:crypto` (Rust-owned module object): `getRandomValues` (in place, 64 KiB quota, integer views only, `TypeMismatchError` / `QuotaExceededError`), `randomUUID`, `subtle.digest`. |
| `URLSearchParams` | `application/x-www-form-urlencoded` codec: `append` / `delete` / `get` / `getAll` / `has` / `set` / `sort` / `toString` / `forEach` / `keys` / `values` / `entries` / `size` / iterator, constructible from a query string, a record, a sequence of pairs or another `URLSearchParams`. |
| `URL` | WHATWG parser / serializer / resolver over the special schemes (`http` / `https` / `ws` / `wss` / `ftp` / `file`) plus opaque ones (`mailto:`, `urn:`, custom): `href` / `origin` / `protocol` / `username` / `password` / `host` / `hostname` / `port` / `pathname` / `search` / `hash` read **and** written, a live `searchParams`, `toString` / `toJSON`, and the `URL.canParse` / `URL.parse` statics. Divergences below. |

The `URL` polyfill (LUM-1177) closes the gap `URLSearchParams` could not:
the repo's `packages/coding-agent/examples/extensions/custom-provider-gitlab-duo/index.ts`
reads its OAuth redirect as `new URL(callbackUrl).searchParams.get("code")` —
the only global that example was missing. Deliberate divergences
from Node: no IDNA / punycode, so a non-ASCII host is byte-percent-encoded
instead of `xn--`-transcoded (ASCII hosts lower-case exactly as Node does);
no `blob:` unwrapping (`new URL("blob:https://h/x").origin` is `"null"`);
resolving a relative reference against a non-special *opaque* base
(`mailto:`) is not supported; and an emptied live `searchParams` clears the
query instead of leaving a bare `?`. The legacy OAuth extension
`packages/coding-agent/examples/extensions/custom-provider-anthropic/index.ts`
is the clearest consumer of the rest, its PKCE step being
`crypto.getRandomValues` → `btoa` →
`crypto.subtle.digest("SHA-256", …)` → `new URLSearchParams({ … })`; the
`base64_globals_…` / `crypto_globals_…` / `url_search_params_…` tests in
`tests/web_globals.rs` replay it, including the RFC 7636 appendix B vector, and
`node_url_global_…` in `tests/node_builtins.rs` replays the `URL` half.

## Coverage against the repo's own extensions

| Extension | Builtins it imports | Status |
|---|---|---|
| `claude-rules.ts`, `file-trigger.ts`, `preset.ts`, `provider-payload.ts`, `titlebar-spinner.ts`, `truncated-tool.ts`, `subagent/agents.ts`, `dynamic-resources/index.ts`, `gondolin/index.ts` | `node:fs`, `node:fs/promises`, `node:path`, `node:url` | Builtins **fully covered**. |
| `.pi/extensions/import-repro.ts` | `node:buffer`, `node:fs`, `node:path` | **Unblocked**: builtins plus the `fetch` / `Headers` / `Request` / `Response` globals (LUM-1135) are covered, and `response.text()` / `response.json()` / `response.ok` are all it uses. |
| `custom-provider-gitlab-duo/index.ts` | globals `URL` / `URLSearchParams` / `crypto.subtle.digest`, plus `@earendil-works/pi-ai/compat` | **Builtins/globals unblocked** (LUM-1177): the OAuth redirect check is `new URL(callbackUrl).searchParams.get("code")`, which needed the `URL` global's parser and was the only global this example was missing. Its remaining blocker is not a builtin: `anthropicMessagesApi` / `openAIResponsesApi` are documented `pi-ai/compat` gaps (see [`SDK_MODULES.md`](SDK_MODULES.md#earendil-workspi-aicompat--provider-registry--builtin-gaps)). |
| `.pi/extensions/prompt-url-widget.ts` | `node:fs/promises`, `node:os`, `node:path` | Covered; the `@earendil-works/pi-tui` module it needs is bridged as well (see [`SDK_MODULES.md`](SDK_MODULES.md)). |
| `.pi/extensions/redraws.ts`, `.pi/extensions/tps.ts` | — | No builtins; the `@earendil-works/*` modules they need are bridged (see [`SDK_MODULES.md`](SDK_MODULES.md)). |
| `git-merge-and-resolve.ts`, `doom-overlay/doom-engine.ts`, `doom-overlay/wad-finder.ts` | covered set + `node:readline` / `node:module` / `node:zlib` | `node:readline` / `node:module` (LUM-1129), the whole `node:zlib` surface (LUM-1125, LUM-1131) and `fs.createReadStream` (LUM-1172) are bridged, so **`git-merge-and-resolve.ts` reads its input through `createReadStream` + `readline.createInterface` and `wad-finder.ts`'s `gunzipSync` works**. The remaining blocker is non-builtin: `doom-engine.ts` needs to `require` the local `doom.js` off disk (the sandbox refuses). |
| `rpc-extension-ui.ts` (example) | `node:child_process`, `node:path`, `node:readline`, `node:url`, `@earendil-works/pi-tui` | **Unblocked** as far as builtins go: `spawn` + `readline.createInterface({ input: agent.stdout, terminal: false })` + `on("line")` is exactly the subset above. Its remaining dependency is the TUI SDK, not a builtin. |
| `core/tools/grep.ts`, `core/tools/find.ts`, `core/session-manager.ts` (host-side, not extensions) | `node:readline` (+ `node:child_process`) | The readline patterns these rely on (`child.stdout` + `on("line")` + `close()`; file stream + `for await` + `crlfDelay: Infinity`) all work; they are not loaded through the extension host, so this is a completeness note rather than a coverage claim. |
| `interactive-shell.ts`, `ssh.ts`, `mac-system-theme.ts`, `truncated-tool.ts` | `node:child_process` (+ `node:util`) | **Unblocked**: all four now have the builtins they import. `ssh.ts`'s timed/abortable path additionally needs the `setTimeout` global (engine-level, not builtin); `AbortSignal` is available since LUM-1116. |
| `auto-commit-on-exit.ts`, `border-status-editor.ts`, `dirty-repo-guard.ts`, `git-checkpoint.ts`, `github-issue-autocomplete.ts`, `inline-bash.ts`, `input-transform-streaming.ts`, `shutdown-command.ts` | — (shell out through the extension API) | **Unblocked**: these use `pi.exec`, which is now bridged to the Rust host (see [`EXTENSIONS.md`](EXTENSIONS.md#host-imports-rust--js)); they never import `node:child_process` themselves. |

The `@earendil-works/*` specifiers are pi's own APIs rather than Node
ones, so they have their own document: [`SDK_MODULES.md`](SDK_MODULES.md)
lists what each virtual module implements, which names are documented
gaps, and every divergence.

## Deliberate divergences from Node

| Divergence | Why |
|---|---|
| `fs.cp` / `cpSync` / `promises.cp` follow the **synchronous** node implementation only. | Node ships two of these (`cp-sync.js` and `cp.js`) and they disagree in three measured places. Two are behaviour: a *dangling symlink at the root* is `ENOENT` under `cpSync` and copies under `fsp.cp`; a *directory's mode* is reset to `mkdir & ~umask` under `cpSync` and preserved under `fsp.cp` (a file's mode is preserved by both). This host implements the synchronous one, so `fsp.cp` is wrong in exactly those two places. The third — the error envelope — is reproduced exactly, because an extension reading `err.constructor.name` or matching the message would break on whichever form it called. Asserted in `tests/fs_cp.rs::DIVERGENCES`. |
| `cpSync('f.txt/', dst)` succeeds where node answers `ENOTDIR`. | Node gets `ENOTDIR` from `lstat`, because the kernel refuses a trailing separator on a non-directory. The connector resolves a path through `Path::file_name`, which drops the separator before the syscall. It is shared by every `fs` member, and changing its resolution for one of them would move the ground under the other thirty. |
| A file rewritten through `writeFileSync` is a **new inode**, so a hard link made to it is severed. Node truncates in place and the two names keep sharing. | The connector writes to a temp file and renames over the target, which is why a failed write leaves the previous contents in place. Atomicity is a crash-safety property the extension cannot observe losing; the link count is one it can. Recorded rather than chased — see the `fs_pathops` test's `DIVERGENCES`. |
| `mkdirSync(path, {recursive: true})` returns `undefined`, Node returns the first created directory. | The bridge would need a second syscall per ancestor. |
| `accessSync` only checks existence. | See the table above. |
| A numeric `fs.open` / `FileHandle` `flags` carrying a bit this host cannot express is `ERR_INVALID_ARG_VALUE`; node passes the number to `open(2)` and takes the `EACCES` the kernel gives. | `OpenOptions` cannot carry an arbitrary `O_*` bitmask, and forwarding one would need `libc::open` in a `#![forbid(unsafe_code)]` crate. Deliberate: a bit that is not honoured is refused, not dropped. |
| Calling a method `FileHandle` does not have gives `TypeError: not a function`; node (V8) says `handle.fsync is not a function`. | The text is the engine's, and node's `FileHandle` really has no `fsync` — adding one would make `typeof fh.fsync === "function"` true where node's is false, which is a larger divergence than the message. |
| `readdirSync` returns name-sorted entries. | Deterministic tests; Node's order is unspecified. |
| `copyFileSync` ignores `COPYFILE_EXCL` / `COPYFILE_FICLONE`. | Always a plain overwrite copy. |
| `fs.createReadStream` reads the whole file up front (`fs.readFile`) and replays it, instead of opening a descriptor and reading lazily: `fd` is `null`, `options.fd` is ignored, `highWaterMark` only sizes the byte-mode chunks, and `destroy()` emits `close` synchronously. | The bridge is blocking and hands back no descriptor; buffering is what lets a listener attached a tick later still see the data, which is the same contract `child.stdout` / `child.stderr` already document. |
| `fs.createWriteStream` buffers every chunk in memory and flushes once on `end()` (a single `fs.writeFile` / `fs.appendFile`), where Node opens a descriptor and writes incrementally: `write()` and its callback only mean "the bytes are buffered", `bytesWritten` counts accepted bytes, `write()` always returns `true` (so `drain` never fires), `open`/`ready` are announced optimistically (a flush failure arrives later as `error`), `finish` / the `end()` callback / `close` are the only "on disk" signals, only the `w` and `a` flags exist, and `cork`/`uncork` are no-ops. A failed flush reports through both the `error` event and the `end()` callback's argument. | The bridge takes the whole payload in one base64 hop and hands back no descriptor, so there is no incremental write to acknowledge and no backpressure to signal; buffering until `end()` is the write-side mirror of `ReadStream`'s replay. |
| `process.env` is a read-only snapshot; assigning to it stays in JS. | The bridge cannot mutate the host process environment. |
| `process.version` is `"v0.0.0-pi-rust"`, not a Node version. | There is no Node here; version-gated feature checks take the conservative branch. |
| `process.stdout.write` / `stderr.write` go to `host_log`, not the real streams. | The `pi` process owns stdout (`--rpc` speaks JSON-RPC on it); an extension must never write raw bytes there. `isTTY` is `false`. |
| Reading a file without an encoding returns a `Buffer` (correct), but `Buffer` lacks the numeric `readUInt32BE` / `writeUInt32LE` / `fill`-with-pattern families. | Out of the subset the ecosystem uses so far. |
| `util.inspect` matches Node's layout (`breakLength` 80, `compact` 3, the array column grouper, the single-line boundary quirk) except for two engine rows: a **settled** promise prints as `Promise { <pending> }`, and under `showHidden` a generator function's `prototype` renders as `{}` rather than `Object [Generator] { [Symbol(Symbol.toStringTag)]: 'Generator' }`. | Both are V8 promise hooks (`getPromiseDetails`) and a V8 toStringTag on generator prototypes. QuickJS exposes neither, and inventing a value would be a worse lie than the honest "pending". |
| `util.styleText` always emits ANSI codes; it does not consult `process.stdout.hasColors` (there is no TTY in the embedded engine). | Pass `{validateStream: false}` for Node-identical bytes; the codes are what the evals reporters consume. |
| `util.TextDecoder` ignores `{stream: true}` and `fatal: true`; decoding never throws on malformed input. | Streaming would need a per-instance byte buffer; non-fatal decoding matches Node's default. |
| `node:zlib`'s gzip/deflate **encoder** produces `miniz_oxide`'s bit stream, not zlib's, so the compressed bytes differ from Node's for the same input even though both decode to the same bytes. This is a property of every DEFLATE implementation: the format does not fix which matches an encoder picks. Two header bytes differ from Node's darwin build: gzip writes `OS = 0xFF` ("unknown", the honest answer for a host that is not zlib) where zlib 1.3.1 writes 19, and the zstd frame header carries no pledged content size because the `zstd` crate's `Encoder` exposes no way to set one. Every *decode* is identical, and every error `code` matches. | Byte-identity with zlib's C encoder was never a contract — it held while the encoder was hand-written and deliberately mimicked zlib's greedy matcher, but it constrains nothing a caller can observe. `miniz_oxide` is the format's reference Rust implementation and the one the browsers ship; keeping a second implementation in-tree to preserve an unobservable byte-for-byte coincidence is the worse trade. |
| `kill()` on a `spawn`ed child always sends SIGKILL and ignores its signal argument; a `timeout` also reports `signal: "SIGKILL"`, where Node uses SIGTERM. The error still carries `code: "ETIMEDOUT"` / `status: null` / `killed: true`, like Node. | The host owns one kill primitive; a portable per-signal path would need `libc::kill` on unix and a Windows equivalent. |
| The buffered forms (`exec*` / `*Sync`) stop draining a pipe shortly after the direct child exits instead of waiting for EOF, so output written by a *grandchild* that inherited the pipe (`sh -c "sleep 5 & echo hi"`) is not waited for, and may be truncated. Node blocks until the pipe closes. | The reader threads are bounded so a grandchild cannot pin the host past its deadline. The direct child's own output is always captured: the reader only gives up after 250 ms of no EOF. |
| Every `node:child_process` child is bounded by the host per-call timeout (5 s normally, 300 s in interactive mode); a child that outlives it is killed and reported as `killed` / `signal: "SIGKILL"`. | This is what stops a runaway extension from hanging `pi` — the same ceiling `pi.exec` / `host_exec` enforce. Nothing in the shim can raise it: an `options.timeout` on the buffered forms only kills the child *earlier*, where `pi.exec`'s explicit `options.timeout` raises the host ceiling for that call (LUM-1116). |
| `spawn`'s `options.signal` and the `AbortSignal` families of the buffered forms are ignored. | `pi.exec` honours `options.signal` (LUM-1116) through a dedicated host cancel op; the `node:child_process` bridge has no per-call cancel channel yet. `AbortController` / `AbortSignal` themselves *are* available (polyfilled by the shim), so an extension can still `kill()` on abort itself. |
| `spawn` pipes are fully buffered host-side; `maxBuffer` does not apply to `spawn` — it applies to the buffered forms and to the callback-less `exec` / `execFile`, but Node does not enforce it on `spawn` either. | The reader tasks must always drain so the child never blocks on a full pipe; enforcing a cap on a live stream would mean dropping bytes an extension can still observe. |
| `stdio: "inherit"` replays the captured output through the log-backed `process.stdout` / `stderr` after the child exits, instead of handing the real terminal to the child. | The `pi` process owns stdout (`--rpc`); a raw passthrough would corrupt the protocol. `spawnSync(…, {stdio: "inherit"})` therefore returns `stdout: null`, like Node. |
| `child.stdin` (default for `spawn`) is a write-only pipe with no backpressure; `"inherit"` stdin is `/dev/null`. | Bytes travel through `child_process.stdinWrite` / `stdinEnd` to one writer task. |
| `readline` splits lines immediately instead of waiting out Node's 100 ms `crlfDelay`, so a bare `\r` is a break at once. | The host has no timer surface for the shim to schedule the delay on, and immediate splitting is what every reader actually wants. |
| `readline.createInterface()` with no `input` asks through the session UI dialog instead of Node's `process.stdin`, and `terminal: true` throws `ERR_READLINE_TTY_UNSUPPORTED`. | There is no TTY in the embedded engine and the host owns stdin; a raw-mode interface that can never read a keystroke would be a lie, and the UI dialog is the real prompt channel (`ctx.ui.input`). |
| `Object.keys(net)` is six names where Node has seventeen, and `BlockList`'s prototype is complete while the module object is not. | The missing eleven are outbound TCP, which is a gated host operation. `createConnection` / `connect` are present and throw; the rest are not handed out at all. |
| `net`'s ESM `default` **is** the module object, where Node's is not. | Every Rust-owned module here publishes `default` as the module object itself; `node_path.rs` and `node_url.rs` assert the same convention. |
| `addSubnet` accepts an integer-valued prefix Node crashes on (`-0`, `1e2`, `1n`). | Node reaches a V8 `CHECK` and aborts the process; returning the rule is strictly better than aborting. |
| `module.createRequire` resolves only the bridged virtual modules — a path that exists on disk still throws `MODULE_NOT_FOUND` — and `builtinModules` / `isBuiltin` report the bridged set (`isBuiltin("node:stream")` is `true` since the sixth round, `isBuiltin("node:http")` is still `false`). | The virtual-module boundary is the sandbox; reporting Node's full builtin list would promise resolutions that fail. |

## Not bridged (frontier)

Importing these modules fails with the readable error
`unsupported import "node:x" in pi extension: available virtual modules are …`.
A row that names a *family* (`crypto.createHmac`, `crypto.createHash`)
means the module imports fine but those names are absent, so the failure is a
plain "undefined is not a function":

| Builtin | Why it is missing | What it would take |
|---|---|---|
| `module.register` and `async_hooks.createHook` (1 corpus reference each) — **the last two names in the whole corpus this host does not publish** | `register` is node's *async* hook loader: its hooks run on a dedicated loader thread and may await. This host's loader callback is synchronous, so a promise dropped into it resolves to nothing — a real implementation needs a context-owning thread, which is a different mechanism, not more glue. Its only corpus reference is synckit's `module.register(pnpLoaderPath)` (`synckit/lib/index.js:38`), guarded by `pnpLoaderPath && MODULE_REGISTER_SUPPORTED` — `pnpLoaderPath` is set only under Yarn PnP, and the call sits inside a `worker_threads` worker, a construct this host does not provide; the reachable part of the same code path already fell over earlier. `createHook`'s one reference is `pi-lens`'s `installHandleTracker()`, behind `DEBUG_HANDLES_ENABLED` — a debug-only handle-leak tracker whose callbacks would have to fire around Rust-side async work; a partial implementation would make it report "no leaks", which is worse than the clear absence its feature-detection would otherwise observe. | `register`: a loader thread that owns a `Runtime` and awaits hook answers, or a documented verdict that sync `registerHooks` covers every corpus consumer (it now does — the code that used to fall back to `register` is guarded behind PnP and `worker_threads`). `createHook`: the same thread context `register` would need, for a debug-only tracker. Until then absence is the honest answer. |
| `node:module`'s disk resolution (`require` of a real path, `findSourceMap`) | The virtual-module sandbox deliberately stops at the bridged set; `createRequire` / `Module` / `builtinModules` / `enableCompileCache` / `_nodeModulePaths` themselves **are** bridged (LUM-1129). | A deliberate decision to widen the sandbox (e.g. require-from-`node_modules`-only); `doom-overlay/doom-engine.ts` would then load its local CJS blob. |
| `node:http`'s client half (`get` / `request` / `Agent` / `globalAgent` / `ClientRequest` / `OutgoingMessage`) | The **server** half **is** bridged (Rust-owned fragment over `tiny_http 0.12`, eighth round — see the `node:http` section). What is left is outbound HTTP, which the `fetch` global already answers on the same `Capability::Http` axis; the names are published and throw `ERR_PI_HTTP_CLIENT_UNSUPPORTED`. | Nothing structural: a second client over the workspace's `reqwest` stack, if an extension ever needs Node's exact client API rather than `fetch`. |
| `node:stream` (callback half) / `node:worker_threads` | `node:stream` **is** bridged (Rust-owned fragment, sixth round), `pipeline` / `finished` and their `node:stream/promises` subpath included — only `addAbortSignal` is still a named throw — and `node:worker_threads` (P2-G, rquickjs `AsyncRuntime`) is the frontier. | See `docs/PLUGIN_ECOSYSTEM_LIB_MAP.md` §2.8. |
| `node:zlib`'s streaming and async surface (the eleven classes, their `create*` constructors, `deflate` / `gzip` / `unzip` …, `unzipSync`'s header sniffing) and the Brotli family | The nine synchronous entry points and all 106 published constants **are** bridged (see the `node:zlib` section). What is left is the half that needs the event loop, plus a Brotli codec this host does not bundle. | The same event-loop integration the `stream` row needs; Brotli would need a crate the offline registry does not carry. |
| `node:net`'s outbound TCP (`Socket`, `Server`, `createServer`, `SocketAddress`, the auto-select-family accessors) | Address classification and `BlockList` **are** bridged (see the `node:net` section); what is left is the eleven names that open a connection, which is a gated host operation. `createConnection` / `connect` are exported so the import shape matches, and throw a message naming the host. | A blocking-socket op with a capability gate, plus the event loop integration the `stream` row already needs. |
| key-based WebCrypto (`importKey`, `encrypt`, `decrypt`, `deriveBits`, …) / key objects (`createPrivateKey`, `createPublicKey`, `createSecretKey`, `KeyObject`) / curve + prime generation (`getCurves`, `generatePrime`, `generateKeyPairSync`, …) / X.509 (`X509Certificate`) | One-shot digests, HMAC, the AES block ciphers (`Cipheriv` / `Decipheriv` / `createCipheriv` / `createDecipheriv` / `getCiphers`) and **RSA PKCS#1 v1.5 signing** (`Sign` / `Verify` / `createSign` / `createVerify` / `sign` / `verify`) **are** bridged — the ciphers on `aes` / `cbc` / `ctr` / `aes-gcm`, signing on `rsa`. What is left needs a key-object model and a curve / X.509 backend, and a wrong result would be worse than a clear failure. **The gap is gated, not prose-only**: `tests/crypto_surface.rs` records Node v24.16.0's 70 `node:crypto` exports and asserts the host's missing set is *exactly* the 34-name list pinned there, so a bridged name or an invented export fails the build. The offline registry carries the primitives (`p256` / `p384` / `ecdsa` / `ed25519`, `argon2`, `pkcs8` / `spki` / `der`), so closing the gap is a scope decision, not a dependency one. | Add the key-object model, the curve / prime generators and X.509, deleting each bridged name from `tests/crypto_surface.rs`'s `UNBRIDGED` list as it lands. |
| `readv` / `writev` on a **raw descriptor** (`fs.readvSync(fd, …)`) | `FileHandle.readv` / `writev` **are** bridged (they fan out over the existing `fs.read` / `fs.write` ops, plan P6e). What is left is the `fs.readvSync` / `fs.readv` / `fs.writevSync` / `fs.writev` entry points on a bare number, which would need one op that takes a list of buffers — and the JSON bridge carries one payload per call, so a real vectored syscall is the only correct answer and that is a `libc::readv` / `libc::writev` `unsafe` call. | A `libc::readv` / `libc::writev` binding in `pi-extensions-ffi`, which is the crate whose job is to hold that one `unsafe` step; the op itself would still be Rust. |
| `os.cpus()`, `os.totalmem()`, `os.networkInterfaces()` | Machine topology has no consumer yet; inventing numbers would be worse than failing. | Straightforward `sysinfo`-style additions when needed. |
| `process.argv`, `process.execPath`, `process.kill` | The host owns the process; extensions must not steer it. `process.stdin` **is** published — as a readable that has already ended, which is what a stdin-less node process hands out — because a package that attaches a listener should not crash on `undefined`. | Probably never for the three that steer the process. |
| the `assert` global | Engine-level globals QuickJS does not ship (`TextEncoder` / `TextDecoder` are now polyfilled from `node:util` and installed globally, `AbortController` / `AbortSignal` by the extension shim for `pi.exec` cancellation — see [`EXTENSIONS.md`](EXTENSIONS.md#host-imports-rust--js)), and `atob` / `btoa` / `crypto` / `URLSearchParams` / `URL` are polyfilled by the shim now (LUM-1159, LUM-1177) — see [Globals](#globals). | `node:assert` **is** bridged as a module (see [`node:assert`](#nodeassert)) — Node does not publish it as a global either, so there is nothing to install. `fetch` **is** bridged (LUM-1135): `fetch` / `Headers` / `Request` / `Response` are backed by the `host_fetch` import over the host's `reqwest` stack, so the repo's own `.pi/extensions/import-repro.ts` runs (see [`EXTENSIONS.md`](EXTENSIONS.md#fetch-global)). |

The upstream examples are the compatibility yardstick: the test
`upstream_node_imports_are_all_bridged_or_documented`
(`tests/node_builtins.rs`) scans `.pi/extensions/` and
`packages/coding-agent/examples/extensions/` for `node:*` imports and
fails unless every specifier is either bridged or listed above — so this
table and the shim cannot drift apart silently.

`node:tls` and `node:http2` left this table when they landed (see their
sections above): `node:tls` on `rustls` through the existing connection loop,
`node:http2` on the `h2` crate. What remains here is the loader-hook row and
the sandbox rows.

Rows closed since this table was written, in the round that added the
polling watchers and the test runner: `fs.watchFile` / `fs.unwatchFile` (a
`StatWatcher` over the existing `fs.stat` op plus a timer) and `node:test`
(the runner in `src/runtime/builtins/test.rs`, which runs the tests a file
declares rather than merely linking the import). `node:sqlite`, `node:tty`,
`node:console`, `node:querystring`, `node:util/types`,
`node:diagnostics_channel` and `node:stream/web` landed in the same round and
are documented above rather than here.

Two rows this table used to carry are now closed: `node:zlib`'s
gzip/deflate family (LUM-1131, see the `node:zlib` section) and the zstd
family (LUM-1125). `crypto.createHmac` (LUM-1181) is closed too — only the
key-based WebCrypto half of that row remains, and it is now listed on its
own. Two rows have narrowed: `node:zlib` to its streaming, async and Brotli
halves, and `node:net` to outbound TCP (see the `node:net` section) —
address classification and `BlockList` are bridged and differential-tested.
`node:fs` narrowed twice more since: the descriptor family (P6c/P6d), then
`FileHandle` / `Dir` (P6e, which closed `fs/promises.open` — the head of the
member gap list for twenty-five rounds), then the `link` / `truncate` /
`fchmod` cluster (P6i, which closed `linkSync` — 7 corpus references, the
largest single member left on `std::fs`), then `fs.cp` (P6j — the last
unbridged member, and the only one that is not a `node_call` op because
`options.filter` is a live JavaScript predicate that cannot cross the JSON
channel; see [`PLUGIN_ECOSYSTEM_LIB_MAP.md` §2.36](../../docs/PLUGIN_ECOSYSTEM_LIB_MAP.md)).
What is left on `fs` is `fs.watchFile` / `fs.unwatchFile` and vector-io on a
bare descriptor number.

## Adding a new op

Module surfaces are moving from the JavaScript prelude into Rust, so pick
the owner first: a **pure algorithm** (encoding, hashing, path/URL maths,
comparison) belongs in Rust, next to the module registry; only a surface
whose body is a class hierarchy with no host side effect stays JavaScript,
and then as a snippet Rust owns and assembles.

1. `crates/pi-extensions/src/runtime/builtins/` — for a module whose values
   are computed in Rust, add `<module>.rs` holding a `VirtualModule`
   (`specifier`, `aliases`, `exports`, `install_script`) and register it in
   `registry()`. `path.rs` is the worked example. The export list is
   checked against what the install script actually published on every
   boot, so a name added to one and not the other is a load error rather
   than a runtime `undefined`. The module object lands in
   `globalThis.__pi_virtual_modules`, which the prelude builds and the host
   seals once the Rust modules have published.
2. `crates/pi-extensions/src/host.rs` — for a module that needs the
   operating system, add an arm to `node_call(op, args)`, returning a JSON
   value or `NodeError::io(..)`/`NodeError::invalid(..)`, and an arm to
   `op_capability` (the match is total on purpose: a new op that forgets its
   capability must fail the build rather than ship ungated). A module that
   needs no syscall keeps no arm — do not add one just to have one.
3. `crates/pi-extensions/runtime/prelude.mjs` — still the home of the
   surfaces that have not moved yet: wrap the value in the matching module
   object (`__pi_fs_module`, `__pi_os_module`, …) and add the specifier to
   the `globalThis.__pi_virtual_modules` literal if it is a new module. Do
   not freeze that object; the host seals it after the Rust modules have
   published into it.
4. `crates/pi-extensions/tests/node_builtins.rs` — extend the probe tool in
   the relevant test; assert on the returned `details` object and, where it
   matters, on the real filesystem afterwards.
5. Update the tables in this file.
