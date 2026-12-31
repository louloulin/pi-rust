
// ===========================================================================
// SDK export completion (P0-3): the rest of the runtime exports of
// `@earendil-works/pi-coding-agent`, `@earendil-works/pi-agent-core` and the
// extra `@earendil-works/pi-ai` helpers they depend on.
//
// Evaluated after `prelude.mjs` / `sdk_parity.mjs` and
// `sdk_ports.generated.mjs` in the same script (see `PRELUDE_SOURCE`). The
// module tables in the prelude call the hoisted functions below while they
// are built, so everything here is a function declaration and every
// dependency on a prelude `const` is read inside a function body.
//
//  * Large pure upstream files (compaction, branch summaries, the agent loop,
//    skills, truncation, edit diffs, trust store, ...) are generated from the
//    TypeScript sources by `scripts/gen_sdk_ports.mjs` and exposed as lazy
//    exports: the value is built on first read, so a context that never
//    touches them pays nothing but the parse.
//  * What the generator cannot take verbatim (npm packages `ignore`, `diff`,
//    `partial-json`, `proper-lockfile`; session helpers the prelude already
//    owns; process spawning) is written here.
//  * Names with no honest JS-side implementation are declared gaps with the
//    reason (see `__pi_sdk_ca_gap_reasons`), so `scripts/sdk_export_diff.py`
//    can list them.
// ===========================================================================

function __pi_sdk_port(id) {
  const cache = (globalThis.__pi_sdk_port_cache = globalThis.__pi_sdk_port_cache || {});
  if (!Object.prototype.hasOwnProperty.call(cache, id)) cache[id] = __pi_sdk_port_build(id);
  return cache[id];
}

function __pi_sdk_ext_dep(name) {
  const cache = (globalThis.__pi_sdk_ext_cache = globalThis.__pi_sdk_ext_cache || {});
  if (!Object.prototype.hasOwnProperty.call(cache, name)) cache[name] = __pi_sdk_ext_dep_build(name);
  return cache[name];
}

function __pi_sdk_ext_dep_build(name) {
  switch (name) {
    case "pi_ai_full": {
      // The pi-ai module plus the helper modules that upstream re-exports from
      // its index. Getters, so the lazy `Type` export is not read early.
      const full = {};
      const base = __pi_sdk_pi_ai;
      for (const key of Object.keys(base)) {
        if (key === "default") continue;
        Object.defineProperty(full, key, { get: () => base[key], enumerable: true, configurable: true });
      }
      for (const id of ["ai_text", "ai_transcript", "ai_retry", "ai_json_parse", "ai_validation"]) {
        const exports = __pi_sdk_port(id);
        for (const key of Object.keys(exports)) {
          if (Object.prototype.hasOwnProperty.call(full, key)) continue;
          Object.defineProperty(full, key, { get: () => exports[key], enumerable: true, configurable: true });
        }
      }
      return full;
    }
    case "typebox_compile":
      return { Compile: __pi_sdk_typebox_compile };
    case "typebox_value":
      return { Value: { Convert: __pi_sdk_typebox_convert, Check: __pi_sdk_typebox_check } };
    case "partial_json":
      return { parse: __pi_sdk_partial_json_parse };
    case "ignore":
      return { default: __pi_sdk_ignore_factory(), ignore: __pi_sdk_ignore_factory() };
    case "diff":
      return __pi_sdk_diff_module();
    case "proper_lockfile":
      return __pi_sdk_proper_lockfile();
    case "ca_session_manager":
      return {
        buildSessionProjection: __pi_sdk_build_session_projection,
        sessionEntryToContextMessages: __pi_sdk_session_entry_to_context_messages,
      };
    case "ca_config":
      return {
        CONFIG_DIR_NAME: __pi_sdk_config_dir_name,
        getAgentDir: __pi_sdk_get_agent_dir,
        getBinDir: function () {
          return __pi_virtual("node:path").join(__pi_sdk_get_agent_dir(), "bin");
        },
      };
    case "ca_frontmatter":
      return { parseFrontmatter: __pi_sdk_parse_frontmatter, stripFrontmatter: __pi_sdk_strip_frontmatter };
    case "ca_child_process":
      return {
        spawnProcessSync: function (command, args, options) {
          return __pi_virtual("node:child_process").spawnSync(command, args, options);
        },
        waitForChildProcess: __pi_sdk_wait_for_child_process,
      };
    case "ca_path_utils":
      return { resolveToCwd: __pi_sdk_resolve_to_cwd };
    default:
      throw new Error("unknown sdk dependency: " + name);
  }
}

function __pi_sdk_resolve_to_cwd(filePath, cwd) {
  const path = __pi_virtual("node:path");
  let value = String(filePath).replace(/^@/, "");
  value = __pi_sdk_expand_home(value);
  return path.isAbsolute(value) ? path.resolve(value) : path.resolve(cwd, value);
}

function __pi_sdk_wait_for_child_process(child) {
  return new Promise(function (resolve, reject) {
    let settled = false;
    child.once("error", function (error) {
      if (settled) return;
      settled = true;
      reject(error);
    });
    child.once("close", function (code) {
      if (settled) return;
      settled = true;
      resolve(code);
    });
  });
}

// --- `partial-json` ---------------------------------------------------------

// Parse a JSON prefix by closing whatever is still open. Used only as the last
// resort of `parseStreamingJson`, after `JSON.parse` and `repairJson` failed.
function __pi_sdk_partial_json_parse(text) {
  const source = String(text);
  try {
    return JSON.parse(source);
  } catch (_error) {
    /* fall through to the repair loop */
  }
  let candidate = source;
  for (let attempt = 0; attempt < 8; attempt++) {
    const stack = [];
    let inString = false;
    let escaped = false;
    for (let i = 0; i < candidate.length; i++) {
      const ch = candidate[i];
      if (inString) {
        if (escaped) escaped = false;
        else if (ch === "\\") escaped = true;
        else if (ch === '"') inString = false;
        continue;
      }
      if (ch === '"') inString = true;
      else if (ch === "{") stack.push("}");
      else if (ch === "[") stack.push("]");
      else if (ch === "}" || ch === "]") stack.pop();
    }
    let repaired = candidate;
    if (inString) repaired += escaped ? '\\"' : '"';
    repaired = repaired.replace(/[\s,]+$/, "");
    repaired = repaired.replace(/:\s*$/, ": null");
    repaired += stack.reverse().join("");
    try {
      return JSON.parse(repaired);
    } catch (_error) {
      // Drop the last (probably half-written) member and retry.
      const cut = Math.max(candidate.lastIndexOf(","), candidate.lastIndexOf("{"), candidate.lastIndexOf("["));
      if (cut < 0) break;
      candidate = candidate.slice(0, candidate[cut] === "," ? cut : cut + 1);
    }
  }
  throw new SyntaxError("Unable to parse partial JSON");
}

// --- `ignore` (gitignore matcher used by skill discovery) -------------------

function __pi_sdk_ignore_factory() {
  function globToRegex(glob) {
    let out = "";
    for (let i = 0; i < glob.length; i++) {
      const ch = glob[i];
      if (ch === "*") {
        if (glob[i + 1] === "*") {
          const before = i === 0 || glob[i - 1] === "/";
          if (before && glob[i + 2] === "/") {
            out += "(?:.*/)?";
            i += 2;
          } else if (before && i + 2 === glob.length) {
            out += ".*";
            i += 1;
          } else {
            out += "[^/]*";
            i += 1;
          }
        } else {
          out += "[^/]*";
        }
      } else if (ch === "?") {
        out += "[^/]";
      } else if (ch === "[") {
        const end = glob.indexOf("]", i + 2);
        if (end > 0) {
          let cls = glob.slice(i + 1, end);
          if (cls[0] === "!") cls = "^" + cls.slice(1);
          out += "[" + cls.replace(/\\/g, "\\\\") + "]";
          i = end;
        } else {
          out += "\\[";
        }
      } else if (ch === "\\" && i + 1 < glob.length) {
        out += glob[i + 1].replace(/[.*+?^${}()|[\]\\\/]/g, "\\$&");
        i += 1;
      } else {
        out += ch.replace(/[.*+?^${}()|[\]\\\/]/g, "\\$&");
      }
    }
    return out;
  }

  function compile(raw) {
    let line = String(raw).replace(/\r$/, "");
    line = line.replace(/(?<!\\)\s+$/, "");
    if (line === "" || line[0] === "#") return null;
    let negate = false;
    if (line[0] === "!") {
      negate = true;
      line = line.slice(1);
    } else if (line.startsWith("\\!") || line.startsWith("\\#")) {
      line = line.slice(1);
    }
    let dirOnly = false;
    if (line.endsWith("/")) {
      dirOnly = true;
      line = line.slice(0, -1);
    }
    if (line === "") return null;
    const anchored = line.indexOf("/") >= 0;
    if (line[0] === "/") line = line.slice(1);
    const body = globToRegex(line);
    const prefix = anchored ? "^" : "^(?:.*/)?";
    const regex = new RegExp(prefix + body + (dirOnly ? "/$" : "/?$"));
    return { regex, negate, dirOnly };
  }

  return function ignore() {
    const rules = [];
    const api = {
      add(patterns) {
        const list = Array.isArray(patterns) ? patterns : String(patterns).split(/\r?\n/);
        for (const raw of list) {
          const rule = compile(raw);
          if (rule) rules.push(rule);
        }
        return api;
      },
      ignores(input) {
        const normalized = String(input).replace(/\\/g, "/").replace(/^\.\//, "");
        const trailing = normalized.endsWith("/");
        const segments = normalized.split("/").filter((s) => s !== "");
        const test = function (candidate, isDir) {
          let ignored = false;
          for (const rule of rules) {
            if (rule.dirOnly && !isDir) continue;
            const target = isDir ? candidate + "/" : candidate;
            if (rule.regex.test(target)) ignored = !rule.negate;
          }
          return ignored;
        };
        for (let i = 1; i < segments.length; i++) {
          if (test(segments.slice(0, i).join("/"), true)) return true;
        }
        return test(segments.join("/"), trailing);
      },
    };
    return api;
  };
}

// --- `proper-lockfile` (trust store) ----------------------------------------

function __pi_sdk_proper_lockfile() {
  return {
    lockSync(target, options) {
      const fs = __pi_virtual("node:fs");
      const lockPath = (options && options.lockfilePath) || String(target) + ".lock";
      let lastError;
      for (let attempt = 0; attempt < 40; attempt++) {
        try {
          fs.mkdirSync(lockPath);
          return function release() {
            try {
              fs.rmdirSync(lockPath);
            } catch (_error) {
              /* already released */
            }
          };
        } catch (error) {
          lastError = error;
          if (!error || error.code !== "EEXIST") break;
        }
      }
      throw lastError || new Error("could not acquire lock " + lockPath);
    },
  };
}

// --- `diff` (jsdiff subset: diffLines, createTwoFilesPatch) -----------------

function __pi_sdk_diff_module() {
  function tokenize(text) {
    return String(text).match(/[^\n]*\n|[^\n]+$/g) || [];
  }

  // Myers O(ND) shortest edit script over line tokens.
  function edits(a, b) {
    const n = a.length;
    const m = b.length;
    const max = n + m;
    const offset = max;
    let v = new Array(2 * max + 2).fill(0);
    const trace = [];
    let found = -1;
    for (let d = 0; d <= max && found < 0; d++) {
      trace.push(v.slice());
      for (let k = -d; k <= d; k += 2) {
        let x;
        if (k === -d || (k !== d && v[offset + k - 1] < v[offset + k + 1])) x = v[offset + k + 1];
        else x = v[offset + k - 1] + 1;
        let y = x - k;
        while (x < n && y < m && a[x] === b[y]) {
          x++;
          y++;
        }
        v[offset + k] = x;
        if (x >= n && y >= m) {
          found = d;
          break;
        }
      }
    }
    const script = [];
    let x = n;
    let y = m;
    for (let d = found; d > 0; d--) {
      const prev = trace[d];
      const k = x - y;
      let prevK;
      if (k === -d || (k !== d && prev[offset + k - 1] < prev[offset + k + 1])) prevK = k + 1;
      else prevK = k - 1;
      const prevX = prev[offset + prevK];
      const prevY = prevX - prevK;
      while (x > prevX && y > prevY) {
        script.push({ type: "=", line: a[x - 1] });
        x--;
        y--;
      }
      if (x === prevX) script.push({ type: "+", line: b[y - 1] });
      else script.push({ type: "-", line: a[x - 1] });
      x = prevX;
      y = prevY;
    }
    while (x > 0 && y > 0) {
      script.push({ type: "=", line: a[x - 1] });
      x--;
      y--;
    }
    return script.reverse();
  }

  function diffLines(oldStr, newStr) {
    const script = edits(tokenize(oldStr), tokenize(newStr));
    const parts = [];
    let i = 0;
    while (i < script.length) {
      const type = script[i].type;
      if (type === "=") {
        const lines = [];
        while (i < script.length && script[i].type === "=") lines.push(script[i++].line);
        parts.push({ count: lines.length, added: false, removed: false, value: lines.join("") });
        continue;
      }
      // A change block: removals first, then additions (jsdiff ordering).
      const removed = [];
      const added = [];
      while (i < script.length && script[i].type !== "=") {
        if (script[i].type === "-") removed.push(script[i].line);
        else added.push(script[i].line);
        i++;
      }
      if (removed.length) parts.push({ count: removed.length, added: false, removed: true, value: removed.join("") });
      if (added.length) parts.push({ count: added.length, added: true, removed: false, value: added.join("") });
    }
    return parts;
  }

  function structuredPatch(oldName, newName, oldStr, newStr, oldHeader, newHeader, options) {
    const context = options && typeof options.context === "number" ? options.context : 4;
    const diff = diffLines(oldStr, newStr);
    diff.push({ value: "", lines: [], added: false, removed: false });
    const hunks = [];
    let oldRangeStart = 0;
    let newRangeStart = 0;
    let curRange = [];
    let oldLine = 1;
    let newLine = 1;
    const contextLines = (lines) => lines.map((entry) => " " + entry);
    for (let i = 0; i < diff.length; i++) {
      const current = diff[i];
      const lines = current.lines || tokenize(current.value);
      current.lines = lines;
      if (current.added || current.removed) {
        if (!oldRangeStart) {
          const prev = diff[i - 1];
          oldRangeStart = oldLine;
          newRangeStart = newLine;
          if (prev) {
            curRange = context > 0 ? contextLines(prev.lines.slice(-context)) : [];
            oldRangeStart -= curRange.length;
            newRangeStart -= curRange.length;
          }
        }
        for (const entry of lines) curRange.push((current.added ? "+" : "-") + entry);
        if (current.added) newLine += lines.length;
        else oldLine += lines.length;
      } else {
        if (oldRangeStart) {
          if (lines.length <= context * 2 && i < diff.length - 2) {
            for (const entry of contextLines(lines)) curRange.push(entry);
          } else {
            const contextSize = Math.min(lines.length, context);
            for (const entry of contextLines(lines.slice(0, contextSize))) curRange.push(entry);
            hunks.push({
              oldStart: oldRangeStart,
              oldLines: oldLine - oldRangeStart + contextSize,
              newStart: newRangeStart,
              newLines: newLine - newRangeStart + contextSize,
              lines: curRange,
            });
            oldRangeStart = 0;
            newRangeStart = 0;
            curRange = [];
          }
        }
        oldLine += lines.length;
        newLine += lines.length;
      }
    }
    return { oldFileName: oldName, newFileName: newName, oldHeader, newHeader, hunks };
  }

  function formatPatch(patch, options) {
    const headersOnly = options && options.headerOptions === FILE_HEADERS_ONLY;
    const ret = [];
    if (!headersOnly && patch.oldFileName == patch.newFileName) {
      ret.push("Index: " + patch.oldFileName);
    }
    if (!headersOnly) ret.push("===================================================================");
    ret.push("--- " + patch.oldFileName + (typeof patch.oldHeader === "undefined" ? "" : "\t" + patch.oldHeader));
    ret.push("+++ " + patch.newFileName + (typeof patch.newHeader === "undefined" ? "" : "\t" + patch.newHeader));
    for (const hunk of patch.hunks) {
      let oldStart = hunk.oldStart;
      let newStart = hunk.newStart;
      if (hunk.oldLines === 0) oldStart -= 1;
      if (hunk.newLines === 0) newStart -= 1;
      ret.push("@@ -" + oldStart + "," + hunk.oldLines + " +" + newStart + "," + hunk.newLines + " @@");
      for (const line of hunk.lines) {
        if (line.endsWith("\n")) ret.push(line.slice(0, -1));
        else {
          ret.push(line);
          ret.push("\\ No newline at end of file");
        }
      }
    }
    return ret.join("\n") + "\n";
  }

  const FILE_HEADERS_ONLY = { includeIndex: false, includeUnderline: false, includeFileHeaders: true };
  return {
    FILE_HEADERS_ONLY,
    diffLines,
    structuredPatch,
    formatPatch,
    createTwoFilesPatch: function (oldName, newName, oldStr, newStr, oldHeader, newHeader, options) {
      return formatPatch(structuredPatch(oldName, newName, oldStr, newStr, oldHeader, newHeader, options), options);
    },
  };
}

// --- lazy export tables -----------------------------------------------------

// Exports of one generated port, as lazy exports.
//
// The ESM facade evaluates `export const X = module.X` for every name when the
// module is first imported, so a getter alone would build every port as soon
// as any extension imports the module. Functions are therefore handed out as
// thin forwarders that build their port on the first *call*; classes get a
// constructor proxy for the same reason.
function __pi_sdk_port_lazy_table(map, skip, classes) {
  const table = {};
  for (const name of Object.keys(map)) {
    if (skip && Object.prototype.hasOwnProperty.call(skip, name)) continue;
    const portId = map[name][0];
    const exportName = map[name][1];
    const isClass = classes && classes.indexOf(name) >= 0;
    table[name] = function () {
      if (isClass) {
        return new Proxy(function () {}, {
          construct: function (_target, args) {
            return Reflect.construct(__pi_sdk_port(portId)[exportName], args);
          },
          get: function (_target, key) {
            if (key === "name") return exportName;
            return __pi_sdk_port(portId)[exportName][key];
          },
          has: function (_target, key) {
            return key in __pi_sdk_port(portId)[exportName];
          },
        });
      }
      return function () {
        return __pi_sdk_port(portId)[exportName].apply(this, arguments);
      };
    };
  }
  return table;
}

// `typebox/compile` and `typebox/value` are ES modules answered by the loader,
// not virtual modules, so the shim reaches the same `schema.validate` host op.
function __pi_sdk_schema_validate(schema, value) {
  const call = globalThis.__pi_node_call;
  if (typeof call === "function") return call("schema.validate", { schema: schema, value: value });
  const raw = globalThis.host_node_call("schema.validate", JSON.stringify({ schema: schema, value: value }));
  const envelope = typeof raw === "string" ? JSON.parse(raw) : raw;
  if (envelope && envelope.ok === true) return envelope.value;
  throw new Error(envelope && envelope.message ? envelope.message : "the pi extension host refused schema.validate");
}

function __pi_sdk_typebox_compile(schema) {
  return {
    Check: function (value) {
      return __pi_sdk_schema_validate(schema, value).valid === true;
    },
    Errors: function (value) {
      const answer = __pi_sdk_schema_validate(schema, value);
      return Array.isArray(answer.errors) ? answer.errors.slice() : [];
    },
  };
}

function __pi_sdk_typebox_check(schema, value) {
  return __pi_sdk_schema_validate(schema, value).valid === true;
}

// `Value.Convert` subset: coerce scalar leaves toward the declared type, in
// place for objects and arrays, the way upstream's `validateToolArguments`
// relies on.
function __pi_sdk_typebox_convert(schema, value) {
  if (schema === null || typeof schema !== "object") return value;
  const types = Array.isArray(schema.type) ? schema.type : schema.type === undefined ? [] : [schema.type];
  if (value !== null && typeof value === "object") {
    if (Array.isArray(value)) {
      if (schema.items && !Array.isArray(schema.items)) {
        for (let i = 0; i < value.length; i++) value[i] = __pi_sdk_typebox_convert(schema.items, value[i]);
      }
    } else if (schema.properties) {
      for (const key of Object.keys(schema.properties)) {
        if (Object.prototype.hasOwnProperty.call(value, key)) {
          value[key] = __pi_sdk_typebox_convert(schema.properties[key], value[key]);
        }
      }
    }
    return value;
  }
  if (types.indexOf("number") >= 0 || types.indexOf("integer") >= 0) {
    if (typeof value === "string" && value.trim() !== "" && Number.isFinite(Number(value))) return Number(value);
    if (typeof value === "boolean") return value ? 1 : 0;
  }
  if (types.indexOf("boolean") >= 0 && typeof value === "string") {
    if (value === "true") return true;
    if (value === "false") return false;
  }
  if (types.indexOf("string") >= 0 && (typeof value === "number" || typeof value === "boolean")) return String(value);
  if (Array.isArray(schema.anyOf)) {
    for (const branch of schema.anyOf) {
      const converted = __pi_sdk_typebox_convert(branch, value);
      if (converted !== value) return converted;
    }
  }
  return value;
}

function __pi_sdk_ca_port_names() {
  const names = {};
  const add = (portId, list) => {
    for (const name of list) names[name] = [portId, name];
  };
  add("ca_compaction", [
    "calculateContextTokens",
    "compact",
    "estimateTokens",
    "findCutPoint",
    "findTurnStartIndex",
    "generateSummary",
    "generateSummaryWithUsage",
    "getLastAssistantUsage",
    "shouldCompact",
  ]);
  add("ca_branch_summary", ["collectEntriesForBranchSummary", "generateBranchSummary", "prepareBranchEntries"]);
  add("ca_event_bus", ["createEventBus"]);
  add("ca_truncate", ["truncateTail"]);
  add("ca_source_info", ["createSyntheticSourceInfo"]);
  add("ca_skills", ["formatSkillsForPrompt", "loadSkills", "loadSkillsFromDir"]);
  add("ca_edit_diff", ["generateDiffString", "generateUnifiedPatch"]);
  add("ca_shell", ["getShellConfig", "getPowerShellConfig"]);
  add("ca_trust_manager", ["hasTrustRequiringProjectResources", "ProjectTrustStore"]);
  return names;
}

function __pi_sdk_ca_lazy_exports() {
  const table = __pi_sdk_port_lazy_table(__pi_sdk_ca_port_names(), undefined, ["ProjectTrustStore"]);
  // Lazy (not plain) so the generated ports stay unparsed work until read.
  return table;
}

function __pi_sdk_agent_core_lazy_exports() {
  return __pi_sdk_port_lazy_table({
    agentLoop: ["agent_loop", "agentLoop"],
    agentLoopContinue: ["agent_loop", "agentLoopContinue"],
    runAgentLoop: ["agent_loop", "runAgentLoop"],
    runAgentLoopContinue: ["agent_loop", "runAgentLoopContinue"],
    runToolCall: ["agent_loop", "runToolCall"],
    streamProxy: ["agent_proxy", "streamProxy"],
    setDefaultStreamFn: ["agent_stream_fn", "setDefaultStreamFn"],
  });
}

// The helpers `@earendil-works/pi-ai` re-exports from `utils/*` that the shim
// did not have (the agent loop and compaction need them, extensions may too).
function __pi_sdk_ai_extra_lazy_exports(existing) {
  const skip = {};
  for (const name of Object.keys(existing)) skip[name] = true;
  const map = {};
  const add = (portId, list) => {
    for (const name of list) map[name] = [portId, name];
  };
  add("ai_text", ["getSystemMessageText", "renderSystemMessageUpdate"]);
  add("ai_transcript", [
    "createInitialSystemMessage",
    "normalizeContext",
    "getInitialSystemMessage",
    "withoutInitialSystemMessage",
    "resolveTranscript",
    "getToolStateChanges",
    "getDeclaredTools",
    "hasToolRedefinitions",
    "hasNonAdditiveToolChanges",
    "resolveTranscriptTools",
  ]);
  add("ai_retry", ["DEFAULT_MAX_AGENT_RETRY_DELAY_MS", "retryDelayMs", "retryAssistantCall", "isRetryableAssistantError"]);
  add("ai_json_parse", ["repairJson", "parseJsonWithRepair", "parseToolCallArguments", "parseStreamingJson"]);
  add("ai_validation", ["validateToolCall", "validateToolArguments"]);
  return __pi_sdk_port_lazy_table(map, skip);
}

// --- hand-written coding-agent exports --------------------------------------

function __pi_sdk_make_tool_result_guard(toolName) {
  return function (event) {
    return event !== null && typeof event === "object" && event.toolName === toolName;
  };
}

/** `parseSkillBlock` (`core/agent-session.ts`). */
function __pi_sdk_parse_skill_block(text) {
  const match = String(text).match(
    /^<skill name="([^"]+)" location="([^"]+)">\n([\s\S]*?)\n<\/skill>(?:\n\n([\s\S]+))?$/,
  );
  if (!match) return null;
  const userMessage = match[4] === undefined ? undefined : match[4].trim() || undefined;
  return { name: match[1], location: match[2], content: match[3], userMessage };
}

/** `parseSessionEntries` (`core/session-manager.ts`). */
function __pi_sdk_parse_session_entries(content) {
  const entries = [];
  for (const line of String(content).trim().split("\n")) {
    if (!line.trim()) continue;
    try {
      entries.push(JSON.parse(line));
    } catch (_error) {
      /* skip malformed lines */
    }
  }
  return entries;
}

/** `getLatestCompactionEntry` (`core/session-manager.ts`). */
function __pi_sdk_get_latest_compaction_entry(entries) {
  for (let i = entries.length - 1; i >= 0; i--) {
    if (entries[i].type === "compaction") return entries[i];
  }
  return null;
}

/** `readStoredCredential` (`core/auth-storage.ts`). */
function __pi_sdk_read_stored_credential(providerId, authPath) {
  try {
    const fs = __pi_virtual("node:fs");
    const path = __pi_virtual("node:path");
    const file = __pi_sdk_expand_home(authPath === undefined ? path.join(__pi_sdk_get_agent_dir(), "auth.json") : authPath);
    const raw = String(fs.readFileSync(file, "utf-8")).replace(/^﻿/, "");
    return JSON.parse(raw)[providerId];
  } catch (_error) {
    return undefined;
  }
}

function __pi_sdk_make_credential_synchronization_error() {
  return class CredentialSynchronizationError extends Error {
    constructor(providerId, operation, credential, options) {
      super("Credential " + operation + " committed for " + providerId + ", but local synchronization failed", options);
      this.name = "CredentialSynchronizationError";
      this.providerId = providerId;
      this.operation = operation;
      this.credential = credential;
    }
  };
}

/** `loadProjectContextFiles` (`core/resource-loader.ts`), without linked-worktree shadowing. */
function __pi_sdk_load_project_context_files(options) {
  const fs = __pi_virtual("node:fs");
  const path = __pi_virtual("node:path");
  const candidates = ["AGENTS.override.md", "AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"];
  const fromDir = function (dir) {
    for (const filename of candidates) {
      const filePath = path.join(dir, filename);
      if (!fs.existsSync(filePath)) continue;
      try {
        if (!fs.statSync(filePath).isFile()) continue;
        return { path: filePath, content: String(fs.readFileSync(filePath, "utf-8")).replace(/^﻿/, "") };
      } catch (error) {
        console.error("Warning: Could not read " + filePath + ": " + error);
      }
    }
    return null;
  };
  const cwd = path.resolve(__pi_sdk_expand_home(options.cwd));
  const agentDir = path.resolve(__pi_sdk_expand_home(options.agentDir));
  const files = [];
  const seen = new Set();
  const global = fromDir(agentDir);
  if (global) {
    files.push(global);
    seen.add(global.path);
  }
  const ancestors = [];
  let current = cwd;
  for (;;) {
    const file = fromDir(current);
    if (file && !seen.has(file.path)) {
      ancestors.unshift(file);
      seen.add(file.path);
    }
    const parent = path.dirname(current);
    if (parent === current) break;
    current = parent;
  }
  return files.concat(ancestors);
}

// `config.ts` `getPackageDir`: `PI_PACKAGE_DIR`, else the directory of the
// running executable (the same rule upstream applies to a compiled binary).
function __pi_sdk_get_package_dir() {
  const path = __pi_virtual("node:path");
  const env = (globalThis.process && globalThis.process.env) || {};
  if (env.PI_PACKAGE_DIR) return path.resolve(__pi_sdk_expand_home(env.PI_PACKAGE_DIR));
  const exec = globalThis.process && globalThis.process.execPath;
  return exec ? path.dirname(exec) : path.resolve(".");
}

function __pi_sdk_package_path(name) {
  return function () {
    return __pi_virtual("node:path").resolve(__pi_virtual("node:path").join(__pi_sdk_get_package_dir(), name));
  };
}


/** `utils/mime.ts` `detectSupportedImageMimeType` over a header window. */
function __pi_sdk_detect_image_mime(bytes) {
  const startsWith = (offset, text) => {
    for (let i = 0; i < text.length; i++) if (bytes[offset + i] !== text.charCodeAt(i)) return false;
    return true;
  };
  if (bytes.length >= 8 && bytes[0] === 0x89 && startsWith(1, "PNG") && bytes[4] === 0x0d && bytes[5] === 0x0a && bytes[6] === 0x1a && bytes[7] === 0x0a) {
    return "image/png";
  }
  if (bytes.length >= 3 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) return "image/jpeg";
  if (bytes.length >= 6 && (startsWith(0, "GIF87a") || startsWith(0, "GIF89a"))) return "image/gif";
  if (bytes.length >= 12 && startsWith(0, "RIFF") && startsWith(8, "WEBP")) return "image/webp";
  return null;
}

async function __pi_sdk_detect_image_mime_from_file(filePath) {
  const fs = __pi_virtual("node:fs");
  const fd = fs.openSync(String(filePath), "r");
  try {
    const buffer = new Uint8Array(4112);
    const read = fs.readSync(fd, buffer, 0, buffer.length, 0);
    return __pi_sdk_detect_image_mime(buffer.subarray(0, read));
  } finally {
    fs.closeSync(fd);
  }
}

/** `utils/image-resize.ts` `formatDimensionNote`. */
function __pi_sdk_format_dimension_note(result) {
  if (!result.wasResized) return undefined;
  const scale = result.originalWidth / result.width;
  return (
    "[Image: original " + result.originalWidth + "x" + result.originalHeight + ", displayed at " +
    result.width + "x" + result.height + ". Multiply coordinates by " + scale.toFixed(2) +
    " to map to original image.]"
  );
}

/** `wrapRegisteredTool(s)` (`core/extensions/wrapper.ts`). */
function __pi_sdk_wrap_registered_tool(registeredTool, runner) {
  const definition = registeredTool.definition;
  return {
    name: definition.name,
    label: definition.label,
    description: definition.description,
    parameters: definition.parameters,
    outputSchema: definition.outputSchema,
    constrainedSampling: definition.constrainedSampling,
    prepareArguments: definition.prepareArguments,
    executionMode: definition.executionMode,
    execute: function (toolCallId, params, signal, onUpdate, ctx) {
      return definition.execute(
        toolCallId,
        params,
        signal,
        onUpdate,
        ctx !== undefined ? ctx : runner.createToolContext(toolCallId, signal),
      );
    },
  };
}

function __pi_sdk_wrap_registered_tools(registeredTools, runner) {
  return registeredTools.map((tool) => __pi_sdk_wrap_registered_tool(tool, runner));
}

// `core/tools/bash.ts` `createLocalShellOperations`, over the shim's
// `child_process`.
function __pi_sdk_create_local_shell_operations(shellName, resolveShellConfig) {
  return {
    exec: async function (command, cwd, options) {
      const { onData, signal, timeout, env } = options || {};
      const fs = __pi_virtual("node:fs");
      const childProcess = __pi_virtual("node:child_process");
      const shellPorts = __pi_sdk_port("ca_shell");
      let timeoutMs;
      if (timeout !== undefined) {
        if (!Number.isFinite(timeout) || timeout <= 0) {
          throw new Error("Invalid timeout: must be a finite number of seconds");
        }
        timeoutMs = timeout * 1000;
        if (timeoutMs > 2147483647) throw new Error("Invalid timeout: maximum is " + 2147483647 / 1000 + " seconds");
      }
      if (signal && signal.aborted) throw new Error("aborted");
      const shellConfig = resolveShellConfig();
      if (!fs.existsSync(cwd)) {
        throw new Error("Working directory does not exist: " + cwd + "\nCannot execute " + shellName + " commands.");
      }
      const fromStdin = shellConfig.commandTransport === "stdin";
      const child = childProcess.spawn(
        shellConfig.shell,
        fromStdin ? shellConfig.args : shellConfig.args.concat([command]),
        {
          cwd,
          detached: globalThis.process.platform !== "win32",
          env: env || shellPorts.getShellEnv(),
          stdio: [fromStdin ? "pipe" : "ignore", "pipe", "pipe"],
          windowsHide: true,
        },
      );
      if (fromStdin && child.stdin) {
        child.stdin.on("error", function () {});
        child.stdin.end(command);
      }
      if (child.pid) shellPorts.trackDetachedChildPid(child.pid);
      let timedOut = false;
      let timer;
      const onAbort = function () {
        if (child.pid) shellPorts.killProcessTree(child.pid);
      };
      try {
        if (timeoutMs !== undefined) {
          timer = setTimeout(function () {
            timedOut = true;
            if (child.pid) shellPorts.killProcessTree(child.pid);
          }, timeoutMs);
        }
        if (child.stdout) child.stdout.on("data", onData);
        if (child.stderr) child.stderr.on("data", onData);
        if (signal) {
          if (signal.aborted) onAbort();
          else signal.addEventListener("abort", onAbort, { once: true });
        }
        const exitCode = await __pi_sdk_wait_for_child_process(child);
        if (signal && signal.aborted) throw new Error("aborted");
        if (timedOut) throw new Error("timeout:" + timeout);
        const signalCode = child.signalCode;
        const signals = (__pi_virtual("node:os").constants || {}).signals || {};
        return {
          exitCode: exitCode !== null && exitCode !== undefined ? exitCode : signalCode ? 128 + (signals[signalCode] || 0) : 1,
        };
      } finally {
        if (child.pid) shellPorts.untrackDetachedChildPid(child.pid);
        if (timer) clearTimeout(timer);
        if (signal) signal.removeEventListener("abort", onAbort);
      }
    },
  };
}

function __pi_sdk_create_local_bash_operations(options) {
  const shellPath = options && options.shellPath;
  return __pi_sdk_create_local_shell_operations("bash", function () {
    return __pi_sdk_port("ca_shell").getShellConfig(shellPath);
  });
}

function __pi_sdk_create_local_powershell_operations() {
  const prefix = "try { [Console]::OutputEncoding=[System.Text.Encoding]::UTF8 } catch {}\n";
  const operations = __pi_sdk_create_local_shell_operations("PowerShell", function () {
    return __pi_sdk_port("ca_shell").getPowerShellConfig();
  });
  return {
    exec: function (command, cwd, options) {
      return operations.exec(prefix + command, cwd, options);
    },
  };
}

// `createPowerShellToolDefinition` (`core/tools/powershell.ts`). The result
// formatting is the standard tail truncation; the TUI renderers upstream
// attaches are not carried (the host draws tool rows itself).
function __pi_sdk_create_powershell_tool_definition(cwd, options) {
  const Type = __pi_virtual("typebox").Type;
  const opts = options || {};
  const operations = opts.operations || __pi_sdk_create_local_powershell_operations();
  const truncate = __pi_sdk_port("ca_truncate");
  return {
    name: "powershell",
    label: "powershell",
    description:
      "Execute a PowerShell command in the current working directory. Returns stdout and stderr. Output is truncated to last " +
      truncate.DEFAULT_MAX_LINES + " lines or " + truncate.formatSize(truncate.DEFAULT_MAX_BYTES) +
      " (whichever is hit first). Optionally provide a timeout in seconds.",
    promptSnippet: "Execute PowerShell commands",
    promptGuidelines: ["You can inspect PI_* environment variables for current model and session details."],
    parameters: Type.Object({
      command: Type.String({ description: "PowerShell command to execute" }),
      timeout: Type.Optional(Type.Number({ description: "Timeout in seconds (optional, no default timeout)" })),
    }),
    execute: async function (_toolCallId, params, signal, onUpdate) {
      let spawnContext = { command: params.command, cwd, env: Object.assign({}, __pi_sdk_port("ca_shell").getShellEnv()) };
      if (typeof opts.spawnHook === "function") spawnContext = opts.spawnHook(spawnContext);
      const chunks = [];
      const decoder = new TextDecoder();
      const { exitCode } = await operations.exec(spawnContext.command, spawnContext.cwd, {
        onData: function (data) {
          chunks.push(typeof data === "string" ? data : decoder.decode(data, { stream: true }));
          if (typeof onUpdate === "function") {
            const partial = truncate.truncateTail(chunks.join(""));
            onUpdate({ content: [{ type: "text", text: partial.content }], details: undefined });
          }
        },
        signal,
        timeout: params.timeout,
        env: spawnContext.env,
      });
      const full = chunks.join("");
      const result = truncate.truncateTail(full);
      let text = result.content || "(no output)";
      const details = {};
      if (result.truncated) {
        details.truncation = result;
        text += "\n\n[Showing last " + result.outputLines + " of " + result.totalLines + " lines.]";
      }
      if (exitCode !== 0 && exitCode !== null) {
        throw new Error(text + "\n\nCommand exited with code " + exitCode);
      }
      return { content: [{ type: "text", text }], details: result.truncated ? details : undefined };
    },
  };
}

function __pi_sdk_create_powershell_tool(cwd, options) {
  const definition = __pi_sdk_create_powershell_tool_definition(cwd, options);
  const tool = {
    name: definition.name,
    label: definition.label,
    description: definition.description,
    parameters: definition.parameters,
    execute: function (toolCallId, params, signal, onUpdate, ctx) {
      return definition.execute(toolCallId, params, signal, onUpdate, ctx);
    },
    promptSnippet: definition.promptSnippet,
    promptGuidelines: definition.promptGuidelines,
  };
  return tool;
}

// The three built-in extensions are native in this host: the CLI loads them
// before any JS extension runs, so by the time an extension gets this factory
// the behaviour it would register is already live. The factory is therefore a
// valid no-op `ExtensionFactory`, tagged so a caller can tell which built-in
// it stands for.
function __pi_sdk_builtin_extension_factory(name) {
  return function (_options) {
    const factory = function (_pi) {
      /* registered natively by the host */
    };
    Object.defineProperty(factory, "builtinExtension", { value: name, enumerable: false });
    return factory;
  };
}

// `discoverAndLoadExtensions(paths, cwd, agentDir, eventBus)`: an empty path
// list is a valid answer (nothing to load); loading real extensions needs the
// host loader, which cannot be re-entered from inside an extension.
async function __pi_sdk_discover_and_load_extensions(configuredPaths) {
  if (Array.isArray(configuredPaths) && configuredPaths.length > 0) {
    throw __pi_sdk_gap_error(
      "@earendil-works/pi-coding-agent",
      "discoverAndLoadExtensions",
      "loading extensions needs the host's extension loader, which cannot be re-entered from a running extension",
    );
  }
  return { extensions: [], errors: [], runtime: createExtensionRuntime() };
}

function __pi_sdk_ca_gap_reasons() {
  const __pi_sdk_ca_gap_hosted =
    "this is the host application itself (the Rust binary); a running extension cannot embed or re-enter it";
  const __pi_sdk_ca_gap_component =
    "an interactive-mode screen component; pi-rust renders this natively (ratatui) and has no JS Component for it. Build a custom() component or use ctx.ui dialogs instead";
  const reasons = {
    AgentSessionRuntime: __pi_sdk_ca_gap_hosted,
    createAgentSessionRuntime: __pi_sdk_ca_gap_hosted,
    createAgentSessionServices: __pi_sdk_ca_gap_hosted,
    createAgentSessionFromServices: __pi_sdk_ca_gap_hosted,
    ExtensionRunner: "the extension runner is the Rust host (pi-extensions); there is no JS runner object to construct",
    ModelRuntime: "the model runtime is the Rust model registry; use ctx.modelRegistry or the ModelRegistry class",
    InteractiveMode: __pi_sdk_ca_gap_hosted,
    RpcClient: __pi_sdk_ca_gap_hosted,
    main: __pi_sdk_ca_gap_hosted,
    runPrintMode: __pi_sdk_ca_gap_hosted,
    runRpcMode: __pi_sdk_ca_gap_hosted,
    parseArgs: "CLI argument parsing is implemented in Rust (clap) and not exposed to extensions",
    resolveCliModel: "CLI model resolution is implemented in Rust and not exposed to extensions",
    resolveModelScopeWithDiagnostics: "model scope resolution is implemented in Rust and not exposed to extensions",
    Theme: "themes are Rust values; use the theme argument handed to render callbacks and ctx.ui.theme",
    initTheme: "the host owns theme initialisation",
    resizeImage: "the host exposes no image codec to extensions",
    convertToPng: "the host exposes no image codec to extensions",
    truncateToVisualLines: "needs the TS pi-tui Text component's wrapping, which the ratatui TUI does not provide to JS",
  };
  for (const name of [
    "ArminComponent",
    "AssistantMessageComponent",
    "BashExecutionComponent",
    "BranchSummaryMessageComponent",
    "CompactionSummaryMessageComponent",
    "CustomMessageComponent",
    "ExtensionEditorComponent",
    "ExtensionInputComponent",
    "ExtensionSelectorComponent",
    "FooterComponent",
    "LoginDialogComponent",
    "ModelSelectorComponent",
    "OAuthSelectorComponent",
    "SessionSelectorComponent",
    "SettingsSelectorComponent",
    "ShowImagesSelectorComponent",
    "SkillInvocationMessageComponent",
    "ThemeSelectorComponent",
    "ThinkingSelectorComponent",
    "ToolExecutionComponent",
    "TreeSelectorComponent",
    "UserMessageComponent",
    "UserMessageSelectorComponent",
  ]) {
    reasons[name] = __pi_sdk_ca_gap_component;
  }
  return reasons;
}

function __pi_sdk_ca_extra_exports() {
  return {
    CURRENT_SESSION_VERSION: __pi_sdk_session_version,
    // Same value as `compaction.ts` (kept here so reading it does not build the port).
    DEFAULT_COMPACTION_SETTINGS: { enabled: true, reserveTokens: 16384, keepRecentTokens: 20000 },
    CredentialSynchronizationError: __pi_sdk_make_credential_synchronization_error(),
    VIRTUAL_MODEL_STATE_ENTRY: "pi.virtual-model-state",
    buildContextEntries: __pi_sdk_build_context_entries,
    createCodemodeExtension: __pi_sdk_builtin_extension_factory("codemode"),
    createLocalBashOperations: __pi_sdk_create_local_bash_operations,
    createLocalPowerShellOperations: __pi_sdk_create_local_powershell_operations,
    createMcpExtension: __pi_sdk_builtin_extension_factory("mcp"),
    createPowerShellTool: __pi_sdk_create_powershell_tool,
    createPowerShellToolDefinition: __pi_sdk_create_powershell_tool_definition,
    createToolSearchExtension: __pi_sdk_builtin_extension_factory("tool-search"),
    detectSupportedImageMimeTypeFromFile: __pi_sdk_detect_image_mime_from_file,
    discoverAndLoadExtensions: __pi_sdk_discover_and_load_extensions,
    formatDimensionNote: __pi_sdk_format_dimension_note,
    getDocsPath: __pi_sdk_package_path("docs"),
    getExamplesPath: __pi_sdk_package_path("examples"),
    getLatestCompactionEntry: __pi_sdk_get_latest_compaction_entry,
    getPackageDir: __pi_sdk_get_package_dir,
    getReadmePath: __pi_sdk_package_path("README.md"),
    isBashToolResult: __pi_sdk_make_tool_result_guard("bash"),
    isEditToolResult: __pi_sdk_make_tool_result_guard("edit"),
    isFindToolResult: __pi_sdk_make_tool_result_guard("find"),
    isGrepToolResult: __pi_sdk_make_tool_result_guard("grep"),
    isLsToolResult: __pi_sdk_make_tool_result_guard("ls"),
    isPowerShellToolResult: __pi_sdk_make_tool_result_guard("powershell"),
    isReadToolResult: __pi_sdk_make_tool_result_guard("read"),
    isWriteToolResult: __pi_sdk_make_tool_result_guard("write"),
    loadProjectContextFiles: __pi_sdk_load_project_context_files,
    migrateSessionEntries: function (entries) {
      __pi_sdk_session_migrate(entries);
    },
    parseSessionEntries: __pi_sdk_parse_session_entries,
    parseSkillBlock: __pi_sdk_parse_skill_block,
    readStoredCredential: __pi_sdk_read_stored_credential,
    sessionEntryToContextMessages: __pi_sdk_session_entry_to_context_messages,
    wrapRegisteredTool: __pi_sdk_wrap_registered_tool,
    wrapRegisteredTools: __pi_sdk_wrap_registered_tools,
  };
}

// --- `ctx.ui.editor` ----------------------------------------------------------

/**
 * The multi-line editor `ctx.ui.editor(title, prefill)` shows
 * (upstream `ExtensionEditorComponent`, `components/extension-editor.ts`).
 *
 * Enter submits, Alt+Enter / Shift+Enter (kitty) / Ctrl+J insert a newline,
 * Escape / Ctrl+C cancel. Upstream's Ctrl+G "open in $EDITOR" is not carried:
 * suspending the host's raw-mode terminal around a child process is not
 * something a JS component can do here.
 */
function __pi_ui_make_editor_component(title, prefill, theme, onSubmit, onCancel) {
  const fg = function (color, text) {
    return theme && typeof theme.fg === "function" ? theme.fg(color, text) : text;
  };
  const lines = String(prefill === undefined || prefill === null ? "" : prefill).split(/\r\n|\r|\n/);
  let row = lines.length - 1;
  let col = lines[row].length;
  let top = 0;
  const maxVisible = 12;
  const clampCol = function () {
    if (col > lines[row].length) col = lines[row].length;
  };
  const insert = function (text) {
    const parts = text.split(/\r\n|\r|\n/);
    const tail = lines[row].slice(col);
    lines[row] = lines[row].slice(0, col) + parts[0];
    for (let i = 1; i < parts.length; i++) {
      row += 1;
      lines.splice(row, 0, parts[i]);
    }
    col = lines[row].length;
    lines[row] += tail;
  };
  const newline = function () {
    const tail = lines[row].slice(col);
    lines[row] = lines[row].slice(0, col);
    row += 1;
    lines.splice(row, 0, tail);
    col = 0;
  };
  return {
    invalidate() {},
    getText() {
      return lines.join("\n");
    },
    handleInput(data) {
      if (typeof data !== "string" || data.length === 0) return;
      if (data === "\x1b" || data === "\x03") return onCancel();
      if (data === "\r") return onSubmit(lines.join("\n"));
      if (data === "\n" || data === "\x1b\r" || data === "\x1b[13;2u" || data === "\x1b[27;2;13~") return newline();
      if (data === "\x7f" || data === "\b") {
        if (col > 0) {
          lines[row] = lines[row].slice(0, col - 1) + lines[row].slice(col);
          col -= 1;
        } else if (row > 0) {
          col = lines[row - 1].length;
          lines[row - 1] += lines[row];
          lines.splice(row, 1);
          row -= 1;
        }
        return;
      }
      if (data === "\x1b[3~") {
        if (col < lines[row].length) lines[row] = lines[row].slice(0, col) + lines[row].slice(col + 1);
        else if (row < lines.length - 1) {
          lines[row] += lines[row + 1];
          lines.splice(row + 1, 1);
        }
        return;
      }
      if (data === "\x1b[D") {
        if (col > 0) col -= 1;
        else if (row > 0) {
          row -= 1;
          col = lines[row].length;
        }
        return;
      }
      if (data === "\x1b[C") {
        if (col < lines[row].length) col += 1;
        else if (row < lines.length - 1) {
          row += 1;
          col = 0;
        }
        return;
      }
      if (data === "\x1b[A") {
        if (row > 0) row -= 1;
        clampCol();
        return;
      }
      if (data === "\x1b[B") {
        if (row < lines.length - 1) row += 1;
        clampCol();
        return;
      }
      if (data === "\x1b[H" || data === "\x01") {
        col = 0;
        return;
      }
      if (data === "\x1b[F" || data === "\x05") {
        col = lines[row].length;
        return;
      }
      if (data === "\x0b") {
        lines[row] = lines[row].slice(0, col);
        return;
      }
      if (data === "\x15") {
        lines[row] = lines[row].slice(col);
        col = 0;
        return;
      }
      if (data.charCodeAt(0) === 27) return;
      // Printable input or a paste (bracketed-paste markers stripped).
      const text = data.replace(/\x1b\[20[01]~/g, "").replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g, "");
      if (text.length > 0) insert(text);
    },
    render(width) {
      const total = Math.max(4, Math.floor(Number(width) || 80));
      const border = fg("border", "-".repeat(total));
      const out = [border, "", " " + fg("accent", String(title)), ""];
      if (row < top) top = row;
      if (row >= top + maxVisible) top = row - maxVisible + 1;
      const inner = total - 2;
      for (let i = top; i < Math.min(lines.length, top + maxVisible); i++) {
        let text = lines[i];
        let shown;
        if (i === row) {
          const before = text.slice(0, col);
          const at = col < text.length ? text[col] : " ";
          const after = text.slice(col + 1);
          shown = before + "\x1b[7m" + at + "\x1b[27m" + after;
          text = before + at + after;
        } else {
          shown = text;
        }
        const visible = __pi_sdk_visible_width(text);
        out.push(" " + (visible > inner ? __pi_sdk_truncate_to_width(shown, inner, "", true) : shown));
      }
      out.push("");
      out.push(" " + fg("dim", "enter submit  alt+enter newline  esc cancel"));
      out.push("");
      out.push(border);
      return out;
    },
  };
}
