#!/usr/bin/env python3
"""Diff the built-in slash-command registries of pi-rust and upstream pi.

Why this exists
---------------
Slash commands are the discoverable half of the TUI. A command that exists on
one side and not the other is a user typing `/foo` and getting an "unknown
command" toast, or getting silence. The repo's own docs claimed 100% coverage
of "29/29" commands while the upstream registry in
`packages/coding-agent/src/core/slash-commands.ts` lists 23 — the count
included extension-contributed commands, so it could not be wrong in a way
anyone would notice.

This tool compares the two *declarations*:

* upstream: `BUILTIN_SLASH_COMMANDS` in `core/slash-commands.ts`;
* this workspace: the `"name" => SlashCommand::Variant` arms of the parser in
  `crates/pi-coding-agent/src/commands/slash.rs`.

A command present on only one side is then classified by grepping the other
side's whole tree for the literal `/name`, because some commands are handled
outside the registry (aliases, extension hooks, the `?` shortcut). That
classification is printed as evidence rather than collapsed into a number.

Usage
-----
    python3 pi-rust/scripts/parity/slash_command_diff.py
    python3 pi-rust/scripts/parity/slash_command_diff.py --markdown
    python3 pi-rust/scripts/parity/slash_command_diff.py --json

Exit code is 0 when both registries agree, 1 otherwise.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path


def find_repo_root(start: Path) -> Path:
    """Walk up until the directory that holds both `pi-rust/` and `packages/`."""
    for candidate in [start, *start.parents]:
        if (candidate / "pi-rust" / "Cargo.toml").exists() and (candidate / "packages").is_dir():
            return candidate
    raise SystemExit(f"could not locate the pi repo root from {start}")


def upstream_commands(repo: Path) -> dict[str, str]:
    """`name -> description` from `BUILTIN_SLASH_COMMANDS`."""
    source = (repo / "packages" / "coding-agent" / "src" / "core" / "slash-commands.ts").read_text(
        encoding="utf-8"
    )
    block = re.search(
        r"export const BUILTIN_SLASH_COMMANDS[^=]*=\s*\[(.*?)\n\];", source, flags=re.S
    )
    if not block:
        raise SystemExit("BUILTIN_SLASH_COMMANDS not found")
    commands: dict[str, str] = {}
    for match in re.finditer(
        r'\{\s*name:\s*"([^"]+)"\s*,\s*description:\s*(?:"([^"]*)"|`([^`]*)`)', block.group(1)
    ):
        commands[match.group(1)] = match.group(2) or match.group(3) or ""
    return commands


def rust_commands(repo: Path) -> dict[str, str]:
    """`name -> enum variant` from the slash parser's match arms."""
    source = (
        repo / "pi-rust" / "crates" / "pi-coding-agent" / "src" / "commands" / "slash.rs"
    ).read_text(encoding="utf-8")

    # The parser match is the arm block whose arms all start with a string
    # literal followed by `=> SlashCommand::`. Anchoring on that shape keeps
    # the many unrelated matches in the test module out of the result.
    commands: dict[str, str] = {}
    for arm in re.finditer(
        r'^\s*"([a-z?\-]+)"(\s*\|\s*"[a-z?\-]+")*\s*=>\s*SlashCommand::([A-Za-z0-9_]+)',
        source,
        flags=re.M,
    ):
        variant = arm.group(3)
        for name in re.findall(r'"([a-z?\-]+)"', arm.group(0)):
            commands[name] = variant
    return commands


# The phrases a dispatch arm uses to tell the user it does not do the thing.
# Restricted to the dispatch file on purpose: the same words appear in
# `pi-ai` for providers a `wasm32` build cannot provide, which is a different
# statement about a different thing.
STUB_MARKERS = ("not yet implemented", "not implemented in the Rust port")


def rust_stub_commands(repo: Path) -> dict[str, str]:
    """`variant -> the refusal it prints`, for arms that only refuse.

    The registry diff reads the *parser*, so a command whose handler is a
    "not yet implemented" notice still counts as shared. That is how
    `/import`, `/share` and `/changelog` were reported as parity while
    answering `session import not yet implemented in Rust port`. Registered is
    not implemented, so the dispatch arm is what has to be read: this is the
    whole point of the extra pass.

    Arms are located by splitting on `SlashCommand::`, which is how they are
    written, so a handler that contains nested `match`/`if` blocks does not
    need its braces balanced to be classified.
    """
    source = (
        repo / "pi-rust" / "crates" / "pi-coding-agent" / "src"
        / "interactive" / "command_dispatch.rs"
    ).read_text(encoding="utf-8")

    stubs: dict[str, str] = {}
    for chunk in source.split("SlashCommand::")[1:]:
        variant = re.match(r"([A-Za-z0-9_]+)", chunk)
        if not variant:
            continue
        lowered = chunk.lower()
        for marker in STUB_MARKERS:
            if marker in lowered:
                # The message the arm prints, for the report to quote.
                printed = re.search(r'"([^"]*not (?:yet )?implemented[^"]*)"', chunk)
                stubs[variant.group(1)] = (
                    printed.group(1) if printed else "not implemented"
                )
                break
    return stubs


def literal_evidence(repo: Path, root: str, command: str) -> int:
    """Count `/<command>` literals under `root` (source files only)."""
    pattern = re.compile(rf'"/{re.escape(command)}"')
    total = 0
    for path in (repo / root).rglob("*"):
        if not path.is_file():
            continue
        if path.suffix not in {".ts", ".rs", ".tsx", ".mjs", ".js"}:
            continue
        try:
            total += len(pattern.findall(path.read_text(encoding="utf-8", errors="ignore")))
        except OSError:
            continue
    return total


def build_report(
    repo: Path, ts: dict[str, str], rust: dict[str, str], stubs: dict[str, str]
) -> dict:
    """Registry diff, minus the arms that only refuse, plus the evidence."""
    ts_only = sorted(set(ts) - set(rust))
    rust_only = sorted(set(rust) - set(ts))
    shared = sorted(set(ts) & set(rust))
    # A shared name whose arm is a refusal is not parity: it is a gap wearing
    # the parser's clothes. Reported apart so the count cannot absorb it.
    stubbed = sorted(name for name in shared if stubs.get(rust[name]))
    implemented = [name for name in shared if name not in stubbed]
    return {
        "upstream_count": len(ts),
        "rust_count": len(rust),
        "shared": shared,
        "shared_implemented": implemented,
        "stubbed": [
            {"command": name, "variant": rust[name], "message": stubs[rust[name]]}
            for name in stubbed
        ],
        "upstream_only": ts_only,
        "rust_only": rust_only,
        "evidence": {
            "upstream_only_in_rust_tree": {
                name: literal_evidence(repo, "pi-rust", name) for name in ts_only
            },
            "rust_only_in_upstream_tree": {
                name: literal_evidence(repo, "packages", name) for name in rust_only
            },
        },
    }


def render_markdown(report: dict, ts: dict[str, str], rust: dict[str, str]) -> str:
    """Report table for `docs/parity/`."""
    lines = [
        "# Slash-command registry diff",
        "",
        "Generated by `pi-rust/scripts/parity/slash_command_diff.py`.",
        "Upstream registry: `packages/coding-agent/src/core/slash-commands.ts`.",
        "pi-rust registry: the parser match arms in",
        "`pi-rust/crates/pi-coding-agent/src/commands/slash.rs`.",
        "",
        "| metric | upstream pi | pi-rust |",
        "|---|---|---|",
        f"| registered commands | {report['upstream_count']} | {report['rust_count']} |",
        f"| shared | {len(report['shared'])} | {len(report['shared'])} |",
        f"| of which implemented | — | {len(report['shared_implemented'])} |",
        f"| registered but stubbed | — | {len(report['stubbed'])} |",
        "",
    ]

    if report["stubbed"]:
        lines += [
            "## Registered and shared, but the handler only refuses",
            "",
            "A parser arm is not an implementation. These count as `shared`",
            "above and are **not** parity; the arm answers with the message in",
            "the last column instead of doing the thing.",
            "",
            "| command | rust variant | what it answers |",
            "|---|---|---|",
        ]
        for entry in report["stubbed"]:
            lines.append(
                f"| `/{entry['command']}` | `SlashCommand::{entry['variant']}` "
                f"| `{entry['message']}` |"
            )
        lines.append("")

    if report["upstream_only"]:
        lines += [
            "## Registered upstream, absent from the pi-rust parser",
            "",
            "| command | upstream description | `/name` literals in the pi-rust tree |",
            "|---|---|---|",
        ]
        for name in report["upstream_only"]:
            lines.append(
                f"| `/{name}` | {ts[name]} | {report['evidence']['upstream_only_in_rust_tree'][name]} |"
            )
        lines.append("")

    if report["rust_only"]:
        lines += [
            "## Registered in the pi-rust parser, absent upstream",
            "",
            "| command | rust variant | `/name` literals under `packages/` |",
            "|---|---|---|",
        ]
        for name in report["rust_only"]:
            lines.append(
                f"| `/{name}` | {rust[name]} | {report['evidence']['rust_only_in_upstream_tree'][name]} |"
            )
        lines.append("")

    lines += ["## Shared commands (excluding the stubs above)", ""]
    lines += [f"- `/{name}`" for name in report["shared_implemented"]]
    lines.append("")
    return "\n".join(lines)


def render_summary(report: dict) -> str:
    """Compact stdout form."""
    return "\n".join(
        [
            f"commands: upstream {report['upstream_count']} vs pi-rust {report['rust_count']}",
            f"shared: {len(report['shared'])}",
            f"shared and implemented: {len(report['shared_implemented'])}",
            f"shared but stubbed: "
            f"{[e['command'] for e in report['stubbed']]}",
            f"upstream-only: {report['upstream_only']}",
            f"pi-rust-only:  {report['rust_only']}",
            "literal evidence (upstream-only, found in pi-rust tree): "
            f"{report['evidence']['upstream_only_in_rust_tree']}",
            "literal evidence (pi-rust-only, found under packages/): "
            f"{report['evidence']['rust_only_in_upstream_tree']}",
        ]
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=None)
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--markdown", action="store_true")
    args = parser.parse_args()

    repo = Path(args.repo) if args.repo else find_repo_root(Path(__file__).resolve())
    ts = upstream_commands(repo)
    rust = rust_commands(repo)
    stubs = rust_stub_commands(repo)
    report = build_report(repo, ts, rust, stubs)

    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    elif args.markdown:
        print(render_markdown(report, ts, rust))
    else:
        print(render_summary(report))

    gaps = (
        report["upstream_only"]
        or report["rust_only"]
        # A refusal is a gap too, however completely it is registered.
        or report["stubbed"]
    )
    return 0 if not gaps else 1


if __name__ == "__main__":
    sys.exit(main())
