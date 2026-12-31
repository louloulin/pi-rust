#!/usr/bin/env python3
"""Minimal OpenAI-compatible SSE server for PTY evidence.

Why this exists
---------------
`faux/faux-model` only ever replies with text, so a PTY scenario cannot
make the real TUI run a *tool*. Tool-hook evidence (LUM-1330) needs the
agent loop to actually dispatch a tool call, and the cheapest honest way
to get one is to point the TUI at a local server that speaks the
OpenAI chat-completions protocol and scripts the reply.

The server answers the first request with a tool call and every later
request with plain text, so the transcript ends with the tool result the
agent loop produced.

Usage
-----
    python3 pi-rust/scripts/fake_model_server.py --port 8137 \
        --tool bash --arguments '{"command": "echo forbidden"}'

Stop it with Ctrl-C; it serves until then. The matching scenario sets
`OPENAI_BASE_URL=http://127.0.0.1:<port>` and `OPENAI_API_KEY=test-key`,
so no real credential and no network egress are involved.
"""

from __future__ import annotations

import argparse
import json
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def chunk(delta: dict, finish_reason: str | None) -> str:
    payload = {
        "id": "chatcmpl-fake",
        "object": "chat.completion.chunk",
        "created": int(time.time()),
        "model": "gpt-4o-mini",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
    }
    return f"data: {json.dumps(payload)}\n\n"


def usage_chunk() -> str:
    payload = {
        "id": "chatcmpl-fake",
        "object": "chat.completion.chunk",
        "created": int(time.time()),
        "model": "gpt-4o-mini",
        "choices": [],
        "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18},
    }
    return f"data: {json.dumps(payload)}\n\n"


def tool_call_body(tool: str, arguments: dict) -> str:
    encoded = json.dumps(arguments)
    body = chunk({"role": "assistant", "content": None}, None)
    body += chunk(
        {
            "tool_calls": [
                {
                    "index": 0,
                    "id": "call_fake",
                    "type": "function",
                    "function": {"name": tool, "arguments": ""},
                }
            ]
        },
        None,
    )
    body += chunk(
        {"tool_calls": [{"index": 0, "function": {"arguments": encoded}}]},
        None,
    )
    body += chunk({}, "tool_calls")
    body += usage_chunk()
    return body + "data: [DONE]\n\n"


def text_body(text: str) -> str:
    body = chunk({"role": "assistant", "content": ""}, None)
    body += chunk({"content": text}, None)
    body += chunk({}, "stop")
    body += usage_chunk()
    return body + "data: [DONE]\n\n"


class SlowTextHandler(BaseHTTPRequestHandler):
    """Streams a scripted reply as many small chunks, one per `--delay-ms`.

    The plain `Handler` sends the whole body at once, which finishes in a
    few milliseconds and therefore exercises none of the streaming paint
    path. This one exists for `pi_perf` measurement: a reply that arrives
    at a human rate is what makes frame cost, layout cost and the event
    rate visible in the rollup.
    """

    pieces: list[str] = []
    delay_s = 0.0

    def do_POST(self) -> None:  # noqa: N802 — http.server API
        length = int(self.headers.get("content-length") or 0)
        self.rfile.read(length)
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("connection", "close")
        self.end_headers()
        self.wfile.write(chunk({"role": "assistant", "content": ""}, None).encode())
        self.wfile.flush()
        for piece in self.pieces:
            if self.delay_s > 0:
                time.sleep(self.delay_s)
            self.wfile.write(chunk({"content": piece}, None).encode())
            self.wfile.flush()
        self.wfile.write(chunk({}, "stop").encode())
        self.wfile.write(usage_chunk().encode())
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()

    def log_message(self, *_args) -> None:
        """Silence the per-request access log."""


class Handler(BaseHTTPRequestHandler):
    """First request: the scripted tool call. Later requests: plain text."""

    tool = "bash"
    arguments: dict = {}
    text = "finished"
    requests = 0

    def do_POST(self) -> None:  # noqa: N802 — http.server API
        length = int(self.headers.get("content-length") or 0)
        self.rfile.read(length)  # the request body is not needed
        if Handler.requests == 0:
            body = tool_call_body(Handler.tool, Handler.arguments)
        else:
            body = text_body(Handler.text)
        Handler.requests += 1
        payload = body.encode()
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("content-length", str(len(payload)))
        self.send_header("connection", "close")
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *_args) -> None:
        """Silence the per-request access log."""


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8137)
    parser.add_argument("--tool", default="bash")
    parser.add_argument("--arguments", default='{"command": "echo forbidden"}')
    parser.add_argument("--text", default="finished")
    parser.add_argument(
        "--slow-chars",
        type=int,
        default=0,
        help="stream --text in chunks of this many characters instead of "
        "sending it in one piece",
    )
    parser.add_argument(
        "--delay-ms",
        type=float,
        default=0.0,
        help="sleep between streamed chunks — the knob that makes the reply "
        "arrive at a human rate for pi_perf rollups",
    )
    args = parser.parse_args()

    Handler.tool = args.tool
    Handler.arguments = json.loads(args.arguments)
    Handler.text = args.text
    Handler.requests = 0

    if args.slow_chars > 0 or args.delay_ms > 0:
        step = args.slow_chars or 24
        SlowTextHandler.pieces = [
            args.text[i : i + step] for i in range(0, len(args.text), step)
        ] or [args.text]
        SlowTextHandler.delay_s = args.delay_ms / 1000.0
        server = ThreadingHTTPServer(("127.0.0.1", args.port), SlowTextHandler)
    else:
        server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    print(f"fake model server on http://127.0.0.1:{args.port}", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
