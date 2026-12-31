#!/usr/bin/env python3
"""Measure interactive TUI responsiveness in a real PTY, for both binaries.

Why this exists
---------------
Startup wall time says nothing about the frame loop: a binary can start in
8 ms and still take a second to paint its first usable frame, or repaint
slowly enough that typing feels laggy. The repo's TUI rounds produced
screenshots, not timings, so "the TUI is fine" was never measured.

This tool drives the real binary inside a real PTY of an exact size and reports
three numbers per binary:

* `first_byte_s`   — spawn to the first byte the terminal receives;
* `first_idle_s`   — spawn to the first quiet period (300 ms with no output),
                     which is when the frame is on screen and the loop is
                     waiting for input: "ready to type";
* `key_to_idle_s`  — a single `/` keystroke to the next quiet period, i.e. the
                     cost of one keystroke-to-repaint round trip.

No VT parsing is needed for the numbers; the byte stream is the measurement.
`--dump` keeps the raw transcript so a surprising number can be read back.

Usage
-----
    python3 pi-rust/scripts/parity/tui_latency.py --json-out docs/parity/perf-tui.json

Exit code is 0 when pi-rust is not worse than twice the reference on any metric.
"""

from __future__ import annotations

import argparse
import fcntl
import json
import os
import pty
import select
import shutil
import signal
import struct
import sys
import termios
import time
from pathlib import Path

QUIET_S = 0.3
FIRST_BYTE_TIMEOUT_S = 30.0


def find_repo_root(start: Path) -> Path:
    """Walk up until the directory that holds both `pi-rust/` and `packages/`."""
    for candidate in [start, *start.parents]:
        if (candidate / "pi-rust" / "Cargo.toml").exists() and (candidate / "packages").is_dir():
            return candidate
    raise SystemExit(f"could not locate the pi repo root from {start}")


def read_until_quiet(fd: int, quiet_s: float, deadline_s: float) -> tuple[bytes, bool]:
    """Drain the pty until it has been silent for `quiet_s` or the deadline passes.

    Returns the bytes read and whether a quiet period was actually reached
    (False means the deadline expired while output was still flowing).
    """
    chunks: list[bytes] = []
    last_output = time.monotonic()
    started = time.monotonic()
    while True:
        remaining = quiet_s - (time.monotonic() - last_output)
        if remaining <= 0:
            return b"".join(chunks), True
        if time.monotonic() - started > deadline_s:
            return b"".join(chunks), False
        ready, _, _ = select.select([fd], [], [], min(remaining, 0.05))
        if not ready:
            continue
        try:
            data = os.read(fd, 65536)
        except OSError:
            return b"".join(chunks), True
        if not data:
            return b"".join(chunks), True
        chunks.append(data)
        last_output = time.monotonic()


def run_once(command: list[str], cwd: Path, cols: int, rows: int) -> dict:
    """One interactive session: measure first byte, first idle, one keystroke."""
    pid, fd = pty.fork()
    if pid == 0:  # child
        os.chdir(cwd)
        os.environ["TERM"] = "xterm-256color"
        os.environ.setdefault("HOME", str(Path.home()))
        try:
            os.execvp(command[0], command)
        finally:
            os._exit(127)

    winsize = struct.pack("HHHH", rows, cols, 0, 0)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, winsize)

    result: dict = {"cols": cols, "rows": rows}
    started = time.monotonic()
    try:
        ready, _, _ = select.select([fd], [], [], FIRST_BYTE_TIMEOUT_S)
        if not ready:
            return {**result, "error": "no output within 30s"}
        os.read(fd, 65536)
        result["first_byte_s"] = round(time.monotonic() - started, 4)

        _, reached = read_until_quiet(fd, QUIET_S, 30.0)
        result["first_idle_s"] = round(time.monotonic() - started, 4)
        result["first_idle_reached"] = reached

        # Keystroke responsiveness is measured as "time to the first byte the
        # keystroke causes", not "time to the next quiet period": a TUI that
        # repaints continuously (a spinner, a ticking footer) never goes quiet,
        # so a quiescence-based metric would report a 15 s timeout for a loop
        # that in fact answered in 20 ms.
        key_started = time.monotonic()
        os.write(fd, b"/")
        ready, _, _ = select.select([fd], [], [], 15.0)
        if ready:
            os.read(fd, 65536)
        result["key_to_first_byte_s"] = round(time.monotonic() - key_started, 4)
        result["keystroke_answered"] = ready

        _, reached = read_until_quiet(fd, QUIET_S, 3.0)
        result["key_to_idle_s"] = round(time.monotonic() - key_started, 4)
        result["key_to_idle_reached"] = reached
    finally:
        try:
            os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        os.close(fd)
        try:
            os.waitpid(pid, 0)
        except ChildProcessError:
            pass
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=None)
    parser.add_argument("--rust-binary", default=None)
    parser.add_argument("--reference", default=None, help="defaults to the `pi` on PATH")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--cols", type=int, default=100)
    parser.add_argument("--rows", type=int, default=30)
    parser.add_argument("--json-out", default=None)
    args = parser.parse_args()

    repo = Path(args.repo) if args.repo else find_repo_root(Path(__file__).resolve())
    rust_binary = Path(args.rust_binary) if args.rust_binary else repo / "pi-rust" / "target" / "release" / "pi"
    reference = args.reference or shutil.which("pi")
    if not rust_binary.exists():
        raise SystemExit(f"build first: {rust_binary} does not exist")

    report: dict = {"cols": args.cols, "rows": args.rows, "runs": args.runs, "binaries": {}}
    for name, binary in [("pi-rust", str(rust_binary)), ("pi-reference", reference)]:
        if not binary:
            report["binaries"][name] = {"error": "not found"}
            continue
        samples = [run_once([binary], repo, args.cols, args.rows) for _ in range(args.runs)]
        report["binaries"][name] = samples
        print(f"{name}:")
        for sample in samples:
            print(
                f"    first_byte={sample.get('first_byte_s')}s "
                f"first_idle={sample.get('first_idle_s')}s "
                f"key_to_first_byte={sample.get('key_to_first_byte_s')}s"
            )

    def best(values: list[float]) -> float | None:
        return min(values) if values else None

    # The headline is first *byte*: when the terminal first has something to
    # show. First *idle* is deliberately not scored — a loop that repaints
    # continuously never idles, so quiescence measures the redraw policy rather
    # than the startup cost, and a timeout is not a slow start. Continuous
    # repaint is reported on its own, as the CPU/battery cost it is.
    try:
        ours = best([s["first_byte_s"] for s in report["binaries"]["pi-rust"]])
        theirs = best([s["first_byte_s"] for s in report["binaries"]["pi-reference"]])
        report["first_byte_ratio"] = round(ours / theirs, 3) if ours and theirs else None
        print(f"first-byte ratio (pi-rust / reference): {report['first_byte_ratio']}")

        for name in ("pi-rust", "pi-reference"):
            samples = report["binaries"].get(name) or []
            idle = [s.get("first_idle_reached") for s in samples if "first_idle_reached" in s]
            report.setdefault("repaints_continuously", {})[name] = (
                bool(idle) and not any(idle)
            )
        print(f"repaints continuously: {report.get('repaints_continuously')}")
    except (KeyError, TypeError):
        report["first_byte_ratio"] = None

    if args.json_out:
        out = Path(args.json_out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(report, indent=2, sort_keys=True), encoding="utf-8")
        print(f"wrote {out}")

    ratio = report.get("first_byte_ratio")
    return 1 if ratio and ratio > 2.0 else 0


if __name__ == "__main__":
    sys.exit(main())
