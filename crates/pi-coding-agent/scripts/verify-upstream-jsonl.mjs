#!/usr/bin/env node
// Cross-implementation check: parse a session transcript written by the Rust
// `pi-coding-agent` JSONL session store using only Node's built-in JSON,
// applying the *upstream* TypeScript loader's rules from
// `packages/coding-agent/src/core/session-manager.ts`:
//
//   - `parseSessionEntryLine` returns `null` for a line that is not JSON,
//     so a malformed line is skipped, not fatal (`session-manager.ts:503`);
//   - the file opens with a `{"type":"session","version":3,…}` header
//     (`session-manager.ts:929`);
//   - the file name is `<ISO with : and . replaced by ->_<sessionId>.jsonl`
//     and it lives under `sessions/--<encoded cwd>--/` (`session-manager.ts:479`).
//
// The point is to prove the *file* is upstream-compatible, not that another
// Rust reader can read it. Node is required; the caller fails loudly when it
// is missing.
//
// Usage:
//   node scripts/verify-upstream-jsonl.mjs <session.jsonl>
//
// Exit code 0 = the file is a readable upstream v3 transcript. Anything else
// prints a diagnostic on stderr and exits non-zero. The file is only read.

import { readFileSync } from "node:fs";
import { basename, dirname } from "node:path";

const CURRENT_SESSION_VERSION = 3;

/** Mirrors `parseSessionEntryLine`: skip blank and malformed lines. */
function parseSessionEntryLine(line) {
  if (!line.trim()) return null;
  try {
    return JSON.parse(line);
  } catch {
    return null;
  }
}

/** `safePath` from session-manager.ts:479. */
function safePath(resolvedCwd) {
  return `--${resolvedCwd.replace(/^[/\\]/, "").replace(/[/\\:]/g, "-")}--`;
}

function fail(message) {
  process.stderr.write(`verify-upstream-jsonl: ${message}\n`);
  process.exit(1);
}

const path = process.argv[2];
if (!path) {
  fail("usage: node scripts/verify-upstream-jsonl.mjs <session.jsonl>");
}

let text;
try {
  text = readFileSync(path, "utf8");
} catch (error) {
  fail(`cannot read ${path}: ${error.message}`);
}

// A blank line is not malformed; the trailing newline after the last entry
// is normal. Only a non-blank line that fails `JSON.parse` counts as skipped,
// which is exactly what upstream's loader tolerates.
const lines = text.split("\n");
const parsed = [];
let skipped = 0;
for (const line of lines) {
  if (!line.trim()) continue;
  const value = parseSessionEntryLine(line);
  if (value === null) skipped += 1;
  else parsed.push(value);
}

if (parsed.length === 0) {
  fail(`${path}: no parseable JSON lines (${lines.length} lines, ${skipped} skipped)`);
}

const header = parsed[0];
if (header.type !== "session") {
  fail(
    `first line must be the session header {"type":"session",…}, got ` +
      `${JSON.stringify(header).slice(0, 120)}`,
  );
}
if (header.version !== CURRENT_SESSION_VERSION) {
  fail(`header version is ${header.version}, want ${CURRENT_SESSION_VERSION}`);
}
for (const key of ["id", "timestamp", "cwd"]) {
  if (typeof header[key] !== "string" || header[key] === "") {
    fail(`header field "${key}" must be a non-empty string, got ${JSON.stringify(header[key])}`);
  }
}

const entries = parsed.slice(1);
if (entries.length === 0) {
  fail(`${path}: header present but no entries`);
}

// The tree must be a chain: every id unique, every parentId the previous
// entry's id, `parentId: null` only on the first entry. Upstream renders
// `getTree()` from exactly these two fields, so a broken chain is a real
// divergence even though the file still parses.
const seenIds = new Set();
let previousId = null;
const messageRoles = [];
// Tool calls, checked after the walk: the port keeps them in the assistant
// message's content array exactly where upstream does, so the pairing is a
// property of the finished transcript rather than of one line.
const toolCallIds = new Set();
const toolResultIds = [];

entries.forEach((entry, index) => {
  const where = `entry ${index} (line ${index + 2})`;
  if (typeof entry.type !== "string") {
    fail(`${where}: missing "type" discriminator`);
  }
  if (typeof entry.id !== "string") {
    fail(`${where}: missing "id"`);
  }
  if (seenIds.has(entry.id)) {
    fail(`${where}: duplicate entry id ${entry.id}`);
  }
  seenIds.add(entry.id);
  if (index === 0) {
    if (entry.parentId !== null && entry.parentId !== undefined) {
      fail(`${where}: first entry must have parentId null, got ${JSON.stringify(entry.parentId)}`);
    }
  } else if (entry.parentId !== previousId) {
    fail(`${where}: parentId ${JSON.stringify(entry.parentId)} breaks the chain, want ${previousId}`);
  }
  if (entry.timestamp !== undefined && typeof entry.timestamp !== "string") {
    fail(`${where}: timestamp must be a string, got ${typeof entry.timestamp}`);
  }
  previousId = entry.id;

  switch (entry.type) {
    case "message": {
      const message = entry.message;
      if (!message || typeof message !== "object") {
        fail(`${where}: message entry has no message object`);
      }
      if (message.role === "user") {
        // Upstream types this `string | Content[]`; both are valid input.
        if (typeof message.content !== "string" && !Array.isArray(message.content)) {
          fail(`${where}: user content must be a string or an array`);
        }
        messageRoles.push("user");
      } else if (message.role === "assistant") {
        if (!Array.isArray(message.content)) {
          fail(`${where}: assistant content must be an array`);
        }
        if (typeof message.stopReason !== "string") {
          fail(`${where}: assistant message missing stopReason`);
        }
        for (const block of message.content) {
          if (block && block.type === "toolCall") {
            if (typeof block.id !== "string" || typeof block.name !== "string") {
              fail(`${where}: toolCall block needs id and name, got ${JSON.stringify(block).slice(0, 120)}`);
            }
            toolCallIds.add(block.id);
          }
        }
        const usage = message.usage;
        if (!usage || typeof usage !== "object") {
          fail(`${where}: assistant message missing usage`);
        }
        // camelCase usage keys are the thing that actually broke
        // interop before phase 3a.
        for (const key of ["input", "output", "totalTokens"]) {
          if (typeof usage[key] !== "number") {
            fail(`${where}: assistant usage.${key} must be a number, got ${JSON.stringify(usage[key])}`);
          }
        }
        messageRoles.push("assistant");
      } else if (message.role === "toolResult") {
        if (typeof message.toolCallId !== "string") {
          fail(`${where}: toolResult message missing toolCallId`);
        }
        if (typeof message.isError !== "boolean") {
          fail(`${where}: toolResult message missing boolean isError`);
        }
        if (!Array.isArray(message.content)) {
          fail(`${where}: toolResult content must be an array`);
        }
        toolResultIds.push(message.toolCallId);
        messageRoles.push("toolResult");
      } else {
        fail(`${where}: unknown message role ${JSON.stringify(message.role)}`);
      }
      break;
    }
    case "compaction":
      if (typeof entry.summary !== "string") {
        fail(`${where}: compaction entry missing summary`);
      }
      if (typeof entry.tokensBefore !== "number") {
        fail(`${where}: compaction entry missing numeric tokensBefore`);
      }
      break;
    case "session_info":
      if (typeof entry.name !== "string") {
        fail(`${where}: session_info entry missing name`);
      }
      break;
    case "custom":
      if (typeof entry.customType !== "string") {
        fail(`${where}: custom entry missing customType`);
      }
      if (entry.data === undefined) {
        fail(`${where}: custom entry missing data`);
      }
      break;
    case "model_change":
      if (typeof entry.provider !== "string" || typeof entry.modelId !== "string") {
        fail(`${where}: model_change entry missing provider/modelId`);
      }
      break;
    case "thinking_level_change":
      if (typeof entry.thinkingLevel !== "string") {
        fail(`${where}: thinking_level_change entry missing thinkingLevel`);
      }
      break;
    case "label":
      if (typeof entry.targetId !== "string") {
        fail(`${where}: label entry missing targetId`);
      }
      break;
    case "branch_summary":
      if (typeof entry.fromId !== "string" || typeof entry.summary !== "string") {
        fail(`${where}: branch_summary entry missing fromId/summary`);
      }
      break;
    case "custom_message":
      if (typeof entry.customType !== "string") {
        fail(`${where}: custom_message entry missing customType`);
      }
      break;
    case "usage":
    case "context_edit":
      break;
    default:
      fail(`${where}: unknown entry type ${JSON.stringify(entry.type)}`);
  }
});

// Every tool result must answer a tool call somewhere in the transcript,
// in either direction. A port-side rewrite that dropped the assistant turn
// would leave an orphan result and break the loop the provider replays.
for (const callId of toolResultIds) {
  if (!toolCallIds.has(callId)) {
    fail(`toolResult for unknown toolCallId ${callId}`);
  }
}
for (const callId of toolCallIds) {
  if (!toolResultIds.includes(callId)) {
    fail(`toolCall ${callId} has no toolResult in the transcript`);
  }
}

// Filename convention: `<ISO with : and . replaced by ->_<sessionId>.jsonl`.
const fileName = basename(path);
if (!fileName.endsWith(".jsonl")) {
  fail(`upstream sessions are .jsonl, got ${fileName}`);
}
const expectedSuffix = `_${header.id}.jsonl`;
if (!fileName.endsWith(expectedSuffix)) {
  fail(`file name ${fileName} does not end with ${expectedSuffix} (session id from header)`);
}
const stamp = fileName.slice(0, -expectedSuffix.length);
if (!/^\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-\d{3}Z$/.test(stamp)) {
  fail(`file name timestamp prefix ${JSON.stringify(stamp)} is not <ISO with : and . replaced by ->`);
}

// Directory convention: the parent must be `sessions/--<encoded cwd>--`.
const directory = basename(dirname(path));
if (directory !== safePath(header.cwd)) {
  fail(
    `session directory ${JSON.stringify(directory)} does not match ` +
      `safePath(header.cwd) = ${JSON.stringify(safePath(header.cwd))}`,
  );
}

process.stdout.write(
  `${JSON.stringify(
    {
      path,
      header,
      entryCount: entries.length,
      entryTypes: entries.map((entry) => entry.type),
      messageRoles,
      skippedLines: skipped,
      safePath: safePath(header.cwd),
    },
    null,
    2,
  )}\n`,
);
