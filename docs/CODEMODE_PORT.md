# Codemode port (`pi-codemode`)

Rust port of the TypeScript package `packages/codemode` (`@earendil-works/pi-codemode`): sandboxed
JavaScript where the only capability is calling injected tools. The crate is
`crates/pi-codemode`. The `codemode` built-in tool of the coding agent is a thin layer on top, in
`crates/pi-coding-agent/src/codemode_tool.rs`.

## Design

A script is an async function body. It sees `tools.<name>(args)`, `ALL_TOOLS`, `text()`,
`image()`, `exit()`, `console.*`, `store()`/`load()` and configured globals, and nothing else: no
timers, `fetch`, `process`, `require`, or modules (`rquickjs-core` ships none of them, and no module
loader is installed).

Three parts, as in the original:

1. **Prelude** (`src/runtime/prelude.js`). The JavaScript the VM evaluates before the script. It
   is generated from `prelude-source.ts` (the template literals are expanded; nothing else is
   changed). It freezes the built-ins, builds `tools`, the output helpers, `store`/`load`, the
   global namespaces, and reports to the host through one closure, `bridge`. All the sandbox
   guarantees that are about JavaScript (frozen intrinsics, close-match errors for missing tools,
   output and store limits, image validation, error text) therefore behave exactly like the
   original, because they are the same code.
2. **VM driver** (`src/runtime/vm.rs`). Creates a QuickJS runtime and context, sets the memory
   limit, stack guard, and interrupt handler, evaluates the prelude, evaluates the script as
   `(async (tools, console) => {<code>\n})` (so line numbers match the script), and drains
   promise jobs by hand, in batches of 50 between interrupt polls (so `while (true) await null`
   can be interrupted). It speaks only the protocol of `src/runtime/protocol.rs`.
3. **Host** (`src/runtime/execution.rs`). Owns everything the script must not influence: the tool
   table, call records, output, the deadline, the caller's abort signal, and the decoding of what
   the VM reports. It does not know where the VM runs; a `VmLauncher` decides.

Where the VM runs is the only difference between the sandboxes:

| Rust | TypeScript | VM runs |
| --- | --- | --- |
| `CodemodeSandbox::host` (`runtime/host.rs`) | `CodemodeSandbox` (worker thread) | own OS thread per execution, stopped through an atomic interrupt flag |
| `CodemodeSandbox::inline` (`runtime/inline.rs`) | `InlineCodemodeSandbox` | the thread that polls the execution, bounded by an interrupt budget |
| `CodemodeSandbox::remote` + `serve_codemode_remote` (`runtime/remote.rs`) | `RemoteCodemodeSandbox` + `serveCodemodeRemote` | behind an exchange function; output is batched, one call per exchange |
| `CodemodeSandbox::with_launcher` | `CodemodeSandboxBase` | anything implementing `VmLauncher` |

### Event handling

Everything the VM reports (`VmEvents::message`, `failure`) is queued on an unbounded channel and
handled in order by one pump task per execution. This replaces the `queueMicrotask` of the inline
launcher and has the same purpose: host code (tool calls, `finish`, disposal) never runs inside a
VM callback and never re-enters a VM that is still running. Tool calls are tasks; their results
come back through the same queue, so every state change happens in the pump (or under the state
mutex in `deliver`).

Order matters in two places and is preserved:

* A tool or global closure runs at the moment its call reaches the host, in the order the script
  made its calls; only the future it returns runs concurrently. An unawaited `attach("x")` therefore
  still runs before the script settles.
* The remote server polls each exchange once where it is created (`poll_once`), so the synchronous
  part of an exchange (delivering messages) happens in VM order, like a function call in the
  original. Without this, a lazy future could deliver `done` before an earlier `call`.

### Termination and limits

* Deadline: a timer task sends a `timeout` failure. `Deadline::{Default, Infinite, After}` replaces
  `timeoutMs` (`Infinity`).
* Abort: `AbortSignal` (a cancellation token with an optional reason) replaces `AbortSignal`; the
  reason becomes the error message, default `Execution aborted`. Dropping the `execute()` future
  aborts the execution (no TypeScript counterpart).
* Memory: `Runtime::set_memory_limit`; overruns throw `InternalError: out of memory` in the script.
* Stack: QuickJS's stack guard turns deep recursion into a catchable `RangeError`. Host thread:
  4 MiB guard on a 16 MiB thread. Inline: 1 MiB guard (`InlineOptions::max_stack_size`) for the
  2 MiB tokio worker stack. About 1.4 KB per call frame in an unoptimized build, much less in a
  release build.
* Interrupt budget (inline/remote): the polls of the interrupt handler are counted across the whole
  execution; past the budget the script is interrupted and the result is `kind: timeout` with
  `Execution exceeded its interrupt budget of N`. QuickJS-ng polls every 10,000 opcodes, so the
  default of 100,000 is about 3 s of pure computation in an unoptimized build.
* A tool future whose call was cancelled gets `TOOL_CANCEL_GRACE` (1 s) to finish and is then
  dropped. In TypeScript an abandoned promise is garbage collected; a Rust future would otherwise
  leak its task.
* A tool that panics fails its call with `Tool failed: ...` instead of leaving the script waiting.

### Results and errors

`CodemodeResult { outcome: Result<CodemodeCompleted, CodemodeError>, output, calls, during }`
mirrors the TypeScript union (`ok: true | false`). `CodemodeError.kind` is
`script | timeout | aborted | sandbox`, with the same meaning. Script errors carry `name`,
`message`, and a V8-like `stack` (`Name: message\n    at ...`, prelude frames removed). A payload
the host cannot decode (for example a script that patched a built-in) fails the execution as a
`sandbox` error, `Sandbox bridge broken: ...`, with the same texts.

### Deterministic runs (`start`)

Same contract as the original: the same script, start time, seed, tools, globals, and store,
answered with the same results in the same `seq` order, make the same calls and output. The caller
answers each call with `CodemodeRun::deliver(seq, now, id, outcome)`; the VM applies results
strictly in `seq` order and buffers early ones; the host sees `started(fingerprint)` before the
script runs and `idle(seq, issued)` after each drain; `during` reports where a script that ended
itself was.

## TypeScript to Rust mapping

| TypeScript | Rust |
| --- | --- |
| `index.ts`, `portable.ts` exports | crate root, `portable` module |
| `identifier.ts` `toCodemodeIdentifier` | `to_codemode_identifier` |
| `source.ts` `parseCodemodeSource`, `CODEMODE_SOURCE_GRAMMAR` | `source.rs` (same functions, same error texts) |
| `declarations.ts` `renderDeclarations`, `schemaToType`, `renderToolSignature`, `renderToolSample`, `renderToolOutputType` | `declarations.rs` over `serde_json::Value` schemas; `ToolDeclaration` stands for `Pick<CodemodeTool, ...>` |
| `types.ts` | `types.rs` (`CodemodeTool` is built with `new`/`sync` and `with_*`; `execute` returns `Result<Option<Value>, String>`, `None` is `undefined`) |
| `runtime/protocol.ts` | `runtime/protocol.rs`, serde types; absent options are omitted (not `null`) and `HostToVm` carries `type: "result"`, as in TS (`tests/remote_wire.rs`) |
| `runtime/prelude-source.ts` | `runtime/prelude.js` plus the limit constants in `lib.rs` |
| `runtime/vm.ts` `startVm` | `runtime/vm.rs` `start_vm`, `VmSession` |
| `runtime/execution.ts` `Execution`, `CodemodeSandboxBase` | `runtime/execution.rs` `Execution`, `CodemodeSandbox` |
| `runtime/host.ts`, `runtime/worker.ts` | `runtime/host.rs` (thread; no separate worker entry) |
| `runtime/inline.ts` | `runtime/inline.rs` |
| `runtime/remote.ts` | `runtime/remote.rs`; wire form of `RemoteReply` is `{"type":"result",...}` / `{"type":"stop"}` / `null` (custom serde), `RemoteMessage::Failure` is `{"type":"failure","error":...}` |
| `wasm.ts`, `cloudflare.ts`, `cloudflare-modules.d.ts` | not ported, see below |
| `CodemodeToolContext.signal` | `ToolContext.signal` (`CancellationToken`) |
| `CodemodeSandboxOptions.acquireWorker`, `onWorkerStarted` | `HostOptions.acquire_worker`, `on_worker_started` |

Coding agent (`packages/coding-agent/src/extensions/codemode`):

| TypeScript | Rust (`pi-coding-agent/src/codemode_tool.rs`) |
| --- | --- |
| `createCodemodeTool`, `createCodemodeToolDefinition` | `CodemodeAgentTool` (`AgentTool`) |
| `createCodemodeDescription` (catalog, budget, deferred, guidelines) | `create_codemode_description` |
| `toCodemodeDeclaration`, `getCodemodeCallableTools` | `to_codemode_declaration`, `callable_tools` |
| `executeCodemode` (formatting, truncation, temp files, header) | `CodemodeAgentTool::run`/`finish`, `format_output`, `join_adjacent_text`, `truncate_output`, `save_images` |
| `searchTools`, `describeTool` globals | same names, over `tool_search::bm25_rank` |
| `createCodemodeExtension` (registered inactive) | `CodemodeExtension` (`DEFAULT_ACTIVE = false`) |
| `ctx.executeTool` | `NestedToolExecutor` (default `DirectExecutor`) |

## Deviations

Engine:

* **QuickJS-ng native instead of `quickjs-wasi`.** No wasm instance, no WASI shim. Consequences:
  * Error stack frames read `at <anonymous> (codemode.js:2:31)`; the first line is `Name: message`.
  * Messages that come from the engine (for example `unexpected token in expression: ';'`) are
    QuickJS-ng's, not the wasm build's.
  * The fingerprint reads `rquickjs-core 0.14.0, prelude <fnv1a>, deterministic 1, stack N, heap N,
    budget N|none` instead of `quickjs-wasi ..., quickjs ...`. The prelude hash also covers the
    deterministic shim and the bridge adapter.
* **Deterministic clock, randomness, and timezone are JavaScript shims** (`runtime/deterministic.js`).
  The wasm original controls the engine's WASI clock and `random_get`; a native engine has no such
  hook. The shim replaces `Date` (virtual `now`, `new Date()` and `Date.now()`; multi-argument
  constructor in UTC), `performance.now()`, and `Math.random()` (mulberry32 over the seed, two
  draws per double), aliases local-time getters and setters to their UTC variants, and fixes
  `getTimezoneOffset`, `toString`, `toDateString`, `toTimeString`. `toLocale*String` and
  `Date.parse` of strings without an offset still follow the host timezone. Random values differ from
  the TypeScript package (the pinned values in `tests/deterministic.rs` are this port's).
  `WeakRef` and `FinalizationRegistry` are not installed.
* **Bridge adapter.** The prelude calls `bridge(kind, a, b, c)` with primitives. A native function
  with mixed argument types needs engine lifetimes, so a four-line adapter, evaluated before the
  prelude freezes the built-ins, turns each call into one JSON array string. It also replaces lone
  surrogates with U+FFFD, which is what the wasm string conversion does.
* **`unsafe impl Send for VmSession`** (documented in `vm.rs`). `rquickjs` persistent handles are
  not `Send`; a session is only used by one thread at a time (a mutex, or a single thread).

API:

* **No separate worker entry or wasm loading.** `workerUrl`, `wasm`, `loadQuickJSWasm`, and
  `./worker` have no meaning for a native engine.
* **Errors of the API** (duplicate tool, invalid global, closed sandbox, bad `deliver`) are
  `Result<_, SandboxError>` instead of exceptions. A tool answer that JSON cannot hold (a `bigint`)
  cannot be built with `serde_json::Value`, so the "answer cannot be serialized" test has no
  counterpart.
* **Messages from an unknown transport** are typed (`VmToHost`), so the `unknown message from the
  worker` check does not exist; `done` messages with missing fields are reported as broken bridge.
* **`AbortSignal` reasons** are strings, not `Error` objects.
* **Timers** use tokio; `execute`/`start` must be called inside a tokio runtime.

Coding agent integration:

* **No `models.*` namespace** (classifiers, image models): the Rust agent has no model registry
  API for non-chat models.
* **No `outputSchema`/`structuredContent`**: `AgentTool` has neither, so every nested tool resolves
  to its text content.
* **No `describeNamespace`, no namespace grouping** in the description: the Rust tools carry no
  `ToolNamespace`.
* **`store()` is kept in memory per tool instance**, not appended to the session as
  `codemode-store` entries, so it does not follow session branches or survive a restart.
* **Nested calls skip the agent loop pipeline** (validation, `tool_call`/`tool_result` hooks,
  permission checks) unless the host passes a `NestedToolExecutor` that does that. The default
  calls `execute_with_context` with the session's `ToolContext` (cwd, abort, session).
* **Failed scripts** are `ToolError::Failure` (text and details kept; image blocks are dropped, as
  `ToolOutput` has no error flag).
* **Not wired into the agent.** The module is a boundary: nothing registers the tool yet
  (`interactive/**`, `rpc/**`, `print_mode.rs`, and `agent_session/**` are untouched). The MCP
  `codemode` exposure still behaves like `deferred` (`mcp/config.rs`, `mcp/mod.rs` comments say so)
  until the host registers `CodemodeExtension::create_tool` and activates it for such servers.
* Tool renderers, `--tools codemode` activation, and the `codemode.mode` setting (`on`/`only`) are
  not ported; `inline_budget`, `deferred`, and `guidelines` are options of the tool.

## Skipped, and why

* **`cloudflare.ts`, `cloudflare-modules.d.ts`, `examples/cloudflare`**: Cloudflare Workers
  (Durable Object, `CompiledWasm` import, Wrangler). There is no such runtime for a Rust crate.
  The remote protocol they implement is ported (`runtime/remote.rs`) and works over any transport
  that can carry its serde types.
* **`wasm.ts`** (`loadQuickJSWasm`) and the `quickjs-wasi` dependency: the engine is native.
* **`runtime/worker.ts`** as a separate entry: the VM thread is part of `host.rs`.
* **Worker-thread and Bun/Node process-lifetime tests** (`worker-lifetime.test.ts`): they mock
  `Worker.prototype.terminate`, Bun's `terminate()` semantics, and Node process exit. The Rust
  equivalents that make sense (admission, prompt settling while the VM spins, exit accounting,
  release on failure) are in `tests/host_lifetime.rs`. Not testable here: a failing thread
  constructor (`Failed to start worker` release path), and `raw-worker.ts`'s `watch:*` messages
  (Node-specific).
* **Hook for `acquireWorker` on wasm load failure**: there is no wasm load.

## Tests

`cargo test -p pi-codemode` (about 15 s, unoptimized):

| File | Port of | Notes |
| --- | --- | --- |
| `tests/sandbox.rs` | `sandbox.test.ts` | every behavior test on host, inline, and remote backends (150 tests) |
| `tests/declarations.rs` | `declarations.test.ts` | |
| `tests/source.rs` | `source.test.ts` | |
| `tests/portable.rs` | `portable.test.ts` | inline budget, remote batching/limits/stop/failure |
| `tests/deterministic.rs` | `deterministic.test.ts` | host and remote backends |
| `tests/deterministic_timezone.rs` | the timezone case | own binary: `TZ` is process-wide |
| `tests/host_lifetime.rs` | `worker-lifetime.test.ts` | thread host only |
| `tests/bridge.rs` | broken-bridge cases of `sandbox.test.ts`, `raw-worker.ts` | canned launcher; protocol serde round trips |
| unit tests in `src/` | | identifier rules |

The coding agent module has its own tests in `codemode_tool.rs`
(`cargo test -p pi-coding-agent --lib codemode_tool`).

The in-thread backends run with an interrupt budget of 5,000 so runaway scripts end quickly; the
output-limit test uses a larger one because validating 16 MB of image data in the prelude consumes
many polls.

## Dependencies

`rquickjs-core 0.14.0` (already in `Cargo.lock` for `pi-extensions`; features `std` and `parallel`
only), plus workspace `serde`, `serde_json`, `tokio`, `tokio-util`, `futures`. No new packages, no
lifecycle scripts. `pi-coding-agent` gains a path dependency on `pi-codemode`.
