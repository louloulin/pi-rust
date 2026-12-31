# Red / green — provider registration and `--no-session`

Every regression test in this branch was run twice: once against a build of
`git HEAD` (`4fa124e73`) and once against the working tree. A test that was
green from the start would not prove the bug existed, so the red output is kept
here next to the green one.

- RED = `/tmp/pi-head-red.2IueBw/pi-rust` — `git archive HEAD pi-rust |
  tar -x`, then `cargo build --offline`.
- GREEN = this working tree.

Both sides run the *same* test file, copied in unchanged; only the library
source differs.

```sh
# red
cp pi-rust/crates/pi-coding-agent/tests/extension_provider_llm.rs \
   /tmp/pi-head-red.2IueBw/pi-rust/crates/pi-coding-agent/tests/
(cd /tmp/pi-head-red.2IueBw/pi-rust && \
   cargo test --offline -p pi-coding-agent --test extension_provider_llm)
# green
(cd pi-rust && cargo test --offline -p pi-coding-agent --test extension_provider_llm)
```

## 1. An api-less `streamSimple` provider must become routable (P0-3)

The test writes the shape `@llmgates_api/pi-llmgates-provider` registers at
boot — a native `Provider` object with no `api`, an empty `getModels()`, its own
`streamSimple`, registered twice (once at load, once by the catalog-refresh
path) — and drives it through `wiring::load` → `apply_registered_providers`.

### RED (HEAD)

```
$ cargo test --offline -p pi-coding-agent --test extension_provider_llm
running 2 tests
test a_handler_less_api_less_provider_is_still_skipped ... ok
test an_api_less_handler_owned_provider_re_registers_and_becomes_routable ... FAILED

failures:

---- an_api_less_handler_owned_provider_re_registers_and_becomes_routable stdout ----

thread '...' panicked at crates/pi-coding-agent/tests/extension_provider_llm.rs:135:5:
assertion `left == right` failed: an api-less streamSimple provider must be routable, not skipped
  left: []
 right: ["llm"]

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured
```

`left: []` is the whole bug: the provider was skipped, so `--provider llm`
stopped being answerable as soon as the extension load path ran.

### GREEN (working tree)

```
$ cargo test --offline -p pi-coding-agent --test extension_provider_llm
running 2 tests
test a_handler_less_api_less_provider_is_still_skipped ... ok
test an_api_less_handler_owned_provider_re_registers_and_becomes_routable ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured
```

The second test is the guard the fix keeps: a registration that names no family
*and* brings no handler is still skipped, so the change did not turn "skip" into
"accept everything".

## 2. `--no-session` must leave nothing behind (P0-6)

`pi --print --no-session --session <id>` against a build of HEAD; the control run
in the same test omits `--no-session` and asserts the file *does* appear, so a
green result cannot come from a path that never writes.

### RED (HEAD)

```
$ cargo test --offline -p pi-coding-agent --test cli_no_session
running 2 tests
test a_print_run_without_the_flag_writes_the_named_session ... ok
test no_session_wins_over_session_and_leaves_nothing_behind ... FAILED

failures:

---- no_session_wins_over_session_and_leaves_nothing_behind stdout ----

thread '...' panicked at crates/pi-coding-agent/tests/cli_no_session.rs:150:5:
`--no-session` must leave no `<id>.sqlite` (nor `<id>.jsonl`) behind: [
    "demo-id.sqlite",
]

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured
```

### GREEN (working tree)

```
$ cargo test --offline -p pi-coding-agent --test cli_no_session
running 2 tests
test a_print_run_without_the_flag_writes_the_named_session ... ok
test no_session_wins_over_session_and_leaves_nothing_behind ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured
```

Reproduced by hand as well:

```
$ D=$(mktemp -d)
$ target/debug/pi --print hello --provider faux --model faux-model --session-dir "$D" --session demo-id
(faux) hello
$ ls "$D"
demo-id.sqlite                       # without the flag

$ target/debug/pi --print hello --provider faux --model faux-model --no-session --session-dir "$D" --session demo-id
(faux) hello
$ ls "$D"
                                     # empty with the flag
```

## 3. Generated catalogue gate

`crates/pi-coding-agent/tests/model_catalog_generation.rs` re-reads
`packages/ai/src/providers/data/*.json` and asserts the generated artifact is a
field-for-field transcription of all **1513** models across the **39** static
providers, and that the generated Rust module carries one table per provider
with one row per model. There is no red side to record: the artifact did not
exist at HEAD (the port's hand-written table listed 349 ids), so the "before"
is the absence of the file, and `provider-catalog-diff.md` is the diff that
quantifies it.
