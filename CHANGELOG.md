# Changelog

All notable changes to the `pi-rust` workspace. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

The workspace is a Rust port of the Pi monorepo and is **not** published to
crates.io (see the `publish = false` note in every crate manifest); distribution
is `cargo install --path crates/pi-coding-agent --bin pi`.

## [Unreleased]

### Added

- Tool-permission approvals for interactive mode. `write`, `edit`, `bash`,
  `powershell`, `delete`, `move` and `copy` no longer fail silently when
  `permissionMode` is `default`: the TUI raises a `UiRequest::Select` dialog
  (`Allow once` / `Allow for this session` / `Deny`, cursor defaulting to
  `Deny`). `Allow for this session` records the tool name in a process-local
  allow list. Headless paths (`--print`, `--rpc`) share the same gate and say so
  in the block reason.
- `/permission <default|yolo|status>` slash command, kept in sync with
  `permissionMode` in `settings.json`.
- `SessionStore` backend abstraction with two implementations: `JsonlStore`
  (default, writes upstream-shaped `<ISO>_<uuid>.jsonl` under
  `~/.pi/agent/sessions/`) and `SqliteStore` (`--storage sqlite`).
- Upstream RPC envelope support: the first line is sniffed for `"jsonrpc":"2.0"`,
  and a non-JSON-RPC peer gets the upstream `{type:"response", command, success,
  data}` envelope with the upstream command set. `--mode rpc` is accepted as a
  spelling of `--rpc`.
- `agent_settled`, `queue_update`, `compaction_start` / `compaction_end`,
  `entry_appended`, `session_info_changed` and `thinking_level_changed` session
  events.
- `PI_LEGACY_SYSEXITS=1` restores the pre-flattening exit codes (64 / 70 / 74 /
  78) for scripts that still assert them; signal exits (129 / 130 / 143) are
  unchanged.

### Changed

- The `openai` provider id now means what it means upstream: the Responses API
  family with the full 44-model catalogue. The Rust-only `openai-mirror` id is
  gone, and the one-model Chat Completions catalogue that used to sit behind
  `openai` went with it -- there is no `openai-chat-completions` id to move to.
  The change breaks in two directions: config that pinned `openai-mirror` no
  longer resolves, and `openai` requests now go to `POST /responses` instead of
  `POST /chat/completions`.
- Event-stream field names are camelCase on the wire (`toolCallId`, `toolName`,
  `args`, `isError`, `totalTokens`, `cacheRead`, …), matching upstream, and the
  session files written by this port carry the same names.
- Exit codes are flattened to `1`; only the legacy escape hatch above preserves
  the old values.
- `--tui-mode fullscreen` is explicit rather than implied; `--tui-mode regular`
  reports "not implemented in the Rust port" and exits 1 instead of being
  ignored.
- `--use-theme <name[/origin]>` and `--no-themes` are wired up instead of parsed
  and discarded.
- The idle TUI loop diffs the frame it is about to draw against the one already
  on screen and skips identical frames. Measured on a 100x30 terminal over a 5 s
  idle window: 1862 bytes / 98 chunks written before, 0 bytes / 0 chunks after
  (`docs/parity/tui-idle-traffic.json`).

### Fixed

- RPC `set_auto_retry` and `abort_retry` stopped being stubs. `set_auto_retry`
  swapped a stored boolean for a real `AgentRetryPolicy` applied to the live
  loop via `Agent::set_retry_policy`, and persists to `globalSettings.retry.enabled`;
  `abort_retry` now cancels a retry that is actually waiting on its backoff and
  answers `{"aborted": false}` when there was nothing in flight, where it used
  to always claim a cancellation. RPC mode also honours `retry.enabled` from
  `settings.json` at startup, which it ignored entirely. Aborting does not
  leak into the next turn: arming a fresh wait installs a new cancellation
  token.
- RPC `set_steering_mode` / `set_follow_up_mode` stopped being stubs. Both
  now change how many queued messages reach the model: `all` hands over every
  queued message of that verb in a single assistant response, `one-at-a-time`
  hands over the oldest and waits. Steering is drained before a follow-up
  queued in the same window, as upstream's two queues are. The reported
  default also changed from `all` to `one-at-a-time`, which is upstream's.
- RPC `set_auto_compaction` gates a real check. The threshold evaluation that
  used to run only in the interactive driver now runs between RPC turns and
  emits the same `compaction_start` / `entry_appended` / `compaction_end`
  bracket a manual `compact` does. RPC mode also reads `compaction.enabled`
  from `settings.json` at startup, and a manual `compact` now uses the
  configured token thresholds instead of the built-in defaults.
- A manual `compact` in RPC mode now writes its entry to the session file. It
  rewrote the in-memory history and announced an `entry_appended` event, but
  never appended one, so a resumed session replayed the uncompacted
  transcript and the summary the client was told about was gone.
- All three `set_*` RPC settings now persist to `settings.json`
  (`steeringMode`, `followUpMode`, `compaction.enabled`), matching upstream's
  settings manager. A failed write warns instead of failing the command.
- `Agent::prompt_messages` for handing several user messages to one
  assistant turn — the shape upstream's `all` queue mode produces.
- Compacting during a turn now stops the turn instead of refusing, on both
  surfaces. Upstream `session.compact()` opens with `await this.abort()`
  (`agent-session.ts:1968`) and the interactive `/compact` handler has no
  busy guard of its own, so the RPC `compact` verb and the interactive
  `/compact` both abort the in-flight turn, report its `turn_end`, wait for it
  to release the agent, and then compact. The RPC verb returned
  `"compact: a turn is in flight"` and `/compact` returned
  `"a turn is in flight — abort or wait for it to finish"`, which meant the
  one session you most wanted to compact was the one you could not compact.
- The session-replacing RPC verbs now stop the turn in flight instead of
  colliding with it. Upstream implements `compact`, `switch_session`,
  `new_session`, `fork` and `clone` the same way: an `await this.abort()` at
  the top of the runtime call, via `teardownCurrent`
  (`agent-session-runtime.ts:167-170`). `switch_session` used to answer
  `"switch_session: a turn is in flight"`, and `fork` / `clone` used to
  branch a session file while the outgoing turn was still appending its tool
  results to it. All of them now abort the turn, report its `turn_end`, and
  wait for it to release the agent before rebinding.
- `--model <provider>/<unknown-id>` without `--provider` no longer falls through
  to `default_model()`. It used to answer from the faux provider and exit 0,
  which reads like a successful run; it now reports the unresolved model and
  exits 1, matching upstream's `resolveCliModel`.
- RPC `clear_queue` actually clears. It answered
  `{"steering": [], "followUp": []}` while leaving the messages in the
  channel, so the turn went on to send exactly what the client had just
  been told was dropped. Each queued message now carries the turn's clear
  epoch and is dropped at the point the turn would have sent it, covering
  both the ones still queued and the ones the loop already dequeued.
- `get_state.pendingMessageCount` reports the real queue depth instead of a
  hardcoded `0`, and a queued message stays counted as pending until it is
  sent to the model or dropped.
- `generate_model_catalog.py --check` no longer disagrees with
  `cargo fmt --check` about the generated catalogue's formatting.
- `rpc_mode_executes_the_bash_tool_and_feeds_the_result_back` no longer fails
  about one run in three. It closed the child's stdin straight after writing
  the prompt, and closing stdin is what makes the RPC server drain the turn —
  but it also ends a turn that is still running, so the request carrying the
  bash result back to the model was sometimes never made. The test now waits
  for `agent_settled` before closing stdin.
- Four tests that raced on a shared temporary-directory name no longer collide.

## [0.1.0] - 2026-10-13

First tagged snapshot of the port. Not production-ready: the known divergences
from upstream are tracked in the "Known divergences" table in `README.md` and
in `docs/PARITY_VERIFICATION_2026-10-12.md`.

### Added

- Stateful agent runtime with tool execution and event streaming
  (`pi-agent-core`).
- Multi-provider LLM client — OpenAI, Anthropic, Google, Bedrock, OpenAI
  Responses, OpenAI Codex Responses, Google Vertex, and a faux provider for
  tests (`pi-ai`).
- The `pi` CLI in interactive, `--print` and RPC modes, plus file-pipeline
  processing, extension install/exec commands and session management
  (`pi-coding-agent`).
- QuickJS extension host that loads upstream `.ts` / `.tsx` extensions
  unchanged (`pi-extensions`, `pi-extensions-ffi`, `pi-native-loader`).
- Terminal UI primitives and the interactive shell (`pi-tui`).
- SQLite session backend reading the upstream
  `packages/session-backends/sqlite-node` format (`pi-session`).
- Offline evaluation harness (`pi-evals`) and Criterion benchmarks
  (`pi-bench`).
