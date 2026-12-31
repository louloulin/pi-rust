# Pi Rust — Rust rewrite of the Pi coding agent

This workspace is the Rust port of the Pi monorepo (`packages/agent`, `packages/ai`,
`packages/coding-agent`, `packages/tui`, `packages/protocol`, …). The aim is functional
parity with the existing TypeScript implementation **and** a WASM-hosted extension API
that can load the existing pi extension ecosystem (or close-enough facades of it).

> Status: implemented, not release-ready. The agent loop, the multi-provider LLM
> layer, the `pi` CLI (interactive / print / rpc), and the QuickJS extension host
> all run; the parity audit is
> [`docs/PARITY_VERIFICATION_2026-10-12.md`](docs/PARITY_VERIFICATION_2026-10-12.md)
> and the real-wire end-to-end run is
> [`docs/MINIMAX_AGENT_E2E_2026-10-13.md`](docs/MINIMAX_AGENT_E2E_2026-10-13.md).
> Known divergences from upstream (exit codes, session storage format, RPC
> envelope, event-stream shape) are recorded there; see `docs/PLAN.md` for the
> staged plan and `docs/ARCHITECTURE.md` for the cross-crate design.

## Crate map

| Crate | Mirrors | Status | Notes |
|---|---|---|---|
| `pi-ai` | `packages/ai` | implemented | Multi-provider LLM types + streaming clients |
| `pi-agent-core` | `packages/agent` | implemented | Stateful agent loop, tool execution, events |
| `pi-protocol` | `packages/protocol` | implemented | Wire types shared between crates and WASM |
| `pi-extensions` | new (QuickJS + WASM host) | implemented | Loads pi extensions; targets the `pi-coding-agent` extension JS shape |
| `pi-tui` | `packages/tui` | implemented | Terminal UI primitives |
| `pi-coding-agent` | `packages/coding-agent` | implemented | Interactive CLI binary (`pi`) |
| `pi-mono` | root monorepo meta | implemented | Workspace glue, CLI entry point |
| `pi-evals` | `packages/evals` | implemented | Offline-first eval harness + regression suites |

## Known divergences from upstream pi 1.1.0

Everything below is deliberate and written down rather than discovered later.
**pi-rust only** means this port has the capability and upstream 1.1.0 does
not; **not implemented** means upstream has it and this port refuses to fake it.

| Area | Divergence | Why |
|---|---|---|
| TUI idle repaint | Aligned. The loop renders the App into an owned buffer and only hands it to the terminal when it differs from the frame already on screen, so standing idle writes **0 bytes** in a 5 s window — against 1862 bytes before, for a byte-identical repaint every 50 ms (`CSI m` x3, `CSI 0m`, `CSI ?25l`). | ratatui's cell diffing only suppresses *cell* writes; the per-frame style resets and cursor-hide still went out on every tick. Repainting the same picture is not free for the terminal, and the byte count was the one metric where pi-rust trailed the TypeScript build. A resize changes the area and falls out of the comparison as a change, so it needs no separate invalidation. |
| Unresolvable `--model` | Aligned. With `--provider X`, an id X does not list is still sent as typed (upstream's "custom model id", with the warning), because the provider answers with its own diagnostic. **Without** `--provider`, an id that matches nothing in the whole catalogue now exits `1` naming the model. | It used to return "no model requested" and fall through to the default provider, so `--model stale-provider/gpt-5.5` produced exit 0 and a plausible reply from a model the user never asked for — invisible, and reachable by exactly the config that outlives a provider rename. |
| `openai` provider id | **Breaking rename, now aligned.** `openai` is the Responses provider with upstream's 44-model catalogue, transcribed 1:1 — `openai/gpt-5.4` resolves and dials `POST /responses`, so a config or script naming `provider: "openai"` means the same thing in both builds. Two ids disappear: `openai-responses` (the port's old name for that catalogue — rewrite it to `openai`) and, with it, the Chat Completions entry point that used to sit under `openai`. | The port used to file upstream's `openai` catalogue under `openai-responses` and leave `openai` on Chat Completions with a single model, so `--provider openai --model gpt-5.4` warned "custom model id" here and worked upstream. Upstream has no Chat Completions provider for OpenAI either, so matching it means dropping that path: point `OPENAI_BASE_URL` at a Responses-speaking gateway, or use a compatible-family provider (`deepseek`, `groq`, `openrouter`, …) for `/chat/completions`. `scripts/parity/provider_catalog_diff.py` reports `openai` at 44/44 models, 0 missing. |
| Tool permission gate | **pi-rust only.** `--yolo`, `--permission <default\|yolo>`, `/permission`, and a `permission` setting in `settings.json`. In `default` mode `write` / `edit` / `bash` / `powershell` / `delete` / `move` / `copy` are blocked until the interactive dialog answers *Allow once* / *Allow for this session* / *Deny* (cursor starts on Deny). Headless (`--print`, `--rpc`) has no dialog, so it refuses with a message naming `--yolo`. | Upstream 1.1.0 ships no permission model at all. This is a safety net the port added, not a mirror of upstream. |
| `--tui-mode` | `--tui-mode fullscreen` works and is the default. `--tui-mode regular` **is not implemented** and exits 1 with an explicit "not implemented in the Rust port" diagnostic. | `pi-tui` ships one renderer, the fullscreen one. Accepting `regular` silently would hand the user a different experience from the one the flag names. |
| `--storage <jsonl\|sqlite>` | **pi-rust only.** `jsonl` (default) writes upstream's `<ISO>_<uuid>.jsonl`; `sqlite` writes the `pi-session` database. | Upstream has exactly one storage format. The port grew a second, so it needs a switch — and the default is the one upstream can read. |
| Session storage, headless | Aligned with upstream: `~/.pi/agent/sessions/--<encoded-cwd>--/<ISO>_<uuid>.jsonl`, upstream's v3 entry lines (`session` header, then `message` / `compaction` / `session_info` entries). `pi session list` and `--continue` scan `.jsonl` and `.sqlite` alike. | A session the other build cannot find is not a session. |
| Session storage, interactive TUI | Aligned. The interactive transcript store writes whatever `--storage` names (JSONL by default) and `/resume`, `/tree`, `/fork` and `/clone` attach to either backend: the tree, fork and clone paths read through one `SessionStore` view, so a JSONL session navigates exactly like a SQLite one. Resuming a session keeps *its* backend, not the one `--storage` would pick for a new session. | The interactive `/tree`, `/fork`, `session stats` and extension `ctx.sessionManager` projections used to be built only on the `pi-session` entry tree; they now share the backend-agnostic reader so the default (JSONL) is a first-class session, not a downgrade. |
| `--rpc` protocol | Aligned. Strict JSON-RPC 2.0 **and** upstream's `{ id?, type: "response", command, success, data? }` envelope, both on the same stdio transport; the dialect is chosen from the first stdin line. Agent events are identical objects in both — wrapped in a `notification` for JSON-RPC, bare for the envelope. `--mode rpc` and `--rpc` are the same surface. | Upstream does not use JSON-RPC here. A script written for either side has to work against the port. |
| Upstream RPC commands served | All 33 of upstream's commands are accepted, `fork` and `clone` included, and all 33 now have a consumer — none of them is a stored value nothing reads (see the next two rows). `fork` branches at a selected user message (`position: "before"` by default) and `clone` copies the session to its leaf (`position: "at"`); both write a new session file that keeps the source's backend and re-chains the copied path. | Upstream's session file is a tree of entries with a movable leaf, and branching it is a file copy plus a re-chain — not a new on-disk format. The port's JSONL writer carries the same `id`/`parentId` links, so `fork`/`clone` reduce to `createBranchedSession` on both backends and no longer need to refuse. |
| `steer` / `follow_up` delivery point | Both are queued and delivered at the **next turn boundary**, and both are refused with `no turn is in flight; send "prompt" first` when nothing is running. `get_state.pendingMessageCount` reports the real depth, and `clear_queue` really drops what it claims to drop. | Aligned, and it was worth checking rather than assuming. Upstream's `Agent.steer()` only enqueues (`agent.ts:284`) and `agent-loop.ts` polls the queue at two points — the top of the inner loop (`:195`) and after `turn_end` (`:257`) — so upstream's `steer` interrupts the *tool-call loop*, not a stream that is already being read. Neither side can inject into an in-flight SSE response, so there is no difference to close here. The refusal when idle is deliberate: dropping the message would leave a client believing it was delivered. |
| `compact` | Compacting while a turn is running **stops that turn** and compacts what it left behind, rather than refusing. The stopped turn reports its own `turn_end` with `stop_reason: "aborted"`, and the slot is free for the next `prompt` when the command returns. | Upstream `session.compact()` opens with `await this.abort()` (`agent-session.ts:1968`). Refusing instead meant a client could not compact the one session it was actively working in. Waiting for the aborted task to release the agent lock is the extra step this port needs — compaction rewrites the history the next prompt is built from, and upstream's `waitForIdle()` has no exact counterpart here.
| RPC session recording | Every turn is appended to the session file, and `get_state.sessionFile` names it from the first call, as upstream does. The header records the working directory (not the session directory), which is what lets upstream's loader re-derive the directory name and find the file. `switch_session` re-opens the target file for appending without re-writing the history it just replayed. | Upstream's RPC mode persists every turn. A transcript that only survives in memory is not a session log. |
| Exit codes | Aligned. Every ordinary failure exits `1`; `SIGINT` / `SIGTERM` keep `130` / `143`. `PI_LEGACY_SYSEXITS=1` restores the old sysexits codes (64 / 65 / 66 / 69 / 70 / 74 / 78). | Upstream has no sysexits layer. A script written against this port checked for `64`/`78` and broke against upstream. |
| `usage` object | Aligned. `cacheRead` / `cacheWrite` / `cacheWrite1h` / `reasoning` / `totalTokens` / `cost` on the wire, in upstream's spelling. `cost` is computed from the model catalog's per-1M rates where a row exists and is left at zero where it does not; `reasoning` and `cacheWrite1h` are emitted when a provider reports them and omitted (`null`) otherwise, which is upstream's own "absent, not zero" shape. The same fields are written into the session file, so a TypeScript build reads them back. | The fields exist upstream and the port now has both the provider parsers and a pricing table, so emitting them is honest rather than constant nulls. The honest limits (a model with no catalog price reports `cost: 0`) are the same ones upstream has for an unlisted model. |
| `--list-models` | Lists the whole built-in catalog. Upstream lists only the models whose credentials are present. | The two builds define "available" differently; narrowing this one would make the output unpredictable for scripts. |
| Session events | Aligned. Upstream's `AgentSessionEvent` extensions are on the wire with upstream's field names: `agent_settled`, `queue_update` (`steering` / `followUp`), `thinking_level_changed`, `entry_appended`, `session_info_changed`, `compaction_start` / `compaction_end`. All of them are emitted, `compaction_start` / `compaction_end` included — a compaction is bracketed by the start and end events on both the manual and the automatic path, and the end event carries the stored compaction entry. | The compaction events used to fire nowhere because compaction ran only in the TUI. They now go through the same `App::dispatch_session_event` router the other session events use, so a compaction started by `/compact` and one started by the automatic threshold are reported identically, and a failed compaction still emits its (entryless) end event. |
| Legacy session files | A Stage-4 transcript (one `SessionEntry` per line, no `session` header — what this port and the interactive TUI used to write) is detected and rewritten to the upstream v3 layout on the next `--continue` / `/resume`. The original file is never deleted or modified. | Skipping it would make every session recorded that way disappear from `--continue` with only a warning on stderr. The rewrite is what makes the new default readable without asking the user to run a migration by hand. |
| RPC verbs that report success but do nothing | **None.** All 33 commands now have a consumer: `clear_queue` drops the queued messages, `set_auto_retry` / `abort_retry` drive the live retry policy, `set_auto_compaction` gates a check that runs between turns, and `set_steering_mode` / `set_follow_up_mode` change how many queued messages one assistant response sees. The last three also write `settings.json`, so the choice survives a restart. | A verb that echoes a value nothing reads is worse than one that refuses: a client gets `success: true` and a session that behaves exactly as before. `envelope::CommandInfo::implemented` exists for the honest answer if a verb ever needs it again. |
| Queue modes | `one-at-a-time` (upstream's default for both) hands the oldest queued message to the model and waits for its answer; `all` hands over every queued message of that verb at once, so the model answers them together. Steering is always drained before a follow-up queued in the same window, and `get_state` reports the modes it is actually applying. | Upstream keeps two queues (`agent.ts:176-177`) and `PendingMessageQueue.drain()` returns the whole queue for `all` and only its head otherwise. This port has one channel, so the two verbs are separated by a tag on each message and reordered at the single drain point the turn has. |
| Automatic compaction in RPC mode | The check runs between turns — never during one — on the same two signals the interactive driver uses: the turn's context plus the configured reserve crossing the model's window, or a provider overflow signal. It emits the same `compaction_start` / `entry_appended` / `compaction_end` bracket a manual `compact` does, and writes the entry to the session file either way. | The check used to exist only in the interactive driver, so `set_auto_compaction` had nothing to switch and RPC sessions grew without bound. A compaction that is announced but not written is worse than none: the client is told the history was summarized and a resumed session replays it in full.
| Extension host surface | **not implemented** for 7 names: the web globals `PerformanceResourceTiming`, `ReadableByteStreamController`, `ReadableStreamBYOBReader`, `ReadableStreamBYOBRequest`, `URLPattern`, and the `node:` members `module.register` and `async_hooks.createHook`. Nothing is stubbed: an extension that reads one fails loudly (`ReferenceError` for a global, a missing export for a `node:` member) instead of getting a plausible-looking wrong answer. `async_hooks` is the case worth naming -- a `createHook` that never fires would look like a working hook. | All 7 have **0 references** across the upstream example extensions in this checkout (`packages/*/examples`), so nothing that ships today can hit them, and the coverage gate `scripts/extension_api_coverage.py` is what keeps that true. Each needs a real implementation rather than a stub: `URLPattern` has no correct partial form, and a `ReadableStream` BYOB reader is a state machine over the existing reader. |

## Installing

Requires Rust 1.85+ (edition 2021; the pinned toolchain in `rust-toolchain.toml`
is 1.95). `pi` is the `pi-coding-agent` binary; install it straight from the
checkout:

```bash
cargo install --path crates/pi-coding-agent --bin pi --locked
pi --version
```

`--locked` matters here: the workspace pins exact versions for several crates
(`url`, `tungstenite`, `rustix`, `libloading`, `crossbeam-queue`, `cpufeatures`),
and without it a fresh resolve can pick a different patch release than the one
the tests ran against. Use `--root <dir>` to install somewhere other than
`~/.cargo/bin`.

The workspace is **not** published to crates.io. Every crate is wired to its
siblings with `path` dependencies, which Cargo cannot vendor on the registry
side, so `cargo publish` would fail on the first crate. Each manifest records
this as an explicit `publish = false` rather than leaving it implicit.

## Building

```bash
cd pi-rust
cargo build --workspace
cargo test  --workspace
```

`scripts/ci.sh` runs the full gate: `cargo fmt --check`, `cargo clippy
--workspace --all-targets -D warnings`, then `cargo test --workspace --locked
--no-fail-fast`, then the extension-API coverage scripts.

**Budget ~14 GB of free disk before starting it**, and export these first —
they drop debug info from every artifact and cut the total by roughly half:

```bash
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
```

The peak is the test link, not the build. `pi-extensions` alone has 99
integration test files; Cargo builds one executable per file and each links
QuickJS, `zstd-sys` and `wasmtime` statically, so the crate contributes about
10 GB of `target/debug/deps` on its own. Below the budget the failure is
`ld: write() failed, errno=28` (`ENOSPC`) during linking, which reads like a
compiler bug and is not one.

If the disk cannot be freed, `[profile.test] strip = "symbols"` in the
workspace manifest cuts that by about 38%: a linked test binary measured
126 MB here, of which 48.7 MB is `__LINKEDIT` and 37.9 MB of that is the symbol
table (`CARGO_PROFILE_TEST_DEBUG=0` already removed `__DWARF` entirely). The
cost is that a failing test's panic backtrace shows addresses instead of
function names, so it is a temporary measure for a full gate run, not a
permanent setting.

## Layout

```
pi-rust/
├── Cargo.toml                  # workspace manifest
├── crates/                     # one crate per pi package
│   ├── pi-ai/
│   ├── pi-agent-core/
│   ├── pi-coding-agent/
│   ├── pi-tui/
│   ├── pi-protocol/
│   ├── pi-extensions/
│   ├── pi-mono/
│   └── pi-evals/
└── docs/
    ├── PLAN.md                 # staged delivery plan
    └── ARCHITECTURE.md         # cross-crate design notes
```

## Relationship to the upstream TS repo

This directory is **not** a fork — it is an independent workspace kept next to the
existing `pi/` checkout (TypeScript source) so we can reference and cross-check
behaviour during the port. Because the crates are not registry-distributed (see
[Installing](#installing)), they keep their plain names — `pi-ai`,
`pi-agent-core`, `pi-coding-agent`, and so on.
