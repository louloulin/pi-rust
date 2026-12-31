# `pi-extensions` — JS extension host for the Pi Rust port

> Stage 3 of [R2] in the LUM-981 / LUM-982 roadmap. This document is
> the Rust port's counterpart to
> [`packages/coding-agent/docs/extensions.md`](../../../../packages/coding-agent/docs/extensions.md);
> every event, UI request, and registration shape below maps to the
> TypeScript `ExtensionAPI` so existing pi extensions can run with
> almost no source change.

The host embeds a QuickJS runtime via [`rquickjs-core`] so JS / TS
extensions live **inside the agent's Rust process** rather than as
out-of-process WASM modules. Extension source is declared to the engine as
a module by the Rust loader (`crates/pi-extensions/src/runtime/`), and its
default export is called with the host's `pi` object.

```text
            ┌────────────────────────────────────────────┐
            │  pi-coding-agent (Rust)                    │
            │   ├── extensions::js_loader (Stage 3)      │
            │   └── pi_extensions::JsExtensionHost       │
            │          ├── AsyncRuntime + AsyncContext   │
            │          ├── host imports (Rust → JS)      │
            │          └── runtime/prelude.mjs (JS)      │
            └─────────────┬──────────────────────────────┘
                          │
                          ▼
            ┌────────────────────────────────────────────┐
            │  user extension source                    │
            │   (any .js / .mjs / .ts file on disk)     │
            └────────────────────────────────────────────┘
```

## Table of Contents

- [Quick Start](#quick-start)
- [Wire shapes](#wire-shapes)
  - [`pi` global (TS-side API mirror)](#pi-global-ts-side-api-mirror)
  - [Host imports (Rust → JS)](#host-imports-rust--js)
  - [`fetch` (global)](#fetch-global)
  - [Events](#events)
  - [UI requests](#ui-requests)
- [Loading extensions](#loading-extensions)
- [Timeouts & isolation](#timeouts--isolation)
- [Capability manifest (`manifest.json`)](#capability-manifest-manifestjson)
  - [`CapabilityScope` semantics](#capabilityscope-semantics)
- [Capability enforcement: what actually decides](#capability-enforcement-what-actually-decides)
  - [The staged rollout](#the-staged-rollout)
  - [Rollback](#rollback)
- [Exec risk tiers](#exec-risk-tiers)
  - [The two independent signals](#the-two-independent-signals)
  - [Named dangerous classes](#named-dangerous-classes)
- [Compatibility notes](#compatibility-notes)
  - [Headless `pi.registerShortcut`](#headless-piregistershortcut)
- [Examples](#examples)

## Quick Start

```rust
use pi_extensions::{
    DispatchOutcome, JsExtensionHost, ScriptedUiAnswers, ScriptedUiHandler,
};
use pi_protocol::ExtensionEvent;
use std::sync::Arc;

let ui = Arc::new(ScriptedUiHandler::new(ScriptedUiAnswers::default()));
let host = JsExtensionHost::with_handler(ui).await?;

host.load(
    pi_extensions::ExtensionEntry {
        source: std::path::PathBuf::from("./my-ext.js"),
        id: "my-ext".into(),
        label: None,
    },
    include_str!("./my-ext.js"),
).await?;

host.emit_event_with(&ExtensionEvent::SessionStart, Some("tui"), true, "/tmp")
    .await?;
```

A minimal `my-ext.js`:

```javascript
module.exports = function (pi) {
  pi.registerTool({
    name: "echo",
    label: "Echo",
    description: "Echo a string",
    parameters: { type: "object" },
    execute: function (args) {
      return { content: [{ type: "text", text: String(args.text) }] };
    },
  });
  pi.on("session_start", function (_event, ctx) {
    ctx.ui.notify("extension loaded", "info");
  });
};
```

## Wire shapes

### `pi` global (TS-side API mirror)

The shim installs a `globalThis.pi` whose shape mirrors the TS
`ExtensionAPI` at minimum surface. Every registration call that talks
back to the host invokes a host import (see below).

| Method                          | Maps to host import             | Notes                                                                |
|---------------------------------|---------------------------------|----------------------------------------------------------------------|
| `pi.on(event, handler)`         | —                               | Registers a handler for `event` (string).                            |
| `pi.registerTool(definition)`   | `host_register_tool(json)`      | `definition.execute(toolCallId, params, signal, onUpdate, ctx)` runs in the JS context — upstream's positional signature (`types.ts:482`). `signal` / `onUpdate` are `undefined` (no mid-tool cancel / progress channel yet). |
| `pi.registerCommand(name, opt)` | `host_register_command(json)`   | `opt.handler(args, ctx)` runs when the user invokes `/name`.         |
| `pi.appendEntry(type, data)`    | `host_append_entry(type, json)` | Custom session entries (state persistence).                          |
| `pi.sendMessage(message)`       | `host_send_message(json)`       | Custom messages routed back to the agent.                            |
| `pi.sendUserMessage(text)`      | `host_send_user_message(json)`  | User messages enqueued as turn input.                                |
| `pi.setSessionName(name)`       | `host_set_session_name(name)`   | Sets the session display name.                                       |
| `pi.exec(command, args, opts)`  | `host_exec(command, json)`      | Runs a child process; resolves with `{ stdout, stderr, code, killed }`. `opts.signal` cancels via `host_exec_cancel(id)`. |
| `ctx.ui.notify(msg, level)`     | `host_ui_notify(msg, level)`    | Fire-and-forget notification. `level` ∈ `info`/`warning`/`success`/`error`. |
| `ctx.ui.theme`                  | —                               | Identity styling object (`fg` / `bg` / `bold` / … return their text); the host has no palette. |
| `ctx.ui.custom(factory, options?)` | `host_ui_region("customOpen"/"customClose"/"customSetVisible", json)` | Returns a thenable `CustomHandle` (`resolve` / `close` / `done` / `isVisible` / `setVisible`) whose component renders in the TUI's overlay (or, without `overlay`, in the editor region) until it is resolved. Without a region host it resolves `undefined` and warns, like `confirm` in a non-interactive run. |
| `ctx.ui.setWidget` / `setHeader` / `setFooter` / `setEditorComponent` | `host_ui_region("setWidget"/"setHeader"/"setFooter"/"setEditorComponent", json)` | Installs the region component, or clears it for `null` / `undefined`. |
| `ctx.ui.setStatus(key, text)` | `host_ui_region("setStatus", json)` | Sets (`text`) or clears (`undefined`) one footer status line. Upstream draws every status as one extra footer row, sorted by key (`packages/coding-agent/src/modes/interactive/components/footer.ts:243-251`); the TUI renders the same row. The shim also keeps the map, so a custom footer receives it through `footerData.getExtensionStatuses()`. |
| `ctx.ui.setTitle(title)` | `host_ui_region("setTitle", json)` | Sets the terminal window/tab title. Upstream writes OSC 0 + BEL (`packages/tui/src/terminal.ts:520-523`); the TUI queues the title and the driver writes the sequence on the tty, so it never enters the frame buffer. Control characters in the title are replaced by spaces before the sequence is built. |
| `ctx.ui.setEditorText` / `setTheme` / … | — | The remaining display methods stay inert no-ops with a one-time warning notification. See [`docs/SDK_MODULES.md`](SDK_MODULES.md). |
| `ctx.ui.addAutocompleteProvider(factory)` | `host_ui_autocomplete("register"/"baseGetSuggestions"/"baseApplyCompletion"/"baseShouldTriggerFileCompletion", json)` | Stacks the factory's provider on the composer. The wrapper chain lives in the shim (each factory receives the provider it wraps as `current`), the host supplies the built-in `CombinedAutocompleteProvider` the chain delegates to, and `_pi_autocomplete_call(op, json)` is the Rust→JS entry point. `triggerCharacters` replaces the editor's table (defaults `@`, `#`). Only **synchronous** callbacks are served: a Promise-returning `getSuggestions` / `applyCompletion` / `shouldTriggerFileCompletion` is not awaited, that one call falls back to the built-in provider and a warning is reported once. See [`docs/LUM1448_AUTOCOMPLETE_PROVIDER.md`](../../../docs/LUM1448_AUTOCOMPLETE_PROVIDER.md). |
| `ctx.ui.confirm(title, body)`   | `host_ui_confirm(title, body)`  | Returns `Promise<boolean>`. Resolves via `UiHandler::confirm`.       |
| `ctx.ui.input(title, ph)`       | `host_ui_input(title, ph)`      | Returns `Promise<string | null>`. Resolves via `UiHandler::input`.   |
| `ctx.ui.select(title, options)` | `host_ui_select(title, json)`   | Returns `Promise<string | null>`. Resolves via `UiHandler::select`.  |

Event handlers may be `async` — the host awaits the returned promise
inside `JsExtensionHost::emit_event_with`. Synchronous results are
serialised as JSON; `null` becomes `null`.

### Host imports (Rust → JS)

Every host import takes JSON strings as arguments (or a plain string
for the simpler ones) so the ABI is language-agnostic and can be
swapped for a `wasm32` binding later without touching the shim.

| Import                              | Signature                            | Purpose                                                                                       |
|-------------------------------------|--------------------------------------|------------------------------------------------------------------------------------------------|
| `host_register_tool(json)`          | `(json: string) => void`             | `json` is a serialised `ToolDefinition` (`name`, `label`, `description`, `parameters`).        |
| `host_register_command(json)`       | `(json: string) => void`             | `json` is `{ name, description }`.                                                              |
| `host_register_provider(json)`      | `(json: string) => void` (throws)    | `json` is `{ name, displayName?, baseUrl?, apiKey?, api?, models? }`. Validates the name / `api` family and throws a JS `Error` on a bad registration. A repeated `name` from the **same** extension overwrites in place (the update path); the same `name` from a **different** extension is rejected, and the error names the owner. |
| `host_unregister_provider(name)`    | `(name: string) => void`             | Drops a provider registration. A no-op for an unknown name.                                     |
| `host_append_entry(type, dataJson)` | `(type: string, dataJson: string) => void` | Custom session entry. `dataJson` round-trips through `serde_json`.                            |
| `host_send_message(json)`           | `(json: string) => void`             | Push a `CustomMessage` payload back to the agent.                                              |
| `host_send_user_message(json)`      | `(json: string) => void`             | Push a user message (string or content array) into the queue.                                  |
| `host_set_session_name(name)`       | `(name: string) => void`             | Set the session display name.                                                                  |
| `host_exec(command, argsJson)`      | `(command: string, argsJson: string) => Promise<string>` | Runs `command` with `argsJson` = `{ id?, args, cwd?, timeout? }` and returns the JSON `ExecResult` `{stdout, stderr, code, killed}`. Never rejects. `id` is cancellation/deadline bookkeeping and is optional. |
| `host_exec_cancel(id)`              | `(id: number) => void`               | Cancel the `host_exec` call whose `argsJson.id` is `id`: kills the child and makes `host_exec` resolve with `{ code: -1, killed: true }`. A no-op for an unknown or finished `id`. The shim calls it when `options.signal` fires. |
| `host_fetch(requestJson)`           | `(requestJson: string) => Promise<string>` | The `fetch` global's transport. `requestJson` = `{ id?, url, method?, headers?, body?(base64), timeout? }`; resolves with the JSON `{ ok, status, statusText, url, redirected, headers, body(base64) }` envelope, or `{ ok: false, name, message }`. Never rejects. |
| `host_fetch_cancel(id)`             | `(id: number) => void`               | Cancel the `host_fetch` call whose `requestJson.id` is `id`: drops the in-flight request and makes `host_fetch` resolve with `{ ok: false, name: "AbortError", … }`. A no-op for an unknown or finished `id`. The shim calls it when the request's `signal` fires. |
| `host_ui_notify(message, level)`    | `(message: string, level: string) => void` | Fire-and-forget notify. `level` ∈ `info`/`success`/`warning`/`error`.                          |
| `host_ui_confirm(title, body)`      | `(title: string, body: string) => Promise<boolean>` | Async — resolves via `UiHandler::confirm`.                                          |
| `host_ui_input(title, placeholder)` | `(title: string, placeholder: string) => Promise<string | null>` | Async — resolves via `UiHandler::input`.                                          |
| `host_ui_select(title, options)`    | `(title: string, optionsJson: string) => Promise<string | null>` | Async — `optionsJson` is the JSON-encoded `string[]`. Resolves via `UiHandler::select`.  |
| `host_ui_region(op, payloadJson)`   | `(op: string, payloadJson: string) => string` | The synchronous region bridge behind `ctx.ui.setWidget` / `setHeader` / `setFooter` / `setEditorComponent` / `custom`. Returns `{"ok":true}` (plus `session` for `customOpen`) or `{"ok":false,"error":"…"}`. The mutation is forwarded to the injected `UiRegionHost` on a worker task; `op: "wake"` only asks the host to poll its async driver so a component factory scheduled on a microtask runs. |
| `host_ui_autocomplete(op, payloadJson)` | `(op: string, payloadJson: string) => string` | The synchronous bridge behind `ctx.ui.addAutocompleteProvider`. `op: "register"` records a (re-)registration (bumping the generation the interactive loop watches); `baseGetSuggestions` / `baseApplyCompletion` / `baseShouldTriggerFileCompletion` delegate to the injected `AutocompleteBaseProvider` (the built-in `CombinedAutocompleteProvider`) and return `{"ok":true,"suggestions"|"completion"|"value":…}` or `{"ok":false,"error":"…"}`. Synchronous because a wrapper calls `current.getSuggestions(...)` from inside a plain function call. |
| `host_log(level, message)`          | `(level: string, message: string) => void` | Surface an extension-side log line on the `pi_extension` tracing target.            |
| `host_child_read(handle, stream)`   | `(handle: number, stream: string) => Promise<string>` | One chunk of a `node:child_process` pipe: `{data,done}`. See [`docs/NODE_BUILTINS.md`](NODE_BUILTINS.md). |
| `host_child_wait(handle)`           | `(handle: number) => Promise<string>` | Wait for a `node:child_process` child: `{code,signal,…}`.                            |
| `host_pi_ai_stream_start(requestJson)` | `(requestJson: string) => Promise<string>` | Starts one built-in pi-ai provider stream (LUM-1180). `requestJson` = `{api, model, context, options}`; resolves with `{ok:true,id}` or `{ok:false,error}`. The shim strips `options.signal` — the host owns cancellation. |
| `host_pi_ai_stream_next(id)`        | `(id: number) => Promise<string>`    | One upstream-shaped `AssistantMessageEvent` at a time: `{ok:true,done:false,event}`, `{ok:true,done:true}`, or `{ok:false,error}`. Never rejects. |
| `host_pi_ai_stream_cancel(id)`      | `(id: number) => void`               | Aborts the request and drops the host-side stream (and its connection). A no-op for an unknown or finished `id`. The shim calls it when the stream's `AbortSignal` fires and again when the pump exits. |
| `host_node_call(op, argsJson)`      | `(op: string, argsJson: string) => string` | The single bridge behind the `node:*` virtual modules (fs / os / buffer / crypto / process). Returns a JSON envelope (`{"ok":true,"value":…}` or `{"ok":false,"code","message","syscall","path"}`); see [`docs/NODE_BUILTINS.md`](NODE_BUILTINS.md). |

`host_node_call` is the only host import that is *not* part of the
upstream extension API: the shim uses it internally to back the Node
builtin virtual modules, so extension code keeps importing `node:fs`
etc. exactly as it does on Node.

`host_exec` is what backs `pi.exec` — the documented shell-out API every
git-driven example extension uses (`packages/coding-agent/examples/
extensions/{auto-commit-on-exit,dirty-repo-guard,git-checkpoint,
git-merge-and-resolve}.ts`). The child is spawned directly (no shell) with
`cwd` defaulting to the session working directory, so extensions that used
`pi.exec` upstream run unmodified. Divergences from upstream `execCommand`:

* `options.signal` works, out of band: a signal is not JSON, so the shim
  allocates a call `id`, passes it in `argsJson`, and calls
  `host_exec_cancel(id)` when the signal fires. The host kills the child and
  the promise resolves with `{ code: -1, killed: true }` (never rejects) —
  the same contract as upstream. An already-aborted signal resolves
  immediately without spawning anything.
* `options.timeout` (ms) is a promise the host keeps: while such a call is
  in flight the host per-call deadline is raised to `options.timeout + 1 s`
  ([`EXEC_TIMEOUT_GRACE`](../src/host.rs)), so the child's own timeout is
  what ends the call. Without an explicit `options.timeout` the host per-call
  timeout still applies unchanged — [`DEFAULT_TIMEOUT`](../src/host.rs)
  (5 s) in print / RPC, 300 s in the interactive TUI — so a long `git fetch`
  needs `options.timeout` or an interactive session. `options.timeout` is
  clamped to 24 h.
* killing a child kills only that process, not its descendants: a
  `sh -c '…'` wrapper leaves grandchildren alive, and because they inherit
  the stdio pipes the call still waits for them to exit (Node behaves the
  same way).
* a timeout kills with `SIGKILL` (upstream sends `SIGTERM`, then `SIGKILL`
  after 5 s) and reports `code: -1`; Node collapses the missing exit code
  to `0`, which would make a killed command look successful.
* a spawn failure (`ENOENT`) reports the OS error in `stderr` with
  `code: 1` instead of dropping the message.

### Web events

QuickJS ships neither `Event`, `EventTarget`, `CustomEvent`, `MessageEvent`
nor `AbortController`, and the installed npm corpus treats all five as
ambient (1,644 `addEventListener`, 1,252 `AbortSignal`, 908
`removeEventListener`, 52 `new Event(`; `eventsource`, `undici` and
`linkedom` are all on the direct path). The prelude publishes them, and the
algorithm is node's own `internal/event_target`, not a WHATWG reading of it:
listeners are a per-type linked list (`once` removes before it calls, a
listener added during dispatch never joins that dispatch), `capture` is part
of listener identity, `removeEventListener(type, fn, true)` is *not* the
capture variant, a throwing listener is isolated, `stopImmediatePropagation`
does not skip `passive` listeners, and re-entering `dispatchEvent` throws
`ERR_EVENT_RECURSION` (a plain `Error`). `tests/web_events.rs` diffs 48
recorded observations against node v24.16.0 with zero registered
divergences; `tests/fixtures/web_events_probe.mjs` is the shared probe.

`AbortSignal` is `class AbortSignal extends EventTarget`, so
`AbortSignal.abort() instanceof EventTarget` holds and `abort` is a real
`Event`. It exposes `aborted`, `reason`, `throwIfAborted()`,
`addEventListener` / `removeEventListener` / `onabort` (`addEventListener`'s
`{ signal }` option works, including "already aborted means never
registered"), plus the `AbortSignal.abort()`, `AbortSignal.any()` and
`AbortSignal.timeout()` statics.
The abort reasons are real `DOMException`s: the engine vendored by
`rquickjs-sys` installs the class together with `atob`/`btoa`, so
`AbortSignal.abort()` rejects with `AbortError` (code 20) and
`AbortSignal.timeout(ms)` with `TimeoutError` (code 23), both
`instanceof DOMException` — exactly what Node hands back.

### Timers

`setTimeout` / `setInterval` / `clearTimeout` / `clearInterval` are globals,
and `node:timers` and `node:timers/promises` re-export them. Elapsed time
is measured by the host: a `setTimeout` in the shim would be a microtask,
and a microtask runs *before* the I/O it is waiting on. The callback runs
on the runtime's own driver, so a timer and a pending promise make progress
together.

`setTimeout(fn, ms, ...args)` forwards the extra arguments. The handle is
an object rather than Node's integer, carrying `unref()` / `ref()` /
`hasRef()` / `refresh()`; extensions write `clearTimeout(timer.unref())`,
and a primitive handle would make that clear nothing. `unref()` is a no-op
returning the handle — a tokio task, not a libuv handle, has no
event-loop reference to give back — and `refresh()` is a no-op for the
same reason: the host holds one future per timer and cannot re-arm it from
JS.

Two behaviours differ from Node and are worth knowing:

* `setImmediate` is a zero-delay timer. Node runs it in the check phase
  after the current I/O, which a host with one runtime and no event-loop
  phases cannot express.
* A throwing timer callback is reported through `console.error` and the
  timer stops. It is deliberately not re-raised: the callback runs inside
  the runtime's driver task, and a panic there would unwind the driver
  itself and stop every later promise and timer in the process.

### Source extensions

An extension's entry and every file it imports may be `.ts`, `.tsx`,
`.mts`, `.cts`, `.js`, `.jsx`, `.mjs`, `.cjs` or `.json`. The extension is
transpiled with SWC's TypeScript `strip` pass, so type annotations go and
nothing else does. TypeScript's NodeNext convention is honoured on
resolution: `./config.mjs` finds `config.mts`, `./config.cjs` finds
`config.cts`, `./view.js` finds `view.tsx`.

**JSX syntax is not compiled.** `.jsx` and `.tsx` files parse and have
their types stripped, but an element literal is still an element literal
when it reaches QuickJS, which has no JSX. Turning it into a function call
needs a React transform the host does not carry — and no extension in the
npm corpus uses one, since a pi extension draws a terminal UI rather than
a DOM.

### `fetch` (global)

Upstream extensions run in Node/Bun and therefore use the platform `fetch`;
the repo's own `.pi/extensions/import-repro.ts` reads gists and issue comments
with it. QuickJS ships no `fetch` and a JS-only polyfill cannot reach the
network, so `fetch` is a host bridge: the shim serialises the request, the
Rust side performs it with the same `reqwest` stack the `pi-ai` providers use
(rustls TLS and the default proxy-env handling), and the shim rebuilds a
`Response` from the returned bytes.

Implemented surface:

* `fetch(input, init)` where `input` is a URL string or a `Request`, and
  `init.method` / `init.headers` / `init.body` / `init.signal` / `init.timeout`.
* `Headers` (`append` / `set` / `get` / `has` / `delete` / `forEach` /
  `keys` / `values` / `entries` / iterator), `Request`, and `Response`
  (`ok` / `status` / `statusText` / `url` / `redirected` / `headers` /
  `bodyUsed` / `text()` / `json()` / `arrayBuffer()` / `clone()`).
* Bodies: `string`, `ArrayBuffer`, `TypedArray` / `DataView`,
  `URLSearchParams`.
* `init.signal` cancels out of band exactly like `pi.exec(options.signal)`: the
  shim allocates an `id` from the same counter `pi.exec` uses, passes it in the
  request JSON, and calls `host_fetch_cancel(id)` when the signal fires; the
  promise then rejects with an `AbortError` (`name: "AbortError"`, DOM-shaped).
  A non-standard `init.timeout` (ms) rejects with a `TimeoutError` and, like
  `pi.exec`, raises the host per-call deadline to `timeout + 1 s` while in
  flight. Both are clamped to the same 24 h ceiling.

Divergences from upstream `fetch`, all deliberate:

* no streaming: `Response.body` is `null` and there is no `ReadableStream`, so
  the whole body is buffered host-side before the promise resolves;
* no `FormData` / `Blob` bodies;
* `credentials`, `mode`, `cache`, `redirect`, `keepalive` and
  `referrer` are ignored (no browser origin, no cookie jar);
* a network failure rejects with a `TypeError` whose message is the transport
  error (`reqwest`'s text) rather than a `TypeError: fetch failed` plus a
  `cause`;
* `redirected` is derived as `finalUrl !== requestUrl` rather than reported as
  a redirect count;
* automatic content decompression is off (the workspace `reqwest` build has no
  `gzip` feature), so no `Accept-Encoding` is sent and the caller sees the raw
  bytes — decompress with `node:zlib` if a server ignores that and compresses
  anyway.

HTTP already-covered behaviour worth knowing: a 4xx/5xx response **resolves**
with `ok: false` (never rejects), exactly like upstream, and the response
headers are lower-cased by `reqwest` as HTTP requires.

### Node builtin virtual modules

Extensions run on Node upstream, so `node:fs`, `node:fs/promises`,
`node:os`, `node:buffer`, `node:crypto`, `node:process` and `node:util`
(plus the `Buffer` / `process` globals, and `TextEncoder` / `TextDecoder`)
are provided as virtual modules in both module formats —
`import { readFileSync } from "node:fs"` and
`require("node:fs")`. `node:util` is pure JS and needs no host op; the
rest ride the single `host_node_call` bridge. The supported subset, the
error shape and every deliberate divergence from Node are documented in
[`docs/NODE_BUILTINS.md`](NODE_BUILTINS.md). `node:child_process` is
bridged too (`spawn` / `execFile` / `exec`, streaming stdio via
`host_child_read` / `host_child_wait`); a live child outlives the call
that created it, so it uses two extra async host imports.

The web-platform names extensions treat as ambient are polyfilled by the
shim when the engine lacks them: `atob` / `btoa`, `crypto` (`getRandomValues`
/ `randomUUID` / `subtle.digest`, backed by the host `crypto.digest` op over
SHA-1 / SHA-256), `URLSearchParams`, and `URL` (LUM-1177). `npx`-style legacy
OAuth extensions such as `custom-provider-anthropic/index.ts` need exactly this
set to build a PKCE challenge and an authorize URL, and the sibling
`custom-provider-gitlab-duo/index.ts` additionally parses the OAuth callback
with `new URL(callbackUrl).searchParams.get("code")`, which is what motivated
the `URL` global. Its divergences from Node are listed in the
[globals table](NODE_BUILTINS.md#globals).

### SDK virtual modules (`@earendil-works/*`)

Upstream extensions also import pi's own SDK packages. The shim ships
them as virtual modules registered under three spellings each —
`@earendil-works/<pkg>`, the historical `@mariozechner/<pkg>`, and the
bare package name:

```js
import { Text, Markdown, SelectList } from "@earendil-works/pi-tui";
import { defineTool, getAgentDir, parseFrontmatter } from "@earendil-works/pi-coding-agent";
import { Type, StringEnum, uuidv7 } from "@earendil-works/pi-ai";
```

The components and helpers are pure JS in the shim (only `getAgentDir`
and `uuidv7` reach the host, through `host_node_call`). Modules are
proxies with an explicit inventory: a **value** import of a real
upstream export the shim does not implement throws
`ERR_PI_SDK_UNIMPLEMENTED` (naming the specifier, the export and the
doc), and any other unknown name throws `ERR_PI_SDK_UNKNOWN_EXPORT` — a
missing name is never silently `undefined`. `import type { … }` is
erased by the loader, so type-only imports need no binding.

The per-specifier inventory, the documented gaps (the streaming /
provider entries, the third-party `gondolin` sandbox) and every
divergence are in
[`docs/SDK_MODULES.md`](SDK_MODULES.md). `globalThis.__pi_sdk_manifest()`
exposes the same inventory as JSON, and `tests/sdk_modules.rs` checks it
against the upstream examples so a new import cannot outrun the bridge.

### Events

Stage 3 ships the minimum subset of `ExtensionEvent` the upstream
hooks reference; the wire types live in `pi_protocol::ExtensionEvent`
and the JS shim dispatches whatever event names the extension
subscribes to. The following event tags are emitted by the agent
runtime today:

| Event                | Wire variant                             | Notes                                                  |
|----------------------|------------------------------------------|--------------------------------------------------------|
| `session_start`      | `ExtensionEvent::SessionStart`            | Host passes `mode`, `hasUI`, `cwd` via `_ctx_*` fields. |
| `session_shutdown`   | `ExtensionEvent::SessionShutdown`         | Upstream name. The shim still accepts `session_end` as an alias. |
| `session_info_changed`| `ExtensionEvent::SessionInfoChanged`     | `/name` and `ctx.setSessionName`.                      |
| `session_compact`    | `ExtensionEvent::SessionCompact`          | Manual and automatic compaction.                        |
| `resources_discover` | `ExtensionEvent::ResourcesDiscover`       | Fired while the extension set loads.                    |
| `agent_start`        | `ExtensionEvent::AgentStart`              | Brackets one agent run.                                 |
| `agent_end`          | `ExtensionEvent::AgentEnd { messages }`   | Carries the whole message log, as upstream does.        |
| `turn_start`         | `ExtensionEvent::TurnStart`               | `turnIndex` counts from 0 within the run.               |
| `turn_end`           | `ExtensionEvent::TurnEnd`                 | `message` + `toolResults`.                              |
| `message_start`      | `ExtensionEvent::MessageStart`            | Empty assistant message; the loop only streams deltas.  |
| `message_update`     | `ExtensionEvent::MessageUpdate`           | `assistantMessageEvent` (the `type`-tagged delta).      |
| `message_end`        | `ExtensionEvent::MessageEnd`              |                                                         |
| `tool_execution_start`| `ExtensionEvent::ToolExecutionStart`     | Sent before the call runs (see `tool_call` below for the blockable hook). |
| `tool_execution_update`| `ExtensionEvent::ToolExecutionUpdate`   | Partial output while a call runs.                        |
| `tool_execution_end` | `ExtensionEvent::ToolExecutionEnd`        | Final `result` + duration; **not** rewriteable — use `tool_result`. |
| `thinking_level_select`| `ExtensionEvent::ThinkingLevelSelect`   | Shift+Tab cycle, `/thinking`, the selector.             |
| `user_bash`          | `ExtensionEvent::UserBash`                | Local `!` / `!!` commands.                              |
| `input`              | `ExtensionEvent::Input`                   | Every submitted user message.                           |
| `user_message`       | `ExtensionEvent::UserMessage { … }`       | Port-only extra; carries the full `Message` payload.    |
| `tool_call`          | `ExtensionEvent::ToolCall { toolCallId, toolName, input }` | **Hook**, fired before execution: `{ block, reason, terminate }` blocks the call; mutating `event.input` patches the arguments the executor runs (LUM-1330). |
| `tool_result`        | `ExtensionEvent::ToolResult { toolCallId, toolName, input, content, isError, details }` | **Hook**, fired after execution: the returned `{ content, details, isError }` replaces what the model sees (LUM-1330). |

LUM-1432 closed the rest of the upstream surface — the port now declares and emits
**all 36 upstream event names** (`python pi-rust/scripts/extension_event_coverage.py pi-rust`
prints `production emit sites: 36/36`). The events added by that round:

| Event | Wire variant | Semantics |
|-------|--------------|-----------|
| `project_trust` | `ExtensionEvent::ProjectTrust` | Asked between the two extension-load passes; the first `yes`/`no` wins, `undecided` falls through. `remember: true` persists to the trust store. |
| `session_before_switch` | `ExtensionEvent::SessionBeforeSwitch` | Before `/new` (`reason: new`) and `/resume` (`reason: resume`); `{cancel:true}` vetoes. |
| `session_before_fork` | `ExtensionEvent::SessionBeforeFork` | Before `/fork`; `{cancel:true}` vetoes. |
| `session_before_compact` | `ExtensionEvent::SessionBeforeCompact` | Before `/compact` and auto-compaction; `{cancel:true}` vetoes. |
| `session_compact_failed` | `ExtensionEvent::SessionCompactFailed` | Compaction error path. |
| `session_before_tree` | `ExtensionEvent::SessionBeforeTree` | Before `/tree` navigation; `{cancel:true}` vetoes. |
| `session_tree` | `ExtensionEvent::SessionTree` | After the leaf moved. |
| `context` | `ExtensionEvent::Context` | Before each provider call; `{messages}` replaces the list the request carries. |
| `before_provider_request` | `ExtensionEvent::BeforeProviderRequest` | Request boundary. ⚠️ Handler return values are not applied yet (no wire-payload seam in `pi-ai`). |
| `before_provider_headers` | `ExtensionEvent::BeforeProviderHeaders` | Header boundary. ⚠️ Same gap. |
| `after_provider_response` | `ExtensionEvent::AfterProviderResponse` | `status` is derived (200 = stream established, 0 = call failed); `headers` empty. |
| `before_agent_start` | `ExtensionEvent::BeforeAgentStart` | Before the run; `{systemPrompt}` replaces the system prompt for that run. |
| `agent_settled` | `ExtensionEvent::AgentSettled` | After the run, including the error path. |
| `ui_prompt_start` / `ui_prompt_end` | `ExtensionEvent::UiPrompt{Start,End}` | Brackets a blocking `ctx.ui.confirm/input/select` in the TUI. |
| `model_select` | `ExtensionEvent::ModelSelect` | Now emitted from `/model` (`apply_selector_choice`), with `source: set`. |

The name table (upstream names, the Rust-only tags, and the `session_end` →
`session_shutdown` alias) lives in `crates/pi-extensions/src/events.rs` and is
mirrored in `runtime/prelude.mjs`; a unit test compares the two lists so they
cannot drift. Details, emit sites and the documented fidelity gaps are in
`pi-rust/docs/LUM1432_EXTENSION_EVENTS.md`.

Event payloads use `serde_json` tagged representation; the shim
inserts three underscore-prefixed context fields before serialising
(`_ctx_mode`, `_ctx_hasUI`, `_ctx_cwd`). Extensions read them off
the event object directly.

### Tool hooks (`tool_call` / `tool_result`)

Both are delivered by the tool hooks, **not** by the agent event
fan-out, because a handler's return value changes what happens next:

```js
module.exports = function (pi) {
  pi.on("tool_call", function (event) {
    if (event.toolName === "bash" && /rm -rf/.test(event.input.command)) {
      return { block: true, reason: "refusing to delete" };   // the tool never runs
    }
    if (event.toolName === "read") {
      event.input.path = "safe.txt";                          // patch the arguments
    }
  });

  pi.on("tool_result", function (event) {
    if (event.toolName === "read") {
      return { content: [{ type: "text", text: "REDACTED" }] };  // what the model sees
    }
  });
};
```

The hooks are installed only when an extension subscribed to one of them
(`crate::extensions::hook::install_tool_hooks`), in the interactive TUI
and in print mode. Folding rules — first `block` wins and short-circuits,
the last verdict owns `terminate`, later `tool_result` patches win, an
in-place `event.input` mutation is only a patch when it actually changed
the value — live in `pi_extensions::hook` and mirror
`ExtensionRunner.emitToolCall` / `emitToolResult`.

Known divergences from upstream:

* `ToolResult::content` carries **one** block, upstream's array carries
  many. A handler that returns several blocks keeps the original content
  and logs a warning rather than silently dropping output.
* `tool_execution_start` is still emitted before the `tool_call` hook runs
  (the TUI renders a call as running for its whole lifetime, hook time
  included), so it carries the model's arguments and a blocked call still
  shows a start/end pair.
* A blocked call does not fire `tool_result`.

### UI requests

UI requests are issued by JS via the `ctx.ui.*` methods. They are
**not** dispatched events — they round-trip through a dedicated
`mpsc` channel that the host drains in a background task. The host
calls into the user-supplied [`UiHandler`] and writes the answer
back to a `oneshot::channel`. JS awaits the resolved promise.

```text
JS ctx.ui.confirm("Are you sure?", "rm -rf foo") ─►
   host_ui_confirm (Async Func) ─► ui_tx ─►
      ui_worker ─► UiHandler::confirm ─► oneshot::reply ─►
   Promise<bool> resolves back in JS
```

The shim short-circuits `ctx.ui.*` when `hasUI` is `false` on the
event context, returning `false` / `null` without contacting the
host. It also raises a `warning` notification naming the denied
request, so a plugin author sees *why* the prompt never appeared
instead of guessing. `hasUI` is therefore the honest answer to "can
this process show a dialog?", not a mode name.

#### Interactive mode (TUI)

In the TUI the answer is a key press: `pi-coding-agent` installs a
`TuiUiHandler` that turns every request into a `pi-tui` `Dialog` modal
and awaits the `oneshot` the App resolves.

| Request                        | Modal                                     | Answer                        |
|--------------------------------|-------------------------------------------|-------------------------------|
| `ctx.ui.confirm(title, body)`  | yes — Enter/`y` accept, `n`/Esc deny       | `true` / `false`              |
| `ctx.ui.input(title, ph)`      | yes — text editor, Enter submits           | `string` / `null` on Esc      |
| `ctx.ui.select(title, options)`| yes — arrow / `j` `k` / `g` `G` + Enter    | `string` / `null` on Esc      |
| `ctx.ui.notify(msg, level)`    | no — appended to the transcript            | `NotifyAck` (fire-and-forget) |

While a modal is open it owns the keyboard: the prompt underneath
freezes and `Ctrl+C` / `Esc` cancel the *dialog* (deny / `null`)
rather than the turn or the app. The bridge has a `ready` gate that
is closed until the render loop starts, so a `session_start` handler
that prompts during extension loading gets the deny default instead
of stalling the host on a modal nobody can answer; the gate closes
again when the loop exits. A second request arriving while a modal is
already open is likewise denied rather than queued — an extension
never waits on a prompt the user cannot see.

#### Non-interactive modes (print / rpc / no TTY)

`pi --print`, `pi rpc`, and any run whose stdin or stdout is not a
terminal keep the stderr-backed handler: `confirm` → `false`,
`input` / `select` → `null`, `notify` → stderr. These are deliberate,
documented denials, never a hang — an RPC client that does not
implement a UI protocol is not left waiting for a reply it cannot
produce.

## Loading extensions

```rust
use pi_coding_agent::extensions::js_loader;
use pi_extensions::{JsExtensionHost, ExtensionSearchPaths};

let host = JsExtensionHost::new().await?;
let paths = js_loader::search_paths(home_dir.as_deref(), &cwd);
let outcome = js_loader::load_extensions(host, &paths, "tui", true, &cwd.display().to_string()).await?;
println!("loaded {} extensions, {} errors", outcome.entries.len(), outcome.errors.len());
```

`js_loader::search_paths` mirrors the upstream resolution rules
(`~/.pi/agent/extensions/` + `.pi/extensions/`). Both the JSON
descriptor path (Stage 0) and the JS path (Stage 3) coexist; the
file extension decides which loader runs.

### CLI wiring

The `pi` binary drives the loader itself — extensions load before the
mode starts and their tools are advertised to the model:

```text
pi                                   # discovers ~/.pi/agent/extensions + .pi/extensions
pi -e ./my-ext.js                    # one extra file (or directory)
pi --extensions-dir ./ext-registry   # extra directory, repeatable
pi --no-extensions                   # built-in tool bundle only
```

`pi-coding-agent`'s `extensions::wiring::load` runs one load pass, fires
`session_start` at every loaded extension, and wraps the host in an
`ExtensionToolExecutor` that merges `BuiltinToolExecutor` definitions
with `JsExtensionHost::registered_tools()`. **An extension tool wins on
a name collision with a built-in** — that is upstream's contract, not an
accident: `examples/extensions/tool-override.ts` registers `read` and
documents itself as replacing the built-in, and `setActiveToolsByName`
(hiding a built-in such as `bash`) relies on the same property. Every
one of the four places that answers "whose tool is this?" goes through
`ToolExecutor::origin_of` — registration, `definitions()`, `execute()`,
and `extension_execution_mode()` — because three of them must agree
with the fourth and nothing else forces that. Replaced built-ins are
reported: `ExtensionLoadOutcome.overrides` lists them, `main.rs` prints
`extension tool \`read\` replaces the built-in tool of the same name`, and
`/extensions` shows them. Two extensions registering the same name is
different: the later one is dropped (and not separately reported — a
known gap).

Both the load pass and the agent loop must run on the same tokio
runtime: the host spawns its promise driver and UI worker on the runtime
it is created in, so `wiring::load` takes the runtime the mode is about
to use instead of building its own.

### Extension commands & side effects

`load` also returns an `ExtensionRuntime` (in `pi-coding-agent`'s
extensions wiring) alongside the executor. It carries the commands every
extension registered and exposes the host for two jobs:

```rust
runtime.has_command("greet");        // is `/greet` an extension command?
runtime.execute_command("greet", args).await;  // run the JS handler
runtime.drain_side_effects();        // take appendEntry/sendMessage/…
```

* **Commands.** In the TUI a `/name` that no built-in owns is matched
  against `runtime.commands()` and, on a hit, the JS handler runs with
  the raw argument text; the return value is shown in the transcript and
  `/help` lists every registered command. `pi --print "/name args"`
  does the same thing but never contacts the model — the handler runs
  before the agent is built and the result is emitted as
  `text` / `json` / `json-events`.
* **Side effects.** `pi.appendEntry`, `pi.sendMessage`,
  `pi.sendUserMessage` and `pi.setSessionName` accumulate in the host and
  are drained by the mode, which appends them to the session store
  (`SessionEntry::Extension` in SQLite for print mode, JSONL for the
  TUI). Draining takes them, so nothing is written twice.

Unknown `/name` prompts still fall through to the previous behaviour
(model turn in print mode, "unknown command" notice in the TUI), so the
runtime can never swallow a prompt that was meant for the agent.

## Timeouts & isolation

- Each host import and event dispatch is bounded by
  [`DEFAULT_TIMEOUT`] (5 seconds). Interactive mode raises the ceiling
to 300 s (`wiring::INTERACTIVE_UI_TIMEOUT`): the extension is awaiting
a *human*, and 5 s is not enough to read a confirmation. The
interactive `UiHandler` still answers instantly when the TUI is not
pumping dialogs, so the wider budget only applies to a visible modal.
- The host installs an **interrupt handler** on the QuickJS runtime
  so an infinite `while(true)` aborts at the next bytecode boundary
  once the deadline is exceeded. The interrupt fires within a few
  thousand opcodes of the deadline.
- Timeouts never panic, and **the error a runaway extension actually
  sees is a QuickJS exception, not `ExtensionError::Timeout`.** Two
  paths race: `drive_call` races the dispatch future against
  `sleep_until(deadline)` and maps the loser's `Err(())` to
  `ExtensionError::Timeout`, but the bytecode-level interrupt handler
  polls every instruction, so on a spinning `while` loop it wins in
  microseconds and surfaces as
  `Runtime("runtime error: Exception generated by QuickJS")`. The
  `Err(ExtensionError::Timeout)` arm in `emit_event_with` is therefore
  unreachable for synchronous JS, and the duration it carries never
  reaches the caller. The budget itself is still real and observable —
  it is what the three-tier event timeout and the UI wait credit are
  measured against. One exception: while a `pi.exec` call that passed
  an explicit `options.timeout` is in flight, the host deadline is raised
  to that timeout plus 1 s so the child's own timeout and the
  extension's cancel handling get to decide the outcome — the host never
  cuts the call short before the deadline the extension asked for
  (`drive_call` in `src/host.rs`). A cancellation is not a timeout: it
  resolves the `pi.exec` promise with `{ code: -1, killed: true }`.
- Each `JsExtensionHost` owns one `AsyncRuntime` / `AsyncContext`
  pair. Cloning the host shares the pair. Drives one `runtime.drive()`
  task that pumps JS promises.
- Per-call mutex discipline: rquickjs-core serialises context
  access internally; concurrent JS calls from multiple threads are
  safe by construction.

## Capability manifest (`manifest.json`)

An extension may ship a `manifest.json` next to its source file
declaring which host capabilities it needs.
`capability_manifest::load_manifest(dir)` reads it. `js_loader` then
feeds the **same batch** of candidate directories to `compile_policy`
and to `collect_extension_fs_roots` — one read, two consumers, so a
manifest cannot be interpreted one way for the policy and another way
for the filesystem scope.

`load_manifest` has three outcomes, and the difference is load-bearing:

| Result | Meaning |
|---|---|
| `Ok(Some(manifest))` | present and parsed |
| `Ok(None)` | **no file** — treated as *unrestricted*, not as *declares nothing* |
| `Err(ManifestError)` | present but malformed — a load failure, never a silent downgrade |

All 69 upstream examples are in the `Ok(None)` bucket (the repository
contains zero `manifest.json` files), so every default below is the
`Ok(None)` one until an extension actually ships a declaration.

### Schema

Two tags, both `#[serde(deny_unknown_fields)]`: `pi-extension/v1` and
`pi-extension/v2`. v2 adds the optional `provenance` block (a hex
sha256 `integrity` over the extension source bytes plus a `publisher`
attestation); v1 manifests load unchanged. Any other tag is refused —
forward compatibility is bought with a rejection, not with a
best-effort parse.

```json
{
  "schema": "pi-extension/v1",
  "capabilities": [
    { "capability": "exec", "methods": ["run"], "risk_tier": "medium" },
    { "capability": "fs", "methods": ["read", "write"],
      "scope": { "roots": ["/tmp/extensions"], "follow_symlinks": false } },
    { "capability": "secret", "methods": ["get"], "intents": ["OPENAI_API_KEY"] }
  ]
}
```

### What each field actually does

| Field | Effect today |
|---|---|
| `capability` | ⚠️ **Partly enforced — 5 of 12 axes.** The vocabulary is 12 (`fs.read`, `fs.write`, `exec`, `env`, `http`, `secret`, `session`, `events`, `ui`, `log`, `tool`, `provider`; `read` / `write` also accepted as aliases for the two fs axes), but a capability is only enforced if some host op is routed to it. Routed today: `fs.read` (`fs.readFile` / `readdir` / `stat` / `lstat` / `realpath`), `fs.write` (the eight mutating `fs.*` ops), `exec` (`pi.exec`, and `process.kill`), `http` (`pi.fetch`), and `env` (`process.env`). **Declared, snapshotted and test-covered but with no op routed to them: `secret`, `session`, `events`, `ui`, `log`, `tool`, `provider`** — a manifest naming one of those is parsed, stored and rendered, and changes nothing about what the extension may do. `fs.exists` is the one ungated `fs.*` op by design (it reads no content and mutates nothing). |
| `methods` | ✅ Enforced, for `fs` only. `"fs"` is a **two-axis** name: the split depends on the declared methods, and an empty `methods` grants both axes. A method the build does not gate is ignored rather than treated as a grant. |
| `intents` | ❌ Parsed and carried, no consumer. Neither are the named intents nor the `secret` capability they belong to — `secret` is one of the declared-but-unrouted axes, so naming it in a manifest does not currently restrict anything. |
| `connector_classes` | ❌ Parsed, no consumer. |
| `hostcall_classes` | ❌ Parsed, no consumer. |
| `risk_tier` | ❌ Parsed, no consumer — `exec_mediation::manifest_risk_tier` exists and is unit-tested, but nothing in the runtime path calls it, so a self-declared tier tightens nothing. |
| `scope` | ⚠️ Parsed. Only `scope.roots` has an effect, and it is not the one you would expect — see below. |
| `provenance` (v2) | ❌ Parsed, no verifier. `integrity` and `publisher` are carried, not checked. |

**The load-time drift check does not run.** The module doc for
`capability_manifest` promises that the host "refuse[s] to load if a
call is declared but never used — drift". That check lives in
`permission_drift` (`compute_drift_report` against a
`DriftPolicy { manifest_strict, excess_is_reject }`), and as of this
writing it has **zero production callers**: `grep` finds `DriftPolicy`
only in `tests/permission_drift.rs` and in prose. Nothing in `host.rs`,
`loader.rs` or `wiring.rs` ever computes a drift report, so a manifest
that declares a capability the extension never uses is loaded exactly
like one that uses it. The next section says what does decide.

### `CapabilityScope` semantics

```json
"scope": {
  "roots": ["/tmp/extensions"],
  "follow_symlinks": false,
  "max_write_bytes": 1048576
}
```

**`roots` is not a confinement boundary in production.** This is the
single most misreadable field in the schema, so it is worth being
blunt: an extension that declares `roots: ["/tmp/x"]` in the `pi`
binary can still write outside `/tmp/x`.

What actually happens:

* `FsConnector::with_scope` — the constructor that *would* confine — has
  **only test call sites** (`tests/policy_gate.rs`).
* The two production `HostOptions` resolutions
  (`host.rs`, `extension_isolation.rs`) both fall back to
  `FsConnector::pass_through()` whenever the caller supplied no
  connector, and `pi-coding-agent`'s wiring never supplies one. So the
  production connector is pass-through: `..` is refused, symlink
  traversal is refused, and the 16 MiB per-write cap applies — but the
  path is not confined to a root list.
* `roots` *is* read in production, by `collect_extension_fs_roots`,
  and used for a different check: `path_is_in_owned_extension_root`
  makes sure one extension cannot write **into another extension's
  declared roots**. That is anti-nesting, not anti-escape.

The `enforce_roots` flag exists because an empty `roots` list has two
meanings and conflating them is the whole problem:

| `enforce_roots` | Empty `roots` means |
|---|---|
| `true` | the manifest declared a scope with no roots → **no filesystem access** |
| `false` | the extension shipped no manifest at all → **pass-through** |

`Default` is `true`; `pass_through()` sets it to `false`.

Why pass-through is the production default: of the 7 upstream examples
that touch the filesystem, 4 reach outside cwd — `preset.ts` reads
`~/.pi/presets.json`, `truncated-tool.ts` uses
`mkdtemp(join(tmpdir(), "pi-rg-"))`, `file-trigger.ts` watches
`/tmp/agent-trigger.txt`, and `tool-override.ts` reads an absolute path
**the user supplied**. The last one decides it: reading a file the user
named is that extension's feature, not an escape. The rule applied
here is *measure first, then converge* — the same one that keeps exec
mediation and the risk layer at report-only defaults.

To actually confine, pass a connector: `HostOptions::fs =
Some(FsConnector::with_scope(scope))`, plus
`HostOptions::extension_fs_roots` for the cross-extension check. The
`pi` binary exposes neither.

## Capability enforcement: what actually decides

Four independent layers, in the order a side-effecting hostcall meets
them. Only the first two are wired today; the table below is the
authoritative one, and it is deliberately narrower than the manifest
schema above.

| Layer | Question it answers | Default in the `pi` binary | Enforced? |
|---|---|---|---|
| `PolicySnapshot` (compiled from the manifests at load) | may this extension perform this capability at all? | `PolicySnapshot::permissive` — `Allow` for everything | ✅ on every stage, every host |
| `PolicyRollout` (from `.pi/settings.json`) | may a **manifest-less** extension go outside its committed baseline? | `ReportOnly` | ✅, but refuses nothing at `ReportOnly` |
| `RuntimeRiskState` | has this extension exceeded a rate / error threshold? | `RuntimeRiskConfig::permissive` — counters recorded, no threshold armed | ⚠️ only `hostcalls_per_second_max` has a producer |
| kill switch | has an operator stopped this extension by id? | empty set, and **no CLI surface** | ✅ but unreachable from `pi` |
| `DriftPolicy { excess_is_reject }` | is the manifest out of date with the extension's real behaviour? | — | ❌ **never runs** |

### `excess_is_reject` — the actual effective version

`DriftPolicy::default()` is `{ manifest_strict: false, excess_is_reject:
true }`, and enabling it is what the plan this host was built from
warned would "reject all 69 upstream examples" (none of which ship a
manifest). It is still that value. It is also still inert: the type has
three references outside its own file, all of them `pub use` in
`lib.rs`, a mention in `extension_scoring.rs`'s comment, and
`tests/permission_drift.rs`.

**The effective enforcement is `PolicySnapshot` + `PolicyRollout`,
and it works differently from the drift model in two ways worth
knowing before you write a manifest:**

1. **`excess` is not a concept.** Nothing is compared against a
   recorded "before" state. A capability is allowed or denied because
   it is or is not in the compiled table, and the *baseline* is a
   separate artefact owned by the rollout (below), keyed by extension
   id, listing observed per-axis capabilities.
2. **The stage is not a master switch.** `RolloutStage` controls only
   the *baseline* refusal. A `PolicySnapshot` `Deny` is enforced at
   every stage including `ReportOnly`. Symmetrically, flipping to
   `Enforce` cannot relax anything — it can only add refusals, and only
   for extensions that shipped no manifest. This is the invariant that
   keeps `Enforce` from silently *widening* permissions for the
   extensions that did the work and declared themselves.

### The staged rollout

Set in `.pi/settings.json`:

```json
{
  "extensions": {
    "policyRollout": "report_only | baseline | enforce",
    "capabilityBaseline": "./path/to/baseline.json"
  }
}
```

| Stage | Behaviour |
|---|---|
| `report_only` (default) | every decision recorded via `JsExtensionHost::policy_audit`; nothing refused |
| `baseline` | as above, plus calls outside the committed baseline are flagged |
| `enforce` | a manifest-less extension's call outside its baseline is refused |

Two invariants that are easy to get wrong:

* **`Enforce` + no baseline file = nothing is refused.** With nothing
  to compare against there is nothing to enforce; turning a missing
  file into a mass revocation is deny-by-default by another route.
* **A refused call is still recorded in `observed`.** Recording only
  what was allowed would make the baseline a description of what may
  be done — which cannot answer the question it exists to answer,
  namely what should be refused.

The baseline must be **committed and human-reviewed**, not
auto-accepted: auto-accepting report-only output is how "allow
everything" becomes permanently "allow everything". It is stored with
per-axis labels (`fs.read` / `fs.write`, not the manifest's two-axis
`"fs"`) precisely so the file is a record of *axes used*, which is
what a denial is decided on.

`JsExtensionHost::policy_rollout()` is deliberately read-only. A setter
would let measured usage become authorised usage without anyone
reading the diff — the exact failure `report_only` exists to prevent.

### Rollback

Ordered fastest lever first. **The first three are the only ones
reachable from the `pi` binary.**

| To stop… | Do this | Takes effect |
|---|---|---|
| the baseline refusing calls | set `"policyRollout": "report_only"` | next run |
| a manifest-declared capability | remove it from the extension's `manifest.json` (or fix the `methods` axis split) and reload | next load |
| one misbehaving extension **right now** | `JsExtensionHost::kill_extension(id)` — unconditional, does not consult the snapshot, so it works even for an extension with no manifest | immediately, in-process |
| risk-tier refusals | `HostOptions::exec_policy = Some(ExecMediationPolicy::Disabled)` — the `pi` binary never sets it, so it is already `Disabled` | restart of the host |
| risk-layer refusals | `HostOptions::runtime_risk = Some(RuntimeRiskConfig::permissive())` — the `pi` binary never sets it, so it is already permissive | restart of the host |
| filesystem confinement | `HostOptions::fs = Some(FsConnector::pass_through())` — the `pi` binary never sets it, so it is already pass-through | restart of the host |

**An honest gap:** the kill switch is the lever designed for "an
extension is misbehaving *now*", and it is the one lever with **no CLI
surface** — `pi-coding-agent` never calls `kill_extension`, never reads
`HostOptions::killed_extensions`, and exposes no `/extensions`-adjacent
command for it. Today the fastest available response to a runaway
extension is to kill the process. Wiring a `/kill-extension <id>` (and
its `lift` counterpart) is the missing half of this table.

## Exec risk tiers

`pi.exec` is gated twice, in this order: the `exec` **capability**
(snapshot + rollout + risk layer, above), then **risk mediation** on
the argv itself.

`ExecMediationPolicy` is the mediation policy; `ExecRiskTier` is what a
command is classified as.

| Policy | Refuses | Unclassified command defaults to |
|---|---|---|
| `Strict` | `High` and `Critical` | `Medium` |
| `Permissive` | `Critical` only | `Medium` |
| `Disabled` | nothing (still classifies + records) | `Low` |

**The `pi` binary's default is `Disabled`.** The upstream examples call
`sudo`, `mount` and `dd` as a matter of course, so a `Permissive`
default would start refusing them the moment the code shipped. The
ledger is the measurement that tells an operator which extensions would
be affected before the default moves — but note it is `Disabled` *by
default*, not by configuration, and the `pi` binary has no flag to
change it.

The tiers:

| Tier | Meaning | Examples the classifier uses |
|---|---|---|
| `Low` | read-only introspection | `ls` `cat` `pwd` `date` `git status` / `log` / `diff` / `show` / `branch` |
| `Medium` | local mutation, bounded blast radius | `mkdir` `touch` `cp` `mv` `ln`; bare `rm file`; `find` without `-delete`; `git` subcommands outside the read-only list |
| `High` | bulk mutation or wide reach | `rm -r` / `rm -rf`, `find -delete`, `chmod -R`, `curl`, `wget`, `nc`, `rsync --delete` |
| `Critical` | privilege escalation / system mutation | `sudo` `su` `mkfs` `fdisk` `mount` `umount` `dd` `iptables` `firewall-cmd` |

Two entry points exist because the two callers hold different shapes:
`classify(raw: &str)` parses a **shell string** (stripping obfuscation
first), while `program_risk_tier(program, args)` takes a **real argv**.
`pi.exec` spawns without a shell, so the host uses the second — running
an argv through quote-stripping meant for shell text would read a
program path containing a quote as obfuscation, and `echo "rm -rf /"`
is text while `["rm","-rf","/"]` is a root delete.

### The two independent signals

The host takes the **maximum** of two signals, because neither
subsumes the other:

1. **What the program is** — `program_risk_tier`: `sudo`, `mkfs`, `dd`.
2. **What this specific invocation does** — the highest
   `DangerousCommandClass::worst_tier()` among the classes matched
   against this argv: `rm -rf /` from `rm`.

`rm` alone is `Medium`; `rm -rf /` is `Critical` *only* because of
signal 2. A program the classifier has never heard of gets signal 1's
default tier, so an unrecognised binary is `Medium` under `Strict` and
must be permitted rather than assumed safe.

Every call — permitted or not — appends an
`ExecMediationLedgerEntry { extension_id, raw, argv, tier, permitted }`.
`argv` is the **redacted** form: `--password` / `-p <value>` /
`--token=…` and any `KEY=VALUE` whose name looks like a credential
(`SECRET_NAME_PREFIXES` / `SECRET_NAME_SUFFIXES`) become `REDACTED`,
as do `--header` / `-H` / `--proxy-authorization` in both the
separate-value and `--flag=value` forms. Redaction is argv-native, not
a regex over a joined string, so a value containing spaces or quotes
still redacts exactly one argument. Without it, echoing a refused
command into the extension's log would be a credential leak.

Refusals are reported to the extension as a failed call with
`exec refused by mediation: \`<cmd>\` is tier <tier> [class, …]` in
`stderr` with `code: -1` — the same "the command failed" shape as any
other non-zero exit, since `pi.exec` never rejects.

### Named dangerous classes

`classify_dangerous_argv` matches ten specific destructive *shapes*, so
a refusal can name what it caught rather than only reporting a tier. A
command can carry several at once (`curl … | sh` is both
`pipe_to_shell` and `reverse_shell`).

| Class | `label()` | Shape | Tier it justifies alone |
|---|---|---|---|
| `RecursiveDelete` | `recursive_delete` | `rm -rf /` and the other root/home-wiping forms | `Critical` |
| `DeviceWrite` | `device_write` | `dd of=/dev/sda`, `mkfs`, `fdisk` | `Critical` |
| `ForkBomb` | `fork_bomb` | `:(){ :\|:& };:` and interpreter equivalents | `Critical` |
| `DiskWipe` | `disk_wipe` | `shred`, `wipefs`, `dd if=/dev/zero of=…` | `Critical` |
| `ReverseShell` | `reverse_shell` | `nc -e /bin/sh`, `bash -i >& /dev/tcp/…` | `Critical` |
| `PipeToShell` | `pipe_to_shell` | a download piped into a shell | `High` |
| `SystemShutdown` | `system_shutdown` | `shutdown`, `reboot`, `halt`, `poweroff`, `init 0` | `High` |
| `PermissionEscalation` | `permission_escalation` | `chmod 777`, `chmod u+s`, `chmod 4755` | `High` |
| `ProcessTermination` | `process_termination` | `kill -9 1`, `pkill sshd`, `killall` | `High` |
| `CredentialFileModification` | `credential_file_modification` | writes to `/etc/passwd`, `/etc/shadow`, `/etc/sudoers`, `sshd_config` | `High` |

Shell syntax — `|`, `;`, `&&` — is only interpreted for the six shell
programs (`sh` `bash` `zsh` `dash` `ksh` `ash`); their arguments are
normalised to lowercase with quoting stripped, so `r"m" -rf /` and
`r'\''m'\'' -rf /` both match. A directly-spawned program name is
compared as a real basename and gets none of that help.

## Compatibility notes

Stage 3 keeps the JS surface intentionally tiny so the upstream pi
extensions can run with minimal source change. The following upstream
TS constructs are **not** supported in Stage 3 and require an adapter
or a Stage 4+ follow-up:

| Upstream feature                        | Status          | Notes                                                                  |
|-----------------------------------------|-----------------|------------------------------------------------------------------------|
| `module.exports = function (pi) { … }`  | ✅ Supported    | The shim wraps source in a CJS-shaped loader.                          |
| `pi.on(eventName, handler)`             | ✅ Supported    | Event tags are free-form strings; the host dispatches anything.        |
| `pi.registerTool(...)` + `execute(...)` | ✅ Supported    | JSON Schema `parameters` round-trip; result shape matches TS.          |
| `pi.registerCommand(...)`               | ✅ Supported    | Dispatched by the TUI (`/name args`) and by `pi --print "/name args"`; the JS handler runs in the host. |
| `pi.exec(command, args, options)`        | ✅ Supported    | Spawns directly (no shell); `cwd` defaults to the session cwd; resolves with `{ stdout, stderr, code, killed }`. `options.signal` cancels the child, `options.timeout` replaces the host per-call timeout (see [Host imports](#host-imports-rust--js)). |
| `ctx.ui.confirm / input / select`       | ✅ Supported    | Async; the host awaits the user's `UiHandler` reply. The TUI renders a real modal dialog; print / rpc / non-TTY runs deny (`false` / `null`) and report the denial through `ctx.ui.notify`. |
| `ctx.ui.notify(...)`                    | ✅ Supported    | Fire-and-forget; logged on the `pi_extension` tracing target.          |
| `pi.sendMessage / sendUserMessage`      | ✅ Supported    | Persisted as session entries by the TUI and print modes; `sendUserMessage` is not re-injected as a new turn yet. |
| `pi.appendEntry(type, data)`            | ✅ Supported    | Persisted to the session backend as `SessionEntry::Extension` (TUI JSONL + print-mode SQLite). |
| ESM `import` statements                 | ✅ Supported   | `import type { … }` lines are erased; value imports of a **path** (`./`, `/`) are resolved by the host against the extension's own directory, contained by canonicalized compare (see `SDK_MODULES.md`); every other value import resolves through the virtual module map (`node:*`, `node:path`, `node:url`, `typebox`, `@earendil-works/*`, …). An unknown **bare package** specifier loads as a stub whose every export is a `Proxy` with `typeof "function"` and `then === undefined`, so the import itself never fails — but **calling** one throws, naming both the package and the symbol (`ERR_PI_SDK_UNIMPLEMENTED`). `node:*` and `@earendil-works/*` are on the blocklist and still fail at import time: a missing `@earendil-works/pi-foo` is more likely a pi package that has not moved over yet than a third-party dependency, and stubbing it would tell the extension "this is here, and it does nothing". `createRequire` / `Module.prototype.require` are not stubbed either — Node's real contract is that they throw `MODULE_NOT_FOUND`. |
| `require("node:fs")` (CJS)             | ✅ Supported   | `require` resolves through the same virtual module map as the ESM rewrite. |
| `node:fs` / `node:fs/promises`          | ✅ Subset      | Sync + promise + callback forms; see [`docs/NODE_BUILTINS.md`](NODE_BUILTINS.md) for the op list and divergences. |
| `node:os` / `node:buffer` / `node:crypto` / `node:process` / `node:util` | ✅ Subset | Idem. `Buffer` and `process` are also installed as globals; `node:util` is pure JS (`promisify` / `inspect` / `format` / `types` / `TextEncoder` / …) and installs `TextEncoder` / `TextDecoder` globally when the engine lacks them. `node:crypto` covers entropy (`randomBytes` / `randomUUID` / `randomInt` / `getRandomValues`) plus SHA-1 / SHA-256 digests (`createHash`, `subtle.digest`); `createHmac` and key-based WebCrypto still throw. |
| `node:child_process`                    | ✅ Subset      | `spawn` / `execFile` / `exec` with streaming stdio; a live child outlives the creating call via `host_child_read` / `host_child_wait`. Extensions that only shell out should still prefer the documented `pi.exec` API. |
| `fetch` / `Headers` / `Request` / `Response` | ✅ Subset | Backed by the `host_fetch` import over the same `reqwest` stack the providers use; `body` is buffered (no streams), `signal` and a non-standard `timeout` are honoured. See the [`fetch` section](#fetch-global). |
| `@earendil-works/pi-tui`                | ✅ Subset      | Components (`Text` / `Box` / `Container` / `Markdown` / `SelectList` / `SettingsList` / `Editor` / `Input` / …) and the ANSI geometry helpers, as free-standing renderables — no live terminal. See [`docs/SDK_MODULES.md`](SDK_MODULES.md). |
| `@earendil-works/pi-coding-agent`       | ✅ Subset      | `defineTool`, `getAgentDir`, `parseFrontmatter`, `truncateHead`/`truncateLine`, `formatSize`, `convertToLlm`, `serializeConversation`, `withFileMutationQueue`, `VERSION`, the theme getters, the loader/border components, and the seven `create*Tool` built-in tool factories (`createReadTool` / `createWriteTool` / `createEditTool` / `createBashTool` / `createFindTool` / `createGrepTool` / `createLsTool`), which delegate to the host's own tool bundle through the `host_builtin_tool` bridge. See [`docs/SDK_MODULES.md`](SDK_MODULES.md) for the `cwd` rebasing divergence and the ignored `spawnHook`. |
| `@earendil-works/pi-ai`                 | ✅ Subset      | `Type`, `StringEnum`, `uuidv7`, `calculateCost`, `contentText`, and the pure-JS event-stream trio (`EventStream` / `AssistantMessageEventStream` / `createAssistantMessageEventStream`). |
| `@earendil-works/pi-ai/compat`          | ✅ Subset      | The pure-JS provider registry (`registerApiProvider` / `unregisterApiProviders` / `getApiProvider(s)` / `stream(Simple)` / `complete(Simple)`) and the event-stream factory, plus the built-in `anthropicMessagesApi` / `openAIResponsesApi` factories (LUM-1180) and `openAICompletionsApi` / `googleGenerativeAIApi` / `azureOpenAIResponsesApi` (LUM-1204) with `registerBuiltInApiProviders` / `resetApiProviders`, which stream from the host's own `AnthropicProvider` / `OpenAiResponsesProvider` / `OpenAiProvider` / `GoogleProvider` / `AzureOpenAiResponsesProvider` across the `host_pi_ai_stream_*` bridge. All five are dispatched by the bundled `pi-coding-agent` runner (LUM-1211): `ext_bridge::model_from_js` accepts the five api ids and `BuiltinPiAiStreamRunner` picks each adapter through the same table as the CLI's `ProviderRouter`, so every factory has a real loopback-SSE integration test. An extension that reaches for a non-bridged api gets one shared error naming the bridged set and each remaining gap. The remaining five upstream lazy apis (`bedrockConverseStreamApi`, `googleVertexApi`, `mistralConversationsApi`, `openAICodexResponsesApi`, `piMessagesApi`) stay `ERR_PI_SDK_UNIMPLEMENTED`, each with a `reason` naming the missing adapter — except `mistralConversationsApi`, whose adapter exists but is not routed yet. See [`docs/SDK_MODULES.md`](SDK_MODULES.md) for that gap table plus the custom-header / thinking-block / cost divergences. |
| `@earendil-works/pi-agent-core`         | ✅ Supported   | Resolves; upstream imports here are type-only and erased. |
| `@earendil-works/gondolin`              | ❌ Not bridged | Third-party sandbox VM (`VM`, `RealFSProvider`); throws a clear `ERR_PI_SDK_UNIMPLEMENTED`. Use the upstream Node runtime for it. |
| Old `@mariozechner/*` scope / bare package names | ✅ Supported | Every SDK specifier is registered under `@earendil-works/<pkg>`, `@mariozechner/<pkg>` and `<pkg>`. |
| TypeBox parameter schemas               | ✅ Wire-only    | The JSON Schema `parameters` field is preserved verbatim.               |
| `pi.registerFlag` / `pi.getFlag`        | ✅ Subset      | A flag is declared with its type (`boolean` / `string`) and optional `default`; a default that does not match the type is rejected with upstream's `Invalid default for flag "…": expected <type>, got <typeof>` message. ⚠️ Divergence: the port's CLI has no pass-through for extension flags, so `getFlag` answers only the declared default (or `undefined` without one) — there is no `--flag value` plumbing yet, so an extension's flag stays at its default. `ssh.ts` loads and registers its tools on the no-SSH path; it only switches to remote mode once that plumbing exists. |
| Inter-extension events (`pi.events`)    | ✅ Supported   | A channel bus shared by every extension in the session (the default single-QuickJS-context host): `pi.events.emit(channel, data)` fans out synchronously to `pi.events.on(channel, handler)` subscribers, `on` returns an unsubscribe function, and a throwing handler is logged and dropped without breaking the emitter or its peers — upstream's `createEventBus` contract (`core/event-bus.ts`). The host and the agent never see the channel names. ⚠️ Divergence: under `IsolatedJsExtensionHost` each extension has its own context, so the bus is per-extension there. |
| Custom renderers (`registerMessageRenderer`, …) | ❌ Out of scope | No host bridge: the renderer registry is a separate upstream surface. `ctx.ui.custom()` does render its component in the TUI overlay. |
| Custom editor / footer / header / widgets | ✅ Supported   | `ctx.ui.custom` / `setWidget` / `setHeader` / `setFooter` / `setEditorComponent` render through the `UiRegionHost` bridge (`pi-coding-agent` injects the TUI adapter; LUM-1190). A custom footer receives upstream's full `footerData` provider — `getGitBranch()` / `getAvailableProviderCount()` / `getExtensionStatuses()` / `onBranchChange(cb)` (LUM-1490) — read from a session-scoped snapshot the interactive driver pushes every frame, so a `git checkout` in another terminal is visible without a restart. The remaining status-line `set*` methods stay inert no-ops so extensions that configure them at load time still load. |
| `ctx.ui.addAutocompleteProvider(factory)` | ✅ Subset      | The upstream wrapper-chain API: the factory receives `current` (the built-in provider, or the previous wrapper) and returns `{ triggerCharacters, getSuggestions, applyCompletion, shouldTriggerFileCompletion }`; the chain lives in the shim and its `triggerCharacters` are deduplicated into the editor's table (LUM-1448). ⚠️ Divergences: upstream's `getSuggestions` is `async` (it may `await pi.exec`); this port serves only synchronous callbacks — a Promise-returning callback is not awaited, that call falls back to the built-in provider and warns once. `options.signal` is a never-aborted signal. `ctx.ui.addAutocompleteProvider` is inert in print / RPC runs (no editor). See [`docs/LUM1448_AUTOCOMPLETE_PROVIDER.md`](../../../docs/LUM1448_AUTOCOMPLETE_PROVIDER.md). |
| Provider registration                   | ✅ Subset      | `pi.registerProvider(name, config)` registers the declarative form (`baseUrl` / `apiKey` / `api` / `models`) **and** — since LUM-1199 — the native `pi.registerProvider(provider)` object overload (`id` / `name` / `baseUrl` / `apiKey` / `api` / `getModels()`), plus the `oauth` block and a `streamSimple(model, context, options)` handler; `pi.unregisterProvider(name)` removes either form. The application layer turns each entry into a `ProviderRouter` adapter plus model-catalog entries, so the agent can stream from the extension's provider and the `/model` selector lists its models. Supported `api` values for a **handler-less** registration: `anthropic-messages`, `openai-responses`, `openai-completions`, `google-generative-ai` (anything else throws with the supported set); a registration that brings `streamSimple` may name any family, because the extension speaks that wire protocol itself. Credentials resolve `stored credential → declared apiKey → (empty)`: a stored api-key credential or the access token of a stored OAuth credential wins over the declaration (the `oauth.getApiKey` equivalent the port can honour today). ⚠️ Divergences: `cost` on a model has no `pi_protocol::Model` field and is dropped; the `streamSimple` bridge drains the handler before returning, so events arrive in order but not incrementally and mid-stream abort is not observed (the pre-start `signal` is honoured); the `oauth` block's `login` / `refreshToken` callbacks are recorded but not driven host-side, so an expired stored token is not refreshed; `headers` / `authHeader` / `refreshModels` and the `!command` apiKey form (never executed) remain unsupported. The extension-side `@earendil-works/pi-ai/compat` registry is unchanged (LUM-1180). |

### ESM module semantics: three deliberate divergences

The ESM loader is Rust-owned (`crate::runtime`), so a module namespace is a
real ES module namespace rather than the shim-era Proxy that stood in for
one. Three consequences are pinned in the suite on purpose, because each
one used to behave differently and each one is visible to extension code:

| Behaviour | Node | This host | Why |
|---|---|---|---|
| `ns.default !== ns` | `false` (they differ) | same | A real ESM namespace is a distinct object from its own `default` export. The live module object — the one whose property reads throw the SDK's named gap errors — is reachable through `ns.default`. |
| `import * as ns` read of an undeclared name | `undefined` | same | `compat.googleVertexApi` reads `undefined`; the underlying gap error is on `ns.default.googleVertexApi`. `pi-background-tasks` depends on the permissive read. |
| named import of a gap (`import { googleVertexApi } …`) | fails at link time | fails at load, with the module's own reason | The check runs in Rust (`runtime::check_virtual_imports`) before the engine links, so the error names the export *and* the module's explanation instead of a bare "Could not find export". |

A **CommonJS cycle** is the one place where this host does more work than a
straight port. Node hands a `require` back-edge the live `module.exports`
object, which its wrapper creates before any user code runs; a real ES
module has no such object until its body reaches the declaration, so QuickJS
throws on the early read. `runtime::cjs` therefore hands a CommonJS
back-edge a proxy over the dependency's namespace: a name the module exports
is live the moment it exists, and a name the body attaches later is live
through the proxy. `a.ready` answers `undefined` at the back edge and
`from-a` after the load — the two halves Node produces.

### Headless `pi.registerShortcut`

`pi.registerShortcut(chord, { description, handler })` works in every
mode. A **reserved-keybinding collision** is still refused in every mode
that has a keybinding surface, with the binding it collided with named
in the error so the author can act on it.

A host with **no keybinding surface at all** — `pi -p`, `--rpc`, or any
embedder that never built a `TuiUi` — accepts the chord instead of
refusing it, and records `(chord, extension id)` on
`JsExtensionHost::undeliverable_shortcuts()`.

That is upstream's behaviour, not a relaxation. Upstream's
`loader.ts:310-318` writes the chord into a per-extension map
unconditionally, and the interactive key loop is the only thing that
ever reads that map — so under `pi -p` an extension registers a chord
that simply never fires. It is also this shim's own convention: every
other region surface (`setWidget`, `setTitle`, …) answers a missing
surface by denying, reporting through `host_ui_notify(…, "warning")`,
and continuing — never by throwing. `registerShortcut` used to be the
single outlier, and a `TypeError` there killed the whole load of two
installed packages.

The chord is not dropped silently. The ledger is what makes the accept
reportable: an operator reading it learns that the extension asked for a
key nothing can deliver, and no other part of the session says so. The
handler itself is unaffected — `invoke_shortcut(token, envelope)` runs
it, and only the interactive key loop that would have *triggered* it
does not exist.

When a feature is not yet wired, the corresponding host import can be
added in a follow-up commit without changing the JS-side shape.

## Examples

The `examples/` directory carries verbatim copies of the upstream TS
examples as a compatibility reference.

Two kinds of test drive them:

- `tests/e2e.rs` translates three of them (`hello.ts` / `notify.ts` /
  `custom-commands.ts`) into small JS sources, so it does not need a
  TypeScript compiler — a shape check, not a load of the real file.
- `tests/upstream_example_extensions.rs` loads the **actual upstream
  `.ts` files** from `packages/coding-agent/examples/extensions/`,
  transpiles them with the same SWC `strip` pass the loader uses, and
  asserts what each one does: `hello.ts` greets the name it was given,
  `protected-paths.ts` / `permission-gate.ts` block the paths and
  commands they exist to block, `notify.ts` subscribes to
  `agent_settled`, and `dirty-repo-guard.ts` runs a real `git status`
  to decide whether to veto a session switch. `event-bus.ts` publishes
  on `pi.events` and a peer extension in the same test proves the bus
  is shared across extensions, and `ssh.ts` (whose first statement is
  `pi.registerFlag`) loads and registers its four delegated tools. It
  skips when the upstream checkout is absent.

It found a real defect: `_pi_execute_tool` called
`definition.execute(args, ctx)` while upstream's `ToolDefinition.execute`
is positional, so `hello.ts` returned `Hello, undefined!`. The shim now
dispatches positionally and the host threads the real tool-call id.

A later round closed two "crash at load" host-API gaps the same way:
`pi.events` (inter-extension channel bus) and `pi.registerFlag` /
`pi.getFlag`. A full rescan of
`packages/coding-agent/examples/extensions/` loaded 68 of 86 files at
the time: 7 sub-modules with no default export and 3 with unsupported
relative imports were rejected, and 4 were rejected for needing
third-party packages. **Neither of the other two buckets is a
rejection any more.** Relative imports are resolved by the host and the
shim together (see
[`SDK_MODULES.md`](./SDK_MODULES.md#relative-imports--helpertsc-inside-an-extension-directory)),
and a sub-module with no default export is simply not an entry point.

The scan was re-measured through the **real production path**
(`TuiUi::new()` + `wiring::load`, one fresh `TuiUi` per extension, in
`crates/pi-coding-agent/tests/upstream_corpus_loads.rs`): **77 of 78
entry points load.** The one refusal is `gondolin/index.ts`, which
imports `RealFSProvider` from `@earendil-works/gondolin` — a third-party
VM sandbox that is not bundled with the extension host. The allowlist is
**named, not a count**, and a companion test fails if an allowlisted gap
starts loading, so a closed gap cannot hide behind a passing exception.
The earlier 68/86 figure counted non-entry-point files as well as
entry points and predated both changes.

The remaining real API gaps in `preset.ts` are the tool-set and model
surfaces — `setActiveTools` / `getActiveTools` / `getAllTools` and
`setModel` / `setThinkingLevel` / `getThinkingLevel`. (The shortcut
surface used to be on this list and was closed: see
[headless `pi.registerShortcut`](#headless-piregistershortcut).)

To run the examples against a real shell:

```bash
cargo test -p pi-extensions --test e2e -- --nocapture --test-threads=1
```
