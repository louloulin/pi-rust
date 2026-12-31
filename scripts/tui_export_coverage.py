#!/usr/bin/env python3
"""How many of the TS pi-tui exports does pi-rust actually resolve?

Why this exists: `docs/PLUGIN_COMPAT.md` claimed "145 local exports, 92
aligned" and listed 53 names as unimplemented. That number was wrong in the
expensive direction — `crates/pi-tui/src/ts_compat.rs` already re-exported
most of those names, and the 92 came from a hand-written count in
`crates/pi-tui/tests/ts_contract.rs` whose assertion body had simply not been
extended as `ts_compat.rs` grew. A stale "we are 63% done" baseline is worse
than no baseline: it sends the next round of work after work that is already
done.

This script replaces that hand-maintained number with a derived one. It reads
the canonical export list from `packages/tui/src/index.ts` (the TS barrel) and
reports, per name, whether it is reachable as `pi_tui::NAME`. Three buckets:

    reachable    `lib.rs` re-exports the name, so `pi_tui::NAME` compiles
    hollow       reachable, but binds to an empty struct or a bare marker
                 trait — it compiles, so a name-only check passes, yet there
                 is no behaviour behind it
    missing      no `pi_tui::NAME` at all

Reachability is read off `lib.rs`, not off `ts_compat.rs`. `lib.rs` re-exports
from `ts_compat` by explicit name rather than by glob, so a name *defined* in
`ts_compat.rs` is not yet a `pi_tui::NAME`. That gap is exactly what
`tests/ts_contract.rs` guards at compile time, and reading the definition file
instead of the re-export would score it as done.

`hollow` is the bucket that matters here. It is why this is a script and not a
grep: `MarkdownTheme`, `EditorTheme`, `SettingsListTheme`,
`LoaderIndicatorOptions` and `RenderLatexOptions` are all empty structs whose
TS counterparts are interfaces with real members, so any count based on "does
the name resolve" scores them as finished work.

Known limitations, stated rather than hidden:
  - `lib.rs` is parsed textually, so a name exported through a macro reads as
    missing. This under-reports alignment; it never invents it.
  - `hollow` is detected as "brace body is empty", which also fires on a unit
    struct that has no fields but does have `impl` blocks. Every hollow hit is
    printed so a reader can check by hand.

Usage:
    python pi-rust/scripts/tui_export_coverage.py pi-rust
    python pi-rust/scripts/tui_export_coverage.py pi-rust --check
    python pi-rust/scripts/tui_export_coverage.py pi-rust --emit-rust > /tmp/names.rs

Exit codes:
    0  no `missing` names (and, with --check, ts_contract.rs mentions every
       barrel name)
    1  at least one `missing` name
    2  --check found a barrel name ts_contract.rs never asserts
"""

from __future__ import annotations

import argparse
import pathlib
import re
import sys

#: `export { a, type B, c as d } from "./mod.ts";` — every export in
#: `packages/tui/src/index.ts` is this shape; there is no `export *`.
_EXPORT_RE = re.compile(
    r'export\s+(type\s+)?\{([^}]*)\}\s*from\s*"([^"]+)"',
    re.MULTILINE,
)

#: A name bound inside a `pub use ... ;` item, including the `as` alias form.
_PUB_USE_RE = re.compile(r'pub\s+use\s+[^;]+;', re.MULTILINE)

#: A Rust item declared directly (not reached through a `pub use`).
_ITEM_RE = re.compile(
    r'^\s*pub\s+(?:struct|enum|trait|type|fn|const|static)\s+([A-Za-z_][A-Za-z0-9_]*)',
    re.MULTILINE,
)

#: `pub struct X {}` / `pub trait X: Y {}` — no fields, no methods.
_HOLLOW_RE = re.compile(
    r'^\s*pub\s+(?:struct|trait|type)\s+[A-Za-z_][A-Za-z0-9_]*'
    r'(?:\s*:\s*[^={]+)?\s*\{\s*\}\s*$',
    re.MULTILINE,
)

#: Marker traits whose whole body is empty but which extend a real component
#: trait, e.g. `pub trait Loader: Component {}`. These are a deliberate
#: spelling-preserving alias for a concrete component, not a hollow shell.
_MARKER_PARENT_RE = re.compile(r'^\s*pub\s+trait\s+\w+\s*:\s*\w')

#: TS names pi-rust deliberately spells differently, mapped to the Rust name.
#: These are renames, not gaps: listing them explicitly keeps the script from
#: having to fuzzy-match, which would hide a genuine drop behind a rename.
#: `tests/ts_contract.rs` documents the same mapping on the Rust side.
RENAMES = {
    # TS's `detectCapabilities()` reads the environment and applies the `PI_*`
    # overrides. Rust splits that into the pure `detect_capabilities_with`
    # (testable, no env) plus `detect_capabilities_from_env` (the env layer),
    # so the name that matches TS's is the latter.
    "detectCapabilities": "detect_capabilities_from_env",
}

#: Files whose `pub use` lists form the `pi_tui::NAME` surface. `lib.rs` is
#: authoritative and must be listed: it re-exports from `ts_compat` by explicit
#: name, not with a glob, so a name defined in `ts_compat.rs` is NOT reachable
#: as `pi_tui::NAME` until `lib.rs` lists it. That distinction is the whole
#: reason `tests/ts_contract.rs` exists as a compile-time check.
SURFACE_FILES = ("crates/pi-tui/src/lib.rs",)

#: Where the bound items live, for classifying what an exported name is.
DEFINITION_FILES = ("crates/pi-tui/src/lib.rs", "crates/pi-tui/src/ts_compat.rs")

#: Set in `main()` once the barrel path is known; the doc emitter looks up
#: each hollow name's TS declaration through it.
TS_SRC: pathlib.Path | None = None


def strip_line_comments(text: str) -> str:
    return re.sub(r'^\s*//.*$', "", text, flags=re.MULTILINE)


def canon(name: str) -> str:
    """Case- and underscore-insensitive key for cross-language name matching."""
    return name.replace("_", "").lower()


def parse_ts_exports(index_ts: pathlib.Path) -> list[tuple[str, str]]:
    """Return `[(name, source_module)]` in barrel order."""
    text = strip_line_comments(index_ts.read_text(encoding="utf-8"))
    out: list[tuple[str, str]] = []
    for _is_type, body, module in _EXPORT_RE.findall(text):
        for raw in body.split(","):
            name = raw.strip()
            if not name:
                continue
            if name.startswith("type "):
                name = name[len("type ") :].strip()
            # `a as b` — the exported binding is `b`.
            if " as " in name:
                name = name.split(" as ", 1)[1].strip()
            out.append((name, module))
    return out


def names_bound_in(text: str) -> set[str]:
    """Names a Rust file brings into its public surface, via `pub use` or a
    direct `pub` item declaration."""
    out: set[str] = set()
    for stmt in _PUB_USE_RE.findall(text):
        for braced in re.findall(r"\{([^}]*)\}", stmt):
            for raw in braced.split(","):
                name = raw.strip()
                if not name:
                    continue
                if " as " in name:
                    name = name.split(" as ", 1)[1].strip()
                out.add(name)
        tail = stmt[stmt.rfind("}") + 1 :]
        for alias in re.findall(r"as\s+([A-Za-z_][A-Za-z0-9_]*)", tail):
            out.add(alias)
    out.update(_ITEM_RE.findall(text))
    return out


def rust_surface(root: pathlib.Path) -> tuple[set[str], set[str]]:
    """Return `(reachable, hollow)`.

    `reachable` is what `pi_tui::NAME` actually resolves to, read off
    `lib.rs`. `hollow` is the subset of those that bind to an empty struct,
    trait or type alias in the definition files.
    """
    reachable: set[str] = set()
    for rel in SURFACE_FILES:
        reachable |= names_bound_in(strip_line_comments((root / rel).read_text(encoding="utf-8")))

    hollow: set[str] = set()
    for rel in DEFINITION_FILES:
        text = strip_line_comments((root / rel).read_text(encoding="utf-8"))
        for line in _HOLLOW_RE.findall(text):
            name = re.search(r"(?:struct|trait|type)\s+([A-Za-z_][A-Za-z0-9_]*)", line)
            if not name:
                continue
            # A marker trait that names a parent trait (`Loader: Component`) is
            # a spelling-preserving alias, not a hollow shell.
            if _MARKER_PARENT_RE.match(line):
                continue
            hollow.add(name.group(1))
    return reachable, hollow & reachable


def names_in_ts_contract(root: pathlib.Path) -> set[str]:
    path = root / "crates/pi-tui/tests/ts_contract.rs"
    text = path.read_text(encoding="utf-8")
    start = text.index("const ALIGNED_NAMES")
    block = text[start : text.index("];", start)]
    return set(re.findall(r'"([A-Za-z_][A-Za-z0-9_]*)"', block))


#: `assert_aligned!(types LABEL: [A, B, C]);` / `(values …)` / `(generic …)`.
#: The names live as bare idents in the batch, not as `t::NAME`, because the
#: macro builds the `::pi_tui::$name` path itself. `generic` batches spell a
#: full path (`pi_tui::SelectListTruncatePrimaryContext<'static>`), so the
#: leading path is stripped before comparing.
_BATCH_RE = re.compile(
    r"assert_aligned!\((?:types|values|generic)\s+\w+\s*:\s*\[([^\]]*)\]\s*\)",
    re.MULTILINE,
)

#: `assert_aligned!(trait Name);` — one name per invocation.
_TRAIT_RE = re.compile(r"assert_aligned!\(trait\s+(\w+)\s*\)")

#: Paths written directly, outside any batch — a function whose `impl Trait`
#: argument makes it unnameable has to be exercised by a call, not a reference.
_PATH_RE = re.compile(r"\bpi_tui::([A-Za-z_][A-Za-z0-9_]*)")


def names_checked_in_body(root: pathlib.Path) -> set[str]:
    """Names the Rust assertions actually look up as `pi_tui::NAME`.

    `ALIGNED_NAMES` is documentation; this is the part that fails to compile
    when a name disappears. Reporting the difference between the two is the
    only way to tell "the name is missing" from "the name is there but nobody
    wired an assertion for it".
    """
    text = (root / "crates/pi-tui/tests/ts_contract.rs").read_text(encoding="utf-8")
    out: set[str] = set()
    for batch in _BATCH_RE.findall(text):
        for raw in batch.split(","):
            name = raw.strip()
            if not name:
                continue
            # `pi_tui::Foo<'static>` -> `Foo`
            name = name.rsplit("::", 1)[-1]
            out.add(name.split("<", 1)[0].strip())
    out.update(_TRAIT_RE.findall(text))
    out.update(_PATH_RE.findall(text))
    return out


#: `export interface Foo {` / `export type Foo =` — the TS declaration a
#: hollow Rust shell is supposed to be standing in for.
_TS_DECL_RE = re.compile(
    r"^export\s+(?:interface|type)\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:extends[^\{]*)?[\{=]",
    re.MULTILINE,
)

#: One member line of a TS interface: a property, an optional property, or a
#: method signature. All three start at a tab with the member name first.
_TS_MEMBER_RE = re.compile(
    r"^\t+(?:readonly\s+|static\s+)*([A-Za-z_][A-Za-z0-9_]*)\s*(?:\?|\(|:)",
    re.MULTILINE,
)


def ts_declaration(tui_src: pathlib.Path, name: str) -> tuple[str, list[str]] | None:
    """Return `(kind, members)` for the TS declaration of `name`, or None.

    `kind` is `"interface"`, `"type"` or `"unknown"`; `members` is empty for a
    `type` alias over a union, which genuinely has no members to port.
    """
    for path in sorted(tui_src.rglob("*.ts")):
        text = strip_line_comments(path.read_text(encoding="utf-8"))
        for decl in _TS_DECL_RE.finditer("\n" + text):
            if decl.group(1) != name:
                continue
            body = text[decl.end() :]
            is_type = decl.group(0).rstrip().endswith("=")
            if is_type:
                return ("type", [])
            # TS closes a top-level interface with `}` in column 0; without
            # this bound the scan runs on into every following declaration.
            end = re.search(r"^\}", body, re.MULTILINE)
            members = _TS_MEMBER_RE.findall(body[: end.start()] if end else body)
            return ("interface", members)
    return None


def emit_rust(exports: list[tuple[str, str]], hollow: set[str], native_only: list[str]) -> None:
    """Print an `ALIGNED_NAMES` body grouped by source module.

    Every name the barrel exports goes in, not just the resolvable ones: the
    list is the contract, and a name that is currently missing should fail the
    Rust test rather than quietly vanish from the list. `native_only` carries
    through the pi-rust entries the barrel has no counterpart for, so
    regenerating the list never silently drops them.
    """
    hollow_keys = {canon(n) for n in hollow}
    print("// ── generated by scripts/tui_export_coverage.py --emit-rust ──")
    print("const ALIGNED_NAMES: &[&str] = &[")
    module = None
    for name, mod in exports:
        if mod != module:
            module = mod
            print(f"    // ─── {mod} ───")
        mark = "  // hollow" if canon(name) in hollow_keys else ""
        print(f'    "{name}",{mark}')
    if native_only:
        print("    // ─── pi-rust surface with no TS counterpart ───")
        for name in sorted(native_only):
            print(f'    "{name}",')
    print("];")


DOC_PREAMBLE = """<!-- GENERATED by pi-rust/scripts/tui_export_coverage.py --emit-doc. Do not edit. -->

# Plugin Compatibility Checklist

**This file is generated.** Run:

```bash
python3 pi-rust/scripts/tui_export_coverage.py pi-rust --emit-doc > docs/PLUGIN_COMPAT.md
```

Editing it by hand is pointless: the previous hand-maintained version of this
file claimed "100% aligned" in its summary while listing 180+ names as
unimplemented below it, and cited an alignment number taken from a stale
`tui-modularization-report.md`. Every number below is derived from
`packages/tui/src/index.ts` and the Rust source at generation time.

**What each status means**

| Status | Meaning |
| --- | --- |
| OK | `pi_tui::NAME` resolves, and the Rust item has a body. |
| HOLLOW | `pi_tui::NAME` resolves to an empty struct. It compiles, so a reachability check passes, but the TS members listed are not there. |
| RENAMED | Present under a deliberately different Rust spelling. |
| MISSING | No `pi_tui::NAME` at all. |

Reachability is read from `crates/pi-tui/src/lib.rs`, not from `ts_compat.rs`:
`lib.rs` re-exports from `ts_compat` by explicit name, never by glob, so a name
*defined* in `ts_compat.rs` is not yet a `pi_tui::NAME`. That gap is what
`crates/pi-tui/tests/ts_contract.rs` pins at compile time.

A name marked HOLLOW or MISSING is a real gap, not a measurement artifact. An
empty struct that satisfies a name-only check is worse than a missing name,
because it looks finished.
"""


def emit_doc(exports, hollow, missing, renamed) -> None:
    """Print the whole `docs/PLUGIN_COMPAT.md`."""
    hollow_keys = {canon(n) for n in hollow}
    missing_keys = {canon(n) for n in missing}
    renamed_keys = {canon(n) for n in renamed}

    print(DOC_PREAMBLE)
    print("\n## Summary\n")
    print(f"- TS barrel exports: **{len(exports)}**")
    print(f"- Reachable as `pi_tui::NAME`: **{len(exports) - len(missing)}**")
    print(f"- HOLLOW (reachable, empty body): **{len(hollow)}**")
    print(f"- RENAMED: **{len(renamed)}**")
    print(f"- MISSING: **{len(missing)}**")

    by_module: dict[str, list[str]] = {}
    for name, mod in exports:
        by_module.setdefault(mod, []).append(name)

    print("\n## Exports by source module\n")
    for mod in sorted(by_module):
        names = by_module[mod]
        counts = {"OK": 0, "HOLLOW": 0, "RENAMED": 0, "MISSING": 0}
        for name in names:
            key = canon(name)
            if key in missing_keys:
                counts["MISSING"] += 1
            elif key in hollow_keys:
                counts["HOLLOW"] += 1
            elif key in renamed_keys:
                counts["RENAMED"] += 1
            else:
                counts["OK"] += 1
        summary = " ".join(f"{s} {n}" for s, n in counts.items() if n)
        print(f"### `{mod}` ({len(names)}) - {summary}\n")
        for name in names:
            key = canon(name)
            if key in missing_keys:
                print(f"- MISSING `{name}`")
            elif key in hollow_keys:
                decl = ts_declaration(TS_SRC, name)
                note = ""
                if decl and decl[1]:
                    note = " - missing: " + ", ".join(decl[1])
                elif decl and decl[0] == "type":
                    note = " - TS `type` alias, port as a real Rust type"
                print(f"- HOLLOW `{name}`{note}")
            elif key in renamed_keys:
                print(f"- RENAMED `{name}` -> `pi_tui::{RENAMES[name]}`")
            else:
                print(f"- OK `{name}`")
        print()

    print("## Reproducing\n")
    print("```bash")
    print("python3 pi-rust/scripts/tui_export_coverage.py pi-rust --check")
    print("cargo test -p pi-tui --test ts_contract")
    print("```")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("repo", help="path to the pi-rust workspace root")
    ap.add_argument(
        "--check",
        action="store_true",
        help="also fail if ts_contract.rs drifts from the TS barrel",
    )
    ap.add_argument("--emit-rust", action="store_true", help="print an ALIGNED_NAMES body")
    ap.add_argument(
        "--emit-doc",
        action="store_true",
        help="print a docs/PLUGIN_COMPAT.md body",
    )
    args = ap.parse_args()

    root = pathlib.Path(args.repo).resolve()
    index_ts = root.parent / "packages/tui/src/index.ts"
    if not index_ts.exists():
        print(f"error: TS barrel not found at {index_ts}", file=sys.stderr)
        return 2

    global TS_SRC
    TS_SRC = index_ts.parent

    exports = parse_ts_exports(index_ts)
    resolved, hollow = rust_surface(root)

    if args.emit_rust:
        barrel_keys = {canon(n) for n, _ in exports}
        native_only = [n for n in names_in_ts_contract(root) if canon(n) not in barrel_keys]
        emit_rust(exports, hollow, native_only)
        return 0

    # Rust is snake_case where TS is camelCase, so `renderLatex` in the barrel
    # binds `render_latex` in lib.rs. Compare on a case- and
    # underscore-insensitive key; the only cost is that two TS names differing
    # solely in case would collide, which the barrel never does.
    rust_by_key: dict[str, str] = {}
    for name in resolved:
        rust_by_key.setdefault(canon(name), name)

    def bound(name: str) -> str | None:
        return rust_by_key.get(canon(name)) or rust_by_key.get(canon(RENAMES.get(name, "")))

    resolved_names = [n for n, _ in exports if bound(n)]
    hollow_keys = {canon(n) for n in hollow}
    hollow_names = [n for n, _ in exports if canon(n) in hollow_keys]
    missing = [(n, m) for n, m in exports if not bound(n)]
    renamed = [n for n, _ in exports if n in RENAMES and not rust_by_key.get(canon(n))]

    if args.emit_doc:
        emit_doc(exports, hollow, [n for n, _ in missing], renamed)
        return 0

    print(f"TS barrel exports (packages/tui/src/index.ts): {len(exports)}")
    print(f"  reachable as pi_tui::NAME                  : {len(resolved_names)}")
    print(f"    of which hollow (empty body)            : {len(hollow_names)}")
    print(f"    of which deliberately renamed           : {len(renamed)}")
    print(f"  missing                                    : {len(missing)}")
    if hollow_names:
        tui_src = index_ts.parent
        print("\nhollow (the name resolves to an empty shell; these are the members behind it):")
        for name in hollow_names:
            decl = ts_declaration(tui_src, name)
            if decl is None:
                print(f"  - {name}: no TS declaration found")
                continue
            kind, members = decl
            if kind == "type":
                print(f"  - {name}: TS `type` alias (no members) — should be a real Rust type")
            elif not members:
                print(f"  - {name}: TS `interface` with no members parsed — check by hand")
            else:
                print(f"  - {name}: {len(members)} unimplemented — {', '.join(members)}")
    if renamed:
        print("\nrenamed (present, under a different Rust spelling):")
        for name in renamed:
            print(f"  - {name} -> {RENAMES[name]}")
    if missing:
        print("\nmissing, by source module:")
        by_module: dict[str, list[str]] = {}
        for name, mod in missing:
            by_module.setdefault(mod, []).append(name)
        for mod in sorted(by_module):
            print(f"  {mod}")
            for name in by_module[mod]:
                print(f"    - {name}")

    drift = False
    if args.check:
        # Compare canonically: the contract records some names in their Rust
        # spelling (`isViewportTui` for the barrel's `isViewportTUI`).
        contract = names_in_ts_contract(root)
        contract_keys = {canon(n) for n in contract}
        barrel_keys = {canon(n) for n, _ in exports}
        unasserted = sorted(
            {n for n, _ in exports if canon(n) not in contract_keys}
        )
        # `ALIGNED_NAMES` is a deliberate union: every barrel name, plus
        # pi-rust's own surface (App, MessageView, HistoryStore, …) that has
        # no TS counterpart. So an extra is not drift — only a barrel name
        # the contract never mentions is.
        native_only = sorted(n for n in contract if canon(n) not in barrel_keys)
        if unasserted:
            drift = True
            print("\nALIGNED_NAMES drift (in the barrel, missing from the doc list):")
            for name in unasserted:
                print(f"  + {name}")
        if native_only:
            print(
                f"\n{len(native_only)} ALIGNED_NAMES entries have no TS counterpart "
                "(pi-rust surface beyond the barrel) — informational, not drift:"
            )
            print("  " + " ".join(sorted(native_only)))

        body = names_checked_in_body(root)
        body_keys = {canon(n) for n in body}
        # Only *reachable* names can be unasserted. A name with no `pi_tui::NAME`
        # already has no way to compile, and it is reported above; listing it
        # here too would just print the same fact twice under a worse headline.
        unchecked = sorted(
            n
            for n, _ in exports
            if bound(n)
            and canon(n) not in body_keys
            and canon(RENAMES.get(n, "")) not in body_keys
        )
        if unchecked:
            drift = True
            print(
                f"\n{len(unchecked)} barrel names are reachable but have no compile-time "
                "compile-time assertion in tests/ts_contract.rs:"
            )
            for name in unchecked:
                print(f"  ! {name}")

    if drift:
        return 2
    return 1 if missing else 0


if __name__ == "__main__":
    raise SystemExit(main())
