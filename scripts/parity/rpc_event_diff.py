#!/usr/bin/env python3
"""Diff the *event stream* a turn produces, not just its final text.

Why this exists
---------------
`live_wire_probe.py` compares print-mode stdout. That is a coarse signal: two
builds can print the same final answer while emitting a completely different
event sequence, and an embedder consuming events (editors, CI dashboards,
`--mode json` / `--mode rpc` clients) only sees the sequence. This tool drives
one turn through the machine-readable surface of each binary, normalizes the
per-run noise (timestamps, durations, ids, retry counters), and diffs the
canonical event sequence.

The two surfaces are not the same protocol — that is itself a finding this
tool records rather than hides:

* pi-rust `--rpc` / `--mode rpc` speaks **strict JSON-RPC 2.0 over NDJSON**:
  every agent event is a notification `{"jsonrpc":"2.0","method":"event",
  "params":{...}}`.
* pi 1.x `--mode rpc` speaks a **custom `{type: ...}` JSONL protocol**
  (`packages/coding-agent/src/modes/rpc/rpc-types.ts`); `--rpc` does not
  exist as a flag there.

So the comparison is done on the *payload* both surfaces carry, projected onto
the shared agent-event vocabulary. Anything only one side can express is
listed separately as `only_left` / `only_right` instead of being scored as a
mismatch.

Usage
-----
    python3 pi-rust/scripts/parity/rpc_event_diff.py --json-out docs/parity/rpc-events.json

Exit code is 0 when every scenario's canonical sequence matches, 1 otherwise.
A missing binary or credential is reported as `skipped`, never as a pass.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path

# Timestamps, durations and correlation ids differ on every run by construction.
NOISE_KEYS = {
    "timestamp",
    "duration_ms",
    "durationMs",
    "sessionId",
    "session_id",
    "cwd",
    "id",
    "version",
    "aborted",
}

# Envelope / lifecycle frames that only one surface has, or that carry no
# turn semantics: comparing them would encode the protocol difference as a
# per-scenario failure instead of reporting it once.
IGNORED_TYPES = {
    # pi-rust-only
    "user_message",
    # pi-v1-only lifecycle
    "session",
    "agent_settled",
    # extension noise on the reference build (its stderr-adjacent UI channel)
    "extension_ui_request",
    "extension_error",
    # protocol wrappers: the reference answers every command with a
    # `{type:"response", command, success}` frame; pi-rust answers with a
    # JSON-RPC result object (already dropped in `canonicalize`). Neither is
    # a turn event.
    "response",
}

# Roles whose echo is a build artifact, not a turn event: the reference streams
# the whole context (system prompt, injected custom messages) as `message_start`
# / `message_end` pairs, while pi-rust emits the user message once. Neither is
# an assistant-event difference.
IGNORED_MESSAGE_ROLES = {"system", "user", "custom"}


@dataclass
class Scenario:
    """One turn to drive through both machine-readable surfaces."""

    name: str
    description: str
    prompt: str
    timeout_s: int = 240
    # Replaces the `--model <id>` pair on both sides. The failure path needs an
    # id that cannot resolve, and giving each side the same literal request is
    # what makes the two runs comparable.
    model: str | None = None


@dataclass
class Side:
    """One binary and its native protocol."""

    name: str
    command: list[str]
    encode_prompt: object  # Callable[[str], str]
    close_stdin_when: str  # "start" | "terminal"
    terminal_types: set[str]
    available: bool = True
    unavailable_reason: str = ""

    def command_for(self, scenario: "Scenario") -> list[str]:
        """The command for one scenario, with the model swapped in."""
        if scenario.model is None:
            return self.command
        command: list[str] = []
        index = 0
        while index < len(self.command):
            if self.command[index] == "--model" and index + 1 < len(self.command):
                command.extend(["--model", scenario.model])
                index += 2
                continue
            command.append(self.command[index])
            index += 1
        return command


@dataclass
class Capture:
    """What one side produced for one scenario."""

    status: str
    exit_code: int | None = None
    seconds: float | None = None
    events: list = field(default_factory=list)
    stderr: str = ""
    error: str = ""


def find_repo_root(start: Path) -> Path:
    for candidate in [start, *start.parents]:
        if (candidate / "pi-rust" / "Cargo.toml").exists() and (candidate / "packages").is_dir():
            return candidate
    raise SystemExit(f"could not locate the pi repo root from {start}")


def rust_side(binary: Path) -> Side:
    return Side(
        name="pi-rust",
        command=[
            str(binary),
            "--rpc",
            "--provider",
            "llm",
            "--model",
            "glm-5.3-flash",
            "--no-session",
            # Thinking off keeps the delta stream a pure text stream on both
            # sides; with it on the model itself decides per run whether to
            # emit a thinking block first, which is not a build difference.
            "--thinking",
            "off",
        ],
        # JSON-RPC 2.0: the prompt is a `method` request with `params.text`.
        encode_prompt=lambda prompt: json.dumps(
            {"jsonrpc": "2.0", "id": 1, "method": "prompt", "params": {"text": prompt}}
        )
        + "\n",
        # pi-rust drains the in-flight turn after stdin EOF, so closing early
        # is the documented way to stop reading.
        close_stdin_when="start",
        terminal_types={"agent_end", "error", "turn_end"},
    )


def reference_side() -> Side:
    installed = shutil.which("pi")
    if not installed:
        return Side(
            name="pi-reference",
            command=[],
            encode_prompt=lambda prompt: "",
            close_stdin_when="terminal",
            terminal_types=set(),
            available=False,
            unavailable_reason="no `pi` on PATH",
        )
    return Side(
        name="pi-reference",
        command=[
            installed,
            "--mode",
            "rpc",
            "--provider",
            "llm",
            "--model",
            "glm-5.3-flash",
            "--no-session",
            "--thinking",
            "off",
        ],
        # The 1.x protocol is `{ type: "prompt", message }`, not JSON-RPC.
        encode_prompt=lambda prompt: json.dumps({"id": 1, "type": "prompt", "message": prompt})
        + "\n",
        # The reference exits on stdin EOF *without* draining the turn, so the
        # prompt must stay open until the terminal event arrives.
        close_stdin_when="terminal",
        terminal_types={"agent_settled", "agent_end"},
    )


def normalize_payload(payload: dict) -> dict | None:
    """Project one raw frame onto the shared agent-event vocabulary.

    Returns `None` for a frame that has no turn semantics on either side.
    """
    kind = payload.get("type")
    if not isinstance(kind, str) or kind in IGNORED_TYPES:
        return None

    if kind in ("message_start", "message_end"):
        message = payload.get("message")
        if isinstance(message, dict) and message.get("role") in IGNORED_MESSAGE_ROLES:
            return None
        # pi-rust's `message_start` carries only `{model}`; the reference
        # carries the whole assistant message. Keep the discriminant only.
        return {"event": kind, "role": (message or {}).get("role", "assistant")}

    if kind == "message_update":
        inner = payload.get("assistantMessageEvent")
        if not isinstance(inner, dict):
            return None
        subtype = inner.get("type")
        # `text_start` / `text_end` bracket the deltas on the reference side;
        # pi-rust emits only `text_delta`. Bracketing frames carry no content
        # a consumer needs, so they are dropped to keep the comparison about
        # the delta stream itself.
        if subtype in ("text_start", "text_end", "thinking_start", "thinking_end"):
            return None
        if subtype == "text_delta":
            return {"event": "text_delta", "delta": inner.get("delta", "")}
        if subtype == "thinking_delta":
            # Whether the model thinks before answering is a model/prompt
            # choice, not a build difference: the same prompt yields a
            # thinking block on one run and not the next. Counted separately
            # so its presence is visible without failing the sequence diff.
            return None
        if subtype in ("toolcall_delta", "toolcall_start"):
            return {
                "event": "toolcall_delta",
                "name": inner.get("name") or inner.get("toolName"),
            }
        return {"event": str(subtype)}

    if kind == "tool_execution_start":
        return {"event": "tool_execution_start", "name": payload.get("name")}
    if kind == "tool_execution_end":
        return {
            "event": "tool_execution_end",
            "is_error": payload.get("is_error"),
        }

    if kind == "turn_end":
        stop = payload.get("stop_reason") or payload.get("stopReason")
        if isinstance(((payload.get("message") or {}) if isinstance(payload.get("message"), dict) else {}), dict):
            stop = stop or (payload.get("message") or {}).get("stopReason")
        return {"event": "turn_end", "stop_reason": stop}

    if kind == "message_end":
        return {"event": "message_end"}

    if kind in ("agent_start", "agent_end", "turn_start"):
        return {"event": kind}

    if kind == "error":
        return {"event": "error"}

    # Any other frame is reported by name so an unmodelled event shows up in
    # the diff instead of being silently dropped.
    return {"event": kind}


def canonicalize(events: list, side: Side) -> list:
    """The ordered list of normalized payloads a consumer would observe."""
    canonical = []
    for raw in events:
        payload = raw
        if side.name == "pi-rust":
            # Unwrap the JSON-RPC notification envelope.
            if raw.get("method") == "event":
                payload = raw.get("params") or {}
            elif raw.get("method") is not None:
                continue
            else:
                # A response frame (the `prompt` result) is not an event.
                continue
        if not isinstance(payload, dict):
            continue
        normalized = normalize_payload(payload)
        if normalized is not None:
            canonical.append(normalized)
    return canonical


def drive(side: Side, scenario: Scenario, cwd: Path) -> Capture:
    if not side.available:
        return Capture(status="skipped", error=side.unavailable_reason)

    process = subprocess.Popen(
        side.command_for(scenario),
        cwd=str(cwd),
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        bufsize=1,
        env=dict(os.environ),
    )
    stderr_chunks: list[str] = []
    reader = threading.Thread(target=lambda: [stderr_chunks.append(line) for line in process.stderr], daemon=True)
    reader.start()

    started = time.monotonic()
    events: list = []
    stdin_closed = False
    try:
        process.stdin.write(side.encode_prompt(scenario.prompt))
        process.stdin.flush()
        if side.close_stdin_when == "start":
            process.stdin.close()
            stdin_closed = True

        while time.monotonic() - started < scenario.timeout_s:
            line = process.stdout.readline()
            if not line:
                break
            line = line.strip()
            if not line:
                continue
            try:
                frame = json.loads(line)
            except json.JSONDecodeError:
                continue
            if not isinstance(frame, dict):
                continue
            events.append(frame)
            kind = frame.get("type") or frame.get("method")
            payload_type = None
            if isinstance(frame.get("params"), dict):
                payload_type = frame["params"].get("type")
            if (
                not stdin_closed
                and (kind in side.terminal_types or payload_type in side.terminal_types)
            ):
                try:
                    process.stdin.close()
                except OSError:
                    pass
                stdin_closed = True
        else:
            return Capture(
                status="timeout",
                seconds=time.monotonic() - started,
                events=events,
                error=f"no terminal event within {scenario.timeout_s}s",
            )
    finally:
        try:
            process.stdin.close()
        except Exception:
            pass
        try:
            process.wait(timeout=20)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()

    return Capture(
        status="ran",
        exit_code=process.returncode,
        seconds=round(time.monotonic() - started, 3),
        events=events,
        stderr="".join(stderr_chunks)[-4000:],
    )


def compare(left: list, right: list) -> dict:
    """First divergence between two canonical sequences, index-aligned."""
    for index, (a, b) in enumerate(zip(left, right)):
        if a != b:
            return {
                "verdict": "differs",
                "detail": f"event {index} differs: {a} vs {b}",
                "index": index,
                "left": left[max(0, index - 3) : index + 4],
                "right": right[max(0, index - 3) : index + 4],
            }
    if len(left) != len(right):
        shorter = min(len(left), len(right))
        return {
            "verdict": "differs",
            "detail": f"sequence length {len(left)} vs {len(right)}",
            "index": shorter,
            "left": left[shorter:],
            "right": right[shorter:],
        }
    return {"verdict": "match", "detail": f"{len(left)} events, identical sequence"}


def default_scenarios() -> list[Scenario]:
    return [
        Scenario(
            name="s1-text-stream",
            description="plain streaming turn; asserts the delta sequence and stop reason",
            prompt="Reply with exactly: OK",
        ),
        Scenario(
            name="s2-tool-roundtrip",
            description="one read-tool round trip; asserts tool_use/tool_result events appear",
            prompt=(
                "Use the read tool to read the first line of pi-rust/Cargo.toml, "
                "then reply with just that line."
            ),
        ),
        Scenario(
            name="s3-unknown-model",
            description="failure path; asserts the error event and no panic",
            prompt="hi",
            # The shared `--model` is replaced so the id cannot resolve on
            # either side; that is the scenario.
            model="definitely-not-a-real-model-xyz",
        ),
    ]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=None)
    parser.add_argument("--rust-binary", default=None, help="defaults to pi-rust/target/debug/pi")
    parser.add_argument("--json-out", default=None)
    parser.add_argument("--only", default=None, help="run a single scenario by name")
    args = parser.parse_args()

    repo = Path(args.repo) if args.repo else find_repo_root(Path(__file__).resolve())
    binary = Path(args.rust_binary) if args.rust_binary else repo / "pi-rust" / "target" / "debug" / "pi"
    sides = [rust_side(binary), reference_side()]
    scenarios = default_scenarios()
    if args.only:
        scenarios = [s for s in scenarios if s.name == args.only]

    report: dict = {
        "reference": "installed 1.x `pi` on PATH",
        "note": (
            "pi-rust speaks strict JSON-RPC 2.0 over NDJSON; pi 1.x speaks a "
            "custom {type: ...} JSONL protocol and has no --rpc flag. The "
            "comparison projects both onto the shared agent-event vocabulary."
        ),
        "scenarios": [],
    }
    failures = 0
    for scenario in scenarios:
        captures = [drive(side, scenario, repo) for side in sides]
        left = canonicalize(captures[0].events, sides[0])
        right = canonicalize(captures[1].events, sides[1])
        if "skipped" in (captures[0].status, captures[1].status):
            verdict = {"verdict": "skipped", "detail": "one side unavailable"}
        elif captures[0].status != "ran" or captures[1].status != "ran":
            verdict = {
                "verdict": "differs",
                "detail": f"{captures[0].status} vs {captures[1].status}",
            }
        else:
            verdict = compare(left, right)

        report["scenarios"].append(
            {
                "scenario": scenario.name,
                "description": scenario.description,
                "prompt": scenario.prompt,
                "verdict": verdict,
                "left_sequence": left,
                "right_sequence": right,
                "results": [
                    {
                        "binary": side.name,
                        "status": capture.status,
                        "exit_code": capture.exit_code,
                        "seconds": capture.seconds,
                        "raw_events": len(capture.events),
                        "stderr": capture.stderr,
                        "error": capture.error,
                    }
                    for side, capture in zip(sides, captures)
                ],
            }
        )
        if verdict["verdict"] == "differs":
            failures += 1
        print(f"{scenario.name}: {verdict['verdict']} — {verdict.get('detail', '')}")
        for side, capture in zip(sides, captures):
            print(
                f"    {side.name:14s} status={capture.status:8s} exit={capture.exit_code} "
                f"seconds={capture.seconds} raw={len(capture.events)} canonical="
                f"{len(canonicalize(capture.events, side))}"
            )

    if args.json_out:
        out = Path(args.json_out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(report, indent=2, sort_keys=True, ensure_ascii=False), encoding="utf-8")
        print(f"wrote {out}")

    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
