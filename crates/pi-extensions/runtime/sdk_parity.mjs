
// ===========================================================================
// SDK parity additions (upstream v1.3.0).
//
// Evaluated in the same script as `prelude.mjs` (see `PRELUDE_SOURCE`), so the
// function declarations below are hoisted and the module tables in the
// prelude can reference them. Everything here is a thin port of a pure
// upstream helper or an alias of a bridge the prelude already owns.
// ===========================================================================

// --- pi-coding-agent: `create<Tool>ToolDefinition`, `formatReadLineRange` ---

/** `create<Name>ToolDefinition(cwd, options?)` — same bridge as `create<Name>Tool`. */
function __pi_sdk_create_tool_definition_factory(name) {
  return function (cwd, _options) {
    return __pi_make_builtin_tool(name, cwd);
  };
}

function __pi_sdk_parse_line_number(value) {
  if (typeof value === "string" && value.trim() !== "") value = Number(value);
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

/** Port of `core/tools/render-utils.ts` `formatReadLineRange`. */
function __pi_sdk_format_read_line_range(offset, limit) {
  if ((offset === undefined || offset === null) && (limit === undefined || limit === null)) return "";
  const start = offset === undefined || offset === null ? 1 : __pi_sdk_parse_line_number(offset);
  if (start === undefined) return "";
  if (limit === undefined || limit === null) return ":" + start;
  const count = __pi_sdk_parse_line_number(limit);
  if (count === undefined) return "";
  const end = start + count - 1;
  return ":" + start + (end ? "-" + end : "");
}

// --- pi-tui: `renderFakeCursor` ---------------------------------------------

/** Wrap text in the fake-cursor markers (`tui.ts` `renderFakeCursor`). */
function __pi_sdk_render_fake_cursor(text) {
  return "\x1b_pi:fc\x07" + text + "\x1b_pi:/fc\x07";
}

// --- pi-ai: transcript replay helpers (`utils/transcript.ts`) ---------------

function __pi_sdk_is_system_message(message) {
  return message !== null && typeof message === "object" && message.role === "system";
}

function __pi_sdk_get_current_tools(messages) {
  const tools = new Map();
  for (const message of Array.isArray(messages) ? messages : []) {
    if (!__pi_sdk_is_system_message(message)) continue;
    for (const tool of message.toolsRemoved || []) tools.delete(tool.name);
    for (const tool of message.toolsAdded || []) tools.set(tool.name, tool);
  }
  return Array.from(tools.values());
}

function __pi_sdk_replay_system_message(messages) {
  const content = [];
  const sections = new Map();
  let timestamp;
  for (const message of Array.isArray(messages) ? messages : []) {
    if (!__pi_sdk_is_system_message(message)) continue;
    if (timestamp === undefined) timestamp = message.timestamp;
    const text = __pi_sdk_content_text(message.content);
    if (text.length > 0) content.push(text);
    for (const [name, value] of Object.entries(message.sections || {})) {
      if (value === null) sections.delete(name);
      else sections.set(name, value);
    }
  }
  const tools = __pi_sdk_get_current_tools(messages);
  if (timestamp === undefined && tools.length === 0) return undefined;
  const head = { role: "system", content: content.join("\n\n") };
  if (sections.size > 0) head.sections = Object.fromEntries(sections);
  if (tools.length > 0) head.toolsAdded = tools;
  head.timestamp = timestamp === undefined ? 0 : timestamp;
  return head;
}

function __pi_sdk_get_current_system_prompt(messages) {
  const message = __pi_sdk_replay_system_message(messages);
  if (!message) return "";
  const parts = [__pi_sdk_content_text(message.content)];
  for (const text of Object.values(message.sections || {})) {
    if (text !== null) parts.push(text);
  }
  return parts.filter((part) => part.length > 0).join("\n\n");
}

function __pi_sdk_collapse_system_messages(context) {
  const all = context && Array.isArray(context.messages) ? context.messages : [];
  const head = __pi_sdk_replay_system_message(all);
  const rest = all.filter((message) => !(message && message.role === "system"));
  return { messages: head ? [head].concat(rest) : rest };
}

// --- pi-ai/oauth, pi-ai/providers/all ---------------------------------------

/** The catalog accessors of `@earendil-works/pi-ai/providers/all` that the host can back. */
function __pi_sdk_pi_ai_providers_all_exports() {
  return {
    getBuiltinModel: __pi_sdk_get_builtin_model,
    getBuiltinModels: __pi_sdk_get_builtin_models,
    getBuiltinProviders: __pi_sdk_get_builtin_providers,
  };
}

// --- ExtensionAPI additions (v1.3.0): registrations the host reads back ------
//
// Each registration is recorded here and exposed to the host as JSON through
// a `globalThis.__pi_registered_*` reader, the same shape the markdown
// transformers and flags use. The functions (`route`, tool-renderer
// resolvers) never cross into Rust: the host calls back through
// `__pi_virtual_model_route` / `__pi_tool_render`.
//
// Who reads them:
//   * `registerToolRenderer`  -> `__pi_tool_render` (prelude) runs the
//     resolver chain for every tool row the interactive driver paints.
//   * `registerMcpServer`     -> `JsExtensionHost::registered_mcp_servers`,
//     reconciled with the MCP manager by `ExtensionRuntime::sync_mcp_servers`.
//   * `registerVirtualModel`  -> `JsExtensionHost::registered_virtual_models`
//     and `route_virtual_model`, feeding `pi_coding_agent::virtual_models`.

/** `host_current_extension()` — the extension on the stack, `<unknown>` when unattributed. */
function __pi_current_extension_path() {
  if (typeof globalThis.host_current_extension !== "function") return "<unknown>";
  const path = globalThis.host_current_extension();
  return typeof path === "string" && path.length > 0 ? path : "<unknown>";
}

const __PI_MCP_SERVER_NAME = /^[A-Za-z0-9_-]+$/;
const __PI_MCP_EXPOSURES = ["codemode", "deferred", "direct", "hidden"];
const __PI_MCP_EXPOSURE_ALIASES = { "codemode-deferred": "codemode" };

/** Port of `mcpNamespace` (`mcp-servers.ts`): names differing only in `-` / `_` share one. */
function __pi_mcp_namespace(name) {
  return String(name).replace(/-/g, "_");
}

/**
 * Port of `validateMcpServerConfig` (`mcp-servers.ts`) for the checks that do
 * not need `URL` parsing of OAuth fields. Returns a copy of the config with
 * exposure aliases resolved, or throws with upstream's message. The Rust MCP
 * manager validates the whole shape again when it applies the registration
 * (`mcp::config::validate_server_config`).
 */
function __pi_validate_mcp_server(name, raw, extensionPath) {
  const isRecord = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
  const fail = (message) => {
    throw new Error('Invalid MCP server registered by extension "' + extensionPath + '": ' + message);
  };
  if (typeof name !== "string" || !__PI_MCP_SERVER_NAME.test(name)) {
    fail('invalid server name "' + name + '" (use letters, digits, "_" and "-")');
  }
  if (!isRecord(raw)) fail('server "' + name + '" must be an object');
  const value = JSON.parse(JSON.stringify(raw));
  const resolveAlias = (entry) =>
    typeof entry === "string" && Object.prototype.hasOwnProperty.call(__PI_MCP_EXPOSURE_ALIASES, entry)
      ? __PI_MCP_EXPOSURE_ALIASES[entry]
      : entry;
  if (value.exposure !== undefined) value.exposure = resolveAlias(value.exposure);
  if (isRecord(value.toolExposure)) {
    for (const tool of Object.keys(value.toolExposure)) {
      value.toolExposure[tool] = resolveAlias(value.toolExposure[tool]);
    }
  }
  const exposures = __PI_MCP_EXPOSURES.map((entry) => '"' + entry + '"').join(", ");
  const isExposure = (entry) => typeof entry === "string" && __PI_MCP_EXPOSURES.indexOf(entry) !== -1;
  if (value.exposure !== undefined && !isExposure(value.exposure)) {
    fail('server "' + name + '": exposure must be one of ' + exposures);
  }
  if (value.toolExposure !== undefined) {
    if (!isRecord(value.toolExposure)) {
      fail('server "' + name + '": toolExposure must map tool names to exposures');
    }
    for (const tool of Object.keys(value.toolExposure)) {
      if (!isExposure(value.toolExposure[tool])) {
        fail('server "' + name + '": toolExposure "' + tool + '" must be one of ' + exposures);
      }
    }
  }
  if (value.enabled !== undefined && typeof value.enabled !== "boolean") {
    fail('server "' + name + '": enabled must be a boolean');
  }
  if (value.description !== undefined && typeof value.description !== "string") {
    fail('server "' + name + '": description must be a string');
  }
  if (value.timeout !== undefined && (typeof value.timeout !== "number" || !(value.timeout > 0))) {
    fail('server "' + name + '": timeout must be a positive number of seconds');
  }
  if (value.type === "sse") {
    fail('server "' + name + '": legacy SSE transport is not supported; use the streamable HTTP URL');
  }
  const type = value.type;
  if (typeof value.url === "string" && (type === undefined || type === "http" || type === "streamable-http")) {
    if (!/^https?:\/\/[^\s/]+/.test(value.url)) {
      fail('server "' + name + '": url must be an http or https URL');
    }
    return value;
  }
  if (typeof value.command === "string" && (type === undefined || type === "stdio")) {
    if (value.args !== undefined && !(Array.isArray(value.args) && value.args.every((arg) => typeof arg === "string"))) {
      fail('server "' + name + '": args must be an array of strings');
    }
    return value;
  }
  return fail('server "' + name + '" needs either "command" (stdio) or "url" (streamable HTTP)');
}

function __pi_install_parity_api(target) {
  const mcpServers = new Map();
  const virtualModels = new Map();

  const virtualKey = (provider, id) => String(provider) + "\u0000" + String(id);
  const bumpMcpVersion = () => {
    // The host compares this counter (echoed by `_pi_dispatch`) to notice
    // registrations made after the load pass.
    globalThis.__pi_mcp_version = (globalThis.__pi_mcp_version | 0) + 1;
  };

  const bumpVirtualVersion = () => {
    globalThis.__pi_virtual_models_version = (globalThis.__pi_virtual_models_version | 0) + 1;
  };

  const additions = {
    registerToolRenderer(resolver) {
      if (typeof resolver !== "function") {
        throw new TypeError("pi.registerToolRenderer: resolver must be a function");
      }
      __pi_tool_renderer_resolvers.push(resolver);
    },

    /** Effective settings (global + project merged), as a copy. */
    getSettings() {
      const trusted = globalThis._pi_project_trusted !== false;
      const manager = SettingsManager.create(globalThis._pi_cwd, undefined, {
        projectTrusted: trusted,
      });
      return __pi_sdk_settings_clone(manager.settings);
    },

    registerMcpServer(name, config) {
      const extensionPath = __pi_current_extension_path();
      const validated = __pi_validate_mcp_server(name, config, extensionPath);
      const owner = mcpServers.get(name);
      if (owner !== undefined && owner.extensionPath !== extensionPath) {
        throw new Error('MCP server "' + name + '" is already registered by extension "' + owner.extensionPath + '"');
      }
      // Names that differ only in `-` and `_` would share a namespace.
      const clash = Array.from(mcpServers.keys()).find(
        (other) => other !== name && __pi_mcp_namespace(other) === __pi_mcp_namespace(name),
      );
      if (clash !== undefined) {
        throw new Error('MCP server "' + name + '" conflicts with registered server "' + clash + '"');
      }
      mcpServers.set(name, { name: name, config: validated, extensionPath: extensionPath });
      bumpMcpVersion();
    },

    unregisterMcpServer(name) {
      // Only the registering extension may remove a server (`McpServerRegistry.unregister`).
      const existing = mcpServers.get(String(name));
      if (existing !== undefined && existing.extensionPath === __pi_current_extension_path()) {
        mcpServers.delete(String(name));
        bumpMcpVersion();
      }
    },

    getMcpServers() {
      return Array.from(mcpServers.values()).map((server) => ({
        name: server.name,
        config: JSON.parse(JSON.stringify(server.config)),
        extensionPath: server.extensionPath,
      }));
    },

    registerVirtualModel(model) {
      if (model === null || typeof model !== "object") {
        throw new TypeError("pi.registerVirtualModel: model must be an object");
      }
      if (typeof model.provider !== "string" || typeof model.id !== "string" || !model.provider || !model.id) {
        throw new TypeError("pi.registerVirtualModel: model.provider and model.id are required");
      }
      if (typeof model.name !== "string" || !model.name) {
        throw new TypeError("pi.registerVirtualModel: model.name must be a non-empty string");
      }
      if (typeof model.route !== "function") {
        throw new TypeError("pi.registerVirtualModel: model.route must be a function");
      }
      if (model.thinkingLevels !== undefined) {
        const valid = Array.isArray(model.thinkingLevels) && model.thinkingLevels.every((level) => __PI_THINKING_LEVELS.indexOf(level) !== -1);
        if (!valid) {
          throw new TypeError("pi.registerVirtualModel: model.thinkingLevels must list thinking levels (" + __PI_THINKING_LEVELS.join(", ") + ")");
        }
      }
      if (model.input !== undefined) {
        const valid = Array.isArray(model.input) && model.input.every((kind) => kind === "text" || kind === "image");
        if (!valid) {
          throw new TypeError('pi.registerVirtualModel: model.input must list "text" and/or "image"');
        }
      }
      // Registering the same provider and id again replaces the model.
      virtualModels.set(virtualKey(model.provider, model.id), {
        model: model,
        extensionPath: __pi_current_extension_path(),
      });
      bumpVirtualVersion();
    },

    unregisterVirtualModel(provider, id) {
      if (virtualModels.delete(virtualKey(provider, id))) bumpVirtualVersion();
    },
  };
  for (const name of Object.keys(additions)) target[name] = additions[name];

  /** Host readers. The route / renderer functions stay in the shim. */
  globalThis.__pi_registered_mcp_servers = function () {
    return JSON.stringify(additions.getMcpServers());
  };
  globalThis.__pi_registered_virtual_models = function () {
    return JSON.stringify(
      Array.from(virtualModels.values()).map(({ model, extensionPath }) => {
        const out = {
          provider: model.provider,
          id: model.id,
          name: model.name,
          extensionPath: extensionPath,
        };
        if (model.thinkingLevels !== undefined) out.thinkingLevels = Array.from(model.thinkingLevels);
        if (typeof model.contextWindow === "number") out.contextWindow = model.contextWindow;
        if (typeof model.maxTokens === "number") out.maxTokens = model.maxTokens;
        if (model.input !== undefined) out.input = Array.from(model.input);
        return out;
      }),
    );
  };
  globalThis.__pi_registered_tool_renderer_count = function () {
    return __pi_tool_renderer_resolvers.length;
  };

  /**
   * Host -> JS: run the router of `provider/id` for one request
   * (`ExtensionVirtualModel.route(request, ctx)`).
   *
   * Resolves to `{"ok":true,"route":{model,thinkingLevel,state?}}` or
   * `{"ok":false,"error":"..."}`; never rejects, so the host owns the error
   * shape. The context is created per request, like upstream's
   * `runtime.createContext()`.
   */
  globalThis.__pi_virtual_model_route = async function (provider, id, requestJson) {
    const entry = virtualModels.get(virtualKey(provider, id));
    if (!entry) {
      return JSON.stringify({ ok: false, error: "Virtual model " + provider + "/" + id + " is not registered" });
    }
    let request;
    try {
      request = typeof requestJson === "string" ? JSON.parse(requestJson) : requestJson;
    } catch (error) {
      return JSON.stringify({ ok: false, error: "malformed route request: " + String(error && error.message ? error.message : error) });
    }
    let toolCtx = { mode: "print", hasUI: false, cwd: "" };
    try {
      if (typeof globalThis._pi_tool_ctx === "string") toolCtx = JSON.parse(globalThis._pi_tool_ctx);
    } catch (_error) {
      // Keep the non-interactive default.
    }
    try {
      const route = await entry.model.route(request, buildCtx(toolCtx));
      if (!route || typeof route !== "object" || !route.model || typeof route.model !== "object") {
        return JSON.stringify({ ok: false, error: "Virtual model " + provider + "/" + id + " returned no route model" });
      }
      return JSON.stringify({ ok: true, route: route });
    } catch (error) {
      return JSON.stringify({ ok: false, error: String(error && error.message ? error.message : error) });
    }
  };
}
