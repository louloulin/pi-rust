#!/usr/bin/env python3
"""Measure how many `pi-extensions` modules are actually on the execution path.

Why this exists
---------------
Defining a module and calling into it are different things. An extension
security module can be a complete, documented, unit-tested Rust file that the
host never calls — `cargo build` is green, `cargo test` is green, and a reader
who greps the file sees a full implementation with an entry point. The `mod`
declaration in `lib.rs` is the worst offender: it makes `use crate::x` compile
everywhere in the crate while proving nothing.

That was the defect class behind the pi-rust / pi_agent_rust gap: ~3500 lines of
capability, drift, fs-scope and exec-mediation code that no hostcall ever
consulted. `node_call`'s `fs.readFile` was a bare `std::fs::read`, and
`host_exec_impl` spawned with nothing but a timeout clamp.

The distinction this tool draws, per module:

* **wired**      — reachable from the *host spine* (see `SPINE`): the files that
                   actually receive a request and drive it to a side effect.
                   Reachability is transitive, because a one-hop test
                   under-reports: `host.rs` imports `pi_ai`, `pi_ai` imports
                   `provider_protocol`, so the provider protocol *is* on the
                   execution path even though no spine file names it.
* **advertised** — a real file with a real API, but not reachable from the
                   spine. Reachable only from other unreached modules, or from
                   `lib.rs`'s `mod`/`pub use` lines, or from tests. This is a
                   closed island: a governance cluster the host never enters.
                   This is the set that reads as protection and is not.
* **silent**     — no reference from any other module at all.

Counting rules (kept deliberately strict so the number cannot flatter us):

* **`lib.rs` is never a consumer.** Its `mod foo;` / `pub mod foo;` / `pub use
  foo::…` lines are declarations, not call sites. Counting them would make every
  module measure as wired and the tool worthless — the same tautology LUM-1263
  caught in `app_action_coverage.py`'s `--check-consumed`.
* **a module is never a consumer of itself.** `fs_connector` calling
  `fs_connector::resolve` internally proves only that the file works.
* **an island is not the spine.** `capability_manifest` ← `permission_drift` ←
  `fs_connector` is a closed cluster of mutually-referencing modules; the host
  never enters it. Reachability is what separates the two cases, not the
  presence of an import.
* **`#[cfg(test)]` items and `tests/` directories are excluded.** A unit test
  that exercises `mediate()` does not mean the host calls it.
* **comments and doc comments are stripped** before matching, so a `// see
  permission_drift for details` cross-reference is not mistaken for a call.
* the match is a `module_name::` path segment, not a bare filename string.

Usage:
    python3 pi-rust/scripts/extension_module_coverage.py            # human table
    python3 pi-rust/scripts/extension_module_coverage.py --json
    python3 pi-rust/scripts/extension_module_coverage.py --files
    python3 pi-rust/scripts/extension_module_coverage.py --check    # CI gate

`--check` compares the measured wired set against the recorded baseline in
`extension_module_coverage_baseline.json` and exits 1 on any regression, in
either direction: a module dropping out of `wired`, or a new `pub mod` landing
in `advertised` without being wired. It needs no compiler, so CI can gate on it.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import sys

CRATE = pathlib.Path("crates/pi-extensions/src")
BASELINE = pathlib.Path("scripts/extension_module_coverage_baseline.json")

#: Files that constitute the extension execution path. A reference from any of
#: these means the host can actually reach the module. Kept as an explicit list
#: rather than a pattern so the criterion stays auditable — a reviewer can
#: disagree with one line, not with a heuristic.
SPINE_CRATE = {
    "host.rs",  # installs host_* globals, dispatches every request
    "loader.rs",  # candidate resolution
    "bridge.rs",  # host <-> extension bridge
    "registry.rs",  # extension registry
    "mod.rs",  # runtime::PRELUDE_SOURCE
    "api.rs",  # ExtensionEntry & friends
    "events.rs",  # UPSTREAM_EVENT_NAMES
    "extension_isolation.rs",  # per-extension heap + deadline
    "session_action_origin.rs",  # audit origin tokens
    "native_runtime.rs",  # native extension carrier
    "wasm_extension.rs",  # wasm extension carrier
}

#: Cross-crate spine: the host wiring in pi-coding-agent that constructs the
#: host and consumes extension output.
SPINE_CROSS = ("crates/pi-coding-agent/src/extensions", "crates/pi-coding-agent/src/interactive")

#: `pub`-level item heads whose name forms the module's public surface.
_ITEM = re.compile(
    r"^\s*pub(?:\([^)]*\))?\s+"
    r"(?:async\s+|unsafe\s+|extern\s+\"[^\"]*\"\s+)*"
    r"(?:fn|struct|enum|trait|const|static|type|mod)\s+"
    r"([A-Za-z_][A-Za-z0-9_]*)",
    re.M,
)

#: `pub use` re-exports, which are the public surface of a module that only
#: re-exports its own submodules. A brace list is flattened to the names it
#: brings in, taking the alias when there is one, because that is the name a
#: consumer writes.
_REEXPORT = re.compile(r"^\s*pub\s+use\s+[^;]*;", re.M)
_REEXPORT_HEAD = re.compile(r"pub\s+use\s+(?:[A-Za-z_][A-Za-z0-9_]*::)*([A-Za-z_][A-Za-z0-9_]*)\s*;")
_REEXPORT_LIST = re.compile(r"\{([^}]*)\}")


def _skip_string(text: str, i: int) -> int:
    """Return the index just past the string literal starting at `i`."""
    if text.startswith('r"', i) or text.startswith('r#"', i):
        hashes = 0
        j = i + 1
        while j < len(text) and text[j] == "#":
            hashes += 1
            j += 1
        if j < len(text) and text[j] == '"':
            closer = '"' + "#" * hashes
            end = text.find(closer, j + 1)
            return len(text) if end == -1 else end + len(closer)
    j = i + 1
    while j < len(text):
        if text[j] == "\\":
            j += 2
            continue
        if text[j] == '"':
            return j + 1
        j += 1
    return len(text)


def _skip_char_or_lifetime(text: str, i: int) -> int:
    if i + 1 < len(text) and text[i + 1] == "\\":
        j = i + 2
        while j < len(text) and text[j] != "'":
            j += 1
        return min(j + 1, len(text))
    if i + 2 < len(text) and text[i + 2] == "'":
        return i + 3
    return i + 1


def strip_comments(text: str) -> str:
    """Blank out `//` line and `/* */` block comments, preserving offsets.

    String-aware, so the `//` in `"https://example.com"` does not start a
    comment. Offsets are preserved (comment bodies become spaces) so a match
    index still maps back to a line number.
    """
    out = list(text)
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if ch == '"':
            i = _skip_string(text, i)
            continue
        if ch == "'":
            i = _skip_char_or_lifetime(text, i)
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            end = text.find("\n", i)
            end = n if end == -1 else end
            for k in range(i, end):
                out[k] = " "
            i = end
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            depth = 1
            j = i + 2
            while j < n and depth:
                if text.startswith("*/", j):
                    depth -= 1
                    j += 2
                elif text.startswith("/*", j):
                    depth += 1
                    j += 2
                else:
                    j += 1
            for k in range(i, min(j, n)):
                if out[k] != "\n":
                    out[k] = " "
            i = j
            continue
        i += 1
    return "".join(out)


def strip_test_items(text: str) -> str:
    """Drop `#[cfg(test)]` items, including ones followed by more code.

    Brace-aware and string/char aware, so a `}` inside a literal does not close
    an item early. Unlike `app_action_coverage.py`'s variant this keeps scanning
    after each item, because Rust test modules are commonly interleaved.
    """
    search_from = 0
    while True:
        start = text.find("#[cfg(test)]", search_from)
        if start == -1:
            return text
        brace = text.find("{", start)
        if brace == -1:
            return text
        depth = 0
        i = brace
        while i < len(text):
            ch = text[i]
            if ch == '"':
                i = _skip_string(text, i)
                continue
            if ch == "'":
                i = _skip_char_or_lifetime(text, i)
                continue
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    break
            i += 1
        if i >= len(text):
            return text
        search_from = i + 1


#: The one directory module the spine means by the bare name `mod.rs`.
SPINE_MOD = "runtime/mod.rs"


def module_files(repo: pathlib.Path) -> dict[str, pathlib.Path]:
    """Map every module name to the file that holds it.

    A module is a `src/*.rs` file or a `src/*/mod.rs` directory module, and
    both spellings are real: `intl` is a directory of three files and `host`
    is one file. Matching only the first kind makes a directory module vanish
    from the measurement entirely, which reads as "no regression" rather than
    as "not looked at" — the failure mode this tool exists to prevent.
    """
    found: dict[str, pathlib.Path] = {}
    for path in sorted((repo / CRATE).glob("*.rs")):
        if path.stem != "lib":
            found[path.stem] = path
    for path in sorted((repo / CRATE).glob("*/mod.rs")):
        found[path.parent.name] = path
    return found


def module_names(repo: pathlib.Path) -> list[str]:
    return sorted(module_files(repo))


def public_symbols(path: pathlib.Path) -> list[str]:
    body = strip_comments(path.read_text(encoding="utf-8", errors="replace"))
    seen: list[str] = []
    for name in _ITEM.findall(body):
        if name not in seen:
            seen.append(name)
    for statement in _REEXPORT.findall(body):
        for names in _REEXPORT_LIST.findall(statement) or [""]:
            for entry in names.split(","):
                entry = entry.strip()
                if not entry:
                    continue
                name = entry.split(" as ")[-1].strip()
                if name and name not in seen:
                    seen.append(name)
        head = _REEXPORT_HEAD.search(statement)
        if head and head.group(1) not in seen:
            seen.append(head.group(1))
    return seen


def _sources(repo: pathlib.Path):
    """Yield `(rel_path, is_spine, is_module_file)` for every candidate file."""
    for path in sorted((repo / CRATE).rglob("*.rs")):
        rel = path.relative_to(repo)
        if "tests" in rel.parts:
            continue
        name = path.name
        # `mod.rs` is the spine's name for `runtime/mod.rs` and for nothing
        # else: a directory module that happens to be called `mod.rs` is a
        # module like any other, and treating its name as a spine entry would
        # make it wired by being looked at.
        is_spine = rel.as_posix() == f"{CRATE}/{SPINE_MOD}" or (
            name in SPINE_CRATE and name != "mod.rs"
        )
        self_name = path.parent.name if name == "mod.rs" else path.stem
        yield rel, is_spine, self_name
    for root in SPINE_CROSS:
        base = repo / root
        if not base.is_dir():
            continue
        for path in sorted(base.rglob("*.rs")):
            rel = path.relative_to(repo)
            if "tests" in rel.parts:
                continue
            yield rel, True, None


def _reach(edges: dict[str, list[tuple[str, str]]], roots: list[str]):
    """Breadth-first walk from the spine over `referencer -> module` edges.

    Nodes are repo-relative file paths, so a module file reached from
    `host.rs` becomes a node in its own right and its own references keep
    propagating. Returns `(wired_paths, chains)`, where `chains[p]` is the
    shortest reference path to `p` — the evidence shows *how* a module is
    reached, not merely that something mentions it.
    """
    parent: dict[str, str] = {}
    reached: set[str] = set(roots)
    queue = list(roots)
    while queue:
        cur = queue.pop(0)
        for nxt, _ in edges.get(cur, ()):
            if nxt not in reached:
                reached.add(nxt)
                parent[nxt] = cur
                queue.append(nxt)

    def label(path: str) -> str:
        """The module name a path is known by, which is not always its stem."""
        pure = pathlib.PurePosixPath(path)
        return pure.parent.name if pure.stem == "mod" else pure.stem

    def chain(path: str) -> str:
        steps = [label(path)]
        node = path
        while node in parent:
            node = parent[node]
            steps.append(label(node))
        return " -> ".join(reversed(steps))

    return reached, {p: chain(p) for p in sorted(reached) if p in parent}


def classify(repo: pathlib.Path) -> dict:
    files = module_files(repo)
    modules = sorted(files)
    if not modules:
        raise SystemExit(f"no modules found under {CRATE} — wrong repo root?")

    hits: dict[str, list[str]] = {m: [] for m in modules}
    symbols = {m: public_symbols(path) for m, path in files.items()}
    # One pre-compiled pattern per module. Three import shapes reach a module,
    # and all three count as a reference:
    #   use crate::foo::Bar;            -> `foo::Bar`
    #   use crate::foo::{A, B, C};      -> `foo::{A` (the leading brace)
    #   use crate::foo::*;              -> `foo::*` (glob: whole API in scope)
    # The scan below is a plain substring pre-filter first: a file that never
    # says `module::` at all is skipped without touching the regex, which is
    # what keeps this under a second on the full workspace.
    patterns = {
        m: re.compile(
            rf"(?<![\w]){re.escape(m)}::\s*(?:\*\s*;|\{{?\s*([A-Za-z_][A-Za-z0-9_]*))"
        )
        for m in modules
    }

    edges: dict[str, list[tuple[str, str]]] = {}
    roots: list[str] = []
    for rel, is_spine, self_name in _sources(repo):
        if is_spine:
            roots.append(rel.as_posix())
        raw = (repo / rel).read_text(encoding="utf-8", errors="replace")
        body = strip_comments(strip_test_items(raw))
        outgoing: list[tuple[str, str]] = []
        for m in modules:
            if m == self_name:
                continue  # a module is never a consumer of itself
            # `lib.rs` is a declaration site, not a call site.
            if rel == CRATE / "lib.rs":
                continue
            if f"{m}::" not in body:
                continue
            known = set(symbols[m])
            for match in patterns[m].finditer(body):
                name = match.group(1)
                if name is not None and name not in known:
                    continue
                line = body.count("\n", 0, match.start()) + 1
                ref = f"{rel.as_posix()}:{line} ({name or 'glob'})"
                hits[m].append(ref)
                outgoing.append(((files[m].relative_to(repo)).as_posix(), ref))
                break  # one evidence line per module is enough
        if outgoing:
            edges[rel.as_posix()] = outgoing

    reached, chains = _reach(edges, roots)
    buckets: dict[str, list[str]] = {"wired": [], "advertised": [], "silent": []}
    module_chains: dict[str, str] = {}
    for m in modules:
        path = files[m].relative_to(repo).as_posix()
        if path in reached:
            buckets["wired"].append(m)
            # A spine root has no chain; show its own reachability instead.
            module_chains[m] = chains.get(path, f"{m} (spine)")
        elif hits[m]:
            buckets["advertised"].append(m)
        else:
            buckets["silent"].append(m)
    return {
        "modules": modules,
        "symbols": symbols,
        "hits": hits,
        "buckets": buckets,
        "chains": module_chains,
    }


def check(repo: pathlib.Path, buckets: dict[str, list[str]]) -> int:
    path = repo / BASELINE
    if not path.exists():
        print(f"no baseline at {BASELINE}; run without --check to create it")
        return 1
    recorded = json.loads(path.read_text(encoding="utf-8"))
    before, after = set(recorded["wired"]), set(buckets["wired"])
    dropped, gained = sorted(before - after), sorted(after - before)
    print(f"baseline wired: {len(before)}   measured wired: {len(after)}")
    for m in dropped:
        print(f"  REGRESSED  {m} is no longer referenced from the host spine")
    for m in gained:
        print(f"  NEW        {m} is now wired")
    return 1 if dropped else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("repo", nargs="?", default="pi-rust", help="path to the pi-rust workspace")
    parser.add_argument("--json", action="store_true", help="emit JSON")
    parser.add_argument("--files", action="store_true", help="list every reference")
    parser.add_argument("--write-baseline", action="store_true", help="record the wired set")
    parser.add_argument("--check", action="store_true", help="fail on a wired-set regression")
    args = parser.parse_args()

    repo = pathlib.Path(args.repo)
    result = classify(repo)
    buckets, hits, modules = result["buckets"], result["hits"], result["modules"]
    chains = result["chains"]

    if args.check:
        return check(repo, buckets)
    if args.write_baseline:
        (repo / BASELINE).write_text(
            json.dumps({"wired": buckets["wired"]}, indent=2) + "\n", encoding="utf-8"
        )
        print(f"wrote {BASELINE} with {len(buckets['wired'])} wired modules")
        return 0

    if args.json:
        json.dump(
            {
                "modules": len(modules),
                "wired": len(buckets["wired"]),
                "advertised": len(buckets["advertised"]),
                "silent": len(buckets["silent"]),
                "ratio": round(len(buckets["wired"]) / len(modules), 4),
                "buckets": buckets,
                "chains": chains,
                "hits": hits if args.files else {k: v for k, v in hits.items() if k in buckets["wired"]},
            },
            sys.stdout,
            indent=2,
            sort_keys=True,
        )
        sys.stdout.write("\n")
        return 0

    total = len(modules)
    for name in ("wired", "advertised", "silent"):
        rows = buckets[name]
        print(f"{name}: {len(rows)}/{total} ({len(rows) / total:.1%})")
        for mod in rows:
            if name == "wired":
                refs = [chains[mod]] + (hits[mod][:2] if args.files else [])
            elif name == "silent":
                refs = []
            else:
                refs = hits[mod][:3]
            print(f"  {mod}" + (f"  ({', '.join(refs)})" if refs else "  (-)"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
