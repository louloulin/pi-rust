#!/usr/bin/env python3
"""Measure what a TUI writes to the terminal while nothing is happening.

Why this exists
---------------
`tui_latency.py` reports how fast the first frame appears and how quickly a
keystroke is answered, and it can say *whether* the stream kept going after the
screen went quiet. It cannot say how much traffic that was, or whether the
traffic was even different: a repaint that re-emits byte-identical escape
sequences costs the terminal a full redraw and buys nothing, and a repaint that
emits new content is a live animation. Those are different findings.

This tool drives the real binary in a real PTY, waits for the startup burst to
finish, then watches a fixed idle window and reports:

* `bytes_in_idle_window` / `chunks_per_s` - how much, how often;
* `distinct_digests` / `identical_chunks` - whether the payload ever *changed*.
  `identical_chunks: true` with a nonzero byte count is a repaint that draws the
  same picture: pure cost, no information;
* `cpu_s` - the process's own CPU time across the window, which is what the
  battery actually pays.

Run it with a throwaway `$HOME` (`HOME=$(mktemp -d) ...`) so the developer's
extensions cannot be the thing that is repainting.

Usage
-----
    HOME=$(mktemp -d) python3 pi-rust/scripts/parity/tui_idle_traffic.py \\
        --rust-binary pi-rust/target/release/pi \\
        --json-out pi-rust/docs/parity/tui-idle-traffic.json
"""

from __future__ import annotations

import argparse
import fcntl
import hashlib
import json
import os
import pathlib
import pty
import select
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time


def cpu_seconds(pid: int) -> float:
    """Cumulative CPU time of `pid` in seconds (0.0 when it already exited)."""
    result = subprocess.run(
        ["ps", "-o", "cputime=", "-p", str(pid)], capture_output=True, text=True
    )
    text = result.stdout.strip()
    if not text:
        return 0.0
    seconds = 0.0
    for part in text.split(":"):
        seconds = seconds * 60 + float(part)
    return seconds


def probe(
    binary: str,
    cols: int = 100,
    rows: int = 30,
    startup_quiet_s: float = 1.0,
    startup_deadline_s: float = 60.0,
    idle_s: float = 5.0,
) -> dict:
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
    home = tempfile.mkdtemp(prefix="pi-idle-traffic-home-")
    env = dict(os.environ)
    env["TERM"] = "xterm-256color"
    env["HOME"] = home
    proc = subprocess.Popen(
        [binary],
        stdin=slave,
        stdout=slave,
        stderr=slave,
        env=env,
        cwd=home,
        preexec_fn=os.setsid,
        close_fds=True,
    )
    os.close(slave)

    try:
        # Wait for the startup burst to end: the first quiet gap longer than
        # `startup_quiet_s` means the first frame is on screen and the loop is
        # waiting for input.
        deadline = time.time() + startup_deadline_s
        last_byte = time.time()
        while time.time() < deadline:
            ready, _, _ = select.select([master], [], [], 0.1)
            if ready:
                try:
                    if not os.read(master, 65536):
                        break
                except OSError:
                    break
                last_byte = time.time()
            elif time.time() - last_byte >= startup_quiet_s:
                break

        cpu_before = cpu_seconds(proc.pid)
        window: list[bytes] = []
        end = time.time() + idle_s
        while time.time() < end:
            ready, _, _ = select.select([master], [], [], 0.1)
            if not ready:
                continue
            try:
                chunk = os.read(master, 65536)
            except OSError:
                break
            if not chunk:
                break
            window.append(chunk)
        cpu_after = cpu_seconds(proc.pid)
    finally:
        try:
            os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        proc.wait()
        os.close(master)
        shutil.rmtree(home, ignore_errors=True)

    digests = {hashlib.sha1(chunk).hexdigest() for chunk in window}
    return {
        "cols": cols,
        "rows": rows,
        "idle_window_s": idle_s,
        "bytes_in_idle_window": sum(len(chunk) for chunk in window),
        "chunks": len(window),
        "chunks_per_s": round(len(window) / idle_s, 1),
        "distinct_chunks": len(digests),
        "identical_chunks": len(window) > 1 and len(digests) == 1,
        "cpu_s": round(cpu_after - cpu_before, 3),
        "sample_hex": [chunk.hex() for chunk in window[:2]],
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--rust-binary", default="pi-rust/target/release/pi")
    parser.add_argument("--reference", default=None, help="defaults to the `pi` on PATH")
    parser.add_argument("--cols", type=int, default=100)
    parser.add_argument("--rows", type=int, default=30)
    parser.add_argument("--idle-s", type=float, default=5.0)
    parser.add_argument("--json-out", default=None)
    args = parser.parse_args()

    repo = pathlib.Path(__file__).resolve().parents[3]
    rust_binary = str((repo / args.rust_binary) if not os.path.isabs(args.rust_binary) else args.rust_binary)
    reference = args.reference or shutil.which("pi")
    if reference is None:
        print("no reference binary (set --reference or put `pi` on PATH)", file=sys.stderr)
        return 1

    def describe(path: str) -> str:
        """Repo-relative when possible; an absolute path leaks the developer's
        home directory into a checked-in artifact."""
        try:
            return str(pathlib.Path(path).resolve().relative_to(repo))
        except ValueError:
            return path

    report: dict = {"binaries": {}}
    for name, binary in (("pi-rust", rust_binary), ("pi-reference", reference)):
        result = probe(binary, cols=args.cols, rows=args.rows, idle_s=args.idle_s)
        result["binary"] = describe(binary)
        report["binaries"][name] = result
        print(
            f"{name}: {result['bytes_in_idle_window']} B in {args.idle_s:g}s "
            f"({result['chunks_per_s']} chunks/s), distinct={result['distinct_chunks']}, "
            f"identical={result['identical_chunks']}, cpu={result['cpu_s']}s"
        )

    if args.json_out:
        path = repo / args.json_out
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(report, indent=2) + "\n")
        print(f"wrote {path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
