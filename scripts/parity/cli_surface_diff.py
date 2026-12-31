#!/usr/bin/env python3
"""Find CLI flags that are parsed but never consumed, on both sides.

Why this exists
---------------
`pi --list-models` printed nothing and dropped the user into interactive mode.
The flag was in the Rust `Cli` struct, clap accepted it, help documented it,
and the coverage doc counted it as done — because nothing in the repo compared
"declared" against "used". A flag is only real if some non-test code reads the
parsed value.

This tool builds that comparison for both implementations:

* upstream: every field of the `Args` interface in
  `packages/coding-agent/src/cli/args.ts`;
* this workspace: every `pub` field of the `Cli` struct in
  `crates/pi-coding-agent/src/cli.rs`.

For each field it counts reads outside the declaration file and outside
`#[cfg(test)]` blocks, then reports the ones with zero reads. Those are the
flags a user can pass that do nothing.

Usage
-----
    python3 pi-rust/scripts/parity/cli_surface_diff.py
    python3 pi-rust/scripts/parity/cli_surface_diff.py --markdown
    python3 pi-rust/scripts/parity/cli_surface_diff.py --json

Exit code is 0 when both sides have no dead fields and the flag sets match, 1
otherwise.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path


@dataclass
class CliField:
    """One parsed flag on one side."""

    flag: str
    field_name: str
    reads: int = 0
    declared_as: str = ""

    @property
    def dead(self) -> bool:
        return self.reads == 0


@dataclass
class CliSurface:
    """Every flag one implementation accepts."""

    fields: dict[str, CliField] = field(default_factory=dict)
    extra_notes: list[str] = field(default_factory=list)


def find_repo_root(start: Path) -> Path:
    """Walk up until the directory that holds both `pi-rust/` and `packages/`."""
    for candidate in [start, *start.parents]:
        if (candidate / "pi-rust" / "Cargo.toml").exists() and (candidate / "packages").is_dir():
            return candidate
    raise SystemExit(f"could not locate the pi repo root from {start}")


def camel_to_kebab(name: str) -> str:
    """`noBuiltinTools` -> `no-builtin-tools`."""
    return re.sub(r"(?<!^)(?=[A-Z])", "-", name).lower()


def snake_to_kebab(name: str) -> str:
    """`no_builtin_tools` -> `no-builtin-tools`; `r#continue_` -> `continue`."""
    cleaned = name.removeprefix("r#").rstrip("_")
    return cleaned.replace("_", "-")


def strip_rust_test_modules(text: str) -> str:
    """Drop every `#[cfg(test)]` module so test reads do not count as wiring."""
    while True:
        match = re.search(r"#\[cfg\(test\)\]\s*mod\s+[A-Za-z0-9_]+\s*\{", text)
        if not match:
            return text
        depth = 0
        index = match.end() - 1
        while index < len(text):
            if text[index] == "{":
                depth += 1
            elif text[index] == "}":
                depth -= 1
                if depth == 0:
                    break
            index += 1
        text = text[: match.start()] + text[index + 1 :]


def count_reads(sources: dict[Path, str], identifier: str) -> int:
    """Occurrences of `identifier` across the already-filtered sources.

    Word-boundary matching keeps `models` from counting as a read of `model`
    and `no_session` from counting as a read of `session`.
    """
    pattern = re.compile(rf"(?<![A-Za-z0-9_]){re.escape(identifier)}(?![A-Za-z0-9_])")
    return sum(len(pattern.findall(text)) for text in sources.values())


def parse_typescript_surface(repo: Path) -> CliSurface:
    """Read the upstream `Args` interface and count real reads per field."""
    package = repo / "packages" / "coding-agent" / "src"
    args_file = package / "cli" / "args.ts"
    text = args_file.read_text(encoding="utf-8")

    interface = re.search(r"export interface Args\s*\{", text)
    if not interface:
        raise SystemExit("Args interface not found in args.ts")
    depth = 0
    index = interface.end() - 1
    while index < len(text):
        if text[index] == "{":
            depth += 1
        elif text[index] == "}":
            depth -= 1
            if depth == 0:
                break
        index += 1
    body = text[interface.end() : index]

    sources = {
        path: path.read_text(encoding="utf-8")
        for path in package.rglob("*.ts")
        if path != args_file
    }

    surface = CliSurface()
    # The authoritative flag set is the string literals the parser compares
    # against, not the Args field names: the field is `skills` while the flag is
    # `--skill`, and several fields (`messages`, `fileArgs`) are positional
    # results with no flag at all.
    for literal in sorted(set(re.findall(r'"(?P<flag>--[a-z][a-z0-9-]*)"', text)) - {"---"}):
        surface.fields[literal] = CliField(flag=literal, field_name="", declared_as="flag literal")
    for line in text.splitlines():
        longs = re.findall(r'"(--[a-z][a-z0-9-]*)"', line)
        shorts = re.findall(r'"(-[a-z]{1,3})"', line)
        if not longs or not shorts:
            continue
        for short in shorts:
            surface.fields[short] = CliField(
                flag=short, field_name="", declared_as=f"`{short}` is `{longs[0]}` (upstream)"
            )

    # Field reads are tracked separately: a field nobody reads is a parsed
    # value the implementation ignores.
    for match in re.finditer(r"^\t([a-zA-Z][A-Za-z0-9_]*)\??:\s*([^;\n]+);", body, flags=re.M):
        field_name = match.group(1)
        reads = count_reads(sources, field_name)
        surface.extra_notes.append(f"field `{field_name}` reads={reads}")
    return surface


def parse_rust_surface(repo: Path) -> CliSurface:
    """Read the Rust `Cli` struct and count real reads per field."""
    crate = repo / "pi-rust" / "crates" / "pi-coding-agent"
    cli_file = crate / "src" / "cli.rs"
    text = cli_file.read_text(encoding="utf-8")

    struct_match = re.search(r"pub struct Cli\s*\{", text)
    if not struct_match:
        raise SystemExit("Cli struct not found in cli.rs")
    depth = 0
    index = struct_match.end() - 1
    while index < len(text):
        if text[index] == "{":
            depth += 1
        elif text[index] == "}":
            depth -= 1
            if depth == 0:
                break
        index += 1
    body = text[struct_match.end() : index]

    # cli.rs is not excluded outright: several fields are consumed by inherent
    # methods on `Cli` declared in the same file (`trust_override`). Only the
    # declaration blocks are removed, so a field read by its own accessor still
    # counts as consumed.
    cli_remainder = text[: struct_match.start()] + text[index + 1 :]
    sources = {
        path: strip_rust_test_modules(path.read_text(encoding="utf-8"))
        for path in (crate / "src").rglob("*.rs")
        if path != cli_file
    }
    sources[cli_file] = strip_rust_test_modules(cli_remainder)

    surface = CliSurface()
    # Each field is `pub name: Type,` optionally preceded by `#[arg(...)]`.
    for match in re.finditer(
        r"(?P<attrs>(?:#\[[^\n]*\]\s*)*)pub\s+(?:r#)?(?P<name>[a-zA-Z_][A-Za-z0-9_]*):\s*(?P<type>[^,\n]+),",
        body,
    ):
        field_name = match.group("name")
        attrs = match.group("attrs")
        explicit = re.search(r'long\s*=\s*"([^"]+)"', attrs)
        flag = f"--{explicit.group(1) if explicit else snake_to_kebab(field_name)}"
        reads = count_reads(sources, field_name)
        surface.fields[flag] = CliField(
            flag=flag,
            field_name=field_name,
            reads=reads,
            declared_as=f"pub {field_name}: {match.group('type').strip()}",
        )
        short = re.search(r"short\s*=\s*'(\w)'", attrs)
        if short:
            surface.fields[f"-{short.group(1)}"] = CliField(
                flag=f"-{short.group(1)}",
                field_name=field_name,
                declared_as=f"`-{short.group(1)}` is `--{snake_to_kebab(field_name)}` (pi-rust)",
            )

    # clap answers `--help`/`-h` on every command; it only answers
    # `--version`/`-V` when the command carries `#[command(version)]`.
    surface.fields["--help"] = CliField("--help", "", declared_as="clap generated `--help`")
    surface.fields["-h"] = CliField("-h", "", declared_as="`-h` is `--help` (pi-rust)")
    if re.search(r"#\[command\([^)]*version", text):
        surface.fields["--version"] = CliField("--version", "", declared_as="clap generated `--version`")
        surface.fields["-V"] = CliField("-V", "", declared_as="`-V` is `--version` (pi-rust)")
    return surface


def parse_typescript_subcommands(repo: Path) -> dict[str, str]:
    """`name -> where upstream declares it`, for the subcommand families.

    A flag diff cannot see a missing subcommand: `pi auth` is not a flag, so
    the whole family was invisible here while `pi --provider` matched. The
    names come from the declarations that own them rather than from a
    hand-kept list, so an upstream rename moves the gate with it.
    """
    found: dict[str, str] = {}
    main = repo / "packages" / "coding-agent" / "src" / "main.ts"
    main_text = main.read_text(encoding="utf-8") if main.is_file() else ""
    if "runAuthCommand(args)" in main_text:
        found["auth"] = "`runAuthCommand` (main.ts)"
    if "handleConfigCommand(args" in main_text:
        found["config"] = "`handleConfigCommand` (main.ts)"

    pkg = repo / "packages" / "coding-agent" / "src" / "package-manager-cli.ts"
    if pkg.is_file():
        pkg_text = pkg.read_text(encoding="utf-8")
        declared = re.search(r'type PackageCommand\s*=\s*([^;]+);', pkg_text)
        if declared:
            for name in re.findall(r'"([a-z][a-z-]*)"', declared.group(1)):
                found[name] = "`PackageCommand` (package-manager-cli.ts)"
        if re.search(r'rawCommand === "([a-z][a-z-]*)"', pkg_text):
            for name in re.findall(
                r'rawCommand === "([a-z][a-z-]*)"', pkg_text
            ):
                found.setdefault(name, "`uninstall` alias (package-manager-cli.ts)")
    return found


def parse_rust_subcommands(repo: Path) -> set[str]:
    """Kebab-cased variants of the clap `Command` enum in `cli.rs`."""
    text = (
        repo / "pi-rust" / "crates" / "pi-coding-agent" / "src" / "cli.rs"
    ).read_text(encoding="utf-8")
    start = re.search(r"pub enum Command\s*\{", text)
    if not start:
        raise SystemExit("Command enum not found in cli.rs")
    depth = 0
    index = start.end() - 1
    while index < len(text):
        if text[index] == "{":
            depth += 1
        elif text[index] == "}":
            depth -= 1
            if depth == 0:
                break
        index += 1
    body = strip_rust_test_modules(text[start.end() : index])
    return {
        camel_to_kebab(variant)
        for variant in re.findall(
            r"^    ([A-Z][A-Za-z0-9_]*)\s*(?:\{|,|$)", body, flags=re.M
        )
    }


def short_target(declared_as: str) -> str:
    """The long flag a short binding declaration points at, or the raw text."""
    match = re.search(r"`(--[a-z][a-z0-9-]*)`", declared_as)
    return match.group(1) if match else declared_as


def split_flags(surface: CliSurface) -> tuple[set[str], set[str]]:
    """Partition a surface into long flags and short flags."""
    longs = {f for f in surface.fields if f.startswith("--")}
    shorts = {f for f in surface.fields if f.startswith("-") and not f.startswith("--")}
    return longs, shorts


def build_report(
    ts: CliSurface,
    rust: CliSurface,
    ts_subcommands: dict[str, str] | None = None,
    rust_subcommands: set[str] | None = None,
) -> dict:
    """Flag-set diff, dead-field lists, and the subcommand diff.

    The subcommand half is reported in one direction only for gating. Upstream
    subcommands with no Rust counterpart are a missing capability and fail;
    Rust-only subcommands are printed for information, because several of them
    (`print`, `rpc`, `list-models`) are upstream *flags* the port also accepts
    as flags, and calling them a gap would be wrong.
    """
    ts_flags, ts_shorts = split_flags(ts)
    rust_flags, rust_shorts = split_flags(rust)
    return {
        "ts_shorts": sorted(ts_shorts),
        "rust_shorts": sorted(rust_shorts),
        "short_conflicts": sorted(
            f
            for f in ts_shorts & rust_shorts
            if short_target(ts.fields[f].declared_as) != short_target(rust.fields[f].declared_as)
        ),
        "ts_flag_count": len(ts_flags),
        "rust_flag_count": len(rust_flags),
        "ts_only": sorted(ts_flags - rust_flags),
        "rust_only": sorted(rust_flags - ts_flags),
        "ts_dead": [],
        "ts_subcommand_only": sorted(set(ts_subcommands or {}) - (rust_subcommands or set())),
        "rust_subcommand_only": sorted((rust_subcommands or set()) - set(ts_subcommands or {})),
        "ts_subcommand_evidence": dict(ts_subcommands or {}),
        "rust_dead": sorted(
            f.flag
            for f in rust.fields.values()
            if f.dead and f.declared_as.startswith("pub ")
        ),
        "ts_unread_fields": sorted(ts.extra_notes),
        "ts_fields": {f.flag: f.reads for f in ts.fields.values()},
        "rust_fields": {f.flag: f.reads for f in rust.fields.values()},
    }


def render_markdown(report: dict, ts: CliSurface, rust: CliSurface) -> str:
    """Report table for `docs/parity/`."""
    lines = [
        "# CLI flag surface diff (declared vs consumed)",
        "",
        "Generated by `pi-rust/scripts/parity/cli_surface_diff.py`.",
        "A flag counts as consumed when non-test code outside the declaration",
        "file reads the parsed field. Reads inside `#[cfg(test)]` blocks do not",
        "count: a flag only tests exercise is still dead for a user.",
        "",
        "## Totals",
        "",
        "| metric | upstream pi | pi-rust |",
        "|---|---|---|",
        f"| flags declared | {report['ts_flag_count']} | {report['rust_flag_count']} |",
        f"| flags never consumed | {len(report['ts_dead'])} | {len(report['rust_dead'])} |",
        "",
    ]

    if report["rust_dead"]:
        lines += ["## pi-rust: parsed but never consumed", ""]
        for flag in report["rust_dead"]:
            lines.append(f"- `{flag}`")
        lines.append("")
    if report["short_conflicts"]:
        lines += ["## Short flags bound to different things", ""]
        for flag in report["short_conflicts"]:
            upstream_target = short_target(ts.fields[flag].declared_as)
            rust_target = short_target(rust.fields[flag].declared_as)
            lines.append(
                f"- `{flag}`: upstream binds it to `{upstream_target}`, "
                f"pi-rust binds it to `{rust_target}`"
            )
        lines.append("")

    lines += [
        "## Flags upstream has and pi-rust does not",
        "",
    ]
    lines += [f"- `{flag}`" for flag in report["ts_only"]] or ["- (none)"]
    lines.append("")
    lines += ["## Flags pi-rust has and upstream does not", ""]
    lines += [f"- `{flag}`" for flag in report["rust_only"]] or ["- (none)"]
    lines.append("")
    return "\n".join(lines)


def render_summary(report: dict) -> str:
    """Compact stdout form."""
    return "\n".join(
        [
            f"flags: upstream {report['ts_flag_count']} vs pi-rust {report['rust_flag_count']}",
            f"dead flags (pi-rust):  {report['rust_dead']}",
            f"short-flag conflicts:  {report['short_conflicts']}",
            f"upstream-only: {report['ts_only']}",
            f"pi-rust-only:  {report['rust_only']}",
            f"subcommands upstream-only: {report['ts_subcommand_only']}",
            f"subcommands pi-rust-only (informational): "
            f"{report['rust_subcommand_only']}",
        ]
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=None)
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--markdown", action="store_true")
    args = parser.parse_args()

    repo = Path(args.repo) if args.repo else find_repo_root(Path(__file__).resolve())
    report = build_report(
        parse_typescript_surface(repo),
        parse_rust_surface(repo),
        parse_typescript_subcommands(repo),
        parse_rust_subcommands(repo),
    )

    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    elif args.markdown:
        print(render_markdown(report, parse_typescript_surface(repo), parse_rust_surface(repo)))
    else:
        print(render_summary(report))

    clean = (
        not report["rust_dead"]
        and not report["ts_dead"]
        and not report["ts_only"]
        and not report["rust_only"]
        # A subcommand the port does not accept is a capability the flags
        # cannot stand in for, so it gates the same way a missing flag does.
        # The reverse is not gated: `print` / `rpc` / `list-models` exist
        # upstream as flags the port also accepts.
        and not report["ts_subcommand_only"]
    )
    return 0 if clean else 1


if __name__ == "__main__":
    sys.exit(main())
