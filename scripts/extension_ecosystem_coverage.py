#!/usr/bin/env python3
"""Measure how much of the installed pi extension corpus this host can run.

Why this exists
---------------
`docs/PLUGIN_ECOSYSTEM_LIB_MAP.md` §E carries two percentages — `node:*`
96.3% and Web globals 78.7% — and every round since has restated them by
hand. None of those rounds re-ran the measurement, and the reason is the
same each time: **the measurement was never written down as code.** The
definition lived in the head of whoever ran it, so the only honest thing
to do with a stale number was to label it stale. That is what §4 of the
architecture document did for four rounds.

This tool is that definition, in code, with the two properties the
hand-counts could not have:

* **the covered sets are read out of the repository, not typed here.** A
  `node:` specifier counts as covered only if
  `src/runtime/builtins/*.rs` registers it; a global counts as covered
  only if `tests/host_globals.rs` lists it under `LANDED`. Move a name in
  that test and this number moves with it — the two cannot drift, because
  one reads the other.
* **the rule is a regex you can read.** A bare-identifier match with
  `.`/`$`/word boundaries is a different measurement than "does this file
  mention WebSocket", and which one you used changes the answer by 2x.

Five axes, and each one answers a question the other four cannot:

* **`node:` specifier** — corpus string literals against the Rust
  registry. Extensions import these by name, so a miss is a hard load
  error, not a degraded feature.
* **`node:` bare alias** — `require("fs")` against the same registry. The
  aliases are already registered, so this axis is the check that the
  registry's alias list keeps matching what the ecosystem actually writes.
* **web globals** — corpus bare-identifier references against **node's
  own `globalThis`**, recorded by `ecosystem_globals_probe.cjs` in module
  scope (135 names) and crossed with the host's, which
  `cargo run --example host_globals` reports. This is the axis §E2
  described and never wrote down. It is deliberately *not* built from
  `tests/host_globals.rs`'s 62-name list: that list is biased towards
  names already attempted, and scoring against it reports 95.7% while
  the real gap is 32 names.
* **`node:` member** — the same corpus, but scored at the granularity an
  extension actually fails at: `import { watch } from "node:fs"` and
  `fs.watchFile` reach a *member*, and a member this host does not publish
  is an `undefined` at the call site. This axis is the one that was
  missing, and its absence is why twenty-nine rounds of member work moved
  no number at all: the specifier axis counts the string `"node:fs"`, which
  has read 96.4% for rounds in which `fs.watch` did not exist. The covered
  set is each module's own `EXPORTS` list, read from the same
  `VirtualModule` literals the specifier axis reads, and the population is
  node's own member surface recorded by `ecosystem_members_probe.mjs`. Its
  first run put `fs.openSync` / `fs.closeSync` at the top of the gap list —
  the real-descriptor half of `node:fs`, which `docs/NODE_BUILTINS.md`
  recorded as "not yet native" and no axis had ever counted.
* **plan list** — the same corpus references, but scored only against
  the names `tests/host_globals.rs` tracks (`LANDED` + `PENDING`). It is
  printed for continuity with the plan's own accounting and should be read
  as "how much of the work already scoped is done", not as compatibility.
  Names node does not have (`NOT_IN_NODE`: `gc`, `reportError`) are
  excluded from this population, because scoring them as owed work
  inflates the denominator with a fix that would create a divergence.

One caveat, recorded so nobody mistakes these for the old numbers: the
historic hand-counts (41 specifiers / 3,067 import points; 4,839 global
references) were taken with a definition that was never written down, and
the `node:` figure differs because this tool excludes nested
`node_modules` and counts string literals rather than import statements.
The percentages are **not** comparable to 96.3% / 78.7%. What is
comparable is every number this tool prints from today on.

Refreshing the snapshots this tool reads (all recorded from a real run,
none hand-edited):

    node scripts/ecosystem_globals_probe.cjs > scripts/node_globals_v24.json
    cargo run -p pi-extensions --offline --example host_globals \
        > scripts/host_globals_snapshot.json
    python3 pi-rust/scripts/extension_ecosystem_coverage.py --write-baseline

The `node:` member snapshot is recorded, not hand-edited:

    grep -ho 'specifier: "[^"]*"' crates/pi-extensions/src/runtime/builtins/*.rs \
        | sed 's/specifier: //' | tr -d '"' | sort \
        | xargs node scripts/ecosystem_members_probe.mjs \
        > scripts/node_module_members_v24.json

Usage:
    python3 pi-rust/scripts/extension_ecosystem_coverage.py
    python3 pi-rust/scripts/extension_ecosystem_coverage.py --json
    python3 pi-rust/scripts/extension_ecosystem_coverage.py --corpus /some/node_modules
    python3 pi-rust/scripts/extension_ecosystem_coverage.py --check    # CI gate

The headline `combined` axis adds the `node:` specifier, `node:` member and
Web-global references together. The bare alias is excluded; the member axis
is included, which is why the headline reads lower than it did before the
member axis existed. That drop is the measurement correcting itself, not a
regression: the same corpus and the same host, scored against a surface
that had never been counted.

`--check` compares against `extension_ecosystem_coverage_baseline.json`
and fails in *both* directions: coverage dropping is a regression, and
coverage rising without the baseline being refreshed is an unrecorded
improvement, which is the failure mode this whole file exists to prevent.
It needs the corpus and the three JSON snapshots but **no compiler** — the
`node:` registry is parsed as text, and both node's member surface and the
host's global inventory are recorded snapshots, so a CI runner does not have
to build the crate or run node to gate on it.
"""

from __future__ import annotations

from collections import Counter
import argparse
import json
import pathlib
import re
import sys

REPO = pathlib.Path(__file__).resolve().parent.parent
BASELINE = REPO / "scripts" / "extension_ecosystem_coverage_baseline.json"
BUILTINS = REPO / "crates" / "pi-extensions" / "src" / "runtime" / "builtins"
GLOBALS_TEST = REPO / "crates" / "pi-extensions" / "tests" / "host_globals.rs"
NODE_GLOBALS = REPO / "scripts" / "node_globals_v24.json"
HOST_GLOBALS = REPO / "scripts" / "host_globals_snapshot.json"
NODE_MEMBERS = REPO / "scripts" / "node_module_members_v24.json"
DEFAULT_CORPUS = pathlib.Path.home() / ".pi" / "agent" / "npm" / "node_modules"

# Source files the corpus is read from. `.d.ts` is excluded: it is a
# declaration surface, and a name that only appears in a type position is
# not something an extension calls at run time.
SOURCE_SUFFIXES = (".js", ".mjs", ".cjs", ".ts", ".mts", ".cts")
# Skipped only when they appear *below* the corpus root — the root itself
# is a `node_modules`, so a naive "is any part in SKIP_DIRS" test skips
# the whole tree and reports 0% for the most flattering possible reason.
SKIP_DIRS = {".git", "__pycache__"}

# A `node:` specifier as it appears in a string literal, and a bare
# builtin alias (`require("fs")`) which the registry also answers.
NODE_SPECIFIER = re.compile(r"""['"]((?:node:)?[a-z0-9_]+(?:/[a-z0-9_]+)*)['"]""")


def _strip_comments(text: str) -> str:
    """Blank out `//` and `/* */`, keeping string literals intact.

    Two things make this less trivial than a regex, and both are load
    bearing rather than defensive:

    * A string literal is consumed whole, so the `//` inside
      `"https://example.com"` never starts a comment. Scanning for `//`
      first would delete the tail of every URL in the corpus.
    * String *content* is preserved, because the `node:` axis matches
      specifiers that live inside quotes. An earlier version blanked
      literals along with comments and reported `node:` coverage as 0% —
      a plausible-looking number that measured nothing.
    """
    out = []
    i = 0
    n = len(text)
    while i < n:
        c = text[i]
        if c == "/" and i + 1 < n and text[i + 1] == "/":
            j = text.find("\n", i)
            i = n if j < 0 else j
        elif c == "/" and i + 1 < n and text[i + 1] == "*":
            j = text.find("*/", i + 2)
            i = n if j < 0 else j + 2
        elif c in "\"'`":
            j = i + 1
            while j < n:
                if text[j] == "\\":
                    j += 2
                    continue
                if text[j] == c:
                    j += 1
                    break
                j += 1
            out.append(text[i:j])
            i = j
        else:
            out.append(c)
            i += 1
    return "".join(out)


# One `VirtualModule { … }` literal, with its braces. The struct has no
# nested braces, so a non-greedy match to the closing `};` is the whole
# grammar; the two name lists it contains are then read out of the body.
MODULE_BLOCK = re.compile(r"VirtualModule\s*\{(.*?)\n\};", re.DOTALL)
# A `&[&str]` export list, captured whole so the names inside can be read.
NAME_LIST = re.compile(r'const\s+([A-Z_][A-Z0-9_]*)\s*:\s*&\[&str\]\s*=\s*&\[(.*?)\];', re.DOTALL)


def registered_modules() -> dict[str, dict[str, object]]:
    """Every `VirtualModule` the Rust registry publishes, keyed by specifier.

    This is the one place the repository's `node:` registry is parsed. The
    specifier axis needs the specifier strings, the alias axis needs the
    alias lists, and the member axis needs the `EXPORTS` name lists — so
    they all read this, and a module added to `builtins/` cannot appear in
    one axis and be missing from another. A second parser for the same
    struct is a second definition of "what this host registers", which is
    the exact class of drift this file exists to prevent.

    Each value is `{"aliases": [...], "members": {...}}`, where `members`
    maps the `EXPORTS` constant's name to the names in it. The constant
    name is kept because two modules in one file legitimately publish
    different lists (`fs::EXPORTS` and `fs::PROMISES_EXPORTS`).
    """
    modules: dict[str, dict[str, object]] = {}
    for path in sorted(BUILTINS.glob("*.rs")):
        if path.name == "mod.rs":
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        lists = {
            const: set(re.findall(r'"([^"]+)"', body))
            for const, body in NAME_LIST.findall(text)
        }
        for body in MODULE_BLOCK.findall(text):
            specifier = re.search(r'specifier:\s*"([^"]+)"', body)
            exports = re.search(r"exports:\s*([A-Z_][A-Z0-9_]*)", body)
            if not specifier or not exports:
                continue
            members = lists.get(exports.group(1))
            if members is None:
                raise SystemExit(
                    f"{path.name}: module {specifier.group(1)} names an export list "
                    f"{exports.group(1)} that this file does not define — the member axis "
                    f"would silently under-count it"
                )
            alias_group = re.search(r"aliases:\s*&\[([^\]]*)\]", body)
            aliases = re.findall(r'"([^"]+)"', alias_group.group(1)) if alias_group else []
            modules[specifier.group(1)] = {"aliases": aliases, "members": members}
    return modules


def registered_specifiers(modules: dict[str, dict[str, object]]) -> tuple[set[str], set[str]]:
    """The `node:` specifiers and bare aliases the Rust registry answers."""
    aliases: set[str] = set()
    for entry in modules.values():
        aliases.update(entry["aliases"])  # type: ignore[arg-type]
    return set(modules), aliases


# --- corpus-side member references -----------------------------------------
#
# A member is reached in the corpus four ways, and all four have to be
# counted or the axis reports a gap that no extension hits. Each pattern is
# anchored on the *import that introduced the name*, not on a bare
# identifier, because `readFile` alone cannot be attributed to a module:
# `chalk.readFile` is not `fs.readFile`.
IMPORT_NAMED = re.compile(
    r"""(?<![\w$])import\s+(?:type\s+)?\{([^}]*)\}\s*from\s*(['"])([^'"]+)\2""")
IMPORT_STAR = re.compile(
    r"""(?<![\w$])import\s+(?:type\s+)?\*\s*as\s+([A-Za-z_$][\w$]*)\s+from\s*(['"])([^'"]+)\2""")
# `import fs from "node:fs"` is a *default* import, and for a CJS builtin
# node's default export is the whole module object, so the binding is a
# namespace. Reading it as one is what keeps `import fs from "node:fs"; fs.watch()`
# out of the missing list.
IMPORT_DEFAULT = re.compile(
    r"""(?<![\w$])import\s+([A-Za-z_$][\w$]*)\s*(?:,\s*(?:\*\s*as\s+([A-Za-z_$][\w$]*)\s*)?)?from\s*(['"])([^'"]+)\3""")
REQUIRE_NAMESPACE = re.compile(
    r"""(?<![\w$])(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=\s*require\(\s*(['"])([^'"]+)\2\s*\)""")
REQUIRE_NAMED = re.compile(
    r"""(?<![\w$])(?:const|let|var)\s*\{([^}]*)\}\s*=\s*require\(\s*(['"])([^'"]+)\2\s*\)""")
# `require("fs").watch` — no binding at all.
REQUIRE_INLINE = re.compile(
    r"""(?<![\w$])require\(\s*(['"])([^'"]+)\1\s*\)\s*\.\s*([A-Za-z_$][\w$]*)""")
# `const { watch } = fs;` — destructuring a namespace binding the import
# already introduced. This is the single most common way the corpus spells
# a `node:fs` member, and a pattern set that misses it would score the
# member axis on a fraction of the references it claims to measure.
DESTRUCTURE_BINDING = re.compile(
    r"""(?<![\w$])(?:const|let|var)\s*\{([^}]*)\}\s*=\s*([A-Za-z_$][\w$]*)\s*[;\n]""")


def _named_members(clause: str) -> list[str]:
    """`{ watch, type Stats, readFile as rf }` -> `["watch", "Stats", "readFile"]`.

    The `as` half is dropped because it renames the *local* binding; the
    member being reached is still the exported name. A `type` specifier is
    dropped because it is erased before run time, and this axis counts calls.
    """
    out = []
    for item in clause.split(","):
        name = item.strip()
        if not name:
            continue
        if name.startswith("type "):
            continue
        out.append(name.split(" as ")[0].strip())
    return out


def member_references(
    text: str,
    lookup: dict[str, str],
    node_members: dict[str, set[str]],
) -> tuple[Counter, Counter]:
    """Count `(specifier, member)` calls, split by whether node publishes them.

    `lookup` maps every string an extension may write — `node:fs` and the
    bare `fs` — to the canonical specifier. A member node does not publish
    lands in the second counter instead of the first, because a name this
    host lacks is a gap whichever spec defines it, and a name node lacks is
    not a gap at all — scoring it would invent work.
    """
    counts: Counter = Counter()
    unknown: Counter = Counter()
    namespaces: dict[str, set[str]] = {}

    def note(specifier: str, member: str) -> None:
        members = node_members.get(specifier)
        if members is None:
            return
        if member in members:
            counts[(specifier, member)] += 1
        else:
            unknown[(specifier, member)] += 1

    def bind(local: str, raw: str) -> str | None:
        specifier = lookup.get(raw)
        if specifier is not None:
            namespaces.setdefault(specifier, set()).add(local)
        return specifier

    for clause, _, raw in IMPORT_NAMED.findall(text):
        specifier = lookup.get(raw)
        if specifier:
            for member in _named_members(clause):
                note(specifier, member)
    for clause, _, raw in REQUIRE_NAMED.findall(text):
        specifier = lookup.get(raw)
        if specifier:
            for member in _named_members(clause):
                note(specifier, member)
    for local, _, raw in IMPORT_STAR.findall(text):
        bind(local, raw)
    for local, _, _, raw in IMPORT_DEFAULT.findall(text):
        bind(local, raw)
    for local, _, raw in REQUIRE_NAMESPACE.findall(text):
        bind(local, raw)
    for _, raw, member in REQUIRE_INLINE.findall(text):
        specifier = lookup.get(raw)
        if specifier:
            note(specifier, member)

    # One alternation over every namespace binding the file introduced,
    # so qualified access is a single pass per file rather than one per
    # specifier. Built after the import scan on purpose: a binding only
    # counts if this file is the one that imported it.
    if namespaces:
        pairs = [(spec, local) for spec, locals_ in namespaces.items() for local in locals_]
        by_local: dict[str, set[str]] = {}
        for specifier, local in pairs:
            by_local.setdefault(local, set()).add(specifier)
        alt = "|".join(re.escape(local) for local in sorted(by_local, key=len, reverse=True))
        qualified = re.compile(rf"(?<![\w$.])({alt})\s*\.\s*([A-Za-z_$][\w$]*)")
        for clause, local in DESTRUCTURE_BINDING.findall(text):
            for specifier in by_local.get(local, ()):
                for member in _named_members(clause):
                    note(specifier, member)
        for local, member in qualified.findall(text):
            for specifier in by_local.get(local, ()):
                note(specifier, member)

    return counts, unknown


def tracked_globals() -> tuple[list[str], set[str]]:
    """The global names `tests/host_globals.rs` tracks, and the landed ones.

    The test is the single source of truth for "does this host have the
    name", and the corpus question — "does anything actually use it" —
    has exactly the same population, so both halves come from one list.
    """
    text = GLOBALS_TEST.read_text(encoding="utf-8", errors="replace")
    landed_text = text.split("const LANDED", 1)[1].split("\n];", 1)[0]
    pending_text = text.split("const PENDING", 1)[1].split("\n];", 1)[0]
    landed = re.findall(r'"([^"]+)"', landed_text)
    pending = [m for m, _ in re.findall(r'\(\s*"([^"]+)"\s*,\s*"([^"]*)"', pending_text)]
    return landed + pending, set(landed)


def corpus_files(corpus: pathlib.Path) -> list[pathlib.Path]:
    files: list[pathlib.Path] = []
    for path in corpus.rglob("*"):
        if not path.is_file() or path.suffix not in SOURCE_SUFFIXES:
            continue
        if path.name.endswith(".d.ts"):
            continue
        relative = path.relative_to(corpus).parts
        if any(part in SKIP_DIRS for part in relative):
            continue
        # A nested `node_modules` is a second copy of the same ecosystem;
        # counting both would weight whichever package vendored the most.
        if "node_modules" in relative:
            continue
        files.append(path)
    return files


def identifier_pattern(names: list[str]) -> re.Pattern[str]:
    """One alternation over every candidate name, in a single pass.

    The lookbehind rejects `obj.File` and `$File`; the lookahead rejects
    `Files`. This is the rule the whole Web-global axis rests on, so it is
    written once, here, instead of being re-typed per round — the historic
    hand-count was somewhere between this rule and "the file mentions
    WebSocket", and the two differ by 2x.
    """
    alt = "|".join(sorted((re.escape(n) for n in names), key=len, reverse=True))
    return re.compile(rf"(?<![\w.$])({alt})(?![\w$])")


def load_json_list(path: pathlib.Path, what: str) -> list[str] | None:
    """A recorded flat list of names, or a message saying how to make it."""
    if not path.exists():
        print(f"warning: {what} snapshot missing at {path}", file=sys.stderr)
        print("  cargo run -p pi-extensions --offline --example host_globals"
              " > scripts/host_globals_snapshot.json", file=sys.stderr)
        return None
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        print(f"warning: {what} snapshot is not valid JSON: {exc}", file=sys.stderr)
        return None
    return data if isinstance(data, list) and all(isinstance(x, str) for x in data) else None


def load_globals_snapshot(path: pathlib.Path) -> tuple[list[str], list[str]] | None:
    """`ecosystem_globals_probe.cjs` output: (node names, ecmascript names)."""
    if not path.exists():
        print(f"warning: globals snapshot missing at {path}", file=sys.stderr)
        print("  node scripts/ecosystem_globals_probe.cjs > scripts/node_globals_v24.json",
              file=sys.stderr)
        return None
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        print(f"warning: globals snapshot is not valid JSON: {exc}", file=sys.stderr)
        return None
    node_names, ecmascript = data.get("node"), data.get("ecmascript")
    if not isinstance(node_names, list) or not isinstance(ecmascript, list):
        print('warning: globals snapshot needs {"node": [...], "ecmascript": [...]}',
              file=sys.stderr)
        return None
    return node_names, ecmascript


def load_members_snapshot(path: pathlib.Path) -> dict[str, set[str]] | None:
    """`ecosystem_members_probe.mjs` output: specifier -> node's member names.

    A specifier recorded as `null` is a host-owned virtual module (`typebox`),
    not a node surface, and is left out: this axis measures what node
    publishes, and there is no node baseline for a module node has never heard
    of.
    """
    if not path.exists():
        print(f"warning: node members snapshot missing at {path}", file=sys.stderr)
        print("  grep -ho 'specifier: \"[^\"]*\"' crates/pi-extensions/src/runtime/builtins/*.rs"
              " | sed 's/specifier: //' | tr -d '\"'", file=sys.stderr)
        print("  node scripts/ecosystem_members_probe.mjs <those> > "
              "scripts/node_module_members_v24.json", file=sys.stderr)
        return None
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        print(f"warning: node members snapshot is not valid JSON: {exc}", file=sys.stderr)
        return None
    if not isinstance(data, dict) or not all(
        v is None or (isinstance(v, list) and all(isinstance(x, str) for x in v))
        for v in data.values()
    ):
        print('warning: node members snapshot needs {"node:fs": ["readFile", …]}',
              file=sys.stderr)
        return None
    return {k: set(v) for k, v in data.items() if v is not None}


def measure(corpus: pathlib.Path) -> dict:
    modules = registered_modules()
    specifiers, aliases = registered_specifiers(modules)
    plan_names, landed = tracked_globals()
    snapshot = load_globals_snapshot(NODE_GLOBALS)
    node_names, ecmascript_names = snapshot if snapshot else (None, None)
    host_names = load_json_list(HOST_GLOBALS, "host globalThis")
    node_members = load_members_snapshot(NODE_MEMBERS)

    # The candidate population is node's own globalThis, because that is
    # the surface an extension can be written against. A name node does
    # not have is not a compatibility gap, however often the corpus spells
    # it. The plan's tracked names are folded in so a gap the plan knows
    # about but node happens not to expose still gets measured.
    candidates = sorted(set(node_names or []) | set(plan_names))
    ident = identifier_pattern(candidates)

    node_counts: dict[str, int] = {}
    bare_counts: dict[str, int] = {}
    ref_counts: dict[str, int] = {n: 0 for n in candidates}
    member_counts: Counter = Counter()
    unknown_members: Counter = Counter()
    # Every string an extension may write for a registered module: the
    # canonical specifier and its bare aliases (`node:fs` and `fs` reach
    # the same module, and the corpus writes both).
    lookup: dict[str, str] = {}
    for specifier, entry in modules.items():
        lookup[specifier] = specifier
        for alias in entry["aliases"]:  # type: ignore[union-attr]
            lookup[alias] = specifier
    scanned = 0

    for path in corpus_files(corpus):
        text = _strip_comments(path.read_text(encoding="utf-8", errors="replace"))
        scanned += 1
        for m in NODE_SPECIFIER.finditer(text):
            spec = m.group(1)
            if spec.startswith("node:"):
                node_counts[spec] = node_counts.get(spec, 0) + 1
            elif spec in aliases:
                bare_counts[spec] = bare_counts.get(spec, 0) + 1
        for m in ident.finditer(text):
            ref_counts[m.group(1)] += 1
        if node_members:
            counted, unknown = member_references(text, lookup, node_members)
            member_counts.update(counted)
            unknown_members.update(unknown)

    def pct(hit: int, total: int) -> float:
        return round(100.0 * hit / total, 1) if total else 0.0

    def axis(hit: int, total: int, **extra) -> dict:
        out = {"total": total, "covered": hit, "pct": pct(hit, total)}
        out.update(extra)
        return out

    node_total = sum(node_counts.values())
    node_hit = sum(v for k, v in node_counts.items() if k in specifiers)
    bare_total = sum(bare_counts.values())
    bare_hit = sum(v for k, v in bare_counts.items() if f"node:{k}" in specifiers)

    measured = {"scanned_files": scanned}

    measured["node_specifier"] = axis(
        node_hit, node_total,
        missing={k: v for k, v in sorted(node_counts.items(), key=lambda kv: -kv[1])
                 if k not in specifiers},
    )
    measured["node_bare_alias"] = axis(bare_hit, bare_total)

    if host_names is None or node_names is None:
        measured["web_globals"] = axis(0, 0, missing={}, measured=False)
    else:
        present = set(host_names)
        absent = sorted(n for n in node_names if n not in present)

        # Two different questions, two different populations, and
        # conflating them is how the old number got to 99.3%:
        #
        # * *the gap list* spans every name node has. A name the host
        #   lacks is a gap whichever spec defines it — `WebAssembly` lands
        #   in node's bare realm, so the vm split files it under
        #   "language", and it is still a name an extension can call.
        # * *the ratio* counts only platform names, i.e. node's globals
        #   minus the ECMAScript intrinsics. `Array`, `JSON` and
        #   `parseInt` are 143k of the corpus's identifier hits and are
        #   never at risk; scoring against them reports 99.3% and means
        #   nothing.
        platform = [n for n in candidates if n not in set(ecmascript_names or [])]
        glob_total = sum(ref_counts[n] for n in platform)
        glob_hit = sum(ref_counts[n] for n in platform if n in present)

        measured["web_globals"] = axis(
            glob_hit, glob_total,
            missing={k: v for k, v in sorted(ref_counts.items(), key=lambda kv: -kv[1])
                     if k not in present and v},
            absent_from_host=absent,
            # Corpus weight for the names the host lacks, so the gap list
            # is ordered by what fixing it would actually unblock. A name
            # with zero references is still a gap and is still listed, but
            # it should not read as urgent.
            absent_refs={n: ref_counts.get(n, 0) for n in absent},
            platform_names=len(platform),
        )

    plan_set = set(plan_names)
    plan_total = sum(v for n, v in ref_counts.items() if n in plan_set)
    plan_hit = sum(v for n, v in ref_counts.items() if n in landed)
    measured["plan_list"] = axis(
        plan_hit, plan_total,
        tracked=len(plan_set),
        missing={k: v for k, v in sorted(ref_counts.items(), key=lambda kv: -kv[1])
                 if k in plan_set and k not in landed and v},
    )

    if not node_members:
        measured["node_member"] = axis(0, 0, missing={}, measured=False)
    else:
        # One member, one verdict: this host publishes the name, or the
        # extension gets `undefined` at the call site. The specifier axis
        # cannot see that — it counts the string `"node:fs"`, which has
        # been covered at 96.4% for rounds in which `fs.watch` did not
        # exist — so this is the axis that moves when a member lands.
        #
        # The population is the *members the corpus calls*, intersected
        # with the members node publishes. A member this host lacks is a
        # gap; a member node lacks is not, and lands in `not_in_node` so a
        # stale name in the corpus is visible without being scored as work.
        member_total = sum(member_counts.values())
        member_hit = 0
        per_module: dict[str, dict[str, int]] = {}
        missing_members: dict[str, int] = {}
        for (specifier, member), refs in member_counts.items():
            bucket = per_module.setdefault(specifier, {"covered": 0, "total": 0})
            bucket["total"] += refs
            if member in modules[specifier]["members"]:  # type: ignore[operator]
                bucket["covered"] += refs
                member_hit += refs
            else:
                missing_members[f"{specifier}.{member}"] = refs
        measured["node_member"] = axis(
            member_hit, member_total,
            missing=dict(sorted(missing_members.items(), key=lambda kv: -kv[1])),
            by_module={
                spec: {"covered": b["covered"], "total": b["total"],
                       "pct": pct(b["covered"], b["total"])}
                for spec, b in sorted(per_module.items())
            },
            not_in_node=dict(sorted(unknown_members.items(), key=lambda kv: -kv[1])[:20]),
        )

    # The bare-alias axis is deliberately *not* in the headline. It is a
    # registry-hygiene check over `require("fs")` and friends, it is
    # expected to be 100%, and at ~24k references it would drag any sum it
    # joined to 99.6% and hide the two axes that can actually fail. The
    # headline is therefore the two that measure compatibility.
    combined_total = node_total + (glob_total if host_names else 0)
    combined_hit = node_hit + (glob_hit if host_names else 0)
    if node_members:
        combined_total += sum(member_counts.values())
        combined_hit += measured["node_member"]["covered"]
    measured["combined"] = axis(combined_hit, combined_total)
    return measured


def render(m: dict) -> str:
    ns, nb = m["node_specifier"], m["node_bare_alias"]
    wg, pl, cb = m["web_globals"], m["plan_list"], m["combined"]
    nm = m["node_member"]
    out = [f"corpus  {m['scanned_files']} source files", ""]
    out.append(f"  node: specifier   {ns['covered']:>6} / {ns['total']:<6} {ns['pct']:>5}%"
               f"   {len(ns['missing'])} specifier(s) uncovered")
    out.append(f"  node: bare alias  {nb['covered']:>6} / {nb['total']:<6} {nb['pct']:>5}%"
               f"   require(\"fs\") and friends")
    if wg.get("measured") is False:
        out.append("  web globals            - / -          ?%   snapshot missing;"
                   " see --write-baseline notes")
    else:
        out.append(f"  web globals       {wg['covered']:>6} / {wg['total']:<6} {wg['pct']:>5}%"
                   f"   {len(wg.get('absent_from_host', []))} node global(s) absent from the host")
    if nm.get("measured") is False:
        out.append("  node: member              - / -          ?%   snapshot missing;"
                   " see ecosystem_members_probe.mjs")
    else:
        out.append(f"  node: member        {nm['covered']:>6} / {nm['total']:<6} {nm['pct']:>5}%"
                   f"   {len(nm['missing'])} member(s) the host does not publish")
    out.append(f"  plan list ({pl['tracked']:<2})    {pl['covered']:>6} / {pl['total']:<6} {pl['pct']:>5}%"
               f"   how much of the *scoped* work is done")
    out.append(f"  combined          {cb['covered']:>6} / {cb['total']:<6} {cb['pct']:>5}%"
               f"   node: specifier + web globals (bare alias excluded, see --help)")

    refs = wg.get("absent_refs", {})
    out += ["", "  node has, host does not  (refs = corpus references)"]
    ranked = sorted(wg.get("absent_from_host", []), key=lambda n: -refs.get(n, 0))
    for k in ranked[:24]:
        out.append(f"    {refs.get(k, 0):>5}  {k}")
    if len(ranked) > 24:
        out.append(f"    … and {len(ranked) - 24} more with fewer references")

    if nm.get("measured") is not False:
        out += ["", "  node: members the host does not publish (by references)"]
        for k, v in list(nm["missing"].items())[:20]:
            out.append(f"    {v:>5}  {k}")
        worst = sorted(nm["by_module"].items(), key=lambda kv: kv[1]["pct"])[:6]
        out += ["", "  worst-covered modules (member axis)"]
        for spec, b in worst:
            out.append(f"    {b['pct']:>5.1f}%  {spec}  {b['covered']}/{b['total']}")

    out += ["", "  uncovered node: specifiers (by references)"]
    for k, v in list(ns["missing"].items())[:20]:
        out.append(f"    {v:>5}  {k}")
    out += ["", "  uncovered web globals (by corpus references)"]
    for k, v in list(wg.get("missing", {}).items())[:20]:
        out.append(f"    {v:>5}  {k}")
    return "\n".join(out)


def check(m: dict) -> int:
    if not BASELINE.exists():
        print(f"no baseline at {BASELINE}", file=sys.stderr)
        return 1
    base = json.loads(BASELINE.read_text(encoding="utf-8"))
    problems = []
    for axis_name in ("node_specifier", "node_bare_alias", "node_member",
                      "web_globals", "plan_list", "combined"):
        want = base["axes"].get(axis_name)
        got = m[axis_name]
        if want is None or got.get("measured") is False:
            continue
        if got["pct"] < want["pct"]:
            problems.append(f"{axis_name}: coverage dropped {want['pct']}% -> {got['pct']}%")
        elif got["pct"] > want["pct"]:
            problems.append(
                f"{axis_name}: coverage rose to {got['pct']}% but the baseline says "
                f"{want['pct']}% — refresh it with --write-baseline so the improvement is on record"
            )
    absent = m["web_globals"].get("absent_from_host")
    if absent is not None:
        want_absent = set(base["web_globals_absent_from_host"])
        gone = sorted(want_absent - set(absent))
        if gone:
            problems.append(
                f"web_globals_absent_from_host: {len(gone)} name(s) no longer missing "
                f"({', '.join(gone[:6])}{'…' if len(gone) > 6 else ''}) — refresh the baseline"
            )
    if m["scanned_files"] != base["scanned_files"]:
        problems.append(
            f"scanned_files: {m['scanned_files']} != baseline {base['scanned_files']}"
            f" — the corpus moved, so every ratio here is a new measurement"
        )
    for p in problems:
        print(f"FAIL {p}", file=sys.stderr)
    if problems:
        return 1
    print(f"ecosystem coverage ok — {m['combined']['pct']}% combined")
    return 0


def write_baseline(m: dict) -> int:
    payload = {
        "_note": (
            "Recorded by scripts/extension_ecosystem_coverage.py --write-baseline. "
            "Not comparable to the hand-counts in PLUGIN_ECOSYSTEM_LIB_MAP.md §E: "
            "different definition, written down for the first time here."
        ),
        "scanned_files": m["scanned_files"],
        "axes": {k: {"total": m[k]["total"], "covered": m[k]["covered"], "pct": m[k]["pct"]}
                 for k in ("node_specifier", "node_bare_alias", "node_member",
                           "web_globals", "plan_list", "combined")},
        "web_globals_absent_from_host": m["web_globals"].get("absent_from_host", []),
    }
    BASELINE.write_text(json.dumps(payload, indent=2, sort_keys=False) + "\n", encoding="utf-8")
    print(f"wrote {BASELINE}")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    ap.add_argument("--corpus", type=pathlib.Path, default=DEFAULT_CORPUS,
                    help=f"node_modules tree to scan (default {DEFAULT_CORPUS})")
    ap.add_argument("--json", action="store_true", help="machine-readable output")
    ap.add_argument("--check", action="store_true", help="CI gate against the baseline")
    ap.add_argument("--write-baseline", action="store_true",
                    help="record the current measurement as the new baseline")
    args = ap.parse_args()

    if not args.corpus.is_dir():
        print(f"corpus not found: {args.corpus}", file=sys.stderr)
        print("pass --corpus /path/to/node_modules", file=sys.stderr)
        return 2

    m = measure(args.corpus)
    if args.json:
        print(json.dumps(m, indent=2, sort_keys=True))
    else:
        print(render(m))
    if args.write_baseline:
        return write_baseline(m)
    if args.check:
        return check(m)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
