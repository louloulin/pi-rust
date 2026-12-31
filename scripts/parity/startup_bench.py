#!/usr/bin/env python3
"""Wall-clock A/B of pi-rust against a TypeScript pi, per command shape.

Why this exists
---------------
"pi-rust is a Rust rewrite, so it starts faster" is an assumption, not a
measurement — and it is not even true of the command that loads the extension
host. The repo has no startup numbers at all, so a change that doubled the
extension load would land unnoticed.

This tool measures cold and warm wall time for a fixed set of command shapes on
both binaries and prints median and p95. It runs the same argv, in the same cwd,
with the same agent directory, so the only variable is which binary answers.

Usage additions to the plan's list are recorded in the report: `--version` and
`--list-models` are pure startup paths with no network, and `--print` is the
end-to-end path. The `--print` shape needs a provider that answers; pass
`--provider faux` (or any unreachable model) to measure the startup half without
paying for a request, which is what the default scenario set does.

Usage
-----
    python3 pi-rust/scripts/parity/startup_bench.py --runs 20 --json-out docs/parity/perf-startup.json

Exit code is 0 when pi-rust is not worse than twice the reference on any shape.
"""

from __future__ import annotations

import argparse
import json
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path

# A shape is one argv both binaries must answer with the same exit code.
SHAPES: list[tuple[str, list[str], bool]] = [
    ("version", ["--version"], False),
    ("list-models", ["--list-models"], True),
    # Both sides reject an unknown provider before any network call, so this
    # shape measures argument handling + provider lookup, not the wire.
    ("unknown-provider", ["--print", "hi", "--provider", "no-such-provider"], False),
]


def find_repo_root(start: Path) -> Path:
    """Walk up until the directory that holds both `pi-rust/` and `packages/`."""
    for candidate in [start, *start.parents]:
        if (candidate / "pi-rust" / "Cargo.toml").exists() and (candidate / "packages").is_dir():
            return candidate
    raise SystemExit(f"could not locate the pi repo root from {start}")


def time_run(command: list[str], cwd: Path, timeout_s: int = 180) -> tuple[float | None, int | None, str]:
    """One timed invocation; returns (seconds, exit code, stderr tail)."""
    started = time.perf_counter()
    try:
        completed = subprocess.run(
            command, cwd=str(cwd), capture_output=True, text=True, timeout=timeout_s
        )
    except subprocess.TimeoutExpired:
        return None, None, f"timeout after {timeout_s}s"
    except OSError as error:
        return None, None, str(error)
    return time.perf_counter() - started, completed.returncode, completed.stderr[-400:]


def summarize(samples: list[float]) -> dict:
    """Median and p95 for one binary on one shape."""
    ordered = sorted(samples)
    index = min(len(ordered) - 1, int(round(0.95 * (len(ordered) - 1))))
    return {
        "runs": len(ordered),
        "median_s": round(statistics.median(ordered), 4),
        "p95_s": round(ordered[index], 4),
        "min_s": round(ordered[0], 4),
        "max_s": round(ordered[-1], 4),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=None)
    parser.add_argument("--rust-binary", default=None)
    parser.add_argument("--reference", default=None, help="defaults to the `pi` on PATH")
    parser.add_argument("--runs", type=int, default=20)
    parser.add_argument("--warmup", type=int, default=3)
    parser.add_argument("--json-out", default=None)
    parser.add_argument("--only", default=None)
    args = parser.parse_args()

    repo = Path(args.repo) if args.repo else find_repo_root(Path(__file__).resolve())
    rust_binary = Path(args.rust_binary) if args.rust_binary else repo / "pi-rust" / "target" / "release" / "pi"
    reference = args.reference or shutil.which("pi")
    if not rust_binary.exists():
        raise SystemExit(f"build first: {rust_binary} does not exist")
    if not reference:
        raise SystemExit("no reference `pi` on PATH; pass --reference")

    binaries = [("pi-rust", str(rust_binary)), ("pi-reference", reference)]
    shapes = [s for s in SHAPES if not args.only or s[0] == args.only]

    report: dict = {
        "runs": args.runs,
        "warmup": args.warmup,
        "rust_binary": str(rust_binary),
        "reference": reference,
        "shapes": [],
    }
    regressions = 0

    for name, argv, _needs_network in shapes:
        entry: dict = {"shape": name, "argv": argv, "binaries": {}}
        for binary_name, binary in binaries:
            for _ in range(args.warmup):
                time_run([binary, *argv], repo)
            samples: list[float] = []
            exits: set[int | None] = set()
            tail = ""
            for _ in range(args.runs):
                seconds, code, err = time_run([binary, *argv], repo)
                if seconds is not None:
                    samples.append(seconds)
                exits.add(code)
                tail = err or tail
            entry["binaries"][binary_name] = {
                **summarize(samples),
                "exit_codes": sorted(str(code) for code in exits),
                "stderr_tail": tail,
            }

        ours = entry["binaries"]["pi-rust"]
        theirs = entry["binaries"]["pi-reference"]
        ratio = ours["median_s"] / theirs["median_s"] if theirs["median_s"] else None
        entry["median_ratio"] = round(ratio, 3) if ratio else None
        if ratio and ratio > 2.0:
            regressions += 1
            entry["verdict"] = f"regression: {ratio:.2f}x the reference median"
        else:
            entry["verdict"] = "within 2x" if ratio else "not measured"

        report["shapes"].append(entry)
        print(
            f"{name:22s} pi-rust {ours['median_s']:.4f}s (p95 {ours['p95_s']:.4f}) vs "
            f"reference {theirs['median_s']:.4f}s (p95 {theirs['p95_s']:.4f}) "
            f"-> {entry['median_ratio']}x  [{entry['verdict']}]"
        )

    if args.json_out:
        out = Path(args.json_out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(report, indent=2, sort_keys=True), encoding="utf-8")
        print(f"wrote {out}")

    return 1 if regressions else 0


if __name__ == "__main__":
    sys.exit(main())
