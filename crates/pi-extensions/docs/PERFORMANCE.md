# Performance — the budgets this host is held to

Three numbers decide whether the host feels fast, and each has a gate that
fails when someone gives it back. The figures are from one machine (Apple
silicon, release build, 2026-10-11) and are here to be compared against, not
to be quoted as a guarantee: what is enforced is the *gate*, and the gate is
written so that a slower machine still passes.

The load figures are the *first* run after each release build (the caches are
content-addressed, so a rebuilt binary whose extensions did not change still
hits them — but the filesystem has just been written to by the build, and the
first run is measurably slower for that reason alone).

| Surface | Budget | Measured | Gate |
|---|---|---|---|
| Extension load, warm cache, 31 modules | < 2.0 s | **0.74–0.79 s** | `tests/extension_load_perf.rs` |
| Extension load, first run (cache filling) | < 3.0 s | **1.63 s** | same test |
| One turn's own orchestration | < 10 ms | **1.3 ms** (`hook_ms`, log only) | *no assertion* — see below |
| One idle frame, 24-message transcript | < 1 ms | **0.45 ms** avg, 0.54 ms worst | `tests/render_frame_perf.rs` |
| One frame while a thinking block streams | < 10 ms | **3.6 ms** avg, 6.4 ms worst | same test |

## Extension load

`cargo run --release -p pi-coding-agent -- print "x"` with
`RUST_LOG=pi_extension=debug` prints one `extension loaded … elapsed_ms=` line
per extension; the sum is the load's critical path (the load is sequential).
`tests/extension_load_perf.rs` asserts the *property* rather than the
absolute time — a warm load must not be slower than the cold one — because
that is what the transpile cache buys and what a regression would remove.

What made it fast, and what would make it slow again:

* the **transpile cache** (`compile_source_cached` +
  `default_cache_dir()`) is consulted on the dependency path. It was not,
  for a while: the loader passed `None`, so every boot re-ran SWC over every
  imported module. That is the single biggest lever here — 1.45 s → 0.78 s
  on the machine above — and the reason the gate exists. The cached path
  uses the *strict* cache helper (`try_get_or_insert_with`): the lenient one
  turns a transpile failure into a comment plus the raw source, which is
  right for the entry file and wrong for a helper, where it would surface as
  a syntax error naming no source.
* the **bytecode cache** (`module_cache::bytecode`) answers the engine's
  parse. A hit restores the declared module without the parser.
* the remaining cost is the engine evaluating the largest bundles
  (`pi-subagents` alone is ~700 ms of a warm load, a 790 kB bundle). That is
  QuickJS's parser and evaluator, not this host's code, and shrinking it
  means loading less JavaScript — a packaging question, not a runtime one.

### Where the load's second actually goes (2026-10-12)

`pi print "ok"` with the 28 installed extensions spends ~1.0 s of process CPU
*before* the turn starts; with `--no-extensions` the same command spends 0.02 s.
Measuring each entry on its own (`HOME` sandboxed to an empty directory, `-e
<entry>`, user CPU minus the 0.04 s no-extension baseline) attributes it:

| extension | CPU | module graph | what it does at load |
|---|---|---|---|
| `self-awareness.ts` | ~0.39 s | 4 modules / 11 KiB | `execFileSync(self-status.sh)` |
| `pi-lens` | ~0.33 s | 19 modules / 14 KiB | several `git` commands |
| `pi-subagents` | ~0.13 s | 327 modules / 7.1 MiB | evaluate the bundle |
| `pi-mcp-adapter` | ~0.11 s | 299 modules / 6.0 MiB | evaluate the bundle |
| the other 24 | ~0.07 s | — | — |

Two facts matter here, because they decide whether there is anything left to
optimise on this side:

* **The expensive extensions are not the big graphs.** The two biggest module
  graphs (327 and 299 modules) cost *less* than the two smallest ones: the
  transpile and bytecode caches already answer them, and what is left is
  QuickJS evaluating the bundle.
* **The expensive extensions are shelling out.** `self-status.sh` costs
  0.42 s user + 0.18 s sys **on its own**, which is the whole of
  `self-awareness`'s share plus change; `pi-lens` runs `git`. This host's
  spawn path adds nothing measurable on top: ten `execFileSync("/bin/true")`
  calls from a probe extension land below the measurement floor, against
  ~2 ms each under node.

So the load's remaining second is extension-authored child-process work. A
host change that made it faster would have to change what the extension does
(do the work lazily or off the critical path), which is the extension's
decision — `pi` ships it unchanged on purpose.

## A turn

`RUST_LOG=pi_extension=info` prints `turn prompt_content entered`,
`turn before_agent_start hook_ms=` and `turn run done run_ms=`. The gap
between the first two is this host; the third minus the second is the
provider.

Measured: `hook_ms=1.3` on 2026-10-10, `hook_ms=1.1` on 2026-10-12 — and on
that run the host's own accounting said `run_ms=8210` of which `open_ms=7884`
(the provider's first token) and `stream_ms=320`. The host is not the slow
part of a turn. There is
**no assertion** on this number, deliberately: `hook_ms` is a field on a log
line, and a test would have to re-run a turn to read it — the timing of a
turn on a loaded CI machine says more about the machine than about the host.
What *is* asserted is the part a user can feel: that the footer shows a
running clock from the moment the turn starts.

What a user actually waits for, measured on the same machine:

* **provider latency** — a rate-limited gateway answered in 15.1 s. The host
  does **not** retry (`pi_agent_core::retry::RetryPolicy::default()` has
  `max_retries: 0`, so `retry_assistant_call` runs a single attempt), which
  means that 15.1 s is the provider's own and no pi-side change can shorten
  it.
* what the host owes the user during such a wait is that the wait is
  *visible*: the footer paints `⠋ <elapsed>` from the moment the turn is
  submitted (`App::tick_busy_feedback`, tested in `tests/busy_feedback.rs`),
  so a slow provider reads as a running clock rather than a frozen UI.

## A frame

`tests/render_frame_perf.rs` renders 200 frames over a long transcript and
prints the totals; `tests/lum*_frames.rs` do the same for specific
interactions. Measured on the machine above:

```
[idle]   200 frames over a 24-message transcript: avg 452µs,  worst 536µs
[stream] 200 frames while thinking grows to ~16000 chars: avg 3.6ms, worst 6.4ms
```

The idle number is the one that matters for typing: it is decoupled from
transcript size by the per-width layout cache and the `changed_rev` dirty
marking, so a long session does not make the composer feel slow. The
streaming number is per *delta*, and a delta only arrives when the model
sends one — against the 50 ms render beat it leaves the frame loop idle
most of the time.

## The external bar

The budgets above are this repository's own. The bar they are held against is
the **Node implementation of the same tool, on the same machine**, and the one
comparison that is measurable here is the engine's floor — the cost of
starting the runtime and printing something, before any extension is in play:

```
$ time node packages/coding-agent/dist/bundle/cli.js --version
0.14-0.16 s            (pi 0.85.1, node v24.16.0)
$ time pi-rust/target/release/pi --version
<0.01 s
```

Same command, same machine, same question. **≥14×**, and it is the number that
does not depend on which extensions a machine happens to have installed.

The Rust side also reports its own phases, so anyone can reproduce them
without a profiler:

```
$ RUST_LOG=pi_extension=debug target/release/pi print "x" | grep -E "elapsed_ms|loaded"
extension discovery finished elapsed_ms=0   candidates=29
extension host boot finished (runtime + prelude) elapsed_ms=37
extension loaded … elapsed_ms=…
```

**The comparison that is *not* available here, and why.** The extension-load
numbers have no Node counterpart on this machine: the Node implementation at
this checkout (v0.85.1) cannot load the same extension set. It fails on
`pi-subagents`'s `import { toToolDeclaration } from "@earendil-works/pi-ai"` —
the same gap this port closed in `runtime/prelude.mjs`, which means the Rust
side is *ahead* of this Node checkout on that surface rather than behind it.
Two further differences prevent a like-for-like run: the Node checkout has no
`node_modules` (its extensions need `jiti`, which the workspace install cannot
supply here), and its CLI accepts `-e` together with `-ne` where this one
declares them as conflicting flags. Stating that plainly is better than
quoting a comparison that measured two different things.

## What is deliberately not budgeted

* **Provider time.** Nothing in this repository can bound it, and a budget
  that counted it would fail on every slow day.
* **Cold start with no cache at all.** The first run over a fresh corpus pays
  the full SWC pass; that is the price of the cache and it is paid once per
  machine. `tests/extension_load_perf.rs` prints it so a change that makes it
  pathological is visible, but it is not asserted — a machine building forty
  extensions for the first time is expected to take seconds.

## Multi-turn soak (2026-10-12)

`pi --rpc` driven by a script over a stored-credential provider
(`minimax-cn/MiniMax-M2.7`), one turn at a time, 28 extensions loaded:

| run | turns | failures | steady median | RSS |
|---|---|---|---|---|
| plain prompts | 30 | 0 | 1.17 s | 95 → 103 MiB |
| plain prompts | 60 | 0 | 1.05 s | ended **64 MiB lower** than it started |
| `bash` tool each turn | 30 | 0 | 3.20 s | 162 → 100 MiB |

The falling RSS is the macOS allocator returning pages under memory
pressure, not a leak — a leak grows, this shrinks. Per-turn cost splits
the same way it does in a single turn:

* plain: `open` 9.5 s + `stream` 4.9 s of a 14.4 s total. The extension
  host's own `hook_ms` was **0.0** on every one of the 40 turns.
* tool turns: 60 provider calls cost 122.5 s of a 124.2 s total, so the
  host's share — tool dispatch, a `bash` spawn, event plumbing — is about
  **60 ms per turn**.

## Idle cost (2026-10-12)

The TUI in a real PTY (120×34, `tmux`), cumulative CPU sampled across a
15 s window so `ps %cpu`'s lifetime average cannot hide it:

| corpus | idle CPU (one core) |
|---|---|
| `--no-extensions` | **0.53 %** |
| the 28 installed extensions | **2.47 %** |

Loading one extension at a time against an empty agent dir puts every
single one between 0.83 % and 1.50 % — within noise of the 0.83 % the
same corpus reaches with no extension at all. So nothing installed is
pathological: the ~2 points over bare are the sum of 28 small
contributions, and the floor itself is the host's frame loop.

## Scripted use must not wait on stdin (2026-10-12)

`pi print "<prompt>"` drained piped stdin to EOF before doing anything,
which is what upstream does — and which means any parent that spawns pi
with an inherited pipe it never writes to waits forever. Reproduced 4/4
under `sleep 60 | pi print "x"`: the process sat in `read(0, …)` until
something killed it, with the prompt already in hand and nothing ever
arriving on the pipe.

The rule now is: stdin is read to EOF only when it has to be. A bare
`pi print` takes its prompt from stdin, so that still blocks. When an
inline prompt was supplied, `read_stdin_if_piped_available` takes only
the bytes that are already there and returns `None` on `EAGAIN` —
`echo ctx | pi print "x"` and `pi print "x" < file` behave exactly as
before, because their bytes (or the EOF) are waiting when the call is
made. `PI_STDIN_BLOCK=1` restores the blocking read for a producer that
writes late (`sleep 5; echo ctx | pi print "summarise:"`), which is the
one case that gives something up.

Measured after the fix: **0.05 s** to exit under the same `sleep 60 |`
spawn that previously never returned. The regression cover is
`tests/print_mode_stdin.rs`: the open-pipe case must exit inside a
deadline with the reply on stdout, and the prompt-from-a-closed-pipe
case must still work.
