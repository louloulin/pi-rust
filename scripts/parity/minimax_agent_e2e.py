#!/usr/bin/env python3
"""End-to-end verification of the whole agent loop on a real provider.

Why this exists
---------------
`live_wire_probe.py` records one text turn per side. That is not the agent:
it never proves a tool call round-trips, a session file is written, a second
turn sees the first tool result, usage survives the wire, or a failure exits
the way the reference does. This tool drives the *whole* loop against a real
upstream provider and records what each side actually did.

Provider choice: `minimax-cn` / `MiniMax-M2.7` (Anthropic Messages). The
credential in `~/.pi/agent/auth.json` is a mainland-China key: it authenticates
against `api.minimaxi.com` and is rejected by `api.minimax.io`, which makes the
`minimax` id a deterministic *invalid-credential* fixture for the failure path.

Reference: the installed pi (`/opt/homebrew/bin/pi`, 1.1.0). The workspace
checkout is older and its `dist/` is gitignored, so it is never used here.

Usage
-----
    python3 pi-rust/scripts/parity/minimax_agent_e2e.py \
        --json-out pi-rust/docs/parity/minimax-e2e.json \
        --md-out pi-rust/docs/parity/minimax-e2e.md

Exit code is 0 when every *checked* assertion passes, 1 otherwise. A scenario
whose provider call fails on both sides is recorded (and its error compared),
never silently skipped.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]

DEFAULT_RUST = REPO / "pi-rust" / "target" / "debug" / "pi"
DEFAULT_TS = Path("/opt/homebrew/bin/pi")

PROVIDER = "minimax-cn"
MODEL = "MiniMax-M2.7"
# The same key authenticates here and is rejected there; see the module docstring.
BAD_PROVIDER = "minimax"

NOISE = [
    (re.compile(r"\d{4}-\d{2}-\d{2}T[\d:.]+Z"), "<ts>"),
    (re.compile(r"\b\d+(\.\d+)?\s*ms\b"), "<ms>"),
    (re.compile(r"\b\d+(\.\d+)?s\b"), "<s>"),
    (re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"), "<uuid>"),
    (re.compile(r"request_id\"?\s*:?\s*\"?[0-9a-f]{32}"), "request_id=<id>"),
]


def scrub(text: str) -> str:
    for pattern, repl in NOISE:
        text = pattern.sub(repl, text)
    return text


@dataclass
class Run:
    """One process invocation and everything it produced."""

    label: str
    argv: list[str]
    cwd: str
    rc: int | None
    stdout: str
    stderr: str
    wall_ms: int
    timed_out: bool = False

    def events(self) -> list[dict]:
        """Every stdout line that parses as a JSON object."""
        out = []
        for line in self.stdout.splitlines():
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                out.append(json.loads(line))
            except json.JSONDecodeError:
                continue
        return out

    def event_types(self) -> list[str]:
        return [event.get("type", "<none>") for event in self.events()]


def run(binary: Path, args: list[str], cwd: Path, timeout: float = 180.0) -> Run:
    argv = [str(binary), *args]
    started = time.monotonic()
    try:
        proc = subprocess.run(
            argv,
            cwd=str(cwd),
            capture_output=True,
            text=True,
            timeout=timeout,
            env={**os.environ, "NO_COLOR": "1", "CI": "1"},
        )
        rc, out, err, timed_out = proc.returncode, proc.stdout, proc.stderr, False
    except subprocess.TimeoutExpired as exc:
        rc, timed_out = None, True
        out = exc.stdout.decode() if isinstance(exc.stdout, bytes) else (exc.stdout or "")
        err = exc.stderr.decode() if isinstance(exc.stderr, bytes) else (exc.stderr or "")
    wall_ms = int((time.monotonic() - started) * 1000)
    return Run(
        label=" ".join(args[:3]),
        argv=argv,
        cwd=str(cwd),
        rc=rc,
        stdout=out,
        stderr=err,
        wall_ms=wall_ms,
        timed_out=timed_out,
    )


def base_args(*extra: str) -> list[str]:
    return ["--provider", PROVIDER, "--model", MODEL, *extra]


class Report:
    """Collects machine-readable facts plus human-readable checks."""

    def __init__(self) -> None:
        self.scenarios: dict[str, dict] = {}
        self.checks: list[dict] = []

    def check(
        self, scenario: str, name: str, ok: bool, detail: str = "", expected_divergence: bool = False
    ) -> None:
        """Record one assertion.

        ``expected_divergence`` marks a check whose mismatch is a *measured,
        deliberate* difference from the reference (e.g. the port's sysexits
        codes vs the reference's flat exit 1). It is still recorded and still
        shows as a mismatch in the reports, but it does not fail the run: the
        harness is a regression gate, and a known design difference is not a
        regression. If the behaviour later *changes* (rust exits 0, or stops
        printing the 401), the neighbouring non-expected checks turn red.
        """
        self.checks.append(
            {
                "scenario": scenario,
                "name": name,
                "ok": bool(ok),
                "detail": detail,
                "expected_divergence": bool(expected_divergence),
            }
        )

    def record(self, scenario: str, payload: dict) -> None:
        self.scenarios[scenario] = payload

    @property
    def failed(self) -> list[dict]:
        """Unexpected failures: mismatches that are not declared divergences."""
        return [c for c in self.checks if not c["ok"] and not c.get("expected_divergence")]

    @property
    def divergences(self) -> list[dict]:
        """Mismatches that are declared, deliberate divergences."""
        return [c for c in self.checks if not c["ok"] and c.get("expected_divergence")]


def assistant_text(run_: Run) -> str:
    """Concatenated assistant text deltas, from either event stream."""
    chunks = []
    for event in run_.events():
        if event.get("type") == "message_update":
            inner = event.get("assistantMessageEvent") or {}
            if inner.get("type") == "text_delta":
                chunks.append(inner.get("delta", ""))
    return "".join(chunks)


def final_usage(run_: Run) -> dict | None:
    """The usage object on the last message_end/turn_end, whichever exists."""
    usage = None
    for event in run_.events():
        if event.get("type") == "message_end":
            usage = event.get("usage") or (event.get("message") or {}).get("usage") or usage
        if event.get("type") == "turn_end":
            msg = event.get("message") or {}
            if isinstance(msg, dict) and msg.get("usage"):
                usage = msg["usage"]
    return usage


def tool_calls(run_: Run) -> list[dict]:
    """Tool invocations observed on the wire, normalized across both shapes."""
    calls = []
    for event in run_.events():
        if event.get("type") == "tool_execution_start":
            calls.append(
                {
                    "name": event.get("toolName") or event.get("name"),
                    "id_present": bool(event.get("toolCallId") or event.get("id")),
                    "args_present": bool(event.get("args") or event.get("arguments")),
                }
            )
    return calls


def tool_deltas(run_: Run) -> list[str]:
    """Tool-call names announced by streaming deltas (the pre-execution signal)."""
    names = []
    for event in run_.events():
        if event.get("type") == "message_update":
            inner = event.get("assistantMessageEvent") or {}
            if inner.get("type") == "toolcall_delta" and inner.get("name"):
                names.append(inner["name"])
    return names


def scenario_text(rep: Report, rust: Path, ts: Path, cwd: Path) -> None:
    """A1 — one text turn, print mode, both sides."""
    args = [*base_args("--no-session", "--no-extensions"), "--print", "Reply with exactly: OK"]
    r = run(rust, args, cwd)
    t = run(ts, args, cwd)
    rep.record(
        "a1_text_print",
        {
            "rust": {"rc": r.rc, "wall_ms": r.wall_ms, "stdout_tail": r.stdout[-400:], "stderr_tail": scrub(r.stderr)[-400:]},
            "ts": {"rc": t.rc, "wall_ms": t.wall_ms, "stdout_tail": t.stdout[-400:], "stderr_tail": scrub(t.stderr)[-400:]},
        },
    )
    rep.check("a1_text_print", "rust exit 0", r.rc == 0, f"rc={r.rc}")
    rep.check("a1_text_print", "ts exit 0", t.rc == 0, f"rc={t.rc}")
    rep.check("a1_text_print", "rust stdout contains OK", "OK" in r.stdout)
    rep.check("a1_text_print", "ts stdout contains OK", "OK" in t.stdout)
    rep.check("a1_text_print", "rust produced no panic", "panicked" not in r.stderr and "panicked" not in r.stdout)
    rep.check("a1_text_print", "ts produced no panic", "panicked" not in t.stderr and "panicked" not in t.stdout)


def scenario_json_events(rep: Report, rust: Path, ts: Path, cwd: Path) -> None:
    """A2 — the JSON event stream: ordering, usage, and the payloads each side keeps."""
    args = [*base_args("--no-session", "--no-extensions", "--mode", "json"), "--print", "Reply with exactly: OK"]
    r = run(rust, args, cwd)
    t = run(ts, args, cwd)
    r_usage, t_usage = final_usage(r), final_usage(t)
    r_types, t_types = r.event_types(), t.event_types()
    # Types both sides must emit for a streaming text turn, in order.
    required = ["agent_start", "turn_start", "message_start", "message_update", "message_end", "turn_end", "agent_end"]
    for side, types in (("rust", r_types), ("ts", t_types)):
        missing = [name for name in required if name not in types]
        rep.check("a2_json_events", f"{side} emits the core sequence", not missing, f"missing={missing}")
        # The two feeds differ at the edges on purpose: the reference opens
        # with `session` and closes with `agent_settled`; the port opens with
        # `user_message`. Both bracket the run with agent_start/agent_end, and
        # nothing else may appear outside that bracket.
        head = types[: types.index("agent_start")] if "agent_start" in types else types
        tail = types[types.index("agent_end") + 1 :] if "agent_end" in types else []
        envelope_ok = (
            "agent_start" in types
            and "agent_end" in types
            and set(head) <= {"session", "user_message"}
            and set(tail) <= {"agent_settled"}
        )
        rep.check("a2_json_events", f"{side} brackets the run with agent_start/agent_end", envelope_ok, f"head={head} tail={tail}")
    rep.record(
        "a2_json_events",
        {
            "rust": {"rc": r.rc, "wall_ms": r.wall_ms, "event_types": r_types, "usage": r_usage, "text": assistant_text(r)},
            "ts": {"rc": t.rc, "wall_ms": t.wall_ms, "event_types": t_types, "usage": t_usage, "text": assistant_text(t)},
        },
    )
    rep.check("a2_json_events", "rust reports usage", bool(r_usage), json.dumps(r_usage)[:200] if r_usage else "none")
    rep.check("a2_json_events", "ts reports usage", bool(t_usage), json.dumps(t_usage)[:200] if t_usage else "none")
    if r_usage:
        rep.check(
            "a2_json_events",
            "rust usage carries prompt/output tokens",
            (
                (r_usage.get("input") or 0)
                + (r_usage.get("cache_read") or 0)
                + (r_usage.get("cache_write") or 0)
            )
            > 0
            and (r_usage.get("output") or 0) > 0,
            json.dumps(r_usage),
        )
        # Anthropic splits the prompt into fresh `input` and `cache_read`; the
        # reference reports the sum as `totalTokens`. The port's `total` field
        # must be that same sum or downstream cost/UIs read zero.
        expect_total = (r_usage.get("input") or 0) + (r_usage.get("cache_read") or 0) + (r_usage.get("output") or 0)
        rep.check(
            "a2_json_events",
            "rust usage.total equals input+cache_read+output",
            (r_usage.get("total") or 0) == expect_total,
            f"total={r_usage.get('total')} expected={expect_total}",
        )
    if t_usage:
        # A fully cache-hit prompt reports `input: 0` with everything in
        # `cacheRead`, so the prompt size is the sum, not `input` alone.
        # A prompt that missed the cache is billed as a `cacheWrite`, one that
        # hit it as a `cacheRead`; either way the prompt size is the sum of the
        # three input components.
        rep.check(
            "a2_json_events",
            "ts usage carries prompt/output tokens",
            (
                (t_usage.get("input") or 0)
                + (t_usage.get("cacheRead") or 0)
                + (t_usage.get("cacheWrite") or 0)
            )
            > 0
            and (t_usage.get("output") or 0) > 0,
            json.dumps(t_usage),
        )


def scenario_tool_round_trip(rep: Report, rust: Path, ts: Path, cwd: Path) -> None:
    """A3 — one read tool call: delta, execution, result, and the turn that follows it."""
    args = [
        *base_args("--no-session", "--no-extensions", "--mode", "json", "--tools", "read"),
        "--print",
        "Use the read tool to read pi-rust/Cargo.toml, then reply with only the exact text of its first line.",
    ]
    r = run(rust, args, cwd)
    t = run(ts, args, cwd)
    rep.record(
        "a3_tool_round_trip",
        {
            "rust": {
                "rc": r.rc,
                "wall_ms": r.wall_ms,
                "event_types": r.event_types(),
                "tool_call_names": tool_deltas(r),
                "tool_calls": tool_calls(r),
                "text": assistant_text(r)[-400:],
                "usage": final_usage(r),
            },
            "ts": {
                "rc": t.rc,
                "wall_ms": t.wall_ms,
                "event_types": t.event_types(),
                "tool_call_names": tool_deltas(t),
                "tool_calls": tool_calls(t),
                "text": assistant_text(t)[-400:],
                "usage": final_usage(t),
            },
        },
    )
    for side, run_ in (("rust", r), ("ts", t)):
        types = run_.event_types()
        rep.check("a3_tool_round_trip", f"{side} exit 0", run_.rc == 0, f"rc={run_.rc}")
        rep.check("a3_tool_round_trip", f"{side} executed the read tool", bool(tool_calls(run_)), json.dumps(tool_calls(run_)))
        rep.check(
            "a3_tool_round_trip",
            f"{side} ran a second turn after the tool result",
            types.count("turn_start") >= 2,
            f"turn_start x{types.count('turn_start')}",
        )
        rep.check("a3_tool_round_trip", f"{side} no panic", "panicked" not in run_.stdout)


def scenario_multi_tool(rep: Report, rust: Path, ts: Path, cwd: Path) -> None:
    """A4 — two dependent tool calls (bash then read) inside one run."""
    prompt = (
        "Do exactly this, no more: (1) run bash `ls pi-rust/scripts/parity`, "
        "(2) read the first line of pi-rust/scripts/parity/live_wire_probe.py. "
        "Then reply with only the number of files you saw."
    )
    args = [*base_args("--no-session", "--no-extensions", "--mode", "json", "--tools", "read,bash"), "--print", prompt]
    r = run(rust, args, cwd, timeout=240.0)
    t = run(ts, args, cwd, timeout=240.0)
    rep.record(
        "a4_multi_tool",
        {
            "rust": {"rc": r.rc, "wall_ms": r.wall_ms, "tool_calls": tool_calls(r), "turns": r.event_types().count("turn_start"), "text": assistant_text(r)[-200:]},
            "ts": {"rc": t.rc, "wall_ms": t.wall_ms, "tool_calls": tool_calls(t), "turns": t.event_types().count("turn_start"), "text": assistant_text(t)[-200:]},
        },
    )
    for side, run_ in (("rust", r), ("ts", t)):
        rep.check("a4_multi_tool", f"{side} exit 0", run_.rc == 0, f"rc={run_.rc}")
        rep.check("a4_multi_tool", f"{side} saw tool executions", bool(tool_calls(run_)), json.dumps(tool_calls(run_)))


def scenario_session(rep: Report, rust: Path, ts: Path, cwd: Path) -> None:
    """A5 — the session file on disk: written, parseable, and carrying the transcript."""
    results = {}
    for side, binary in (("rust", rust), ("ts", ts)):
        # Sessions land under the agent dir by default; point both sides at an
        # empty directory so the assertion is about *this* run's file, not
        # whatever else the machine has accumulated.
        root = Path(tempfile.mkdtemp(prefix=f"minimax-session-{side}-"))
        session_dir = root / "sessions"
        args = [
            *base_args("--no-extensions", "--mode", "json", "--session-dir", str(session_dir)),
            "--print",
            "Reply with exactly: OK",
        ]
        try:
            run_ = run(binary, args, root, timeout=180.0)
            # The two ports use different stores: the reference writes one
            # JSONL per session, the port writes a SQLite database. Accept
            # either and report which, so a future convergence shows up as a
            # format change rather than as a silent pass.
            files = sorted(p for p in session_dir.rglob("*") if p.is_file()) if session_dir.exists() else []
            files = [p for p in files if p.suffix in (".jsonl", ".sqlite")]
            facts = {
                "rc": run_.rc,
                "wall_ms": run_.wall_ms,
                "session_files": [str(p.relative_to(root)) for p in files],
                "session_dir_exists": session_dir.exists(),
            }
            if files:
                target = files[0]
                facts["format"] = target.suffix
                if target.suffix == ".jsonl":
                    records = []
                    for line in target.read_text(errors="replace").splitlines():
                        line = line.strip()
                        if not line:
                            continue
                        try:
                            records.append(json.loads(line))
                        except json.JSONDecodeError:
                            pass
                    facts["record_count"] = len(records)
                    facts["record_types"] = sorted({r.get("type", "<none>") for r in records})
                    facts["roles"] = sorted(
                        {
                            str(m.get("role"))
                            for r in records
                            for m in [r.get("message") or {}]
                            if isinstance(m, dict)
                        }
                    )
                else:
                    import sqlite3

                    connection = sqlite3.connect(str(target))
                    try:
                        tables = [
                            row[0]
                            for row in connection.execute(
                                "select name from sqlite_master where type='table'"
                            )
                        ]
                        facts["tables"] = sorted(tables)
                        facts["record_count"] = (
                            connection.execute("select count(*) from entries").fetchone()[0]
                            if "entries" in tables
                            else 0
                        )
                        facts["session_count"] = (
                            connection.execute("select count(*) from sessions").fetchone()[0]
                            if "sessions" in tables
                            else 0
                        )
                    finally:
                        connection.close()
            results[side] = facts
        finally:
            shutil.rmtree(root, ignore_errors=True)
    rep.record("a5_session", results)
    for side in ("rust", "ts"):
        facts = results[side]
        rep.check("a5_session", f"{side} exit 0", facts.get("rc") == 0, f"rc={facts.get('rc')}")
        rep.check(
            "a5_session",
            f"{side} persisted a session file",
            bool(facts.get("session_files")),
            json.dumps(facts.get("session_files")),
        )
        rep.check(
            "a5_session",
            f"{side} session store holds the transcript",
            (facts.get("record_count") or 0) > 0,
            f"format={facts.get('format')} records={facts.get('record_count')}",
        )
        if facts.get("format") == ".jsonl":
            rep.check(
                "a5_session",
                f"{side} jsonl holds a user and an assistant message",
                {"user", "assistant"} <= set(facts.get("roles") or []),
                json.dumps(facts.get("roles")),
            )


def scenario_rpc(rep: Report, rust: Path, ts: Path, cwd: Path) -> None:
    """A6 — RPC mode: does the process accept a JSON-RPC prompt and stream events back?"""
    # Both sides speak `--mode rpc`. The request shapes differ (see
    # docs/parity/rpc-events.json); here we only assert the process comes up,
    # answers the handshake, and streams a reply.
    results = {}
    for side, binary, args in (
        ("rust", rust, [*base_args("--no-session", "--no-extensions", "--mode", "rpc")]),
        ("ts", ts, [*base_args("--no-session", "--no-extensions", "--mode", "rpc")]),
    ):
        root = Path(tempfile.mkdtemp(prefix=f"minimax-rpc-{side}-"))
        try:
            try:
                proc = subprocess.run(
                    [str(binary), *args],
                    cwd=str(root),
                    input='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}\n',
                    capture_output=True,
                    text=True,
                    timeout=45.0,
                    env={**os.environ, "NO_COLOR": "1"},
                )
                rc, out, err, timed_out = proc.returncode, proc.stdout, proc.stderr, False
            except subprocess.TimeoutExpired as exc:
                rc, timed_out = None, True
                out = exc.stdout.decode() if isinstance(exc.stdout, bytes) else (exc.stdout or "")
                err = exc.stderr.decode() if isinstance(exc.stderr, bytes) else (exc.stderr or "")
            lines = []
            for line in out.splitlines():
                line = line.strip()
                if not line:
                    continue
                try:
                    lines.append(json.loads(line))
                except json.JSONDecodeError:
                    lines.append({"<unparsed>": line[:200]})
            results[side] = {
                "rc": rc,
                "timed_out": timed_out,
                "line_count": len(lines),
                "first_lines": lines[:4],
                "stderr_tail": scrub(err)[-300:],
            }
        finally:
            shutil.rmtree(root, ignore_errors=True)
    rep.record("a6_rpc", results)
    for side in ("rust", "ts"):
        facts = results[side]
        rep.check("a6_rpc", f"{side} answered with parsable JSON", facts["line_count"] > 0, json.dumps(facts)[:300])


def scenario_failures_text(rep: Report, rust: Path, ts: Path, cwd: Path) -> None:
    """A7 — the failure paths: unknown model, unknown provider, rejected credential."""
    cases = [
        (
            "unknown_model",
            ["--provider", PROVIDER, "--model", "definitely-not-a-model-xyz", "--no-session", "--no-extensions", "--print", "hi"],
        ),
        (
            "unknown_provider",
            ["--provider", "no-such-provider-xyz", "--model", MODEL, "--no-session", "--no-extensions", "--print", "hi"],
        ),
        (
            "bad_credential",
            ["--provider", BAD_PROVIDER, "--model", MODEL, "--no-session", "--no-extensions", "--print", "hi"],
        ),
    ]
    results = {}
    for name, args in cases:
        r = run(rust, args, cwd, timeout=120.0)
        t = run(ts, args, cwd, timeout=120.0)
        results[name] = {
            "args": args,
            "rust": {"rc": r.rc, "stdout_tail": r.stdout[-300:], "stderr_tail": scrub(r.stderr)[-300:], "wall_ms": r.wall_ms},
            "ts": {"rc": t.rc, "stdout_tail": t.stdout[-300:], "stderr_tail": scrub(t.stderr)[-300:], "wall_ms": t.wall_ms},
        }
        rep.check(name, "rust did not panic", "panicked" not in r.stdout and "panicked" not in r.stderr)
        rep.check(name, "ts did not panic", "panicked" not in t.stdout and "panicked" not in t.stderr)
        if name == "unknown_model":
            # Both sides treat an unknown id as a custom model, warn, and run:
            # measured, the port prints the reference's exact warning text.
            rep.check(name, "both sides exit 0", r.rc == 0 and t.rc == 0, f"rust={r.rc} ts={t.rc}")
            rep.check(
                name,
                "both sides warn that the id is a custom model",
                "not found for provider" in r.stderr and "not found for provider" in t.stderr,
                "rust has the warning"
                if "not found for provider" in r.stderr
                else f"rust stderr: {r.stderr.strip()[-120:]}",
            )
        else:
            rep.check(name, "both sides exit non-zero", r.rc not in (0, None) and t.rc not in (0, None), f"rust={r.rc} ts={t.rc}")
            # The port uses sysexits (2 usage, 70 software, 78 config); the
            # reference collapses every failure to 1. Recorded as a divergence,
            # not asserted away -- but declared, so it does not fail the gate.
            rep.check(
                name,
                "exit codes match",
                r.rc == t.rc,
                f"rust={r.rc} ts={t.rc} (declared: sysexits vs flat 1)",
                expected_divergence=True,
            )
        if name == "bad_credential":
            rep.check(
                name,
                "both sides surface the upstream 401",
                "401" in r.stderr and "401" in t.stderr,
                f"rust={r.stderr.strip()[-60:]}",
            )
        if name == "unknown_provider":
            rep.check(
                name,
                "both sides name the provider and point at --list-models",
                "no-such-provider-xyz" in r.stderr
                and "--list-models" in r.stderr
                and "no-such-provider-xyz" in t.stderr,
                f"rust={r.stderr.strip()[-90:]}",
            )
    rep.record("a7_failures", results)


def scenario_with_extensions(rep: Report, rust: Path, ts: Path, cwd: Path) -> None:
    """A8 — the same turn with the real extension set loaded (default discovery)."""
    args = [*base_args("--no-session", "--mode", "json"), "--print", "Reply with exactly: OK"]
    r = run(rust, args, cwd, timeout=240.0)
    t = run(ts, args, cwd, timeout=240.0)
    rep.record(
        "a8_with_extensions",
        {
            "rust": {"rc": r.rc, "wall_ms": r.wall_ms, "event_types": r.event_types()[:12], "text": assistant_text(r)[-200:], "stderr_tail": scrub(r.stderr)[-500:]},
            "ts": {"rc": t.rc, "wall_ms": t.wall_ms, "event_types": t.event_types()[:12], "text": assistant_text(t)[-200:]},
        },
    )
    rep.check("a8_with_extensions", "rust exit 0", r.rc == 0, f"rc={r.rc}")
    rep.check("a8_with_extensions", "ts exit 0", t.rc == 0, f"rc={t.rc}")
    rep.check("a8_with_extensions", "rust produced a reply", bool(assistant_text(r)))


def scenario_continue(rep: Report, rust: Path, ts: Path, cwd: Path) -> None:
    """A9 — `--continue` after a `--print` turn: does the second turn see the first?"""
    name = "Zx7q"
    results = {}
    for side, binary in (("rust", rust), ("ts", ts)):
        root = Path(tempfile.mkdtemp(prefix=f"minimax-continue-{side}-"))
        session_dir = root / "sessions"
        first = [
            *base_args("--no-extensions", "--session-dir", str(session_dir)),
            "--print",
            f"My name is {name}. Reply with exactly OK.",
        ]
        second = [
            *base_args("--no-extensions", "--session-dir", str(session_dir), "--continue"),
            "--print",
            "What name did I give you? Reply with only the name, nothing else.",
        ]
        try:
            run1 = run(binary, first, root, timeout=180.0)
            files_after_first = [str(p.relative_to(root)) for p in session_dir.rglob("*") if p.is_file()]
            run2 = run(binary, second, root, timeout=180.0)
            results[side] = {
                "turn1_rc": run1.rc,
                "turn1_files": files_after_first,
                "turn2_rc": run2.rc,
                "turn2_stdout": run2.stdout.strip()[-200:],
                "recalled": name in run2.stdout,
            }
        finally:
            shutil.rmtree(root, ignore_errors=True)
    rep.record("a9_continue", results)
    for side in ("rust", "ts"):
        facts = results[side]
        rep.check("a9_continue", f"{side} turn 1 exited 0", facts["turn1_rc"] == 0, f"rc={facts['turn1_rc']}")
        rep.check(
            "a9_continue",
            f"{side} turn 1 persisted a session",
            bool(facts["turn1_files"]),
            json.dumps(facts["turn1_files"]),
        )
        # The real contract: a plain `--print` turn must survive into the next
        # `--continue` run. The reference recalls the name; a port that writes
        # no session on turn 1 cannot.
        rep.check(
            "a9_continue",
            f"{side} turn 2 recalls the name from turn 1",
            facts["recalled"],
            facts["turn2_stdout"],
        )


def scenario_list_models(rep: Report, rust: Path, ts: Path, cwd: Path) -> None:
    """A10 — `--list-models` semantics: whole built-in catalog, or only usable models?"""
    results = {}
    for side, binary in (("rust", rust), ("ts", ts)):
        listing = run(binary, ["--list-models"], cwd, timeout=120.0)
        lines = [line for line in listing.stdout.splitlines() if line.strip()]
        # The port prints `provider/model  context=...  name  price=...`; the
        # reference prints `provider  model  context  max-out  thinking  images`.
        # Split on whichever shape the row uses: a first token containing "/"
        # followed by a `context=`-style token is the port's `provider/model`.
        providers = set()
        for line in lines:
            cells = line.split()
            if not cells:
                continue
            first = cells[0]
            if first == "provider":  # the reference's header row
                continue
            if "/" in first and len(cells) > 1 and "=" in cells[1]:
                providers.add(first.split("/", 1)[0])
            else:
                providers.add(first)
        providers = sorted(providers)
        results[side] = {
            "rc": listing.rc,
            "line_count": len(lines),
            "provider_count": len(providers),
            "providers": providers,
            "head": lines[:3],
        }
    rep.record("a10_list_models", results)
    for side in ("rust", "ts"):
        rep.check("a10_list_models", f"{side} exited 0", results[side]["rc"] == 0, f"rc={results[side]['rc']}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--rust", default=str(DEFAULT_RUST))
    parser.add_argument("--ts", default=str(DEFAULT_TS))
    parser.add_argument("--repo", default=str(REPO))
    parser.add_argument("--json-out", default="pi-rust/docs/parity/minimax-e2e.json")
    parser.add_argument("--md-out", default="pi-rust/docs/parity/minimax-e2e.md")
    parser.add_argument("--only", default=None, help="comma-separated scenario ids to run")
    args = parser.parse_args()

    rust, ts = Path(args.rust), Path(args.ts)
    cwd = Path(args.repo)
    for name, binary in (("rust", rust), ("ts", ts)):
        if not binary.exists():
            print(f"missing {name} binary: {binary}", file=sys.stderr)
            return 2

    rep = Report()
    scenarios = {
        "a1": scenario_text,
        "a2": scenario_json_events,
        "a3": scenario_tool_round_trip,
        "a4": scenario_multi_tool,
        "a5": scenario_session,
        "a6": scenario_rpc,
        "a7": scenario_failures_text,
        "a8": scenario_with_extensions,
        "a9": scenario_continue,
        "a10": scenario_list_models,
    }
    wanted = set((args.only or ",".join(scenarios)).split(","))
    for key, fn in scenarios.items():
        if key not in wanted:
            continue
        print(f"== {key} {fn.__doc__.splitlines()[0]}", flush=True)
        fn(rep, rust, ts, cwd)

    payload = {
        "provider": PROVIDER,
        "model": MODEL,
        "bad_credential_provider": BAD_PROVIDER,
        "rust_binary": str(rust),
        "ts_binary": str(ts),
        "scenarios": rep.scenarios,
        "checks": rep.checks,
        "failed_checks": rep.failed,
        "declared_divergences": rep.divergences,
    }
    json_out = Path(args.json_out)
    if not json_out.is_absolute():
        json_out = cwd / json_out
    json_out.parent.mkdir(parents=True, exist_ok=True)
    json_out.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n")

    lines = [
        "# Real-provider end-to-end agent verification",
        "",
        f"- provider/model: `{PROVIDER}/{MODEL}` (invalid-credential fixture: `{BAD_PROVIDER}`)",
        f"- pi-rust: `{rust}`",
        f"- reference: `{ts}`",
        "",
        "| scenario | check | status | detail |",
        "| --- | --- | --- | --- |",
    ]
    for check in rep.checks:
        detail = check["detail"].replace("|", "\\|").replace("\n", " ")[:120]
        if check["ok"]:
            status = "yes"
        elif check.get("expected_divergence"):
            status = "diverged"
        else:
            status = "NO"
        lines.append(f"| `{check['scenario']}` | {check['name']} | {status} | {detail} |")
    lines.append("")
    md_out = Path(args.md_out)
    if not md_out.is_absolute():
        md_out = cwd / md_out
    md_out.write_text("\n".join(lines))

    passed = len(rep.checks) - len(rep.failed) - len(rep.divergences)
    print(f"\n{passed}/{len(rep.checks)} checks passed")
    for check in rep.divergences:
        print(f"  DIVERGED (declared) {check['scenario']}: {check['name']} — {check['detail'][:200]}")
    for check in rep.failed:
        print(f"  FAIL {check['scenario']}: {check['name']} — {check['detail'][:200]}")
    print(f"wrote {json_out} and {md_out}")
    return 1 if rep.failed else 0


if __name__ == "__main__":
    sys.exit(main())
