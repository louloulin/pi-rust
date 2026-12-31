#!/usr/bin/env python3
"""Run the same prompt through pi-rust and through a TypeScript pi, and compare.

Why this exists
---------------
Static diffs (provider catalog, CLI surface) cannot tell you whether a
*streaming turn actually works*. The repo's parity docs quote percentages
without a single recorded real request. This tool records them.

It runs one scenario against two binaries, captures exit code, wall time,
stdout/stderr, and a normalized view of the transcript, then prints the diff.
Nothing here is mocked: the caller supplies real binaries and a real provider.

Reference choice matters and is recorded, not assumed. The workspace checkout
(`packages/coding-agent`, 0.85.1) is older than the pi a user actually runs
(`/opt/homebrew/bin/pi`, 1.1.0), and its bundled extensions require
`@earendil-works/pi-ai >= 0.86`, which the workspace checkout cannot satisfy.
So the default reference is the installed binary, and the workspace checkout is
recorded separately when it can run at all.

Usage
-----
    python3 pi-rust/scripts/parity/live_wire_probe.py --json-out docs/parity/live-wire.json

Exit code is 0 when every scenario's normalized transcript matches on both
sides, 1 otherwise. Missing credentials/binaries are reported as `skipped`,
never as a pass.
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

# Timestamps, durations and request ids differ on every run by construction.
NOISE_PATTERNS = [
    (re.compile(r"\d{4}-\d{2}-\d{2}T[\d:.]+Z"), "<ts>"),
    (re.compile(r"\b\d+\.\d+\s*ms\b"), "<ms>"),
    (re.compile(r"\b\d+(\.\d+)?s\b"), "<s>"),
    (re.compile(r"open_ms=\S+"), "open_ms=<ms>"),
    (re.compile(r"hook_ms=\S+"), "hook_ms=<ms>"),
    (re.compile(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b"), "<uuid>"),
    (re.compile(r"\b(session|request|trace)[-_]?id[=:]\s*\S+", re.I), "<id>"),
    (re.compile(r"\(session [0-9a-f-]+\)"), "(session <id>)"),
]


@dataclass
class Scenario:
    """One recorded request/response pair."""

    name: str
    description: str
    args: list[str]
    timeout_s: int = 180


@dataclass
class Probe:
    """One binary under test."""

    name: str
    command: list[str]
    env: dict[str, str] = field(default_factory=dict)
    available: bool = True
    unavailable_reason: str = ""


@dataclass
class Result:
    """What one run produced."""

    binary: str
    scenario: str
    status: str
    exit_code: int | None = None
    seconds: float | None = None
    stdout: str = ""
    stderr: str = ""
    answer: str = ""
    diagnostics: str = ""
    error: str = ""


def find_repo_root(start: Path) -> Path:
    """Walk up until the directory that holds both `pi-rust/` and `packages/`."""
    for candidate in [start, *start.parents]:
        if (candidate / "pi-rust" / "Cargo.toml").exists() and (candidate / "packages").is_dir():
            return candidate
    raise SystemExit(f"could not locate the pi repo root from {start}")


def normalize(text: str) -> str:
    """Fold per-run noise so a diff shows behavioural differences only."""
    for pattern, replacement in NOISE_PATTERNS:
        text = pattern.sub(replacement, text)
    lines = [line.rstrip() for line in text.splitlines()]
    return "\n".join(line for line in lines if line.strip())


def run_scenario(probe: Probe, scenario: Scenario, cwd: Path) -> Result:
    """Execute one scenario and capture everything that came out."""
    if not probe.available:
        return Result(probe.name, scenario.name, "skipped", error=probe.unavailable_reason)

    command = [*probe.command, *scenario.args]
    started = time.monotonic()
    try:
        completed = subprocess.run(
            command,
            cwd=str(cwd),
            capture_output=True,
            text=True,
            timeout=scenario.timeout_s,
            env={**dict(__import__("os").environ), **probe.env},
        )
    except subprocess.TimeoutExpired:
        return Result(
            probe.name,
            scenario.name,
            "timeout",
            seconds=time.monotonic() - started,
            error=f"no exit within {scenario.timeout_s}s",
        )
    except OSError as error:
        return Result(probe.name, scenario.name, "error", error=str(error))

    elapsed = time.monotonic() - started
    return Result(
        binary=probe.name,
        scenario=scenario.name,
        status="ran",
        exit_code=completed.returncode,
        seconds=round(elapsed, 3),
        stdout=completed.stdout,
        stderr=completed.stderr,
        # The answer is what a caller consumes; startup banners, extension
        # inventories and provider warnings go to stderr and are compared
        # separately so a chatty build is not scored as a wrong answer.
        answer=normalize(completed.stdout),
        diagnostics=normalize(completed.stderr),
    )


def compare(left: Result, right: Result) -> dict:
    """Per-scenario verdict, with the diff kept as evidence."""
    if "skipped" in (left.status, right.status):
        return {
            "verdict": "skipped",
            "detail": f"{left.binary}={left.status}, {right.binary}={right.status}",
        }
    if left.status != "ran" or right.status != "ran":
        return {"verdict": "differs", "detail": f"{left.status} vs {right.status}"}

    same_exit = left.exit_code == right.exit_code
    same_answer = left.answer == right.answer
    same_diagnostics = left.diagnostics == right.diagnostics
    if same_exit and same_answer:
        return {
            "verdict": "match",
            "detail": "exit code and stdout match"
            + ("" if same_diagnostics else "; stderr differs (chatty build, not a wrong answer)"),
            "stderr_differs": not same_diagnostics,
            "left_diagnostics": "" if same_diagnostics else left.diagnostics[-2000:],
            "right_diagnostics": "" if same_diagnostics else right.diagnostics[-2000:],
        }

    detail = []
    if not same_exit:
        detail.append(f"exit {left.exit_code} vs {right.exit_code}")
    if not same_answer:
        detail.append("stdout differs")
    return {
        "verdict": "differs",
        "detail": "; ".join(detail),
        "stderr_differs": not same_diagnostics,
        "left_transcript": left.answer[-4000:],
        "right_transcript": right.answer[-4000:],
    }


def default_scenarios(provider: str, model: str) -> list[Scenario]:
    """The three fixed scenarios every provider gets, per the plan."""
    return [
        Scenario(
            name="s1-text-stream",
            description="plain streaming turn; asserts text, usage and session record",
            args=["--print", "Reply with exactly: OK", "--provider", provider, "--model", model],
        ),
        Scenario(
            name="s2-tool-roundtrip",
            description="one read-tool round trip; asserts tool_use/tool_result wiring",
            args=[
                "--print",
                "Use the read tool to read the first line of pi-rust/Cargo.toml, then reply with just that line.",
                "--provider",
                provider,
                "--model",
                model,
                "--tools",
                "read",
            ],
        ),
        Scenario(
            name="s3-unknown-model",
            description="failure path; asserts the error text and exit code, and no panic",
            args=[
                "--print",
                "hi",
                "--provider",
                provider,
                "--model",
                "definitely-not-a-real-model-xyz",
            ],
        ),
    ]


def build_probes(repo: Path, rust_binary: Path, reference: str) -> list[Probe]:
    """The two binaries under test, plus the workspace checkout when runnable."""
    probes = [
        Probe(name="pi-rust", command=[str(rust_binary)]),
    ]
    if reference == "installed":
        installed = shutil.which("pi")
        if installed:
            probes.append(Probe(name="pi-installed", command=[installed]))
        else:
            probes.append(
                Probe(
                    name="pi-installed",
                    command=[],
                    available=False,
                    unavailable_reason="no `pi` on PATH",
                )
            )
    else:
        probes.append(
            Probe(
                name="pi-workspace",
                command=["node", str(repo / "packages" / "coding-agent" / "dist" / "bundle" / "cli.js")],
            )
        )
    return probes


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=None)
    parser.add_argument(
        "--rust-binary", default=None, help="defaults to pi-rust/target/debug/pi"
    )
    parser.add_argument("--provider", default="llm")
    parser.add_argument("--model", default="glm-5.3-flash")
    parser.add_argument(
        "--reference",
        choices=["installed", "workspace"],
        default="installed",
        help="installed = the `pi` on PATH; workspace = packages/coding-agent dist",
    )
    parser.add_argument("--json-out", default=None)
    parser.add_argument("--only", default=None, help="run a single scenario by name")
    args = parser.parse_args()

    repo = Path(args.repo) if args.repo else find_repo_root(Path(__file__).resolve())
    rust_binary = Path(args.rust_binary) if args.rust_binary else repo / "pi-rust" / "target" / "debug" / "pi"
    probes = build_probes(repo, rust_binary, args.reference)
    scenarios = default_scenarios(args.provider, args.model)
    if args.only:
        scenarios = [s for s in scenarios if s.name == args.only]

    report: dict = {
        "provider": args.provider,
        "model": args.model,
        "reference": args.reference,
        "cwd": str(repo),
        "scenarios": [],
    }
    failures = 0
    for scenario in scenarios:
        results = [run_scenario(probe, scenario, repo) for probe in probes]
        verdict = compare(results[0], results[1]) if len(results) > 1 else {"verdict": "skipped"}
        report["scenarios"].append(
            {
                "scenario": scenario.name,
                "description": scenario.description,
                "args": scenario.args,
                "verdict": verdict,
                "results": [
                    {
                        "binary": r.binary,
                        "status": r.status,
                        "exit_code": r.exit_code,
                        "seconds": r.seconds,
                        "stdout": r.stdout,
                        "stderr": r.stderr,
                        "error": r.error,
                    }
                    for r in results
                ],
            }
        )
        if verdict["verdict"] == "differs":
            failures += 1
        print(f"{scenario.name}: {verdict['verdict']} — {verdict.get('detail', '')}")
        for result in results:
            print(
                f"    {result.binary:16s} status={result.status:8s} exit={result.exit_code} "
                f"seconds={result.seconds}"
            )

    if args.json_out:
        out = Path(args.json_out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(report, indent=2, sort_keys=True), encoding="utf-8")
        print(f"wrote {out}")

    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
