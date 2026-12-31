# pi-chord: port of the rewritten `packages/chord`

Status (2026-10-17): the **foundation layer**, **object** and a **local host** are ported and verified; the
**connection/remote/reload/cluster** layer is not.
Everything new lives in `crates/pi-chord/src/runtime/` and is exported as `pi_chord::runtime`. It sits beside the
older facet/service model (`facets/`, `services/`), which ports a previous chord and is left untouched. `delta/` is
also untouched (another session has uncommitted edits there).

## 1. Module map

| TS (`packages/chord/src`) | Rust (`crates/pi-chord/src/runtime`) | Status |
| --- | --- | --- |
| `errors.ts` | `errors.rs` | ported: `ChordError`, 12 codes, `forbidden`, `invalid`, `as_chord_error` |
| `schema.ts` | `schema.rs` | ported: `canonical_json`, `hash64`, `normalize`, `canonical_identity`, `fits`, `assert_valid` |
| `contract.ts` | `contract.rs` | ported dynamically: `remote`, `local`, `Description`, `coverage`, `bind`, placement. Static types (`Ref`, `ImplementationOf`) have no Rust form |
| `wire.ts` | `wire.rs` | ported: `Frame` (23 kinds), `PROTOCOL_VERSION = 4`, wire errors, `parse_frame` |
| `publish.ts` | `publish.rs` | ported (per-thread FIFO + `hold_publications`) |
| `registry.ts` | `registry.rs` | declarations only; live views arrive with the host |
| `types.ts` | `types.rs` | ported: `Readable`, `StateEvent`, `Hydration`, `RefStatus`, `Shape` |
| `cell.ts` | `cell.rs` | ported: `Cell`, `Derived`, hydration |
| `link.ts` | `link.rs` | ported: `Link`, memory/IPC/WebSocket transports, payload packing |
| `output.ts` | `output.rs` | ported: `OutputBuffer`, `bound_output`, `Progress` (clock-injected) |
| `declare.ts` | `declare.rs` | ported (resources, deps, listeners; `Select { id, func }`) |
| `object.ts` (1932 lines) | `object.rs`, `service.rs` | ported: activation, resources, cells, derive, listeners, tasks, linger, dispose |
| `host.ts` (1303) | `host.rs` | local part ported: serve, acquire, roots, registries, lifetime. A type placed on another host fails `unavailable` until `connection`/`remote` land |
| `connection.ts` (1327) | - | **not ported** |
| `remote.ts` (658) | - | **not ported** |
| `reload.ts` (723) | - | **not ported** |
| `cluster.ts` (251), `manager.ts` (443), `loader.ts` (67), `node.ts` | - | **not ported** (manager/loader are Node process plumbing) |
| `websocket.ts` (35) | - | needs `host.accept` |
| `state.ts` (`replicatedState`, 423) | - | not ported; `crate::state` ports `services/state.ts`, a different thing |
| `delta/apply-immutable-trusted.ts`, `revision-validator.ts` | - | not ported (inside `delta/`, in use by another session) |

## 2. Interop guarantees (tested)

* Contract fingerprints are byte-identical to the TypeScript runtime: `hash64` runs over UTF-16 code units and
  `canonical_json` sorts keys in UTF-16 order and prints numbers as JavaScript does. The vectors in
  `schema.rs` / `contract.rs` tests were produced by running the TS functions under node.
* `Frame` JSON round-trips for every kind, `null` is kept distinct from an absent payload, and the integer-minimum /
  non-empty / literal-only constraints of the TypeBox schema are enforced by `parse_frame`.
* Packed payloads use the TS formats: `z: [field, base64]` on object transports, and the
  `[u32 BE envelope length][envelope with z][raw deflate level 1]` binary WebSocket message.

## 3. Deviations (all in the ported layer)

* No `Draft` proxy: `Cell::change` gets a `&mut Value` copy and publishes `diff(before, after)`.
* `Cell::replace` sends one `Replace` op unless `diffed` is requested (no shared containers to detect).
* A relay inflates packed payloads on arrival instead of forwarding the deflated bytes unread.
* `MemoryLink` delivers through `link::defer` and the caller runs `link::settle()`; delivery never happens inside the
  sender's call.
* `Progress` is a state machine over the caller's millisecond clock instead of owning timers.
* Schema defaults and unknown-field stripping do not look inside `anyOf` branches.
* The runtime is single-threaded per host (`Rc`, thread-local queues), like the JavaScript event loop.

## 4. What the remaining layer needs decided

The remaining ~5,500 lines are the JavaScript-shaped part: promises, `AbortSignal`, `Proxy` references, async
factories, closures compared by source text (`sameSelect`), and a two-phase reload across hosts. Four decisions shape
the Rust version:

1. **Async model.** Proposal: depend on `futures` only (not tokio), single-threaded `LocalBoxFuture`s, tests on
   `futures::executor::LocalPool`, and an injected `Clock` trait for the timers (linger, `readyTimeout`, gate and retire
   deadlines). This keeps the crate runtime-agnostic. Alternative: tokio `LocalSet`.
2. **Implementation shape.** A factory returns `Implementation { variant, members: Map<String, Member> }` with
   `Member::Method(Rc<dyn Fn(Value, &Ctx) -> LocalBoxFuture<ChordResult<Value>>>)`, `Member::State(Rc<dyn Readable>)`,
   `Member::Opaque(Rc<dyn Any>)`. References become handles with `call(name, args, ctx)` and `state(name)`; no proxy.
3. **Listener identity across reloads.** TS keeps a subscription when the new `select` has the same source text. Rust
   cannot compare closures, so `self.on` would take an explicit `select_id`; a changed id re-subscribes.
4. **Where `Ctx::get` lives.** `Ctx` is plain data today; `get` needs the host, so it becomes a method on a host-bound
   context type.

Suggested order once decided: `object` (declarations, resources, activation) -> `host` (serve, root, acquire, registries)
-> `connection` + `remote` (holds, calls, state streams over `Link`) -> `cluster` -> `reload` (prepare/commit) ->
`replicatedState` + the `delta` hardening items. The TS tests in `packages/chord/test` (about 11,800 lines) are the
conformance list; the foundation modules above already carry ports of their counterparts (`contract`, `output`,
`output-skip`, parts of `link`, `wire`).
