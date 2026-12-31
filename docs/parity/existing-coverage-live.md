# Existing coverage scripts — live run, 2026-10-12 (after baseline regeneration)

Raw transcripts from the five coverage scripts that were already in
`pi-rust/scripts/`. Every number below is the script's own stdout; none is
typed by hand.

Three checked-in baselines were **stale** before this run and were regenerated
with each script's `--write-baseline`. The deltas are listed under each
transcript: the checked-in value was the one the parity docs quoted, so a doc
that said "98.4% extension-API coverage" was reading a baseline that three
months of commits had already outgrown.

## `extension_api_coverage.py --check`

```
$ python3 pi-rust/scripts/extension_api_coverage.py --check
refresh with: python3 pi-rust/scripts/extension_api_coverage.py --write-baseline
extension API surface — upstream TypeScript vs the shim's real object literals

axis              covered    gap  missing   size  covered %
-----------------------------------------------------------
pi                     26      0        0     26     100.0%
ctx.ui                 28      0        0     28     100.0%
ctx                    25      0        0     25     100.0%
sessionManager         14      0        0     14     100.0%
tool                   13      0        0     13     100.0%
theme                  12      0        0     12     100.0%
component               5      0        0      5     100.0%
-----------------------------------------------------------
TOTAL                 123      0        0    123     100.0%
unrecorded improvement: ctx.ui.setWorkingIndicator: `gap` -> `covered`
unrecorded improvement: component.handleMouse: `missing` -> `covered`
[exit 0]
```

Baseline regeneration (`--write-baseline`, same run):

| entry | checked in | live |
|---|---|---|
| `component.handleMouse` | `missing` | `covered` |
| `ctx.ui.setWorkingIndicator` | `gap` | `covered` |
| TOTAL | 121/123 = 98.4 % | 123/123 = 100.0 % |

`FEATURE_GAP_ANALYSIS.md` still quotes the 98.4 % figure; it is the stale
baseline, not the code.

## `extension_event_coverage.py --check`

```
$ python3 pi-rust/scripts/extension_event_coverage.py --check
documented: 36 events; extracted upstream: 36
in sync: the parity doc's event list matches the code
[exit 0]
```

## `extension_module_coverage.py --check`

```
$ python3 pi-rust/scripts/extension_module_coverage.py . --check
baseline wired: 31   measured wired: 55
  NEW        cipher is now wired
  ...  (24 modules in total; see the JSON baseline)
[exit 0]
```

Baseline regeneration: 31 → **55** wired modules (`--write-baseline`). The
24 additions are `cipher`, `fs_cp`, `fs_descriptors`, `fs_dir`, `fs_paths`,
`fs_stats`, `fs_watch`, `http2_client`, `kdf`, `model_registry`, `net_tcp`,
`sdk_agent`, `sdk_toolkit`, `session_state`, `signing`, `sqlite`,
`structured_clone`, `web_binary`, `web_platform`, `web_socket`, `web_streams`,
`webassembly`, `x509`, `zlib_stream`.

## `extension_ecosystem_coverage.py --check`

```
$ python3 pi-rust/scripts/extension_ecosystem_coverage.py --check
  node: specifier     3271 / 3271   100.0%   0 specifier(s) uncovered
  node: bare alias   24410 / 24410  100.0%   require("fs") and friends
  web globals        18425 / 18425  100.0%   5 node global(s) absent from the host
  node: member       13472 / 13476  100.0%   2 member(s) the host does not publish
  plan list (70)     22778 / 22778  100.0%   how much of the *scoped* work is done
  combined           35168 / 35172  100.0%   node: specifier + web globals
ecosystem coverage ok — 100.0% combined
[exit 0]
```

Regenerating this baseline was a no-op (byte-identical), so the checked-in
value was already current.

Known holes, printed rather than hidden:

- 5 web globals absent from the host: `PerformanceResourceTiming`,
  `ReadableByteStreamController`, `ReadableStreamBYOBReader`,
  `ReadableStreamBYOBRequest`, `URLPattern` — all with 0 corpus references.
- 2 `node:` members the host does not publish: `node:module.register` (3 refs),
  `node:async_hooks.createHook` (1 ref).

## `telemetry_schema_parity.py`

```
$ python3 pi-rust/scripts/telemetry_schema_parity.py
telemetry schema parity: OK — 12 spans, 81 attributes, identical to packages/agent
[exit 0]
```

(No `--check` flag; the script always compares live.)

## `keybinding_coverage.py` (pi-rust)

```
$ python3 pi-rust/scripts/keybinding_coverage.py pi-rust
tui.*: 49/49 consumed
app.*: 43/43 consumed
in sync: 0 known-unconsumed id(s)
[exit 0]
```

## Reproduce

```sh
cd /Users/louloulin/appx/pi
python3 pi-rust/scripts/extension_api_coverage.py --check
python3 pi-rust/scripts/extension_event_coverage.py --check
python3 pi-rust/scripts/extension_module_coverage.py . --check
python3 pi-rust/scripts/extension_ecosystem_coverage.py --check
python3 pi-rust/scripts/telemetry_schema_parity.py
python3 pi-rust/scripts/keybinding_coverage.py pi-rust
```
