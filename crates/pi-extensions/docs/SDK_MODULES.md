# `@earendil-works/*` SDK virtual modules

Upstream pi extensions do not only import Node builtins — they import
pi's own SDK packages, which hold the TUI components and the
coding-agent helpers:

```
@earendil-works/pi-tui            Text / Box / Container / SelectList / …
@earendil-works/pi-coding-agent   defineTool / getAgentDir / parseFrontmatter / …
@earendil-works/pi-ai             Type / StringEnum / uuidv7 / calculateCost / …
@earendil-works/pi-agent-core     Agent (type-only imports otherwise)
@earendil-works/pi-ai/compat      provider registry + event stream + builtin apis
@earendil-works/gondolin          third-party sandbox VM (unbridged)
```

The Rust port embeds QuickJS and has no `node_modules`; the shim ships
these packages as **virtual modules** so the same specifiers resolve.
This document is the port's counterpart to
[`docs/NODE_BUILTINS.md`](NODE_BUILTINS.md): it lists what is
implemented, what throws, and every deliberate divergence.

## How the bridge works

```
extension ESM import                    shim                           host (Rust)
─────────────────────────────────────────────────────────────────────────────────────
import { Text } from            __pi_import("@earendil-works/pi-tui")        —
  "@earendil-works/pi-tui";  ──▶ returns the module's Proxy            —
new Text("hi").render(10)       Text is a real class in the shim      —
getAgentDir()                   __pi_os_module.homedir() ──────────▶ host_node_call("os.homedir")
```

Unlike `node:*`, most SDK modules are **pure JS**: the components and
helpers live in the shim itself and need no host import. Four families
cross into Rust: `getAgentDir()` (reads `os.homedir()` through
`host_node_call`), the built-in tool factories (`createReadTool` …),
which run a built-in tool through the `host_builtin_tool_definition` /
`host_builtin_tool` bridge described under
[`@earendil-works/pi-coding-agent`](#earendil-workspi-coding-agent--helpers-bridged-tool-factories-bridged),
and the built-in model adapters behind `@earendil-works/pi-ai/compat`,
which stream provider events through `host_pi_ai_stream_start` /
`host_pi_ai_stream_next` / `host_pi_ai_stream_cancel`, and that module's
static catalog reads, which resolve through `host_builtin_models` (see
[`@earendil-works/pi-ai/compat`](#earendil-workspi-ai-compat--provider-registry--builtin-apis)).

### Every specifier is registered under three names

The packages were once published as `@mariozechner/*`, and some
extensions import the bare package name. All three spellings resolve to
the same module object and the same manifest entry:

```js
"@earendil-works/pi-tui" === "@mariozechner/pi-tui" === "pi-tui"  // same object
```

### A declared gap throws; an undeclared name reads as `undefined`

Every module is a `Proxy` with an explicit inventory. The rule is that
**nothing is silently wrong**: a name the shim knows about and cannot
answer throws with the reason, and a name it never heard of behaves the
way a real ESM namespace object behaves.

The line between the two is not "does this build implement it" — it is
**does the module declare it**. A declared-but-unimplemented export is a
known hole, and the extension is told which one; an undeclared name is
not the shim's to answer, and a real ESM linker would have refused the
module outright.

| Access                        | Result                                                        |
|-------------------------------|---------------------------------------------------------------|
| Implemented name              | the real value                                                |
| Documented upstream gap       | throws `ERR_PI_SDK_UNIMPLEMENTED`, message names the specifier, the export and this doc |
| Undeclared name (property read, `Reflect.get`, `import * as ns`) | `undefined`, the way `Reflect.get(realNamespace, "x")` is |
| `default`                     | the module itself (ESM/CJS interop)                           |
| `then` / `toJSON` / `valueOf` / `__esModule` / symbols | `undefined` (JS-internal protocol names, so `await import()` and `JSON.stringify` keep working) |
| `Object.keys(mod)` / `"name" in mod` | the implemented names (`default` included), matching the underlying object; a documented gap is readable and throws, but is not reported as an export |

**The permissive read is load-bearing, not laxity.**
`pi-background-tasks` probes the host for `getCurrentSystemPrompt` /
`getCurrentTools` through `Reflect.get` on a namespace import and
explicitly supports an older host that has neither; throwing there kills
a package that upstream accepts.

**The other half of the ESM rule is enforced where the names are known.**
A *named* import of an undeclared export is a link-time error in real
ESM, so the loader checks it before the module body runs: every name in
an `import { … }` clause is looked up in the module's declared inventory
(implemented ∪ documented gaps ∪ `default`) and an undeclared one fails
the load by name. Comments inside the braces are not specifiers, so they
are stripped before the check and before the generated destructuring —
`import { /* … */ VERSION }` binds `VERSION`, and an undeclared name
after a comment is reported under its own name, not the comment's.

`import type { … }` lines are erased by the loader, so type-only names
(`ExtensionAPI`, `Component`, `Theme`, `SettingItem`, …) need no runtime
binding at all. A *value* import of a real upstream export the shim does
not implement is listed as a documented gap below, not as "unknown".

### The inventory is self-describing

The shim exposes the machine-readable inventory it is built from:

```js
globalThis.__pi_sdk_manifest() // JSON: { "<specifier>": { implemented: [...], unimplemented: [...] } }
```

`tests/sdk_modules.rs` reads that JSON at runtime (instead of restating
the lists) and scans `packages/coding-agent/examples/extensions` for
value imports from these packages: every imported name must be either
implemented or a documented gap, so a new upstream import fails the
test instead of silently outrunning the bridge.

### Relative imports — `./helper.ts` inside an extension directory

An extension may be more than one file. `import { x } from "./helper.ts"`
is resolved by the loader the host installs with `Runtime::set_loader`
(`crates/pi-extensions/src/runtime/loader.rs`); no part of the path runs
through JavaScript.

```
import "./h.ts"   ──▶  ExtensionModuleResolver::resolve
                         │  root = owning package dir, else extension dir
                         ▼
                       canonical real path, confined to that root
                         │
                         ▼
                       ExtensionModuleLoader::load ──▶ Module::declare
```

A resolver living in JavaScript would be a resolver the extension could
override — `import "../../../../etc/passwd"` would then reach the
filesystem through a path no policy check ever sees. The extension can
change what it asks for; it cannot change where the host looks.

**The importer is bound per module, not per import site.** The engine
calls the resolver with the *importing module's* name (its resolved
absolute path), so a helper's `./util.mjs` resolves next to the helper,
not next to the extension entry.

**Helpers are evaluated without the `pi` argument.** Handing `pi` to a
helper would let any transitively imported file register tools for an
extension the user never wrote.

| Rule | Behaviour |
|---|---|
| Module identity | The **file**, not the specifier: `./a` and `./a.ts` are one module, one evaluation (the cache is keyed on the host's resolved absolute path, as in Node). |
| Directory | The importing file's owning package, or the extension's own directory when it lives in no package — never anything the extension supplies at import time. |
| Containment | The resolved path is canonicalized **before** it is compared to the canonical root, so a symlink inside the directory cannot point out of it. Refusals read `… is outside the extension directory <root>` (or `package directory`). |
| Extensions | `.ts .tsx .mts .cts .js .jsx .mjs .cjs .json`, probed in the loader's candidate order: a `.js` specifier also tries `.ts` / `.tsx`, a `.mjs` one tries `.mts`, and an extensionless specifier gets the whole list plus `index.*`. |
| Transpiling | `.ts` / `.tsx` go through `ts_transpiler`, then `runtime::cjs` for the CommonJS shapes; `.json` through `json_to_esm`. |
| Strictness | Unlike the entry file, a helper that fails to transpile is an **error** (`… must transpile: …`), not a warning. The entry keeps its auto-repair ladder; a file the author believes was compiled should not load half-parsed. |
| Size | 8 MiB, read from the file's metadata **before** the file is, so an oversize `import "./big"` cannot make the host allocate. |
| Cycles | Load, as Node does — a cycle is **not** an error. See below. |

Bare specifiers are unaffected: they still resolve through the package
resolver and the table below, and an unimplemented one still stubs or
throws as documented.

### Cycles load; they are not reported

An earlier build refused a cycle outright
(`circular relative import: ./a → ./b is already being evaluated`). Node
loads one, and so does this host. The two module systems get there
differently:

**ESM — the engine's own live bindings.** A cycle is an ordinary module
graph to QuickJS: a name is read at *use*, not at import, so the
back-edge sees whatever the exporting module has already initialised. A
`const` / `let` that has not been initialised yet throws, exactly as Node
reports an uninitialised binding; where Node *retries* the read and later
answers, QuickJS 0.15 throws once and stays thrown. That single
difference is recorded in `docs/EXTENSIONS.md` under "ESM module
semantics".

**CJS — `module.exports` as it stands.** The CommonJS transform publishes
the exports object before the body runs and hands a back-edge a live view
of it (`__pi_cjs_live_view` in `runtime/cjs.rs`): the proxy reads through
to the module namespace first, then to `module.exports`, so a name the
body attaches *after* the `require` is still visible through the handle
the back-edge is holding. A snapshot loader would hand back a detached
copy and `afterLoad` would read `undefined`.

`Object.assign(module.exports, …)` is deliberately **not** lifted to an
ESM export: the transform reads names off the exports *object*, the way
`cjs-module-lexer` does, rather than lifting assignments to lexical
bindings (which collides with the `var` of the same name a bundled file
almost always declares). `module.exports.X =` and `exports.X =` are
collected as named exports and re-read after the body runs.

**A `require` the scanner cannot see at the top level.** `runtime::cjs`
hoists the specifiers of `require("…")` calls **at module top level** into
static imports and serves the injected `require` from that table, which is
what keeps the call synchronous. A `require` *inside a function body* is
not hoisted: when its specifier was also required at top level the call
still resolves through the table, and when it was not, the call throws
Node's own `Cannot find module '<spec>'`. The upstream corpus imports its
dependencies at top level (esbuild and rollup both hoist), so the shape is
rare; the shim-era rewriter had the same blind spot and answered with a
promise instead of an error.

## Specifier inventory

### `@earendil-works/pi-tui` — fully bridged

The component classes implement the constructor surface upstream code
uses and `render(width)` returns terminal strings. The host does not run
its own render loop: a component handed to `ctx.ui.custom()` /
`setWidget` / `setHeader` / `setFooter` / `setEditorComponent` is rendered
by the TUI instead, so a component built and used purely inside an
extension still has to be driven by one of those calls — see
[`ctx.ui`](#ctxiu-divergences).

| Export | Notes |
|---|---|
| `Text`, `Spacer`, `Box`, `Container` | Real layout: `paddingX`/`paddingY`, `render(width)`, `addChild` / `removeChild` / `clear` / `invalidate`. Output lines are padded to the requested width. |
| `Markdown` | Line-oriented subset: headings, lists, quotes, fenced code, inline `**bold**` / `*italic*` / `` `code` `` / links. |
| `Input`, `Editor`, `CustomEditor` | Value + `handleInput` state machines (`Enter` submit, backspace, printable text), plus `addToHistory(text)` / `getText` / `setText` / `getCursor`. `CustomEditor extends Editor` and exposes `actionHandlers` (a `Map`) plus `setWorkingStatusIndicator`. An `Editor` / `CustomEditor` instance passed to `setEditorComponent` is **bound to the host composer** rather than mounted — see [`ctx.ui`](#ctxiu-divergences). |
| `Loader`, `CancellableLoader` (via `BorderedLoader`), `BorderedLoader` | `BorderedLoader extends Container`, honours `{ cancellable }` and exposes an `AbortSignal`. |
| `SelectList`, `SettingsList` | Filtering, selection, `Up`/`Down`/`j`/`k`, `SettingItem` cycling through `values`. |
| `DynamicBorder` | `render(width)` returns a `-` rule of the requested width. |
| `visibleWidth`, `truncateToWidth`, `wrapTextWithAnsi`, `stripTerminalSequences`, `hyperlink`, `CURSOR_MARKER` | ANSI-aware geometry helpers. |
| `Key`, `parseKey`, `matchesKey`, `isKeyRelease`, `isKeyRepeat` | Legacy + modified-key parsing, Kitty release/repeat detection. |
| `fuzzyMatch`, `fuzzyFilter` | Subsequence scoring with word-boundary and consecutive-run bonuses. |
| `getMarkdownTheme`, `getSelectListTheme`, `getSettingsListTheme` | **Shim extras** (upstream keeps these in `pi-coding-agent`); identity themes. |

Divergences from upstream `pi-tui`:

* **No live terminal.** Components render to strings but are never
  mounted; `render(width)` is pure. There is no `TUI`, no `Terminal`, no
  focus/overlay manager.
* **No colour.** The theme getters return identity functions (and
  `"> "` for the settings cursor), because the host has no palette or
  TTY. Passing a real theme object still works — components only call
  the documented functions. For the same reason `ctx.ui.theme` is an
  identity object (`fg`/`bg`/`bold`/`italic`/`underline`/`inverse`/
  `strikethrough` return their text; `getFgAnsi`/`getBgAnsi` return `""`).
* **`visibleWidth`, `truncateToWidth`, `wrapTextWithAnsi` and
  `stripTerminalSequences` are ports, not approximations.** All four are in
  `src/tui/` and are diffed against the real upstream build on every test run
  (`tests/tui_text.rs`, recording in `tests/fixtures/tui_node.json`, produced
  by `tests/fixtures/tui_probe.mjs` under node v24.16.0). The measured
  divergences are **zero** over:

  | corpus | cases | divergences |
  |---|---|---|
  | every BMP code point | 63,456 | 0 |
  | every code point of planes 1, 2 and 3 | 196,608 | 0 |
  | two-code-point clusters (`VS16` / `VS15` / keycap / ZWJ / variation-selector-1 suffixes × BMP stride) | 380,736 | 0 |
  | named emoji ZWJ families, flags, keycaps, Thai/Lao AM, decomposed Jamo | 34 | 0 |

  Getting there needed three corrections on top of `unicode-width` 0.2.2,
  every table for which comes from `icu_properties` 2.3 (already in the
  dependency graph, zero new packages):

  * `East_Asian_Width` is read from `CodePointMapData::<EastAsianWidth>`
    rather than from `unicode-width`, whose tables are UAX #11 *plus* an
    emoji pass and therefore answer 2 for code points whose EAW is `N`
    (`U+17A4` KHMER SYMBOL KHIAN is one). This also made all 231 Hangul Jamo
    divergences disappear with no special case.
  * 16 `W`-by-default spans for **unassigned** code points, which
    `EastAsianWidth.txt` covers with `@missing` lines that
    `get-east-asian-width` applies but `icu_properties` does not. 916 of the
    196,608 astral answers come from this table alone. See
    `WIDE_BY_DEFAULT` in `src/tui/width.rs`.
  * the `zeroWidthRegex` / `nonPrintingCharRegex` / `terminalSpacingMarkRegex`
    classification, which is asymmetric on purpose: zero-width is
    DI ∪ Control ∪ Mark ∪ Surrogate, non-printing is the same set with
    Control replaced by Format. That asymmetry is upstream's (`U+0600`
    depends on it).

  `wrapTextWithAnsi` carries upstream's full `AnsiCodeTracker`: every
  continuation line re-emits `getActiveCodes()`, every broken line is closed
  with `getLineEndReset()` (`ESC[24m` — not `ESC[0m`, which would drop a
  background colour — plus an OSC 8 close using the terminator the link was
  opened with), and CJK/Hiragana/Katakana/Hangul/Bopomofo are per-character
  break points. Measured against upstream:

  ```
  wrapTextWithAnsi("\x1b[31mone two three four\x1b[0m", 10)
    → ["\x1b[31mone two", "\x1b[31mthree four\x1b[0m"]
  wrapTextWithAnsi("\x1b[4munderlined words here\x1b[24m", 8)
    → ["\x1b[4munderlin\x1b[24m", "\x1b[4med words\x1b[24m", "\x1b[4mhere\x1b[24m"]
  wrapTextWithAnsi("\x1b]8;;https://x.dev\x07link text here\x1b]8;;\x07", 6)
    → three lines, each re-opening the link and closing it with BEL
  wrapTextWithAnsi("ab", 0) → ["", "a", "b"]     // width 0 is not clamped
  ```

* **`stripTerminalSequences` uses upstream's *narrow* escape grammar on
  purpose.** `extractAnsiCode` recognises a CSI only when it ends in
  `m`, `G`, `K`, `H` or `J`, does not recognise the 8-bit `C1 0x9B` spelling
  at all, and returns nothing for an unterminated introducer. The host
  matches this exactly, so three inputs that a "more correct" scanner would
  have shortened are kept whole:

  | input | `stripTerminalSequences` | why |
  |---|---|---|
  | `"a\x1b[b"` | `"a\x1b[b"` | `b` is not a final byte this grammar knows |
  | `"a\x1b[1;2"` | `"a\x1b[1;2"` | unterminated, so not a sequence |
  | `"\x9b1mbold\x9b0m"` | unchanged | the 8-bit CSI is not a spelling upstream has |

  Being more standards-compliant here is a compatibility bug: `visibleWidth`
  is a public SDK export, so an extension can observe the difference.
* **`truncateToWidth`'s default ellipsis is `"..."`**, matching upstream,
  not the single-character `"…"`.
* **`matchesKey` does not parse the Kitty CSI-u form**
  (`\x1b[97;1:3u`): it compares `parseKey(data)` against the key id, with
  the `escape`↔`esc` and `return`↔`enter` aliases. `isKeyRelease` /
  `isKeyRepeat` *do* understand the `:3`/`:2` Kitty suffixes.

### `@earendil-works/pi-coding-agent` — runtime export completion (P0-3)

`scripts/sdk_export_diff.py` compares the runtime (non-type) exports of
`packages/coding-agent/src/index.ts` and `packages/agent/src/index.ts`
against the live module namespaces and the manifest: **157/157**
coding-agent names and **8/8** agent-core names are either implemented or
declared gaps with a reason (0 undeclared). `@earendil-works/pi-ai/oauth`
is type-only upstream, so its empty runtime namespace is correct.

How they are provided:

* **Generated ports** (`runtime/sdk_ports.generated.mjs`, produced by
  `scripts/gen_sdk_ports.mjs` from the upstream TypeScript with
  `module.stripTypeScriptTypes`, so they cannot drift by hand): compaction
  (`compact`, `generateSummary*`, `shouldCompact`, `findCutPoint`,
  `findTurnStartIndex`, `estimateTokens`, `calculateContextTokens`,
  `getLastAssistantUsage`), branch summaries (`generateBranchSummary`,
  `prepareBranchEntries`, `collectEntriesForBranchSummary`), `truncateTail`,
  `createEventBus`, `createSyntheticSourceInfo`, `loadSkills` /
  `loadSkillsFromDir` / `formatSkillsForPrompt`, `generateDiffString` /
  `generateUnifiedPatch`, `getShellConfig` / `getPowerShellConfig`,
  `ProjectTrustStore` / `hasTrustRequiringProjectResources`, and for
  `pi-agent-core` `agentLoop`, `agentLoopContinue`, `runAgentLoop`,
  `runAgentLoopContinue`, `runToolCall`, `streamProxy`,
  `setDefaultStreamFn`. The same files back the `pi-ai` helpers they need
  (`normalizeContext`, `retryAssistantCall`, `validateToolArguments`,
  `parseStreamingJson`, `getToolStateChanges`, ...), which are now also
  exported from `@earendil-works/pi-ai`. npm packages the upstream files
  import are replaced in `runtime/sdk_exports.mjs`: `ignore` (gitignore
  matcher), `diff` (`diffLines` / `createTwoFilesPatch`), `partial-json`,
  `proper-lockfile` (mkdir lock), and `typebox/value`'s `Convert`.
  Ports are exported as forwarders that build their port on first call, so
  importing the module costs only the parse.
* **Hand-written** (`runtime/sdk_exports.mjs`): the `is*ToolResult` guards,
  `createLocalBashOperations` / `createLocalPowerShellOperations`,
  `createPowerShellTool(Definition)` (standard tail truncation; no TUI
  renderers), `wrapRegisteredTool(s)`, session helpers
  (`parseSessionEntries`, `migrateSessionEntries`, `getLatestCompactionEntry`,
  `buildContextEntries`, `sessionEntryToContextMessages`,
  `CURRENT_SESSION_VERSION`), `VIRTUAL_MODEL_STATE_ENTRY`, `parseSkillBlock`,
  `readStoredCredential`, `CredentialSynchronizationError`,
  `loadProjectContextFiles` (no linked-worktree shadowing),
  `getPackageDir` / `getDocsPath` / `getExamplesPath` / `getReadmePath`
  (`$PI_PACKAGE_DIR`, else the executable's directory),
  `detectSupportedImageMimeTypeFromFile`, `formatDimensionNote`.
* `createCodemodeExtension`, `createMcpExtension`, `createToolSearchExtension`
  return a no-op `ExtensionFactory`: those three are native in this host and
  already live before any JS extension runs.
* `discoverAndLoadExtensions([])` resolves an empty result; a non-empty path
  list is a named gap (the host loader cannot be re-entered from inside an
  extension).

Declared gaps (42), each with its reason in the manifest: the host itself
(`main`, `runPrintMode`, `runRpcMode`, `InteractiveMode`, `RpcClient`,
`AgentSessionRuntime`, `createAgentSessionRuntime`,
`createAgentSessionServices`, `createAgentSessionFromServices`), host-owned
objects with no JS counterpart (`ExtensionRunner`, `ModelRuntime`, `Theme`,
`initTheme`, `parseArgs`, `resolveCliModel`,
`resolveModelScopeWithDiagnostics`), the missing image codec (`resizeImage`,
`convertToPng`), `truncateToVisualLines`, and the 23 interactive-mode screen
components (`FooterComponent`, `ToolExecutionComponent`, the `*Selector*` /
`*MessageComponent` family, ...), which pi-rust draws natively with ratatui.

### Session-lifecycle `ctx` members by mode

| Member | Interactive | Print (`--print`) | `--mode rpc` |
|---|---|---|---|
| `waitForIdle` | wired | wired | gap (no session-state host injected) |
| `newSession`, `fork`, `navigateTree`, `switchSession` | wired | rejects: one prompt, one session | gap |
| `reload`, `compact` | wired | `reload` ok, `compact` rejects | gap |
| `getSystemPromptOptions` | wired | wired (derived from the run's tools) | gap |

Provider events: `provider_stream_event` fires for every stream event; its
`data` is the normalised `AssistantMessageEvent` (`type`-tagged), not the raw
provider payload (the adapters expose none). `resources_discover` carries
`reload` on `/reload` and `ctx.reload()`.

### `@earendil-works/pi-coding-agent` — helpers bridged, tool factories bridged

| Export | Notes |
|---|---|
| `defineTool` | Identity, exactly like upstream: it exists to carry the generic type in TS. |
| `CONFIG_DIR_NAME` | `".pi"`. |
| `DEFAULT_MAX_LINES` / `DEFAULT_MAX_BYTES` | `2000` / `51200` (50 KB). |
| `VERSION` | `"0.85.1-pi-rust"` — the upstream package version this port tracks, with a port suffix. |
| `getAgentDir` | `$PI_CODING_AGENT_DIR` when set (tilde-expanded), else `~/.pi/agent`. |
| `formatSize`, `truncateHead`, `truncateLine` | Byte/line truncation primitives, including the full `TruncationResult` shape (`truncatedBy`, `firstLineExceedsLimit`, `outputLines`, …). |
| `parseFrontmatter`, `stripFrontmatter` | `{ frontmatter, body }` with upstream's delimiter and newline/BOM normalisation. |
| `withFileMutationQueue` | Serialises `fn()` per resolved file path. |
| `convertToLlm`, `serializeConversation` | Message conversion and the summarisation text format, including the compaction / branch summary prefixes. |
| `createReadTool`, `createWriteTool`, `createEditTool`, `createBashTool`, `createFindTool`, `createGrepTool`, `createLsTool` | Factories for the host's built-in tools (`createXTool(cwd?)`). `parameters` is the exact schema the Rust executor coerces arguments against, and `execute` runs the *same* built-in the model calls, so an extension can re-register a built-in with custom rendering but the original behaviour (upstream's `built-in-tool-renderer.ts`). |
| `BorderedLoader`, `CustomEditor`, `DynamicBorder`, `getEditorTheme`, `getMarkdownTheme`, `getSelectListTheme`, `getSettingsListTheme` | Re-exported from the shim's component set. |
| `isToolCallEventType` | The real classifier: `type === "toolCall"` across the three item shapes that carry one. |
| `keyText`, `keyHint`, `rawKeyHint` | Keybinding formatting, including upstream's per-platform spelling (`alt` renders as `option` on darwin) and the `dim`/`muted` two-level hint. See [Keybinding hints](#keybinding-hints-and-err_pi_sdk_no_keybinding_surface). |
| `SessionManager` | Upstream's entry-tree store over one JSONL session file (`core/session-manager.ts`, 1746 lines), ported whole: `open` / `create` / `continueRecent` / `inMemory` / `forkFrom`, `newSession`, `createBranchedSession`, and the complete read surface (`getEntries`, `getTree`, `getBranch`, `getLabel`, `buildContextEntries`, `buildSessionContext`, `getHeader`, `getSessionName`, …). It is a **pure data structure** — the reason it ports: an entry tree over a JSONL file touches no host state, so a whole-JS port over `__pi_virtual("node:fs")` is enough and needs no new `host_*` import. `list` / `listAll` are the two exceptions: they project a per-file `SessionInfo` for the TUI session picker and throw a named gap instead. Note the file-format boundary: pi-rust's *own* interactive sessions are SQLite, so `open(ctx.sessionManager.getSessionFile())` raises upstream's own `Session file is not a valid pi session: <path>` — `open()` reads pi.dev-format JSONL, such as a parent session `pi-subagents` forks. |
| `SettingsManager` | Upstream's `core/settings-manager.ts`, ported whole beside `SessionManager` for the same reason: two JSON files, a deep merge and a per-field write journal, all of it `node:fs` with no host state. It was a link-time blocker for `pi-goal-x`, whose `goal-auditor.ts` statically imports the name to build its auditor session. |
| `ModelRegistry` | The class form of the facade `ctx.modelRegistry` already was — `makeModelRegistry()` reads the host's one process-global catalog, and the class only gives that same object a prototype so a static `import { ModelRegistry }` links. Its `runtime` stays absent on purpose: this host has no per-session catalog, and the registry a real caller passes already has none either. |
| `AgentSession` | Upstream's `core/agent-session.ts` session wrapper, ported over the already-bridged halves (`SessionManager` for the entry tree, `Agent` for the loop, `host_builtin_tool` for the tools), so it too needs no new `host_*` import. Faithful: model/thinking-level resolution in upstream's order (`core/sdk.ts:174-399`), `defaultActiveToolNames = ["read","bash","edit","write"]`, `message_end` persistence (`custom` → `appendCustomMessageEntry`, `user`/`assistant`/`toolResult` → `appendMessage`), and the `extensionRunner → listeners → persistence` event order of `_handleAgentEvent`. `getSessionStats` and `getContextUsage` are upstream's folds, including the `hasPostCompactionUsage` rule that returns `{tokens: null, percent: null}` after a compaction boundary no assistant has answered yet. Four things are **named gaps** rather than approximations, in the section header above the class: auto-compaction, branch summarisation, retry-on-error around a turn, and a system prompt rebuilt from skills/context files — all four belong to the host's own session, not to a nested one. |
| `createAgentSession` | The factory above, including the model fallback: `options.model` → restore from `existingSession.model` → settings default provider+model → the host's current model → the first available. It returns `{session, extensionsResult, modelFallbackMessage?}` and appends a `model_change` entry only when the resolved model differs from the restored one. Landing it closed the SDK export gate completely — `tests/sdk_corpus_imports.rs` carries an **empty** `PENDING` list — and turned `pi-goal-x` and `@quintinshaw/pi-dynamic-workflows` from accepted load failures into packages that load whole. |
| `createExtensionRuntime` | Upstream's `core/extensions/loader.ts` `createExtensionRuntime()` (line 177), ported whole. It is the runtime handle a `ResourceLoader` hands an extension: pre-initialisation every action method throws `Extension runtime not initialized. Action methods cannot be called during extension loading.`, and the live pieces an extension may touch during load (`flagValues`, `pendingProviderRegistrations`, `pendingNativeProviderRegistrations`, `trackEventBusSubscription`, `registerProvider` / `registerNativeProvider` / `unregisterProvider`, `invalidate`) behave as upstream. No host state is involved, which is why it ports at all. |
| `DefaultPackageManager` | Upstream's `core/package-manager.ts`, bounded at the host boundary. Resolution and listing are real: `listConfiguredPackages()`, `resolve()` and `resolveExtensionSources(sources, options)` read the settings and walk each scope's `.pi` directories plus `~/.agents/skills` through `__pi_virtual("node:fs")`, deduplicating on `realpath` and ordering by upstream's `resourcePrecedenceRank`. The **mutation** methods (`install`, `installAndPersist`, `remove`, `removeAndPersist`, `update`, `addSourceToSettings`, `removeSourceFromSettings`) and every path that would shell out to npm/git throw a named gap — the host owns installation. A configured-but-not-installed package and a glob/override/`!`/object source entry are named gaps too, not silent omissions: a package manager that silently drops one is worse than one that refuses it. |
| `DefaultResourceLoader` | Upstream's `core/resource-loader.ts` constructor and `reload()`, bounded the same way. `reload()` reads the settings, runs the package manager, merges the CLI / settings / `additionalExtensionPaths` extension sets, discovers context files (`AGENTS.md` / `CLAUDE.md` and their overrides), system prompt and append-system-prompt files, and honours every `*Override` field of `DefaultResourceLoaderOptions`. The extension set it hands back is the **host's** set, not a re-scan: when the merged path list is non-empty it throws a gap saying extensions are loaded in Rust — but the path that matters to npm plugins (a nested workflow child that passes `noExtensions: true` with an empty `additionalExtensionPaths`) returns the faithful empty set. `loadSkills` / `loadPromptTemplates` / `loadThemes` are **not** ported: the host discovers resources in Rust and hands the session its prompt, so there is no consumer, and each is a named gap where it would be reached. Glob/override patterns (`*`, `?`, `!`, `+`, `-`) are likewise refused rather than half-honoured — the `ignore` / `minimatch` matchers are not in this engine. |

Documented gaps (throw `ERR_PI_SDK_UNIMPLEMENTED`): `createAllTools` and
`createAllToolDefinitions`. Both return a record keyed by every
`ToolName`, and one of those names is `powershell`; this build has no
PowerShell runner, so a `powershell` key that is `undefined` would fail
later, at the call site, with no indication which of the eight entries was
missing. The message sends the caller to `createCodingTools` /
`createReadOnlyTools`, which are bridged.

That is not the same as "every call succeeds". `keyText` and `keyHint`
carry their own error code for the one case they cannot answer, which is
the subject of the next section; the distinction matters because the two
observables disagree, and a reader who only reads the first one will
diagnose the wrong layer.

Tool factories:

* `createXTool(cwd?)` takes the working directory the tool should resolve
  relative paths against. The host rebases `path` to an absolute path for
  `read` / `write` / `edit` and sets `bash`'s `cwd`, so a relative path in
  the tool call resolves against `cwd` as it does upstream.
* The navigation tools (`find` / `grep` / `ls`) take an optional `path`
  and reject absolute paths in the Rust port, so they stay anchored at the
  pi process cwd; `cwd` is not applied to them.
* `execute` resolves to `{ content, details, isError }` — the same shape
  `pi.registerTool` returns — with `isError` set for a tool that failed.
  It *rejects* only when the bridge is unusable (no runner installed,
  unknown tool name, malformed host reply), and then with
  `ERR_PI_BUILTIN_TOOL`.
* A factory still returns a usable object when no runner is installed
  (permissive `{ "type": "object" }` schema); only `execute` rejects. This
  keeps an extension that merely *builds* a tool loadable in a host that
  has no built-in bundle.
* Upstream's `createBashTool(cwd, { spawnHook })` second argument is
  accepted and ignored: the Rust `BashTool` has no spawn hook.
* The tool-call id the extension passes to `execute(toolCallId, params, …)`
  is not forwarded across the bridge (the built-in result gets a synthetic
  id); only the re-registering extension can observe it.

Divergences:

* **`parseFrontmatter` parses a YAML subset.** Upstream uses the `yaml`
  package; the shim handles flat `key: value`, one level of indentation,
  scalars, quotes and inline `[a, b]` / `{a: b}` collections. Anchors,
  block scalars (`|`/`>`), multi-line flow collections and trailing
  comments are left as strings.
* **`withFileMutationQueue` keys on `path.resolve(expandHome(path))`**
  rather than upstream's inode-aware key; the observable contract
  (mutations to the same path run in order) is unchanged.

#### Keybinding hints and `ERR_PI_SDK_NO_KEYBINDING_SURFACE`

`keyText` / `keyHint` / `rawKeyHint` are **implemented, not gaps**. The
formatter is reproduced in full (upstream's
`keybinding-hints.ts` is a ~40-line pure formatter with exactly one host
dependency, `getKeybindings().getKeys(name)`), and the lookup goes
through the synchronous `host_keybinding_keys` import that
`pi-extensions` fills from the process-wide `KeybindingsManager` the TUI
resolves input against.

The one case they cannot answer is a host with **no keybinding table at
all** — a `pi` built without pi-tui, or an embedder that installed no
region host. That throws `ERR_PI_SDK_NO_KEYBINDING_SURFACE` with
`specifier` and `exportName` set, not `ERR_PI_SDK_UNIMPLEMENTED`.

The reason for a separate code is that **two different answers must stay
apart end to end**:

| host answer for a keybinding | upstream | this shim |
|---|---|---|
| nothing bound to it | `""` | `""` — `keyText` formats an empty key list to the empty string |
| no keybinding surface exists | n/a (upstream has no such concept) | throws |

Returning `""` for the second case would make "this host has no keybinding
table" indistinguishable from "you have not bound this key" — and
`pi-subagents` branches on exactly that string (`shortcut ? … : "Configure
the expand key"`), so the difference is a branch decision, not a
cosmetic one.

**Two observables, and they answer different questions.** A caught
throw carries the whole error: `code`, `specifier`, `exportName`,
`message`. An *uncaught* one does not — the extension host's
`__pi_settle` envelope carries only `e.message` into the host log. So a
load failure that traces back to a keybinding lookup shows the prose and
not the code, and grepping the log for `ERR_PI_SDK_NO_KEYBINDING_SURFACE`
finds nothing. **An in-extension `try`/`catch` is the only place the code
is observable.**

Known limitation: `keyHint` delegates to `keyText`, so a `keyHint`
failure sets `exportName: "keyText"` and a message that says
`keyText("…")`. The message is literal about what threw; the field is not
literal about which export the caller reached for.

### `@earendil-works/pi-ai` — partial

Implemented: `Type` (the same TypeBox `Type` object as the `typebox`
virtual module), `StringEnum(values, options)`, `uuidv7(timestampMs?)`,
`calculateCost(model, usage)`, `contentText(content, separator?)`, and the
event-stream trio `EventStream`, `AssistantMessageEventStream`,
`createAssistantMessageEventStream()`.

Divergences:

* **`uuidv7` uses `host_node_call("crypto.randomBytes")`** instead of
  `globalThis.crypto.getRandomValues` (QuickJS has no WebCrypto). The
  layout, monotonic clock and in-millisecond sequence match RFC 9562
  Appendix A.4 / upstream.
* **`Type` is re-exported, not a second TypeBox build** — `Type` and the
  `typebox` / `@sinclair/typebox` virtual modules are the same object, so
  schemas built from either compare equal. It is a **lazy** re-export: the
  `typebox` module is Rust-owned and installs after this prelude, so the
  value is read on first access rather than captured at definition time.
  See [The `typebox` virtual module](#the-typebox-virtual-module--rust-owned).
* **The event stream is a verbatim port of
  `packages/ai/src/utils/event-stream.ts`.** It is pure JS (a FIFO queue
  behind an `AsyncIterable` plus the promise the terminal event resolves),
  so it needs no host bridge; the async iterator is hand-rolled rather
  than an `async function*`, matching the rest of the shim.

### `@earendil-works/pi-ai/compat` — provider registry + builtin apis

Upstream `compat.ts` keeps a module-level `Map<Api, RegisteredApiProvider>`
so an extension can plug its own streaming implementation in; that is
exactly what the `custom-provider-*` examples do. The registry, the
`AssistantMessageEventStream` factory and the five built-in provider
factories whose Rust adapter the host has are **implemented**:

| Export | Notes |
|---|---|
| `registerApiProvider(provider, sourceId?)` | Stores `{api, stream, streamSimple}` keyed by `api`, wrapping both functions with upstream's `Mismatched api` guard. |
| `unregisterApiProviders(sourceId)` / `getApiProvider(api)` / `getApiProviders()` | Registry maintenance, same shapes as upstream. |
| `stream` / `streamSimple` / `complete` / `completeSimple` | Resolve the registered provider for `model.api`, stream, and (for `complete*`) await `result()`. |
| `createAssistantMessageEventStream()` | Same factory as `@earendil-works/pi-ai`. |
| `anthropicMessagesApi()` / `openAIResponsesApi()` / `openAICompletionsApi()` / `googleGenerativeAIApi()` / `azureOpenAIResponsesApi()` | Return a `ProviderStreams` whose `stream` / `streamSimple` run the host's `AnthropicProvider` / `OpenAiResponsesProvider` / `OpenAiProvider` / `GoogleProvider` / `AzureOpenAiResponsesProvider` (LUM-1180, extended by LUM-1204). |
| `registerBuiltInApiProviders()` | Called at module init: registers the five bridged apis **without clobbering** an entry an extension already registered for the same api id. |
| `resetApiProviders()` | Clears the whole registry (extension overrides included) and re-registers the builtins. |
| `getModels(provider)` / `getModel(provider, id)` / `getProviders()` | Static catalog reads, served from the host's compiled-in provider registry through `host_builtin_models`. Synchronous by necessity — see below. |

#### The static catalog bridge

Upstream `compat.ts` aliases these to the generated catalog reads in
`packages/ai/src/providers/all.ts` (`getBuiltinModels` /
`getBuiltinModel` / `getBuiltinProviders`). They are marked deprecated
upstream in favour of `Models.getModels()`, but extensions still use them
and the gateway providers use `getModels` at **module scope**:

```js
// pi-llmgates-provider/dist/catalog.js
const BUILTIN_MODELS = new Map(getModels("anthropic").map((m) => [m.id, m]));
```

so the read cannot be deferred to a promise. One host import answers all
three: `host_builtin_models(provider)` returns
`{"ok":true,"models":[…]}`, and an **empty** provider string asks for the
provider list instead (`{"ok":true,"providers":[…]}`), which is upstream's
`getProviders`. The shim caches per provider and hands back a fresh array
each call, because upstream's `Object.values(...)` is fresh too and a
caller that sorts or clears the result must not reach the cache.

**Three `Model` fields are absent, by design.** The Rust `ModelSpec` has
nowhere to put them, and guessing would be worse than omitting them:

| Field | Why it is missing | What an extension sees instead |
|---|---|---|
| `input` | Per-model input modalities. Inventing `["text"]` would let a gateway forward an image to a text-only model; inventing `["text","image"]` would do the same the other way. | `undefined`. |
| `compat` | Upstream's `supportsStrictMode` and siblings — per-API request-shaping flags with no Rust analogue. | `undefined`. |
| `thinkingLevelMap` | Upstream's per-model effort-level mapping. The Rust thinking layer falls back to its own id heuristic (see `model_reasoning`). | `undefined`. |

This is a documented subset, not a silent one. The one real consumer of
these reads, `pi-llmgates-provider/dist/catalog.js`, already guards for
it — it does `const parsed = parseModel(m); if (!parsed || !parsed.compat)
continue;` and re-derives `reasoning` and `thinkingLevelMap` from the model
id — so a missing `compat` lands in upstream's own documented fallback
rather than crashing. The fields the registry *can* carry are all
present: `id`, `name`, `api`, `provider`, `baseUrl`, `reasoning`, `cost`,
`contextWindow`, `maxTokens`. `cost` is USD per 1M tokens (the registry
stores micro-USD internally) and is always present — four zeros rather
than a missing object when the vendor publishes no rate, so a consumer
that adds `cost.input * usage` does not have to null-check.

#### The built-in provider streaming bridge

The built-in factories normally `import()` a TypeScript provider module that
talks to the network. The shim cannot, and `pi-extensions` cannot depend
on `pi-ai`, so the embedding crate injects a **stream runner** into the
host and the traffic crosses three host imports:

| Host import | Contract |
|---|---|
| `host_pi_ai_stream_start(requestJson)` | `{api, model, context, options}` → `Promise<{ok:true, id}>` or `Promise<{ok:false, error}>`. The `options.signal` is stripped before serialising; the host owns cancellation. |
| `host_pi_ai_stream_next(id)` | `Promise<{ok:true, done:false, event}>` for one upstream-shaped `AssistantMessageEvent`, `{ok:true, done:true}` when the stream ended, `{ok:false, error}` for an unknown id. Never rejects. |
| `host_pi_ai_stream_cancel(id)` | Aborts the request and drops the host-side stream (and its connection). A no-op for an unknown or finished `id`. |

`anthropicMessagesApi().streamSimple(model, context, options)` is
**synchronous** — it hands back an `AssistantMessageEventStream` and drives
the host behind it, mirroring upstream's `lazyStream`. The events land in
the same pure-JS queue as `@earendil-works/pi-ai`, so `for await` and
`await stream.result()` behave exactly like upstream, and `complete()` /
`completeSimple()` fold the same stream into an `AssistantMessage`. A
stream that fails to start, a transport error, and an `AbortSignal` abort
all terminate the stream with an `error` event (`reason` `error` /
`aborted`) carrying a whole `AssistantMessage` — never a thrown exception.

A live stream raises the per-call host deadline to 10 minutes (the default
is 5 seconds), because a single extension tool call can drive a whole model
turn; `AbortSignal` remains the normal way to stop earlier.

Without a runner (a host that is not `pi-coding-agent`) the factories
still import and return a stream that terminates with an error event
naming the missing runner.

Documented gaps still need a provider implementation the host does not
have, and accessing the factory throws `ERR_PI_SDK_UNIMPLEMENTED` with a
`reason` that names the missing adapter (never a flat "not implemented"):

| Gap export | `reason` — what is missing |
|---|---|
| `bedrockConverseStreamApi` | No `bedrock-converse-stream` adapter: Bedrock authenticates with AWS SigV4 credentials and a region, which the Rust credential path does not carry. |
| `googleVertexApi` | No `google-vertex` adapter: Vertex needs a GCP project plus location and ADC/access-token credentials; use `googleGenerativeAIApi` (Gemini API key) instead. |
| `mistralConversationsApi` | The adapter **does** exist (`pi_ai::providers::MistralProvider`, api `mistral-conversations`), but the extension bridge does not route to it yet — `model_from_js` rejects the id before the runner is reached, so wiring it is a follow-up slice. |
| `openAICodexResponsesApi` | No `openai-codex-responses` adapter: the Codex Responses dialect is authenticated with a ChatGPT account token rather than an API key, and the Rust port has neither that auth path nor the dialect. |
| `piMessagesApi` | No `pi-messages` adapter: first-party pi gateway protocol, and this build has no endpoint or credential for it. |

The module resolves, so an extension that imports a gap only fails when it
actually reaches for that factory.

Divergences:

* **No builtin provider catalogue.** Upstream `stream`/`streamSimple` first
  look the model up in the builtin catalogue and route cloudflare models
  through `Models`; the shim has neither, so they go straight to the
  registry and throw `No API provider registered for api: …` when the
  extension has not registered one. The five bridged apis are the
  exception: `registerBuiltInApiProviders()` runs at module init, so
  `stream` / `complete` reach them even when the extension imports nothing
  but those.
* **The bundled runner dispatches all five bridged apis.** The shim side of
  LUM-1204 and the host side of LUM-1211 together close the loop: all five
  factories drive `host_pi_ai_stream_*`, and `pi-ai`'s
  `ext_bridge::model_from_js` accepts all five ids
  (`anthropic-messages` / `openai-responses` / `openai-completions` /
  `google-generative-ai` / `azure-openai-responses`) while
  `BuiltinPiAiStreamRunner` dispatches each through the same
  `provider::build_adapter` table the CLI's `ProviderRouter` uses, so an
  extension turn on any of the five streams for real (each family has a
  loopback-SSE integration test). An api outside that set is rejected before
  any HTTP request with one shared message that lists the bridged set and the
  capability each remaining gap is missing (`google-vertex` /
  `bedrock-converse-stream` / `openai-codex-responses` / `pi-messages` /
  `mistral-conversations`).
* **No env API-key injection.** Upstream's `withEnvApiKey` fills in
  `options.apiKey` from the provider environment; the shim has no
  `getEnvApiKey` bridge, so the caller must pass `apiKey` explicitly. The
  *host* runner still falls back to the provider's env vars
  (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, …) when `apiKey` is absent.
* **Custom `options.headers` are not forwarded.** The Rust Anthropic /
  OpenAI-Responses adapters take only a credential and a base URL, so a
  header-based credential (the upstream `custom-provider-gitlab-duo`
  example passes `apiKey: "gitlab-duo"` plus an `Authorization` header)
  does not reach the request yet. `apiKey`, `baseUrl`,
  `temperature` and `maxTokens` are forwarded.
* **`Done` carries no thinking blocks.** The Rust `Done` event's
  `content` has no thinking variant, so streamed
  `thinking_delta` events reach the extension but the final
  `AssistantMessage` only keeps text and tool calls.
* **Cost is not carried.** The host's `Done` usage has no `cost` field;
  the shim leaves the zeroed `cost` object in place. Use
  `calculateCost(model, usage)` from `@earendil-works/pi-ai` if the
  extension needs it.

#### `pi.registerProvider` — ExtensionAPI bridge (slices 1–2)

The extension-facing `pi.registerProvider(name, config)` /
`pi.registerProvider(providerObject)` / `pi.unregisterProvider(name)`
methods are **implemented** for both overloads. They are a distinct path
from the `compat` registry above: the registration lands in the host
(`host_register_provider`, validated), and `pi-coding-agent` turns it into
a `ProviderRouter` adapter plus model-catalog entries, so the agent itself
can stream from the extension's provider.

Supported fields (string overload): `name`, `baseUrl`, `apiKey` (literal
or `$VAR` / `${VAR}`), `api`, `models`, `streamSimple`, `oauth`. The object
overload takes upstream's `Provider` shape: `id` (or `name`), `name`,
`baseUrl`, `apiKey`, `api` (defaulting to `getModels()[0].api`),
`getModels()` / `models`, `streamSimple`, `oauth` (or
`auth.oauth`).

The two overloads validate differently, mirroring upstream:

* **`(name, config)`** — `api` must be one of `anthropic-messages`,
  `openai-responses`, `openai-completions`, `google-generative-ai` for a
  registration **without** `streamSimple`; with a handler any family string
  is accepted, because the extension speaks that wire protocol itself, but a
  family is still **required** (`validateExtensionProvider`,
  `provider-composer.ts:422`): the composer routes each model by
  `model.api === extension.api` (`:470`), so a handler with no family is
  unreachable. A `models` array without `api` and an unknown `api` both throw
  with the supported set in the message.
* **a native `Provider` object** — only the id is checked
  (`registerNativeProvider`, `model-runtime.ts:741`). The object carries its
  own `stream` / `streamSimple` and is never routed by api family, so it
  registers with or without `api`, including while its catalog is still empty
  (`getModels()` returning `[]`), which is the shape
  `@llmgates_api/pi-llmgates-provider` registers and the case the required-`api`
  rule used to reject.

A `baseUrl`-only call is accepted as an override of a built-in provider.

`streamSimple(model, context, options)` is answered by the host import
`_pi_provider_stream_simple(name, modelJson, contextJson, optionsJson)`,
which `pi-coding-agent`'s `ExtensionStreamFn` adapter calls on every
request for that provider. The Rust `Model` / `Context` /
`SimpleStreamOptions` triple is serialised into upstream's shapes
(`baseUrl` / `contextWindow` / `maxTokens`; `systemPrompt` / `messages` /
`tools`; `temperature` / `maxTokens` / `apiKey` / `baseUrl`), the
handler's `AssistantMessageEventStream` is drained, and the events are
decoded back into `pi_protocol::AssistantMessageEvent`. `options.apiKey`
is filled in by the host, because the handler owns the HTTP request and
upstream's own `streamSimple` implementations read exactly that field.

The `model.api` the handler receives is the family **that model** was
registered with, falling back to the family the Rust catalog resolved when
its entry named none. Upstream handlers switch on exactly this field —
`@llmgates_api/pi-llmgates-provider` looks its HTTP adapter up in
`COMPAT_API_STREAMS[model.api]` — and one provider may mix families
(`pi_ai`'s `GenericModelEntry` allows it, and `infer_api` keeps a
per-model hint over the provider's). A provider-level string would send
every model down the same wire protocol. The registration's own string is
preferred over the catalog's because a provider may name a family with no
`pi_protocol::Api` variant; the catalog then resolves it by provider name
and the original would be lost.

Credential resolution for an extension provider is **stored credential →
declared `apiKey` → (empty)**, which is
`pi_ai::resolve_provider_auth`'s "a stored credential owns the provider"
rule applied to a provider whose only host-side handler is api-key: a
stored api-key credential, or the access token of a stored OAuth
credential (`oauth.getApiKey`'s equivalent), wins over the declaration.

Documented divergences from upstream `ProviderConfig` / `Provider`:

* **`streamSimple` delivery is buffered.** The host drains the handler's
  async iterator in one QuickJS call before returning, so events keep
  their order but arrive in a batch rather than as they are produced; a
  mid-stream `AbortSignal` is not observed. A `signal` already cancelled
  when the request starts short-circuits to `aborted` +
  `done{aborted}`, and the host's per-call deadline (10 minutes for a
  provider stream) bounds a handler that never returns.
* **A failing handler fails the stream in-band.** The host call's
  rejection, a `{ok:false}` envelope and a handler that never emits a
  terminal event all become an `error` event followed by
  `done{reason:"error"}`, matching the `StreamFn` contract that request
  failures are never returned as `Err`.
* **`cost` is not carried.** `pi_protocol::Model` has no cost field, so a
  model entry's `cost` is dropped from the catalog; usage keeps a zeroed
  `cost` object, as in the `compat` divergence above.
* **Thinking blocks are dropped from `done`.** `pi_protocol::Content` has
  no thinking variant, so `thinking_delta` events reach the client but the
  terminal `Done` keeps only text and tool calls.
* **The `oauth` block is declared, not driven.** `login` / `refreshToken`
  / `getApiKey` / `modifyModels` stay in the shim and the host records
  their presence as flags; nothing calls them yet, so an expired stored
  token is not refreshed and `/login` does not exist for extension
  providers.
* **No `headers` / `authHeader` / `refreshModels`.** Same reason as the
  compat divergence above: the Rust adapters take only a credential and
  a base URL, and a handler-owned provider gets `apiKey` / `baseUrl`
  rather than a header map.
* **`!command` apiKey is never executed.** The host stores the string but
  the application layer rejects it, logs a warning and skips the
  provider; use a literal or `$VAR`.
* **A key that does not resolve skips the provider.** Matching the
  built-in router's "unconfigured provider is absent, not broken" rule,
  a `$VAR` that is unset warns and leaves the provider unregistered.
* **`streamSimple` needs a host.** A `RegisteredProviders` snapshot with
  no host attached (embedding code that only reads declarations) skips
  such a provider with a warning instead of registering a broken adapter.
* **`unregisterProvider` is a host-registry no-op after load.** It
  removes the registration from the host; a live router adapter / catalog
  entry is removed through `ProviderRouter::unregister_provider`, which
  the CLI does not yet call from an event handler.

### `@earendil-works/pi-agent-core` — `Agent` and the agent loop bridged

| Export | Notes |
|---|---|
| `Agent` | Upstream's `packages/agent/src/agent.ts` driver, ported onto `pi_agent_core::Agent` running on a tokio task (`crates/pi-extensions/src/sdk_agent.rs`). JS constructs one, then pulls steps through the existing `host_sdk_agent_create` / `_start` / `_next` / `_reply` / `_abort` / `_state` imports — **no new import was added**, which is what keeps the plan's 36-signature budget intact; `host_sdk_agent_queue` gained one op (`setActiveTools`) instead. `create()` seeds two pieces of restored state in its payload because both must be in place *before* the first turn builds its context: `initialState.activeTools` (the allowlist, backed by `AgentState.active_tools`) and `initialState.messages` (a resumed transcript; one line that fails to deserialise is skipped rather than making the session unopenable). `options.toolRegistry` gives an instance its **own** tool map, which `__pi_agent_run_tool` prefers over the process-global `_pi.tools` — `@quintinshaw/pi-dynamic-workflows` runs workflow children concurrently, and without a per-session map they would see and overwrite each other's tools. |

The other runtime exports (`agentLoop`, `agentLoopContinue`, `runAgentLoop`,
`runAgentLoopContinue`, `runToolCall`, `streamProxy`, `setDefaultStreamFn`)
are generated from upstream's `agent-loop.ts` / `proxy.ts` / `stream-fn.ts`
(see the completion section above). They run in JS against whatever
`StreamFn` the caller passes (or `setDefaultStreamFn`'s); this is separate
from `Agent`, which drives the Rust loop. Every other value import from this
package in the upstream examples is type-only, which the loader erases.

### `@earendil-works/gondolin` — known unbridged third party

`gondolin` is a third-party sandbox VM (`RealFSProvider`, `VM`), not part
of the pi SDK. It is registered as a documented gap so importing it fails
with a clear message instead of "unsupported import". Extensions that
actually need the sandbox cannot run in the Rust port yet; use the
upstream Node runtime for them.

## The `typebox` virtual module — Rust-owned

`typebox` and its historical name `@sinclair/typebox` are not SDK packages
but they are bridged the same way, and they are the one non-`node:*` family
the P3 round moved onto the same three layers as everything else
(`src/runtime/builtins/typebox.rs` + `runtime/typebox-module.js`, 2026-10-02):

* the module object (evaluated once at boot),
* the export list (`Type`, `Kind`), checked name-for-name at boot,
* the `typebox` / `@sinclair/typebox` identity.

**The split, and why it falls where it does.** Upstream extensions declare
tool parameters with `Type.Object(...)` and the model receives the result as
JSON Schema, so every byte of this module is a compatibility surface.

| half | where | why |
|---|---|---|
| `Optional` / `Readonly` markers, the `Type` namespace, the object literals (`String`, `Number`, `Array`, `Tuple`, `Union`, `Intersect`, `Object`, `Literal`, `Partial`, `Unsafe`, `Any`) | `runtime/typebox-module.js` | `Type.Optional` marks a schema with a non-enumerable `Symbol.for` and returns the *same object*; `Type.Object` then reads that marker off the caller's own property values to decide `required`. That is a live value bound to object identity — a `host_node_call` round trip cannot reconstruct it, and `JSON.stringify` drops it (which is exactly why `registerTool` must not see it). |
| `Enum` member filter, `Record` literal-key walk | `src/runtime/builtins/typebox.rs` | These are *rules* rather than literals: each walks a schema the caller built. They are now unit-tested in Rust, exhaustively, with no engine involved. |

**The order contract.** `Type.Enum` is the one place where key order is
load-bearing, and it cannot be recovered on the Rust side:
`serde_json::Map` is a `BTreeMap`, so a parsed enum object arrives sorted by
key, and `Type.Enum({ Low: "low", High: "high" })` would emit
`["high", "low"]` — a *different schema*, not the same one written
differently. The caller's own `Object.keys` order therefore travels over the
bridge beside the map and the Rust side iterates that.
`tests/typebox_schema.rs::a_string_enum_keeps_its_declaration_order` pins it
against a key set that is deliberately *not* in sorted order.

**The SDK re-export is lazy.** `@earendil-works/pi-ai` re-exports `Type`, and
`typebox` installs *after* the prelude — so the re-export is a getter
(`__pi_sdk_module`'s fourth argument), not a captured value. It stays an own
enumerable property, so `Object.keys(piAi)`, the export table and
`__pi_sdk_manifest()` are unchanged, and a named import of `Type` still
links. The alternative — reading the registry during the prelude's own
evaluation — is not available: the prelude's `const` declarations are
order-sensitive and a read before the assignment is a TDZ load failure.

**Not covered by a Node differential.** Every other migrated family has a
recorded `node_*_node.json` baseline. This one cannot: `typebox` is not
installed in the repo's `node_modules` and the workspace is offline, so
there is no real `typebox@1.3.7` to record against. The contract here is
the `registerTool({ parameters })` JSON that `tests/host.rs` and
`tests/typebox_schema.rs` assert byte for byte, which is the surface an
extension and the model actually depend on.

## Tool definition fields (`pi.registerTool`)

Two fields of upstream's `ToolDefinition` are not functions, so they cannot
be read off a call: the declaration has to survive the JSON handshake.
Both ride `ToolDefinition.metadata` — the protocol struct's declared home
for extension-provided keys — rather than widening the struct every host
shares.

| Field | Upstream | Handling |
|---|---|---|
| `executionMode` | `"sequential" \| "parallel"` (`types.ts:479`) | **Recorded, not yet obeyed.** The closed set is validated in the shim (a third spelling is dropped, so a typo cannot change how a batch runs) and lands in `metadata.executionMode`. The executor still answers `Sequential` for every extension tool, because all extension calls share one QuickJS per-call deadline guard (`arm_deadline` is RAII on host state): reporting `Parallel` would let the loop fan out into that clobber. The declaration becomes actionable when the deadline is per-call; `tool_executor.rs` names the test where the enforcement lands. |
| `constrainedSampling` | `false \| ConstrainedSamplingConfig` (`types.ts:465`) | **Carried, inert.** This host has no provider-side constrained sampling, so the value is preserved verbatim (`false` — upstream's explicit "off" — stays a value rather than being dropped as falsy) and nothing consults it. Silently dropping it would make `false` and an omitted field indistinguishable to a plugin that introspects its own definition. |

## The `ctx` object (`buildCtx`)

`ctx` is built per dispatch by `buildCtx(extra)` in
`runtime/prelude.mjs` and is `Object.freeze`d. It is not an SDK
module, so it does not go through the `__pi_sdk_module` inventory below —
but the discipline is the same: **a member the host cannot answer must
say so, not return a value the extension will branch on.**

Four sources feed it:

| Source | Members | Lifetime |
|---|---|---|
| The dispatch envelope (`_ctx_mode` / `_ctx_hasUI` / `_ctx_cwd` for events, `ctxJson` for commands, `_pi_tool_ctx` for tools — three independent paths) | `mode`, `hasUI`, `cwd`, `isProjectTrusted`; `command` gates `waitForIdle` | Session constants, resolved once when the context is built |
| A live host global | `isIdle`, `abort`, `hasPendingMessages` | Read per call — all three read the turn *in flight*, which flips *between* two dispatches, so none can be an envelope field |
| A host async global | `waitForIdle` (command ctx only) | Returns a promise that settles when the turn ends — the value is a *moment*, not a fact, so nothing a snapshot carries can answer it |
| Constants in the shim | `getSystemPrompt`, `shutdown`, `signal` | Fixed |

| Member | Status | Answer |
|---|---|---|
| `mode` | ✅ wired | The envelope's value; `"print"` when the host sent none. |
| `hasUI` | ✅ wired | The envelope's value; `false` when the host sent none. Gates every `ctx.ui.*` method. |
| `cwd` | ✅ wired | The envelope's value; `""` when the host sent none. |
| `ui` | ✅ wired | `makeUiContext(hasUI)` — see [`ctx.ui` divergences](#ctxui-divergences). |
| `isProjectTrusted` | ✅ wired | The trust decision the host made **before loading any extension**. Defaults to `true` for embedders; the `pi` CLI always sends an explicit value, so a real run never sees the default. |
| `isIdle` | ✅ wired (live) | `globalThis.host_is_idle()` when the host installed it, `true` otherwise. Backed by the agent's busy flag, which `interactive_loop` syncs after every `drain_agent_events()`. |
| `hasPendingMessages` | ✅ wired | `globalThis.host_session_state("hasPendingMessages")` → `pending`, upstream's `pendingMessageCount > 0` (`agent-session.ts:2658-2660`). A host with no queue answers `false`, which is that host's **real** answer and not a guess — a session that never streams a turn has nothing queued behind one. Reported here rather than in the shim because the queue is host state: `pending` is the same number the composer's queue depth reads. |
| `abort` | ✅ wired | `globalThis.host_session_state("abort")` — a **barrier**, not a courtesy. It fires the running turn's cancellation token *synchronously*, so the effect is visible to the next statement, and a host that declines **throws** (a plain `Error` with its message, not a gap code) rather than swallowing the refusal: `@earendil-works/pi-background-tasks`' delegate child guard calls it from a `context` handler and documents that "`ctx.abort()` blocks transport in both supported modes" — the provider call following that handler must see an already-aborted signal — while a *throw* from the same handler "does NOT stop dispatch". A swallowed refusal would therefore be a guard the extension believes it set. |
| `waitForIdle` | ✅ wired (command ctx only) | `globalThis.host_session_wait_idle()` → a promise that settles when the agent stops streaming (`types.ts:360`). Declared on `ExtensionCommandContext` (`types.ts:355-389`), so it is published on a command ctx **only**: an event handler that awaited it would be waiting from *inside* the turn it is asking to end, a wait that cannot finish. The host marks the command envelope, so the placement travels as the `command` field rather than as a second ctx builder. A host that **cannot tell** whether a turn is running rejects rather than resolving — resolving would let the command continue as though the agent had finished. A host that *knows* there is none resolves at once: that is `pi --print`, whose command handler runs before the agent is built, so no turn is in flight or ever will be (`print_mode.rs`). |
| `getSystemPromptOptions` | ✅ wired (command ctx only) | The inputs the running session built its prompt from, published with the session snapshot rather than rebuilt on the getter — a second assembly could disagree with the prompt the model actually received (`system_prompt_options_with_extension_tools` is the one assembly). Command-context only upstream (`types.ts:357`). A host that published none **throws** rather than answering a hollow object: upstream's return type has no "unknown" member, so `{selectedTools: []}` would tell an extension the prompt lists no tools. |
| `getContextUsage` | ✅ wired (event + command ctx) | `globalThis.host_session_state("contextUsage")` → upstream's `{tokens, contextWindow, percent}` (`types.ts:290-296,344`). A read, so it rides the synchronous table. The triple is published with the session snapshot, so the getter and the footer's gauge are one number rather than two counters that drift. `undefined` while the count is unknown (`types.ts:291`) — a zero would read as an empty context and invite a needless compaction. |
| `compact` | ✅ wired (event + command ctx) | `globalThis.host_session_action("compact", …)`. The shim is upstream-shaped: returns `void` and reports through the caller's `onComplete` / `onError` (`types.ts:346,298-302`), so the call never blocks a handler. The host queues the request to whichever loop owns the session and answers it from the loop's own result — a `compact` that could not run (a turn in flight, nothing to compact, an extension veto) fires `onError` with that reason rather than reporting success. Verified end to end in a real TUI run: the callbacks ran 16 ms after the call, carrying the true `NothingToCompact` reason. |
| `newSession` / `switchSession` / `fork` / `navigateTree` | ✅ wired (command ctx only) | All four are `ExtensionCommandContext` members (`types.ts:363-388`) and are published only there. Each queues one request to the driver — `globalThis.host_session_action(op, …)` — and resolves upstream's `{cancelled: boolean}` from the driver's own result: `cancelled: true` is a handler veto (the `session_before_switch` / `_before_fork` / `_before_tree` guard), `Err` is the session being unable to do it at all. That split is the reason the member exists, so the two are never collapsed. It works from a command handler because the driver now *starts* commands instead of awaiting them (`command_dispatch::run_slash_command`); before that, the reply could only come from the loop that was waiting for the caller. |
| `reload` | ⚠️ refuses with a reason | `globalThis.host_session_action("reload", …)`. Re-reading extensions, skills, prompts and themes means rebuilding the runtime the host was loaded from, and nothing in this driver does that in place yet. Resolving `undefined` would tell an extension it had reloaded when nothing changed, so the call rejects with that reason instead. |
| `shutdown` | ⚠️ constant no-op | There is no host global for the extension to exit with. |
| `signal` | ⚠️ constant `undefined` | Same reason; a per-turn signal would have to be an envelope field like the rest. |

**Why the three constants stay constants.** The rule for the shim is not
"is there a real answer" but **"will the return value be used as a
branch"**: a member whose fabricated value changes control flow is a lie
with consequences, which is why the turn-control three above are host
calls. The three constants do not change control flow — they are
documented surfaces four upstream examples already call
(`send-user-message.ts` ×4 on `isIdle`, `shutdown-command.ts` ×3,
`system-prompt-header.ts` ×2 on `getSystemPrompt`,
`subagent/index.ts` ×1 on `isProjectTrusted`), and turning them into
errors would be a regression, not a fix. The real answers for the two
that have a source land elsewhere: `isProjectTrusted` in the trust scan
(already done), `isIdle` in the busy global (already done). `ctx.signal`
has **0** callers among the 69 upstream examples, so its constant is
currently unobservable.

A ctx member with no host global to back it at all — a `JsExtensionHost`
built without the corresponding import, which the crate's own embedders
can do — still raises `__pi_ctx_gap_error(name, reason)`: a `ctx` member
has no import specifier to report, so the message names the member and
the reason instead, and `error.specifier` is the literal
`"ExtensionContext"`. That is the only remaining `ctx` gap shape; every
member the CLI host installs is wired.

## `ctx.scopedModels` — the session's model scope

A property on `ExtensionContext` (`types.ts:328`), not a method, so it rides
the published session snapshot next to `model` / `thinkingLevel`.

* **Always an array.** Upstream assigns `config.scopedModels ?? []`
  (`agent-session.ts:384`), so an unscoped session answers `[]`; a reader
  treats that as "every model is available" (`@narumitw/pi-plan-mode`). The
  member is published even when empty — an absent member would read as "this
  build does not support scoping", which is a different claim.
* **Empty means no scope.** This host's scope comes from the `enabledModels`
  setting, seeded into the scope panel; an id the catalogue no longer has is
  dropped rather than published as a nameless entry.
* **`thinkingLevel` stays absent unless the scope pinned one.** Upstream's
  `config.scopedModels` can carry a level per entry; this host's persisted
  scope is a list of ids, and substituting the global `defaultThinkingLevel`
  would report a level the user never set for that model.

## `ctx.ui.onTerminalInput` — raw input handlers

Upstream's `onTerminalInput(handler)` (`types.ts:115,147`) installs a
listener on the TUI's raw input chain and returns an unsubscribe. Three
installed packages use it (`pi-memory` watches Ctrl+D, `pi-subagents`
claims Escape for one slash command, `@juicesharp/rpiv-ask-user-question`
toggles an overlay), so its absence was a member a plugin probes for and
then works around.

| Part | Handling |
|---|---|
| Registration | `globalThis.host_ui_region("terminalInput", {handlers: n})` — an op added to the existing region table rather than a new import. The count is what the driver reads to decide whether a call into JS is worth making: zero handlers (the common case) means no round trip per keystroke. |
| Delivery | `JsExtensionHost::dispatch_terminal_input(raw)` runs the handlers in registration order over the chunk the terminal sent — the raw sequence, not the decoded key, which is what upstream hands its chain and what matching an escape sequence needs. |
| `{ consume: true }` | Honoured: the interactive loop skips the event, so a claimed Escape does not also cancel the turn. |
| `{ data: "…" }` | **Not applied, and reported.** The driver already holds a decoded `InputEvent` and `pi_tui::InputSource` exposes no way to re-decode a string, so a rewrite logs a warning naming the replacement instead of silently doing nothing. No package in the installed corpus returns `data`. |
| A handler that throws | Skipped; the rest still run and the dispatch still returns — one bad plugin must not stop the user's typing. |
| Unsubscribe | Idempotent and scoped to its own handler: the packages call it from both a `finally` and a shutdown path, and a second call must not remove someone else's listener. |

## `Component` hooks the bridge delivers

Upstream's `Component` (`packages/tui/src/tui.ts:111-134`) is
`render(width)` plus optional `handleInput`, `handleMouse`,
`wantsKeyRelease`, `invalidate`. Which of those our bridge actually carries
is the claim this section records.

| Hook | Handling |
|---|---|
| `render` / `handleInput` / `invalidate` | Delivered. `handleInput` is what the driver's key routing calls; `invalidate` discards the cached lines so the next frame re-renders. |
| `wantsKeyRelease` | **Honoured.** The flag travels with the render; the driver delivers kitty key-release events (bytes verbatim, so `isKeyRelease(data)` is true) only to the focused overlay / editor-region component that set it. Releases exist only when the terminal reports kitty event types (the driver requests flags 1 and 2). Other components never see them. |
| `handleMouse` | Forwarded by the region proxy (`has_mouse`). |

## `ctx.ui.theme` — mode and border stylers

Three upstream members (`theme.ts:367-395`) that are not answerable from a
palette string, so each had to be built:

| Member | Handling |
|---|---|
| `getColorMode()` | The colour depth the published palette was built for, carried as a sibling of `palette` in the existing `host_ui_region("environment")` payload. Values are upstream's `"truecolor"` / `"256color"` plus this host's own `"plain"` — upstream's union has two members because upstream always has colour, and answering one of them from a colour-less theme would tell an extension to emit escapes this session has decided not to emit. `ColorMode::Auto` is resolved from what the palette actually emits rather than reported as `"auto"`, which is not in upstream's union. |
| `getThinkingBorderColor(level)` | A styler (`(str) => string`), one theme slot per level (`thinkingOff` … `thinkingMax`). An unknown level falls back to `thinkingOff`, matching upstream's `default:` arm. |
| `getBashModeBorderColor()` | A styler over the `bashMode` slot. |

## `ctx.ui` divergences

Loading is unaffected by these — they only matter when an extension
*calls* the method:

| Method | Behaviour |
|---|---|
| `notify`, `confirm`, `input`, `select` | As before (see [`EXTENSIONS.md`](EXTENSIONS.md#ui-requests)). |
| `theme` | Identity styling object (no colour). |
| `custom(factory, options?)` | Returns a thenable `CustomHandle` (`resolve` / `close` / `done` / `isVisible` / `setVisible`). The factory's component is rendered by the TUI overlay (`options.overlay`) or replaces the editor region, until the handle is resolved. The factory may be `async`; a handle resolved before the factory's promise settles never opens a session. Without a region host the handle resolves `undefined` on a microtask and the denial is reported once, exactly like `confirm` in print mode. |
| `setWidget`, `setHeader`, `setFooter`, `setEditorComponent` | Forwarded to the injected `UiRegionHost` as one synchronous `host_ui_region(op, json)` call each (`clear` for `null` / `undefined`). Each component is registered in the shim and re-rendered by the host with the live terminal width; `handleInput(data)` receives raw key data. Without a region host the call is reported as a denial and nothing is queued. **`setEditorComponent` with an `Editor` / `CustomEditor` instance is the exception:** the port's editor is Rust-owned, and that class is a value buffer with no key handling behind it, so mounting it would replace a working input box with one that cannot submit. The instance is bound to the host composer instead — `getText` / `setText` read and write the live draft, `addToHistory(text)` replays through the `editorHistory` op into the real recall list, and the host keeps rendering its own editor. Upstream reaches the same end state by copying `onSubmit` / `setText` from `this.defaultEditor` onto the extension's editor (`interactive-mode.ts:2647-2680`); here there is nothing to copy because the editor never left Rust. A *wrapper* component (`{ render, handleInput, … }` that decorates another component) still takes the replace path and cannot drive the composer — drive it through `pasteToEditor` / `setEditorText` instead. |
| `editor(title, prefill?)` | Interactive: a multi-line editor mounted through the same `custom()` region the TS `showExtensionEditor` swaps in (`__pi_ui_make_editor_component` in `runtime/sdk_exports.mjs`). Enter submits, Alt+Enter / Shift+Enter (kitty) / Ctrl+J insert a newline, Esc / Ctrl+C cancel; resolves the text, or `undefined` on cancel (upstream's value). Ctrl+G "open in $EDITOR" is not carried. A host with a UI but no region host (RPC with a UI channel) falls back to a single-line `input` prompt with the prefill as its placeholder; no UI at all denies and resolves `undefined`. |
| `addAutocompleteProvider(factory)` | Registers the factory in the shim's wrapper chain and forwards the chain's deduplicated `triggerCharacters` to the editor (LUM-1448). The factory receives `current` — the built-in `CombinedAutocompleteProvider`, reached from JS through the synchronous `host_ui_autocomplete` import — and returns `{ triggerCharacters, getSuggestions, applyCompletion, shouldTriggerFileCompletion }`. ⚠️ Only synchronous callbacks are served: a Promise-returning callback is not awaited, that call falls back to the built-in provider, and a warning is reported once. The Rust→JS entry point is `_pi_autocomplete_call(op, json)`. |
| `setStatus` | Forwarded to the injected `UiRegionHost` as one synchronous `host_ui_region("setStatus", { key, text })` call; `text` is `null` for upstream's `undefined` clear. The shim keeps the map too — **session-scoped**, not per-`ctx` (LUM-1490) — so `footerData.getExtensionStatuses()` returns a copy of it to a custom footer no matter which handler set it. Without a region host the call is reported as a denial and nothing is queued. |
| `footerData` (3rd `setFooter` factory argument) | Upstream's `ReadonlyFooterDataProvider` (`footer-data-provider.ts:387-390`), complete: `getGitBranch()` (**LUM-1490**, host→JS query), `getAvailableProviderCount()` (**LUM-1490**), `getExtensionStatuses()` (the session map above) and `onBranchChange(cb)` (**LUM-1490**, returns the unsubscribe function). The first two are the one **host → JS** direction of the bridge: the interactive driver pushes a snapshot (`JsExtensionHost::sync_footer_data`) and the shim queries it back synchronously through `host_ui_region("footerData", { field })`, so a render-time read never crosses an await. `getGitBranch()` answers `null` outside a repository and on a detached HEAD — the same contract `pi-coding-agent`'s built-in footer implements — and `null` (not `undefined`) is also the untouched pre-resolve answer. `onBranchChange` fires on a real `HEAD` transition only: never on the initial snapshot, and subscribers live at session scope, so a `ctx` built by a later event cannot lose them. The branch is re-read every frame, so a `git checkout` in another terminal reaches a custom footer without a restart. |
| `setTitle` | Forwarded to the injected `UiRegionHost` as one synchronous `host_ui_region("setTitle", { title })` call. The host sanitises control characters and hands the title to the TUI, which queues it; the driver writes upstream's OSC 0 sequence (`\x1b]0;…\x07`) on the tty outside the frame buffer. Without a region host the call is reported as a denial and nothing is queued. The interactive mode also sets its own title (`<app> - <session name> - <cwd basename>`) whenever session facts change, which replaces a title an extension set earlier — upstream behaves the same way. |
| `setEditorText`, `setTheme` | Forwarded to the injected `UiRegionHost` as one synchronous `host_ui_region("setEditorText" \| "setTheme", …)` call. Without a region host the call is reported as a denial and nothing is queued. `setEditorText` is also where a bound `Editor`'s `setText` lands (see the `setEditorComponent` row above). |
| `setWorkingMessage`, `setWorkingVisible`, `setHiddenThinkingLabel` | Routed through the `setStatus` channel under reserved `__`-prefixed keys (`__working_message`, `__working_visible`, `__hidden_thinking_label`). The App claims those keys (`App::apply_reserved_status`) and drives live state; the footer never paints them, so they stay out of the map a custom footer reads. |
| `setWorkingIndicator` | No-op with a one-time warning notification. Accepting the call lets extensions that configure it at load time still load; the value is inert because the frame table lives behind `Spinner`, which the footer's busy row, the tool strip and the cancellable loader all share. |

## Adding a new SDK export

0. Pure upstream logic: add the TS file to `PORTS` in
   `scripts/gen_sdk_ports.mjs`, regenerate, list the export in
   `runtime/sdk_exports.mjs`, and run `scripts/sdk_export_diff.py`.
1. Implement it in the SDK section of
   `runtime/prelude.mjs` (before the `__pi_virtual_modules` map) and
   add its name to the right `__pi_sdk_module(...)` call — implemented
   names in the second argument, documented gaps in the third.
2. Extend `tests/sdk_modules.rs` if the new export is reachable from an
   example.
3. Update the tables above. A name the shim does not implement must never
   be silently omitted: add it as a gap with a reason, or leave it
   unimplemented so the "has no export" error fires.
