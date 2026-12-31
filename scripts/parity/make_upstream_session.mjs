#!/usr/bin/env node
// Write a session transcript in the shape upstream pi 1.1.0 writes, so a
// parity run can prove the Rust port reads a file produced by the TypeScript
// implementation rather than only by itself.
//
// The path, the file name and every line follow
// `packages/coding-agent/src/core/session-manager.ts`:
//   - `safePath` (`:479`): `--<cwd without a leading slash, `/ \ :` -> `->--`
//   - file name (`:949`): `<ISO with ':' and '.' replaced by '-'>_<id>.jsonl`
//   - first line (`:929`): the `SessionHeader`
//   - entries: `SessionEntry` tree nodes with `id` / `parentId`.
//
// The user turn is written as a bare string, which is the union arm upstream's
// own writer uses and the one the Rust reader had to learn to accept.
//
// Usage:
//   node scripts/parity/make_upstream_session.mjs <sessions-root> [sessionId]
//
// Prints the absolute path of the file it wrote on stdout.

import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const USAGE = "usage: node scripts/parity/make_upstream_session.mjs <sessions-root> [sessionId]";

function fail(message) {
  process.stderr.write(`make-upstream-session: ${message}\n`);
  process.exit(1);
}

const [root, providedId] = process.argv.slice(2);
if (!root) fail(USAGE);

const cwd = process.cwd();
const sessionId = providedId ?? "6f1d2c48-9a3b-4e7d-8f21-0b5c7d9e3a46";
const timestamp = new Date().toISOString();
const fileStamp = timestamp.replace(/[:.]/g, "-");

const safePath = `--${cwd.replace(/^[/\\]/, "").replace(/[/\\:]/g, "-")}--`;
const dir = join(resolve(root), safePath);
mkdirSync(dir, { recursive: true });
const path = join(dir, `${fileStamp}_${sessionId}.jsonl`);

const lines = [
  {
    type: "session",
    version: 3,
    id: sessionId,
    timestamp,
    cwd,
  },
  {
    type: "message",
    id: "1",
    parentId: null,
    timestamp,
    // Bare string: upstream types user content as `string | Content[]`.
    message: { role: "user", content: "what did we decide about the parser?" },
  },
  {
    type: "message",
    id: "2",
    parentId: "1",
    timestamp,
    message: {
      role: "assistant",
      content: [{ type: "text", text: "the parser keeps the bare-string arm." }],
      model: "anthropic/claude-sonnet-4",
      stopReason: "stop",
      usage: {
        input: 120,
        output: 18,
        cacheRead: 1024,
        cacheWrite: 0,
        totalTokens: 1162,
      },
    },
  },
  {
    type: "session_info",
    id: "3",
    parentId: "2",
    timestamp,
    name: "parser-decisions",
  },
];

writeFileSync(path, `${lines.map((line) => JSON.stringify(line)).join("\n")}\n`);
process.stdout.write(`${path}\n`);
