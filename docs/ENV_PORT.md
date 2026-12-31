# Env layer port: `pi-durable::env` and `pi-env`

Ports `packages/durable/src/env/**`, `packages/durable/src/testing/env-conformance.ts` and `packages/env`.

## 1. `pi-durable::env` (`crates/pi-durable/src/env/`)

| TS | Rust | Notes |
| --- | --- | --- |
| `env/index.ts` | `env/mod.rs` | `ExecutionEnv = FileSystem + Shell` (blanket impl). Errors are values: `Result<_, FileError>` / `Result<_, ExecutionError>`. |
| `env/decode.ts` | `env/decode.rs` | `encoding_rs` replaces `TextDecoder` (same WHATWG replacement rule); `StreamDecoder` drops a leading BOM itself. |
| `env/line-scan.ts` | `env/line_scan.rs` | `LineScanner::new(start, end) -> Result`. |
| `env/node.ts` | `env/local.rs` | `NodeExecutionEnv` is `LocalEnv`; `LOCAL_ENV_ID = "node:local"`. tokio fs and `tokio::process`; process groups killed with `nix::killpg` (unix) or `taskkill` (other); the crate stays `#![forbid(unsafe_code)]`. |
| `env/node-watch.ts` | `env/watch.rs` | Snapshot-diff watcher driven by the `notify` crate (inotify, FSEvents, polling mode); one background thread per watcher, `close` joins it so no callback starts afterwards. The scan logic is shared in shape with the `pi-env` daemon's `watch.rs`. |
| `testing/env-conformance.ts` | `testing/env_conformance.rs` | `env_conformance_cases` / `run_env_conformance`, same case names. Provider = `EnvProvider` trait. |
| `test/env-node.test.ts`, `env-node-spill.test.ts` | `tests/env_node.rs` (38 tests) | |
| `test/env-node-conformance.test.ts` | `tests/env_node_conformance.rs` | Suite twice (native and polling watches), watch limits, 2.5 MiB chunked read, FIFO. |
| `test/env-line-scan.test.ts` | `tests/env_line_scan.rs` | 5000 random seeds, same PRNG. |

New dependencies of `pi-durable` (all already in `Cargo.lock` or pinned workspace versions): `notify =8.2.0`,
`encoding_rs =0.8.35`, `tempfile =3.27.0`, `uuid`, `nix =0.29.0` (unix, features `signal`, `fs`), tokio feature
`process`. None has a build script that downloads or executes external code.

### Deviations

- `ShellExecOptions.timeout` (seconds, float) is `timeout_ms: Option<u64>`. `Some(0)` or more than 2147483647 ms is
  `Invalid timeout`; the timeout message stays `timeout:<seconds>`.
- `exec` takes `ShellCommand::{Line, Argv}`; `ShellExecOptions.env` is a `HashMap`; `on_output` is
  `Arc<dyn Fn(&str, &Context, &ShellOutputInfo)>`. A panicking callback maps to `callback_error` (TS: a throw).
- `CreateDirOptions::default()` has `recursive: true` (TS default). `remove` of a directory without `recursive` fails
  with `unknown` and the same message as Node's `ERR_FS_EISDIR`.
- `FileSystem::cwd` is a getter; `cwd` is fixed at construction. `FileSystem::list_files` has a default that fails
  with `not_supported` (TS: optional method). `LocalEnv` does not implement it, as in TS.
- `FileSystem::cleanup` and `Shell::cleanup` share a name; `LocalEnv` implements both as "kill running commands".
- New option `LocalEnvOptions::temp_dir` (base of temp dirs); the TS test for a failing spill overrides
  `createTempFile`, the Rust test points `temp_dir` at a missing path.
- No `statfs` probe for network file systems in watches (needs `unsafe`); polling is chosen on Windows or with
  `WatchOptions::mode`.
- `read_text_file` is `from_utf8_lossy` over the bytes (keeps a BOM, like `readFile(..., "utf8")`).
- `window` is ignored by `LocalEnv`, as in TS.
- The `storage::jsonl::fs::FileError` type (two codes) is separate from `env::FileError`; they were not merged.

### Skipped TS tests

- Mocks of Node internals: sync via `FileHandle.prototype` spy (flush closes the handle / EIO), pending-read abort via
  read spy, spill write backpressure via `createWriteStream` mock. Replaced where possible: an already-aborted
  `read_line` leaves the bytes unconsumed; a descendant writing inside the exit grace window is still spilled.
- Windows-only and platform-spoofing cases: legacy WSL bash via `process.platform` override, taskkill spawn error,
  detached-descendant settle on Windows.
- Node-binary commands (`process.execPath -e ...`) were rewritten with `printf`, `head`, `tr`.
- `env-truncate.test.ts` tests `truncate.ts`, not the env; `truncate.rs` already has its own tests.
- Invalid-argument cases that the Rust types rule out: negative or fractional read offset/length, fractional line
  numbers, NaN/negative truncate size and timeout, negative `maxEntries`.

## 2. `pi-env` (`crates/pi-env`)

| TS (`packages/env`) | Rust |
| --- | --- |
| `src/connection.ts` | `src/connection.rs` (frame protocol, `PI-ENV <token>` sync, 5 s ping, 30 s silence, 60 s start timeout, reconnect on next request) |
| `src/remote-env.ts` | `src/remote_env.rs` (`RemoteExecutionEnv: FileSystem + Shell`) |
| `src/ssh.ts` | `src/ssh.rs` (system `ssh` through `tokio::process`: host keys, platform probe, deploy by SHA-256 name, launch) |
| `src/terminal.ts` | `src/terminal.rs` |
| `src/watch.ts` | `src/watch.rs` (reconnect emits `overflow`) |
| `src/list-files.ts` | `src/list_files.rs` |
| `src/errors.ts`, node:path use | `src/errors.rs`, `src/paths.rs` (posix/win32 rules, `file://`) |
| `daemon/**` (Rust, std threads) | `src/bin/pi-env-daemon/**`, binary `pi-env-daemon`, logic unchanged |
| `README.md`, `docs/{protocol,semantics}.md` | copied to `crates/pi-env/` |
| `test/{remote,terminal,old-daemon}` | `tests/remote.rs`, `tests/terminal.rs`, `examples/old_daemon.rs` |
| `test/conformance.test.ts` | `tests/conformance.rs` (shared suite with `list_files` on, against a local daemon over pipes) |
| `test/differential.test.ts` | `tests/differential.rs` (60 random op sequences x 25 steps against `LocalEnv`, FIFO/device reads, non-UTF-8 names, `read`/`bash` tool results of `pi-durable::tools` on both) |

Deviations: the crate is `edition = "2024"` (daemon uses let-chains); `build.rs` is replaced by
a `VERSION` constant (`1.3.0`, the package version; `hello.version` reports it); `ignore` is `=0.4.33` like upstream, so
`list.rs` calls `WalkBuilder::current_dir` and the git global excludes file is looked up relative to the listed
directory; `packaged_daemon` looks in
`$PI_ENV_DAEMON_DIR` or `bin/pi-env-<platform>-<arch>/pi-env` next to the executable; `libc =0.2.189`, `windows-sys`,
`sha2`, `hex`, `base64`, `uuid` are the pinned versions already in the lock file.

Skipped: `ssh.test.ts` and `ssh-external.test.ts` need sshd (pure logic rewritten as unit tests: argument
validation, host key accept/forget, launch quoting, probe parsing, content naming); `CHANGELOG.md`, `package.json`, vitest and tsconfig files.

## 3. `pi-chord`: `["m", ...]` reorder op

See `docs/DURABLE_PORT.md` caveat 2. `Op::Reorder` / `WireOp::Reorder` with `new[i] = old[perm[i]]`, wire
codec (inline path, id reference, omitted path), validation messages as in TS, `apply` and `apply_immutable`.
Rust `diff` never emits `m` (JSON values have no identity; it emits an equivalent splice that TS replays).
