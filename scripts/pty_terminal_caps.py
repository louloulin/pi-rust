#!/usr/bin/env python3
"""Assert on the raw escape-sequence stream `ProcessTerminal` writes to a tty.

`cargo test` cannot see stdout bytes: every pi-tui test drives the layout
engine against an in-process `Buffer`, so a mode that is never requested
looks identical to one that is. `tests/layout_pty.rs` has the same gap
despite its name — it spawns no pty.

This harness runs `examples/pty_terminal_caps.rs` on the far side of a real
pty and reads what actually reaches the wire, then checks the properties the
terminal-capability work (plan §6 M3) is supposed to buy:

  1. `ESC [ ?1004h`  — focus-change reporting is requested on enter, and
     `ESC [ ?1004l` releases it, so `FocusGained`/`FocusLost` (consumed at
     `pi-coding-agent/src/interactive/mod.rs:2906/2921/2933`) can fire at all.
  2. `ESC [ ?2026h` … `ESC [ ?2026l` — a synchronized-output pair brackets
     every frame, so a fast repaint is presented in one go instead of
     streaming out row by row.
  3. Balanced pairs — no mode is left enabled when the process exits.
  4. The keyboard-protocol handshake (checks 1-3 are re-run for every run;
     the pty also plays the terminal, answering the query or staying
     silent, so `classify` is exercised over a real tty rather than only in
     unit tests).

Usage
-----
    python3 pi-rust/scripts/pty_terminal_caps.py

Exit code 0 = all checks passed, 1 = a check failed or the probe could not run.
"""

from __future__ import annotations

import fcntl
import os
import pty
import select
import struct
import sys
import termios
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BINARY = os.path.join(REPO, "target", "debug", "examples", "pty_terminal_caps")

FOCUS_ON = b"\x1b[?1004h"
FOCUS_OFF = b"\x1b[?1004l"
SYNC_ON = b"\x1b[?2026h"
SYNC_OFF = b"\x1b[?2026l"

# The keyboard-protocol handshake, byte for byte
# (`crates/pi-tui/src/terminal/keyboard_protocol.rs`).
KB_PUSH = b"\x1b[>7u"
KB_QUERY = b"\x1b[?u"
DA_SENTINEL = b"\x1b[c"
MOD_ON = b"\x1b[>4;2m"
MOD_OFF = b"\x1b[>4;0m"
KB_POP = b"\x1b[<u"

# The driver draws exactly this many frames; anything else means the
# lifecycle changed underneath the assertions below.
EXPECTED_FRAMES = 2

# How the pty answers the query, per scenario. A real terminal either knows
# the kitty protocol (`CSI ? flags u`), does not and says so with the device
# attributes reply, or says both. Staying silent is the fourth case and the
# only one that costs the full timeout.
SCENARIOS = [
    ("silent terminal", b"", False),
    ("kitty terminal", b"\x1b[?7u", False),
    ("non-kitty terminal", b"\x1b[?62;c", True),
    ("kitty that also answers the DA", b"\x1b[?7u\x1b[?62;c", False),
]


def capture(
    binary: str,
    cols: int = 80,
    rows: int = 24,
    timeout: float = 20.0,
    reply: bytes = b"",
) -> bytes:
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
    pid = os.fork()
    if pid == 0:  # child
        try:
            os.close(master)
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            os.dup2(slave, 0)
            os.dup2(slave, 1)
            os.dup2(slave, 2)
            if slave > 2:
                os.close(slave)
            os.execv(binary, [binary])
        except Exception as exc:  # pragma: no cover - child side
            sys.stderr.write(f"exec failed: {exc}\n")
        os._exit(127)

    os.close(slave)
    out = bytearray()
    replied = False
    deadline = time.monotonic() + timeout
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            os.kill(pid, 9)
            raise TimeoutError(f"driver produced no exit within {timeout}s")
        readable, _, _ = select.select([master], [], [], min(0.5, remaining))
        if readable:
            try:
                chunk = os.read(master, 65536)
            except OSError:
                break
            if not chunk:
                break
            out += chunk
            # Play the terminal: answer once, as soon as the query is on the
            # wire. The driver polls for 200 ms, so this has to land inside
            # that window — it does, the write follows the read that saw it.
            if reply and not replied and KB_QUERY in bytes(out):
                os.write(master, reply)
                replied = True
        done, _ = os.waitpid(pid, os.WNOHANG)
        if done == pid and not readable:
            # Drain whatever the kernel buffered before exit.
            while True:
                try:
                    chunk = os.read(master, 65536)
                except OSError:
                    break
                if not chunk:
                    break
                out += chunk
            break
    os.close(master)
    return bytes(out)


def check(label: str, ok: bool, detail: str) -> bool:
    print(f"{'PASS' if ok else 'FAIL'}  {label}" + (f" — {detail}" if detail else ""))
    return ok


def capability_checks(stream: bytes) -> list[bool]:
    """The focus-change and synchronized-output properties, which depend only
    on the pty and not on how the terminal answered the query."""
    frames_on = stream.count(SYNC_ON)
    frames_off = stream.count(SYNC_OFF)
    # The driver prints its marker only after `exit` returns, so a sync pair
    # closing before that marker is proof no frame left the mode on.
    marker = stream.rfind(b"DRIVER_ROWS=")
    return [
        check(
            "focus change requested on enter",
            stream.count(FOCUS_ON) == 1,
            f"found {stream.count(FOCUS_ON)} x ESC[?1004h",
        ),
        check(
            "focus change released on exit",
            stream.count(FOCUS_OFF) == 1,
            f"found {stream.count(FOCUS_OFF)} x ESC[?1004l",
        ),
        check(
            "every frame opens synchronized output",
            frames_on == EXPECTED_FRAMES,
            f"{frames_on} x ESC[?2026h for {EXPECTED_FRAMES} frames",
        ),
        check(
            "every frame closes synchronized output",
            frames_off == frames_on,
            f"{frames_off} x ESC[?2026l against {frames_on} opens",
        ),
        check(
            "the first frame is closed before the second opens",
            stream.find(SYNC_OFF) < stream.find(SYNC_ON, stream.find(SYNC_ON) + 1),
            "the pairs nest rather than overlap",
        ),
        check(
            "sync output is closed before the process exits",
            marker != -1 and stream.rfind(SYNC_OFF) < marker,
            "no frame left the mode on at exit",
        ),
    ]


def keyboard_checks(stream: bytes, wants_modify_other_keys: bool) -> list[bool]:
    query_at = stream.find(KB_QUERY)
    return [
        check(
            "the flags are pushed before anything is asked",
            stream.find(KB_PUSH) != -1 and stream.find(KB_PUSH) < query_at,
            f"ESC[>7u at {stream.find(KB_PUSH)}, query at {query_at}",
        ),
        check(
            "the DA sentinel follows the query",
            query_at != -1 and stream.find(DA_SENTINEL, query_at) != -1,
            "so a terminal without the protocol ends the wait immediately",
        ),
        check(
            "the handshake finishes before the first frame",
            query_at != -1 and stream.find(SYNC_ON) > query_at,
            "otherwise the reply would be parsed out of the frame stream",
        ),
        check(
            "the pushed flags are popped on exit",
            stream.count(KB_POP) == 1,
            f"found {stream.count(KB_POP)} x ESC[<u",
        ),
        check(
            "the modifyOtherKeys fallback follows the terminal's answer",
            (stream.count(MOD_ON) == 1) == wants_modify_other_keys,
            f"found {stream.count(MOD_ON)} x ESC[>4;2m, expected "
            f"{1 if wants_modify_other_keys else 0}",
        ),
        check(
            "the fallback is turned back off on exit",
            (stream.count(MOD_OFF) == 1) == wants_modify_other_keys,
            f"found {stream.count(MOD_OFF)} x ESC[>4;0m, expected "
            f"{1 if wants_modify_other_keys else 0}",
        ),
        check(
            "the fallback is released after the flags are popped",
            stream.find(KB_POP) < stream.find(MOD_OFF),
            "a child process must not inherit either setting",
        )
        if wants_modify_other_keys
        else check(
            "the fallback is turned off before the pop when it was never on",
            stream.find(MOD_OFF) == -1 or stream.find(MOD_OFF) > stream.find(KB_POP),
            "no stray ESC[>4;0m ahead of the pop",
        ),
    ]


def main() -> int:
    if not os.path.exists(BINARY):
        sys.exit(
            f"missing {BINARY}\n"
            f"build it first: cargo build -p pi-tui --example pty_terminal_caps"
        )

    results: list[bool] = []
    for label, reply, wants_fallback in SCENARIOS:
        print(f"\n=== {label} " + "=" * (58 - len(label)))
        stream = capture(BINARY, reply=reply)
        if b"DRIVER_ROWS=" not in stream:
            sys.stderr.write("the driver never reached its final line; no bytes captured\n")
        results += capability_checks(stream)
        results += keyboard_checks(stream, wants_fallback)
        print(f"({len(stream)} bytes captured)")

    passed = all(results)
    print()
    print(f"{'ALL CHECKS PASSED' if passed else 'CHECKS FAILED'} — {len(results)} checks")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
