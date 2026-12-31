#!/usr/bin/env python3
"""Differential harness: run the same extension on two hosts, diff the results.

Why this exists
---------------
`tests/npm_extension_e2e.rs` proves the pi-rust host loads the installed npm
extensions. It cannot prove they *behave* the same as the reference
implementation, because "it loaded" is a single bit: an extension can register
nine commands instead of thirteen, or register them under different names, and
still load. Compatibility is not a boolean, and a boolean gate is what let
divergence accumulate unnoticed in the first place.

So this tool asks both hosts the *same* question about the *same* file and
compares the answers item by item:

    what tools did this extension register?
    what commands did it register?
    did it load at all, and if not, how did it fail?

Each side is a *command template* rather than a hard-coded binary, because the
two hosts live in two repositories with two build systems. The pi-rust side is
`cargo run -p pi-extensions --example extension_dump -- {entry}`, which is the
same install path the real loader uses. The reference side is whatever entry
point that repository exposes; when it is not configured the tool says so
rather than pretending the comparison happened.

The gate, and the part that matters
-----------------------------------
A mismatch is a *finding*, not automatically a bug — the plan's own exit
criteria allow "刻意分歧" (a deliberate divergence) as long as it is
allow-listed *with a reason*. So:

* an unexplained mismatch fails the run (exit 1) and prints both sides;
* a mismatch named in the allow-list with a non-empty reason is reported as
  ACCEPTED and does not fail;
* an allow-list entry that no longer matches anything is itself a finding —
  a stale allowance is how a real divergence becomes invisible.

Usage
-----
Dump and diff in one step:

    scripts/extension_diff.py \\
        --ext /path/to/entry.mjs \\
        --rust-cmd 'cargo run -q -p pi-extensions --example extension_dump -- {entry}' \\
        --ref-cmd '/path/to/ref-dump {entry}' \\
        --allow 'somescope/some-ext: reason the divergence is deliberate'

Diff two dumps produced earlier:

    scripts/extension_diff.py --left a.json --right b.json

Exit status is 0 when the two sides agree (or every difference is allow-listed
with a reason) and 1 otherwise.
"""

from __future__ import annotations

import argparse
import json
import shlex
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path

# The keys compared item by item. `error` is compared by *category*, not by
# text: two hosts will word the same refusal differently, and the diff that
# matters is "one loaded and one did not", not the prose.
SURFACE_KEYS = ("tools", "commands")


@dataclass
class Dump:
    """One host's answer about one extension."""

    loaded: bool
    tools: list[str] = field(default_factory=list)
    commands: list[str] = field(default_factory=list)
    error: str | None = None

    @classmethod
    def from_json(cls, payload: dict, source: str) -> "Dump":
        if not isinstance(payload, dict):
            raise ValueError(f"{source}: dump is not a JSON object")
        return cls(
            loaded=bool(payload.get("loaded", False)),
            tools=sorted(str(t) for t in payload.get("tools") or []),
            commands=sorted(str(c) for c in payload.get("commands") or []),
            error=payload.get("error"),
        )


@dataclass
class Difference:
    """One item-by-item disagreement between the two sides."""

    key: str
    only_left: list[str]
    only_right: list[str]
    note: str = ""

    def render(self, label_left: str, label_right: str) -> str:
        lines = [f"  {self.key}:"]
        for name in self.only_left:
            lines.append(f"    only in {label_left}: {name}")
        for name in self.only_right:
            lines.append(f"    only in {label_right}: {name}")
        if self.note:
            lines.append(f"    ({self.note})")
        return "\n".join(lines)


def diff_dumps(left: Dump, right: Dump, label_left: str, label_right: str) -> list[Difference]:
    """Every item-by-item disagreement, in a stable order."""
    differences: list[Difference] = []
    if left.loaded != right.loaded:
        differences.append(
            Difference(
                key="loaded",
                only_left=["true"] if left.loaded else [],
                only_right=["true"] if right.loaded else [],
                note=f"{label_left} error: {left.error or 'none'} | "
                f"{label_right} error: {right.error or 'none'}",
            )
        )
    for key in SURFACE_KEYS:
        only_left = sorted(set(getattr(left, key)) - set(getattr(right, key)))
        only_right = sorted(set(getattr(right, key)) - set(getattr(left, key)))
        if only_left or only_right:
            differences.append(Difference(key, only_left, only_right))
    return differences


def run_dump(command_template: str, entry: Path) -> Dump:
    """Run one side's dump command and parse its JSON.

    A command that exits non-zero is not automatically a failure here: the
    dump entry is documented to exit 1 when the extension does *not* load,
    which is a legitimate answer the diff needs to see. The command is only
    considered broken if it produces no parseable JSON.
    """
    command = command_template.replace("{entry}", shlex.quote(str(entry)))
    try:
        completed = subprocess.run(
            command,
            shell=True,
            capture_output=True,
            text=True,
            timeout=300,
        )
    except subprocess.TimeoutExpired:
        raise ValueError(f"dump command timed out: {command}") from None

    stdout = completed.stdout.strip()
    if not stdout:
        stderr = completed.stderr.strip().splitlines()
        tail = stderr[-1] if stderr else "(no output)"
        raise ValueError(f"dump command produced no JSON (exit {completed.returncode}): {tail}")
    try:
        payload = json.loads(stdout)
    except json.JSONDecodeError as err:
        raise ValueError(f"dump command produced invalid JSON: {err}") from None
    return Dump.from_json(payload, label_of(command_template))


def label_of(command_template: str) -> str:
    """A short, stable name for one side, taken from the command's first word."""
    head = shlex.split(command_template)[:1]
    if not head:
        return "side"
    name = Path(head[0]).name
    return name if name else "side"


def load_allowlist(paths: list[str]) -> dict[str, str]:
    """Parse `name: reason` allow-list entries.

    A reason is mandatory. An allowance with an empty reason is the exact
    failure mode this tool exists to prevent — a divergence nobody can
    explain — so it is a hard error rather than a warning.
    """
    allowed: dict[str, str] = {}
    for raw in paths:
        for lineno, line in enumerate(Path(raw).read_text().splitlines(), start=1):
            entry = line.strip()
            if not entry or entry.startswith("#"):
                continue
            name, sep, reason = entry.partition(":")
            name = name.strip()
            reason = reason.strip()
            if not sep or not reason:
                raise SystemExit(
                    f"{raw}:{lineno}: allow-list entry {name!r} has no reason.\n"
                    "A divergence allowance must say why the two sides are "
                    "meant to differ."
                )
            allowed[name] = reason
    return allowed


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Run one extension on two hosts and diff the surfaces."
    )
    parser.add_argument("--ext", action="append", default=[], help="extension entry file (repeatable)")
    parser.add_argument("--left", type=Path, help="a previously produced dump (JSON)")
    parser.add_argument("--right", type=Path, help="a previously produced dump (JSON)")
    parser.add_argument("--rust-cmd", help="pi-rust dump command template ({entry})")
    parser.add_argument("--ref-cmd", help="reference dump command template ({entry})")
    parser.add_argument("--label-left", default="pi-rust")
    parser.add_argument("--label-right", default="reference")
    parser.add_argument("--allow", action="append", default=[], help="allow-list file ('name: reason' per line)")
    args = parser.parse_args()

    if args.left and args.right:
        left = Dump.from_json(json.loads(args.left.read_text()), str(args.left))
        right = Dump.from_json(json.loads(args.right.read_text()), str(args.right))
        extensions = ["<pre-dumped>"]
        pairs = [(extensions[0], left, right)]
    elif args.rust_cmd and args.ref_cmd and args.ext:
        pairs = []
        for raw in args.ext:
            entry = Path(raw).resolve()
            left = run_dump(args.rust_cmd, entry)
            right = run_dump(args.ref_cmd, entry)
            pairs.append((entry.name, left, right))
    else:
        parser.error(
            "give either --left and --right, or --ext plus both --rust-cmd and --ref-cmd"
        )
        return 2

    allowlist = load_allowlist(args.allow)

    unexplained = 0
    accepted = 0
    stale: set[str] = set()
    matched: set[str] = set()

    for name, left, right in pairs:
        differences = diff_dumps(left, right, args.label_left, args.label_right)
        if not differences:
            print(f"AGREE {name}")
            continue

        reason = allowlist.get(name)
        if reason:
            accepted += 1
            matched.add(name)
            print(f"ACCEPTED {name}: {reason}")
            for difference in differences:
                print(difference.render(args.label_left, args.label_right))
            continue

        unexplained += 1
        print(f"MISMATCH {name}")
        for difference in differences:
            print(difference.render(args.label_left, args.label_right))
        print(
            f"  -> not allow-listed. If this divergence is deliberate, add\n"
            f"     '{name}: <why>' to an --allow file."
        )

    for name in sorted(set(allowlist) - matched):
        print(
            f"STALE-ALLOW {name}: the allow-list names this extension but it did "
            f"not differ, so the allowance is no longer covering anything."
        )
        stale.add(name)

    if unexplained or stale:
        print(
            f"\n{unexplained} unexplained mismatch(es), {len(stale)} stale allowance(s), "
            f"{accepted} accepted."
        )
        return 1
    print(f"\nno unexplained divergence ({accepted} accepted).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
