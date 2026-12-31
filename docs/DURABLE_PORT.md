# pi-durable: port of `packages/durable`

Status: foundation layer ported (types, documents, Session kernel, three storage backends, conformance
suite) and the harness layer (conversations, submissions, scheduler, generation, tools, compaction, view mounts, agent
events, task graph, deferred responses; section 8). Code mode: the sandbox is `pi-codemode`, the harness integration is `codemode/` here; `ExecutionEnv` is in `env/`.

Crate: `pi-rust/crates/pi-durable`. Dependencies: `pi-chord` (path), `serde`, `serde_json`, `thiserror`,
`parking_lot`, `async-trait`, `futures`, `rusqlite` (bundled, workspace pin), `tokio`. All versions are exact
pins already present in `Cargo.lock`; no new crate with a build/lifecycle script was added.

## 1. Module map (TS to Rust)

| TS (`packages/durable/src`) | Rust (`crates/pi-durable/src`) | Status |
| --- | --- | --- |
| `index.ts` | `lib.rs` (+ per-module re-exports) | ported |
| `types.ts` (records, writes, Storage, publications) | `types.rs` | ported; `Task`/`TaskDefinition`/`TaskRuntime`/`PhaseHandler`/`HookRunner` (executable task types, lines 136-271) deferred to harness, only `TaskSpec` kept |
| `errors.ts` | `error.rs` (one cloneable `Error` enum) | ported |
| `ids.ts` | `ids.rs` (newtype ids, `RecordId`) | ported |
| `entries.ts` | `entries.rs` | ported (typed data `ToolDiagnostic`, `CompactionReason` deferred) |
| `documents.ts` | `documents.rs` | ported |
| `truncate.ts` | `truncate.rs` | ported |
| `tasks.ts` (`defineTask`) | `harness/task.rs` | ported (JSON-erased: input, checkpoint and result are `serde_json::Value`, tasks (de)serialize their own types) |
| `session/session.ts` | `session/session.rs` | ported |
| `session/transaction.ts` | `session/transaction.rs`, `session/tracker.rs` | ported |
| `session/observation.ts` | `session/observation.rs` | ported |
| `session/forks.ts` | `session/forks.rs` | ported |
| `storage/memory.ts`, `storage/scan.ts` | `storage/memory.rs`, `storage/scan.rs` | ported |
| `storage/jsonl/{storage,node,index}.ts` | `storage/jsonl/{storage,fs,mod}.rs` | ported (`fs.rs` = `JsonlFileSystem` + `LocalFileSystem`) |
| `storage/sqlite/{storage,node,schema,migrations}.ts` | `storage/sqlite/{storage,node,schema,migrations}.rs` | ported on rusqlite |
| `storage/sqlite/database.ts` | - | skipped: the Node/Cloudflare facade abstracts a JS SQLite driver; rusqlite is used directly |
| `storage/sqlite/cloudflare.ts` | - | skipped: Cloudflare Durable Object runtime, no Rust counterpart |
| `testing/{runner,types,assertions,storage-conformance}.ts` | `testing/{mod,storage_conformance}.rs` | ported (24 cases) |
| `testing/storage-benchmark.ts`, `test/*bench*.ts` | - | skipped (optional per assignment) |
| `testing/env-conformance.ts`, `env/**` | `testing/env_conformance.rs`, `env/**` | ported, see `docs/ENV_PORT.md` |
| `harness/**` | `harness/*.rs` | ported (`events.rs`, `view.rs`, `task_graph.rs` included); see section 8 |
| `tools/**` | `tools/*.rs` | ported, see section 9 |
| `images/{index,node,exif}.ts` | `images/{mod,exif}.rs` | ported on the `image` crate; `node-worker.ts`, `cloudflare.ts`, `photon-wasm.d.ts` skipped, see section 9 |
| `tool-search/**`, `search.ts` | `tool_search.rs`, `search.rs` | ported |
| `codemode/**` | `codemode/{mod,call,describe,docs,models,output}.rs` | the harness integration (`codemode` tool, describe, models, output) lives in `pi-durable/src/codemode`; the sandbox itself is `pi-codemode` |

### Tests

| TS test | Rust test |
| --- | --- |
| `storage-conformance.ts` (via memory/jsonl/sqlite tests) | `tests/memory_storage.rs`, `tests/jsonl_conformance.rs`, `tests/sqlite_storage.rs` (each runs the suite; JSONL and SQLite also with close/reopen after every commit) |
| `memory-storage.test.ts` | `tests/memory_storage.rs` |
| `jsonl-storage.test.ts` | `tests/jsonl_storage.rs` |
| `sqlite-storage.test.ts`, `sqlite-facade.test.ts` | `tests/sqlite_storage.rs` (facade cases that do not concern the JS driver) |
| `sqlite-migrations.test.ts` | `tests/sqlite_migrations.rs` |
| `session-states`, `session-tables`, `session-watches`, `session-documents` | `tests/session_{states,tables,watches,documents}.rs` |
| `session-forks`, `session-document-retention`, `session-checkpoints-migrations`, `session-definitions`, `types` | `tests/session_{forks,document_retention,checkpoints_migrations,definitions}.rs` (forks 14/14; retention 15/20; checkpoints-migrations 18/22; definitions/types runtime parts only, 9 tests; skipped cases are JS-only: throwing predicates/clocks, `this` receivers, Harness cases, compile-time type checks; each file lists them in its header) |
| extra (not in TS) | `tests/sqlite_compat.rs` (TS DDL and rows open in Rust), byte-format tests in `tests/jsonl_storage.rs` |

Shared helpers: `tests/support/mod.rs` (`ControlledStorage` = memory storage with held calls, injected commit
failures and commit capture; `open_test_session`, `Gate`, task/record builders).

## 2. Trait and type boundaries for the harness layer

### Storage

`types::Storage` (`#[async_trait]`, `Send + Sync`, used as `Arc<dyn Storage>`) mirrors the TS interface:
`commit(&[StorageWrite], &Context) -> Seq`, `mint_id`, point reads (`conversation`, `entry`, `visible_entry`,
`task`, `submission`, `document`, `find_document`), scans (`scan_conversations`, `scan_entries`, `scan_tasks`,
`scan_submissions`, `scan_documents`, `find_latest_head_marker`) returning `Page<T>` with `Cursor`, and `close`.
Every read takes a `&Context` (cancellation). `commit` is atomic and assigns the next `Seq`.

Backends:

- `MemoryStorage::new()`: detached reference implementation. `prepare_commit` / `apply` are split so JSONL can
  validate, then write, then adopt, and replay the same `apply` on recovery.
- `open_local_jsonl_storage(dir, &Context, JsonlStorageOptions)` or `JsonlStorage::open(dir, Arc<dyn JsonlFileSystem>, ..)`.
- `open_sqlite_storage(path | ":memory:", NodeSqliteStorageOptions)`, or `SqliteStorage::open_connection(Connection, SqliteStorageOptions)`.

### Session kernel

`session::create_session(Arc<dyn Storage>, SessionOptions { now, document_retention_ms, hooks }) -> Session`.
`Session` is `Clone` (Arc handle).

- Writes: `session.commit(|tx: Tx| async move { ... Ok(value) }, &ctx)` and
  `commit_with(callback, &ctx, Option<TransactionScope>)`. The callback is `FnOnce(Tx) -> Future + Send + 'static`.
- Reads: `snapshot`, `snapshot_family`, `snapshot_as`, `snapshot_as_of(_family)`, `document_state(_family)`,
  `watch_doc(_family)`, `conversation_document`, `conversation_document_on_line`.
- Lifecycle: `close(&ctx)` (eager: admission is sealed when `close` is called), `closed()`, `failed()`,
  `unload_documents()`, `subscribe_commits`, `subscribe_close`.
- Embedding: `trait SessionHooks { conversation_created(&Tx, &ConversationRecord), before_close(), report(&Error) }`
  replaces the TS subclass overrides. The harness implements it to stage built-in documents when a conversation
  is created.
- `LineAccess` / `LineDocument` / `LoadedDocument` give code running on the mutation line direct access to
  loaded trackers (used by the harness scheduler for live views).

`Tx` (cloneable `Arc` handle):

- table reads: `conversation`, `entry`, `entry_of`, `task`, `scan_*`, `latest_head_marker`, `submission`,
  `submission_by_request`; table writes: `create_conversation`, `create_root_conversation`, `fork_conversation`,
  `append_entry`, `create_task`, `create_submission`, `settle_submission`, `place_submission`, `set_task`.
  Reading a table after the first table write fails with `Error::ReadAfterWrite`, same as TS.
- documents: `doc(&DocToken, owner) -> DocDraft`, `doc_family(.., key, seed)`, `retire_doc(_family)`.

Documents: `documents::define_doc(kind, version, DocumentSemantics, initial)` and `define_doc_family` return a
`DocBuilder` (`try_initial`, `migrate`, `checkpoint_when`, `build`) producing a `DocToken`. `DocOwner` is
`Session | Conversation(id) | Task(id)`; `ConversationId` and `TaskId` convert with `.into()`.
`DocDraft` is the JS `Draft<T>` replacement: `read`, `update(|&mut JsonObject| ..)`, `get`, `replace`, `set`,
`field`, `same_draft`. A draft is a value copy; at prepare time it is diffed against the committed value with
`pi_chord::delta::diff` (more than 4096 ops collapse into one `Replace`). Using a draft after the transaction
settled fails.

### Values and identity

Committed document values are `Arc<serde_json::Value>`; JS `===` on snapshots becomes `Arc::ptr_eq`. Publication
values are the same `Arc` as the cache entry (adoption is a pointer swap and cannot fail after Storage
success). Messages and tool payloads stay raw JSON (`serde_json::Value`); there is no `pi-ai` dependency in
this crate, so the harness layer decides the typed view.

### Observation

`document_state` returns `DocumentState` (committed value plus coalesced deltas; `StateDelivery`,
`DeliveryKind`); `watch_doc` returns `CommittedWatch` (ordered frames, `MAX_PENDING_WATCH_FRAMES` bound, cancel
through the caller's `Context` abort signal).

## 3. Concurrency model (tokio)

JS gets mutual exclusion from a single thread plus a promise tail. Rust cannot assume either, so:

- **Mutation line.** One FIFO line per Session. A job takes its place synchronously at call time (a `oneshot`
  ticket chain, the equivalent of `tail = tail.then(job)`), so submission order is call order. Every job runs in
  a spawned tokio task, so a job completes even if the caller drops its future (JS promises are not
  cancellable; this keeps that property and prevents half-applied commits).
- **Callbacks.** `FnOnce(Tx) -> Future`. `Tx` is `Arc`-shared so a callback can run operations concurrently
  (`tokio::join!`, spawned tasks) like `Promise.all`.
- **Pending operations.** An operation counts as pending from its first poll. If the callback settles while
  operations are pending, the commit fails with "settled before its pending Tx operations" and the line waits
  for them to drain. An operation that starts after sealing fails harmlessly with "Transaction has settled".
- **Failure latch.** `GuardedStorage` wraps the backend. The first non-exempt error fails the Session
  (`Error::SessionFailed(Arc<cause>)`), seals admission and closes. `StorageRequest` errors and reads whose
  caller context was aborted are exempt (they fail only that read).
- **Close.** `close()` seals admission eagerly, runs `SessionHooks::before_close`, then queues the storage
  close on the line behind admitted work.
- **Locks.** `parking_lot` mutexes are never held across `.await`.
- **SQLite.** rusqlite is synchronous: one `Connection` behind a mutex, all work in `spawn_blocking`, with an
  operation counter so `close` drains admitted work, then `PRAGMA wal_checkpoint(TRUNCATE)` and close.
- **JSONL.** A tokio mutex serializes commits; file I/O goes through `JsonlFileSystem` (async trait) so tests
  can inject short writes and failures.

## 4. On-disk compatibility

Goal: a store written by the TS package opens in Rust and vice versa.

- **JSONL**: same layout (`main.jsonl` commit markers, `task-<id>.jsonl` and `doc-<id>.jsonl` sidecars), same
  marker/sidecar envelopes, torn-last-line truncation, `.reclaim` handling, poisoning on mid-write failure and
  the same error messages. Tested with a hand-written TS-format directory including a torn marker and with
  exact-byte assertions on markers and sidecar lines.
- **SQLite**: same DDL (compared modulo whitespace in `tests/sqlite_compat.rs`), `durable_schema` version 1,
  JSON record columns, indexed strings encoded as `serde_json::to_string(str)` (= `JSON.stringify`),
  `next_id` stored as TEXT, same migrations and optional table prefix. A TS-built database was verified to open
  and extend from Rust, and a Rust-written database was read back with `node:sqlite`.
- **Caveat 1, key order.** `serde_json` is used without `preserve_order`. Keys of typed records keep TS order
  (struct field order); keys inside arbitrary `Value` payloads (document values, task `input`/`checkpoint`,
  entry `data`) are written alphabetically instead of insertion order. The content is JSON-equivalent and TS
  reads it; only byte-identity of arbitrary payloads differs. Enabling `serde_json/preserve_order`
  workspace-wide would remove the difference; that is a cross-crate decision and was not made.
- **Caveat 2, `m` op (resolved).** `pi-chord` now has `Op::Reorder` / `WireOp::Reorder` (`["m", path, order]`,
  `new[i] = old[order[i]]`) with TS-identical validation (bijection check), apply, `apply_immutable`, and wire
  codec (inline, id and short forms), so TS-written stores replay in Rust. Remaining difference: Rust `diff`
  does not generate `m` (JSON values have no identity for TS's `permutation` check); it emits equivalent
  splices, which TS replays fine.
- **Caveat 3, JSONL strictness.** After the TS structural checks the Rust reader also deserializes into typed
  records, so a right-structure/wrong-shape file fails at open with a corruption error where TS fails later.
  IDs must be non-negative integers up to `MAX_SAFE_INTEGER` (a float spelling such as `1.0` is rejected). A
  leading BOM is not stripped.

## 5. Deviations from TS (all intentional)

- **D1.** A structural no-op edit (e.g. `shift` then `unshift` of the same item) produces no write and no
  publication in Rust, because drafts are value copies diffed at prepare. TS writes a replayable non-empty
  delta. Semantically equal; the TS-only test expectation is not carried over.
- **D2.** No structural sharing of unchanged subtrees between revisions (`second.items === first.items` has no
  Rust equivalent); only whole-revision identity (`Arc::ptr_eq`).
- **D3.** JS-only semantics are not modeled: Proxy drafts that throw on escape (Rust returns an error from the
  `DocDraft` call instead), `Date`/`undefined`/`BigInt` payload rejection, copy-on-assign of aliased objects.
- **D4.** A failed `doc()` acquisition is not memoized (the next call retries).
- **D5.** A `retire_doc` that races an in-flight acquisition of the same address does not await it.
- **D6.** Session read APIs (`snapshot*`, `document_state*`, `watch_doc*`) are `async fn`: they enqueue when
  first polled, not at call time. `close` is eager. Callers that need JS call-order semantics for reads should
  poll once (or `tokio::spawn`) before calling `close`.
- **D7.** `SqliteStorage` inherent close is named `shutdown` (a method `close` would shadow
  `Storage::close(&Context)`). SQLite operations are serialized by one mutex but not strictly FIFO; the Session
  never overlaps commits, so this is unobservable through the Session.
- **D8.** The circular-JSON/BigInt cases of the TS storage tests are replaced by equivalent failure injection
  (SQL trigger for SQLite rollback, duplicate-id entry for JSONL "serialize before I/O").

## 6. pi-chord changes

None. Used: `context::{Context, background_context}`, `AbortError` / abort signals, `delta::{diff, apply, Op}`.
Known gap: the `m` op (section 4).

## 7. Harness handoff checklist

Build on, in this order:

1. `types.rs` additions: `Task`, `TaskDefinition`, `TaskRuntime`, `PhaseHandler`, `HookRunner`, `defineTask` on top
   of `types::TaskSpec` (kept minimal in the foundation: `name`, `version`, `initial(input)`).
2. Implement `SessionHooks` for the harness (`conversation_created` stages built-in documents inside the
   creating `Tx`; `before_close` stops scheduler and observers; `report` is the error sink).
3. Scheduler/submissions via `Tx::create_submission`, `place_submission`, `settle_submission`,
   `submission_by_request`; busy conversations surface as `Error::ConversationBusy`.
4. Built-in documents (context, view, events, live, inbox, usage, task graph) as `define_doc` tokens, read live
   through `Session::{document_state, watch_doc, conversation_document_on_line}`.
5. `ExecutionEnv`, tools, code mode (`pi-codemode`), models (`pi-ai`) plug in above the Session; the foundation
   has no dependency on them.

`harness/mod.rs` holds the detailed TODO list.

## 8. Harness port (`harness/`)

Public surface: `Harness::open(storage, HarnessOptions, ctx)`, `Harness`, `Conversation`, `ConversationHandle`
(invocation-bound), `Submissions`/`Submission`, `Registry`/`RegistrySnapshot`, `Extension` (builder methods in
`define.rs`: `with_tool/with_section/with_hook/with_wrap/with_task`, `section`, `generation_hook`, `tool_hook`,
`compaction_hook`, `custom_hook`, `wrap_tool`, `wrap_section`), `define_task`, `TaskRuntime`, `ToolExecutionApi`,
`HarnessModels` (+ `PiAiModels` adapter over `pi-ai`), settings and policies.

Module map: `types` (vocabulary), `task` (`defineTask`), `runtime` (`TaskRuntime`), `scheduler` (ownership tree,
cancellation intent, `completing`, wait-cycle check, reconcile), `submissions`, `inbox`, `live`, `usage`, `provider`,
`agent`, `registry`, `context`, `prompt`, `docs` (typed read/update of JSON documents), `messages`, `output`
(`OutputBuffer`, `Progress`; `pi-chord` has no `output` module, a candidate to move there), `models`, `generation`,
`tool`, `compaction`, `harness`, `define`, `util`, `view`, `task_graph`, `events`.

Observation (`view.rs`, `task_graph.rs`, `events.rs`): `Conversation::view_state` / `watch`, `Harness::task_graph` /
`watch_task_graph` and `Conversation::watch_events` (`watch_events`) are ported. Chord's `AttachedReplicatedState` is the
Session's `DocumentState` (value `Arc<Value>`, `subscribe`, `dispose`) and the exact-frame watch is `CommittedWatch`; both
come from `session/observation.rs`, so no `pi-chord` replicated-state API is needed. Mounts (`ConversationViews`,
`TaskGraphView`) register with `Session::observe_commits` / `subscribe_close` and build on the line through
`Session::read_on_line`. Values are `serde_json::Value` with the TS shapes (`ConversationView::from_value` and
`TaskGraph::from_value` give the typed form); agent events are `Value`s with the TS `type` discriminators.

Deferred provider responses: `HarnessModels` has `fetch_deferred` / `cancel_deferred` (default: unsupported / no-op, the
Rust `pi-ai` has no deferred responses). A model layer returns a message with `stopReason: "deferred"` and a `deferred`
handle object (`pollAfterMs`, ...); generation commits the `poll` checkpoint and `pi.live.generation.deferred.pollAt`,
sleeps to `pollAt`, fetches, and cancels the handle on abort (a failed cancel goes to `on_report`).

Not ported:

- The scheduler index-size test getter (`SCHEDULER_INDEX_SIZES`) and every assertion on index sizes (H3: the Rust
  scheduler has no downward index and never forgets settled tasks); `harness-scheduler-indexes` and the size halves of
  `harness-scheduler-retention` keep only their behavioral halves in `harness_scheduler`. The 20,000-deep chain runs
  at depth 400 (`harness_ownership`).
- `harness-lifecycle`: the tool/hook "ignores its signal" variants (a task handler covers the join), the read-only
  viewer (no read-only mode), the frame/watch cases around close (covered in `harness_view`, `harness_task_graph`,
  `session_watches`).
- `harness-live-deltas`: the per-token partial append granularity (the Rust faux emits scripted partials), the 100 KiB
  overlap-scan case, and the two `checkpoint_when` base/delta cases (private to the `pi.live` definition).
- Bench files and e2e files (`*-bench.ts`, `*-e2e.test.ts`, `sqlite-cloudflare`).

Deviations:

- **H1.** Messages stay raw pi-ai JSON (`serde_json::Value`): the Rust pi-ai message model is lossy against the TS
  one (system sections, tool declarations). `PiAiModels` converts at the provider boundary only.
- **H2.** Prompt sections are keyed in a `BTreeMap` (serde_json without `preserve_order`), so section order is
  alphabetical, not registration order, and the TS "remove all and re-add in order" reorder patch does not exist. The
  TS reorder test cases are dropped.
- **H3.** The scheduler resolves ownership by walking up from a task (no downward index).
- **H4.** Tool arguments are validated by `pi_agent_core::validate_tool_arguments` (no coercion); a tool's
  `structuredOutputSchema` is checked with the same validator, so its error text differs from TypeBox's.
- **H5.** Progress byte accounting for pacing uses the chord `overlap` search only when the new tail does not extend the
  written text; it does not mirror Chord's delta size exactly.
- **H6.** `Extension` is built with builder methods instead of `defineExtension` object literals; hooks are traits
  (`GenerationHooks`, `ToolHooks`, `CompactionHooks`), custom tasks use `custom_hook` with an `Arc<dyn Any>`.
- **H7.** No `pi-chord` or `pi-ai` change was needed.
- **H8.** View and task-graph revisions are `serde_json::Value`s rebuilt by `apply_immutable` along the changed path: a
  commit copies the unchanged parts (the transcript included) where Chord shares them structurally. Reference-identity
  assertions of the TS tests become value equality or `Arc::ptr_eq` on the mount's published `Arc`.
- **H9.** Agent events and mount values are untyped JSON (`serde_json::Value`) with the TS shapes instead of Rust enums.
- **H10.** `pi.live` slot objects keep their keys alphabetically (no `preserve_order`), so a commit lists field ops
  (`droppedBytes`, `droppedLines`) before the `output` ops where TS lists them after; the ops are equal and the live
  delta test compares them as sets with the trim-before-append order asserted.

Tests (`tests/harness_*.rs`, scripted model layer in `tests/harness_support`, shared storage fixtures in
`tests/support`; the Rust pi-ai faux only emits text scripts, so tests use their own `HarnessModels` with scripted
assistant JSON messages). Each file ports the TS file of the same name: `harness_{generation,tools,tools_more,tasks,
hooks,deferred,prompt,context,conversations,callers,input_entries,inbox,submissions,events,view,task_graph,ownership,
cancellation_barrier,scheduler,storage_failure,registry,lifecycle,live_deltas}`. `harness_scheduler` ports
`harness-scheduler-indexes` and `-retention` (behavioral halves), `harness_ownership` also covers the ownership cases
and the deep chain at depth 400. `harness_lifecycle` ports the open-failure, close-join, cancelled-close, cancelled
committer and storage reopen cases; `harness_live_deltas` captures the Chord operations of `pi.live` commits.
Every TS `harness-*.test.ts` has a Rust counterpart except where the Not ported list above says otherwise;
`harness-{nested-tools,nested-tools-restart,tools-recovery,tasks-recovery}` are ported case by case in
`harness_{nested_tools,nested_tools_restart,tools_recovery,tasks_recovery}` (helpers in `harness_nested_support`;
reopen cases over `SqliteStorage` on a temp file, crash cases over `ControlledStorage`): 32 of 33, 11 of 11, 9 of 9
and 24 of 24 cases. Dropped: "runs a nested call whose repaired arguments set an optional property to undefined"
(`undefined` values exist only in JS). Changed: the two TS cases that fault a tool task with a non-JSON value
(`details` with a function or a `bigint`) fault it with a throwing `after_tool` hook instead, since
`serde_json::Value` cannot hold such a value; the Rust scheduler reports `missing_task`/`incompatible_task` in the
report message, not in `Error.cause`.
`harness-compaction` is ported case by case in `harness_compaction{,_auto,_more}` (one case dropped: a throwing
`Models.getModel`, impossible with the `Option` return; several same-shape cases are merged into loops; sqlite reopen
uses `MemoryStorage::reopen`). `harness-structured` and `harness-structured-output` are ported in
`harness_structured{,_rounds,_output}` (dropped: the "no ownership" sub-case, `TaskOptions::ownership` is required;
the "not strict JSON" fault triggers use a model `Err` and a panicking task instead). `harness-generation-recovery`
(`harness_generation_recovery`, sqlite file) and `harness-inspect` (`harness_inspect`) are ported in full.

## 9. Tools, images, tool search (`tools/`, `images/`, `tool_search.rs`, `search.rs`)

| TS | Rust | Notes |
| --- | --- | --- |
| `tools/{read,write,edit,bash}.ts`, `index.ts` | `tools/{read,write,edit,bash}.rs`, `tools/mod.rs` | `create_*_tool(options)` returns a `ToolRegistration`; the body calls a plain async function (`read::read`, `write::write`, `edit::edit`, `bash::bash`, `bash::powershell`) over a `ToolHost`. `create_coding_tools(ReadToolOptions)` / `coding_tools()` give the `coding-tools` extension. |
| `tools/env.ts` | `tools/env.rs` | `ToolEnv(Arc<dyn env::ExecutionEnv>)` implements the harness marker trait; `HarnessOptions::env` returns `ToolEnv::shared(env)`, `require_env` downcasts. |
| `tools/path-utils.ts`, `file-mutation-queue.ts` | `tools/{path_utils,file_mutation_queue}.rs` | the queue is a process-wide map of tokio mutexes (FIFO) keyed by file system id and canonical path; the canonical path of a missing file is rebuilt iteratively. |
| `tools/edit-diff.ts` | `tools/{edit_diff,text_diff}.rs` | derived from the coding agent's `edit_diff.rs` / `text_diff.rs` (Myers line diff in place of the `diff` package); the unified patch has jsdiff's `FILE_HEADERS_ONLY` header. |
| `tools/image.ts`, `image-processor.ts` | `tools/{image,image_processor}.rs` | `ImageProcessor` is an async trait over `Vec<u8>`; `to_base64` uses the `base64` crate. |
| `images/index.ts`, `node.ts`, `exif.ts` | `images/{mod,exif}.rs` | `NativeImages` (`image` crate 0.25.9, same pin and formats as `pi-coding-agent`) with `NativeImagesOptions { blocking }`: the default runs on tokio's blocking pool, which stands in for the worker thread. EXIF orientation is read from the bytes as in TS and applied with `rotate`/`flip` (orientations 2-8 checked against the EXIF definition). |
| `tool-search/**`, `search.ts` | `tool_search.rs`, `search.rs` | `tool_search(query, limit, deferred)` is the pure core; `create_tool_search_extension()` registers it (`callers: [Model]`, `replay: safe`). |

`ToolHost` (`tools/mod.rs`) is what the tools use of a call: `env()`, `output_sink()`, `retained_output()`,
`diagnostic()`, `output_window()`, `image_model()`. `ToolExecutionApi` implements it, so the tools need only the existing
public harness API; tests (and scripts) implement it without a running harness, since `ToolExecutionApi` cannot be
built outside the harness. `read` takes `offset`/`limit` as `f64` and keeps JS `slice` semantics (NaN, fractions,
negative and huge values), which the differential test checks against the whole-file reference.

Deviations and skips:

- **T1.** `image_model()` of a `ToolExecutionApi` is always `vision: true` with `DEFAULT_IMAGE_LIMITS`: the harness's
  `ModelInfo` has neither `input` nor `inputLimits.images.resize`. The model-dependent behavior is covered through a
  `ToolHost` that supplies them.
- **T2.** Errors of tools are `pi_durable::Error::msg(..)` with the TS messages; an aborted `bash` is
  `Error::Aborted`.
- **T3.** The image processor encodes RGB when the source has no alpha channel (Photon always encodes RGBA), so a PNG
  candidate is smaller; the algorithm (PNG, then JPEG 80/70/55/40, then 3/4 of the size) is the same.
- **T4.** Skipped: `images/node-worker.ts` and the worker half of `images/node.ts` (blocking pool instead),
  `images/cloudflare.ts` and `images-wasm-module.test.ts` (Workers wasm module), `photon-wasm.d.ts`, the event-loop
  blocking and idle-worker tests of `createNodePhotonImages`, the Node 128 MB heap test of `toBase64`,
  `applyPatch` of the produced patch in `tools.test.ts` (the exact patch text is asserted instead), the Windows-only
  PowerShell run. In `tool-search.test.ts` the fork/reset case and the "extension gone for a while" case are not
  ported. `tools-images.test.ts` uses a 600x600 image against 30 kB where TS uses 2000x2000 against 200 kB (the
  unoptimized `image` crate is slow in debug builds).

Tests: `tests/tools.rs` (35: read, write, edit, mutation queue, powershell, bash over `LocalEnv`),
`tests/tools_read_differential.rs` (400 seeds x 4 trials against the whole-file reference, APNG), `tests/tools_images.rs`
(25), `tests/tool_search.rs` (7, harness-backed `tool_search` cases and ranking); shared helpers in
`tests/tools_support` (`FakeHost`, `HookedEnv` = `LocalEnv` with write/read/exec hooks). `pi-env/tests/differential.rs`
runs `read` and `bash` over `RemoteExecutionEnv` and `LocalEnv` (`gives_the_same_read_and_bash_tool_results`).

New dependencies of `pi-durable`: `base64 =0.22.1`, `unicode-normalization =0.1.25`, `image =0.25.9` (png, jpeg, gif,
webp, bmp; no default features), all already in `Cargo.lock`, none with a lifecycle or build script that fetches code.
