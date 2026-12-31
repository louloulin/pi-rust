#!/usr/bin/env python3
"""How much of Node's `node:*` export surface does the extension host bridge?

Why this exists
---------------
`tests/module_fingerprint.rs` answers "did the surface change?" — it pins what
we export so a silent removal fails the build. It cannot answer the question
that actually matters: "how much of Node is missing?" A manifest that is
internally consistent and covers 40% of Node is a green test and an incomplete
host, and only a comparison against real Node tells the two apart.

So this tool runs the same question Node answers, and subtracts:

    missing = Node's exports - our exports

Two classes of name are excluded from that subtraction, and the exclusion is
the whole subtlety of the measurement:

* **`default`** — Node's CJS modules gain a `default` binding when imported as
  ESM. Our modules are reached through the same CJS interop, so `default` is
  synthesised by the loader rather than listed in a Rust export table. Counting
  it would report 29 phantom gaps.

* **`_`-prefixed names** (`_cache`, `_events`, `_makeLong`, `_toUnixTimestamp`)
  — Node leaks its own internals on the namespace. They are not API, they are
  implementation, they change between releases, and no extension written
  against the documented surface may depend on them. Counting them would bury
  the real gaps under ~60 entries of noise.

What is left is the honest deficit. It is reported, not failed: the host is
allowed to be incomplete, and this tool's job is to make the size of the
incompleteness a number someone can watch rather than a feeling.

Usage
-----
    scripts/node_module_coverage.py            # report
    scripts/node_module_coverage.py --json     # machine-readable

To re-baseline against a different Node major:

    node scripts/node_module_probe.mjs > scripts/node_module_baseline_vNN.json
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
MANIFEST = REPO / "crates" / "pi-extensions" / "docs" / "VIRTUAL_MODULE_MANIFEST.txt"
BASELINE = REPO / "scripts" / "node_module_baseline_v24.json"

# Names Node's ESM wrapper adds to every CJS module, and Node's own internals.
# See the module docstring for why each is excluded.
NOISE = re.compile(r"^(_|default$)")

LINE = re.compile(r"^(?P<spec>[^|]+?)\s*(?:\|\s*aliases:[^|]*)?\|\s*exports:\s*(?P<names>.*)$")


def parse_manifest() -> dict[str, set[str]]:
    """Our bridged surface: specifier -> export names."""
    bridged: dict[str, set[str]] = {}
    for raw in MANIFEST.read_text().splitlines():
        line = raw.strip()
        if not line:
            continue
        match = LINE.match(line)
        if match is None:
            raise SystemExit(f"{MANIFEST}: cannot parse {line!r}")
        bridged[match.group("spec").strip()] = {
            name for name in match.group("names").split(",") if name
        }
    return bridged


def load_baseline() -> tuple[str, dict[str, object]]:
    payload = json.loads(BASELINE.read_text())
    return payload["node"], payload["exports"]


def coverage(bridged: dict[str, set[str]], theirs: dict[str, object]) -> dict[str, object]:
    per_module: dict[str, object] = {}
    total_ours = total_theirs = 0

    for specifier, names in sorted(theirs.items()):
        if isinstance(names, dict):
            per_module[specifier] = {"status": "node-cannot-import", "detail": names.get("error")}
            continue
        real = {n for n in names if not NOISE.match(n)}
        mine = {n for n in bridged.get(specifier, set()) if not NOISE.match(n)}
        missing = sorted(real - mine)
        extra = sorted(mine - real)
        total_ours += len(mine)
        total_theirs += len(real)
        per_module[specifier] = {
            "status": "complete" if not missing else ("partial" if mine else "absent"),
            "ours": len(mine),
            "node": len(real),
            "missing": missing,
            "ours_only": extra,
        }

    unbridged = sorted(set(bridged) - set(theirs))
    return {
        "node": None,
        "per_module": per_module,
        "unbridged_specifiers": unbridged,
        "total_ours": total_ours,
        "total_node": total_theirs,
        "coverage_pct": round(100.0 * total_ours / total_theirs, 1) if total_theirs else 0.0,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--json", action="store_true", help="emit JSON only")
    args = parser.parse_args()

    node_version, theirs = load_baseline()
    report = coverage(parse_manifest(), theirs)
    report["node"] = node_version

    if args.json:
        print(json.dumps(report, indent=2))
        return 0

    rows = []
    for specifier, entry in report["per_module"].items():
        if entry["status"] == "node-cannot-import":
            rows.append((len(entry.get("missing") or []), specifier, entry))
        else:
            rows.append((len(entry["missing"]), specifier, entry))
    rows.sort(reverse=True)

    print(f"node: {node_version}   manifest: {MANIFEST.relative_to(REPO)}\n")
    for count, specifier, entry in rows:
        if entry["status"] == "node-cannot-import":
            print(f"  {specifier:<24} node cannot import it ({entry['detail']})")
        elif entry["status"] == "complete":
            print(f"  {specifier:<24} complete ({entry['ours']} exports)")
        elif entry["status"] == "absent":
            print(f"  {specifier:<24} ABSENT — none of Node's {entry['node']} exports bridged")
        else:
            print(
                f"  {specifier:<24} {entry['ours']}/{entry['node']} bridged, "
                f"{count} missing"
            )

    print(
        f"\ncoverage: {report['coverage_pct']}% "
        f"({report['total_ours']}/{report['total_node']} export names)"
    )
    if report["unbridged_specifiers"]:
        print(
            f"note: bridged but not in the Node baseline: "
            f"{', '.join(report['unbridged_specifiers'])}"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
