#!/usr/bin/env node
// Generates crates/pi-extensions/runtime/sdk_ports.generated.mjs.
//
// The @earendil-works/pi-coding-agent, pi-agent-core and pi-ai virtual modules
// need the pure-JS logic of upstream (compaction, branch summaries, the agent
// loop, skills, truncation, ...). Hand-porting ~6k lines drifts, so this script
// strips the TypeScript types from the upstream sources (node's
// `module.stripTypeScriptTypes`) and wraps every file in a function that takes
// its imports as an argument. The wiring of those imports lives in
// `runtime/sdk_exports.mjs` (`__pi_sdk_ext_dep`).
//
// Usage: node scripts/gen_sdk_ports.mjs [path-to-ts-repo]
//   default ts repo: ../ (the checkout that contains pi-rust/)

import { stripTypeScriptTypes } from "node:module";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const tsRoot = path.resolve(process.argv[2] ?? path.join(here, "..", ".."));
const out = path.join(here, "..", "crates", "pi-extensions", "runtime", "sdk_ports.generated.mjs");

const CA = "packages/coding-agent/src/";
const AI = "packages/ai/src/";
const AG = "packages/agent/src/";

// id -> { file, deps: { specifier: "port:<id>" | "ext:<name>" | "virtual:<specifier>" } }
const PORTS = {
  ai_text: { file: AI + "utils/text.ts", deps: {} },
  ai_transcript: { file: AI + "utils/transcript.ts", deps: { "./text.ts": "port:ai_text" } },
  ai_retry: { file: AI + "utils/retry.ts", deps: {} },
  ai_json_parse: { file: AI + "utils/json-parse.ts", deps: { "partial-json": "ext:partial_json" } },
  ai_validation: {
    file: AI + "utils/validation.ts",
    deps: { "typebox/compile": "ext:typebox_compile", "typebox/value": "ext:typebox_value" },
  },
  agent_stream_fn: { file: AG + "stream-fn.ts", deps: {} },
  agent_loop: {
    file: AG + "agent-loop.ts",
    deps: { "@earendil-works/pi-ai": "ext:pi_ai_full", "./stream-fn.ts": "port:agent_stream_fn" },
  },
  agent_proxy: { file: AG + "proxy.ts", deps: { "@earendil-works/pi-ai": "ext:pi_ai_full" } },
  ca_text: { file: CA + "utils/text.ts", deps: {} },
  ca_paths: {
    file: CA + "utils/paths.ts",
    deps: { "./child-process.ts": "ext:ca_child_process" },
  },
  ca_messages: { file: CA + "core/messages.ts", deps: {} },
  ca_usage_totals: { file: CA + "core/usage-totals.ts", deps: {} },
  ca_compaction_utils: {
    file: CA + "core/compaction/utils.ts",
    deps: { "@earendil-works/pi-ai": "ext:pi_ai_full" },
  },
  ca_compaction: {
    file: CA + "core/compaction/compaction.ts",
    deps: {
      "@earendil-works/pi-ai": "ext:pi_ai_full",
      "@earendil-works/pi-ai/compat": "virtual:@earendil-works/pi-ai/compat",
      "../messages.ts": "port:ca_messages",
      "../session-manager.ts": "ext:ca_session_manager",
      "../usage-totals.ts": "port:ca_usage_totals",
      "./utils.ts": "port:ca_compaction_utils",
    },
  },
  ca_branch_summary: {
    file: CA + "core/compaction/branch-summarization.ts",
    deps: {
      "@earendil-works/pi-ai": "ext:pi_ai_full",
      "../messages.ts": "port:ca_messages",
      "./compaction.ts": "port:ca_compaction",
      "./utils.ts": "port:ca_compaction_utils",
    },
  },
  ca_event_bus: { file: CA + "core/event-bus.ts", deps: {} },
  ca_truncate: { file: CA + "core/tools/truncate.ts", deps: {} },
  ca_source_info: { file: CA + "core/source-info.ts", deps: {} },
  ca_skills: {
    file: CA + "core/skills.ts",
    deps: {
      ignore: "ext:ignore",
      "../config.ts": "ext:ca_config",
      "../utils/frontmatter.ts": "ext:ca_frontmatter",
      "../utils/paths.ts": "port:ca_paths",
      "./source-info.ts": "port:ca_source_info",
    },
  },
  ca_shell: {
    file: CA + "utils/shell.ts",
    deps: { "../config.ts": "ext:ca_config" },
  },
  ca_trust_manager: {
    file: CA + "core/trust-manager.ts",
    deps: {
      "proper-lockfile": "ext:proper_lockfile",
      "../config.ts": "ext:ca_config",
      "../utils/paths.ts": "port:ca_paths",
      "../utils/text.ts": "port:ca_text",
    },
  },
  ca_edit_diff: {
    file: CA + "core/tools/edit-diff.ts",
    deps: {
      diff: "ext:diff",
      "../../utils/text.ts": "port:ca_text",
      "./path-utils.ts": "ext:ca_path_utils",
    },
  },
};

const NODE_BUILTINS = new Set(["fs", "fs/promises", "path", "os", "child_process", "events", "url"]);

function resolveDep(spec, mapping, id) {
  let target = mapping[spec];
  if (!target) {
    const bare = spec.startsWith("node:") ? spec.slice(5) : spec;
    if (spec.startsWith("node:") || NODE_BUILTINS.has(bare)) return `__pi_virtual(${JSON.stringify("node:" + bare)})`;
    throw new Error(`port ${id}: no dependency mapping for ${JSON.stringify(spec)}`);
  }
  const [kind, ...rest] = target.split(":");
  const value = rest.join(":");
  if (kind === "port") return `__pi_sdk_port(${JSON.stringify(value)})`;
  if (kind === "ext") return `__pi_sdk_ext_dep(${JSON.stringify(value)})`;
  if (kind === "virtual") return `__pi_virtual(${JSON.stringify(value)})`;
  throw new Error("bad mapping " + target);
}

const IMPORT_RE = /^import\s+([^;]*?)\s+from\s+"([^"]+)";?[ \t]*$/gms;

function convert(id, spec) {
  const original = fs.readFileSync(path.join(tsRoot, spec.file), "utf8");
  // Collect exported names from the original (types are excluded by the pattern).
  const names = [];
  for (const m of original.matchAll(/^export\s+(?:async\s+)?(?:function\*?|const|let|class)\s+([A-Za-z0-9_$]+)/gm)) {
    names.push(m[1]);
  }
  for (const m of original.matchAll(/^export\s+\{([^}]*)\}\s*;?\s*$/gms)) {
    for (const part of m[1].split(",")) {
      const p = part.trim();
      if (!p || p.startsWith("type ")) continue;
      names.push(p.includes(" as ") ? p.split(" as ")[1].trim() : p);
    }
  }
  let code = stripTypeScriptTypes(original, { mode: "strip" });
  const dropped = [];
  code = code.replace(IMPORT_RE, (_all, clause, from) => {
    const dep = resolveDep(from, spec.deps, id);
    const c = clause.trim();
    let m;
    if ((m = /^\*\s+as\s+([A-Za-z0-9_$]+)$/.exec(c))) return `const ${m[1]} = ${dep};`;
    if ((m = /^([A-Za-z0-9_$]+)$/.exec(c))) return `const ${m[1]} = ${dep}.default ?? ${dep};`;
    if ((m = /^([A-Za-z0-9_$]+)\s*,\s*\{([^}]*)\}$/.exec(c))) {
      return `const ${m[1]} = ${dep}.default ?? ${dep};\nconst {${fixSpecifiers(m[2])}} = ${dep};`;
    }
    if ((m = /^\{([^}]*)\}$/.exec(c))) {
      const inner = fixSpecifiers(m[1]);
      if (inner.trim() === "") return "";
      return `const {${inner}} = ${dep};`;
    }
    dropped.push(c);
    return "";
  });
  if (dropped.length) throw new Error(`port ${id}: unparsed import clauses ${dropped.join(" | ")}`);
  if (/^\s*import\s/m.test(code)) throw new Error(`port ${id}: import remains after rewrite`);
  code = code.replace(/^export\s+default\s+/gm, "const __default = ");
  code = code.replace(/^export\s+\{[^}]*\}\s*;?\s*$/gms, "");
  code = code.replace(/^export\s+(async\s+function|function|const|let|class)\b/gm, "$1");
  if (/^export\s/m.test(code)) throw new Error(`port ${id}: export remains`);
  // Strip padding that type erasure leaves behind.
  code = code
    .split("\n")
    .map((line) => line.replace(/[ \t]+$/, ""))
    .join("\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
  return { code, names: [...new Set(names)] };
}

function fixSpecifiers(list) {
  return list
    .split(",")
    .map((s) => s.trim())
    .filter((s) => s !== "")
    .map((s) => s.replace(/\s+as\s+/, ": "))
    .join(", ");
}

const pieces = [];
const exportsByPort = {};
const buildCases = [];
for (const [id, spec] of Object.entries(PORTS)) {
  const { code, names } = convert(id, spec);
  exportsByPort[id] = names;
  pieces.push(
    `// ---- ${spec.file}\nfunction __pi_sdk_port_${id}(__unused) {\n${code}\nreturn { ${names.join(", ")} };\n}\n`,
  );
  buildCases.push(`    case ${JSON.stringify(id)}: return __pi_sdk_port_${id}();`);
}

const header = `// GENERATED by scripts/gen_sdk_ports.mjs from the upstream TypeScript sources.
// Do not edit; edit the generator or runtime/sdk_exports.mjs instead.
//
// Evaluated in the same script as prelude.mjs (see PRELUDE_SOURCE). Everything
// is a hoisted function declaration so the module tables in the prelude can
// reference it; nothing runs until an export is first read.
`;

const body = `${pieces.join("\n")}
function __pi_sdk_port_build(id) {
  switch (id) {
${buildCases.join("\n")}
    default: throw new Error("unknown sdk port: " + id);
  }
}

function __pi_sdk_port_export_names() {
  return ${JSON.stringify(exportsByPort)};
}
`;

fs.writeFileSync(out, header + "\n" + body);
console.log(`wrote ${out}: ${Object.keys(PORTS).length} ports, ${Object.values(exportsByPort).flat().length} exports`);
