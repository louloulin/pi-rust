#!/usr/bin/env python3
"""Measure how much of upstream's **extension API surface** this host implements.

Why this exists
---------------
`docs/PLAN_PI_EXT_RUST_NATIVE.md` and the round-by-round prose around it
carry hand-written percentages for API compatibility. Hand-written numbers
rot: the header still claimed `prelude.mjs` was 6,950 lines five commits
after it had passed 13,000, and `UPSTREAM_EVENT_NAMES` carried a
port-only tag for a month because nothing compared it against the
reference TypeScript. Both were found by reading, not by a gate.

This tool is the same measurement `extension_ecosystem_coverage.py`
does for the `node:*` surface, applied to the `pi` / `ctx` / tool-renderer
surface. It answers one question per axis, and each axis answers a
question the others cannot:

* **`pi.<method>`** — the `ExtensionAPI` interface members. An extension
  that calls one this host does not define gets
  `TypeError: pi.x is not a function` at load or first call. That is the
  harshest failure in the whole system, because it is a hard crash with
  no diagnostic.
* **`ctx.ui.<method>`** — `ExtensionUIContext`. Same crash shape, plus
  these are the calls a TUI extension makes first, so a miss here is
  what a user notices.
* **`ctx.<member>`** — `ExtensionContext` plus the seven
  `ExtensionCommandContext` methods on top. This axis reads *lowest*
  and it is the honest headline: the session-facing half of `ctx` is
  where the remaining work is.
* **`event.<name>`** — the `pi.on("<name>", …)` overloads of `ExtensionAPI`
  (`project_trust`, `mcp_servers_change`, …), against the shim's accepted
  event table.
* **`ctx.tool.<member>`** — `ExtensionToolContext` (`tools`, `executeTool`),
  the ctx a tool's `execute()` gets.
* **`modelRegistry.<method>`** — the public methods of upstream's
  `ModelRegistry` class (`classify` and `generateImages` included).
* **`providerConfig.<field>`** — `ProviderConfig`, what
  `pi.registerProvider(name, config)` accepts. A field the shim never reads
  is silently dropped, which is why it is its own axis.
* **`sessionManager.<method>`** — `ReadonlySessionManager`, scored
  separately because it is the one interface where a build can be
  structurally unable to answer (no in-memory entry mirror) rather than
  merely not have written the glue.
* **`tool.<field>`** — `ToolDefinition`. A missing field is silent: the
  extension loads, and its custom rendering or argument shim simply
  never runs.
* **`theme.<member>`** / **`component.<member>`** — the two objects a
  renderer is handed. `Component.render` returning `string[]` matches
  upstream, so the shape is fine; what is missing is mouse and
  key-release delivery.

Three states per member, not two
--------------------------------
`covered` / `gap` / `missing`, and the split matters more than it looks.
A `gap` member exists, validates, and returns either a hard-coded
constant or a named `ERR_PI_SDK_UNIMPLEMENTED`. An extension that calls
it does not crash — it gets a wrong answer (`ctx.getSystemPrompt()` is
`""`, `ctx.shutdown()` is a no-op) and branches on it. That is a worse
failure mode than `missing`, which at least throws, so the two are
counted separately and `gap` is reported as its own column.

Where the two sides come from
-----------------------------
The **population** is parsed out of the upstream TypeScript in this
checkout: `packages/coding-agent/src/core/extensions/types.ts` for the
four context interfaces and `ToolDefinition`,
`packages/coding-agent/src/core/session-manager.ts` for
`ReadonlySessionManager`, `packages/tui/src/tui.ts` for `Component`,
`packages/coding-agent/src/modes/interactive/theme/theme.ts` for
`Theme`. The **covered set** is parsed out of
`crates/pi-extensions/runtime/prelude.mjs` — the object literal
`pi`, the `ctx` object `buildCtx` returns, the `ui` object
`makeUiContext` returns, the `sessionManager` object
`makeSessionManager` returns, the `__pi_render_theme` literal, and
the `definition.<field>` reads inside `registerTool`.

Both sides are read, not typed here. A member that moves in either file
moves the number, which is the property every hand-count lacked.

Refresh and gate
----------------
    python3 pi-rust/scripts/extension_api_coverage.py
    python3 pi-rust/scripts/extension_api_coverage.py --json
    python3 pi-rust/scripts/extension_api_coverage.py --write-baseline
    python3 pi-rust/scripts/extension_api_coverage.py --check     # CI gate
    python3 pi-rust/scripts/extension_api_coverage.py --unimplemented

`--check` fails in *both* directions against
`extension_api_coverage_baseline.json`: a member moving from `covered`
to `gap`/`missing` is a regression, and one moving the other way without
the baseline being refreshed is an unrecorded improvement.

Skips (exit 2) when the upstream checkout is not reachable, so a runner
with only the `pi-rust` tree does not fail a gate it cannot evaluate.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import sys

REPO = pathlib.Path(__file__).resolve().parent.parent
BASELINE = REPO / "scripts" / "extension_api_coverage_baseline.json"
PRELUDE = REPO / "crates" / "pi-extensions" / "src" / "..runtime" / "prelude.mjs"
PRELUDE = (REPO / "crates" / "pi-extensions" / "runtime" / "prelude.mjs").resolve()
# Evaluated in the same script as the prelude (`PRELUDE_SOURCE` concatenates
# them). It installs the v1.3.0 `pi.*` additions through
# `const additions = {...}` + `target[name] = additions[name]`, so the `pi`
# object literal in the prelude alone under-reports the surface.
SDK_PARITY = (REPO / "crates" / "pi-extensions" / "runtime" / "sdk_parity.mjs").resolve()

UPSTREAM_TYPES = (
    "packages/coding-agent/src/core/extensions/types.ts"
)
UPSTREAM_MODEL_REGISTRY = "packages/coding-agent/src/core/model-registry.ts"
UPSTREAM_SESSION_MANAGER = "packages/coding-agent/src/core/session-manager.ts"
UPSTREAM_TUI = "packages/tui/src/tui.ts"
UPSTREAM_THEME = "packages/coding-agent/src/modes/interactive/theme/theme.ts"

# The substrings that make a *defined* member a `gap` rather than a
# `covered` one. Read straight off the shim's own contract: the named
# gap error, the "not available in this host build" guard, and the
# two named unsupported reporters.
GAP_MARKERS = (
    "__pi_ctx_gap_error(",
    "__pi_session_unavailable(",
    "__pi_sdk_gap_error(",
    "__pi_unimplemented(",
    "reportUnsupported(",
    "ERR_PI_SDK_UNIMPLEMENTED",
    "is not available in this host build",
    "is not implemented by the pi extension host",
)


# --------------------------------------------------------------------------
# Brace-aware source extraction. A regex cannot do this: the members we
# care about are full method bodies with nested objects, and the boundary
# between `makeUiContext`'s object and the next top-level declaration is
# a brace count, not a line.
# --------------------------------------------------------------------------
def _balanced_slice(source: str, open_index: int) -> str:
    """The `{...}` block starting at `open_index`, brace-counted.

    Strings, templates, regular expressions **and comments** are skipped.
    Comments are the one that bites: a line comment reading "the
    extension's widget" opens a phantom `'` string under a
    string-only scanner, and the count then runs to end-of-file — which is
    how every axis first read as "no top-level return".
    """
    assert source[open_index] == "{", source[open_index : open_index + 20]
    depth = 0
    i = open_index
    n = len(source)
    while i < n:
        c = source[i]
        if c in "\"'`":
            i = _skip_literal(source, i)
            continue
        if c == "/" and i + 1 < n and source[i + 1] == "/":
            j = source.find("\n", i)
            i = n if j < 0 else j
            continue
        if c == "/" and i + 1 < n and source[i + 1] == "*":
            j = source.find("*/", i)
            i = n if j < 0 else j + 2
            continue
        if c == "/" and _regex_can_start_here(source, i):
            i = _skip_regex(source, i)
            continue
        if c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0:
                return source[open_index : i + 1]
        i += 1
    raise ValueError("unbalanced block")


def function_source(source: str, name: str) -> str | None:
    """The full text of `function <name>(...) { ... }`.

    Only functions. A `const <name> = Object.freeze({...})` declaration is
    an object literal, not a function, and running `returned_object` over
    one picks up the first `return {` *inside* it — a method body — instead
    of the literal itself. `object_literal_source` is the other half.
    """
    fn = re.search(rf"\bfunction\s+{re.escape(name)}\s*\(", source)
    if not fn:
        return None
    # The parameter list may itself contain a default with braces, so walk
    # the parens to depth 0 before looking for the body brace.
    depth = 0
    i = source.index("(", fn.end() - 1)
    while i < len(source):
        if source[i] == "(":
            depth += 1
        elif source[i] == ")":
            depth -= 1
            if depth == 0:
                break
        i += 1
    brace = source.index("{", i)
    return source[fn.start() : brace + len(_balanced_slice(source, brace))]


def object_literal_source(source: str, name: str) -> str | None:
    """The `{...}` a `const <name> = Object.freeze({...})` declares."""
    const = re.search(rf"\bconst\s+{re.escape(name)}\s*=\s*(?:Object\.freeze\(\s*)?\{{", source)
    if not const:
        return None
    brace = const.end() - 1
    return _balanced_slice(source, brace)


def function_body(function_text: str) -> str:
    """The function's body, **without** its own braces.

    Returning them makes every depth-0 scan in this file read the body's
    own `{` as a nested literal and skip the whole function — the third
    time that mistake showed up, and the reason `shim_object_members`
    raises "no top-level return" for a function that plainly has one.
    """
    brace = function_text.index("{")
    block = _balanced_slice(function_text, brace)
    return block[1:-1]


def last_return_value(body: str) -> str:
    """The expression of the **last** depth-0 `return`.

    Last, not first: `makeUiContext` opens with a guard that returns
    `{ ok: false }` when the host installed no UI region, and taking the
    first return scored every `ctx.ui` method as missing — the same
    silent-zero failure mode as the nested-literal bug.
    """
    last: tuple[int, int] | None = None
    i = 0
    n = len(body)
    while i < n:
        c = body[i]
        if c in "\"'`":
            i = _skip_literal(body, i)
            continue
        if c == "/" and i + 1 < n and body[i + 1] in "/*":
            i = _skip_trivia(body, i)
            continue
        if c == "{":
            i += len(_balanced_slice(body, i))
            continue
        if c in "([":
            i += 1
            continue
        if body.startswith("return", i) and (i == 0 or not (body[i - 1].isalnum() or body[i - 1] in "_$")):
            end = _next_top_level(body, i, ";", n)
            last = (i, end)
            i = end
            continue
        i += 1
    if last is None:
        raise ValueError("no top-level return")
    start, end = last
    return body[start + len("return") : end].strip()


def shim_object_members(function_text: str) -> dict[str, str]:
    """Members of the object a shim factory hands back.

    The shim builds these objects in one of three shapes, and a reader that
    only understands the first scores two thirds of `ctx.ui` as missing:

    * `return Object.freeze({ ... })` — inline, brace-counted;
    * `return Object.freeze(identifier)` where the identifier was declared
      `const identifier = { ... }` earlier in the same function
      (`makeUiContext`);
    * the same, plus `identifier.member = ...` assignments afterwards
      (`makeUiContext` adds fourteen of them, and they include the methods
      the inline literal does not carry).
    """
    body = function_body(function_text)
    returned = last_return_value(body)
    if returned.lstrip().startswith("{"):
        literal = _balanced_slice(returned, returned.index("{"))
        members = object_members(literal)
        _merge_spread_members(literal, members)
        return members
    wrapped = re.fullmatch(r"Object\.freeze\(\s*(\{.*)\s*\)", returned, re.DOTALL)
    if wrapped is not None:
        members = object_members(wrapped.group(1))
        _merge_spread_members(wrapped.group(1), members)
        return members
    frozen = re.fullmatch(r"Object\.freeze\(\s*([A-Za-z_$][\w$]*)\s*\)", returned)
    name = frozen.group(1) if frozen else returned.strip()
    if not re.fullmatch(r"[A-Za-z_$][\w$]*", name):
        raise ValueError(f"cannot resolve the returned value {returned[:60]!r}")

    members: dict[str, str] = {}
    declaration = re.search(rf"\b(?:const|let|var)\s+{re.escape(name)}\s*=\s*\{{", body)
    if declaration is not None:
        brace = declaration.end() - 1
        literal = _balanced_slice(body, brace)
        members.update(object_members(literal))
        _merge_spread_members(literal, members)

    # `name.member = <expr>;` — the second construction step.
    assign = re.compile(rf"(?<![.\w$]){re.escape(name)}\.([A-Za-z_$][\w$]*)\s*=\s*")
    i = 0
    n = len(body)
    while i < n:
        found = assign.search(body, i)
        if found is None:
            break
        start = found.end()
        if start < n and body[start] == "{":
            value = _balanced_slice(body, start)
            end = start + len(value)
        elif body[start:].lstrip().startswith("((") or body[start] == "(":
            lead = start + (len(body[start:]) - len(body[start:].lstrip()))
            value = body[lead : _match_paren(body, lead)]
            end = lead + len(value)
            arrow = body.find("=>", end)
            if arrow != -1 and arrow < n:
                brace = body.find("{", arrow)
                if brace != -1 and not body[arrow:brace].strip().startswith("("):
                    block = _balanced_slice(body, brace)
                    value += block
                    end = brace + len(block)
        else:
            end = _next_top_level(body, start, ";", n)
            value = body[start:end]
        members[found.group(1)] = value
        i = max(end, found.end())
    return members


def _merge_spread_members(object_text: str, members: dict[str, str]) -> None:
    """Fold `...{...}` spreads into the member map.

    `buildCtx` publishes the command-only members inside a conditional
    spread — `...(extra && extra.command === true ? { waitForIdle,
    newSession, … } : {})` — so a depth-0 read scored every one of them as
    missing even though a command ctx carries them. The spread's operand is
    the same object at runtime, which is all this reader models.

    The discriminator between "the spread is an object literal" and "an
    unrelated literal follows the spread" is the text in between: a spread
    of an identifier is followed by the next key's `,` / `:`, while a
    spread of a parenthesized literal reaches its brace first.
    """
    i = 0
    while True:
        dot = object_text.find("...", i)
        if dot == -1:
            return
        brace = object_text.find("{", dot)
        if brace == -1:
            return
        between = object_text[dot + 3 : brace]
        if "," in between or ":" in between or ";" in between or "}" in between:
            i = dot + 3
            continue
        slice_ = _balanced_slice(object_text, brace)
        for key, value in object_members(slice_).items():
            members.setdefault(key, value)
        _merge_spread_members(slice_, members)
        i = brace + len(slice_)


def object_members(object_text: str) -> dict[str, str]:
    """Top-level members of a `{...}` literal → each member's own text.

    Depth-0 keys only. A nested literal (the `events:` bus, the `tool:`
    snapshot) is stored under its parent key and its children are never
    mistaken for siblings — which is the failure a regex gets wrong, and
    the one that made a first cut of this file report fourteen members for
    an object with thirty.
    """
    members: dict[str, str] = {}
    body = object_text.strip()
    if not body.startswith("{") or not body.endswith("}"):
        raise ValueError("not an object literal")
    inner = body[1:-1]
    i = 0
    n = len(inner)
    while i < n:
        i = _skip_trivia(inner, i)
        if i >= n:
            break
        if inner[i] == ",":
            i += 1
            continue
        match = re.match(r"(?:get\s+|set\s+|async\s+)*([A-Za-z_$][\w$]*)\s*", inner[i:])
        if not match:
            i += 1
            continue
        name = match.group(1)
        i += match.end()
        if i < n and inner[i] == "(":
            after = _match_paren(inner, i)
            brace = inner.find("{", after)
            # An arrow-bodied or expression-bodied member has no brace;
            # take up to the next depth-0 comma instead.
            if brace == -1 or _has_top_level_comma_between(inner, after, brace):
                end = _next_top_level_comma(inner, after)
            else:
                end = brace + len(_balanced_slice(inner, brace))
        elif i < n and inner[i] == "{":
            end = i + len(_balanced_slice(inner, i))
        else:
            end = _next_top_level_comma(inner, i)
        members[name] = inner[i:end]
        i = end
    return members


def _skip_literal(text: str, i: int) -> int:
    """Index just past the string/template literal starting at `i`.

    Handles escapes and, for templates, a nested `${ ... }` by recursing on
    the interpolation body. An unterminated quote stops rather than
    swallowing the rest of the file, which is what an apostrophe inside a
    comment that was not recognised as a comment would otherwise do.
    """
    quote = text[i]
    i += 1
    while i < len(text):
        c = text[i]
        if c == "\\":
            i += 2
            continue
        if quote == "`" and c == "$" and i + 1 < len(text) and text[i + 1] == "{":
            depth = 1
            i += 2
            while i < len(text) and depth:
                if text[i] in "\"'`":
                    i = _skip_literal(text, i)
                    continue
                if text[i] == "{":
                    depth += 1
                elif text[i] == "}":
                    depth -= 1
                i += 1
            continue
        if c == quote:
            return i + 1
        if quote != "`" and c == "\n":
            return i
        i += 1
    return i


def _regex_can_start_here(text: str, i: int) -> bool:
    j = i - 1
    while j >= 0 and text[j].isspace():
        j -= 1
    if j < 0:
        return True
    return text[j] in "(,=:[!&|?{};+-*%~^<>"


def _skip_regex(text: str, i: int) -> int:
    i += 1
    in_class = False
    while i < len(text):
        c = text[i]
        if c == "\\":
            i += 2
            continue
        if c == "[":
            in_class = True
        elif c == "]":
            in_class = False
        elif c == "/" and not in_class:
            i += 1
            while i < len(text) and text[i].isalpha():
                i += 1
            return i
        elif c == "\n":
            return i
        i += 1
    return i


def _skip_trivia(text: str, i: int) -> int:
    """Index past whitespace, comments and regular expressions at `i`."""
    while i < len(text):
        c = text[i]
        if c.isspace():
            i += 1
        elif c == "/" and i + 1 < len(text) and text[i + 1] == "/":
            j = text.find("\n", i)
            i = len(text) if j < 0 else j
        elif c == "/" and i + 1 < len(text) and text[i + 1] == "*":
            j = text.find("*/", i)
            i = len(text) if j < 0 else j + 2
        elif c == "/" and _regex_can_start_here(text, i):
            i = _skip_regex(text, i)
        else:
            break
    return i


def _match_paren(text: str, i: int) -> int:
    """`i` points at `(`; return the index just past its matching `)`."""
    depth = 0
    while i < len(text):
        c = text[i]
        if c in "\"'`":
            i = _skip_literal(text, i)
            continue
        if c == "/" and i + 1 < len(text) and text[i + 1] in "/*":
            i = _skip_trivia(text, i)
            continue
        if c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
            if depth == 0:
                return i + 1
        i += 1
    raise ValueError("unbalanced parentheses")


def _match_bracket(text: str, i: int) -> int:
    depth = 0
    while i < len(text):
        c = text[i]
        if c in "\"'`":
            i = _skip_literal(text, i)
            continue
        if c == "[":
            depth += 1
        elif c == "]":
            depth -= 1
            if depth == 0:
                return i + 1
        i += 1
    raise ValueError("unbalanced brackets")


def _match_group(text: str, i: int) -> int:
    return _match_paren(text, i) if text[i] == "(" else _match_bracket(text, i)


def _has_top_level_comma_between(text: str, start: int, end: int) -> bool:
    return _next_top_level_comma(text, start, end) != end


def _next_top_level(text: str, start: int, stops: str, limit: int | None = None) -> int:
    """Index of the next character from `stops` at brace depth 0.

    Nested literals, parenthesised groups, strings, templates, regular
    expressions and comments are all skipped, so a `;` inside an inline
    object type does not end a member early.
    """
    end = len(text) if limit is None else limit
    i = start
    while i < end:
        c = text[i]
        if c in "\"'`":
            i = _skip_literal(text, i)
            continue
        if c == "/" and i + 1 < end and text[i + 1] in "/*":
            i = _skip_trivia(text, i)
            continue
        if c == "{":
            i += len(_balanced_slice(text, i))
            continue
        if c in "([":
            # Skip the whole group. Without this, the `,` between two
            # parameters of `on(event, handler)` or the `;` in a default
            # value ends the member early, and the second parameter is
            # then read as a member of its own — which is how `handler`,
            # `content`, `keybindings`, `params`, `signal`, `onUpdate`,
            # `theme` and `ctx` turned up as "missing API".
            i = _match_group(text, i)
            continue
        if c in stops:
            return i
        i += 1
    return end


def _next_top_level_comma(text: str, start: int, limit: int | None = None) -> int:
    return _next_top_level(text, start, ",", limit)


# `if (typeof globalThis.x !== "function") { throw … }` — the shape every
# host-backed member uses to report itself on a build that does not install
# the global it needs. The work below the guard *is* the implementation.
_DEFENSIVE_GUARD = re.compile(
    r"""if\s*\(\s*typeof\s+globalThis\.[A-Za-z_$][\w$]*\s*!==?\s*["']function["']\s*\)\s*\{"""
)


def _without_defensive_guards(text: str) -> str:
    """Drop host-presence guards before looking for gap markers.

    Reading the raw body flagged `pi.exec`, `pi.setModel` and
    `pi.unregisterProvider` as gaps even though all three call a wired host
    import a few lines past the guard. A member whose gap marker sits
    *outside* such a guard — `ctx.ui.setWorkingIndicator`'s
    `reportUnsupported` — stays a gap, which is the distinction this makes.
    """
    out = text
    while True:
        found = _DEFENSIVE_GUARD.search(out)
        if found is None:
            return out
        brace = found.end() - 1
        block = _balanced_slice(out, brace)
        out = out[:brace] + out[brace + len(block) :]


# A member whose body *calls* a wired `globalThis.host_*` import is wired,
# whatever markers remain in it: those markers sit on refusal paths (the host
# answered and declined), not on the "this build cannot do that" path the
# defensive guard reports. The recorded case is `pi.setModel` — its refusal
# envelope deliberately shares `ERR_PI_SDK_UNIMPLEMENTED` with the gap errors
# so one `catch` covers both (`tests/session_state.rs`, the cannot-switch
# test), which is exactly why the substring rule alone reads it as a gap.
_WIRED_HOST_CALL = re.compile(r"globalThis\.host_\w+\s*\(")


def is_gap(member_text: str) -> bool:
    if _WIRED_HOST_CALL.search(member_text):
        return False
    return any(marker in _without_defensive_guards(member_text) for marker in GAP_MARKERS)


# --------------------------------------------------------------------------
# Upstream population. Each reader parses the reference TypeScript rather
# than listing names, so an upstream addition is a gate failure rather
# than a silent denominator change.
# --------------------------------------------------------------------------
# `readonly` / `get` / `set` / `static` / `async` are modifiers, not member
# names, and `<T extends ...>` is a generic parameter list, not a name. A
# first cut that ignored both reported `overlay`, `options` and `theme` as
# members of `ExtensionUIContext` — they are properties of inline object
# *types* the interface mentions, and scoring them made the axis read 0%.
_MODIFIERS = frozenset(
    ("readonly", "get", "set", "static", "async", "declare", "override", "abstract",
     "private", "public", "protected")
)
# Control-flow keywords a naive "identifier then `(`" line match picks up
# from a method body that happens to start at the same indentation.
_KEYWORDS = frozenset(("if", "for", "while", "switch", "return", "catch", "constructor"))
_MEMBER_HEAD = re.compile(rf"([A-Za-z_$][\w$]*)\s*(<[^;()]*?>)?\s*\??\s*(?=[(:;])")


def _generic(text: str, i: int) -> int:
    """Skip a balanced `<...>` at `i`, or return `i` when there is none."""
    if i >= len(text) or text[i] != "<":
        return i
    depth = 0
    while i < len(text):
        c = text[i]
        if c == "<":
            depth += 1
        elif c == ">":
            depth -= 1
            if depth == 0:
                return i + 1
        elif c in "()":
            # A generic with a call-shaped default (`= T()`) — stop rather
            # than mis-count; the member name has already been read.
            return i
        i += 1
    return i


def _is_declaration_start(prefix: str) -> bool:
    """Whether the text between a line start and a name is only modifiers."""
    words = prefix.split()
    return all(word in _MODIFIERS for word in words)


def declarations(body: str, stops: str = ";") -> dict[str, str]:
    """Depth-0 declarations in a brace body → name → own text.

    One scanner for TypeScript interfaces and for JavaScript object
    literals, because the two are the same grammar at the depth that
    matters here: a depth-0 name, then its value, then a terminator.
    """
    found: dict[str, str] = {}
    text = body.strip()
    if text.startswith("{") and text.endswith("}"):
        # The caller's slice includes the declaration's own braces; leaving
        # them in makes the first `{` swallow the whole body as one nested
        # literal, and every axis reads zero.
        text = text[1:-1]
    i = 0
    n = len(text)
    body = text
    while i < n:
        c = body[i]
        if c in "\"'`":
            i = _skip_literal(body, i)
            continue
        if c == "/" and i + 1 < n and body[i + 1] in "/*":
            i = _skip_trivia(body, i)
            continue
        if c == "{":
            i += len(_balanced_slice(body, i))
            continue
        if c in "([":
            i += 1
            continue
        if c == ";":
            i += 1
            continue
        if c == ",":
            i += 1
            continue
        if c == "\n":
            i += 1
            continue
        if not (c.isalpha() or c in "_$"):
            i += 1
            continue
        # A member starts at the beginning of a line once leading
        # indentation — and any `readonly` / `static` / `get` modifier in
        # front of it — is out of the way. Anything else is a continuation
        # of the previous declaration's type, which is how `readonly theme`
        # lost its name and the `ctx.ui` axis read 27 instead of 28.
        line_start = body.rfind("\n", 0, i) + 1
        if not _is_declaration_start(body[line_start:i]):
            i += 1
            continue
        head = i
        while i < n and (body[i].isalnum() or body[i] in "_$"):
            i += 1
        name = body[head:i]
        if name in _MODIFIERS:
            continue
        after_generic = _generic(body, i) if i < n and body[i] == "<" else i
        j = after_generic
        while j < n and body[j].isspace():
            j += 1
        if j < n and body[j] == "?":
            j += 1
        head_match = _MEMBER_HEAD.match(body, head)
        if head_match is None or head_match.group(1) in _MODIFIERS:
            i = max(i, head + 1)
            continue
        if j >= n or body[j] not in "(:;{<":
            i = max(i, head + 1)
            continue
        end = _next_top_level(body, j, stops + ",", n)
        found.setdefault(name, body[j:end])
        i = end
    return found


def _interface_body(source: str, interface: str) -> str:
    match = re.search(rf"export\s+interface\s+{re.escape(interface)}\b", source)
    if not match:
        raise ValueError(f"no interface {interface}")
    brace = source.index("{", match.end())
    return _balanced_slice(source, brace)


def interface_members(source: str, interface: str) -> list[str]:
    return sorted(declarations(_interface_body(source, interface)))


def session_manager_members(source: str) -> list[str]:
    match = re.search(r"ReadonlySessionManager\s*=\s*Pick<", source)
    if not match:
        raise ValueError("no ReadonlySessionManager Pick")
    end = source.index(";", match.end())
    return sorted(set(re.findall(r'"(\w+)"', source[match.end() : end])))


def tui_component_members(source: str) -> list[str]:
    return sorted(declarations(_interface_body(source, "Component")))


def theme_class_methods(source: str) -> list[str]:
    """The public methods on upstream's `Theme` class.

    A line scan, not the general declaration scanner. The class body is
    tab-indented at exactly one level and every method's signature opens on
    its own line, so "one tab, then `name(`" is both simpler and stricter
    than re-deriving brace depth — and stricter in the direction that
    matters here, because the three methods this host does not have
    (`getColorMode`, `getThinkingBorderColor`, `getBashModeBorderColor`)
    are exactly what a hand-written list drops first.

    A class *field* (`private fgColors: Map<…>;`) does not match, because
    the scan requires the parenthesis.
    """
    match = re.search(r"export\s+class\s+Theme\b", source)
    if not match:
        raise ValueError("no Theme class")
    brace = source.index("{", match.end())
    body = _balanced_slice(source, brace)
    names = set()
    for line in body.splitlines():
        found = re.match(r"\t([A-Za-z_$][\w$]*)\s*\(", line)
        if found and found.group(1) not in _MODIFIERS | _KEYWORDS:
            names.add(found.group(1))
    if not names:
        raise ValueError("the Theme class body yielded no methods; its indentation changed")
    return sorted(names)


def class_public_methods(source: str, class_name: str) -> list[str]:
    """Public methods of `export class <class_name>`: one tab, `[async] name(`.

    Same line-scan reasoning as `theme_class_methods`. `private` / `protected`
    methods are skipped, and so is the constructor.
    """
    match = re.search(rf"export\s+class\s+{re.escape(class_name)}\b", source)
    if not match:
        raise ValueError(f"no class {class_name}")
    brace = source.index("{", match.end())
    body = _balanced_slice(source, brace)
    names = set()
    for line in body.splitlines():
        found = re.match(r"\t(?:async\s+)?([A-Za-z_$][\w$]*)\s*[<(]", line)
        if found and found.group(1) not in _MODIFIERS | _KEYWORDS:
            names.add(found.group(1))
    if not names:
        raise ValueError(f"the {class_name} class body yielded no methods; its indentation changed")
    return sorted(names)


def upstream_event_names(source: str) -> list[str]:
    """Event names of `ExtensionAPI.on(event: "<name>", ...)` overloads."""
    body = _interface_body(source, "ExtensionAPI")
    return sorted(set(re.findall(r'\bon\(\s*event:\s*"([a-z_]+)"', body)))


def tool_definition_fields(source: str) -> list[str]:
    return interface_members(source, "ToolDefinition")


# --------------------------------------------------------------------------
# Host side.
# --------------------------------------------------------------------------
def _require(prelude: str, name: str) -> dict[str, str]:
    """Members of the object the shim factory `name` hands back."""
    text = function_source(prelude, name)
    if text is None:
        raise ValueError(f"the prelude does not define function {name}")
    return shim_object_members(text)


def _pi_members(prelude: str) -> dict[str, str]:
    text = object_literal_source(prelude, "pi")
    if text is None:
        raise ValueError("the prelude does not declare the `pi` object")
    members = object_members(text)
    # Members installed by `__pi_install_parity_api(pi)`. A member the
    # prelude literal already defines keeps the prelude's text.
    if SDK_PARITY.is_file():
        parity = SDK_PARITY.read_text(encoding="utf-8")
        additions = object_literal_source(parity, "additions")
        if additions is not None:
            for name, body in object_members(additions).items():
                members.setdefault(name, body)
    return members


def _ctx_members(prelude: str) -> dict[str, str]:
    return _require(prelude, "buildCtx")


def _ui_members(prelude: str) -> dict[str, str]:
    return _require(prelude, "makeUiContext")


def _session_manager_members(prelude: str) -> dict[str, str]:
    return _require(prelude, "makeSessionManager")


def _theme_members(prelude: str) -> dict[str, str]:
    text = object_literal_source(prelude, "__pi_render_theme")
    if text is None:
        raise ValueError("the prelude does not declare __pi_render_theme")
    return object_members(text)


def _component_members(prelude: str) -> set[str]:
    """The `Component` hooks the shim's bridge actually calls.

    Read out of the four `__pi_ui_*component*` functions rather than
    listed, because "which hook is delivered" is exactly the claim that
    drifted: `handleMouse` and `wantsKeyRelease` are part of upstream's
    `Component` and are read from the component object by no bridge
    function, so they cannot appear here.
    """
    delivered: set[str] = set()
    for name in (
        "__pi_ui_render_component",
        "__pi_ui_component_input",
        "__pi_ui_component_invalidate",
        "__pi_ui_dispose_component",
    ):
        text = function_source(prelude, name)
        if text is None:
            continue
        for found in re.findall(r"component\.(\w+)", text):
            delivered.add(found)
    return delivered


def _tool_definition_fields(prelude: str) -> set[str]:
    """`definition.<field>` reads inside the shim's `pi.registerTool`.

    A field the body never reads is a field the host drops on the floor,
    so the body is the honest covered set — not a key list somewhere
    else that a later edit can forget to update.
    """
    body = _pi_members(prelude).get("registerTool")
    if body is None:
        raise ValueError("the prelude's pi object has no registerTool")
    return set(re.findall(r"definition\.(\w+)", body))


def _provider_config_fields(prelude: str) -> set[str]:
    """`ProviderConfig` fields the shim's `pi.registerProvider(name, config)` reads.

    A field the body never reads is dropped on the floor, so the body is the
    honest covered set: `source.<field>` reads plus the `for (const key of
    [...])` list the three string fields travel through.
    """
    body = _pi_members(prelude).get("registerProvider")
    if body is None:
        raise ValueError("the prelude's pi object has no registerProvider")
    fields = set(re.findall(r"\bsource\.(\w+)", body))
    for listed in re.findall(r"for\s*\(const key of \[([^\]]*)\]\)", body):
        fields.update(re.findall(r"[\"'](\w+)[\"']", listed))
    return fields


def _shim_event_names(prelude: str) -> set[str]:
    """The names in the shim's `UPSTREAM_EVENT_NAMES` table (what `pi.on` accepts)."""
    found = re.search(r"const\s+UPSTREAM_EVENT_NAMES\s*=\s*Object\.freeze\(\[(.*?)\]\)", prelude, re.DOTALL)
    if found is None:
        raise ValueError("the prelude does not declare UPSTREAM_EVENT_NAMES")
    return set(re.findall(r'"([a-z_]+)"', found.group(1)))


def _model_registry_members(prelude: str) -> dict[str, str]:
    """Members of the `registry` object `makeModelRegistry` freezes."""
    text = function_source(prelude, "makeModelRegistry")
    if text is None:
        raise ValueError("the prelude does not define function makeModelRegistry")
    literal = object_literal_source(text, "registry")
    if literal is None:
        raise ValueError("makeModelRegistry declares no `registry` object")
    return object_members(literal)


def resolve_gap_forwarding(prelude: str, host: dict[str, str]) -> dict[str, str]:
    """Append the body of a local helper a member delegates to.

    `makeSessionManager` writes eight of its fourteen methods as
    `getEntries: needsEntryTree("getEntries")`. The gap lives in
    `needsEntryTree`, not in the member text, so a reader that looks only at
    the member scores the whole `sessionManager` axis at 100% covered —
    the single most flattering possible error on the one axis where the
    host is structurally unable to answer.
    """
    cache: dict[str, str] = {}
    resolved = dict(host)
    for name, text in host.items():
        delegate = re.fullmatch(
            r"\s*:?\s*(?:get\s+|set\s+|async\s+)*([A-Za-z_$][\w$]*)\s*\(.*\)\s*,?\s*",
            text,
            re.DOTALL,
        )
        if delegate is None:
            continue
        helper = delegate.group(1)
        if helper not in cache:
            cache[helper] = _binding_body(prelude, helper)
        resolved[name] = text + "\n" + cache[helper]
    return resolved


def _binding_body(prelude: str, name: str) -> str:
    """The body of `function name(...)` or `const name = (...) => ...`.

    `needsEntryTree` is a `const` arrow declared *inside*
    `makeSessionManager`, so a reader that only looks for top-level
    `function` declarations finds nothing and reports the eight methods it
    guards as covered. Both shapes are accepted; a helper that is neither
    yields an empty body, which leaves the member classified on its own
    text rather than crashing the measurement.
    """
    source = function_source(prelude, name)
    if source is not None:
        return function_body(source)
    binding = re.search(rf"\bconst\s+{re.escape(name)}\s*=\s*(?:async\s*)?\(?[^=]*?\)?\s*=>", prelude, re.DOTALL)
    if binding is None:
        return ""
    brace = prelude.find("{", binding.end())
    if brace == -1:
        return ""
    try:
        return _balanced_slice(prelude, brace)
    except ValueError:
        return ""


def classify(population: list[str], host: dict[str, str] | set[str], gap_names: set[str] | None = None) -> dict[str, str]:
    if isinstance(host, set):
        gaps: set[str] = set()
    else:
        gaps = {name for name, text in host.items() if is_gap(text)}
    if gap_names:
        gaps |= gap_names
    state: dict[str, str] = {}
    for name in population:
        if name not in host:
            state[name] = "missing"
        elif name in gaps:
            state[name] = "gap"
        else:
            state[name] = "covered"
    return state


def measure(repo: pathlib.Path) -> dict:
    upstream_root = repo.parent
    types_path = upstream_root / UPSTREAM_TYPES
    if not types_path.is_file():
        raise FileNotFoundError(types_path)
    types = types_path.read_text(encoding="utf-8")
    session_manager = (upstream_root / UPSTREAM_SESSION_MANAGER).read_text(encoding="utf-8")
    tui = (upstream_root / UPSTREAM_TUI).read_text(encoding="utf-8")
    theme = (upstream_root / UPSTREAM_THEME).read_text(encoding="utf-8")
    prelude = PRELUDE.read_text(encoding="utf-8")
    model_registry = (upstream_root / UPSTREAM_MODEL_REGISTRY).read_text(encoding="utf-8")

    ctx_population = sorted(
        set(interface_members(types, "ExtensionContext"))
        | set(interface_members(types, "ExtensionCommandContext"))
    )
    # `ExtensionCommandContext` re-declares nothing that `ExtensionContext`
    # already has, so the union above is the full command-time surface.

    axes = {
        "pi": classify(interface_members(types, "ExtensionAPI"), _pi_members(prelude)),
        "ctx.ui": classify(interface_members(types, "ExtensionUIContext"), _ui_members(prelude)),
        "ctx": classify(ctx_population, _ctx_members(prelude)),
        # `ExtensionToolContext` (`tools`, `executeTool`): the ctx a tool's
        # `execute()` receives. Read from the same `buildCtx` literal, where
        # they sit in a conditional spread keyed on the tool call id.
        "event": classify(upstream_event_names(types), _shim_event_names(prelude)),
        "ctx.tool": classify(interface_members(types, "ExtensionToolContext"), _ctx_members(prelude)),
        "modelRegistry": classify(
            class_public_methods(model_registry, "ModelRegistry"),
            _model_registry_members(prelude),
        ),
        "providerConfig": classify(
            interface_members(types, "ProviderConfig"), _provider_config_fields(prelude)
        ),
        "sessionManager": classify(
            session_manager_members(session_manager),
            resolve_gap_forwarding(prelude, _session_manager_members(prelude)),
        ),
        "tool": classify(tool_definition_fields(types), _tool_definition_fields(prelude)),
        "theme": classify(theme_class_methods(theme), _theme_members(prelude)),
        "component": classify(tui_component_members(tui), _component_members(prelude)),
    }
    return axes


def summarise(axes: dict[str, dict[str, str]]) -> dict:
    totals = {"covered": 0, "gap": 0, "missing": 0}
    per_axis = {}
    for name, states in axes.items():
        counts = {key: sum(1 for v in states.values() if v == key) for key in totals}
        for key in totals:
            totals[key] += counts[key]
        per_axis[name] = counts
    population = sum(totals.values())
    per_axis_pct = {}
    for name, counts in per_axis.items():
        size = sum(counts.values())
        per_axis_pct[name] = {
            "population": size,
            "covered_pct": round(100.0 * counts["covered"] / size, 1) if size else 0.0,
        }
    return {
        "per_axis": per_axis,
        "per_axis_pct": per_axis_pct,
        "totals": totals,
        "population": population,
        "covered_pct": round(100.0 * totals["covered"] / population, 1) if population else 0.0,
    }


def render(axes: dict[str, dict[str, str]]) -> str:
    summary = summarise(axes)
    lines = [
        "extension API surface — upstream TypeScript vs the shim's real object literals",
        "",
        f"{'axis':<16}{'covered':>9}{'gap':>7}{'missing':>9}{'size':>7}{'covered %':>11}",
        "-" * 59,
    ]
    for name, counts in summary["per_axis"].items():
        pct = summary["per_axis_pct"][name]["covered_pct"]
        size = summary["per_axis_pct"][name]["population"]
        lines.append(
            f"{name:<16}{counts['covered']:>9}{counts['gap']:>7}"
            f"{counts['missing']:>9}{size:>7}{pct:>10.1f}%"
        )
    t = summary["totals"]
    lines.append("-" * 59)
    lines.append(
        f"{'TOTAL':<16}{t['covered']:>9}{t['gap']:>7}{t['missing']:>9}"
        f"{summary['population']:>7}{summary['covered_pct']:>10.1f}%"
    )
    for name, states in axes.items():
        for state in ("gap", "missing"):
            names = sorted(k for k, v in states.items() if v == state)
            if names:
                lines.append(f"  {name} {state}: {', '.join(names)}")
    return "\n".join(lines)


def unimplemented(axes: dict[str, dict[str, str]]) -> dict[str, dict[str, str]]:
    """Every member that is not `covered`, per axis, with its state.

    This is the list the Rust side reports as "still unimplemented"
    (`pi_coding_agent::extensions::api_surface::unimplemented_members` reads
    the checked-in baseline this feeds), so it must be the whole upstream
    member set minus what the shim really defines, not a hand-picked subset.
    """
    return {
        axis: {name: state for name, state in sorted(states.items()) if state != "covered"}
        for axis, states in axes.items()
        if any(state != "covered" for state in states.values())
    }


def check(baseline_path: pathlib.Path, axes: dict[str, dict[str, str]]) -> int:
    current = {axis: dict(states) for axis, states in axes.items()}
    if not baseline_path.is_file():
        print(f"no baseline at {baseline_path}; run with --write-baseline", file=sys.stderr)
        return 1
    recorded = json.loads(baseline_path.read_text(encoding="utf-8"))
    regressions: list[str] = []
    improvements: list[str] = []
    for axis, states in current.items():
        was = recorded.get(axis, {})
        for name, state in states.items():
            before = was.get(name)
            if before == state:
                continue
            rank = {"missing": 0, "gap": 1, "covered": 2}
            if before is None:
                regressions.append(f"{axis}.{name}: new member, currently `{state}`")
            elif rank[state] < rank[before]:
                regressions.append(f"{axis}.{name}: `{before}` -> `{state}`")
            else:
                improvements.append(f"{axis}.{name}: `{before}` -> `{state}`")
        for name in was:
            if name not in states:
                regressions.append(f"{axis}.{name}: removed from the upstream surface")
    for line in improvements:
        print(f"unrecorded improvement: {line}")
    for line in regressions:
        print(f"REGRESSION: {line}", file=sys.stderr)
    if regressions or improvements:
        print(
            "\nrefresh with: python3 pi-rust/scripts/extension_api_coverage.py --write-baseline",
            file=sys.stderr,
        )
        return 1
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=str(REPO))
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--write-baseline", action="store_true")
    parser.add_argument("--check", action="store_true")
    parser.add_argument(
        "--unimplemented",
        action="store_true",
        help="print only the members that are `gap` or `missing`, one per line",
    )
    args = parser.parse_args()
    try:
        axes = measure(pathlib.Path(args.repo))
    except FileNotFoundError as missing:
        print(f"skipped: no upstream checkout ({missing})", file=sys.stderr)
        return 2
    if args.unimplemented:
        remaining = unimplemented(axes)
        for axis, members in remaining.items():
            for name, state in members.items():
                print(f"{state:<8} {axis}.{name}")
        print(f"{sum(len(m) for m in remaining.values())} member(s) not fully implemented")
        return 0
    if args.json:
        print(json.dumps({"axes": axes, "unimplemented": unimplemented(axes), "summary": summarise(axes)}, indent=2, sort_keys=True))
    else:
        print(render(axes))
    if args.write_baseline:
        BASELINE.write_text(
            json.dumps({a: dict(sorted(s.items())) for a, s in axes.items()}, indent=2, sort_keys=True)
            + "\n",
            encoding="utf-8",
        )
        print(f"\nwrote {BASELINE}")
        return 0
    if args.check:
        return check(BASELINE, axes)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
