// @ts-check
//
// pi extension shim — loaded once into the embedded QuickJS context.
//
// Shape mirrors `ExtensionAPI` in
// `packages/coding-agent/src/core/extensions/types.ts`. Each method that
// would talk back to the host calls a host import (set as a global
// function). Event handlers are stored locally; the host invokes
// `_pi_dispatch(eventJson)` to fan out events.
//
// Host imports (set on the JS global by `JsExtensionHost::new`):
//   - `host_register_tool(json)`         — register a tool definition
//   - `host_register_command(json)`      — register a slash command
//   - `host_append_entry(type, dataJson)`— append a custom session entry
//   - `host_send_message(json)`          — enqueue a custom message
//   - `host_send_user_message(json)`     — enqueue a user message
//   - `host_set_session_name(name)`      — set the session display name
//   - `host_ui_notify(message, level)`   — fire-and-forget notification
//   - `host_ui_confirm(title, body)`     — return Promise<bool>
//   - `host_ui_input(title, placeholder)`— return Promise<string|null>
//   - `host_ui_select(title, optionsJson)`— return Promise<string|null>
//   - `host_ui_region(op, payloadJson)`  — the single synchronous bridge
//     behind `ctx.ui.setWidget` / `setHeader` / `setFooter` /
//     `setEditorComponent` / `custom`. Returns a JSON envelope
//     (`{ok:true}` / `{ok:true,session}` / `{ok:false,error}`).
//     Components are registered here under numeric ids; the host calls
//     back into `__pi_ui_render_component` / `__pi_ui_component_input` /
//     `__pi_ui_component_invalidate` / `__pi_ui_dispose_component`.
//   - `host_log(level, message)`         — surface a log line
//   - `host_child_read(handle, stream)` — return Promise<{data,done}> for a
//     `node:child_process` pipe (see `child_process.spawn`)
//   - `host_child_wait(handle)`          — return Promise<{code,signal,…}>
//   - `host_pi_ai_stream_start(requestJson)` — start one built-in pi-ai
//     provider stream; return Promise<{ok,id}> / Promise<{ok:false,error}>
//   - `host_pi_ai_stream_next(id)`       — return the next provider event as
//     Promise<{ok,done,event}>
//   - `host_pi_ai_stream_cancel(id)`     — abort and release that stream
//   - `host_tui_visible_width(text)`    — terminal columns of `text`
//   - `host_tui_strip_sequences(text)` — drop ANSI/OSC/APC escapes
//   - `host_tui_truncate(text, max, ellipsis, pad)` — cut to `max` columns
//   - `host_tui_wrap(text, width)`     — wrap to `width` columns, as JSON
//     The four `host_tui_*` imports are the `@earendil-works/pi-tui`
//     text surface; the rules are in `src/tui/text.rs`.
//
// Conditional, present only when the embedder injected an
// `SdkToolkit` (`crates/pi-extensions/src/sdk_toolkit.rs`). An SDK export
// backed by one of these throws `ERR_PI_SDK_UNIMPLEMENTED` when it is
// missing, which is why they are not listed here as always-available:
//   - `host_sdk_slice_by_column(line, startCol, length, strict)`
//   - `host_sdk_get_language_from_path(path)`      — JSON string or null
//   - `host_sdk_highlight_code(code, lang, slot)` — ANSI, `\n`-joined
//   - `host_sdk_render_diff(diff)`                 — ANSI, `\n`-joined
//   - `host_sdk_copy_to_clipboard(text)`           — Promise<boolean>, the
//     only async one: it shells out to a platform clipboard tool
////
// Internal entry points exposed on `globalThis._pi_host`:
//   - `_pi_dispatch(eventJson)`   — deliver an `ExtensionEvent` payload
//     to subscribed handlers; returns a JSON string with the dispatch
//     summary so the host can inspect what ran.
//   - `_pi_registered_tools()`    — list tool names registered so far.
//   - `_pi_registered_tool_prompts()` — list each tool's `promptSnippet`
//     / `promptGuidelines` contribution for the system prompt.
//   - `_pi_registered_commands()` — list slash commands registered so far.
//   - `_pi_execute_command(name, args, ctxJson)` — run a command handler.
//   - `_pi_provider_stream_simple(name, modelJson, contextJson,
//     optionsJson)` — run a provider's registered `streamSimple` handler and
//     collect its events; resolves to `{ ok, events }` / `{ ok:false, error }`.
//   - `_pi_known_event_names()`   — list event names with at least one
//     subscriber.
//   - `_pi_load_extension(source, path)` — evaluate an extension source
//     and call its default export with `pi`. Two module formats are
//     accepted, mirroring what upstream `jiti.import` handles:
//       * CommonJS-style `module.exports = function (pi) { ... }`
//         (the shape the upstream TS source compiles to), and
//       * ESM `import { ... } from "node:path"` + `export default
//         function (pi) { ... }` (the upstream source form). `path` is
//         the extension's file path; it backs `import.meta.url` and is
//         used for readable error messages.
//   - `host_node_call(op, argsJson)` — the single bridge behind the
//     `node:*` virtual modules (fs / os / buffer / crypto / process /
//     child_process).
//     Returns a JSON envelope, never throws; see the `node:*` section
//     near the bottom of this file.
//   - `host_exec_cancel(id)`           — cancel a running `pi.exec`; see
//     `pi.exec` below and the `AbortController` polyfill.

/**
 * The error shape Node's abort surface rejects/throws with: a `DOMException`
 * when the engine has one, else an `Error` carrying the same `name` and the
 * numeric `code` callers (and Node's own `DOMException.ABORT_ERR` alias) use.
 */
function makeDomError(name, message, code) {
  if (typeof DOMException === "function") {
    return new DOMException(message, name);
  }
  const error = new Error(message);
  error.name = name;
  error.code = code;
  return error;
}

/** The `AbortError` a bare `controller.abort()` rejects/throws with. */
function makeAbortError(message) {
  return makeDomError("AbortError", message || "This operation was aborted", 20);
}

/** A `TypeError` carrying the `code` Node's `internal/errors` attaches. */
function __pi_node_error(message, code) {
  const error = new TypeError(message);
  error.code = code;
  return error;
}

/** `ERR_MISSING_ARGS` for `new Event()` / `new CustomEvent()` / `new MessageEvent()`. */
function __pi_missing_type() {
  return __pi_node_error('The "type" argument must be specified', "ERR_MISSING_ARGS");
}

/** `ERR_MISSING_ARGS` for the two-argument `EventTarget` methods. */
function __pi_missing_type_and_listener() {
  return __pi_node_error(
    'The "type" and "listener" arguments must be specified',
    "ERR_MISSING_ARGS",
  );
}

/** `ERR_MISSING_ARGS` for `dispatchEvent()`. */
function __pi_missing_event() {
  return __pi_node_error('The "event" argument must be specified', "ERR_MISSING_ARGS");
}

/** `ERR_INVALID_ARG_TYPE`, `... is not an instance of ...`. */
function __pi_invalid_arg_type(name, expected, value) {
  let rendered;
  if (value === null) rendered = "null";
  else if (typeof value === "object") rendered = "an instance of " + (value.constructor && value.constructor.name ? value.constructor.name : "Object");
  else rendered = "type " + typeof value + " (" + String(value) + ")";
  return __pi_node_error(
    'The "' + name + '" argument must be an instance of ' + expected + ". Received " + rendered,
    "ERR_INVALID_ARG_TYPE",
  );
}

/** `ERR_INVALID_ARG_TYPE` for a dictionary member that must be an object. */
function __pi_invalid_options(value) {
  return __pi_node_error(
    'The "options" argument must be of type object. Received type ' + typeof value,
    "ERR_INVALID_ARG_TYPE",
  );
}

/** `ERR_INVALID_THIS`, the brand-check failure `Node` raises from every accessor. */
function __pi_invalid_this(expected) {
  return __pi_node_error('Value of "this" must be of type ' + expected, "ERR_INVALID_THIS");
}

/**
 * `ERR_EVENT_RECURSION`, raised by a dispatch that re-enters its own event.
 * A plain `Error`, not a `TypeError` — node's `ERR_EVENT_RECURSION` is one of
 * the handful of `internal/errors` codes that are not `TypeError`s, and
 * `dispatchDuringDispatch` records the name an extension catches.
 */
function __pi_event_recursion(type) {
  const error = new Error('The event "' + type + '" is already being dispatched');
  error.code = "ERR_EVENT_RECURSION";
  return error;
}

/**
 * `performance.now()` when the host has one, else wall-clock milliseconds.
 * Node's `Event` timestamps come from `internal/perf/utils`'s `now()`, which
 * is `performance.now()`; the fallback only exists because `performance`
 * arrives with a later batch of Web globals.
 */
function __pi_now() {
  if (typeof globalThis.performance !== "undefined" && typeof globalThis.performance.now === "function") {
    return globalThis.performance.now();
  }
  return Date.now();
}

// ---------------------------------------------------------------------------
// `Event` / `EventTarget` / `CustomEvent` / `MessageEvent`
//
// QuickJS ships none of the four, and the installed npm corpus reads them as
// ambient Web-platform globals: 640 `addEventListener`, 359
// `removeEventListener`, 123 `dispatchEvent`, 42 `new Event(`, 21
// `extends EventTarget` and 8 `new CustomEvent(`. `eventsource` declares
// `class ErrorEvent extends Event`, `undici` declares `class WebSocket extends
// EventTarget` and `class FileReader extends EventTarget`, and `linkedom` /
// `@mixmark-io/domino` build whole DOM trees on top of the dispatch path.
//
// The algorithm is node's own (`internal/event_target`, node v24.16.0), down
// to the parts that look like implementation detail but are observable:
//
//  * `Event.prototype.type` throws `ERR_INVALID_THIS` for a receiver that
//    lacks the `Symbol(type)` own property. That is why an inherited read on a
//    `CustomEvent` works while `Event.prototype.type.call(new CustomEvent(..))`
//    does not: the brand *is* the symbol, exactly as node defines it.
//  * listeners are a per-type linked list, not a `Set`: `once` removes before
//    it calls, a listener that removes itself does not disturb the walk, and a
//    listener added during dispatch never joins that dispatch.
//  * `capture` is part of listener identity, and `removeEventListener(type,
//    fn, true)` is *not* the capture variant: node reads
//    `options?.capture === true`, and `true.capture` is `undefined`.
//  * a listener that throws is isolated. Node rethrows it from
//    `process.nextTick`; this host has no process-level sink for that, so the
//    error is dropped and dispatch continues. `dispatchEvent` returns
//    `!defaultPrevented`.
//  * re-entering `dispatchEvent` with an event that is mid-dispatch throws
//    `ERR_EVENT_RECURSION`.
//  * `passive` listeners still run after `stopImmediatePropagation`, which is
//    node's `iterationCondition` (`handler.passive || event[kStop] !== true`).
//
// `AbortSignal` is then `class AbortSignal extends EventTarget`, which is what
// makes `AbortSignal.abort() instanceof EventTarget` true — node's answer, and
// one an extension observes: `eventsource` and `undici` both branch on it.
// ---------------------------------------------------------------------------

// Own symbols mirror node's: the `type` one is the brand `isEvent` duck-types
// on, and the rest are the per-event slots node writes from its constructor.
const __pi_kType = Symbol("type");
const __pi_kTarget = Symbol("kTarget");
const __pi_kIsBeingDispatched = Symbol("kIsBeingDispatched");
const __pi_kInPassiveListener = Symbol("kInPassiveListener");
const __pi_kStop = Symbol("kStop");
const __pi_kDetail = Symbol("detail");
const __pi_kIsEventTarget = Symbol("kIsEventTarget");

/** `Event` state that is not observable through the symbol slots. */
const __pi_event_slots = new WeakMap();
/** `EventTarget` state: the per-type listener lists and the named handlers. */
const __pi_target_slots = new WeakMap();
/** `MessageEvent` state (node keeps it in a private field). */
const __pi_message_slots = new WeakMap();
/** Events created with an `isTrusted` flag; nothing in this host does. */
const __pi_trusted_events = new WeakSet();

/**
 * node's `isEvent`: a duck check on the `type` symbol, not `instanceof`, so a
 * subclass (and even a hand-built object that happens to carry the symbol)
 * passes while a plain `{}` does not.
 */
function __pi_is_event(value) {
  return typeof (value == null ? undefined : value[__pi_kType]) === "string";
}

/** node's `isEventTarget`, which reads the constructor's well-known symbol. */
function __pi_is_event_target(value) {
  if (value == null) return false;
  const ctor = value.constructor;
  return ctor == null ? false : ctor[__pi_kIsEventTarget] === true;
}

/**
 * node's `validateEventListener`. `null` / `undefined` are *silently ignored*
 * (node emits `AddEventListenerArgumentTypeWarning`; the host has no warning
 * sink, so the warning is the only thing dropped), a plain object is accepted
 * lazily so `{handleEvent}` can be resolved at dispatch time, and everything
 * else throws.
 */
function __pi_validate_listener(listener) {
  if (typeof listener === "function") return true;
  if (listener != null && typeof listener.handleEvent === "function") return true;
  if (listener == null) return false;
  if (typeof listener === "object") return true;
  throw __pi_invalid_arg_type("listener", "EventListener", listener);
}

/** One entry in a per-type listener list. */
class __pi_event_listener {
  constructor(previous, listener, once, capture, passive) {
    this.next = undefined;
    if (previous !== undefined) previous.next = this;
    this.previous = previous;
    this.listener = listener;
    this.once = once;
    this.capture = capture;
    this.passive = passive;
    this.removed = false;
  }

  same(listener, capture) {
    return this.listener === listener && this.capture === capture;
  }

  remove() {
    if (this.previous !== undefined) this.previous.next = this.next;
    if (this.next !== undefined) this.next.previous = this.previous;
    this.removed = true;
  }
}

/** An `Event`, node-shaped. */
class Event {
  constructor(type, options = undefined) {
    if (arguments.length === 0) throw __pi_missing_type();
    if (options != null && typeof options !== "object") throw __pi_invalid_options(options);
    __pi_event_slots.set(this, {
      bubbles: !!(options && options.bubbles),
      cancelable: !!(options && options.cancelable),
      composed: !!(options && options.composed),
      defaultPrevented: false,
      propagationStopped: false,
      timeStamp: __pi_now(),
    });
    this[__pi_kType] = `${type}`;
    this[__pi_kTarget] = null;
    this[__pi_kIsBeingDispatched] = false;
    this[__pi_kInPassiveListener] = false;
  }

  initEvent(type, bubbles = false, cancelable = false) {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    if (arguments.length === 0) throw __pi_missing_type();
    if (this[__pi_kIsBeingDispatched]) return;
    __pi_event_slots.get(this).bubbles = !!bubbles;
    __pi_event_slots.get(this).cancelable = !!cancelable;
    this[__pi_kType] = `${type}`;
  }

  stopImmediatePropagation() {
    this.stopPropagation();
    this[__pi_kStop] = true;
  }

  preventDefault() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    const slots = __pi_event_slots.get(this);
    if (!slots.cancelable || this[__pi_kInPassiveListener]) return;
    slots.defaultPrevented = true;
  }

  composedPath() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    return this[__pi_kIsBeingDispatched] ? [this[__pi_kTarget]] : [];
  }

  get target() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    return this[__pi_kTarget];
  }

  get currentTarget() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    return this[__pi_kIsBeingDispatched] ? this[__pi_kTarget] : null;
  }

  get srcElement() {
    return this.target;
  }

  get type() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    return this[__pi_kType];
  }

  get cancelable() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    return __pi_event_slots.get(this).cancelable;
  }

  get defaultPrevented() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    const slots = __pi_event_slots.get(this);
    return slots.cancelable && slots.defaultPrevented;
  }

  get timeStamp() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    return __pi_event_slots.get(this).timeStamp;
  }

  get returnValue() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    const slots = __pi_event_slots.get(this);
    return !slots.cancelable || !slots.defaultPrevented;
  }

  set returnValue(value) {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    if (!value) {
      const slots = __pi_event_slots.get(this);
      if (!slots.cancelable || this[__pi_kInPassiveListener]) return;
      slots.defaultPrevented = true;
    }
  }

  get bubbles() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    return __pi_event_slots.get(this).bubbles;
  }

  get composed() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    return __pi_event_slots.get(this).composed;
  }

  get eventPhase() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    return this[__pi_kIsBeingDispatched] ? Event.AT_TARGET : Event.NONE;
  }

  get cancelBubble() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    return __pi_event_slots.get(this).propagationStopped;
  }

  set cancelBubble(value) {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    if (value) __pi_event_slots.get(this).propagationStopped = true;
  }

  stopPropagation() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    __pi_event_slots.get(this).propagationStopped = true;
  }
}

Object.defineProperty(Event.prototype, Symbol.toStringTag, {
  value: "Event",
  writable: false,
  enumerable: false,
  configurable: true,
});

// Methods then accessors, in node's own order, and all of them enumerable —
// node runs `ObjectDefineProperties(Event.prototype, {...})` with
// `kEnumerableProperty`, and `Object.getOwnPropertyNames` order is the
// declaration order below. `isTrusted` is the one non-configurable member.
for (const __pi_key of [
  "initEvent",
  "stopImmediatePropagation",
  "preventDefault",
  "target",
  "currentTarget",
  "srcElement",
  "type",
  "cancelable",
  "defaultPrevented",
  "timeStamp",
  "composedPath",
  "returnValue",
  "bubbles",
  "composed",
  "eventPhase",
  "cancelBubble",
  "stopPropagation",
]) {
  const __pi_descriptor = Object.getOwnPropertyDescriptor(Event.prototype, __pi_key);
  __pi_descriptor.enumerable = true;
  Object.defineProperty(Event.prototype, __pi_key, __pi_descriptor);
}
Object.defineProperty(Event.prototype, "isTrusted", {
  get: function isTrusted() {
    if (!__pi_is_event(this)) throw __pi_invalid_this("Event");
    return __pi_trusted_events.has(this);
  },
  enumerable: true,
  configurable: false,
});

for (const [__pi_name, __pi_phase] of [
  ["NONE", 0],
  ["CAPTURING_PHASE", 1],
  ["AT_TARGET", 2],
  ["BUBBLING_PHASE", 3],
]) {
  Object.defineProperty(Event, __pi_name, {
    value: __pi_phase,
    writable: false,
    enumerable: true,
    configurable: false,
  });
}

/**
 * node's `isCustomEvent`: the detail symbol has to be *present*, so
 * `CustomEvent.prototype.detail.call(somePlainEvent)` throws while
 * `new CustomEvent("x").detail` is `null`.
 */
function __pi_is_custom_event(value) {
  return __pi_is_event(value) && value[__pi_kDetail] !== undefined;
}

/** A `CustomEvent`: an `Event` whose `detail` is `options.detail ?? null`. */
class CustomEvent extends Event {
  constructor(type, options = {}) {
    if (arguments.length === 0) throw __pi_missing_type();
    super(type, options);
    this[__pi_kDetail] = (options && options.detail !== undefined) ? options.detail : null;
  }

  get detail() {
    if (!__pi_is_custom_event(this)) throw __pi_invalid_this("CustomEvent");
    return this[__pi_kDetail];
  }
}

Object.defineProperty(CustomEvent.prototype, Symbol.toStringTag, {
  value: "CustomEvent",
  writable: false,
  enumerable: false,
  configurable: true,
});
{
  const __pi_descriptor = Object.getOwnPropertyDescriptor(CustomEvent.prototype, "detail");
  __pi_descriptor.enumerable = true;
  Object.defineProperty(CustomEvent.prototype, "detail", __pi_descriptor);
}

/** The `MessageEvent` state, or a brand-check failure. */
function __pi_message_init(self) {
  const slots = __pi_message_slots.get(self);
  if (slots === undefined) throw __pi_invalid_this("MessageEvent");
  return slots;
}

/** A `MessageEvent`: an `Event` with five extra dictionary members. */
class MessageEvent extends Event {
  constructor(type, eventInitDict = {}) {
    if (arguments.length === 0) throw __pi_missing_type();
    if (eventInitDict != null && typeof eventInitDict !== "object") {
      throw __pi_invalid_options(eventInitDict);
    }
    super(type, eventInitDict);
    const init = eventInitDict == null ? {} : eventInitDict;
    __pi_message_slots.set(this, {
      data: init.data === undefined ? null : init.data,
      origin: init.origin === undefined ? "" : String(init.origin),
      lastEventId: init.lastEventId === undefined ? "" : String(init.lastEventId),
      source: init.source === undefined ? null : init.source,
      ports: Array.isArray(init.ports) ? init.ports : [],
    });
  }

  get data() {
    return __pi_message_init(this).data;
  }

  get origin() {
    return __pi_message_init(this).origin;
  }

  get lastEventId() {
    return __pi_message_init(this).lastEventId;
  }

  get source() {
    return __pi_message_init(this).source;
  }

  get ports() {
    const ports = __pi_message_init(this).ports;
    if (!Object.isFrozen(ports)) Object.freeze(ports);
    return ports;
  }

  /** Node returns a *new* `MessageEvent` rather than mutating this one. */
  initMessageEvent(
    type,
    bubbles = false,
    cancelable = false,
    data = null,
    origin = "",
    lastEventId = "",
    source = null,
    ports = [],
  ) {
    if (arguments.length === 0) throw __pi_missing_type();
    return new MessageEvent(type, {
      bubbles,
      cancelable,
      data,
      origin,
      lastEventId,
      source,
      ports,
    });
  }
}

Object.defineProperty(MessageEvent.prototype, Symbol.toStringTag, {
  value: "MessageEvent",
  writable: false,
  enumerable: false,
  configurable: true,
});
for (const __pi_key of ["data", "origin", "lastEventId", "source", "ports", "initMessageEvent"]) {
  const __pi_descriptor = Object.getOwnPropertyDescriptor(MessageEvent.prototype, __pi_key);
  __pi_descriptor.enumerable = true;
  Object.defineProperty(MessageEvent.prototype, __pi_key, __pi_descriptor);
}

/** An `EventTarget`, node-shaped (`internal/event_target`). */
class EventTarget {
  constructor() {
    __pi_target_slots.set(this, { events: new Map(), handlers: new Map() });
  }

  addEventListener(type, listener, options = undefined) {
    if (!__pi_is_event_target(this)) throw __pi_invalid_this("EventTarget");
    if (arguments.length < 2) throw __pi_missing_type_and_listener();

    let once = false;
    let capture = false;
    let passive = false;
    if (options !== undefined) {
      let validated = options;
      if (typeof validated === "boolean") validated = { capture: validated };
      else if (validated === null) validated = {};
      else if (typeof validated !== "object") throw __pi_invalid_options(validated);

      once = Boolean(validated.once);
      capture = Boolean(validated.capture);
      passive = Boolean(validated.passive);

      // Getters are hit before the listener check, which is what the spec
      // requires and what `{get signal() { throw }}` relies on.
      const signal = validated.signal;
      if (signal !== undefined && signal !== null) {
        if (!__pi_abort_slots.has(signal)) {
          throw __pi_invalid_arg_type("options.signal", "AbortSignal", signal);
        }
        if (signal.aborted) return;
        signal.addEventListener(
          "abort",
          () => {
            this.removeEventListener(type, listener, validated);
          },
          { once: true },
        );
      }
    }

    if (!__pi_validate_listener(listener)) return;

    const name = String(type);
    const events = __pi_target_slots.get(this).events;
    const root = events.get(name);
    if (root === undefined) {
      // The root is the head sentinel: node passes it as the new listener's
      // `previous`, which is what links the first handler into the list.
      const created = { size: 1, next: undefined };
      new __pi_event_listener(created, listener, once, capture, passive);
      events.set(name, created);
      return;
    }

    let handler = root.next;
    let previous = root;
    while (handler !== undefined && !handler.same(listener, capture)) {
      previous = handler;
      handler = handler.next;
    }
    if (handler !== undefined) return; // duplicate, ignored

    new __pi_event_listener(previous, listener, once, capture, passive);
    root.size += 1;
  }

  removeEventListener(type, listener, options = undefined) {
    if (!__pi_is_event_target(this)) throw __pi_invalid_this("EventTarget");
    if (arguments.length < 2) throw __pi_missing_type_and_listener();
    if (!__pi_validate_listener(listener)) return;

    const name = String(type);
    // `options?.capture === true`, deliberately: a boolean `true` here is not
    // the capture variant (see the header).
    const capture = options != null && options.capture === true;

    const events = __pi_target_slots.get(this).events;
    const root = events.get(name);
    if (root === undefined || root.next === undefined) return;

    let handler = root.next;
    while (handler !== undefined) {
      if (handler.same(listener, capture)) {
        handler.remove();
        root.size -= 1;
        if (root.size === 0) events.delete(name);
        break;
      }
      handler = handler.next;
    }
  }

  dispatchEvent(event) {
    if (!__pi_is_event_target(this)) throw __pi_invalid_this("EventTarget");
    if (arguments.length < 1) throw __pi_missing_event();
    if (!(event instanceof Event)) {
      throw __pi_invalid_arg_type("event", "Event", event);
    }
    if (event[__pi_kIsBeingDispatched]) throw __pi_event_recursion(event.type);

    const name = event.type;
    event[__pi_kTarget] = this;
    event[__pi_kIsBeingDispatched] = true;

    const events = __pi_target_slots.get(this).events;
    const root = events.get(name);
    if (root !== undefined && root.next !== undefined) {
      let handler = root.next;
      let next;
      while (handler !== undefined) {
        // Cache the successor first: a listener may remove itself, or an
        // `once` listener is removed before it runs.
        next = handler.next;
        if (handler.removed || (event[__pi_kStop] === true && !handler.passive)) {
          handler = next;
          continue;
        }
        if (handler.once) {
          handler.remove();
          root.size -= 1;
        }
        try {
          if (handler.passive) event[__pi_kInPassiveListener] = true;
          let result;
          if (typeof handler.listener === "function") {
            result = handler.listener.call(this, event);
          } else {
            const handleEvent = handler.listener.handleEvent;
            if (typeof handleEvent === "function") {
              result = handleEvent.call(handler.listener, event);
            }
          }
          // A listener that returns a rejected promise is node's other
          // uncaught-exception path; with no process sink, swallow it.
          if (result != null && typeof result.then === "function") {
            result.then(undefined, () => {});
          }
        } catch (_error) {
          // DOM dispatchEvent isolates listener errors; node rethrows them
          // from `process.nextTick`, which this host has no equivalent of.
        } finally {
          if (handler.passive) event[__pi_kInPassiveListener] = false;
        }
        handler = next;
      }
      if (root.size === 0) events.delete(name);
    }

    event[__pi_kIsBeingDispatched] = false;
    return event.defaultPrevented !== true;
  }
}

// The well-known symbol `isEventTarget` reads off the constructor. It is set
// here rather than as a class field so the prelude stays on the erasable
// subset QuickJS parses without a helper.
Object.defineProperty(EventTarget, __pi_kIsEventTarget, {
  value: true,
  writable: false,
  enumerable: false,
  configurable: false,
});

Object.defineProperty(EventTarget.prototype, Symbol.toStringTag, {
  value: "EventTarget",
  writable: false,
  enumerable: false,
  configurable: true,
});
for (const __pi_key of ["addEventListener", "removeEventListener", "dispatchEvent"]) {
  const __pi_descriptor = Object.getOwnPropertyDescriptor(EventTarget.prototype, __pi_key);
  __pi_descriptor.enumerable = true;
  Object.defineProperty(EventTarget.prototype, __pi_key, __pi_descriptor);
}

/**
 * node's `defineEventHandler`: `onabort` and friends are accessors that
 * register one wrapper listener on first assignment, then enable and disable
 * it in place. That is why Node does not clear `signal.onabort` after the
 * abort event fires, and the fixture pins that.
 */
function __pi_define_event_handler(prototype, name) {
  function get() {
    const slots = __pi_target_slots.get(this);
    if (slots === undefined) throw __pi_invalid_this("EventTarget");
    const wrapped = slots.handlers.get(name);
    if (wrapped === undefined || typeof wrapped.handler !== "function") return null;
    return wrapped.handler;
  }

  function set(value) {
    const slots = __pi_target_slots.get(this);
    if (slots === undefined) throw __pi_invalid_this("EventTarget");
    let wrapped = slots.handlers.get(name);
    if (wrapped === undefined) {
      wrapped = function (...args) {
        if (typeof wrapped.handler === "function") return wrapped.handler.apply(this, args);
        return undefined;
      };
      wrapped.handler = value;
      slots.handlers.set(name, wrapped);
      this.addEventListener(name, wrapped);
      return;
    }
    wrapped.handler = value;
  }

  Object.defineProperty(get, "name", { value: "get on" + name, configurable: true });
  Object.defineProperty(set, "name", { value: "set on" + name, configurable: true });
  Object.defineProperty(prototype, "on" + name, {
    get,
    set,
    enumerable: true,
    configurable: true,
  });
}

// ---------------------------------------------------------------------------
// `AbortController` / `AbortSignal`, now on top of `EventTarget`
//
// The shim used to own a hand-rolled `Set` of listeners with no `Event` object
// and no `dispatchEvent`; node's `AbortSignal` *is* an `EventTarget` and
// dispatches a real `abort` event, which is what
// `AbortSignal.abort() instanceof EventTarget`, `event instanceof Event`,
// `signal.addEventListener("abort", {once: true})` and the
// `addEventListener(type, listener, {signal})` option all rely on.
// ---------------------------------------------------------------------------

/** `AbortSignal` state; there are no own properties, as node has none. */
const __pi_abort_slots = new WeakMap();

class AbortSignalPolyfill extends EventTarget {
  constructor() {
    super();
    __pi_abort_slots.set(this, { aborted: false, reason: undefined });
  }

  get aborted() {
    const slots = __pi_abort_slots.get(this);
    if (slots === undefined) throw __pi_invalid_this("AbortSignal");
    return slots.aborted;
  }

  get reason() {
    const slots = __pi_abort_slots.get(this);
    if (slots === undefined) throw __pi_invalid_this("AbortSignal");
    return slots.reason;
  }

  throwIfAborted() {
    const slots = __pi_abort_slots.get(this);
    if (slots === undefined) throw __pi_invalid_this("AbortSignal");
    if (slots.aborted) throw slots.reason;
  }

  /** @internal Fire the signal. No-op when already aborted. */
  _fire(reason) {
    const slots = __pi_abort_slots.get(this);
    if (slots.aborted) return;
    // Aborted state is observable from inside a listener (`event.target`
    // is the signal and `signal.aborted` is already true), so it is set
    // before the dispatch, exactly as node's `abortSignal` does.
    slots.aborted = true;
    slots.reason = reason === undefined ? makeAbortError() : reason;
    this.dispatchEvent(new Event("abort"));
  }
}

__pi_define_event_handler(AbortSignalPolyfill.prototype, "abort");

// `onabort` and the two accessors are own members of the class prototype;
// node's are enumerable, and a caller that copies descriptors or walks the
// chain reads them there.
for (const __pi_key of ["aborted", "reason", "throwIfAborted", "onabort"]) {
  const __pi_descriptor = Object.getOwnPropertyDescriptor(
    AbortSignalPolyfill.prototype,
    __pi_key,
  );
  __pi_descriptor.enumerable = true;
  Object.defineProperty(AbortSignalPolyfill.prototype, __pi_key, __pi_descriptor);
}

AbortSignalPolyfill.abort = function abort(reason) {
  const signal = new AbortSignalPolyfill();
  signal._fire(reason);
  return signal;
};

AbortSignalPolyfill.any = function any(signals) {
  const combined = new AbortSignalPolyfill();
  for (const signal of signals == null ? [] : signals) {
    if (!signal) continue;
    if (signal.aborted) {
      combined._fire(signal.reason);
      break;
    }
    if (typeof signal.addEventListener === "function") {
      signal.addEventListener("abort", () => combined._fire(signal.reason));
    }
  }
  return combined;
};

class AbortControllerPolyfill {
  constructor() {
    this.signal = new AbortSignalPolyfill();
  }

  abort(reason) {
    this.signal._fire(reason);
  }
}

// Never shadow an engine-provided implementation (QuickJS has none today,
// but a future engine bump may add one).
if (typeof globalThis.Event === "undefined") {
  globalThis.Event = Event;
}
if (typeof globalThis.CustomEvent === "undefined") {
  globalThis.CustomEvent = CustomEvent;
}
if (typeof globalThis.MessageEvent === "undefined") {
  globalThis.MessageEvent = MessageEvent;
}
if (typeof globalThis.EventTarget === "undefined") {
  globalThis.EventTarget = EventTarget;
}
if (typeof globalThis.AbortSignal === "undefined") {
  globalThis.AbortSignal = AbortSignalPolyfill;
}
if (typeof globalThis.AbortController === "undefined") {
  globalThis.AbortController = AbortControllerPolyfill;
}

// Monotonic id handshake for `pi.exec` cancellation: the shim allocates,
// `host_exec` registers, `host_exec_cancel` addresses.
let __pi_next_exec_id = 1;

const _pi = {
  /** @type {Record<string, Array<(event: any, ctx: any) => any>>} */
  handlers: {},
  /** @type {Map<string, {name:string,label:string,description:string,parameters:any}>} */
  tools: new Map(),
  /** @type {Map<string, {name:string,description?:string}>} */
  commands: new Map(),
  /**
   * Providers registered with `pi.registerProvider`, keyed by provider id.
   * Holds the parts of a registration that cannot cross the host ABI:
   * `streamSimple` (and, once a login flow is wired, the `oauth` callbacks).
   * @type {Map<string, {name:string, streamSimple:Function|null, oauth:any}>}
   */
  providers: new Map(),
  loadedCount: 0,
  /**
   * CLI flags registered with `pi.registerFlag`, keyed by flag name.
   *
   * Upstream keeps these on the per-extension `Extension.flags` map and
   * reads the value back out of a session-wide `flagValues` map that the
   * CLI parser fills from unknown options
   * (`packages/coding-agent/src/core/extensions/loader.ts:321-341`).
   * The command-line values live in `cliFlagValues` (installed by the host
   * through `_pi_set_cli_flag_values`); `getFlag` combines the two.
   *
   * @type {Map<string, {name:string, type:"boolean"|"string", description:(string|undefined), default:(boolean|string|undefined)}>}
   */
  flags: new Map(),
  /**
   * Unknown `--flag[=value]` options from the command line: a string value,
   * or `true` for a bare flag (upstream `Args.unknownFlags`).
   *
   * @type {Map<string, boolean|string>}
   */
  cliFlagValues: new Map(),
  /**
   * Custom message renderers, keyed by `customType`.
   *
   * Upstream keeps these on the per-extension `Extension.messageRenderers`
   * map (`loader.ts:341`); the port keeps them in one shim-side map because
   * a `customType` is drawn from one shared registry, exactly like
   * `_pi.commands`. The renderer function itself never crosses into Rust —
   * the host calls `__pi_render_custom` to invoke it and gets a component id
   * back.
   *
   * @type {Map<string, (message: any, options: any, theme: any) => any>}
   */
  messageRenderers: new Map(),
  /**
   * Custom session-entry renderers, keyed by `customType`
   * (`loader.ts:351`). Same lifetime and same rendering bridge as
   * `messageRenderers`.
   *
   * @type {Map<string, (entry: any, options: any, theme: any) => any>}
   */
  entryRenderers: new Map(),
  /**
   * Extension keybindings, keyed by the normalized chord.
   *
   * Upstream keys `Extension.shortcuts` by `KeyId`
   * (`loader.ts:310-318`), which is the chord string
   * (`packages/coding-agent/src/core/keybindings.ts`). The port normalizes
   * through the same `parseKey` the TUI uses so `ctrl+shift+u` and
   * `ctrl+Shift+U` cannot occupy two slots for one binding.
   *
   * @type {Map<string, {shortcut:string, description?:string, handler:(ctx:any)=>any}>}
   */
  shortcuts: new Map(),
};

/**
 * Inter-extension event bus state, backing `pi.events`.
 *
 * Upstream keeps one `EventBus` per resource loader
 * (`createEventBus`, `packages/coding-agent/src/core/event-bus.ts`) and
 * hands that same instance to every extension, so two extensions loaded
 * into one session can talk to each other over a channel name neither
 * the host nor the agent knows about. Every extension in a session
 * shares this shim's one QuickJS context, so the map below is that
 * single instance.
 *
 * Divergence: `IsolatedJsExtensionHost` gives each extension its own
 * `AsyncContext` (and therefore its own copy of this shim), so the bus
 * is per-extension there. The default `JsExtensionHost` — the one the
 * `pi` binary wires up — is the shared-context case above.
 *
 * @type {Map<string, Set<(data: unknown) => unknown>>}
 */
const __pi_event_channels = new Map();

/**
 * Report an inter-extension handler failure the way upstream does.
 *
 * Upstream wraps each subscriber in a try/catch and logs with
 * `console.error`; a throwing handler must never break the emitter or
 * the other subscribers. The shim has no real `console`, so the line
 * goes through `host_log` when the host installed it.
 *
 * @param {string} channel
 * @param {unknown} error
 */
function __pi_event_handler_error(channel, error) {
  const message =
    "Event handler error (" +
    channel +
    "): " +
    String(error && error.message ? error.message : error);
  if (typeof globalThis.host_log === "function") {
    try {
      globalThis.host_log("error", message);
      return;
    } catch (_error) {
      // Fall through to console below.
    }
  }
  if (typeof console !== "undefined" && typeof console.error === "function") {
    console.error(message);
  }
}

/**
 * Normalise an extension `oauth` block (or a native provider's
 * `auth.oauth`) into the flag form the host ABI carries: functions stay in
 * the shim, the host only learns what the block can do.
 *
 * Upstream OAuth blocks are `{ name, isSubscription, usesCallbackServer,
 * login, refreshToken, getApiKey, modifyModels }` for provider configs and
 * `{ name, login, refresh, toAuth }` on the native `Provider` auth object;
 * both spellings are accepted.
 *
 * @returns {object|null}
 */
function normalizeOAuthBlock(oauth) {
  if (!oauth || typeof oauth !== "object") return null;
  return {
    name: typeof oauth.name === "string" ? oauth.name : "",
    isSubscription: oauth.isSubscription === true,
    usesCallbackServer: oauth.usesCallbackServer === true,
    hasLogin: typeof oauth.login === "function",
    hasRefreshToken:
      typeof oauth.refreshToken === "function" || typeof oauth.refresh === "function",
    hasGetApiKey:
      typeof oauth.getApiKey === "function" || typeof oauth.toAuth === "function",
    hasModifyModels: typeof oauth.modifyModels === "function",
  };
}

/**
 * Collect an `AssistantMessageEventStream` (or any async iterable, array or
 * promise of one) into a plain array of upstream-shaped events.
 */
async function collectProviderEvents(stream) {
  if (stream == null) return [];
  if (typeof stream.then === "function") return collectProviderEvents(await stream);
  if (Array.isArray(stream)) return stream;
  if (typeof stream[Symbol.asyncIterator] === "function") {
    const events = [];
    for await (const event of stream) events.push(event);
    return events;
  }
  if (typeof stream.collect === "function") {
    const collected = await stream.collect();
    return Array.isArray(collected) ? collected : [];
  }
  throw new TypeError(
    "streamSimple must return an AssistantMessageEventStream (async iterable)",
  );
}

/**
 * Throw for a `ctx` member this host has no answer for.
 *
 * Same contract as `__pi_sdk_gap_error` — `code` is
 * `ERR_PI_SDK_UNIMPLEMENTED` — with the shape an `ExtensionContext`
 * member needs rather than a module export's: there is no specifier to
 * name, so the message names the member and why it is absent.
 *
 * Only members with **no** real answer today use this. A member the host
 * can answer but currently hard-codes (`isIdle`, `getSystemPrompt`,
 * `shutdown`) keeps its constant: four of the 69
 * upstream examples call them, and throwing would break working
 * documented extensions to fix a lie the examples are not asking about.
 * Those get real answers instead — see the status table in
 * `docs/SDK_MODULES.md`.
 */
/**
 * The named error the session-level `pi.*` methods throw when the host has
 * no session to act on.
 *
 * Same `code` as the other gap errors (`ERR_PI_SDK_UNIMPLEMENTED`) and the
 * same specifier, so one `catch` in an extension can handle every "this
 * build cannot do that" answer from any layer.
 */
function __pi_session_unavailable(name, reason) {
  const error = new Error(
    "pi." + name + "() is not available in the pi extension host: " +
      (reason || "this host exposes no session state") +
      ". See docs/SDK_MODULES.md.",
  );
  error.code = "ERR_PI_SDK_UNIMPLEMENTED";
  error.specifier = "ExtensionAPI";
  error.exportName = name;
  return error;
}

function __pi_ctx_gap_error(name, reason) {
  const error = new Error(
    "ctx." + name + "() is not implemented by the pi extension host: " + reason + ". See docs/SDK_MODULES.md.",
  );
  error.code = "ERR_PI_SDK_UNIMPLEMENTED";
  error.specifier = "ExtensionContext";
  error.exportName = name;
  return error;
}


/**
 * Build `ctx.sessionManager` — upstream's `ReadonlySessionManager`
 * (`packages/coding-agent/src/core/session-manager.ts:190-206`).
 *
 * All fourteen methods answer from one published snapshot: the six
 * scalars from the top-level fields, the eight entry-tree methods from
 * the lists the host projected. Nothing is walked here.
 *
 * Why the host pre-computes the four lists rather than shipping one entry
 * array for the shim to walk:
 *
 *   buildContextEntries  resolves compaction, which is host policy, not
 *                         string manipulation. A shim copy would be a
 *                         second implementation of a rule that decides
 *                         what the model is shown.
 *   cost                  a `ctx` is built per tool call and per command,
 *                         and the snapshot is read once per `ctx`. An
 *                         extension that never touches `ctx.sessionManager`
 *                         should pay nothing, and it does — the walk
 *                         happened host-side, once per publish.
 *   one rule              orphans and parent cycles are handled by the
 *                         same `pi_session::build_tree` the `/tree`
 *                         overlay runs on.
 *
 * The four projections are read-only, but each getter hands back a fresh
 * array or object where upstream returns one, so an extension that sorts
 * or splices the result cannot corrupt the host's copy. Upstream returns
 * a shallow copy for the same reason.
 */
function makeSessionManager(info) {
  const read = (field) => () => {
    if (!info || typeof info[field] !== "string") return undefined;
    return info[field];
  };
  // Upstream returns `null` for a session with no header and `undefined`
  // for an entry that is not in the session. Both are load-bearing — an
  // extension branches on `if (entry)` — so neither collapses to `[]`,
  // which is what a fresh session's `getEntries()` really does return.
  const header = () => {
    if (!info || !info.header) return null;
    return Object.freeze({ ...info.header });
  };
  const entryById = (id) => {
    if (!info || !Array.isArray(info.entries)) return undefined;
    const found = info.entries.find((candidate) => candidate.id === id);
    return found ? Object.freeze({ ...found }) : undefined;
  };
  const list = (field) => () => {
    if (!info || !Array.isArray(info[field])) return [];
    return info[field].map((entry) => Object.freeze({ ...entry }));
  };
  return Object.freeze({
    getCwd: read("cwd"),
    getSessionDir: read("sessionDir"),
    getSessionId: read("sessionId"),
    getSessionFile: read("sessionFile"),
    getSessionName: read("sessionName"),
    getLeafId: read("leafId"),
    getHeader: header,
    getEntry: entryById,
    getEntries: list("entries"),
    // `getLeafEntry()` is upstream's "the entry `getLeafId()` names", and
    // on a session with no entries that is `undefined` — not the last of
    // an empty list, which would be the same `undefined` by accident
    // rather than by the rule.
    getLeafEntry() {
      const leafId = info && typeof info.leafId === "string" ? info.leafId : undefined;
      return leafId === undefined ? undefined : entryById(leafId);
    },
    // `getLabel(id)` reads the *label*, not the entry, so it answers from
    // the tree's per-node label rather than from the label-change entry:
    // an extension asking for a label wants the current one, and the
    // entry that produced it is bookkeeping.
    getLabel(id) {
      if (!info || !Array.isArray(info.tree)) return undefined;
      const seen = new Set();
      const stack = info.tree.slice();
      while (stack.length > 0) {
        const node = stack.pop();
        if (!node || seen.has(node.entry.id)) continue;
        seen.add(node.entry.id);
        if (node.entry.id === id) {
          return node.label === undefined ? undefined : node.label;
        }
        for (const child of node.children || []) stack.push(child);
      }
      return undefined;
    },
    getBranch: list("branch"),
    // `getTree()` hands back the projected nodes as-is. Unlike the flat
    // lists there is no per-call copy: the nodes are already frozen
    // copies made at publish time, and a deep copy of a whole session
    // tree on every call would be the most expensive thing in the shim.
    getTree() {
      if (!info || !Array.isArray(info.tree)) return [];
      return info.tree;
    },
    buildContextEntries: list("contextEntries"),
    // `buildSessionContext()` is upstream's "what actually gets sent to the
    // LLM": the compaction-aware context entries projected into messages.
    // Unlike `buildContextEntries`, the host does *not* pre-compute it, because
    // it is a pure fold over the two values already published (`entries` and
    // `leafId`) — pre-computing would ship a second copy of the message list
    // for a method most extensions never call. `pi-subagents` reads
    // `.messages` off it to decide whether the subagent tool was active.
    buildSessionContext() {
      const entries = info && Array.isArray(info.entries) ? info.entries : [];
      const leafId = info && typeof info.leafId === "string" ? info.leafId : undefined;
      return __pi_sdk_build_session_context(entries, leafId, undefined);
    },
    // `buildSessionProjection()` is the same fold with provenance: each
    // context entry keeps its source entry next to the messages it
    // contributes, and `context_edit` entries are applied.
    buildSessionProjection() {
      const entries = info && Array.isArray(info.entries) ? info.entries : [];
      const leafId = info && typeof info.leafId === "string" ? info.leafId : undefined;
      return __pi_sdk_build_session_projection(entries, leafId, undefined);
    },
  });
}

/** The extension-registered `images` / `classifiers` implementation for one api, if any. */
function registeredProviderApiImpl(provider, kind, api) {
  const entry = _pi.providers.get(String(provider));
  const table = entry && entry[kind];
  return table && table[api] ? table[api] : undefined;
}

/**
 * Run the `refreshModels(context)` handler of every registered provider that
 * has one (`ModelRegistry.refresh`, `ProviderConfig.refreshModels`).
 *
 * The returned list replaces the provider's extension-provided models: the
 * registration is re-sent to the host with the new `models`. `context` carries
 * what the shim can honour: `allowNetwork` (default true), `force`, an
 * always-present `signal`, `baseUrl`, and a `publish()` that runs `update`
 * and resolves true. `stored` is undefined and `credential` is absent: this
 * host keeps no per-provider models store for extension providers, so
 * `publish({ persist })` is accepted and not written anywhere. A handler that
 * throws is reported under its provider name in `errors`; the old model list
 * stays.
 */
async function __pi_run_provider_model_refreshes(options) {
  const opts = options && typeof options === "object" ? options : {};
  const only = Array.isArray(opts.providers) ? new Set(opts.providers.map(String)) : null;
  const signal =
    opts.signal && typeof opts.signal.aborted === "boolean"
      ? opts.signal
      : new AbortController().signal;
  const outcome = { aborted: false, errors: {} };
  for (const [name, entry] of Array.from(_pi.providers.entries())) {
    if (!entry || typeof entry.refreshModels !== "function") continue;
    if (only && !only.has(name)) continue;
    if (signal.aborted) {
      outcome.aborted = true;
      break;
    }
    const context = {
      allowNetwork: opts.allowNetwork !== false,
      force: opts.force === true,
      signal,
      ...(entry.payload && typeof entry.payload.baseUrl === "string"
        ? { baseUrl: entry.payload.baseUrl }
        : {}),
      publish: async (publication) => {
        if (publication && typeof publication.update === "function") publication.update();
        return true;
      },
    };
    try {
      const models = await entry.refreshModels(context);
      if (signal.aborted) {
        outcome.aborted = true;
        break;
      }
      if (Array.isArray(models) && typeof globalThis.host_register_provider === "function") {
        entry.payload = { ...entry.payload, models };
        globalThis.host_register_provider(JSON.stringify(entry.payload));
      }
    } catch (error) {
      outcome.errors[name] = error && error.message ? String(error.message) : String(error);
    }
  }
  return outcome;
}

/**
 * The JSON-safe part of a request-options object. Functions (`signal`, payload
 * and response hooks) cannot cross into the host, so only the plain fields in
 * `extra` plus the shared `apiKey` / `headers` / `timeoutMs` / `maxRetries` /
 * `maxRetryDelayMs` are kept.
 */
function __pi_registry_wire_options(options, extra) {
  const wire = {};
  if (options === null || typeof options !== "object") return wire;
  for (const key of ["apiKey", "headers", "timeoutMs", "maxRetries", "maxRetryDelayMs", ...extra]) {
    if (options[key] !== undefined && typeof options[key] !== "function") wire[key] = options[key];
  }
  return wire;
}

/**
 * `ctx.modelRegistry` — upstream's synchronous `ModelRegistry` facade
 * (`packages/coding-agent/src/core/model-registry.ts`), backed by the host's
 * `host_model_registry` / `host_model_registry_call` imports.
 *
 * The data half is ported: `getAll` / `getAvailable` / `find` /
 * `hasConfiguredAuth` / `getApiKeyAndHeaders` / `getProviderAuth` /
 * `getProviderAuthStatus` / `getProviderDisplayName` / `getApiKeyForProvider`
 * / `refresh` / `getRegisteredProviderIds` / `getProvider` /
 * `getRegisteredProviderConfig` / `getRegisteredNativeProvider` /
 * `isUsingOAuth`.
 *
 * `stream` / `streamSimple` / `complete` are *not* re-implemented here: they
 * resolve an api provider from the shim's own registry
 * (`__pi_sdk_resolve_api_provider`), which already covers both the built-in
 * apis — through the `host_pi_ai_stream_*` bridge — and any api provider the
 * extension registered itself. Upstream does the same thing one layer down.
 *
 * A host with no catalog answers the empty view rather than throwing, so
 * `ctx.modelRegistry.getAll()` on a print-mode host is `[]` (which is what
 * upstream's own registry holds before its first refresh), never a
 * `TypeError` — the failure mode that killed eleven installed packages when
 * `ctx.model` itself was missing.
 */
function makeModelRegistry() {
  const sync = (op, payload) => {
    if (typeof globalThis.host_model_registry !== "function") {
      return { ok: false, error: "the host exposes no model registry" };
    }
    try {
      const raw = globalThis.host_model_registry(String(op), JSON.stringify(payload || {}));
      const parsed = typeof raw === "string" ? JSON.parse(raw) : raw;
      return parsed && typeof parsed === "object" ? parsed : { ok: false };
    } catch (error) {
      return { ok: false, error: error && error.message ? error.message : String(error) };
    }
  };
  const call = async (op, payload) => {
    if (typeof globalThis.host_model_registry_call !== "function") {
      return sync(op, payload);
    }
    try {
      const raw = await globalThis.host_model_registry_call(
        String(op),
        JSON.stringify(payload || {}),
      );
      const parsed = typeof raw === "string" ? JSON.parse(raw) : raw;
      return parsed && typeof parsed === "object" ? parsed : { ok: false };
    } catch (error) {
      return { ok: false, error: error && error.message ? error.message : String(error) };
    }
  };
  // One cached catalogue read. The registered-provider table comes along in
  // the same answer, which is what lets `getProviderAuthStatus` keep its
  // synchronous signature without a second crossing.
  let catalogue;
  const snapshot = () => {
    if (catalogue === undefined) {
      const answer = sync("snapshot", {});
      catalogue = answer && answer.ok === true ? answer : { models: [], available: [], registered: [] };
    }
    return catalogue;
  };
  const models = () => (Array.isArray(snapshot().models) ? snapshot().models : []);
  const registeredFor = (provider) => {
    const table = Array.isArray(snapshot().registered) ? snapshot().registered : [];
    return table.find((entry) => entry && entry.name === provider);
  };
  const modelProvider = (model) =>
    model && typeof model.provider === "string" ? model.provider : undefined;
  const typedModels = (type, provider) => {
    const wanted = provider === undefined ? undefined : String(provider);
    const out = [];
    const seen = new Set();
    for (const model of models()) {
      if (!model || (model.type || "chat") !== type) continue;
      if (wanted !== undefined && model.provider !== wanted) continue;
      seen.add(model.provider + "\u0000" + model.id);
      out.push(model);
    }
    const table = Array.isArray(snapshot().registered) ? snapshot().registered : [];
    for (const entry of table) {
      if (!entry || !Array.isArray(entry.models)) continue;
      if (wanted !== undefined && entry.name !== wanted) continue;
      for (const declared of entry.models) {
        if (!declared || typeof declared.id !== "string") continue;
        if ((declared.type || "chat") !== type) continue;
        const key = entry.name + "\u0000" + declared.id;
        if (seen.has(key)) continue;
        seen.add(key);
        out.push({
          ...declared,
          type: declared.type || "chat",
          provider: entry.name,
          api: declared.api || entry.api,
        });
      }
    }
    return out;
  };
  const registry = {
    refresh: async (options) => {
      const wireOptions =
        options && typeof options === "object"
          ? __pi_registry_wire_options(options, ["allowNetwork", "providers", "force"])
          : null;
      const answer = await call("refresh", { options: wireOptions });
      const result = (answer && answer.ok === true ? answer.result : null) || {
        aborted: false,
        errors: {},
      };
      // Extension providers' own `refreshModels` handlers (`types.ts:1967`).
      const refreshed = await __pi_run_provider_model_refreshes(options);
      if (refreshed.aborted) result.aborted = true;
      result.errors = { ...(result.errors || {}), ...refreshed.errors };
      // Drop the cached catalogue: the next synchronous read must see the
      // refreshed rows, and the host has already re-published them.
      catalogue = undefined;
      return result;
    },
    getError: () => undefined,
    getAll: () => models().slice(),
    getAvailable: () => {
      const available = Array.isArray(snapshot().available) ? snapshot().available : [];
      const allowed = new Set(available);
      return models().filter((model) => allowed.has(modelProvider(model)));
    },
    find: (provider, modelId) =>
      models().find(
        (model) => model && model.provider === provider && model.id === modelId,
      ),
    hasConfiguredAuth: (model) => {
      const provider = modelProvider(model);
      if (provider === undefined) return false;
      const answer = sync("configured", { provider: provider });
      return Boolean(answer && answer.ok === true && answer.configured === true);
    },
    getProviderAuthStatus: (provider) => {
      const answer = sync("authStatus", { provider: String(provider) });
      const status = answer && answer.ok === true ? answer.status : null;
      if (status && typeof status === "object") return status;
      // Registration alone is a real answer: a gateway registered with an
      // `apiKey` is configured even when the host's credential store has
      // never heard of it.
      const registered = registeredFor(String(provider));
      const configured = Boolean(
        registered &&
          (typeof registered.apiKey === "string" && registered.apiKey.length > 0),
      );
      return configured
        ? { configured: true, source: "runtime", label: registered.apiKey }
        : { configured: false };
    },
    getProvider: (provider) => {
      const registered = registeredFor(String(provider));
      if (registered) {
        return {
          id: registered.name,
          name:
            typeof registered.displayName === "string" && registered.displayName
              ? registered.displayName
              : registered.name,
          ...(typeof registered.api === "string" ? { api: registered.api } : {}),
          ...(typeof registered.baseUrl === "string" ? { baseUrl: registered.baseUrl } : {}),
        };
      }
      const name = sync("displayName", { provider: String(provider) });
      if (name && name.ok === true && typeof name.name === "string") {
        return { id: String(provider), name: name.name };
      }
      return undefined;
    },
    stream: (model, context, options) => __pi_sdk_compat_stream(model, context, options),
    streamSimple: (model, context, options) =>
      __pi_sdk_compat_stream_simple(model, context, options),
    complete: (model, context, options) =>
      __pi_sdk_compat_stream(model, context, options).result(),
    getProviderDisplayName: async (provider) => {
      const name = sync("displayName", { provider: String(provider) });
      if (name && name.ok === true && typeof name.name === "string") return name.name;
      return String(provider);
    },
    getProviderAuth: async (provider) => {
      const answer = await call("providerAuth", { provider: String(provider) });
      if (answer && answer.ok === true && answer.result) return answer.result;
      const registered = registeredFor(String(provider));
      if (!registered) return undefined;
      const key = typeof registered.apiKey === "string" ? registered.apiKey : undefined;
      const auth = {};
      if (key) auth.apiKey = key;
      if (typeof registered.baseUrl === "string") auth.baseUrl = registered.baseUrl;
      return Object.keys(auth).length > 0
        ? { auth: auth, ...(registered.displayName ? { source: registered.displayName } : {}) }
        : undefined;
    },
    getApiKeyAndHeaders: async (model) => {
      const provider = modelProvider(model);
      if (provider === undefined) {
        return { ok: false, error: "model.provider is required" };
      }
      const registered = registeredFor(provider);
      // A registered provider's key may be a `$VAR` reference, which only
      // the host can resolve; the raw string travels with the request so the
      // host resolves it the way the router does.
      const answer = await call("apiKeyAndHeaders", {
        provider: provider,
        ...(registered && typeof registered.apiKey === "string"
          ? { registeredApiKey: registered.apiKey }
          : {}),
        ...(registered && typeof registered.baseUrl === "string"
          ? { registeredBaseUrl: registered.baseUrl }
          : {}),
      });
      if (answer && answer.ok === true && answer.result) return answer.result;
      const key = resolveRegisteredApiKey(registered && registered.apiKey);
      if (key) {
        return {
          ok: true,
          apiKey: key,
          ...(registered && typeof registered.baseUrl === "string"
            ? { baseUrl: registered.baseUrl }
            : {}),
        };
      }
      return { ok: false, error: 'No API key found for "' + provider + '"' };
    },
    getApiKeyForProvider: async (provider) => {
      const answer = await call("apiKeyForProvider", { provider: String(provider) });
      if (answer && answer.ok === true && typeof answer.result === "string") {
        return answer.result;
      }
      const registered = registeredFor(String(provider));
      return resolveRegisteredApiKey(registered && registered.apiKey);
    },
    // Typed catalog queries (`model-registry.ts:76-170`): the catalogue's
    // models of one `type` (chat when a model declares none), plus the
    // models an extension declared with `type: "image" | "classifier"` in
    // `pi.registerProvider` — the Rust catalogue has no row for those.
    getModelsOfType: (type, provider) => typedModels(String(type), provider),
    getAvailableOfType: async (type, provider) => {
      const available = new Set(Array.isArray(snapshot().available) ? snapshot().available : []);
      return typedModels(String(type), provider).filter((model) => available.has(model.provider));
    },
    getModelOfType: (type, provider, modelId) =>
      typedModels(String(type), String(provider)).find((model) => model.id === modelId),
    findOfType: (type, provider, modelId) =>
      typedModels(String(type), String(provider)).find((model) => model.id === modelId),
    // `ModelRegistry.registerVirtualModel` / `unregisterVirtualModel`
    // (`model-registry.ts:225-231`) share the registry `pi.registerVirtualModel`
    // writes to; the definition's `route(request)` simply ignores the extra ctx.
    registerVirtualModel: (definition) => pi.registerVirtualModel(definition),
    unregisterVirtualModel: (provider, id) => pi.unregisterVirtualModel(provider, id),
    // `classify` / `generateImages` (`model-registry.ts:173-190`). They never
    // reject: a failure is an `error` result. An implementation an extension
    // registered with `pi.registerProvider({ classifiers / images })` serves
    // its own API; every other api goes to the host's built-in pi-ai
    // classifier / image adapters over `host_model_registry_call`. Only the
    // serializable options cross (`apiKey`, `headers`, `temperature`,
    // `timeoutMs`, `maxRetries`, `metadata`): `signal` and the payload /
    // response hooks are functions. An api neither side serves answers an
    // `error` result.
    classify: async (model, context, options) => {
      const api = model && typeof model.api === "string" ? model.api : "";
      const provider = modelProvider(model) || "";
      const impl = registeredProviderApiImpl(provider, "classifiers", api);
      const errorResult = (message, stopReason) => ({
        api,
        provider,
        model: model && typeof model.id === "string" ? model.id : "",
        answers: {},
        stopReason,
        errorMessage: message,
        timestamp: Date.now(),
      });
      if (!impl) {
        const answer = await call("classify", {
          model,
          context,
          options: __pi_registry_wire_options(options, ["temperature"]),
        });
        if (answer && answer.ok === true && answer.result && typeof answer.result === "object") {
          return answer.result;
        }
        return errorResult(
          'No classifier implementation for api "' + api + '" (provider "' + provider +
            '"); register one with pi.registerProvider({ classifiers })',
          "error",
        );
      }
      try {
        return await impl.classify(model, context, options);
      } catch (error) {
        const aborted = options && options.signal && options.signal.aborted;
        return errorResult(
          aborted ? "Request was aborted" : String(error && error.message ? error.message : error),
          aborted ? "aborted" : "error",
        );
      }
    },
    generateImages: async (model, context, options) => {
      const api = model && typeof model.api === "string" ? model.api : "";
      const provider = modelProvider(model) || "";
      const impl = registeredProviderApiImpl(provider, "images", api);
      const errorResult = (message, stopReason) => ({
        api,
        provider,
        model: model && typeof model.id === "string" ? model.id : "",
        output: [],
        stopReason,
        errorMessage: message,
        timestamp: Date.now(),
      });
      if (!impl) {
        const answer = await call("generateImages", {
          model,
          context,
          options: __pi_registry_wire_options(options, ["metadata"]),
        });
        if (answer && answer.ok === true && answer.result && typeof answer.result === "object") {
          return answer.result;
        }
        return errorResult(
          'No image implementation for api "' + api + '" (provider "' + provider +
            '"); register one with pi.registerProvider({ images })',
          "error",
        );
      }
      try {
        return await impl.generateImages(model, context, options);
      } catch (error) {
        const aborted = options && options.signal && options.signal.aborted;
        return errorResult(
          aborted ? "Request was aborted" : String(error && error.message ? error.message : error),
          aborted ? "aborted" : "error",
        );
      }
    },
    isUsingOAuth: () => false,
    registerProvider: () => {
      throw new Error(
        "ModelRegistry.registerProvider is not available to extensions; use pi.registerProvider instead",
      );
    },
    unregisterProvider: () => {
      throw new Error(
        "ModelRegistry.unregisterProvider is not available to extensions; use pi.unregisterProvider instead",
      );
    },
    getRegisteredProviderConfig: (provider) => {
      const registered = registeredFor(String(provider));
      if (!registered) return undefined;
      return {
        ...(typeof registered.baseUrl === "string" ? { baseUrl: registered.baseUrl } : {}),
        ...(typeof registered.apiKey === "string" ? { apiKey: registered.apiKey } : {}),
        ...(typeof registered.api === "string" ? { api: registered.api } : {}),
        ...(registered.models !== undefined ? { models: registered.models } : {}),
      };
    },
    getRegisteredNativeProvider: (provider) => {
      const registered = registeredFor(String(provider));
      if (!registered || registered.native !== true) return undefined;
      return {
        id: registered.name,
        name:
          typeof registered.displayName === "string" && registered.displayName
            ? registered.displayName
            : registered.name,
        ...(typeof registered.api === "string" ? { api: registered.api } : {}),
        ...(typeof registered.baseUrl === "string" ? { baseUrl: registered.baseUrl } : {}),
      };
    },
    getRegisteredProviderIds: () => {
      const table = Array.isArray(snapshot().registered) ? snapshot().registered : [];
      return table.map((entry) => entry.name);
    },
  };
  return Object.freeze(registry);
}

// --- `ModelRegistry` (the exported class) ---------------------------------
//
// The class form of the same facade `ctx.modelRegistry` already is, because
// upstream publishes both and extensions import the class by name.
// `@quintinshaw/pi-dynamic-workflows` is the caller: it statically imports
// `ModelRegistry` (line 14 of its `agent.ts`), so the name has to link even
// when the injection path is the one that runs. It also calls
// `ensureFallbackRegistry()`, which feature-detects three construction shapes
// in order — `discoverAuthStorage`, a legacy `ModelRegistry.create({dir})`,
// then `ModelRuntime.create()` — and throws "no ModelRegistry construction
// path" when none is present. `create` below answers the second shape so that
// fallback lands on a working registry instead of that throw.
//
// # Why `runtime` stays undefined
//
// Upstream 0.80.8 split the pair: `ModelRegistry` wraps a `ModelRuntime` and
// exposes no getter, so a caller reads the private field (`runtimeOf()`) and
// hands the *runtime* to `createAgentSession`. This host has one
// process-global catalog (`host_model_registry`) and no per-session auth
// state, so a second object holding only a reference to the first would be a
// name with no job. Leaving `runtime` undefined is also what the caller
// already does in practice: `pi-extension.ts` runs
// `manager.setModelRegistry(ctx.modelRegistry)` before any agent is built, so
// the registry that reaches `createAgentSession` is the bare facade with no
// `runtime` either. Both paths therefore hand over the same object, and
// `createAgentSession` only has to understand one shape.
class ModelRegistry {
  // The argument is accepted and ignored: upstream's constructor takes a
  // `ModelRuntime`, and the legacy factory that calls it takes an options bag.
  // Both shapes are satisfied by building the facade from the host instead.
  constructor(runtime) {
    void runtime;
    Object.defineProperty(this, "__pi", {
      value: { facade: makeModelRegistry() },
      enumerable: false,
      writable: false,
      configurable: false,
    });
  }

  /** Pre-0.80.8 factory, kept so a feature-detecting extension finds it. */
  static create(options) {
    void options;
    return Promise.resolve(new ModelRegistry());
  }

  refresh(options) {
    return this.__pi.facade.refresh(options);
  }

  getError() {
    return this.__pi.facade.getError();
  }

  getAll() {
    return this.__pi.facade.getAll();
  }

  getAvailable() {
    return this.__pi.facade.getAvailable();
  }

  find(provider, modelId) {
    return this.__pi.facade.find(provider, modelId);
  }

  hasConfiguredAuth(model) {
    return this.__pi.facade.hasConfiguredAuth(model);
  }

  getApiKeyAndHeaders(model) {
    return this.__pi.facade.getApiKeyAndHeaders(model);
  }

  getProviderAuthStatus(provider) {
    return this.__pi.facade.getProviderAuthStatus(provider);
  }

  getProvider(provider) {
    return this.__pi.facade.getProvider(provider);
  }

  stream(model, context, options) {
    return this.__pi.facade.stream(model, context, options);
  }

  streamSimple(model, context, options) {
    return this.__pi.facade.streamSimple(model, context, options);
  }

  complete(model, context, options) {
    return this.__pi.facade.complete(model, context, options);
  }

  // Upstream is `this.runtime.getProvider(provider)?.name ?? provider` and is
  // synchronous; the ctx facade's member is async for the callers that await
  // it. The class takes the synchronous route, because a class method that
  // answers a Promise where upstream answers a string is a break an extension
  // cannot see coming.
  getProviderDisplayName(provider) {
    const found = this.__pi.facade.getProvider(provider);
    return found && typeof found.name === "string" ? found.name : String(provider);
  }

  getProviderAuth(provider) {
    return this.__pi.facade.getProviderAuth(provider);
  }

  getApiKeyForProvider(provider) {
    return this.__pi.facade.getApiKeyForProvider(provider);
  }

  isUsingOAuth(model) {
    return this.__pi.facade.isUsingOAuth(model);
  }

  registerProvider(providerOrName, config) {
    return this.__pi.facade.registerProvider(providerOrName, config);
  }

  unregisterProvider(providerName) {
    return this.__pi.facade.unregisterProvider(providerName);
  }

  getRegisteredProviderConfig(providerName) {
    return this.__pi.facade.getRegisteredProviderConfig(providerName);
  }

  getRegisteredNativeProvider(providerName) {
    return this.__pi.facade.getRegisteredNativeProvider(providerName);
  }

  getRegisteredProviderIds() {
    return this.__pi.facade.getRegisteredProviderIds();
  }
}

/** `$VAR` / `${VAR}` resolution for a key registered without host help. */
function resolveRegisteredApiKey(raw) {
  if (typeof raw !== "string" || raw.length === 0) return undefined;
  if (raw.startsWith("!")) return undefined;
  const inner =
    raw.startsWith("${") && raw.endsWith("}") ? raw.slice(2, -1) : raw.startsWith("$") ? raw.slice(1) : null;
  if (inner === null) return raw;
  if (inner.length === 0) return undefined;
  const value = typeof globalThis.process === "object" && globalThis.process
    ? globalThis.process.env
      ? globalThis.process.env[inner]
      : undefined
    : undefined;
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

/**
 * `ctx.tools` — the tools `ctx.executeTool()` can call, in the `AgentTool`
 * shape (`name`, `label`, `description`, `parameters`). Read from the host on
 * every access: tools register late (MCP servers connect in the background),
 * so a cached list would go stale.
 */
function __pi_nested_tool_list() {
  if (typeof globalThis.host_nested_tools !== "function") return Object.freeze([]);
  try {
    const parsed = JSON.parse(globalThis.host_nested_tools());
    return Object.freeze(Array.isArray(parsed) ? parsed.map((tool) => Object.freeze(tool)) : []);
  } catch (_error) {
    return Object.freeze([]);
  }
}

/**
 * `ctx.executeTool(name, args, { signal, onUpdate })` — run another tool
 * through the host's own pipeline (validation, permission gate, `tool_call` /
 * `tool_result` hooks), as upstream does.
 *
 * Never rejects for tool failures: unknown tools, validation errors, blocked
 * calls and thrown errors come back as `isError: true` (`types.ts:386-394`).
 * Two documented deviations from upstream, both caused by what the host
 * bridge carries: `onUpdate` is never invoked (nested tools do not stream
 * through the bridge), and `signal` is checked before the call starts, not
 * observed mid-call.
 */
async function __pi_execute_nested_tool(callerId, name, args, options) {
  const failure = (id, text) => ({
    toolCall: { type: "toolCall", id, name: String(name), arguments: args === undefined ? {} : args },
    result: { content: [{ type: "text", text }], details: undefined },
    isError: true,
  });
  const signal = options && options.signal ? options.signal : undefined;
  if (signal && signal.aborted) return failure(callerId + "/0", "Operation aborted");
  if (typeof globalThis.host_nested_tool_execute !== "function") {
    return failure(callerId + "/0", "ctx.executeTool is not available in this host build");
  }
  let argsJson;
  try {
    argsJson = JSON.stringify(args === undefined ? {} : args);
  } catch (error) {
    return failure(callerId + "/0", "invalid tool arguments: " + String(error && error.message ? error.message : error));
  }
  let envelope;
  try {
    envelope = JSON.parse(await globalThis.host_nested_tool_execute(String(callerId), String(name), argsJson));
  } catch (error) {
    return failure(callerId + "/0", String(error && error.message ? error.message : error));
  }
  if (!envelope || envelope.ok !== true || !envelope.outcome) {
    return failure(callerId + "/0", envelope && envelope.error ? String(envelope.error) : "nested tool call failed");
  }
  const outcome = envelope.outcome;
  const result = {
    content: Array.isArray(outcome.content) ? outcome.content : [],
    details: outcome.details === null ? undefined : outcome.details,
  };
  const done = {
    toolCall: {
      type: "toolCall",
      id: String(outcome.toolCallId),
      name: String(name),
      arguments: args === undefined ? {} : args,
    },
    result,
    isError: outcome.isError === true,
  };
  if (typeof outcome.durationMs === "number") done.durationMs = outcome.durationMs;
  return done;
}

/**
 * Build the ctx object passed to event handlers. Mirrors
 * `ExtensionContext` from the TS API at minimum surface — Stage 3
 * keeps the shape minimal and grows it in later stages.
 */
function buildCtx(extra) {
  const ctxMode = (extra && extra.mode) || "print";
  const hasUI = extra && typeof extra.hasUI === "boolean" ? extra.hasUI : false;
  const cwd = (extra && extra.cwd) || "";
  // The workspace trust decision the host established before it loaded
  // anything. Absent means the host never evaluated trust, which is not the
  // same as "untrusted" — see the note below.
  const projectTrusted =
    extra && typeof extra.projectTrusted === "boolean" ? extra.projectTrusted : true;
  // `ctx.model` and `ctx.sessionManager` read the same host snapshot
  // `pi.getActiveTools()` reads, but pulling it eagerly would put a host
  // crossing on a hot path: `_pi_execute_tool` builds a fresh ctx for
  // every tool invocation, and `_pi_execute_command` for every command.
  // Most extensions never touch either field, so the pull is deferred to
  // the first access and then cached for the life of this ctx — one
  // crossing total, and only for the extensions that ask.
  let sessionView;
  const sessionContext = () => {
    if (sessionView === undefined) {
      const snapshot = __pi_session_snapshot() || {};
      sessionView = Object.freeze({
        model: snapshot.model || undefined,
        sessionManager: makeSessionManager(snapshot.session || null),
        // `ctx.thinkingLevel` is optional upstream (`types.ts:330`), but
        // the value it carries when present is the same wire spelling
        // `pi.getThinkingLevel()` returns — so it is read out of the same
        // snapshot, in the same crossing, rather than through a second
        // channel that could disagree with it.
        thinkingLevel:
          typeof snapshot.thinkingLevel === "string" &&
          __PI_THINKING_LEVELS.indexOf(snapshot.thinkingLevel) !== -1
            ? snapshot.thinkingLevel
            : undefined,
        // Always an array, empty when the session has no scope. Upstream
        // assigns `config.scopedModels ?? []` (`agent-session.ts:384`) and
        // its readers treat the two the same way — `@narumitw/pi-plan-mode`
        // reads an empty list as "every model is available" — so the member
        // is present even when there is nothing to report. An absent member
        // would instead read as "this build does not support it".
        scopedModels: Array.isArray(snapshot.scopedModels) ? snapshot.scopedModels : [],
      });
    }
    return sessionView;
  };
  // `ctx.modelRegistry` reads its catalogue from the host on first access
  // and caches the answer for the life of this ctx. `getAll()` / `find()` /
  // `getAvailable()` are synchronous upstream, so the pull has to be too —
  // the host serves it through `host_model_registry`, one crossing for the
  // whole catalogue rather than one per method, which is also what makes a
  // `getAll()` and a `find()` in the same expression see one moment.
  let registryView;
  const modelRegistryView = () => {
    if (registryView === undefined) {
      registryView = makeModelRegistry();
    }
    return registryView;
  };
  return Object.freeze({
    mode: ctxMode,
    hasUI,
    cwd,
    ui: makeUiContext(hasUI),
    // Getters rather than plain fields so the snapshot pull stays lazy.
    // `Object.freeze` keeps them working — it makes an accessor property
    // non-configurable, not inert — and the identity of `ctx.model` /
    // `ctx.sessionManager` is stable because `sessionContext` memoises.
    get model() {
      return sessionContext().model;
    },
    get sessionManager() {
      return sessionContext().sessionManager;
    },
    get modelRegistry() {
      return modelRegistryView();
    },
    // Upstream declares this one optional (`thinkingLevel?: ThinkingLevel`,
    // `types.ts:330`) and the loader's pre-init stub leaves it out, so an
    // absent snapshot answers `undefined` rather than a level the session
    // never had.
    get thinkingLevel() {
      return sessionContext().thinkingLevel;
    },
    /** `ctx.scopedModels` — the configured model scope (`types.ts:328`). */
    get scopedModels() {
      return sessionContext().scopedModels;
    },
    // `mode`, `hasUI`, `cwd` and `projectTrusted` come from the dispatch
    // envelope, which the host fills in from the trust decision it made
    // before loading any extension. `isIdle` is a live host global
    // rather than an envelope field: the busy flag flips between two
    // dispatches, and `_pi_tool_ctx` is built once at context setup.
    // `abort` and `hasPendingMessages` are host calls for the same reason —
    // both read the turn in flight, which is not a property of the envelope
    // either. `getSystemPrompt` and `shutdown` are still answered with
    // constants — the first has no host source, the second has no host
    // global to exit with.
    //
    //   getSystemPrompt    always ""    — the prompt is not on the
    //                                  dispatch envelope
    //   shutdown           no-op        — no host global to exit with
    isIdle: () =>
      typeof globalThis.host_is_idle === "function" ? globalThis.host_is_idle() : true,
    getSystemPrompt: () => "",
    shutdown: () => {},
    isProjectTrusted: () => projectTrusted,
    hasPendingMessages: () => __pi_session_pending(),
    // `ctx.abort()` is a barrier, so it raises when the host declines:
    // `pi-background-tasks`' child guard calls it from a `context` handler
    // to stop the provider call that handler precedes, and documents that a
    // *throw* from the same handler does "NOT stop dispatch". A swallowed
    // refusal would therefore be indistinguishable from a guard that held.
    abort: () => __pi_session_apply("abort", {}),
    // `ctx.compact()` and `ctx.getContextUsage()` are event-ctx members
    // upstream (`types.ts:344-347`), so they appear on every ctx. `compact`
    // fires and forgets — upstream's contract is `void` plus callbacks.
    compact: (options) => __pi_session_compact(options),
    getContextUsage: () => __pi_session_context_usage(),
    signal: undefined,
    // Command-context only upstream (`types.ts:355-389`): `waitForIdle` is
    // declared on `ExtensionCommandContext`, not on the `ExtensionContext`
    // an event handler gets. The host marks the command envelope, so the
    // member appears on exactly the ctxs upstream puts it on — publishing it
    // everywhere would let an event handler await it from *inside* the turn
    // it is asking to end, which is a wait that cannot finish.
    //
    // The six session replacements sit here for the same reason
    // (`types.ts:363-388`): they swap the session out from under the
    // extension, so only a user-initiated command may do it.
    // `ExtensionToolContext` (`types.ts:376-395`): only the ctx a tool's
    // `execute()` receives carries `tools` and `executeTool`, and only when
    // the call has an id to number nested calls under (`<id>/<n>`). Event
    // and command ctxs do not have them upstream either.
    ...(extra && typeof extra.toolCallId === "string"
      ? {
          get tools() {
            return __pi_nested_tool_list();
          },
          executeTool: (name, args, options) =>
            __pi_execute_nested_tool(extra.toolCallId, name, args, options),
        }
      : {}),
    ...(extra && extra.command === true
      ? {
          waitForIdle: () => __pi_session_wait_idle(),
          getSystemPromptOptions: () => __pi_system_prompt_options(),
          newSession: (options) =>
            __pi_session_action("newSession", options || {}),
          fork: (entryId, options) =>
            __pi_session_action("fork", {
              entryId: typeof entryId === "string" ? entryId : null,
              position:
                options && options.position === "before" ? "before" : "at",
            }),
          navigateTree: (targetId, options) =>
            __pi_session_action("navigateTree", {
              targetId: typeof targetId === "string" ? targetId : null,
              summarize: Boolean(options && options.summarize),
              label: options && typeof options.label === "string" ? options.label : null,
            }),
          switchSession: (sessionPath, options) =>
            __pi_session_action("switchSession", {
              sessionPath: typeof sessionPath === "string" ? sessionPath : null,
            }),
          reload: () => __pi_session_action("reload", {}),
        }
      : {}),
  });
}

// ---------------------------------------------------------------------------
// Session-scoped `ctx.ui` state.
//
// `buildCtx` hands every event handler and command a *fresh* `ctx` object, so
// anything that outlives one turn — the `ctx.ui.setStatus` map a custom footer
// reads, and the `footerData.onBranchChange` subscribers — has to live here and
// not inside `makeUiContext`. Upstream has exactly one `FooterDataProvider` per
// session (`footer-data-provider.ts:50-70`); a per-`ctx` copy would answer a
// footer with only the statuses written through the same handler that installed
// it, and would lose the driver's branch-change hook to whichever `buildCtx`
// ran last.
// ---------------------------------------------------------------------------

/** `ctx.ui.setStatus(key, text)` state, shared by every `ctx` of the session. */
const __pi_ui_statuses = new Map();

/** `footerData.onBranchChange(cb)` subscribers, shared by every `ctx`. */
const __pi_footer_branch_subscribers = new Set();

/** Warn through whatever notify channel the host installed; never throws. */
function __pi_ui_warn(message) {
  if (typeof globalThis.host_ui_notify !== "function") return;
  try {
    globalThis.host_ui_notify(String(message), "warning");
  } catch (_error) {
    // Swallow — notify is fire-and-forget.
  }
}

/**
 * Entry point the Rust driver calls when the branch it tracks changed
 * (`JsExtensionHost::notify_branch_change`). Each subscriber is extension code,
 * so a throw is reported and dropped instead of unwinding into the driver's
 * frame.
 */
globalThis.__pi_footer_branch_changed = function () {
  if (__pi_footer_branch_subscribers.size === 0) return;
  for (const callback of Array.from(__pi_footer_branch_subscribers)) {
    try {
      callback();
    } catch (error) {
      __pi_ui_warn(
        "ctx.ui.onBranchChange failed: " +
          String(error && error.message ? error.message : error),
      );
    }
  }
};

/**
 * Read one `footerData` field from the host. A missing bridge (no UI) or an
 * unknown field reads as `undefined`, which each getter folds into its own
 * upstream default.
 */
function __pi_footer_data_query(field) {
  if (typeof globalThis.host_ui_region !== "function") return undefined;
  try {
    const raw = globalThis.host_ui_region(
      "footerData",
      JSON.stringify({ field: String(field) }),
    );
    const reply = typeof raw === "string" ? JSON.parse(raw) : null;
    return reply && reply.ok ? reply.value : undefined;
  } catch (_error) {
    return undefined;
  }
}

/**
 * `footerData` — the read-only view of driver-owned (and session-scoped) facts a
 * custom footer gets as its third factory argument (upstream
 * `ReadonlyFooterDataProvider`, `footer-data-provider.ts:387-390`).
 *
 * `getGitBranch()` / `getAvailableProviderCount()` are the host *→* JS direction
 * of the bridge: the interactive driver pushes a snapshot
 * (`JsExtensionHost::sync_footer_data`) and these getters query it back
 * synchronously over the same `host_ui_region` bridge the mutations use, so a
 * render-time read never crosses an await. A host that never pushed one
 * (non-interactive mode) answers the untouched default — branch `null`, count
 * `0` — which is upstream's own pre-resolve answer.
 */
const __pi_footer_data_stub = Object.freeze({
  /**
   * The branch of the repository the session runs in, or `null` outside a
   * repository / on a detached HEAD (`string | null` upstream).
   */
  getGitBranch: () => {
    const branch = __pi_footer_data_query("gitBranch");
    return branch === null || branch === undefined ? null : String(branch);
  },
  /**
   * How many providers this session can route to — the count upstream derives
   * from the session's model catalog (`footer-data-provider.ts:360-370`).
   */
  getAvailableProviderCount: () => {
    const count = Number(__pi_footer_data_query("availableProviderCount"));
    return Number.isFinite(count) && count > 0 ? count : 0;
  },
  // A copy, like the `ReadonlyMap` upstream hands a custom footer.
  getExtensionStatuses: () => new Map(__pi_ui_statuses),
  /**
   * Subscribe to branch transitions; returns the unsubscribe function
   * (`footer-data-provider.ts:149-160`). Fired by the host when the driver sees
   * `HEAD` move — a checkout in another terminal included.
   */
  onBranchChange: (callback) => {
    if (typeof callback !== "function") return () => {};
    __pi_footer_branch_subscribers.add(callback);
    return () => {
      __pi_footer_branch_subscribers.delete(callback);
    };
  },
});

// ---------------------------------------------------------------------------
// Extension UI component registry (`ctx.ui.setWidget` / `setHeader` /
// `setFooter` / `setEditorComponent` / `custom`).
//
// The Rust host owns every region; a JS component is registered here under a
// numeric id and the host calls back into `__pi_ui_render_component` /
// `__pi_ui_component_input` / `__pi_ui_dispose_component` when it needs the
// component's lines, wants to deliver a key, or is done with it. Only the
// `host_ui_region` import crosses into Rust; the component objects themselves
// never leave QuickJS.
// ---------------------------------------------------------------------------

/** Registered components, keyed by the id handed to the host. */
const __pi_ui_components = new Map();
/**
 * Component id -> `overlayOptions.visible(termWidth, termHeight)` callback.
 * Evaluated on every render so a resize shows / hides the overlay per frame.
 */
const __pi_ui_overlay_visible = new Map();

/** Per tool-call renderer rows: `state` + `lastComponent` (see `__pi_tool_render`). */
const __pi_tool_render_rows = new Map();
let __pi_ui_next_component_id = 1;

/**
 * The factory `ctx.ui.setEditorComponent` was last given, or `null`.
 *
 * Kept beside the registry rather than inside it: the registry holds
 * *produced* components, and `getEditorComponent()` has to hand back the
 * factory an extension wrote. A component is not a factory — it has no
 * `handleInput` to delegate to — so the two cannot share a slot.
 */
let __pi_ui_editor_factory = null;

/**
 * The palette `ctx.ui.theme` styles with, as last published by the host.
 *
 * `plain: true` is the default and the fallback for every host without a
 * palette (headless runs, and an interactive host that has not drawn a
 * frame yet): every helper then returns its text unchanged, which is what
 * the pre-palette shim did unconditionally.
 */
let __pi_palette = { plain: true, fg: {}, bg: {} };
/**
 * `ctx.ui.onTerminalInput` handlers, in registration order.
 *
 * Session-scoped rather than per-`ctx`: upstream installs them on the TUI's
 * input chain (`interactive-mode.ts:2382`) and they outlive the handler that
 * registered them — `pi-memory` registers one at `session_start` and keeps
 * the unsubscribe until shutdown. A per-`ctx` list would lose every handler
 * the moment `buildCtx` returned.
 */
const __pi_terminal_input_handlers = [];

/**
 * Tell the host how many terminal-input handlers exist.
 *
 * The driver owns the raw byte stream, so it has to know whether a call into
 * JS is worth making at all: with no handlers registered — the common case —
 * it must not pay a round trip per keystroke. Rides the existing
 * `host_ui_region` op table rather than a new import.
 */
function __pi_terminal_input_notify() {
  if (typeof globalThis.host_ui_region !== "function") return;
  try {
    globalThis.host_ui_region(
      "terminalInput",
      JSON.stringify({ handlers: __pi_terminal_input_handlers.length }),
    );
  } catch (_error) {
    // A registration that cannot be announced is not a reason to fail the
    // call: the handler still runs if the driver asks, and the driver asks
    // whenever it has ever seen a non-zero count.
  }
}

/** The published colour mode, or `null` before the first environment push. */
let __pi_color_mode = null;

/** Adopt a palette snapshot from the host. Ignores a malformed one. */
function __pi_palette_set(snapshot) {
  if (!snapshot || typeof snapshot !== "object") return;
  const fg = snapshot.fg && typeof snapshot.fg === "object" ? snapshot.fg : {};
  const bg = snapshot.bg && typeof snapshot.bg === "object" ? snapshot.bg : {};
  __pi_palette = { plain: snapshot.plain === true, fg: fg, bg: bg };
}

/**
 * The object extensions see as `tui.terminal`.
 *
 * One object, mutated in place, because upstream hands out a single
 * `Terminal` instance and code that caches it (a layout helper holding
 * the reference, a `const cols = tui.terminal.columns` read at load
 * time) has to keep working across a resize. Replacing the object every
 * frame would freeze those references at the first size they saw.
 */
const __pi_terminal_view = { columns: 80, rows: 24 };

/**
 * Pull the host's current palette and terminal geometry.
 *
 * Called on the frame path (`__pi_ui_render_component`) so a
 * `ctx.ui.setTheme` and a terminal resize both land within one frame,
 * and once when a UI context is built. Never throws and never blocks:
 * the host answers from a snapshot it keeps current, so this is a plain
 * synchronous read.
 */
function __pi_environment_refresh() {
  if (typeof globalThis.host_ui_region !== "function") return;
  try {
    const raw = globalThis.host_ui_region("environment", "{}");
    if (typeof raw !== "string") return;
    const out = JSON.parse(raw);
    // `region_envelope` splices the payload's own keys into the envelope,
    // so the palette arrives as `{ok, plain, fg, bg}` — not nested.
    if (!out || out.ok !== true) return;
    __pi_palette_set(out.palette);
    // `ctx.ui.theme.getColorMode()` — the depth the palette was built for,
    // a sibling of `palette` in the same envelope. The host sends one of
    // `"truecolor" | "256color" | "plain"`; the third is this host's own
    // (upstream's union has two, because upstream has no colour-less theme),
    // and a host that sends nothing leaves it `null` so the getter falls
    // back to what the palette itself says.
    __pi_color_mode =
      typeof out.mode === "string" && out.mode ? out.mode : null;
    if (out.terminal && typeof out.terminal === "object") {
      const columns = Number(out.terminal.columns);
      const rows = Number(out.terminal.rows);
      if (Number.isFinite(columns) && columns > 0) __pi_terminal_view.columns = columns;
      if (Number.isFinite(rows) && rows > 0) __pi_terminal_view.rows = rows;
    }
  } catch (_error) {
    // Swallow: a styling helper must never take the render down.
  }
}

/**
 * Read the four `ctx.ui` getter answers from the host's published snapshot.
 *
 * One `"interactive"` region op rather than four, because the four getters
 * read one coherent per-frame snapshot: `getEditorText()` and
 * `getToolsExpanded()` both describe the App as it was drawn, and two round
 * trips could straddle a keystroke and answer from two different frames.
 *
 * Returns `null` when the host has published nothing — a headless run, or an
 * interactive one that has not drawn a frame yet. The getters below map that
 * to their documented defaults rather than to a wrong value: `""`,
 * `false`, `undefined`, `[]`.
 *
 * @returns {{editorText: string, toolsExpanded: boolean, editorComponent: string | null, themes: Array<{name: string, path: string | undefined}>} | null}
 */
function __pi_ui_interactive() {
  if (typeof globalThis.host_ui_region !== "function") return null;
  try {
    const raw = globalThis.host_ui_region("interactive", "{}");
    if (typeof raw !== "string") return null;
    const out = JSON.parse(raw);
    if (!out || out.ok !== true) return null;
    const themes = Array.isArray(out.themes) ? out.themes : [];
    return {
      editorText: typeof out.editor_text === "string" ? out.editor_text : "",
      toolsExpanded: out.tools_expanded === true,
      editorComponent:
        typeof out.editor_component === "string" ? out.editor_component : null,
      // `path` is `undefined` for a built-in, because that is what upstream
      // types it as (`{ name: string; path: string | undefined }`) and an
      // extension may branch on `theme.path === undefined`.
      overlays: Array.isArray(out.overlays) ? out.overlays : [],
      themes: themes.map((entry) => ({
        name: String(entry && entry.name != null ? entry.name : ""),
        path:
          entry && typeof entry.path === "string" && entry.path.length > 0
            ? entry.path
            : undefined,
      })),
    };
  } catch (_error) {
    // Swallow: a getter must never throw into the extension that called it.
    return null;
  }
}

/** SGR codes for the theme-independent attributes, matching `pi-tui::Theme`. */
const __PI_SGR = {
  bold: ["\u001b[1m", "\u001b[22m"],
  italic: ["\u001b[3m", "\u001b[23m"],
  underline: ["\u001b[4m", "\u001b[24m"],
  inverse: ["\u001b[7m", "\u001b[27m"],
  strikethrough: ["\u001b[9m", "\u001b[29m"],
};

/** Thinking level → theme slot, mirroring `theme.ts:371-390`. */
const __PI_THINKING_SLOTS = Object.freeze({
  off: "thinkingOff",
  minimal: "thinkingMinimal",
  low: "thinkingLow",
  medium: "thinkingMedium",
  high: "thinkingHigh",
  xhigh: "thinkingXhigh",
  max: "thinkingMax",
});

function __pi_theme_fg(color, text) {
  const body = String(text);
  if (__pi_palette.plain) return body;
  const prefix = __pi_palette.fg[String(color)];
  return prefix ? prefix + body + "\u001b[39m" : body;
}

function __pi_theme_bg(color, text) {
  const body = String(text);
  if (__pi_palette.plain) return body;
  const prefix = __pi_palette.bg[String(color)];
  return prefix ? prefix + body + "\u001b[49m" : body;
}

function __pi_theme_attr(kind, text) {
  const body = String(text);
  if (__pi_palette.plain) return body;
  const codes = __PI_SGR[kind];
  return codes[0] + body + codes[1];
}

// `theme.style(text, options)` colour math (`packages/tui/src/colors.ts`,
// `oklab.ts`): `Color` values ({kind: "indexed" | "rgb" | "oklch"}) become the
// escape sequence of the palette's colour depth.
const __PI_BASIC_COLORS = [
  [0, 0, 0], [128, 0, 0], [0, 128, 0], [128, 128, 0], [0, 0, 128], [128, 0, 128], [0, 128, 128], [192, 192, 192],
  [128, 128, 128], [255, 0, 0], [0, 255, 0], [255, 255, 0], [0, 0, 255], [255, 0, 255], [0, 255, 255], [255, 255, 255],
];
const __PI_CUBE_VALUES = [0, 95, 135, 175, 215, 255];
const __PI_GRAY_VALUES = Array.from({ length: 24 }, (_, index) => 8 + index * 10);

function __pi_oklab_to_linear_srgb(l, a, b) {
  const l_ = Math.pow(l + 0.3963377773761749 * a + 0.2158037573099136 * b, 3);
  const m_ = Math.pow(l - 0.1055613458156586 * a - 0.0638541728258133 * b, 3);
  const s_ = Math.pow(l - 0.0894841775298119 * a - 1.2914855480194092 * b, 3);
  return [
    4.0767416360759583 * l_ - 3.3077115392580629 * m_ + 0.2309699031821043 * s_,
    -1.2684379732850315 * l_ + 2.6097573492876882 * m_ - 0.341319376002657 * s_,
    -0.0041960761386756 * l_ - 0.7034186179359362 * m_ + 1.7076146940746117 * s_,
  ];
}

function __pi_linear_to_rgb(linear) {
  return linear.map((value) => {
    const encoded = value > 0.0031308 ? 1.055 * Math.pow(value, 1 / 2.4) - 0.055 : 12.92 * value;
    return Math.round(Math.min(1, Math.max(0, encoded)) * 255);
  });
}

function __pi_color_to_rgb(color) {
  if (color.kind === "indexed") {
    const index = color.index;
    if (index < 16) return __PI_BASIC_COLORS[index].slice();
    if (index < 232) {
      const cube = index - 16;
      return [
        __PI_CUBE_VALUES[Math.floor(cube / 36)],
        __PI_CUBE_VALUES[Math.floor((cube % 36) / 6)],
        __PI_CUBE_VALUES[cube % 6],
      ];
    }
    const gray = 8 + (index - 232) * 10;
    return [gray, gray, gray];
  }
  if (color.kind === "rgb") return [color.r, color.g, color.b];
  if (color.kind === "oklch") {
    // Gamut mapping keeps the hue and reduces chroma until the colour fits.
    const radians = (color.h * Math.PI) / 180;
    const cos = Math.cos(radians);
    const sin = Math.sin(radians);
    const at = (chroma) => __pi_oklab_to_linear_srgb(color.l, chroma * cos, chroma * sin);
    const inGamut = (linear) => linear.every((channel) => channel >= -1e-7 && channel <= 1 + 1e-7);
    const direct = at(color.c);
    if (inGamut(direct)) return __pi_linear_to_rgb(direct);
    let linear = at(0);
    let low = 0;
    let high = color.c;
    for (let i = 0; i < 20; i++) {
      const chroma = (low + high) / 2;
      const candidate = at(chroma);
      if (inGamut(candidate)) {
        low = chroma;
        linear = candidate;
      } else {
        high = chroma;
      }
    }
    return __pi_linear_to_rgb(linear);
  }
  throw new TypeError("theme.style: unknown color kind " + String(color && color.kind));
}

function __pi_closest(values, target) {
  let best = 0;
  let bestDistance = Infinity;
  for (let i = 0; i < values.length; i++) {
    const distance = Math.abs(target - values[i]);
    if (distance < bestDistance) {
      best = i;
      bestDistance = distance;
    }
  }
  return best;
}

function __pi_rgb_to_ansi256([r, g, b]) {
  const ri = __pi_closest(__PI_CUBE_VALUES, r);
  const gi = __pi_closest(__PI_CUBE_VALUES, g);
  const bi = __pi_closest(__PI_CUBE_VALUES, b);
  const cube = [__PI_CUBE_VALUES[ri], __PI_CUBE_VALUES[gi], __PI_CUBE_VALUES[bi]];
  const distance = (x, y) =>
    (x[0] - y[0]) ** 2 * 0.299 + (x[1] - y[1]) ** 2 * 0.587 + (x[2] - y[2]) ** 2 * 0.114;
  const gray = Math.round(0.299 * r + 0.587 * g + 0.114 * b);
  const grayOffset = __pi_closest(__PI_GRAY_VALUES, gray);
  const grayValue = __PI_GRAY_VALUES[grayOffset];
  const spread = Math.max(r, g, b) - Math.min(r, g, b);
  if (spread < 10 && distance([r, g, b], [grayValue, grayValue, grayValue]) < distance([r, g, b], cube)) {
    return 232 + grayOffset;
  }
  return 16 + 36 * ri + 6 * gi + bi;
}

function __pi_color_ansi(color, background) {
  const lead = background ? 48 : 38;
  if (color.kind === "indexed") return "\u001b[" + lead + ";5;" + color.index + "m";
  const rgb = __pi_color_to_rgb(color);
  if (__pi_color_mode !== "256color") {
    return "\u001b[" + lead + ";2;" + Math.round(rgb[0]) + ";" + Math.round(rgb[1]) + ";" + Math.round(rgb[2]) + "m";
  }
  return "\u001b[" + lead + ";5;" + __pi_rgb_to_ansi256(rgb) + "m";
}

/**
 * `theme.style(text, { fg, bg, bold, dim, italic, underline, inverse,
 * strikethrough })` (`theme.ts:278`): colour and attributes in one call.
 * `fg` / `bg` are a theme token name or a `Color` value; a token the palette
 * does not know throws `Unknown theme color: <token>` like upstream. A plain
 * palette returns the text unchanged. Resets close in reverse order of the
 * opening sequences (`styleTextWithAnsi`).
 */
function __pi_theme_style(text, options) {
  const body = String(text);
  const opts = options && typeof options === "object" ? options : {};
  if (__pi_palette.plain) return body;
  const resolve = (value, table) => {
    if (value === undefined) return undefined;
    if (typeof value === "string") {
      const ansi = table[value];
      if (ansi === undefined) throw new Error("Unknown theme color: " + value);
      return ansi;
    }
    return __pi_color_ansi(value, table === __pi_palette.bg);
  };
  const fgAnsi = resolve(opts.fg, __pi_palette.fg);
  const bgAnsi = resolve(opts.bg, __pi_palette.bg);
  let prefix = "";
  let suffix = "";
  if (fgAnsi) {
    prefix += fgAnsi;
    suffix = "\u001b[39m";
  }
  if (bgAnsi) {
    prefix += bgAnsi;
    suffix = "\u001b[49m" + suffix;
  }
  if (opts.bold) prefix += "\u001b[1m";
  if (opts.dim) prefix += "\u001b[2m";
  if (opts.bold || opts.dim) suffix = "\u001b[22m" + suffix;
  if (opts.italic) {
    prefix += "\u001b[3m";
    suffix = "\u001b[23m" + suffix;
  }
  if (opts.underline) {
    prefix += "\u001b[4m";
    suffix = "\u001b[24m" + suffix;
  }
  if (opts.inverse) {
    prefix += "\u001b[7m";
    suffix = "\u001b[27m" + suffix;
  }
  if (opts.strikethrough) {
    prefix += "\u001b[9m";
    suffix = "\u001b[29m" + suffix;
  }
  return prefix + body + suffix;
}

/**
 * Register a component object. Returns its id, or `0` when the object
 * cannot render.
 *
 * @param {unknown} component
 * @returns {number}
 */
function __pi_ui_register_component(component) {
  if (component === null || typeof component !== "object") return 0;
  if (typeof component.render !== "function") return 0;
  const id = __pi_ui_next_component_id++;
  __pi_ui_components.set(id, component);
  return id;
}

/**
 * Render component `id` for `width` columns. Returns a JSON envelope
 * (`{"ok":true,"lines":[…],"hasInput":bool}` / `{"ok":false,"error":…}`)
 * so a throwing component surfaces as an empty region instead of a host crash.
 *
 * @param {number} id
 * @param {number} width
 * @returns {string}
 */
function __pi_ui_render_component(id, width) {
  // Pick up a `ctx.ui.setTheme` before the component styles this frame.
  __pi_environment_refresh();
  const component = __pi_ui_components.get(id);
  if (!component) {
    return JSON.stringify({ ok: false, error: "component " + id + " is not registered" });
  }
  try {
    const rendered = component.render(Number(width) || 0);
    const lines = Array.isArray(rendered) ? rendered.map((line) => String(line)) : [];
    // `OverlayOptions.visible(termWidth, termHeight)` (upstream `tui.ts:287`),
    // asked once per frame. A throwing callback leaves the overlay visible.
    let overlayHidden = false;
    const visibleFn = __pi_ui_overlay_visible.get(id);
    if (visibleFn !== undefined) {
      try {
        overlayHidden = visibleFn(__pi_terminal_view.columns, __pi_terminal_view.rows) === false;
      } catch (_error) {
        overlayHidden = false;
      }
    }
    return JSON.stringify({
      ok: true,
      lines: lines,
      overlayHidden: overlayHidden,
      hasInput: typeof component.handleInput === "function",
      // `Component.handleMouse?` (upstream `tui.ts:123`) is declared, not
      // asked: whether a component takes mouse events cannot change
      // between frames the way a render can. Reporting it alongside
      // `hasInput` keeps the driver's dispatch decision to one `if`,
      // instead of a speculative first event nobody can answer for.
      hasMouse: typeof component.handleMouse === "function",
      // `Component.wantsKeyRelease` (upstream `tui.ts:124`): the component
      // is asking for key *release* events as well as presses. The driver
      // filters releases centrally — delivering one to a component that did
      // not ask types every character twice — so the flag has to travel with
      // the render, which is the moment the component is known to be live.
      wantsKeyRelease: component.wantsKeyRelease === true,
    });
  } catch (error) {
    return JSON.stringify({
      ok: false,
      error: String(error && error.message ? error.message : error),
    });
  }
}

/**
 * Run component `id`'s `invalidate()`.
 *
 * Upstream's `Tui.invalidate` (`tui.ts:873-876`) walks every mounted root and
 * every overlay stack entry, and the only two call sites are a cell-dimension
 * change (`tui.ts:1135`) and a forced render. An extension component relies on
 * that: the ones in the installed corpus cache their own rendered lines and
 * clear the cache in `invalidate` (`pi-background-tasks`'s fusion selector,
 * `pi-mcp-adapter`'s compact result), and some forward to `tui.requestRender()`
 * so the frame is not merely invalidated but redrawn.
 *
 * Without this the component still renders — the host re-renders every frame —
 * so the failure is silent: a stale cached line stays on screen while every
 * other part of the widget updates.
 *
 * Never throws. A component whose `invalidate` throws has lost its cache or
 * its measurement either way, and the frame is redrawn regardless, so the
 * only thing propagating would add is a failed frame.
 *
 * @param {number} id
 * @returns {boolean} whether the component implements `invalidate` at all.
 */
function __pi_ui_component_invalidate(id) {
  const component = __pi_ui_components.get(id);
  if (!component || typeof component.invalidate !== "function") return false;
  try {
    component.invalidate();
  } catch (_error) {
    // Swallow — the host redraws the frame either way.
  }
  return true;
}

/**
 * Deliver raw terminal `data` to component `id`; returns whether the component
 * handled it (upstream's `handleInput` returns `void`, so any implementation
 * counts as handled).
 *
 * @param {number} id
 * @param {string} data
 * @returns {boolean}
 */
function __pi_ui_component_input(id, data) {
  const component = __pi_ui_components.get(id);
  if (!component || typeof component.handleInput !== "function") return false;
  try {
    component.handleInput(String(data));
    return true;
  } catch (_error) {
    return false;
  } finally {
    // Promise continuations queued by the handler (including the one a
    // `done()` / `resolve()` just released) only run when the host's async
    // driver is polled; see `wake_async_driver`.
    try {
      if (typeof globalThis.host_ui_region === "function") globalThis.host_ui_region("wake", "{}");
    } catch (_wakeError) {
      /* the host is shutting down */
    }
  }
}

/**
 * Host → JS: deliver one normalized mouse event to component `id`'s
 * `handleMouse`.
 *
 * Upstream's contract (`packages/tui/src/tui.ts:78-95`): the hook is
 * optional and returns either `undefined` — "not mine, keep dispatching"
 * — or a `{handled, capture, focus}` result the TUI turns into focus /
 * capture state. The three flags are read here rather than invented:
 * `capture` keeps every subsequent event on this component, `focus` moves
 * the keyboard focus to it. A result missing a flag means `false`, which
 * is what upstream's own object-spread (`!result.capture`) produces.
 *
 * The event object is the parsed JSON the host built: the same field names
 * upstream's `TuiMouseEvent` carries (`type`, `button`, `x`, `y`,
 * `screenX`, `screenY`, `width`, `height`, `modifiers`). Local `x`/`y`
 * are relative to the component's region, which is what a component
 * drawing its own rows asks for.
 *
 * Returns a JSON envelope `{"ok":true,"declared":bool,"handled":bool,
 * "capture":bool,"focus":bool}` — or `{"ok":false,"error":…}` when the
 * component threw. A throw is reported rather than swallowed: a widget
 * whose mouse handler is broken is a different thing from a widget with
 * no mouse handler, and only the first one is worth a diagnostic.
 *
 * @param {number} id component id
 * @param {string} eventJson normalized mouse event
 * @returns {string} JSON envelope
 */
function __pi_ui_component_mouse(id, eventJson) {
  const component = __pi_ui_components.get(id);
  if (!component) {
    return JSON.stringify({ ok: false, error: "component " + id + " is not registered" });
  }
  if (typeof component.handleMouse !== "function") {
    return JSON.stringify({ ok: true, declared: false, handled: false, capture: false, focus: false });
  }
  let event;
  try {
    event = typeof eventJson === "string" ? JSON.parse(eventJson) : eventJson || {};
  } catch (error) {
    return JSON.stringify({
      ok: false,
      error: "malformed mouse event: " + String(error && error.message ? error.message : error),
    });
  }
  try {
    const result = component.handleMouse(event);
    if (result === undefined || result === null) {
      // Upstream: an undefined result is "not mine" and the TUI keeps
      // dispatching (`dispatchMouseEvent` returns undefined for it).
      return JSON.stringify({ ok: true, declared: true, handled: false, capture: false, focus: false });
    }
    return JSON.stringify({
      ok: true,
      declared: true,
      handled: result.handled === true,
      capture: result.capture === true,
      focus: result.focus === true,
    });
  } catch (error) {
    return JSON.stringify({
      ok: false,
      declared: true,
      error: String(error && error.message ? error.message : error),
    });
  }
}

/**
 * Host -> JS: call an optional host-driven hook (`setExpanded(bool)`,
 * `setPaddingX(n)`, `setAutocompleteMaxVisible(n)`) on component `id`, the way
 * upstream's interactive mode does for a custom header / editor
 * (`interactive-mode.ts:2569`, `:2899-2904`).
 *
 * @param {number} id
 * @param {string} hook one of the three names above
 * @param {string} argumentJson JSON-encoded single argument
 * @returns {boolean} whether the component implements the hook
 */
function __pi_ui_component_hook(id, hook, argumentJson) {
  if (hook !== "setExpanded" && hook !== "setPaddingX" && hook !== "setAutocompleteMaxVisible") {
    return false;
  }
  const component = __pi_ui_components.get(id);
  if (!component || typeof component[hook] !== "function") return false;
  try {
    component[hook](JSON.parse(argumentJson));
  } catch (_error) {
    // Swallow: a throwing hook must not take the frame down.
  }
  return true;
}

/**
 * Drop component `id`, calling its `dispose` exactly once.
 *
 * @param {number} id
 * @returns {boolean}
 */
function __pi_ui_dispose_component(id) {
  const component = __pi_ui_components.get(id);
  if (!component) return false;
  __pi_ui_components.delete(id);
  __pi_ui_overlay_visible.delete(id);
  try {
    if (typeof component.dispose === "function") component.dispose();
  } catch (_error) {
    // Swallow: a throwing dispose must not take the host down.
  }
  return true;
}

/**
 * The style helpers handed to a custom message / entry renderer as its third
 * argument, and to extensions as `ctx.ui.theme`.
 *
 * One object, so the two surfaces cannot drift. Every helper reads the
 * palette the host last published (`__pi_palette`), which is refreshed on
 * the frame path; a host with no palette leaves `plain` set and the
 * helpers return their text unchanged.
 */
const __pi_render_theme = Object.freeze({
  fg: __pi_theme_fg,
  /**
   * `theme.getColorMode()` (`theme.ts:367`). Answers the depth the palette
   * was built for, so an extension can decide which escapes to emit. The
   * `"plain"` value is this host's own — upstream's union is
   * `"truecolor" | "256color"` (`theme.ts:104`) because upstream always has
   * colour; reporting one of those here would tell an extension to emit
   * escapes this session has decided not to emit.
   */
  getColorMode: () => __pi_color_mode || (__pi_palette.plain ? "plain" : "truecolor"),
  /**
   * `theme.getThinkingBorderColor(level)` (`theme.ts:371`) — a styler for
   * the reasoning-level border, one theme slot per level.
   */
  getThinkingBorderColor: (level) => {
    const slot = __PI_THINKING_SLOTS[String(level)] || "thinkingOff";
    return (text) => __pi_theme_fg(slot, text);
  },
  /** `theme.getBashModeBorderColor()` (`theme.ts:393`). */
  getBashModeBorderColor: () => (text) => __pi_theme_fg("bashMode", text),
  bg: __pi_theme_bg,
  style: __pi_theme_style,
  bold: (text) => __pi_theme_attr("bold", text),
  italic: (text) => __pi_theme_attr("italic", text),
  underline: (text) => __pi_theme_attr("underline", text),
  inverse: (text) => __pi_theme_attr("inverse", text),
  strikethrough: (text) => __pi_theme_attr("strikethrough", text),
  // Unlike the wrapping helpers these answer the raw prefix even for a
  // plain theme, matching `pi_tui::Theme::get_fg_ansi`; a caller that
  // wants the "no escapes at all" rule asks `fg` / `bg` instead.
  getFgAnsi: (color) => String(__pi_palette.fg[String(color)] || "\u001b[39m"),
  getBgAnsi: (color) => String(__pi_palette.bg[String(color)] || "\u001b[49m"),
});

/**
 * Host → JS: invoke the renderer an extension registered for `customType`
 * and hand back the component it produced, as a registry id.
 *
 * This is the read side of `pi.registerMessageRenderer` /
 * `pi.registerEntryRenderer` (`loader.ts:341` / `:351`). The renderer never
 * crosses into Rust — the host renders the returned component through the
 * same `__pi_ui_render_component` bridge every `ctx.ui` region uses.
 *
 * Returns `0` when no renderer is registered for `customType`, so the host
 * can fall back to its plain-text rendering without a second round trip.
 * A renderer that throws or returns a non-component reports
 * `{"ok":false,"error":…}` rather than propagating, matching
 * `__pi_ui_render_component`.
 *
 * @param {string} kind `"message"` or `"entry"`.
 * @param {string} customType
 * @param {string} payloadJson The message / entry object, JSON encoded.
 * @param {string} optionsJson `{ expanded, outputPad }`, JSON encoded.
 * @returns {string} JSON envelope with `componentId` or `error`.
 */
function __pi_render_custom(kind, customType, payloadJson, optionsJson) {
  const registry = kind === "entry" ? _pi.entryRenderers : _pi.messageRenderers;
  const renderer = registry.get(String(customType));
  if (!renderer) {
    return JSON.stringify({ ok: true, componentId: 0 });
  }
  let payload = null;
  let options = {};
  try {
    payload = typeof payloadJson === "string" ? JSON.parse(payloadJson) : payloadJson;
    options = typeof optionsJson === "string" ? JSON.parse(optionsJson) : optionsJson || {};
  } catch (error) {
    return JSON.stringify({
      ok: false,
      error: "malformed " + kind + " payload: " + String(error && error.message ? error.message : error),
    });
  }
  let produced;
  try {
    produced = renderer(payload, options, __pi_render_theme);
  } catch (error) {
    return JSON.stringify({
      ok: false,
      error: String(error && error.message ? error.message : error),
    });
  }
  if (!produced || typeof produced !== "object" || typeof produced.render !== "function") {
    return JSON.stringify({
      ok: false,
      error: "renderer for " + String(customType) + " did not return a component with render(width)",
    });
  }
  return JSON.stringify({ ok: true, componentId: __pi_ui_register_component(produced) });
}

/**
 * Host → JS: run a tool's `renderCall` / `renderResult` and hand the
 * component it produced back as a registry id.
 *
 * The four-argument shape upstream passes is reproduced exactly, because a
 * renderer reads every one of them:
 *
 *   renderCall(args, theme, context)
 *   renderResult(result, options, theme, context)
 *
 * `context` is rebuilt per call rather than cached, because upstream
 * rebuilds it per render too (`tool-execution.ts:131 getRenderContext`) and
 * a renderer that stores it must observe the *next* render's values through
 * it. `lastComponent` / `state` are per tool-call row and are kept in the
 * shim's `__pi_tool_render_rows` table; `state` is handed back out as the
 * same object identity so a renderer that memoises on it keeps working, and
 * `lastComponent` is the component this slot returned last time.
 *
 * Returns `{"ok":true,"componentId":N}` / `{"ok":true,"componentId":0}`
 * when the tool declared no renderer for this slot (the host then keeps its
 * own rendering), and `{"ok":false,"error":…}` when the renderer threw or
 * returned something that is not a component. A throw never propagates: the
 * frame the host is painting must survive a broken extension.
 *
 * @param {string} name tool name
 * @param {string} slot "call" | "result"
 * @param {string} payloadJson slot-specific object (args / result+options)
 * @param {string} contextJson the `ToolRenderContext` scalars the host knows
 * @returns {string} JSON envelope with `componentId` or `error`
 */
function __pi_tool_render(name, slot, payloadJson, contextJson) {
  const tool = _pi.tools.get(String(name));
  // Upstream `ExtensionRunner.resolveToolRenderers` (`runner.ts:797`):
  // resolvers registered with `pi.registerToolRenderer` run in load order,
  // each handed `next()` for the rest of the chain; the registered tool's own
  // `renderCall` / `renderResult` / `renderShell` is the end of the chain.
  // A resolver may also answer for a tool that is not registered at all
  // (a built-in), which is why the lookup above no longer ends the call.
  const base = () =>
    tool
      ? {
          renderShell: tool._renderShell,
          renderCall: tool._renderCall || undefined,
          renderResult: tool._renderResult || undefined,
        }
      : undefined;
  let resolved;
  try {
    resolved = __pi_resolve_tool_renderers(String(name), base);
  } catch (error) {
    return JSON.stringify({
      ok: false,
      error:
        "tool renderer resolver for " + String(name) + " threw: " +
        String(error && error.message ? error.message : error),
    });
  }
  if (!resolved || typeof resolved !== "object") {
    // A call id the shim no longer has a tool for — a session that reloaded
    // between the tool starting and its result landing — is *not* a failure:
    // the caller keeps its own rendering for that row, exactly as it does
    // for a tool that declared no renderer. Reporting an error here would
    // turn a stale id into a broken frame.
    return JSON.stringify({ ok: true, componentId: 0 });
  }
  const renderer = slot === "result" ? resolved.renderResult : resolved.renderCall;
  // The shell declaration is reported even when this slot has no renderer:
  // `renderShell: "self"` + only a `renderResult` still means "do not draw
  // the standard shell", and the host applies it while the call is in
  // flight. Omitting it here would leave the host's frame on screen for
  // exactly the half of the row the extension owns.
  const shellSpelling = resolved.renderShell === "self" ? "self" : "default";
  if (typeof renderer !== "function") {
    return JSON.stringify({ ok: true, componentId: 0, renderShell: shellSpelling });
  }
  let payload = null;
  let scalars = {};
  try {
    payload = typeof payloadJson === "string" ? JSON.parse(payloadJson) : payloadJson;
    scalars = typeof contextJson === "string" ? JSON.parse(contextJson) : contextJson || {};
  } catch (error) {
    return JSON.stringify({
      ok: false,
      error: "malformed tool render payload: " + String(error && error.message ? error.message : error),
    });
  }
  const key = String(name) + "\u0000" + String(scalars.toolCallId || "");
  let row = __pi_tool_render_rows.get(key);
  if (!row) {
    // `state` starts as a fresh mutable object because that is what
    // `tool-execution.ts:100` does (`this.rendererState = {}`), and a
    // renderer is allowed to write to it on the first call.
    row = { state: {}, lastComponent: undefined };
    __pi_tool_render_rows.set(key, row);
  }
  const context = {
    args: scalars.args,
    toolCallId: scalars.toolCallId,
    // `invalidate` cannot reach the host from inside a render — the host is
    // already on the frame path and re-renders every component each tick —
    // so this is the same no-op `tuiStub.requestRender` is, with the same
    // reasoning: calling it cannot buy the extension anything.
    invalidate: () => {},
    lastComponent: row.lastComponent,
    state: row.state,
    cwd: typeof scalars.cwd === "string" ? scalars.cwd : "",
    executionStarted: scalars.executionStarted === true,
    argsComplete: scalars.argsComplete === true,
    isPartial: scalars.isPartial === true,
    expanded: scalars.expanded === true,
    showImages: scalars.showImages === true,
    isError: scalars.isError === true,
  };
  let produced;
  try {
    if (slot === "result") {
      const result = payload && payload.result !== undefined ? payload.result : payload;
      const options =
        payload && payload.options !== undefined
          ? payload.options
          : { expanded: context.expanded, isPartial: context.isPartial };
      produced = renderer(result, options, __pi_render_theme, context);
    } else {
      produced = renderer(payload, __pi_render_theme, context);
    }
  } catch (error) {
    return JSON.stringify({
      ok: false,
      error: "renderer for tool " + String(name) + " threw: " + String(error && error.message ? error.message : error),
    });
  }
  if (!produced || typeof produced !== "object" || typeof produced.render !== "function") {
    return JSON.stringify({
      ok: false,
      error: "renderer for tool " + String(name) + " did not return a component with render(width)",
    });
  }
  row.lastComponent = produced;
  return JSON.stringify({
    ok: true,
    componentId: __pi_ui_register_component(produced),
    // `renderShell: "self"` travels with every renderer answer because the
    // shell decision belongs to the *declaration*, not to the slot: a tool
    // that owns its framing owns it for both the call and the result half.
    // Upstream reads it the same way (`tool-execution.ts:129
    // getRenderShell`), from the definition rather than from the component.
    renderShell: shellSpelling,
  });
}

/**
 * The markdown transformers, in registration order.
 *
 * Upstream keeps one slot per extension object (`loader.ts:348` stores the
 * fn on the extension; `runner.ts:639-641` flattens one per extension in
 * load order). An array in load order is the same sequence here: a
 * registration always belongs to the module currently being evaluated, and
 * `/reload` rebuilds the whole runtime, so the array starts empty every
 * time — there is no reload path that could accumulate stale entries.
 */
/**
 * Resolvers registered with `pi.registerToolRenderer`, in load order.
 * Same lifetime argument as the markdown transformers below: `/reload`
 * rebuilds the runtime, so the list starts empty every time.
 */
const __pi_tool_renderer_resolvers = [];

/** Run the resolver chain for one tool name; `base()` ends it. */
function __pi_resolve_tool_renderers(toolName, base) {
  const resolve = (index) =>
    index < __pi_tool_renderer_resolvers.length
      ? __pi_tool_renderer_resolvers[index](toolName, () => resolve(index + 1))
      : base();
  return resolve(0);
}

const __pi_markdown_transformers = [];

/**
 * Host → JS: apply every registered markdown transformer, in registration
 * order, to one markdown body.
 *
 * Upstream's contract (`markdown-transform.ts:24-39`) is reproduced exactly:
 * each transformer receives the *output of the previous one* and a plain
 * context object; a transformer that throws, or returns a non-string, keeps
 * the current markdown and the chain continues. A throw never propagates —
 * the render path calling this is painting a frame, and a broken
 * transformer must degrade to "untransformed body", never to a broken
 * message.
 *
 * @param {string} markdown the body to transform
 * @param {string} contextJson the `MarkdownTransformContext` scalars
 * @returns {string} the transformed markdown (or the input when the chain
 *   is empty or every transformer declined)
 */
function __pi_markdown_transform(markdown, contextJson) {
  let current = String(markdown ?? "");
  if (__pi_markdown_transformers.length === 0) {
    return current;
  }
  let context;
  try {
    context = typeof contextJson === "string" ? JSON.parse(contextJson) : contextJson || {};
  } catch (_error) {
    context = {};
  }
  for (const transformer of __pi_markdown_transformers) {
    try {
      const transformed = transformer(current, context);
      if (typeof transformed === "string") {
        current = transformed;
      }
    } catch (_error) {
      // Keep the current markdown and continue with the next transformer
      // (upstream swallows the throw identically).
    }
  }
  return current;
}

/**
 * Host → JS: how many transformers are registered.
 *
 * The adapter on the Rust side is built once, at load time — after every
 * extension has run, which is when upstream's runner snapshot would be
 * taken too. Reading the count through this global lets the adapter skip
 * the whole worker-thread round trip when no extension registered one,
 * which is the overwhelmingly common shape; a `0` here means the transform
 * path never crosses into JS at all.
 *
 * @returns {number} the registration count
 */
function __pi_markdown_transformer_count() {
  return __pi_markdown_transformers.length;
}

/**
 * Drop the per-row renderer state a finished tool call left behind.
 *
 * `__pi_tool_render_rows` would otherwise grow by one entry per tool call
 * for the life of the process, and the components it holds are the ones the
 * host has already stopped rendering. The host calls this when it retires
 * the call id.
 *
 * @param {string} name tool name
 * @param {string} toolCallId the provider's call id
 * @returns {boolean} whether a row was dropped
 */
function __pi_tool_render_release(name, toolCallId) {
  return __pi_tool_render_rows.delete(String(name) + "\u0000" + String(toolCallId || ""));
}

/**
 * Host → JS: run the handler an extension bound to a shortcut chord.
 *
 * `token` is the opaque string the host stored at registration time (it
 * never parses it), `ctxJson` the invocation envelope carrying the same
 * `mode` / `hasUI` / `cwd` / `projectTrusted` fields every other dispatch
 * envelope carries, so a shortcut handler sees the same `ctx` shape
 * upstream's `runner.ts:72-91` gives it.
 *
 * Always resolves, never rejects: a throwing handler is reported in the
 * envelope so the keypress cannot take the interactive loop down.
 *
 * @param {string} token
 * @param {string} ctxJson
 * @returns {Promise<string>} JSON envelope `{ ok, result?, error? }`.
 */
globalThis.__pi_invoke_shortcut = async function __pi_invoke_shortcut(token, ctxJson) {
  const entry = _pi.shortcuts.get(String(token));
  if (!entry || typeof entry.handler !== "function") {
    return JSON.stringify({ ok: false, error: "no handler registered for shortcut token" });
  }
  let envelope = {};
  try {
    envelope = typeof ctxJson === "string" ? JSON.parse(ctxJson) : ctxJson || {};
  } catch (_error) {
    envelope = {};
  }
  const ctx = buildCtx({
    mode: envelope._ctx_mode,
    hasUI: envelope._ctx_hasUI,
    cwd: envelope._ctx_cwd,
    projectTrusted: envelope._ctx_projectTrusted,
  });
  try {
    const result = await entry.handler(ctx);
    return JSON.stringify({ ok: true, result: result === undefined ? null : result });
  } catch (error) {
    return JSON.stringify({
      ok: false,
      error: String(error && error.message ? error.message : error),
    });
  }
};

/**
 * Build the `ui` sub-context. Each method either fires a host import
 * (notify) or returns a Promise that resolves when the host answers
 * (confirm / input / select). When `hasUI` is false, the Promise-based
 * methods return a sensible default (false / null / null) without
// ---------------------------------------------------------------------------
// Autocomplete provider chain (`ctx.ui.addAutocompleteProvider`).
//
// Upstream stacks wrappers on top of the built-in provider
// (`packages/coding-agent/src/modes/interactive/interactive-mode.ts:734-745`):
// each factory receives the provider it wraps and returns the wrapper, and
// the resulting chain's `triggerCharacters` are deduplicated into one table.
// The chain therefore lives *here*, in JS — the host only ever sees two
// things: the deduplicated trigger list, and a call into the chain head.
//
// The innermost link is the Rust `CombinedAutocompleteProvider`, which is not
// a JS value; it is exposed as `__pi_autocomplete_base_provider` and answers
// through the synchronous `host_ui_autocomplete` import.
//
// Provider callbacks may return a Promise (`getSuggestions` /
// `applyCompletion` / `shouldTriggerFileCompletion`): `_pi_autocomplete_call`
// then returns a Promise of the JSON envelope and the host awaits it. A
// rejection falls back to the built-in provider. See `__pi_autocomplete_invoke`.
// ---------------------------------------------------------------------------

/** Registered `(current) => provider` factories, in registration order. */
const __pi_autocomplete_wrappers = [];
/** The current chain head, or `null` before the first rebuild. */
let __pi_autocomplete_provider = null;
/** Warn once when a factory throws or returns an unusable provider. */
let __pi_autocomplete_warned_factory = false;

/** A never-aborted signal — upstream providers read `options.signal.aborted`. */
const __pi_autocomplete_signal = (() => {
  try {
    return new AbortController().signal;
  } catch (_error) {
    return Object.freeze({
      aborted: false,
      addEventListener: () => {},
      removeEventListener: () => {},
    });
  }
})();

/** Call the `host_ui_autocomplete` import; never throws. */
function __pi_autocomplete_host(op, payload) {
  if (typeof globalThis.host_ui_autocomplete !== "function") return { ok: false };
  try {
    const raw = globalThis.host_ui_autocomplete(String(op), JSON.stringify(payload || {}));
    return typeof raw === "string" ? JSON.parse(raw) : { ok: false };
  } catch (_error) {
    return { ok: false };
  }
}

/** The built-in provider, as the object a wrapper receives as `current`. */
const __pi_autocomplete_base_provider = {
  getSuggestions(lines, cursorLine, cursorCol, options) {
    const reply = __pi_autocomplete_host("baseGetSuggestions", {
      lines: Array.isArray(lines) ? lines : [],
      cursorLine: Number(cursorLine) || 0,
      cursorCol: Number(cursorCol) || 0,
      force: !!(options && options.force),
    });
    if (!reply.ok) return null;
    return reply.suggestions == null ? null : reply.suggestions;
  },
  applyCompletion(lines, cursorLine, cursorCol, item, prefix) {
    const reply = __pi_autocomplete_host("baseApplyCompletion", {
      lines: Array.isArray(lines) ? lines : [],
      cursorLine: Number(cursorLine) || 0,
      cursorCol: Number(cursorCol) || 0,
      item: item || { value: "", label: "" },
      prefix: typeof prefix === "string" ? prefix : "",
    });
    if (!reply.ok || !reply.completion) {
      // No built-in adapter: keep the buffer as it was rather than guessing.
      return {
        lines: Array.isArray(lines) ? lines.slice() : [],
        cursorLine: Number(cursorLine) || 0,
        cursorCol: Number(cursorCol) || 0,
      };
    }
    return reply.completion;
  },
  shouldTriggerFileCompletion(lines, cursorLine, cursorCol) {
    const reply = __pi_autocomplete_host("baseShouldTriggerFileCompletion", {
      lines: Array.isArray(lines) ? lines : [],
      cursorLine: Number(cursorLine) || 0,
      cursorCol: Number(cursorCol) || 0,
    });
    return reply.ok ? reply.value !== false : true;
  },
};

/** Warn once through the host's `ctx.ui.notify` channel. */
function __pi_autocomplete_warn(message) {
  if (typeof globalThis.host_ui_notify !== "function") return;
  try {
    globalThis.host_ui_notify("ctx.ui.addAutocompleteProvider: " + message, "warning");
  } catch (_error) {
    // Notify is fire-and-forget.
  }
}

/** Whether `value` is thenable — the phase-1 unsupported shape. */
function __pi_autocomplete_is_thenable(value) {
  return (
    !!value &&
    (typeof value === "object" || typeof value === "function") &&
    typeof value.then === "function"
  );
}

/**
 * Rebuild the chain from the registered factories and return its deduplicated
 * trigger characters (upstream `provider.triggerCharacters = [...new
 * Set(triggerCharacters)]`).
 *
 * Idempotent: re-running it after the host installs the built-in provider is
 * how the first delegation starts working, and it is what a late
 * `addAutocompleteProvider` triggers.
 */
function __pi_autocomplete_rebuild() {
  let provider = __pi_autocomplete_base_provider;
  const collected = [];
  for (const factory of __pi_autocomplete_wrappers) {
    let next;
    try {
      next = factory(provider);
    } catch (error) {
      if (!__pi_autocomplete_warned_factory) {
        __pi_autocomplete_warned_factory = true;
        __pi_autocomplete_warn(
          "a provider factory threw and was skipped: " +
            String(error && error.message ? error.message : error),
        );
      }
      continue;
    }
    if (!next || typeof next.getSuggestions !== "function") {
      if (!__pi_autocomplete_warned_factory) {
        __pi_autocomplete_warned_factory = true;
        __pi_autocomplete_warn("a provider factory did not return a provider with getSuggestions()");
      }
      continue;
    }
    provider = next;
    const declared = Array.isArray(provider.triggerCharacters) ? provider.triggerCharacters : [];
    for (const character of declared) collected.push(character);
  }
  const deduped = Array.from(new Set(collected));
  // Best-effort mirror of upstream's assignment; a frozen provider object
  // makes this a no-op, and the host-side table (this return value) is the one
  // the editor actually reads.
  try {
    provider.triggerCharacters = deduped;
  } catch (_error) {
    // Ignore: the editor reads the deduplicated list from this function.
  }
  __pi_autocomplete_provider = provider;
  return deduped;
}

/**
 * Register one wrapper factory and notify the host that the chain changed.
 *
 * Upstream runs `setupAutocompleteProvider()` immediately; this port rebuilds
 * immediately *and* bumps the host's generation counter so an interactive loop
 * that is already running re-installs the provider with the new trigger
 * table.
 */
function __pi_autocomplete_register(factory) {
  if (typeof factory !== "function") {
    throw new TypeError("ctx.ui.addAutocompleteProvider: factory must be a function");
  }
  __pi_autocomplete_wrappers.push(factory);
  __pi_autocomplete_rebuild();
  __pi_autocomplete_host("register", { count: __pi_autocomplete_wrappers.length });
}

/**
 * Invoke the chain head for one autocomplete op.
 *
 * `op` is `getSuggestions` / `applyCompletion` / `shouldTriggerFileCompletion`;
 * `payload` carries the buffer snapshot plus, for `applyCompletion`, the item
 * and prefix. The return value is the *inner* result of the op (the raw
 * provider return), not yet an envelope.
 *
 * A callback may return a Promise: the result is then a Promise of the inner
 * result, which `_pi_autocomplete_call` hands to the host as a Promise
 * of the envelope. A rejection falls back to the built-in provider so the
 * user still gets the built-in behaviour rather than an empty dropdown.
 */
function __pi_autocomplete_invoke(op, payload) {
  const provider = __pi_autocomplete_provider;
  const lines = Array.isArray(payload.lines) ? payload.lines : [];
  const cursorLine = Number(payload.cursorLine) || 0;
  const cursorCol = Number(payload.cursorCol) || 0;
  if (op === "shouldTriggerFileCompletion") {
    if (!provider || typeof provider.shouldTriggerFileCompletion !== "function") return true;
    let value;
    try {
      value = provider.shouldTriggerFileCompletion(lines, cursorLine, cursorCol);
    } catch (_error) {
      return __pi_autocomplete_base_provider.shouldTriggerFileCompletion(
        lines,
        cursorLine,
        cursorCol,
      );
    }
    if (__pi_autocomplete_is_thenable(value)) {
      // Promise-returning callback: the host awaits the chain (see
      // `_pi_autocomplete_call`). A rejection falls back to the built-in.
      return value.then(
        (resolved) => resolved !== false,
        () =>
          __pi_autocomplete_base_provider.shouldTriggerFileCompletion(lines, cursorLine, cursorCol),
      );
    }
    return value !== false;
  }

  if (op === "applyCompletion") {
    const delegate = () =>
      __pi_autocomplete_base_provider.applyCompletion(
        lines,
        cursorLine,
        cursorCol,
        payload.item,
        payload.prefix,
      );
    if (!provider || typeof provider.applyCompletion !== "function") {
      return delegate();
    }
    let value;
    try {
      value = provider.applyCompletion(lines, cursorLine, cursorCol, payload.item, payload.prefix);
    } catch (_error) {
      return delegate();
    }
    // A completion has to carry the rewritten buffer; anything else would
    // blank the draft, so it is treated as "the wrapper declined" and the
    // built-in rewrite is used instead.
    const accept = (completion) =>
      !completion || typeof completion !== "object" || !Array.isArray(completion.lines)
        ? delegate()
        : completion;
    if (__pi_autocomplete_is_thenable(value)) return value.then(accept, () => delegate());
    return accept(value);
  }

  // `getSuggestions`
  const options = { signal: __pi_autocomplete_signal, force: !!payload.force };
  if (!provider || typeof provider.getSuggestions !== "function") {
    return __pi_autocomplete_base_provider.getSuggestions(lines, cursorLine, cursorCol, options);
  }
  let value;
  try {
    value = provider.getSuggestions(lines, cursorLine, cursorCol, options);
  } catch (_error) {
    return __pi_autocomplete_base_provider.getSuggestions(lines, cursorLine, cursorCol, options);
  }
  if (__pi_autocomplete_is_thenable(value)) {
    return value.then(
      (resolved) => (resolved == null ? null : resolved),
      () => __pi_autocomplete_base_provider.getSuggestions(lines, cursorLine, cursorCol, options),
    );
  }
  return value == null ? null : value;
}

/** Normalise a `getSuggestions` return value into the wire shape. */
function __pi_autocomplete_suggestions(value) {
  if (!value || typeof value !== "object") return null;
  const items = Array.isArray(value.items) ? value.items : [];
  if (items.length === 0) return null;
  return {
    items: items.map((item) => {
      const rawValue = item && item.value != null ? item.value : "";
      const rawLabel = item && item.label != null ? item.label : rawValue;
      const entry = { value: String(rawValue), label: String(rawLabel) };
      if (item && item.description != null) entry.description = String(item.description);
      return entry;
    }),
    prefix: typeof value.prefix === "string" ? value.prefix : "",
  };
}

/**
 * Rust-side entry point: `_pi_autocomplete_call(op, payloadJson)`.
 *
 * Answers a plain JSON string when every callback is synchronous, or a
 * Promise of one when a provider callback returned a Promise. The host
 * awaits either shape (`JsExtensionHost::autocomplete_call`); the editor's
 * synchronous provider reaches it through a bounded blocking bridge.
 *
 * @param {string} op
 * @param {string} payloadJson
 * @returns {string}
 */
globalThis._pi_autocomplete_call = function _pi_autocomplete_call(op, payloadJson) {
  let payload = {};
  try {
    payload = payloadJson == null || payloadJson === "" ? {} : JSON.parse(payloadJson);
  } catch (_error) {
    payload = {};
  }
  const name = String(op);
  if (name === "rebuild") {
    const triggerCharacters = __pi_autocomplete_rebuild();
    return JSON.stringify({
      ok: true,
      registered: __pi_autocomplete_wrappers.length > 0,
      triggerCharacters: triggerCharacters,
    });
  }
  const failure = (error) =>
    JSON.stringify({
      ok: false,
      error: String(error && error.message ? error.message : error),
    });
  // `invoke` answers a plain value, or a Promise of one when a provider
  // callback is async; the envelope is built either way, and the host awaits
  // a Promise reply.
  const reply = (invoked, build) => {
    if (__pi_autocomplete_is_thenable(invoked)) {
      return invoked.then((value) => {
        try {
          return build(value);
        } catch (error) {
          return failure(error);
        }
      }, failure);
    }
    return build(invoked);
  };
  try {
    if (name === "getSuggestions") {
      return reply(__pi_autocomplete_invoke("getSuggestions", payload), (raw) =>
        JSON.stringify({ ok: true, suggestions: __pi_autocomplete_suggestions(raw) }),
      );
    }
    if (name === "applyCompletion") {
      return reply(__pi_autocomplete_invoke("applyCompletion", payload), (completion) => {
        const safe = completion && typeof completion === "object" ? completion : {};
        return JSON.stringify({
          ok: true,
          completion: {
            lines: Array.isArray(safe.lines) ? safe.lines.map((line) => String(line)) : [],
            cursorLine: Number(safe.cursorLine) || 0,
            cursorCol: Number(safe.cursorCol) || 0,
          },
        });
      });
    }
    if (name === "shouldTriggerFileCompletion") {
      return reply(__pi_autocomplete_invoke("shouldTriggerFileCompletion", payload), (value) =>
        JSON.stringify({ ok: true, value: value !== false }),
      );
    }
  } catch (error) {
    return failure(error);
  }
  return JSON.stringify({ ok: false, error: "unknown autocomplete op " + name });
};

/**
 * Build the `ui` sub-context. Each method either fires a host import
 * (notify) or returns a Promise that resolves when the host answers
 * (confirm / input / select). When `hasUI` is false, the Promise-based
 * methods return a sensible default (false / null / null) without
 * contacting the host.
 */
function makeUiContext(hasUI) {
  // One pull so an extension that reads the palette or the terminal size
  // during registration — before any frame has been drawn — already
  // sees the host's values.
  __pi_environment_refresh();

  /**
   * Non-interactive modes (print / rpc / no TTY) answer a UI request
   * immediately instead of blocking the caller. Emit a warning notify
   * so the denial is visible to the user and to the extension instead
   * of being silent — an RPC client must never see a UI request hang.
   */
  function reportDenied(kind, title) {
    if (typeof globalThis.host_ui_notify !== "function") {
      return;
    }
    try {
      globalThis.host_ui_notify(
        "ctx.ui." + kind + (title ? " (\"" + String(title) + "\")" : "") +
          " denied: no interactive UI in this mode",
        "warning",
      );
    } catch (_e) {
      // Swallow — notify is fire-and-forget.
    }
  }
  const warnedKinds = {};
  function reportUnsupported(kind) {
    if (warnedKinds[kind]) return;
    warnedKinds[kind] = true;
    if (typeof globalThis.host_ui_notify !== "function") return;
    try {
      globalThis.host_ui_notify(
        "ctx.ui." + kind + " is not available in the pi extension host: it has no widget or render channel",
        "warning",
      );
    } catch (_e) {
      // Swallow — notify is fire-and-forget.
    }
  }
  const ui = {
    theme: __pi_render_theme,
    notify(message, level) {
      if (typeof globalThis.host_ui_notify === "function") {
        try {
          globalThis.host_ui_notify(String(message), String(level || "info"));
        } catch (_e) {
          // Swallow — host notify is fire-and-forget.
        }
      }
    },
    async confirm(title, body) {
      if (!hasUI || typeof globalThis.host_ui_confirm !== "function") {
        reportDenied("confirm", title);
        return false;
      }
      try {
        const out = await globalThis.host_ui_confirm(String(title), String(body));
        return Boolean(out);
      } catch (_e) {
        return false;
      }
    },
    async input(title, placeholder) {
      if (!hasUI || typeof globalThis.host_ui_input !== "function") {
        reportDenied("input", title);
        return null;
      }
      try {
        const out = await globalThis.host_ui_input(String(title), placeholder == null ? "" : String(placeholder));
        return typeof out === "string" ? out : null;
      } catch (_e) {
        return null;
      }
    },
    async select(title, options) {
      if (!hasUI || typeof globalThis.host_ui_select !== "function") {
        reportDenied("select", title);
        return null;
      }
      const opts = Array.isArray(options) ? options.map((o) => String(o)) : [];
      try {
        const out = await globalThis.host_ui_select(String(title), JSON.stringify(opts));
        return typeof out === "string" ? out : null;
      } catch (_e) {
        return null;
      }
    },
    /**
     * `ctx.ui.editor(title, prefill?)` — multi-line text entry
     * (`types.ts`, `showExtensionEditor`). Resolves the submitted text, or
     * `undefined` when the user cancels (upstream's own cancel value).
     *
     * Interactive: a multi-line editor component mounted through the same
     * `custom()` region the TS editor swaps in (`__pi_ui_make_editor_component`).
     * A host with a UI but no regions (RPC/print with a UI channel) falls
     * back to a single-line `input` prompt carrying the prefill as its
     * placeholder, so the client can still answer. No UI at all denies and
     * resolves `undefined`.
     */
    async editor(title, prefill) {
      const heading = title === undefined || title === null ? "" : String(title);
      const initial = prefill === undefined || prefill === null ? "" : String(prefill);
      if (hasUI && typeof globalThis.host_ui_region === "function") {
        const answer = await ui.custom((_tui, theme, _keybindings, done) =>
          __pi_ui_make_editor_component(
            heading,
            initial,
            theme,
            (value) => done({ value: String(value) }),
            () => done(null),
          ),
        );
        return answer && typeof answer.value === "string" ? answer.value : undefined;
      }
      if (hasUI && typeof globalThis.host_ui_input === "function") {
        try {
          const out = await globalThis.host_ui_input(heading, initial);
          return typeof out === "string" ? out : undefined;
        } catch (_e) {
          return undefined;
        }
      }
      reportDenied("editor", heading);
      return undefined;
    },

    /**
     * Set (or clear, with `undefined`) a persistent status line owned by this
     * extension. Upstream draws every status as one extra footer row
     * (`packages/coding-agent/src/modes/interactive/components/footer.ts:243-251`),
     * sorted by key; the host keeps the canonical map and the TUI renders it.
     */
    /**
     * `ctx.ui.onTerminalInput(handler)` (`types.ts:147`) — observe or claim
     * raw terminal input while interactive. Returns the unsubscribe function
     * upstream returns, so a handler installed for one flow can be taken back
     * without disturbing the others (`pi-subagents` wraps one around a single
     * slash command).
     *
     * The handlers live in the session-scoped list above, not on this object:
     * the `ctx` is rebuilt per handler call, and an input listener that
     * vanished with it would never fire.
     */
    onTerminalInput(handler) {
      if (typeof handler !== "function") {
        throw new TypeError("ctx.ui.onTerminalInput: handler must be a function");
      }
      __pi_terminal_input_handlers.push(handler);
      __pi_terminal_input_notify();
      let active = true;
      return () => {
        // Idempotent: upstream's unsubscribe is safe to call twice
        // (`pi-subagents` calls it from both a `finally` and a shutdown
        // path), and a second call must not remove someone else's handler.
        if (!active) return;
        active = false;
        const index = __pi_terminal_input_handlers.indexOf(handler);
        if (index !== -1) __pi_terminal_input_handlers.splice(index, 1);
        __pi_terminal_input_notify();
      };
    },
    setStatus(key, text) {
      const name = String(key);
      if (text === undefined || text === null) {
        __pi_ui_statuses.delete(name);
        regionCall("setStatus", { key: name, text: null });
        return;
      }
      const value = String(text);
      __pi_ui_statuses.set(name, value);
      regionCall("setStatus", { key: name, text: value });
    },

    /**
     * Set the terminal window/tab title (upstream's `ctx.ui.setTitle`,
     * `interactive-mode.ts:2443` → `Terminal.setTitle`, OSC 0 at
     * `terminal.ts:520`). The value is stringified like upstream's template
     * literal would, and the host sanitises control characters before the
     * sequence reaches the terminal. Upstream has no "restore" call, so a
     * later session change is what replaces the title again.
     */
    setTitle(title) {
      if (!regionsAvailable("setTitle")) return;
      regionCall("setTitle", { title: String(title) });
    },

    // --- Region / overlay surface ---------------------------------------
    // The Rust TUI owns header / footer / widget / editor regions and the
    // overlay stack; these methods register a JS component and forward the
    // mutation through `host_ui_region`. Without a UI (or without a region
    // host) they deny / warn exactly like `confirm` does.

    /**
     * Install (or, with `null` / `undefined`, clear) the widget registered
     * under `key`. `content` is either the upstream `string[]` shorthand or a
     * factory `(tui, theme) => Component`.
     */
    setWidget(key, content, options) {
      const placement =
        options && options.placement === "belowEditor" ? "belowEditor" : "aboveEditor";
      // Upstream wraps a `string[]` in `Text(line, 1, 0)` rows and caps it at
      // MAX_WIDGET_LINES (10) with a muted truncation row
      // (`interactive-mode.ts:2420-2430`).
      const source = Array.isArray(content)
        ? (function () {
            const rows = content.slice(0, 10).map((line) => " " + String(line));
            if (content.length > 10) rows.push(" " + ui.theme.fg("muted", "... (widget truncated)"));
            return rows;
          })()
        : content;
      const component = normalizeRegionComponent("setWidget", source, [tuiStub, ui.theme]);
      installRegion("setWidget", "setWidget", component, {
        key: String(key),
        placement: placement,
      });
    },

    /** Install (or clear) the header region from a `(tui, theme) => Component` factory. */
    setHeader(factory) {
      const component = normalizeRegionComponent("setHeader", factory, [tuiStub, ui.theme]);
      installRegion("setHeader", "setHeader", component);
    },

    /** Install (or clear) the footer region from a `(tui, theme, data) => Component` factory. */
    setFooter(factory) {
      const component = normalizeRegionComponent("setFooter", factory, [
        tuiStub,
        ui.theme,
        __pi_footer_data_stub,
      ]);
      installRegion("setFooter", "setFooter", component);
    },

    /**
     * Install (or clear) the editor-region component from a
     * `(tui, theme, keys) => Component` factory.
     *
     * The factory itself is kept in `__pi_ui_editor_factory` because
     * upstream's `getEditorComponent()` hands the *function* back
     * (`types.ts:265`), not the component it produced. Only the host may
     * hold the component — it is what gets rendered — so the identity an
     * extension can compare against lives here.
     */
    setEditorComponent(factory) {
      const component = normalizeRegionComponent("setEditorComponent", factory, [
        tuiStub,
        ui.theme,
        keybindingsStub,
      ]);
      // An SDK `Editor` / `CustomEditor` instance is a value buffer with no
      // key handling behind it, so letting it *replace* the composer would
      // swap a working input box for one that cannot submit anything.
      // Bind it to the host composer instead — `getText` / `setText` /
      // `addToHistory` then read and write the real draft and the host
      // keeps its own editor, exactly what upstream achieves by copying
      // `onSubmit` / `setText` onto the extension's editor
      // (`interactive-mode.ts:2647-2680`). A component that is only a
      // `render(width)` object — a wrapper decorating the editor, or a
      // plain `string[]` — keeps the replace path.
      if (component instanceof Editor) {
        if (!installRegion("setEditorComponent", "setEditorComponent", null)) return;
        component.__piBindHost({
          getText: () => {
            const state = __pi_ui_interactive();
            return state === null ? "" : state.editorText;
          },
          setText: (text) => regionCall("setEditorText", { text: String(text) }),
          addToHistory: (text) => regionCall("editorHistory", { text: String(text) }),
        });
        __pi_ui_editor_factory =
          typeof factory === "function" ? factory : null;
        return;
      }
      if (!installRegion("setEditorComponent", "setEditorComponent", component)) return;
      __pi_ui_editor_factory =
        component === null ? null : typeof factory === "function" ? factory : null;
    },

    /**
     * The factory installed by the last `setEditorComponent` call, or
     * `undefined` when the built-in editor is in use
     * (`ctx.ui.getEditorComponent`).
     *
     * Answered from this side's own record rather than from the host's
     * published token, because every install *and* every clear arrives
     * through `setEditorComponent` — so this record is already exactly
     * "what the editor is set to", and reading it the same way upstream
     * does (the store that `app.setEditorComponent` writes) is what makes
     * a getter immediately after a setter return the right answer. Gating
     * on the host's token instead would answer `undefined` for the one
     * tick before the TUI applies the queued install, which is the call
     * pattern extensions actually write.
     *
     * A host that cannot render an editor never records one:
     * `installRegion` returns `false` without a region surface, and
     * `setEditorComponent` leaves the record alone.
     */
    getEditorComponent() {
      return __pi_ui_editor_factory === null ? undefined : __pi_ui_editor_factory;
    },

    /**
     * The draft currently in the composer (`ctx.ui.getEditorText`).
     *
     * A synchronous `string` upstream, so it cannot be a round trip: the
     * value comes from the snapshot the frame loop published. An
     * unpublished host answers `""`, which is the empty draft.
     */
    getEditorText() {
      const state = __pi_ui_interactive();
      return state === null ? "" : state.editorText;
    },

    /** Whether tool result blocks are expanded (`ctx.ui.getToolsExpanded`). */
    getToolsExpanded() {
      const state = __pi_ui_interactive();
      return state !== null && state.toolsExpanded;
    },

    /**
     * Every installed theme as `{ name, path }` (`ctx.ui.getAllThemes`).
     *
     * `path` is `undefined` for a built-in, which is upstream's own type
     * (`types.ts:271`) rather than an empty string.
     */
    getAllThemes() {
      const state = __pi_ui_interactive();
      return state === null ? [] : state.themes;
    },

    /**
     * Look a theme up by name without switching to it
     * (`ctx.ui.getTheme`).
     *
     * Upstream returns a `Theme` object; this host's `Theme` *is* the
     * palette view, so the live one is the only honest answer — and it is
     * the right one, because the App resolves a name into that same
     * palette. A name the host does not have answers `undefined`, matching
     * upstream's `Theme | undefined`.
     */
    getTheme(name) {
      const wanted = String(name);
      const state = __pi_ui_interactive();
      if (state === null) return undefined;
      for (const theme of state.themes) {
        if (theme.name === wanted) return ui.theme;
      }
      return undefined;
    },

    /**
     * Stack a provider on top of the built-in one.
     *
     * The factory receives the provider it wraps (`current`) and returns the
     * wrapper; upstream `addAutocompleteProvider`
     * (`packages/coding-agent/src/extensions/types.ts`). Callbacks may return
     * a Promise; the host awaits it.
     */
    addAutocompleteProvider(factory) {
      __pi_autocomplete_register(factory);
    },

    /**
     * Run a full-screen / overlay component.
     *
     * Returns a thenable *handle*: `await` it for the upstream
     * `Promise<T>` behaviour, or call `handle.resolve(value)` / `close()` /
     * `isVisible()` directly, mirroring upstream's `CustomHandle`.
     */
    custom(factory, options) {
      const opts = options || {};
      const state = { closed: false, visible: true, session: 0, result: undefined };
      const overlayOptionsSnapshot = { nonCapturing: false };
      const overlayState = function () {
        const interactive = __pi_ui_interactive();
        if (!interactive || !state.session) return null;
        return interactive.overlays.find((entry) => entry.session === state.session) || null;
      };
      let settle;
      const promise = new Promise((resolve) => {
        settle = resolve;
      });
      const handle = {
        id: 0,
        isVisible() {
          return !state.closed && state.visible;
        },
        setVisible(next) {
          state.visible = Boolean(next);
          if (state.session) {
            regionCall("customSetVisible", { session: state.session, visible: state.visible });
          }
          return state.visible;
        },
        // `OverlayHandle` (`packages/tui/src/tui.ts:309`) names.
        hide() {
          handle.resolve(undefined);
        },
        setHidden(hidden) {
          handle.setVisible(!hidden);
        },
        isHidden() {
          return state.closed || !state.visible;
        },
        // Real focus semantics: the host keeps an overlay stack with a focus
        // order. `focus()` raises this overlay and gives it input,
        // `unfocus()` hands focus to the next visible capturing overlay or
        // back to the editor (the optional `{ target }` is ignored: host
        // focus targets are overlays and the editor only).
        focus() {
          if (state.session && !state.closed) regionCall("customFocus", { session: state.session });
        },
        unfocus(_options) {
          if (state.session && !state.closed) regionCall("customUnfocus", { session: state.session });
        },
        isFocused() {
          if (state.closed || !state.visible) return false;
          const published = overlayState();
          if (published) return published.focused === true;
          return !overlayOptionsSnapshot.nonCapturing;
        },
        getBounds() {
          if (state.closed || !state.visible) return undefined;
          const published = overlayState();
          if (!published || !Array.isArray(published.bounds)) return undefined;
          const [row, col, width, height] = published.bounds;
          return { row, col, width, height };
        },
        resolve(result) {
          if (state.closed) return;
          state.closed = true;
          state.result = result === undefined ? null : result;
          if (state.session) {
            regionCall("customClose", { session: state.session, result: state.result });
          }
          settle(result === undefined ? undefined : result);
          // Whoever awaits the handle (a command handler parked on
          // `await ctx.ui.custom(...)`) continues on a microtask. `resolve`
          // usually runs inside a component's `handleInput` call, after which
          // the host's async driver is idle, so ask it to poll or the
          // continuation never runs.
          regionCall("wake", {});
        },
        close() {
          handle.resolve(undefined);
        },
        done(result) {
          handle.resolve(result);
        },
        then(onFulfilled, onRejected) {
          return promise.then(onFulfilled, onRejected);
        },
        catch(onRejected) {
          return promise.catch(onRejected);
        },
        finally(onFinally) {
          return promise.finally(onFinally);
        },
      };
      if (typeof factory !== "function" || !regionsAvailable("custom")) {
        queueMicrotask(() => handle.resolve(undefined));
        return handle;
      }
      Promise.resolve()
        .then(() => factory(tuiStub, ui.theme, keybindingsStub, (result) => handle.resolve(result)))
        .then((component) => {
          // The factory is asynchronous, so `done(...)` can win the race: a
          // session that closed before it opened never touches the host (the
          // handle already carries the result), and there is nothing to
          // dispose because the component was never registered.
          if (state.closed) return;
          if (!component || typeof component.render !== "function") {
            reportRegionError(
              "custom",
              new Error("factory did not return a component with render(width)"),
            );
            handle.resolve(undefined);
            return;
          }
          const componentId = __pi_ui_register_component(component);
          if (!componentId) {
            handle.resolve(undefined);
            return;
          }
          // `overlayOptions` may be a function (`OverlayOptions | () => OverlayOptions`,
          // `types.ts:224`); the port places the overlay once, so it is
          // evaluated once. `SizeValue` percentages ("50%") resolve against
          // the terminal size, as upstream's `parseSizeValue` does.
          let overlayOptions = {};
          try {
            overlayOptions =
              (typeof opts.overlayOptions === "function" ? opts.overlayOptions() : opts.overlayOptions) || {};
          } catch (error) {
            reportRegionError("custom", error);
          }
          const sizeValue = function (value, reference) {
            if (typeof value === "number") return value;
            const match = typeof value === "string" ? /^(\d+(?:\.\d+)?)%$/.exec(value) : null;
            return match ? Math.floor((reference * parseFloat(match[1])) / 100) : null;
          };
          const margin = overlayOptions.margin;
          overlayOptionsSnapshot.nonCapturing = overlayOptions.nonCapturing === true;
          if (typeof overlayOptions.visible === "function") {
            __pi_ui_overlay_visible.set(componentId, overlayOptions.visible);
          }
          const positionValue = function (value) {
            return typeof value === "number" || typeof value === "string" ? value : null;
          };
          const opened = regionCall("customOpen", {
            componentId: componentId,
            overlay: opts.overlay === true,
            width: sizeValue(overlayOptions.width, __pi_terminal_view.columns),
            maxHeight: sizeValue(overlayOptions.maxHeight, __pi_terminal_view.rows),
            anchor: typeof overlayOptions.anchor === "string" ? overlayOptions.anchor : null,
            // A number applies to all four sides; an object is per edge.
            margin:
              typeof margin === "number"
                ? margin
                : margin && typeof margin === "object"
                  ? {
                      top: margin.top | 0,
                      right: margin.right | 0,
                      bottom: margin.bottom | 0,
                      left: margin.left | 0,
                    }
                  : 0,
            offsetX: typeof overlayOptions.offsetX === "number" ? overlayOptions.offsetX : 0,
            offsetY: typeof overlayOptions.offsetY === "number" ? overlayOptions.offsetY : 0,
            minWidth: typeof overlayOptions.minWidth === "number" ? overlayOptions.minWidth : null,
            row: positionValue(overlayOptions.row),
            col: positionValue(overlayOptions.col),
            nonCapturing: overlayOptions.nonCapturing === true,
          });
          if (!opened || !opened.ok || typeof opened.session !== "number") {
            __pi_ui_dispose_component(componentId);
            handle.resolve(undefined);
            return;
          }
          state.session = opened.session;
          handle.id = opened.session;
          // Upstream calls `options.onHandle(overlayHandle)` once the overlay
          // is shown (`interactive-mode.ts:3030`). The handle carries the TUI
          // `OverlayHandle` names next to the port's own.
          if (typeof opts.onHandle === "function") {
            try {
              opts.onHandle(handle);
            } catch (error) {
              reportRegionError("custom", error);
            }
          }
        })
        .catch((error) => {
          reportRegionError("custom", error);
          if (!state.closed) handle.resolve(undefined);
        });
      // The factory above runs on a microtask, and the host only re-polls its
      // async driver when a Rust-side task is pushed. Ask it to poll now so an
      // idle TUI opens the overlay instead of waiting for the next awaited
      // host call to drain the job queue.
      regionCall("wake", {});
      return handle;
    },
  };

  // Stand-ins for the upstream `tui` / `keybindings` objects a region
  // factory receives. `footerData` is a live query channel over
  // session-scoped state (see `__pi_footer_data_stub`).
  //
  // `requestRender` stays a no-op because the host re-renders every frame
  // regardless — calling it cannot buy an extension anything, and
  // `setFocus` has no equivalent here: focus is the host's, and a region
  // component is not part of the focus chain.
  const tuiStub = Object.freeze({
    requestRender: () => {},
    setFocus: () => {},
    get terminal() {
      return __pi_terminal_view;
    },
  });
  // The real table, not a placeholder. `keybinding` is the keybinding's
  // *name* (`"editor.submit"`), and `matches` answers "does this input
  // match any key bound to it" — the same two questions upstream's
  // `KeybindingsManager` answers (`keybindings.ts:270,278`). The lookup
  // goes through `__pi_keybinding_host`, the same bridge `keyText` uses,
  // so an extension and a status-line hint can never disagree about what
  // is bound.
  const keybindingsStub = Object.freeze({
    matches: (data, keybinding) => {
      const keys = __pi_keybinding_host(keybinding);
      if (keys === null) return false;
      for (const key of keys) {
        if (__pi_sdk_matches_key(data, key)) return true;
      }
      return false;
    },
    getKeys: (keybinding) => __pi_keybinding_host(keybinding) ?? [],
  });

  /** Call the `host_ui_region` import; never throws. */
  function regionCall(op, payload) {
    if (typeof globalThis.host_ui_region !== "function") return { ok: false };
    try {
      const raw = globalThis.host_ui_region(String(op), JSON.stringify(payload || {}));
      return typeof raw === "string" ? JSON.parse(raw) : { ok: false };
    } catch (_error) {
      return { ok: false };
    }
  }

  /** Whether the real region surface exists; otherwise deny like `confirm` does. */
  function regionsAvailable(kind) {
    if (hasUI && typeof globalThis.host_ui_region === "function") return true;
    reportDenied(kind);
    return false;
  }

  /** Surface a component failure without throwing into the extension. */
  function reportRegionError(kind, error) {
    const message = String(error && error.message ? error.message : error);
    if (typeof globalThis.host_ui_notify === "function") {
      try {
        globalThis.host_ui_notify("ctx.ui." + kind + " failed: " + message, "warning");
      } catch (_error2) {
        // ignore
      }
    }
  }

  /**
   * Normalise the three shapes `content` can take — `string[]`, a factory or
   * an already-built component — into a component object (or `null` to clear).
   */
  function normalizeRegionComponent(kind, content, args) {
    if (content === undefined || content === null) return null;
    if (Array.isArray(content)) {
      return { render: () => content.map((line) => String(line)) };
    }
    if (typeof content === "function") {
      let produced;
      try {
        produced = content.apply(null, args);
      } catch (error) {
        reportRegionError(kind, error);
        return null;
      }
      if (!produced || typeof produced.render !== "function") {
        reportRegionError(kind, new Error("factory did not return a component with render(width)"));
        return null;
      }
      return produced;
    }
    if (typeof content.render === "function") return content;
    return null;
  }

  /** Register `component` and forward the region mutation to the host. */
  function installRegion(kind, op, component, extra) {
    if (!regionsAvailable(kind)) return false;
    let componentId = 0;
    if (component !== null) {
      componentId = __pi_ui_register_component(component);
      if (!componentId) {
        reportRegionError(kind, new Error("component must have render(width)"));
        return false;
      }
    }
    regionCall(op, Object.assign({ componentId: componentId }, extra || {}));
    return true;
  }

  // Reserved `__`-prefixed status keys are the host's transport for these
  // configuration setters, mirroring `UiRegionHost`'s default methods in
  // `crates/pi-extensions/src/host.rs`. Each is a `setStatus` write on a key
  // the footer never paints: the App claims it
  // (`App::apply_reserved_status`) and drives live state instead. They are
  // deliberately kept out of `__pi_ui_statuses` — that map is the extension
  // status surface a custom footer reads, and a transport key has no business
  // appearing in it.
  function reservedStatus(key, text) {
    regionCall("setStatus", { key: key, text: text == null ? null : String(text) });
  }
  // setWorkingMessage(message?) — `app.workingMessage`
  // (`interactive-mode.ts:2319-2324`). An omitted message restores the
  // `"Working"` default.
  ui.setWorkingMessage = (message) => {
    reservedStatus("__working_message", message == null ? null : String(message));
  };
  // setWorkingVisible(visible) — `app.workingVisible`
  // (`interactive-mode.ts:2326-2330`). Only an explicit `false` hides the row,
  // so an extension passing a non-boolean cannot blank it by accident.
  ui.setWorkingVisible = (visible) => {
    reservedStatus("__working_visible", visible === false ? "false" : "true");
  };
  // setHiddenThinkingLabel(label?) — `app.hiddenThinkingLabel`
  // (`interactive-mode.ts:2338-2341`). An omitted label restores the
  // `"Thinking..."` default (`label ?? defaultHiddenThinkingLabel`).
  ui.setHiddenThinkingLabel = (label) => {
    reservedStatus("__hidden_thinking_label", label == null ? null : String(label));
  };
  // setWorkingIndicator(options?) — upstream
  // `interactive-mode.ts:2164-2170`, where the options go straight to the
  // active status indicator's `setIndicator`. `WorkingIndicatorOptions` is
  // `{ frames?: string[], intervalMs?: number }` (`types.ts:118-123`), and
  // the two settings travel together because they describe one animation:
  // frames without an interval is upstream's default cadence over new
  // glyphs, an interval without frames is the built-in table at a new
  // speed. `null` (a call with no argument) restores both defaults.
  //
  // Frames go over the wire as the strings upstream's type says they are —
  // rendered verbatim, so an extension supplies its own colours. A frame
  // that is not a single character is dropped rather than truncated: a
  // spinner slot is one cell wide, and half a wide glyph paints over its
  // neighbour instead of failing visibly.
  ui.setWorkingIndicator = (options) => {
    const source = options == null ? null : options;
    const payload = {};
    if (source != null) {
      if (source.frames !== undefined) {
        if (!Array.isArray(source.frames)) {
          throw new TypeError(
            "pi.ctx.ui.setWorkingIndicator: options.frames must be an array of strings",
          );
        }
        const frames = [];
        for (const frame of source.frames) {
          if (typeof frame !== "string") continue;
          const glyph = Array.from(frame.trim())[0];
          if (glyph !== undefined) frames.push(glyph);
        }
        payload.frames = frames;
      }
      if (source.intervalMs !== undefined) {
        const interval = Number(source.intervalMs);
        // Upstream types this as a number; anything else is a bug in the
        // extension, and a NaN interval would freeze the animation
        // forever rather than fall back to the default.
        if (!Number.isFinite(interval) || interval < 0) {
          throw new TypeError(
            "pi.ctx.ui.setWorkingIndicator: options.intervalMs must be a non-negative number",
          );
        }
        payload.intervalMs = interval;
      }
    }
    reservedStatus(
      "__working_indicator",
      source == null ? null : JSON.stringify(payload),
    );
  };
  // setToolsExpanded(expanded) — `app.toolsExpanded`
  // (`interactive-mode.ts:2343-2347`). The same reserved-key transport as
  // the three above: the App claims `__tools_expanded` and drives the real
  // toggle, so this only has to say which way it should go. Any non-boolean
  // collapses to `false` rather than to "leave it alone", because a caller
  // that passed a wrong type meant *something* and the transcript is easier
  // to read collapsed than stuck open.
  ui.setToolsExpanded = (expanded) => {
    reservedStatus("__tools_expanded", expanded === true ? "true" : "false");
  };
  // pasteToEditor(text) — `app.pasteToEditor(text)` (`types.ts:215`).
  // Inserts at the caret rather than replacing the draft, which is the one
  // behavioural difference from `setEditorText` and the reason the host
  // carries a separate op for it.
  ui.pasteToEditor = (text) => {
    if (!regionsAvailable("pasteToEditor")) return;
    regionCall("pasteToEditor", { text: String(text == null ? "" : text) });
  };
  // setEditorText — `ctx.ui.setEditorText(text)`, mirrors upstream
  // `app.setEditorText(text)` (`interactive-mode.ts:2444`).
  ui.setEditorText = (text) => {
    if (!regionsAvailable("setEditorText")) return;
    regionCall("setEditorText", { text: String(text) });
  };
  // setTheme — `ctx.ui.setTheme(name)`, mirrors upstream
  // `app.setTheme(name)` (`interactive-mode.ts:2443`).
  ui.setTheme = (name) => {
    if (!regionsAvailable("setTheme")) return;
    regionCall("setTheme", { name: String(name) });
    // The App applies the queued switch on its next frame, so this pull
    // still reads the outgoing palette. The frame path picks the new one
    // up; pulling here at least closes the gap for a host that applies
    // the switch synchronously.
    __pi_environment_refresh();
  };
  return Object.freeze(ui);
}

/**
 * Event-name aliases, for extensions written against this port's earlier
 * naming. Upstream pi matches event names exactly, so an alias is only
 * added when *this port* once shipped a different name for an upstream
 * event — never invented for a name upstream never had.
 *
 * `session_end` was this port's name for upstream's `session_shutdown`
 * (see `crates/pi-extensions/docs/EXTENSIONS.md`); the shim keeps
 * accepting it so extensions written against the older Rust docs keep
 * firing after the rename.
 */
const EVENT_ALIASES = Object.freeze({
  session_end: "session_shutdown",
});

/**
 * Every **upstream** event name `pi.on` may be given, in upstream declaration
 * order. The source of truth is
 * `packages/coding-agent/src/core/extensions/types.ts`; the exact extraction
 * is pinned by `upstream_event_table_is_the_documented_extraction` in
 * `crates/pi-extensions/src/events.rs`, which re-runs the grep below against
 * the checkout when one is present and fails on a name this array invented or
 * a name upstream added.
 *
 *   grep -oE 'event: "[a-z_]+"' types.ts | sort -u
 *
 * The Rust host keeps the same list in
 * `crates/pi-extensions/src/events.rs`; a unit test asserts the two agree, so
 * this array is the JS-side half of the alias table rather than documentation
 * that can drift.
 *
 * `pi.on` stays permissive (an unknown name registers and simply never
 * fires), matching upstream, where the name is a compile-time type rather
 * than a runtime check. Nothing in this file reads either array at run time:
 * they exist so the Rust test has a JS-side source to pin, and so the split
 * between "upstream" and "this port" stays visible in one place.
 */
const UPSTREAM_EVENT_NAMES = Object.freeze([
  "project_trust",
  "resources_discover",
  "session_start",
  "session_info_changed",
  "session_before_switch",
  "session_before_fork",
  "session_before_compact",
  "session_compact",
  "session_compact_failed",
  "session_shutdown",
  "mcp_servers_change",
  "session_before_tree",
  "session_tree",
  "context",
  "context_with_system",
  "cache_warming_decision",
  "before_provider_request",
  "before_provider_headers",
  "after_provider_response",
  "provider_stream_event",
  "before_agent_start",
  "agent_start",
  "agent_end",
  "agent_before_settle",
  "agent_settled",
  "ui_prompt_start",
  "ui_prompt_end",
  "turn_start",
  "turn_end",
  "message_start",
  "message_update",
  "message_end",
  "tool_execution_start",
  "tool_execution_update",
  "tool_execution_end",
  "model_select",
  "thinking_level_select",
  "tool_call",
  "tool_result",
  "user_bash",
  "input",
]);

/**
 * Event names **this port** added that upstream has no equivalent for.
 *
 * They are kept out of `UPSTREAM_EVENT_NAMES` on purpose. That array is
 * compared against the upstream TypeScript table, and a Rust-only tag filed
 * under "upstream" makes the comparison pass for a name that does not exist
 * in the reference — which is how `session_fork` ended up in the upstream
 * list: it is a real `pi-protocol` event (`ExtensionEvent::SessionFork`,
 * emitted by `interactive/mod.rs` after a successful `/tree` fork) and no
 * `pi.on` string in any published extension will ever name it.
 *
 * `user_message` is the other one, and predates this split.
 */
const RUST_ONLY_EVENT_NAMES = Object.freeze([
  "session_fork",
  "user_message",
]);

/**
 * Resolve an event name to the canonical one the host emits.
 *
 * Both `pi.on` and `_pi_dispatch` go through this, so a subscription and a
 * delivery can never disagree about which key they use.
 *
 * @param {string} name
 * @returns {string}
 */
function canonicalEventName(name) {
  return Object.prototype.hasOwnProperty.call(EVENT_ALIASES, name)
    ? EVENT_ALIASES[name]
    : name;
}

/** The `pi` object extensions see — mirrors `ExtensionAPI`. */
// ---------------------------------------------------------------------------
// Session-level `pi.*` surface.
//
// `getActiveTools`, `getAllTools`, `getCommands`, `getSessionName` and
// `getThinkingLevel` read state that lives in the session, not in the
// extension host, so they cannot be answered from anything the shim already
// holds. They go through one synchronous import, `host_session_state`,
// which returns the whole snapshot in a single crossing — an extension
// routinely reads two of them in one expression (`if (pi.getThinkingLevel()
// !== "off" && pi.getActiveTools().includes("bash"))`), and two crossings
// could straddle a change and answer from two different moments.
//
// The methods are defined unconditionally. They are published API
// (`STABLE_API`), and a shim that only defined them when a host was wired
// would turn every call into `TypeError: pi.getActiveTools is not a
// function` — the exact failure the installed corpus shows in fifteen
// packages. With no host wired they answer from the empty snapshot, which
// is what a print-mode or RPC session genuinely has.
// ---------------------------------------------------------------------------

/** The `THINKING_LEVEL` closed set (`pi-agent-core/src/hooks.rs:183`). */
const __PI_THINKING_LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/**
 * Read the session snapshot, or `null` when the host published none.
 *
 * `null` and an all-empty snapshot are the same answer for every caller
 * here, so this collapses them: a getter asked for a value and a session
 * with no tools, no commands and no name *is* the empty view.
 */
function __pi_session_snapshot() {
  if (typeof globalThis.host_session_state !== "function") return null;
  let raw;
  try {
    raw = globalThis.host_session_state("snapshot", "{}");
  } catch (_error) {
    return null;
  }
  if (typeof raw !== "string") return null;
  try {
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === "object" ? parsed : null;
  } catch (_error) {
    return null;
  }
}

/**
 * Send one mutation to the session host.
 *
 * Returns `true` when the host accepted it. The shim does not throw on a
 * refusal: upstream's `setActiveTools` / `setThinkingLevel` are `void`
 * (`types.ts:1406,1426`), so there is no channel to report through, and an
 * extension that narrowed its tool list from an event handler must not have
 * the turn torn down because a headless host has no list to narrow.
 */
function __pi_session_mutate(op, payload) {
  if (typeof globalThis.host_session_state !== "function") return false;
  try {
    const raw = globalThis.host_session_state(op, JSON.stringify(payload || {}));
    if (typeof raw !== "string") return false;
    const out = JSON.parse(raw);
    return Boolean(out && out.ok === true);
  } catch (_error) {
    return false;
  }
}

/**
 * `ctx.hasPendingMessages()` — whether prompts are queued behind the
 * running turn (`agent-session.ts:2658-2660`).
 *
 * `false` where [`__pi_session_apply`] would raise, and deliberately so:
 * the host is answering a *question*, and a session that never streams a
 * turn has nothing queued behind one. `false` is that session's real
 * answer, not a stand-in for one — the only value that would be a guess is
 * a `true` no host can back.
 */
function __pi_session_pending() {
  if (typeof globalThis.host_session_state !== "function") return false;
  try {
    const raw = globalThis.host_session_state("hasPendingMessages", "{}");
    if (typeof raw !== "string") return false;
    const out = JSON.parse(raw);
    return Boolean(out && out.ok === true && out.pending === true);
  } catch (_error) {
    return false;
  }
}

/**
 * Send one mutation to the session host and **raise** its refusal.
 *
 * For the session-level methods whose failure upstream reports rather than
 * returns: `setLabel` throws `Entry <id> not found`
 * (`session-manager.ts:1247`), and `ctx.abort()` (`types.ts:338`) has to be
 * a barrier, so a refusal it swallowed would be a guard the extension
 * believes it set. An extension that labels an id from before a `/tree`
 * navigation has to be told, or it watches a label silently fail to appear
 * and concludes the feature is broken.
 *
 * The raised error is a plain `Error` with the host's message, not an
 * `ERR_PI_SDK_UNIMPLEMENTED`: the host *did* answer, and the answer was
 * "no such entry" / "no turn in flight". A gap code here would tell the
 * author their build cannot do the thing, when what actually happened is a
 * stale id — or, for `abort`, a turn that had already ended.
 */
function __pi_session_apply(op, payload) {
  if (typeof globalThis.host_session_state !== "function") {
    throw __pi_session_unavailable(op, "this host exposes no session state");
  }
  let answer;
  try {
    const raw = globalThis.host_session_state(op, JSON.stringify(payload || {}));
    answer = typeof raw === "string" ? JSON.parse(raw) : null;
  } catch (error) {
    throw error;
  }
  if (answer && answer.ok === true) return;
  throw new Error(
    String((answer && answer.error) || "the host declined the session mutation"),
  );
}

/**
 * `ctx.waitForIdle(): Promise<void>` — resolve once the agent stops
 * streaming (`types.ts:360`).
 *
 * Command-context only upstream, and asynchronous by nature: the value is
 * "the turn ended", which no snapshot can carry without the caller polling
 * it. The waiting itself has to happen host-side — a command handler runs
 * *from* the loop, so a shim-level poll of `isIdle()` would be waiting on a
 * frame that is blocked awaiting this very call.
 *
 * The host's refusal is forwarded rather than swallowed: resolving on a host
 * that never waited would let the command continue as though the turn had
 * finished, which is the one reading of "idle" that is never safe.
 */
async function __pi_session_wait_idle() {
  if (typeof globalThis.host_session_wait_idle !== "function") {
    throw __pi_ctx_gap_error(
      "waitForIdle",
      "this host exposes no idle wait. Interactive and print modes wire ctx.waitForIdle(); " +
        "--mode rpc does not, because the RPC server owns its own turn loop and injects no session-state host",
    );
  }
  const raw = await globalThis.host_session_wait_idle();
  const out = typeof raw === "string" ? JSON.parse(raw) : null;
  if (out && out.ok === true) return;
  throw new Error(String((out && out.error) || "the host declined to wait for idle"));
}

/**
 * `ctx.getContextUsage()` — the `{tokens, contextWindow, percent}` triple
 * upstream returns (`types.ts:290-296,344`).
 *
 * A read, so it rides the synchronous session table. `undefined` is
 * upstream's own answer for "not known yet" (`types.ts:291`: right after a
 * compaction, before the next response reports usage), and an extension
 * branches on that — `tokens: 0` would read as an empty context and invite
 * a compaction that is not needed.
 */
/**
 * `ctx.getSystemPromptOptions()` — the inputs the running session built its
 * system prompt from (`types.ts:357`, `BuildSystemPromptOptions`).
 *
 * Command-context only upstream, and a *diagnostic* read: a plugin that
 * wants to reason about the prompt (add a guideline, check the tool list)
 * needs the same inputs the prompt was assembled from, not a reconstruction.
 *
 * A host that published none **throws** rather than answering a hollow
 * object: upstream's return type has no "unknown" member, so
 * `{ selectedTools: [] }` would tell an extension the prompt lists no tools
 * — a wrong answer it would branch on. The three declared-scalar gaps below
 * use the same rule.
 */
function __pi_system_prompt_options() {
  const snapshot = __pi_session_snapshot() || {};
  const options = snapshot.systemPromptOptions;
  if (!options || typeof options !== "object") {
    throw __pi_ctx_gap_error(
      "getSystemPromptOptions",
      "this host has no system-prompt options to describe (interactive and print modes publish them; --mode rpc does not yet)",
    );
  }
  return options;
}

function __pi_session_context_usage() {
  if (typeof globalThis.host_session_state !== "function") return undefined;
  try {
    const raw = globalThis.host_session_state("contextUsage", "{}");
    if (typeof raw !== "string") return undefined;
    const out = JSON.parse(raw);
    if (!out || out.ok !== true || typeof out.contextWindow !== "number") {
      return undefined;
    }
    // The envelope carries the host's `ok` alongside the triple; the
    // extension must see upstream's shape and nothing else.
    return {
      tokens: typeof out.tokens === "number" ? out.tokens : null,
      contextWindow: out.contextWindow,
      percent: typeof out.percent === "number" ? out.percent : null,
    };
  } catch (_error) {
    return undefined;
  }
}

/**
 * The session-lifecycle half of the ctx — `compact`, `newSession`, `fork`,
 * `navigateTree`, `switchSession`, `reload` — over one host global.
 *
 * The host answers with the method's own resolved value, so this returns it
 * unchanged; a refusal becomes a rejection, because for these six a
 * refusal is always a wrong answer rather than a "not switched" result:
 * resolving `{cancelled: true}` on a host with no session to replace would
 * tell an extension the user backed out of something that never happened.
 */
async function __pi_session_action(op, payload) {
  if (typeof globalThis.host_session_action !== "function") {
    throw __pi_ctx_gap_error(
      op,
      "this host exposes no session lifecycle. Interactive mode wires newSession/fork/navigateTree/" +
        "switchSession/reload/compact; print mode wires reload and rejects the rest (one prompt, one session); " +
        "--mode rpc injects no session-state host yet",
    );
  }
  const raw = await globalThis.host_session_action(op, JSON.stringify(payload || {}));
  const out = typeof raw === "string" ? JSON.parse(raw) : null;
  if (out && out.ok === true) return out.value;
  throw new Error(String((out && out.error) || "the host declined " + op));
}

/**
 * `ctx.compact(options?)` — trigger compaction without awaiting it
 * (`types.ts:346`).
 *
 * Upstream returns `void` and reports the outcome through the caller's
 * `onComplete` / `onError` callbacks, so this fires the request and returns
 * immediately; the host's promise settles later and the callbacks fire from
 * it. Waiting here would be the opposite of upstream's contract and would
 * hold a command handler open for the length of a compaction.
 */
function __pi_session_compact(options) {
  const opts = options && typeof options === "object" ? options : {};
  const onComplete = typeof opts.onComplete === "function" ? opts.onComplete : null;
  const onError = typeof opts.onError === "function" ? opts.onError : null;
  const request = {
    customInstructions:
      typeof opts.customInstructions === "string" ? opts.customInstructions : null,
  };
  void Promise.resolve(__pi_session_action("compact", request)).then(
    (value) => {
      if (onComplete) {
        try {
          onComplete(value);
        } catch (_error) {
          /* a callback that throws cannot un-fire the compaction */
        }
      }
    },
    (error) => {
      if (onError) {
        try {
          onError(error instanceof Error ? error : new Error(String(error)));
        } catch (_nested) {
          /* the host's failure is already reported through the rejection */
        }
      }
    },
  );
}

// Deliberately NOT `Object.freeze`, even though every table inside it is.
// Upstream hands an extension a plain `ExtensionAPI` object, and packages
// annotate it: `pi-goal-x` writes `pi._goalCore = core` from its installer
// (`extensions/goal.ts:41`) as a test/debug hook, and a frozen API throws
// "object is not extensible" at that line — taking the whole package down at
// load. Freezing here bought nothing (identity does not depend on it) and
// cost a real extension, so the tables that are genuinely immutable stay
// frozen and the carrier does not.
const pi = {
  /**
   * Subscribe to an event. `eventName` must be one of the event names
   * the host recognizes (e.g. `session_start`, `agent_start`).
   */
  on(eventName, handler) {
    if (typeof eventName !== "string") {
      throw new TypeError("pi.on: event name must be a string");
    }
    if (typeof handler !== "function") {
      throw new TypeError("pi.on: handler must be a function");
    }
    const name = canonicalEventName(eventName);
    const list = _pi.handlers[name] || (_pi.handlers[name] = []);
    list.push(handler);
    // Tell the host which extension subscribed, so a mutation made
    // from this handler can be attributed to it in the audit trail.
    if (typeof globalThis.host_register_event === "function") {
      globalThis.host_register_event(name);
    }
  },

  /**
   * Inter-extension event bus — the upstream `ExtensionAPI.events`
   * surface (`types.ts:1505`, `core/event-bus.ts`). Every extension
   * loaded into one session shares it, so a channel emitted here
   * reaches each other extension that subscribed to the same name;
   * the host is not involved and never learns the channel names.
   *
   * `emit` fans out synchronously to the subscribers of `channel`. A
   * handler that throws, or whose promise rejects, is logged and
   * dropped so it cannot break the emitter or its peers — the same
   * `console.error` contract upstream's `createEventBus` implements.
   *
   * `on` returns an unsubscribe function.
   */
  events: Object.freeze({
    emit(channel, data) {
      if (typeof channel !== "string" || !channel) {
        throw new TypeError("pi.events.emit: channel must be a non-empty string");
      }
      const subscribers = __pi_event_channels.get(channel);
      if (!subscribers || subscribers.size === 0) return;
      // Iterate a copy: a handler may unsubscribe itself (or a peer)
      // while the emit is still fanning out, matching upstream's
      // `EventEmitter.emit` over a snapshot of its listener array.
      for (const handler of Array.from(subscribers)) {
        let result;
        try {
          result = handler(data);
        } catch (error) {
          __pi_event_handler_error(channel, error);
          continue;
        }
        if (result && typeof result.then === "function") {
          Promise.resolve(result).catch((error) => {
            __pi_event_handler_error(channel, error);
          });
        }
      }
    },

    on(channel, handler) {
      if (typeof channel !== "string" || !channel) {
        throw new TypeError("pi.events.on: channel must be a non-empty string");
      }
      if (typeof handler !== "function") {
        throw new TypeError("pi.events.on: handler must be a function");
      }
      let subscribers = __pi_event_channels.get(channel);
      if (!subscribers) {
        subscribers = new Set();
        __pi_event_channels.set(channel, subscribers);
      }
      subscribers.add(handler);
      return () => {
        const live = __pi_event_channels.get(channel);
        if (!live) return;
        live.delete(handler);
        if (live.size === 0) __pi_event_channels.delete(channel);
      };
    },
  }),

  /** Register a tool the LLM can invoke. */
  registerTool(definition) {
    if (!definition || typeof definition !== "object") {
      throw new TypeError("pi.registerTool: definition must be an object");
    }
    const name = definition.name;
    const label = definition.label;
    const description = definition.description;
    const parameters = definition.parameters;
    if (typeof name !== "string" || !name) {
      throw new TypeError("pi.registerTool: definition.name must be a non-empty string");
    }
    if (typeof label !== "string") {
      throw new TypeError("pi.registerTool: definition.label must be a string");
    }
    if (typeof description !== "string") {
      throw new TypeError("pi.registerTool: definition.description must be a string");
    }
    if (typeof parameters !== "object" || parameters === null) {
      throw new TypeError("pi.registerTool: definition.parameters must be an object (JSON Schema)");
    }
    if (typeof definition.execute !== "function") {
      throw new TypeError("pi.registerTool: definition.execute must be a function");
    }
    const paramsJson = JSON.stringify(parameters);
    const promptSnippet =
      typeof definition.promptSnippet === "string" ? definition.promptSnippet : undefined;
    const promptGuidelines = Array.isArray(definition.promptGuidelines)
      ? definition.promptGuidelines.filter((line) => typeof line === "string")
      : [];
    // `prepareArguments` is an optional compatibility shim run on the raw
    // model arguments before they are used
    // (`packages/agent/src/agent-loop.ts:594`). The host keeps it here and
    // calls it back through `_pi_prepare_tool_arguments` before the
    // per-tool coercion pass, so a legacy argument shape that the schema
    // would not accept can still be rewritten by the extension.
    const prepareArguments =
      typeof definition.prepareArguments === "function" ? definition.prepareArguments : null;
    // `prepareLoadout` (adjust the model-facing declarations while the tool is
    // active) and `reachesTools` (which tools a call may reach) are callbacks
    // too: the host calls them back through `_pi_prepare_loadout` /
    // `_pi_tool_reaches`, and only learns from the declaration's metadata
    // that they exist.
    const prepareLoadout =
      typeof definition.prepareLoadout === "function" ? definition.prepareLoadout : null;
    const reachesTools =
      typeof definition.reachesTools === "function" ? definition.reachesTools : null;
    // `renderCall` / `renderResult` are *component factories*, not data:
    // upstream calls them with `(args, theme, context)` and expects a live
    // `Component` back, so they can never cross into Rust. The host asks
    // for one through `__pi_tool_render`, which runs the factory here and
    // registers the component in the same table `ctx.ui.custom` uses.
    //
    // Dropping them (which is what this host did until now) is the one
    // failure mode with no diagnostic at all: the tool runs, the model sees
    // its output, and the extension author's custom row simply never
    // appears. Seven installed packages ship them.
    const renderCall =
      typeof definition.renderCall === "function" ? definition.renderCall : null;
    const renderResult =
      typeof definition.renderResult === "function" ? definition.renderResult : null;
    // `renderShell: "self"` means "do not draw the standard coloured shell,
    // my component draws its own framing". Only meaningful with a renderer.
    const renderShell = definition.renderShell === "self" ? "self" : "default";
    _pi.tools.set(name, {
      name,
      label,
      description,
      parameters: paramsJson,
      promptSnippet,
      promptGuidelines,
      _prepareArguments: prepareArguments,
      _prepareLoadout: prepareLoadout,
      _reachesTools: reachesTools,
      _renderCall: renderCall,
      _renderResult: renderResult,
      _renderShell: renderShell,
      _exec: definition.execute,
    });
    if (typeof globalThis.host_register_tool === "function") {
      // `executionMode` is upstream's per-tool override (`types.ts:479`): a
      // `"sequential"` tool makes the batch it appears in run one call at a
      // time, and `"parallel"` is the tool declaring itself safe to run
      // alongside others. Upstream's set is closed, so a third spelling is
      // dropped rather than forwarded — a typo must not silently change how
      // a batch executes.
      const executionMode =
        definition.executionMode === "sequential" || definition.executionMode === "parallel"
          ? definition.executionMode
          : undefined;
      // `constrainedSampling` (`types.ts:465`) is a provider-side request
      // this host cannot honour yet. It is carried through and left inert
      // rather than rejected: `false` (explicitly off) and absent mean the
      // same thing to us, and neither is a validation error an extension
      // author should have to discover at runtime.
      const metadata = {};
      if (executionMode !== undefined) metadata.executionMode = executionMode;
      if (definition.constrainedSampling !== undefined) {
        metadata.constrainedSampling = definition.constrainedSampling;
      }
      // `exposure` / `defaultActive` (`types.ts:515` / `:551`) decide whether
      // registering the tool activates it; the host reads them from the
      // metadata. The closed `exposure` set drops a third spelling, like
      // `executionMode` does.
      if (
        definition.exposure === "direct" ||
        definition.exposure === "model-only" ||
        definition.exposure === "codemode" ||
        definition.exposure === "deferred" ||
        definition.exposure === "hidden"
      ) {
        metadata.exposure = definition.exposure;
      }
      if (typeof definition.defaultActive === "boolean") {
        metadata.defaultActive = definition.defaultActive;
      }
      if (prepareLoadout) metadata.prepareLoadout = true;
      if (reachesTools) metadata.reachesTools = true;
      // `namespace` (the group a tool belongs to), `annotations` (MCP-style
      // hints) and `outputSchema` (JSON Schema of `structuredContent`) are
      // data: they travel with the declaration and the host keeps them for
      // consumers (`/mcp tools`, codemode typings).
      for (const [field, value] of [
        ["namespace", definition.namespace],
        ["annotations", definition.annotations],
        ["outputSchema", definition.outputSchema],
      ]) {
        if (value !== undefined && value !== null && typeof value !== "function") {
          try {
            metadata[field] = JSON.parse(JSON.stringify(value));
          } catch (_error) {
            // A value that is not JSON (a cycle, a BigInt) cannot be declared.
          }
        }
      }
      const payload = {
        name,
        label,
        description,
        parameters: JSON.parse(paramsJson),
      };
      // `ToolDefinition.metadata` is the declared home for
      // extension-provided keys, so these ride it rather than widening the
      // protocol struct every host shares.
      if (Object.keys(metadata).length > 0) payload.metadata = metadata;
      globalThis.host_register_tool(JSON.stringify(payload));
    }
  },

  /** Register a slash command the user can invoke. */
  registerCommand(name, options) {
    if (typeof name !== "string" || !name) {
      throw new TypeError("pi.registerCommand: name must be a non-empty string");
    }
    const description =
      options && typeof options.description === "string" ? options.description : "";
    const handler =
      options && typeof options.handler === "function" ? options.handler : null;
    _pi.commands.set(name, { name, description, _handler: handler });
    if (typeof globalThis.host_register_command === "function") {
      globalThis.host_register_command(JSON.stringify({ name, description }));
    }
  },

  /**
   * Bind a keybinding to a handler (`pi.registerShortcut(key, options)`).
   *
   * Upstream takes a `KeyId` — a chord string produced by the `Key` helper
   * (`Key.ctrlShift("u")` is `"ctrl+shift+u"`, `Key.escape` is
   * `"escape"`), so that is what arrives here. The handler is kept in
   * `_pi.shortcuts` under a token and never crosses into Rust; the host
   * stores the token, matches the chord, and calls
   * `__pi_invoke_shortcut(token, ctx)` when the key arrives.
   *
   * The host rejects a chord that collides with a reserved keybinding
   * (`runner.ts:71-90`), and that rejection is raised here as a `TypeError`
   * rather than swallowed: an extension that silently loses its binding
   * looks identical to one that never registered.
   *
   * A host that simply has *no* keybinding surface is not a rejection —
   * upstream loads the extension anyway (`loader.ts:310-318` is a plain map
   * write) and the chord never fires, because the interactive key loop is
   * the only reader. The host answers `ok` for that case and records the
   * chord on `HostState::undeliverable_shortcuts` so it is reportable
   * rather than silent; the throw below is therefore only reached for a
   * collision, or for an embedder that never installed `host_ui_region`.
   */
  registerShortcut(key, options) {
    if (typeof key !== "string" || !key) {
      throw new TypeError("pi.registerShortcut: key must be a non-empty chord string");
    }
    const source = options && typeof options === "object" ? options : {};
    if (typeof source.handler !== "function") {
      throw new TypeError("pi.registerShortcut: options.handler must be a function");
    }
    const token = "shortcut#" + key;
    _pi.shortcuts.set(token, {
      shortcut: key,
      description: typeof source.description === "string" ? source.description : undefined,
      handler: source.handler,
    });
    const reply = (function callHost() {
      if (typeof globalThis.host_ui_region !== "function") return { ok: false };
      try {
        const raw = globalThis.host_ui_region(
          "registerShortcut",
          JSON.stringify({
            chord: key,
            token: token,
            description: typeof source.description === "string" ? source.description : null,
          }),
        );
        return typeof raw === "string" ? JSON.parse(raw) : { ok: false };
      } catch (_error) {
        return { ok: false };
      }
    })();
    if (!reply || reply.ok !== true) {
      _pi.shortcuts.delete(token);
      const reason = (reply && reply.error) || "the host declined the registration";
      throw new TypeError("pi.registerShortcut: " + reason);
    }
    return reply.id;
  },

  /**
   * Register the renderer for one custom message type
   * (`pi.registerMessageRenderer(customType, renderer)`).
   *
   * Upstream keys these by `customType` on the per-extension
   * `messageRenderers` map (`loader.ts:341`); the port keeps one shim-side
   * map because a `customType` is drawn from one shared registry, the same
   * reasoning as `_pi.commands`. The renderer is called as
   * `(message, { expanded, outputPad }, theme)` and must return a component
   * — see `__pi_render_custom` for the read side.
   */
  registerMessageRenderer(customType, renderer) {
    if (typeof customType !== "string" || !customType) {
      throw new TypeError("pi.registerMessageRenderer: customType must be a non-empty string");
    }
    if (typeof renderer !== "function") {
      throw new TypeError("pi.registerMessageRenderer: renderer must be a function");
    }
    _pi.messageRenderers.set(customType, renderer);
  },

  /**
   * Register the renderer for one custom session-entry type
   * (`pi.registerEntryRenderer(customType, renderer)`).
   *
   * Same shape as [`registerMessageRenderer`], keyed on the `customType`
   * passed to `pi.appendEntry` (`loader.ts:351`). The entry reaches the
   * renderer as `{ customType, data }`; `data` is what the extension
   * appended.
   */
  registerEntryRenderer(customType, renderer) {
    if (typeof customType !== "string" || !customType) {
      throw new TypeError("pi.registerEntryRenderer: customType must be a non-empty string");
    }
    if (typeof renderer !== "function") {
      throw new TypeError("pi.registerEntryRenderer: renderer must be a function");
    }
    _pi.entryRenderers.set(customType, renderer);
  },

  /**
   * Register a CLI flag the extension reads back with `pi.getFlag`.
   *
   * Mirrors upstream `registerFlag` (`types.ts:1329-1345`,
   * `loader.ts:321-341`): `type` is `"boolean"` or `"string"`, and a
   * declared `default` must match that type — upstream throws
   * `Invalid default for flag "<name>": expected <type>, got <typeof>`
   * otherwise, and this port raises the same message.
   *
   * The command line's value (`--name` / `--name value` / `--name=value`)
   * wins over the declared default, exactly as upstream's `flagValues`.
   */
  registerFlag(name, options) {
    if (typeof name !== "string" || !name) {
      throw new TypeError("pi.registerFlag: name must be a non-empty string");
    }
    const source = options && typeof options === "object" ? options : {};
    const type = source.type === "boolean" || source.type === "string" ? source.type : null;
    if (type === null) {
      throw new TypeError("pi.registerFlag: options.type must be \"boolean\" or \"string\"");
    }
    if (source.default !== undefined && typeof source.default !== type) {
      throw new Error(
        'Invalid default for flag "' +
          name +
          '": expected ' +
          type +
          ", got " +
          typeof source.default,
      );
    }
    _pi.flags.set(name, {
      name,
      type,
      description: typeof source.description === "string" ? source.description : undefined,
      default: source.default === undefined ? undefined : source.default,
    });
  },

  /**
   * Read a flag declared with `pi.registerFlag` — the upstream
   * `getFlag` contract (`types.ts:1345`). An unknown name, or a flag
   * declared without a default, answers `undefined` exactly as
   * upstream does.
   */
  getFlag(name) {
    if (typeof name !== "string") return undefined;
    const flag = _pi.flags.get(name);
    if (!flag) return undefined;
    if (_pi.cliFlagValues.has(name)) {
      const value = _pi.cliFlagValues.get(name);
      // Upstream: a boolean flag present on the command line is `true`; a
      // string flag takes its value (a bare `--name` is reported by the
      // CLI as "requires a value" and leaves the default).
      if (flag.type === "boolean") return true;
      if (typeof value === "string") return value;
    }
    return flag.default;
  },

  /**
   * Register a custom / proxy provider the agent can stream from.
   *
   * Both upstream overloads are backed:
   *
   * * `pi.registerProvider(name, { baseUrl, apiKey, api, models,
   *   streamSimple?, oauth? })` — the declarative string overload.
   *   `streamSimple(model, context, options)` makes the provider stream
   *   through the extension's own code instead of a host adapter; `api` is
   *   required alongside it (upstream's `provider-composer` enforces the
   *   same rule) and is what the host routes the provider's models to.
   * * `pi.registerProvider(provider)` — the native `Provider` object
   *   overload. The id (`provider.id`, falling back to `provider.name`),
   *   `name`, `baseUrl`, `api` and `provider.getModels()` (or
   *   `provider.models`) are forwarded, as are `streamSimple` and
   *   `provider.oauth` / `provider.auth.oauth`.
   *
   * Validation happens host-side, so an unknown `api` or a `models`
   * array without `api` rejects with a readable `Error` that names the
   * supported set — unless the registration brings its own `streamSimple`
   * handler, which owns its wire protocol. `apiKey` is stored verbatim:
   * `$VAR` / `${VAR}` is resolved by the application layer, and a leading
   * `!command` is documented as unsupported (never executed).
   *
   * The `streamSimple` and `oauth` callbacks never leave the shim; the host
   * records that they exist and calls back by provider name.
   */
  registerProvider(nameOrProvider, config) {
    if (nameOrProvider !== null && typeof nameOrProvider === "object") {
      return registerNativeProvider(nameOrProvider);
    }
    if (typeof nameOrProvider !== "string") {
      throw new TypeError(
        "pi.registerProvider: first argument must be a provider name or a native Provider object",
      );
    }
    const name = nameOrProvider;
    if (!name) {
      throw new TypeError("pi.registerProvider: name must be a non-empty string");
    }
    if (config != null && typeof config !== "object") {
      throw new TypeError("pi.registerProvider: config must be an object");
    }
    const source = config || {};
    const payload = { name };
    for (const key of ["baseUrl", "apiKey", "api"]) {
      if (typeof source[key] === "string") payload[key] = source[key];
    }
    if (typeof source.name === "string") payload.displayName = source.name;
    else if (typeof source.displayName === "string") payload.displayName = source.displayName;
    if (Array.isArray(source.models)) payload.models = source.models;
    const streamSimple = typeof source.streamSimple === "function" ? source.streamSimple : null;
    if (streamSimple) payload.hasStreamSimple = true;
    const oauthFlags = normalizeOAuthBlock(source.oauth);
    if (oauthFlags) payload.oauth = oauthFlags;
    // `headers` / `authHeader` (`types.ts:1962-1964`) decorate every request
    // the application layer sends for this provider. Only string values
    // survive, like upstream's `Record<string, string>`.
    if (source.headers !== null && typeof source.headers === "object") {
      const headers = {};
      for (const [headerName, headerValue] of Object.entries(source.headers)) {
        if (typeof headerValue === "string") headers[headerName] = headerValue;
      }
      if (Object.keys(headers).length > 0) payload.headers = headers;
    }
    if (source.authHeader === true) payload.authHeader = true;
    // `refreshModels` (`types.ts:1967`) is a handler: it stays here and
    // `ctx.modelRegistry.refresh()` calls it.
    const refreshModels = typeof source.refreshModels === "function" ? source.refreshModels : null;
    if (refreshModels) payload.hasRefreshModels = true;
    // `images` / `classifiers` (`types.ts:1956-1958`) are tables of
    // implementations keyed by API id. The functions stay here; the host
    // records which APIs they serve.
    const images = collectProviderApiImpls(source.images, "generateImages");
    const classifiers = collectProviderApiImpls(source.classifiers, "classify");
    sendProviderRegistration(payload, {
      name,
      streamSimple,
      oauth: source.oauth || null,
      images: images.impls,
      classifiers: classifiers.impls,
      refreshModels,
      payload,
    });
  },

  /**
   * Remove a provider previously registered with `registerProvider`.
   * A no-op when the name is unknown.
   */
  unregisterProvider(name) {
    if (typeof name !== "string" || !name) {
      throw new TypeError("pi.unregisterProvider: name must be a non-empty string");
    }
    if (typeof globalThis.host_unregister_provider !== "function") {
      throw new Error(
        "pi.unregisterProvider is not available in this host build",
      );
    }
    globalThis.host_unregister_provider(name);
  },

  /**
   * Register a markdown transformer
   * (`pi.registerMarkdownTransformer(transformer)`).
   *
   * Upstream signature (`types.ts:1207`): the transformer receives
   * `(markdown, context)` where `context` is
   * `{ messageType: "user" | "assistant" | "assistant-thinking",
   * isStreaming: boolean, availableWidth: number }`, and returns the next
   * markdown string. Transformers chain in registration order — which is
   * extension load order, the order upstream's runner flattens them in
   * (`runner.ts:639-641`).
   *
   * The fn never crosses into Rust: it stays here and the host calls it
   * back through `__pi_markdown_transform` at render time, the same shape
   * the tool renderers use. Upstream stores one fn per extension object
   * (`loader.ts:348`); a re-registration from a later load appends, and a
   * `/reload` rebuilds the runtime, so the chain starts empty.
   *
   * A non-function is a `TypeError`, matching the shape every other
   * `register*` member throws for a malformed definition.
   */
  registerMarkdownTransformer(transformer) {
    if (typeof transformer !== "function") {
      throw new TypeError(
        "pi.registerMarkdownTransformer: transformer must be a function",
      );
    }
    __pi_markdown_transformers.push(transformer);
  },

  /** Append a custom entry to the session for state persistence. */
  appendEntry(customType, data) {
    if (typeof customType !== "string" || !customType) {
      throw new TypeError("pi.appendEntry: customType must be a non-empty string");
    }
    const dataJson = data === undefined ? "null" : JSON.stringify(data);
    if (typeof globalThis.host_append_entry === "function") {
      globalThis.host_append_entry(customType, dataJson);
    }
  },

  /** Send a custom message to the session. */
  sendMessage(message) {
    if (typeof globalThis.host_send_message === "function") {
      globalThis.host_send_message(JSON.stringify(message ?? null));
    }
  },

  /**
   * Send a user message — host queues it as a turn input.
   *
   * `options.deliverAs` is upstream's `deliverAs`
   * (`agent-session.ts:1220`) and is a closed set of two: `"steer"`
   * puts the message ahead of whatever the user queued while the turn
   * was running, `"followUp"` puts it behind. `nextTurn` is not one of
   * them — upstream only offers it for `sendMessage`, which appends a
   * custom message rather than starting a turn, so accepting it here
   * would promise a delivery path this call does not have.
   */
  sendUserMessage(text, options) {
    const deliverAs = options == null ? undefined : options.deliverAs;
    if (deliverAs !== undefined && deliverAs !== "steer" && deliverAs !== "followUp") {
      throw new TypeError(
        'pi.sendUserMessage: options.deliverAs must be "steer" or "followUp"' +
          (typeof deliverAs === "string" ? `, got ${JSON.stringify(deliverAs)}` : ""),
      );
    }
    if (typeof globalThis.host_send_user_message === "function") {
      globalThis.host_send_user_message(
        JSON.stringify({ text: text ?? "", ...(deliverAs === undefined ? {} : { deliverAs }) }),
      );
    }
  },

  /** Set the session display name. */
  setSessionName(name) {
    if (typeof globalThis.host_set_session_name === "function") {
      globalThis.host_set_session_name(String(name == null ? "" : name));
    }
  },

  /**
   * Set or clear a label on a session entry —
   * `pi.setLabel(entryId, label)` (`types.ts:1393-1394`).
   *
   * This appends a `label` entry to the session rather than mutating a
   * row, which is what upstream does
   * (`SessionManager::appendLabelChange`, `session-manager.ts:1246`): the
   * session is append-only, and the label history is part of the
   * transcript, so a `/fork` from before the label change must not carry
   * the label with it.
   *
   * `undefined` clears the label, as upstream documents ("Pass undefined
   * or empty string to clear"). An `entryId` that is not in the session
   * raises upstream's `Entry <id> not found` — see `__pi_session_apply`
   * for why this one reports and the other two session setters do not.
   */
  setLabel(entryId, label) {
    if (typeof entryId !== "string" || !entryId) {
      throw new TypeError("pi.setLabel: entryId must be a non-empty string");
    }
    if (label !== undefined && label !== null && typeof label !== "string") {
      throw new TypeError("pi.setLabel: label must be a string or undefined");
    }
    const text = typeof label === "string" && label.length > 0 ? label : undefined;
    __pi_session_apply("setLabel", { entryId: entryId, label: text === undefined ? null : text });
  },

  /**
   * Run a command and resolve with `{ stdout, stderr, code, killed }` —
   * the upstream `ExtensionAPI.exec` contract
   * (`packages/coding-agent/src/core/exec.ts`). The command is spawned
   * directly, never through a shell, so arguments with spaces / globs are
   * passed verbatim (mirrors upstream `spawn(..., { shell: false })`).
   *
   * `options.cwd` defaults to the session working directory; `timeout` is
   * in milliseconds.
   *
   * `options.signal` is honoured the way upstream honours it: the child is
   * killed and the promise still resolves (never rejects) with
   * `killed: true`. An already-aborted signal resolves immediately without
   * spawning anything. While the call is in flight the host's own per-call
   * timeout (5 s by default, 300 s in interactive mode) is raised to
   * `timeout + 1 s` for this call, so an explicit `options.timeout` is the
   * one that decides — a missing binary still yields
   * `{ code: 1, stderr: "…" }` rather than a rejection.
   */
  async exec(command, args, options) {
    if (typeof command !== "string" || !command) {
      throw new TypeError("pi.exec: command must be a non-empty string");
    }
    const argv = args == null ? [] : args;
    if (!Array.isArray(argv) || argv.some((arg) => typeof arg !== "string")) {
      throw new TypeError("pi.exec: args must be an array of strings");
    }
    const opts = options && typeof options === "object" ? options : {};
    const cwd = typeof opts.cwd === "string" && opts.cwd ? opts.cwd : globalThis._pi_cwd;
    const timeout =
      typeof opts.timeout === "number" && opts.timeout > 0 ? opts.timeout : undefined;
    const signal =
      opts.signal && typeof opts.signal === "object" && typeof opts.signal.aborted === "boolean"
        ? opts.signal
        : undefined;
    // Upstream spawns and immediately kills a pre-aborted signal; resolving
    // without spawning is equivalent and cheaper (the child never exists).
    if (signal && signal.aborted) {
      return { stdout: "", stderr: "", code: -1, killed: true };
    }
    if (typeof globalThis.host_exec !== "function") {
      throw new Error("pi.exec is not available in this host build");
    }
    // Cancellation is out of band (a signal is not JSON): the shim owns the
    // id, `host_exec` registers it, and `host_exec_cancel` kills the child.
    const execId = __pi_next_exec_id++;
    let onAbort = null;
    if (signal && typeof signal.addEventListener === "function") {
      onAbort = () => {
        if (typeof globalThis.host_exec_cancel === "function") {
          globalThis.host_exec_cancel(execId);
        }
      };
      signal.addEventListener("abort", onAbort);
    }
    let raw;
    try {
      raw = await globalThis.host_exec(
        command,
        JSON.stringify({ id: execId, args: argv, cwd: cwd, timeout: timeout }),
      );
    } finally {
      if (signal && typeof signal.removeEventListener === "function" && onAbort) {
        signal.removeEventListener("abort", onAbort);
      }
    }
    let result;
    try {
      result = typeof raw === "string" ? JSON.parse(raw) : raw;
    } catch (_e) {
      throw new Error("pi extension host returned malformed JSON for `exec`");
    }
    return {
      stdout: result && typeof result.stdout === "string" ? result.stdout : "",
      stderr: result && typeof result.stderr === "string" ? result.stderr : "",
      code: result && typeof result.code === "number" ? result.code : 0,
      killed: Boolean(result && result.killed),
    };
  },

  /**
   * `pi.getActiveTools(): string[]` — the tools this session will let the
   * model call, in the session's own order.
   *
   * Upstream returns a copy of its array (`types.ts:1398`), and so does
   * this: the host serialises a fresh array on every call, so an extension
   * that sorts or truncates the result cannot corrupt the host's list.
   */
  getActiveTools() {
    const snapshot = __pi_session_snapshot();
    return Array.isArray(snapshot && snapshot.activeTools)
      ? snapshot.activeTools.slice()
      : [];
  },

  /**
   * `pi.setActiveTools(names): void`.
   *
   * An empty array is a real request — it turns every tool off — and is not
   * the same as a non-array, so the guard is on the type rather than on
   * the length.
   */
  setActiveTools(names) {
    if (!Array.isArray(names)) {
      throw new TypeError("pi.setActiveTools: names must be an array of tool names");
    }
    __pi_session_mutate("setActiveTools", { names: names.map((name) => String(name)) });
  },

  /**
   * `pi.getAllTools(): ToolInfo[]` — every registered tool, active or not.
   *
   * `promptGuidelines` is `string[] | undefined` upstream, so an extension
   * guarding on `.length` gets `undefined.length` and a `TypeError` there
   * rather than here. That is upstream's own shape and reproducing it is
   * the compatible answer; the guard belongs on the extension.
   */
  getAllTools() {
    const snapshot = __pi_session_snapshot();
    return Array.isArray(snapshot && snapshot.allTools) ? snapshot.allTools.slice() : [];
  },

  /**
   * `pi.getCommands(): SlashCommandInfo[]` — the slash commands this
   * session offers, built-ins and extension-registered alike.
   */
  getCommands() {
    const snapshot = __pi_session_snapshot();
    return Array.isArray(snapshot && snapshot.commands) ? snapshot.commands.slice() : [];
  },

  /**
   * `pi.getSessionName(): string | undefined`.
   *
   * `undefined` is upstream's own answer for an unnamed session
   * (`types.ts:1424`) and is what a caller branches on, so an absent name
   * must not become `""`.
   */
  getSessionName() {
    const snapshot = __pi_session_snapshot();
    const name = snapshot && snapshot.sessionName;
    return typeof name === "string" ? name : undefined;
  },

  /**
   * `pi.getThinkingLevel(): ThinkingLevel` — the wire spelling, not an
   * index into a list.
   */
  getThinkingLevel() {
    const snapshot = __pi_session_snapshot();
    const level = snapshot && snapshot.thinkingLevel;
    if (typeof level === "string" && __PI_THINKING_LEVELS.indexOf(level) !== -1) {
      return level;
    }
    // A host that published a level this build does not know is answering
    // a question about a different program. "off" is the one value that
    // cannot overstate what the session will do.
    return "off";
  },

  /**
   * `pi.setThinkingLevel(level): void`.
   *
   * The closed set is validated here rather than in the host so that a
   * typo is the extension's own `TypeError` — upstream's
   * `setThinkingLevel` types its parameter as the union, and a JS caller
   * passing `"highh"` gets nothing rather than a rejected promise.
   */
  setThinkingLevel(level) {
    if (__PI_THINKING_LEVELS.indexOf(level) === -1) {
      throw new TypeError(
        'pi.setThinkingLevel: level must be one of "' +
          __PI_THINKING_LEVELS.join('", "') +
          '", got ' +
          JSON.stringify(level),
      );
    }
    __pi_session_mutate("setThinkingLevel", { level: level });
  },

  /**
   * `pi.setModel(model): Promise<boolean>`.
   *
   * The one genuinely async member of this group: upstream returns a
   * promise because the answer is whether the target provider is
   * authenticated (`types.ts:1415-1419`), which takes a round trip this
   * side cannot fake. `false` means "not switched"; a rejection means the
   * host could not try at all, and the two are kept apart so
   * `if (await pi.setModel(m))` cannot succeed on a host that never
   * attempted the switch.
   */
  async setModel(model) {
    if (typeof globalThis.host_session_set_model !== "function") {
      throw __pi_session_unavailable("setModel");
    }
    const raw = await globalThis.host_session_set_model(JSON.stringify(model ?? null));
    if (typeof raw !== "string") return false;
    let out;
    try {
      out = JSON.parse(raw);
    } catch (_error) {
      throw new Error("pi extension host returned malformed JSON for `setModel`");
    }
    if (!out || out.ok !== true) {
      throw __pi_session_unavailable("setModel", out && out.error);
    }
    return out.switched === true;
  },
};

// Expose `pi` globally so extension source can call it without
// importing. The TS API exposes it as the factory parameter; the shim
// also surfaces it as a global to keep extension source compatible
// with either pattern (`export default function (pi) {}`).
__pi_install_parity_api(pi);
globalThis.pi = pi;
globalThis._pi_host = { _pi, pi };

/**
 * Carry a handler's rewritten prompt to the handlers after it.
 *
 * Upstream's `emitInput`
 * (`packages/coding-agent/src/core/extensions/runner.ts:1247`) rebuilds the
 * event per handler: `{action:"transform", text}` replaces the text for every
 * later handler, so two `input` handlers compose instead of each reading the
 * user's original prompt. This shim hands the same object to everyone, so
 * without this the second handler would see text the first one discarded.
 *
 * Deliberately only `input`, and only a text a handler actually sent. Deciding
 * whether a return value *means* "rewrite" (versus "block", or a shape we do
 * not recognise) belongs to the host's fold, which sees the full `results`
 * array; the shim only keeps the event object honest between handlers. A
 * `handled` carries no text and is therefore inert here — the host is what
 * stops the chain, and it stops it for the whole dispatch.
 *
 * @param {any} event
 * @param {any} result
 */
function feedForward(event, result) {
  if (!result || typeof result !== "object" || Array.isArray(result)) return;
  switch (event.type) {
    case "input": {
      const text =
        typeof result.text === "string"
          ? result.text
          : typeof result.content === "string"
            ? result.content
            : null;
      if (text !== null) event.text = text;
      if (Array.isArray(result.images)) event.images = result.images;
      return;
    }
    // `context` / `context_with_system` chain: the next handler sees the
    // previous handler's messages (upstream `emitContext`).
    case "context":
    case "context_with_system":
      if (Array.isArray(result.messages)) event.messages = result.messages;
      return;
    // `systemPrompt` chains across `before_agent_start` handlers.
    case "before_agent_start":
      if (typeof result.systemPrompt === "string") event.systemPrompt = result.systemPrompt;
      return;
    // `message_end`: each handler sees the previous replacement
    // (upstream `emitMessageEnd`); a different role is ignored.
    case "message_end":
      if (
        result.message &&
        typeof result.message === "object" &&
        result.message.role === event.message.role
      ) {
        event.message = result.message;
      }
      return;
    // Boundary events (`emitBoundary`): `entries` / `continue` chain.
    case "turn_end":
    case "agent_before_settle":
      if (Array.isArray(result.entries)) event.entries = result.entries;
      if (typeof result.continue === "boolean") event.continue = result.continue;
      return;
    // `tool_result` patches accumulate (upstream `emitToolResult`).
    case "tool_result":
      if (Array.isArray(result.content)) event.content = result.content;
      if (result.details !== undefined) event.details = result.details;
      if (typeof result.isError === "boolean") event.isError = result.isError;
      return;
    default:
      return;
  }
}

/** Events whose handler errors propagate instead of being isolated (upstream
 *  `emitToolCall` / `emitUserBash` rethrow; every other emitter reports the
 *  error and keeps running the remaining handlers). */
const __PI_THROWING_EVENTS = new Set(["tool_call", "user_bash"]);

/**
 * Host-invoked: run the registered `ctx.ui.onTerminalInput` handlers over one
 * raw input chunk.
 *
 * Upstream's contract (`types.ts:115`) is that a handler returns
 * `{ consume?, data? }` or nothing: nothing observes, `data` replaces what
 * the editor receives, and `consume: true` swallows it. Handlers run in
 * registration order and the first `consume` ends the chain — later handlers
 * do not see input one of them already took.
 *
 * Never throws: an input path that can raise would take the whole read loop
 * down for one bad plugin, and this is called once per keystroke.
 */
globalThis._pi_terminal_input = function (dataJson) {
  let current = "";
  try {
    const parsed = JSON.parse(String(dataJson));
    if (typeof parsed === "string") current = parsed;
  } catch (_error) {
    return JSON.stringify({ consume: false, data: null });
  }
  let rewritten = null;
  for (const handler of __pi_terminal_input_handlers.slice()) {
    let answer;
    try {
      answer = handler(current);
    } catch (_error) {
      continue;
    }
    if (!answer || typeof answer !== "object") continue;
    if (typeof answer.data === "string") {
      current = answer.data;
      rewritten = current;
    }
    if (answer.consume === true) {
      return JSON.stringify({ consume: true, data: rewritten });
    }
  }
  return JSON.stringify({ consume: false, data: rewritten });
};

/**
 * Deliver an event payload (JSON string) to subscribed handlers.
 * Returns a JSON string of `{ handled, subscribers, results, errored }`
 * so the host can inspect what the extension actually did.
 *
 * Async handlers are awaited; the host sees the resolved value
 * once the JS-side promise settles.
 *
 * @param {string} eventJson
 */
globalThis._pi_dispatch = async function _pi_dispatch(eventJson) {
  let parsed;
  try {
    parsed = typeof eventJson === "string" ? JSON.parse(eventJson) : eventJson;
  } catch (e) {
    return JSON.stringify({
      handled: false,
      subscribers: 0,
      results: [],
      errored: { message: "malformed event JSON: " + (e && e.message ? e.message : String(e)) },
    });
  }
  if (!parsed || typeof parsed !== "object" || typeof parsed.type !== "string") {
    return JSON.stringify({
      handled: false,
      subscribers: 0,
      results: [],
      errored: { message: "event missing `type`" },
    });
  }
  // Aliases resolve here as well as at `pi.on`, so a handler registered
  // under either spelling is found by the canonical name the host emits.
  const handlers = _pi.handlers[canonicalEventName(parsed.type)] || [];
  const ctx = buildCtx({
    mode: parsed._ctx_mode,
    hasUI: parsed._ctx_hasUI,
    cwd: parsed._ctx_cwd,
    projectTrusted: parsed._ctx_projectTrusted,
  });
  /** @type {any[]} */
  const results = [];
  /** @type {{message: string}[]} */
  const errors = [];
  const propagates = __PI_THROWING_EVENTS.has(parsed.type);
  for (const h of handlers) {
    let result;
    try {
      result = h(parsed, ctx);
      if (result && typeof result.then === "function") result = await result;
    } catch (e) {
      errors.push({ message: e && e.message ? e.message : String(e) });
      if (propagates) break;
      // The failed handler contributes no result; the rest still run.
      continue;
    }
    results.push(result == null ? null : result);
    feedForward(parsed, result);
    // `project_trust` (`runner.ts:emitProjectTrustEvent`): the first handler
    // that answers yes/no wins and the rest never run; `undecided` falls
    // through. Running the remaining handlers would, for example, show a
    // second trust prompt after the first one was answered.
    if (
      parsed.type === "project_trust" &&
      result &&
      (result.trusted === "yes" || result.trusted === "no")
    ) {
      break;
    }
    // `before_provider_request`: a non-undefined return *is* the new payload.
    if (parsed.type === "before_provider_request" && result !== undefined && result !== null) {
      parsed.payload = result;
    }
  }
  const errored = errors.length > 0 ? errors[0] : null;
  // Lets the host notice `pi.registerMcpServer` calls made inside handlers.
  if ((globalThis.__pi_mcp_version | 0) > 0) parsed._pi_mcp_version = globalThis.__pi_mcp_version;
  if ((globalThis.__pi_virtual_models_version | 0) > 0) {
    parsed._pi_virtual_models_version = globalThis.__pi_virtual_models_version;
  }
  return JSON.stringify({
    handled: handlers.length > 0,
    subscribers: handlers.length,
    results,
    errored,
    errors,
    // The event object the handlers received, after in-place mutation.
    // Upstream hooks patch tool arguments by mutating `event.input`;
    // the host reads the patched value back off this field (LUM-1330).
    event: parsed,
  });
};

globalThis._pi_registered_tools = function _pi_registered_tools() {
  const names = [];
  for (const name of _pi.tools.keys()) names.push(name);
  return JSON.stringify({ tools: names });
};

/**
 * List the prompt contributions (snippet + guidelines) of every tool
 * registered so far. Returns a JSON string with
 * `{ tools: [{ name, snippet, guidelines }] }`; `snippet` is `null` when
 * the extension did not declare `promptSnippet`. The host uses this to
 * describe extension tools in the system prompt.
 */
globalThis._pi_registered_tool_prompts = function _pi_registered_tool_prompts() {
  const tools = [];
  for (const tool of _pi.tools.values()) {
    tools.push({
      name: tool.name,
      snippet: typeof tool.promptSnippet === "string" ? tool.promptSnippet : null,
      guidelines: Array.isArray(tool.promptGuidelines) ? tool.promptGuidelines : [],
    });
  }
  return JSON.stringify({ tools });
};

/**
 * Run a tool's optional `prepareArguments` shim over raw argument JSON.
 *
 * Called by the host before it coerces a model-issued tool call, mirroring
 * upstream's `prepareArguments` → validate order
 * (`packages/agent/src/agent-loop.ts:594-597`). Resolves to a JSON string:
 *
 * * `{ ok: true, prepared: false }` — the tool declares no shim.
 * * `{ ok: true, prepared: true, arguments: <value> }` — the rewritten
 *   arguments. `undefined` from the shim is encoded as `null`, which is
 *   what upstream would hand to the validator.
 * * `{ ok: false, error: <message> }` — the shim threw, or its return value
 *   was not JSON-serialisable. The host surfaces this as the tool call's
 *   error, the same shape an upstream validation failure takes.
 *
 * @param {string} name
 * @param {string} argsJson
 */
globalThis._pi_prepare_tool_arguments = function _pi_prepare_tool_arguments(name, argsJson) {
  const entry = _pi.tools.get(String(name));
  if (!entry || typeof entry._prepareArguments !== "function") {
    return JSON.stringify({ ok: true, prepared: false });
  }
  let args;
  try {
    args = argsJson == null ? {} : typeof argsJson === "string" ? JSON.parse(argsJson) : argsJson;
  } catch (e) {
    return JSON.stringify({
      ok: false,
      error: "invalid tool args: " + (e && e.message ? e.message : String(e)),
    });
  }
  let prepared;
  try {
    prepared = entry._prepareArguments(args);
  } catch (e) {
    return JSON.stringify({
      ok: false,
      error: e && e.message ? e.message : String(e),
    });
  }
  try {
    return JSON.stringify({
      ok: true,
      prepared: true,
      arguments: prepared === undefined ? null : prepared,
    });
  } catch (e) {
    return JSON.stringify({
      ok: false,
      error: "prepareArguments returned a value that cannot be serialised: " +
        (e && e.message ? e.message : String(e)),
    });
  }
};

/**
 * Run a tool's `prepareLoadout(loadout)` (`ToolDefinition.prepareLoadout`).
 * `loadoutJson` holds the session's tools as data (`declared`, `callable`,
 * `registered`, plus `exposures`, `namespaces`, `guidelines` by tool name); the
 * methods of upstream's `ToolLoadout` are rebuilt over it here. Resolves to a
 * JSON string: `{ ok: true, present: false }` without a callback, else
 * `{ ok: true, present: true, changes }` (`{}` when it returned nothing), or
 * `{ ok: false, error }` when it threw.
 *
 * @param {string} name
 * @param {string} loadoutJson
 */
globalThis._pi_prepare_loadout = function _pi_prepare_loadout(name, loadoutJson) {
  const entry = _pi.tools.get(String(name));
  if (!entry || typeof entry._prepareLoadout !== "function") {
    return JSON.stringify({ ok: true, present: false });
  }
  try {
    const data = JSON.parse(loadoutJson);
    const exposures = data.exposures || {};
    const namespaces = data.namespaces || {};
    const guidelines = data.guidelines || {};
    const loadout = {
      declared: data.declared || [],
      callable: data.callable || [],
      registered: data.registered || [],
      getExposure: (toolName) => exposures[toolName] || "direct",
      getNamespace: (toolName) => namespaces[toolName],
      getPromptGuidelines: (toolName) => guidelines[toolName] || [],
    };
    const changes = entry._prepareLoadout(loadout);
    return JSON.stringify({
      ok: true,
      present: true,
      changes: changes === undefined || changes === null ? {} : changes,
    });
  } catch (e) {
    return JSON.stringify({ ok: false, error: e && e.message ? e.message : String(e) });
  }
};

/**
 * Run a tool's `reachesTools(input)` (`ToolDefinition.reachesTools`): `"all"`
 * or the words of the input that may name the tools the call reaches. Same
 * reply envelope as `_pi_prepare_loadout`, with `reach` in place of `changes`.
 *
 * @param {string} name
 * @param {string} inputJson
 */
globalThis._pi_tool_reaches = function _pi_tool_reaches(name, inputJson) {
  const entry = _pi.tools.get(String(name));
  if (!entry || typeof entry._reachesTools !== "function") {
    return JSON.stringify({ ok: true, present: false });
  }
  try {
    const input = inputJson == null || inputJson === "" ? {} : JSON.parse(inputJson);
    const reach = entry._reachesTools(input);
    return JSON.stringify({
      ok: true,
      present: true,
      reach: reach === "all" ? "all" : Array.isArray(reach) ? reach.map(String) : [],
    });
  } catch (e) {
    return JSON.stringify({ ok: false, error: e && e.message ? e.message : String(e) });
  }
};

/**
 * Install the command line's extension flag values. `json` is an object of
 * `name -> string | true` (see `pi_extensions::cli_flags`).
 */
globalThis._pi_set_cli_flag_values = function _pi_set_cli_flag_values(json) {
  _pi.cliFlagValues = new Map();
  let parsed = {};
  try {
    parsed = JSON.parse(json || "{}") || {};
  } catch (_err) {
    parsed = {};
  }
  for (const [name, value] of Object.entries(parsed)) {
    if (typeof value === "string" || value === true) _pi.cliFlagValues.set(name, value);
  }
};

/**
 * List the flags registered with `pi.registerFlag`. Returns a JSON string
 * with `{ flags: [{ name, type, description }] }`.
 */
globalThis._pi_registered_flags = function _pi_registered_flags() {
  const flags = [];
  for (const flag of _pi.flags.values()) {
    flags.push({ name: flag.name, type: flag.type, description: flag.description });
  }
  return JSON.stringify({ flags });
};

globalThis._pi_known_event_names = function _pi_known_event_names() {
  return JSON.stringify({ events: Object.keys(_pi.handlers) });
};

/**
 * List the slash commands registered so far, in registration order.
 * Returns a JSON string with `{ commands: [{ name, description }] }`.
 * The host uses this as the source of truth for `/help` and for
 * deciding whether a typed `/name` belongs to an extension.
 */
globalThis._pi_registered_commands = function _pi_registered_commands() {
  const commands = [];
  for (const cmd of _pi.commands.values()) {
    commands.push({ name: cmd.name, description: cmd.description || "" });
  }
  return JSON.stringify({ commands });
};

/**
 * Invoke a registered command handler. The upstream signature is
 * `handler(args: string, ctx: ExtensionCommandContext)`, so the raw
 * argument string is forwarded verbatim and the host supplies the
 * same `ctx` shape event handlers get.
 *
 * Resolves to a JSON string with `{ handled, isError, result, error }`:
 * `handled` is false when no command of that name exists (the caller
 * can then fall through to its own "unknown command" path), and
 * `result` carries the handler's return value normalised to JSON
 * (`null` for `undefined`) so a command can echo text back.
 *
 * @param {string} name
 * @param {string} args
 * @param {string} ctxJson
 */
globalThis._pi_execute_command = function _pi_execute_command(name, args, ctxJson) {
  const entry = _pi.commands.get(String(name));
  if (!entry || typeof entry._handler !== "function") {
    return JSON.stringify({ handled: false, isError: false, result: null, error: null });
  }
  let ctxExtra = {};
  try {
    ctxExtra = ctxJson ? JSON.parse(String(ctxJson)) : {};
  } catch (_e) {
    ctxExtra = {};
  }
  const ctx = buildCtx(ctxExtra);
  const argsText = args == null ? "" : String(args);

  const stringify = (isError, result, error) => {
    let json;
    try {
      json = JSON.stringify({ handled: true, isError, result, error });
    } catch (e) {
      json = JSON.stringify({
        handled: true,
        isError: true,
        result: null,
        error: "command result is not JSON-serializable: " + (e && e.message ? e.message : String(e)),
      });
    }
    return json === undefined
      ? JSON.stringify({ handled: true, isError, result: null, error })
      : json;
  };

  const finalize = (value) => {
    if (value === undefined) return stringify(false, null, null);
    if (typeof value === "function") return stringify(false, null, null);
    return stringify(false, value, null);
  };

  let result;
  try {
    result = entry._handler(argsText, ctx);
  } catch (e) {
    return stringify(true, null, e && e.message ? e.message : String(e));
  }
  if (result && typeof result.then === "function") {
    return result
      .then(finalize)
      .catch((e) => stringify(true, null, e && e.message ? e.message : String(e)));
  }
  return finalize(result);
};

/**
 * Pick the usable entries of a `ProviderConfig.images` / `.classifiers`
 * table: `{ "<api id>": { <method>(...) } }`. An entry without the method is a
 * `TypeError` like every other malformed `register*` argument.
 */
function collectProviderApiImpls(table, method) {
  const impls = Object.create(null);
  const apis = [];
  if (table === undefined || table === null) return { apis, impls };
  if (typeof table !== "object" || Array.isArray(table)) {
    throw new TypeError("pi.registerProvider: `" + (method === "classify" ? "classifiers" : "images") + "` must be an object keyed by api");
  }
  for (const api of Object.keys(table)) {
    const impl = table[api];
    if (impl === undefined) continue;
    if (!impl || typeof impl[method] !== "function") {
      throw new TypeError("pi.registerProvider: `" + api + "` implementation must define " + method + "()");
    }
    impls[api] = impl;
    apis.push(api);
  }
  return { apis, impls };
}

/** Host reader behind `JsExtensionHost::registered_provider_apis`. */
globalThis.__pi_registered_provider_apis = function (provider) {
  const entry = _pi.providers.get(String(provider));
  return JSON.stringify({
    images: entry && entry.images ? Object.keys(entry.images) : [],
    classifiers: entry && entry.classifiers ? Object.keys(entry.classifiers) : [],
  });
};

/**
 * Send one provider registration to the host and remember the callbacks that
 * cannot cross the ABI.
 *
 * @param {object} payload host-facing wire shape
 * @param {{name:string, streamSimple:Function|null, oauth:any}} callbacks
 */
function sendProviderRegistration(payload, callbacks) {
  if (typeof globalThis.host_register_provider !== "function") {
    throw new Error("pi.registerProvider is not available in this host build");
  }
  // The host validates and throws on a bad registration; let it propagate —
  // but only remember the handler once it was accepted, so a rejected
  // registration cannot leave a callable `streamSimple` behind.
  globalThis.host_register_provider(JSON.stringify(payload));
  _pi.providers.set(callbacks.name, callbacks);
}

/**
 * Back the native `Provider` object overload of `pi.registerProvider`.
 *
 * @param {any} provider upstream `Provider` shape
 */
function registerNativeProvider(provider) {
  const id =
    typeof provider.id === "string" && provider.id
      ? provider.id
      : typeof provider.name === "string"
        ? provider.name
        : "";
  if (!id) {
    throw new TypeError("pi.registerProvider: native provider must have a non-empty `id`");
  }
  let models = [];
  if (typeof provider.getModels === "function") {
    const listed = provider.getModels();
    if (Array.isArray(listed)) models = listed;
  } else if (Array.isArray(provider.models)) {
    models = provider.models;
  }
  const payload = { name: id, native: true };
  if (typeof provider.name === "string") payload.displayName = provider.name;
  if (typeof provider.baseUrl === "string") payload.baseUrl = provider.baseUrl;
  if (typeof provider.apiKey === "string") payload.apiKey = provider.apiKey;
  if (typeof provider.api === "string" && provider.api) {
    payload.api = provider.api;
  } else if (models[0] && typeof models[0].api === "string" && models[0].api) {
    // A native provider may only declare its api family per model; the host
    // routes the provider as a whole, so the first model's family is used.
    payload.api = models[0].api;
  }
  if (models.length > 0) payload.models = models;
  const streamSimple = typeof provider.streamSimple === "function" ? provider.streamSimple : null;
  if (streamSimple) payload.hasStreamSimple = true;
  const rawOauth =
    provider.oauth ||
    (provider.auth && typeof provider.auth === "object" ? provider.auth.oauth : null);
  const oauthFlags = normalizeOAuthBlock(rawOauth);
  if (oauthFlags) payload.oauth = oauthFlags;
  sendProviderRegistration(payload, { name: id, streamSimple, oauth: rawOauth || null });
}

/**
 * Run one `streamSimple` handler registered via `pi.registerProvider`.
 *
 * The host calls this with the upstream `Model` / `Context` /
 * `SimpleStreamOptions` JSON it built and receives
 * `{ ok: true, events: [...] }` or `{ ok: false, error }`. Events are
 * collected by draining the handler's `AssistantMessageEventStream` — the
 * host delivers them in order, but only after the handler finished.
 *
 * @param {string} name
 * @param {string} modelJson
 * @param {string} contextJson
 * @param {string} optionsJson
 */
globalThis._pi_provider_stream_simple = async function _pi_provider_stream_simple(
  name,
  modelJson,
  contextJson,
  optionsJson,
) {
  const fail = (message) => JSON.stringify({ ok: false, error: message });
  const entry = _pi.providers.get(String(name));
  if (!entry || typeof entry.streamSimple !== "function") {
    return fail("provider `" + String(name) + "` has no streamSimple handler");
  }
  let model;
  let context;
  let options;
  try {
    model = modelJson ? JSON.parse(String(modelJson)) : {};
    context = contextJson ? JSON.parse(String(contextJson)) : {};
    options = optionsJson ? JSON.parse(String(optionsJson)) : {};
  } catch (e) {
    return fail("invalid streamSimple arguments: " + (e && e.message ? e.message : String(e)));
  }
  try {
    const stream = entry.streamSimple(model, context, options);
    return JSON.stringify({ ok: true, events: await collectProviderEvents(stream) });
  } catch (e) {
    return fail(e && e.message ? e.message : String(e));
  }
};

/**
 * Execute a previously registered tool by name. Used by the host when
 * the LLM dispatches a tool call. Resolves to a JSON string with
 * `{ content, details, isError }` matching the wire shape on
 * `ToolResult`.
 *
 * The JS-side tool callback receives `(args, ctx)` where `args` is the
 * parsed arguments object and `ctx` is a minimal ExecutionContext.
 *
 * @param {string} name
 * @param {string} argsJson
 */
globalThis._pi_execute_tool = function _pi_execute_tool(name, argsJson, toolCallId) {
  const entry = _pi.tools.get(String(name));
  if (!entry) {
    return JSON.stringify({
      isError: true,
      content: [{ type: "text", text: "unknown tool: " + String(name) }],
      details: null,
    });
  }
  return __pi_run_tool_entry(entry, argsJson, toolCallId);
};

// Run one registered tool entry. Split out of `_pi_execute_tool` so a
// nested `AgentSession` can dispatch through its **own** tool map instead
// of the process-global `_pi.tools` — two workflow children running
// concurrently must not see or overwrite each other's tools, and a child
// registers its session tools (built-ins plus `customTools`) under names
// the parent never added.
globalThis.__pi_run_tool_entry = function __pi_run_tool_entry(entry, argsJson, toolCallId) {
  let args;
  try {
    args = argsJson == null ? {} : typeof argsJson === "string" ? JSON.parse(argsJson) : argsJson;
  } catch (e) {
    return JSON.stringify({
      isError: true,
      content: [{ type: "text", text: "invalid tool args: " + (e && e.message ? e.message : String(e)) }],
      details: null,
    });
  }
  // The host installs `_pi_tool_ctx` (mode / hasUI / cwd) once at
  // startup so a tool's `execute(...)` sees the same session context
  // events and commands get — `ctx.hasUI` decides whether
  // `ctx.ui.confirm` can prompt.
  let toolCtx = { mode: "print", hasUI: false, cwd: "" };
  try {
    if (typeof globalThis._pi_tool_ctx === "string") {
      toolCtx = JSON.parse(globalThis._pi_tool_ctx);
    }
  } catch (_e) {
    // Keep the non-interactive default.
  }
  const ctx = buildCtx({ ...toolCtx, toolCallId: typeof toolCallId === "string" ? toolCallId : undefined });
  let result;
  try {
    // Upstream `ToolDefinition.execute` is positional:
    // `execute(toolCallId, params, signal, onUpdate, ctx)`
    // (`packages/coding-agent/src/core/extensions/types.ts:482`). It is
    // called that way here so a verbatim upstream extension — which
    // declares five parameters and reads `params.name`, not `args.name`
    // — runs correctly. `signal` / `onUpdate` are `undefined` because
    // this host has no mid-tool cancellation channel or progress
    // callback yet; upstream's own optional-parameter tools pass them
    // through untouched, so `undefined` is the honest value.
    result = entry._exec(toolCallId, args, undefined, undefined, ctx);
  } catch (e) {
    return JSON.stringify({
      isError: true,
      content: [{ type: "text", text: e && e.message ? e.message : String(e) }],
      details: null,
    });
  }
  const finalize = (r) => {
    if (!r || typeof r !== "object") {
      return JSON.stringify({
        isError: false,
        content: [{ type: "text", text: "" }],
        details: null,
      });
    }
    const content = Array.isArray(r.content) ? r.content : [];
    const details = r.details === undefined ? null : r.details;
    const isError = r.isError === true;
    return JSON.stringify({ isError, content, details });
  };
  if (result && typeof result.then === "function") {
    return result.then(finalize).catch((e) => {
      return JSON.stringify({
        isError: true,
        content: [{ type: "text", text: e && e.message ? e.message : String(e) }],
        details: null,
      });
    });
  }
  return finalize(result);
};


// ---------------------------------------------------------------------------
// Pure module registry.
//
// A "pure" JS module is one whose exports are stateless functions the host
// wants to call synchronously without going through the RPC hostcall lane
// (e.g. grok-mermaid's `render(src) -> MermaidArt`). Unlike extensions,
// pure modules don't register tools/commands/hooks, so the host can eval
// them once with `load_pure`, capture the named exports, and dispatch
// later invocations straight to a JS call. The capture happens at the end
// of the rewritten module body, so by then every `const` binding has
// left its TDZ and `typeof` references resolve cleanly.
// ---------------------------------------------------------------------------

globalThis._pi_pure_registry = Object.create(null);


globalThis._pi_invoke_pure = function _pi_invoke_pure(id, exportName, argsJson) {
  if (typeof id !== "string" || !id) {
    return JSON.stringify({ ok: false, error: "pure module id must be a non-empty string" });
  }
  if (typeof exportName !== "string" || !exportName) {
    return JSON.stringify({ ok: false, error: "export name must be a non-empty string" });
  }
  const mod = globalThis._pi_pure_registry[id];
  if (!mod) {
    return JSON.stringify({
      ok: false,
      error: "pure module not registered: " + id,
    });
  }
  const fn = mod[exportName];
  if (typeof fn !== "function") {
    const known = Object.keys(mod).join(", ") || "<no exports>";
    return JSON.stringify({
      ok: false,
      error: "unknown export '" + exportName + "' on pure module '" + id + "' (have: " + known + ")",
    });
  }
  let args;
  if (argsJson == null || argsJson === "") {
    args = undefined;
  } else if (typeof argsJson === "string") {
    try {
      args = JSON.parse(argsJson);
    } catch (e) {
      return JSON.stringify({
        ok: false,
        error: "invalid args JSON: " + (e && e.message ? e.message : String(e)),
      });
    }
  } else {
    args = argsJson;
  }
  let result;
  try {
    result = args === undefined ? fn() : fn(args);
  } catch (e) {
    return JSON.stringify({
      ok: false,
      error: "pure export threw: " + (e && e.message ? e.message : String(e)),
    });
  }
  return JSON.stringify({ ok: true, result: result });
};

// ---------------------------------------------------------------------------
// `node:*` builtin virtual modules
//
// Upstream runs extensions on Node/Bun, so the examples under
// `packages/coding-agent/examples/extensions/` import `node:fs`,
// `node:fs/promises`, `node:os`, `node:buffer`, `node:crypto`
// and read the `process` global directly. The embedded QuickJS runtime has no
// operating-system surface of its own, so every call below goes through
// the single `host_node_call(op, argsJson)` host import installed by
// `JsExtensionHost` (native-only, like the rest of the extension host).
//
// The *sync* API of each module is the source of truth: the host bridge
// is synchronous, so `node:fs/promises` and the callback forms are thin
// wrappers over it. Deliberate divergences from Node are documented in
// `crates/pi-extensions/docs/NODE_BUILTINS.md`:
//
//   - errors carry Node's `code` / `syscall` / `path` but the message
//     text comes from Rust's `io::Error`;
//   - `fs.mkdirSync(path, {recursive: true})` returns `undefined`
//     instead of the first created directory;
//   - `node:stream`, `node:http`, … are not provided: importing them
//     fails with the readable "unsupported import" error that lists what
//     exists.
// ---------------------------------------------------------------------------

/**
 * Call a host bridge op and unwrap the JSON envelope.
 *
 * The Rust side returns `{"ok":true,"value":…}` or
 * `{"ok":false,"code":…,"message":…,"syscall":…,"path":…}` and never
 * throws, so the Node-shaped `Error` extensions branch on is built here,
 * in one place.
 *
 * `payload` is the optional third argument: a `Uint8Array` the host reads in
 * place instead of receiving a re-encoded copy of it. Only the byte-oriented
 * ops pass one — `string_decoder` today, `buffer` / `fs` as they move — and
 * for them it is the difference between a pointer hand-off and a
 * JSON array of one number per byte.
 *
 * @param {string} op
 * @param {object} [args]
 * @param {Uint8Array} [payload]
 */
function __pi_node_call(op, args, payload) {
  const json = JSON.stringify(args || {});
  // The payload is an *optional* argument, and "absent" has to arrive as
  // absent: the engine's argument binding treats a passed-in `undefined` as
  // a value to convert, and fails the call rather than skipping the
  // parameter. Two call sites, not a branch worth optimising away.
  const raw =
    payload === undefined
      ? globalThis.host_node_call(op, json)
      : globalThis.host_node_call(op, json, payload);
  let envelope = null;
  try {
    envelope = JSON.parse(raw);
  } catch (_e) {
    throw new Error("pi extension host returned malformed JSON for `" + op + "`");
  }
  if (envelope && envelope.ok === true) return envelope.value;
  // An envelope may name the constructor to throw, which is how
  // `performance.measure` produces a `DOMException` with node's legacy
  // `SyntaxError` name and code 12 rather than a plain `SyntaxError`. No
  // other op sets `name` — they set `code`, which is node's own convention
  // and stays on the error as a property — so this branch is reached by
  // exactly one caller.
  const name = envelope && typeof envelope.name === "string" ? envelope.name : null;
  // A *numeric* `domCode` is what makes the throw a `DOMException`. A bare
  // `name` is not enough: `performance.mark()` with no name is a plain
  // `TypeError` on node with `code === "ERR_MISSING_ARGS"`, so throwing
  // `new DOMException(message, "TypeError")` for it would make
  // `error instanceof DOMException` true where node says false.
  const domCode = envelope && typeof envelope.domCode === "number" ? envelope.domCode : null;
  const message =
    envelope && typeof envelope.message === "string"
      ? envelope.message
      : "pi extension host call `" + op + "` failed";
  let err;
  let isDomException = false;
  if (domCode !== null && typeof DOMException === "function") {
    // The one caller is `performance.measure`, and node raises a
    // `DOMException` whose legacy code table maps `"SyntaxError"` to 12.
    err = new DOMException(message, name);
    isDomException = true;
    // `new DOMException(message, "SyntaxError")` already answers `code`
    // with 12: this engine keeps the legacy table in
    // `js_dom_exception_names_table` and `js_domexception_get_code` walks
    // it on first read. Defining an own `code` here would also be *wrong*:
    // node leaves `code` on the prototype, so an own property shows up in
    // `Object.getOwnPropertyNames(err)` where node reports only `stack`.
  } else if (
    name !== null &&
    typeof globalThis.__pi_error_constructors === "object" &&
    globalThis.__pi_error_constructors !== null &&
    typeof globalThis.__pi_error_constructors[name] === "function"
  ) {
    // A constructor that is not a global. `WebAssembly.CompileError` and
    // its two siblings are the only ones: node hangs them off the
    // namespace, so `globalThis[name]` is `undefined` and the branch above
    // would hand back a plain `Error` — which passes every "did it throw"
    // check and fails every `instanceof WebAssembly.LinkError` one, which
    // is the check a consumer actually writes.
    err = new globalThis.__pi_error_constructors[name](message);
  } else if (name !== null && typeof globalThis[name] === "function") {
    err = new globalThis[name](message);
  } else {
    err = new Error(message);
  }
  // A `DOMException`'s `code` is the numeric legacy table entry on node,
  // never the host's string error code, so the string path is skipped
  // for it. Assigning would also clobber the number installed above.
  if (!isDomException && envelope && typeof envelope.code === "string") err.code = envelope.code;
  if (envelope && typeof envelope.syscall === "string") err.syscall = envelope.syscall;
  if (envelope && typeof envelope.path === "string") err.path = envelope.path;
  throw err;
}

/** Run `fn` on the microtask queue when the engine has one. */
function __pi_schedule(fn) {
  if (typeof queueMicrotask === "function") queueMicrotask(fn);
  else fn();
}

// ---------------------------------------------------------------------------
// Timers. `setTimeout` / `setInterval` are globals here because the host
// provides no other way to express them: `__pi_schedule` is a microtask,
// and a microtask is not a timer — it runs before the I/O the callback is
// waiting on. The elapsed time is the host's to measure, so the shim only
// owns the JS-visible handle.
//
// The handle is an object, not the integer Node's `setTimeout` returns in
// browsers, because extensions call `clearTimeout(timer.unref())` and
// `timer.hasRef()`: returning a number would make `unref` a no-op on a
// primitive and silently leave the timer armed. `refresh()` is a no-op
// because the host's pump holds one future per timer and cannot re-arm it
// from JS; it returns the handle so chained calls still work.
// ---------------------------------------------------------------------------

/** Wrap a host timer id in the handle shape extensions expect. */
function __pi_timer_handle(id) {
  return {
    _timerId: id,
    unref() {
      // A `drive()` pump is a task, not a libuv handle, so there is no
      // event-loop reference count to decrement: the timer always keeps
      // the process alive, exactly as a Node timer with no `unref` does.
      return this;
    },
    ref() {
      return this;
    },
    hasRef() {
      return true;
    },
    refresh() {
      return this;
    },
  };
}

function __pi_set_timeout(callback, delay, ...args) {
  if (typeof callback !== "function") {
    throw new TypeError("The \"callback\" argument must be of type function");
  }
  return __pi_timer_handle(host_timer_after(false, callback, Number(delay) || 0, ...args));
}

function __pi_set_interval(callback, delay, ...args) {
  if (typeof callback !== "function") {
    throw new TypeError("The \"callback\" argument must be of type function");
  }
  return __pi_timer_handle(host_timer_after(true, callback, Number(delay) || 0, ...args));
}

function __pi_clear_timer(timer) {
  if (timer == null) return;
  host_timer_clear(typeof timer === "object" ? timer._timerId : timer);
}

// `setImmediate` is a global here for the same reason `setTimeout` is: the
// host provides no other way to express "run this after the current turn,
// before I/O". It is a zero-delay one-shot timer, which is the part node
// agrees with — `setImmediate(fn)` and `setTimeout(fn, 0)` both land in the
// same check phase, and the microtask queue drains before either. The
// `...args` after the callback are forwarded, because node forwards the
// ones after the callback too: `setImmediate(fn, a, b)` calls `fn(a, b)`.
//
// The installed corpus uses `setImmediate` 127 times as a bare global, so
// leaving it as a `node:timers` module export only would refuse exactly
// the code the ecosystem writes.
function __pi_set_immediate(callback, ...args) {
  if (typeof callback !== "function") {
    throw new TypeError("The \"callback\" argument must be of type function");
  }
  return __pi_timer_handle(host_timer_after(false, callback, 0, ...args));
}

globalThis.setTimeout = __pi_set_timeout;
globalThis.setInterval = __pi_set_interval;
globalThis.setImmediate = __pi_set_immediate;
globalThis.clearTimeout = __pi_clear_timer;
globalThis.clearInterval = __pi_clear_timer;
// One handle shape for every timer in the family, so `clearImmediate` is
// literally `clearTimeout` — which is what `runtime/timers-module.js`
// already does for the module surface. The name is kept because an
// extension feature-detects `typeof clearImmediate === "function"`.
globalThis.clearImmediate = __pi_clear_timer;

// `AbortSignal.timeout(ms)` was a documented gap for the whole time the
// host had no timers: it is now a `setTimeout` that aborts. Declared here
// rather than beside the other statics because it needs the timers above.
if (typeof AbortSignalPolyfill.timeout === "undefined") {
  AbortSignalPolyfill.timeout = function timeout(ms) {
    const signal = new AbortSignalPolyfill();
    globalThis.setTimeout(() => {
      // Node rejects with `new DOMException(message, "TimeoutError")`; the
      // engine provides the class, so the reason is one too, `code: 23`
      // included. See `makeDomError` above for the fallback.
      signal._fire(
        makeDomError(
          "TimeoutError",
          "The operation was aborted due to timeout",
          23,
        ),
      );
    }, Number(ms) || 0);
    return signal;
  };
}

// ---------------------------------------------------------------------------
// `node:buffer` is Rust-owned — see `src/runtime/builtins/buffer.rs`. The
// host installs that module *after* this file has finished evaluating, so
// nothing here may capture the constructor: a `const Buffer = ...` read at
// this point would be `undefined` and every module factory below would
// close over that. This proxy resolves each lookup when it happens instead,
// which is what lets the factories that need a buffer keep reading
// `BufferCtor.from(...)` the ordinary way. The Rust-owned fragments below
// (`util`, `assert`) read it from their own scripts, since a prelude `const`
// is a global lexical binding a later `eval` can see.
//
// The four traps are the four things a function object is asked for beyond
// property access: calling it (`new Buffer(3)` is legal in Node, and so is
// the deprecated `Buffer(3)`), constructing it, `instanceof`, and reading
// `.prototype` — which `instanceof` itself consults, so the `get` trap
// alone would be enough for that one and `getPrototypeOf` is here for
// `Object.getPrototypeOf`.
// ---------------------------------------------------------------------------

const __pi_buffer_ctor = new Proxy(function Buffer() {}, {
  get(_target, key) {
    return globalThis.__pi_virtual_modules["node:buffer"].Buffer[key];
  },
  has(_target, key) {
    return key in globalThis.__pi_virtual_modules["node:buffer"].Buffer;
  },
  apply(_target, _thisArg, args) {
    const Buffer = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
    return new Buffer(...args);
  },
  construct(_target, args) {
    const Buffer = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
    return new Buffer(...args);
  },
  getPrototypeOf() {
    return globalThis.__pi_virtual_modules["node:buffer"].Buffer.prototype;
  },
});


// ---------------------------------------------------------------------------

// `node:crypto` is Rust-owned — see `src/runtime/builtins/crypto.rs`. The
// module object, the argument gate, the RFC 4122 bit fixing and the 48-bit
// rejection sampling all live there, and the `globalThis.crypto` alias is
// installed by that script because it cannot exist before the module object
// does. This file no longer defines any of it.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// `node:module` is Rust-owned — see `src/runtime/builtins/module.rs`; that
// fragment registers both specifiers into `globalThis.__pi_virtual_modules`.
// ---------------------------------------------------------------------------

// ===========================================================================
// SDK virtual modules — `@earendil-works/*` (LUM-1120)
//
// Upstream extensions import pi's own SDK packages, not just Node builtins:
//
//   @earendil-works/pi-tui           Text / Box / Container / … components
//   @earendil-works/pi-coding-agent  defineTool / getAgentDir / DynamicBorder
//   @earendil-works/pi-ai            Type / StringEnum / uuidv7 / contentText
//   @earendil-works/pi-agent-core    (type-only in the upstream examples)
//   @earendil-works/pi-ai/compat     provider registry + event stream; the
//                                    builtin provider factories are gaps
//
// The packages used to be published under the `@mariozechner/` scope, so every
// specifier is registered under both scopes as well as the bare package name.
//
// The extension host drives the real region surface (header / footer /
// widgets / editor component / overlay) through `ctx.ui`, so the component
// classes below are the renderables that surface consumes: they implement the
// constructor surface upstream code uses and `render(width)` returns strings.
// A component an extension hands to `ctx.ui.setWidget` / `setHeader` /
// `setFooter` / `setEditorComponent` / `custom` is registered here under a
// numeric id and rendered by the Rust TUI through
// `__pi_ui_render_component`; see the component registry near
// `makeUiContext` and `docs/SDK_MODULES.md`.
//
// Hard rule, in two halves, because ESM draws a line a bare object does not.
// A *named import* of a name this file does not declare is a link-time error,
// so the rewriter checks the imported names before the module runs and throws
// `ERR_PI_SDK_UNKNOWN_EXPORT` naming the specifier and the export. A *property
// read* of the same name is not an error in a real ESM namespace object, so it
// yields `undefined` — `pi-background-tasks` probes a host-injected helper with
// `Reflect.get` and explicitly supports its absence, and throwing there kills a
// package that works on pi TS. Names upstream imports but this shim cannot
// back are a third case: they are *declared* gaps, and both forms throw
// `ERR_PI_SDK_UNIMPLEMENTED` naming the specifier, the export and the doc.
// `globalThis.__pi_sdk_manifest()` returns the machine-readable per-specifier
// inventory (implemented / documented gaps) so `tests/sdk_modules.rs` checks it
// against the upstream examples.
// ===========================================================================

// --- ANSI / width helpers -------------------------------------------------
//
// The five rules below are Rust (`src/tui/text.rs`, `crate::tui`) and this
// block is only the transport. They were JavaScript until the fourteenth
// round, and what they were is worth recording because the difference is not
// a refactor:
//
//   * the width table was ~30 hand-written `East_Asian_Width` ranges, and it
//     was wrong in both directions — `U+1F680` (ROCKET) fell between its two
//     emoji ranges and measured one column, and no range table can express
//     "this seven-code-point ZWJ sequence is one two-column glyph";
//   * `truncateToWidth` did not know an escape sequence from a letter, so a
//     styled string was cut by counting `ESC [ 3 1 m` as five visible
//     columns, and the result was left with the colour of the text that had
//     been cut away.
//
// The host functions are absent in a context that has no host bridge (a
// module evaluated outside the extension runtime), so each one keeps a
// fallback rather than throwing: the SDK exports still return *something*
// there, and `tests/sdk_modules.rs` exercises them through the real bridge.
const __pi_tui_host = {
  visibleWidth: globalThis.host_tui_visible_width,
  strip: globalThis.host_tui_strip_sequences,
  truncate: globalThis.host_tui_truncate,
  wrap: globalThis.host_tui_wrap,
};

function __pi_sdk_strip_terminal_sequences(text) {
  if (typeof __pi_tui_host.strip !== "function") return String(text);
  return __pi_tui_host.strip(String(text));
}

function __pi_sdk_visible_width(text) {
  if (typeof __pi_tui_host.visibleWidth !== "function") return String(text).length;
  return __pi_tui_host.visibleWidth(String(text));
}

function __pi_sdk_truncate_to_width(text, maxWidth, ellipsis, pad) {
  const source = text === undefined || text === null ? "" : String(text);
  const limit = Math.max(0, Math.floor(Number(maxWidth) || 0));
  const marker = ellipsis === undefined ? "..." : String(ellipsis);
  if (typeof __pi_tui_host.truncate !== "function") return source;
  return __pi_tui_host.truncate(source, limit, marker, pad === true);
}

function __pi_sdk_wrap_text(text, width) {
  if (text === undefined || text === null) return [""];
  const source = String(text);
  if (typeof __pi_tui_host.wrap !== "function") return [source];
  const limit = Number(width) > 0 ? Math.floor(Number(width)) : 1;
  const lines = JSON.parse(__pi_tui_host.wrap(source, limit));
  return Array.isArray(lines) && lines.length > 0 ? lines : [""];
}

function __pi_sdk_hyperlink(text, url) {
  return "\x1b]8;;" + String(url) + "\x1b\\" + String(text) + "\x1b]8;;\x1b\\";
}

const __pi_sdk_cursor_marker = "\x1b_pi:c\x07";

// --- keys -----------------------------------------------------------------

const __pi_sdk_legacy_keys = {
  "\x1b": "escape",
  "\x1c": "ctrl+\\",
  "\x1d": "ctrl+]",
  "\x1f": "ctrl+-",
  "\x1b\x1b": "ctrl+alt+[",
  "\x1b\x1c": "ctrl+alt+\\",
  "\x1b\x1d": "ctrl+alt+]",
  "\x1b\x1f": "ctrl+alt+-",
  "\t": "tab",
  "\r": "enter",
  "\n": "enter",
  "\x1bOM": "enter",
  "\x00": "ctrl+space",
  " ": "space",
  "\x7f": "backspace",
  "\x08": "backspace",
  "\x1b[Z": "shift+tab",
  "\x1b\r": "alt+enter",
  "\x1b ": "alt+space",
  "\x1b\x7f": "alt+backspace",
  "\x1b\b": "alt+backspace",
  "\x1bB": "alt+left",
  "\x1bF": "alt+right",
  "\x1b[A": "up",
  "\x1b[B": "down",
  "\x1b[C": "right",
  "\x1b[D": "left",
  "\x1b[H": "home",
  "\x1bOH": "home",
  "\x1b[F": "end",
  "\x1bOF": "end",
  "\x1b[3~": "delete",
  "\x1b[5~": "pageUp",
  "\x1b[6~": "pageDown",
};

function __pi_sdk_parse_key(data) {
  if (typeof data !== "string") return undefined;
  if (Object.prototype.hasOwnProperty.call(__pi_sdk_legacy_keys, data)) return __pi_sdk_legacy_keys[data];
  if (data.length === 2 && data.charCodeAt(0) === 27) {
    const code = data.charCodeAt(1);
    if (code >= 1 && code <= 26) return "ctrl+alt+" + String.fromCharCode(code + 96);
    if ((code >= 97 && code <= 122) || (code >= 48 && code <= 57)) return "alt+" + data[1];
  }
  if (data.length === 1) {
    const code = data.charCodeAt(0);
    if (code >= 1 && code <= 26) return "ctrl+" + String.fromCharCode(code + 96);
    if (code >= 32 && code <= 126) return data;
  }
  return undefined;
}

function __pi_sdk_matches_key(data, keyId) {
  if (typeof keyId !== "string") return false;
  const parsed = __pi_sdk_parse_key(data);
  if (parsed === keyId) return true;
  if (keyId === "escape" && parsed === "esc") return true;
  if (keyId === "return" && parsed === "enter") return true;
  return false;
}

function __pi_sdk_is_event(data, flag) {
  if (typeof data !== "string") return false;
  // Bracketed paste must never be mistaken for a Kitty protocol event.
  if (data.indexOf("\x1b[200~") !== -1) return false;
  const suffixes = ["u", "~", "A", "B", "C", "D", "H", "F"].map((tail) => ":" + flag + tail);
  for (const suffix of suffixes) if (data.indexOf(suffix) !== -1) return true;
  return false;
}

function __pi_sdk_make_key_object() {
  const base = {};
  const names = [
    "escape", "enter", "return", "tab", "space", "backspace", "delete", "insert",
    "up", "down", "left", "right", "home", "end", "pageUp", "pageDown",
    "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12",
  ];
  for (const name of names) base[name] = name;
  const symbols = {
    leftbracket: "[", rightbracket: "]", backslash: "\\", semicolon: ";", quote: "'",
    comma: ",", period: ".", slash: "/", exclamation: "!", at: "@", hash: "#",
    dollar: "$", percent: "%", caret: "^", ampersand: "&", asterisk: "*",
    leftparen: "(", rightparen: ")", underscore: "_", plus: "+", pipe: "|",
    tilde: "~", leftbrace: "{", rightbrace: "}", colon: ":", lessthan: "<",
    greaterthan: ">", question: "?",
  };
  for (const name of Object.keys(symbols)) base[name] = symbols[name];
  const prefixes = [
    ["ctrl", "ctrl+"], ["shift", "shift+"], ["alt", "alt+"], ["super", "super+"],
    ["ctrlShift", "ctrl+shift+"], ["shiftCtrl", "shift+ctrl+"],
    ["ctrlAlt", "ctrl+alt+"], ["altCtrl", "alt+ctrl+"],
    ["shiftAlt", "shift+alt+"], ["altShift", "alt+shift+"],
    ["ctrlSuper", "ctrl+super+"], ["superCtrl", "super+ctrl+"],
    ["shiftSuper", "shift+super+"], ["superShift", "super+shift+"],
    ["altSuper", "alt+super+"], ["superAlt", "super+alt+"],
    ["ctrlShiftAlt", "ctrl+shift+alt+"], ["ctrlShiftSuper", "ctrl+shift+super+"],
  ];
  for (const pair of prefixes) base[pair[0]] = (key) => pair[1] + key;
  return base;
}

const __pi_sdk_Key = __pi_sdk_make_key_object();

// --- fuzzy matching -------------------------------------------------------

function __pi_sdk_fuzzy_match(query, text) {
  const queryLower = String(query).toLowerCase();
  const textLower = String(text).toLowerCase();

  function matchOne(normalized) {
    if (normalized.length === 0) return { matches: true, score: 0 };
    if (normalized.length > textLower.length) return { matches: false, score: 0 };
    let queryIndex = 0;
    let score = 0;
    let lastMatchIndex = -1;
    let consecutive = 0;
    for (let i = 0; i < textLower.length && queryIndex < normalized.length; i++) {
      if (textLower[i] !== normalized[queryIndex]) continue;
      const isWordBoundary = i === 0 || /[\s\-_./:]/.test(textLower[i - 1]);
      if (lastMatchIndex === i - 1) {
        consecutive += 1;
        score -= consecutive * 5;
      } else {
        consecutive = 0;
        if (lastMatchIndex >= 0) score += (i - lastMatchIndex - 1) * 2;
      }
      if (isWordBoundary) score -= 10;
      score += i * 0.1;
      lastMatchIndex = i;
      queryIndex += 1;
    }
    if (queryIndex < normalized.length) return { matches: false, score: 0 };
    if (normalized === textLower) score -= 100;
    return { matches: true, score };
  }

  const primary = matchOne(queryLower);
  if (primary.matches) return primary;
  const alphaNumeric = /^([a-z]+)([0-9]+)$/.exec(queryLower);
  const numericAlpha = /^([0-9]+)([a-z]+)$/.exec(queryLower);
  const swapped = alphaNumeric
    ? alphaNumeric[2] + alphaNumeric[1]
    : numericAlpha
      ? numericAlpha[2] + numericAlpha[1]
      : "";
  if (!swapped) return primary;
  const swappedMatch = matchOne(swapped);
  if (!swappedMatch.matches) return primary;
  return { matches: true, score: swappedMatch.score + 5 };
}

function __pi_sdk_fuzzy_filter(items, query, getText) {
  const list = Array.isArray(items) ? items : [];
  const raw = query === undefined || query === null ? "" : String(query);
  if (raw.trim() === "") return list;
  const tokens = raw.trim().split(/[\s/]+/).filter((token) => token.length > 0);
  if (tokens.length === 0) return list;
  const results = [];
  for (const item of list) {
    const text = String(getText(item));
    let total = 0;
    let allMatch = true;
    for (const token of tokens) {
      const match = __pi_sdk_fuzzy_match(token, text);
      if (!match.matches) {
        allMatch = false;
        break;
      }
      total += match.score;
    }
    if (allMatch) results.push({ item: item, score: total });
  }
  results.sort((a, b) => a.score - b.score);
  return results.map((entry) => entry.item);
}

// --- themes ---------------------------------------------------------------
//
// The extension host has no colour palette and no TTY, so every style helper is
// either an identity function or a plain cursor string. Passing a real theme
// object is still supported — the components only call the documented
// functions.

function __pi_sdk_identity(text) {
  return String(text);
}

function __pi_sdk_identity2(text) {
  return String(text);
}

function __pi_sdk_default_markdown_theme() {
  return {
    heading: __pi_sdk_identity,
    link: __pi_sdk_identity,
    linkUrl: __pi_sdk_identity,
    code: __pi_sdk_identity,
    codeBlock: __pi_sdk_identity,
    codeBlockBorder: __pi_sdk_identity,
    quote: __pi_sdk_identity,
    quoteBorder: __pi_sdk_identity,
    hr: __pi_sdk_identity,
    listBullet: __pi_sdk_identity,
    bold: __pi_sdk_identity,
    italic: __pi_sdk_identity,
    underline: __pi_sdk_identity,
    strikethrough: __pi_sdk_identity,
  };
}

function __pi_sdk_default_select_list_theme() {
  return {
    selectedPrefix: __pi_sdk_identity,
    selectedText: __pi_sdk_identity,
    description: __pi_sdk_identity,
    scrollInfo: __pi_sdk_identity,
    noMatch: __pi_sdk_identity,
  };
}

function __pi_sdk_default_settings_list_theme() {
  return {
    label: __pi_sdk_identity2,
    value: __pi_sdk_identity2,
    description: __pi_sdk_identity,
    cursor: "> ",
    hint: __pi_sdk_identity,
  };
}

function __pi_sdk_default_editor_theme() {
  return { borderColor: __pi_sdk_identity, selectList: __pi_sdk_default_select_list_theme() };
}

// --- pi-tui components ----------------------------------------------------

class Text {
  constructor(text, paddingX, paddingY, customBgFn) {
    this.text = text === undefined || text === null ? "" : String(text);
    this.paddingX = typeof paddingX === "number" ? paddingX : 1;
    this.paddingY = typeof paddingY === "number" ? paddingY : 1;
    this.customBgFn = customBgFn;
  }
  setText(text) {
    this.text = text === undefined || text === null ? "" : String(text);
    return this;
  }
  getText() {
    return this.text;
  }
  setCustomBgFn(fn) {
    this.customBgFn = fn;
    return this;
  }
  invalidate() {}
  render(width) {
    const totalWidth = Math.max(1, Math.floor(Number(width) || 1));
    if (!this.text || this.text.trim() === "") return [];
    const paddingX = Math.max(0, Math.min(Math.floor(this.paddingX), Math.floor((totalWidth - 1) / 2)));
    const contentWidth = Math.max(1, totalWidth - paddingX * 2);
    const left = " ".repeat(paddingX);
    const lines = __pi_sdk_wrap_text(this.text.replace(/\t/g, "   "), contentWidth).map((line) => {
      let rendered = left + line + left;
      if (typeof this.customBgFn === "function") rendered = this.customBgFn(rendered);
      return rendered + " ".repeat(Math.max(0, totalWidth - __pi_sdk_visible_width(rendered)));
    });
    const emptyLines = [];
    for (let i = 0; i < Math.max(0, Math.floor(this.paddingY)); i++) emptyLines.push(" ".repeat(totalWidth));
    const result = emptyLines.concat(lines, emptyLines);
    return result.length > 0 ? result : [""];
  }
}

class Spacer {
  constructor(height) {
    this.height = Math.max(0, Math.floor(typeof height === "number" ? height : 1));
  }
  invalidate() {}
  render(width) {
    const lines = [];
    for (let i = 0; i < this.height; i++) lines.push(" ".repeat(Math.max(0, Math.floor(Number(width) || 0))));
    return lines;
  }
}

/** `TruncatedText` (`packages/tui/src/components/truncated-text.ts`): first line only, cut to width. */
class TruncatedText {
  constructor(text, paddingX, paddingY) {
    this.text = text === undefined || text === null ? "" : String(text);
    this.paddingX = typeof paddingX === "number" ? paddingX : 0;
    this.paddingY = typeof paddingY === "number" ? paddingY : 0;
  }
  invalidate() {}
  render(width) {
    const total = Math.max(0, Math.floor(Number(width) || 0));
    const empty = " ".repeat(total);
    const lines = [];
    for (let i = 0; i < this.paddingY; i++) lines.push(empty);
    const available = Math.max(1, total - this.paddingX * 2);
    const newline = this.text.indexOf("\n");
    const single = newline === -1 ? this.text : this.text.substring(0, newline);
    const pad = " ".repeat(this.paddingX);
    const row = pad + __pi_sdk_truncate_to_width(single, available) + pad;
    lines.push(row + " ".repeat(Math.max(0, total - __pi_sdk_visible_width(row))));
    for (let i = 0; i < this.paddingY; i++) lines.push(empty);
    return lines;
  }
}

class Box {
  constructor(paddingX, paddingY, bgFn) {
    this.paddingX = typeof paddingX === "number" ? paddingX : 1;
    this.paddingY = typeof paddingY === "number" ? paddingY : 1;
    this.bgFn = bgFn;
    this.children = [];
  }
  addChild(child) {
    this.children.push(child);
    return child;
  }
  removeChild(child) {
    const index = this.children.indexOf(child);
    if (index >= 0) this.children.splice(index, 1);
  }
  clear() {
    this.children.length = 0;
  }
  setBgFn(fn) {
    this.bgFn = fn;
    return this;
  }
  invalidate() {
    for (const child of this.children) if (child && typeof child.invalidate === "function") child.invalidate();
  }
  render(width) {
    const totalWidth = Math.max(1, Math.floor(Number(width) || 1));
    const paddingX = Math.max(0, Math.min(Math.floor(this.paddingX), Math.floor((totalWidth - 1) / 2)));
    const contentWidth = Math.max(1, totalWidth - paddingX * 2);
    const left = " ".repeat(paddingX);
    const content = [];
    for (const child of this.children) {
      const childLines = child && typeof child.render === "function" ? child.render(contentWidth) : [];
      for (const line of childLines) content.push(line);
    }
    const lines = content.map((line) => {
      let rendered = left + line + left;
      if (typeof this.bgFn === "function") rendered = this.bgFn(rendered);
      return rendered + " ".repeat(Math.max(0, totalWidth - __pi_sdk_visible_width(rendered)));
    });
    const emptyLines = [];
    for (let i = 0; i < Math.max(0, Math.floor(this.paddingY)); i++) emptyLines.push(" ".repeat(totalWidth));
    return emptyLines.concat(lines, emptyLines);
  }
}

class Container {
  constructor() {
    this.children = [];
  }
  addChild(child) {
    this.children.push(child);
    return child;
  }
  removeChild(child) {
    const index = this.children.indexOf(child);
    if (index >= 0) this.children.splice(index, 1);
  }
  clear() {
    this.children.length = 0;
  }
  invalidate() {
    for (const child of this.children) if (child && typeof child.invalidate === "function") child.invalidate();
  }
  render(width) {
    const lines = [];
    for (const child of this.children) {
      const childLines = child && typeof child.render === "function" ? child.render(width) : [];
      for (const line of childLines) lines.push(line);
    }
    return lines;
  }
}

class Markdown {
  constructor(text, paddingX, paddingY, theme, defaultTextStyle, options) {
    this.text = text === undefined || text === null ? "" : String(text);
    this.paddingX = typeof paddingX === "number" ? paddingX : 1;
    this.paddingY = typeof paddingY === "number" ? paddingY : 1;
    this.theme = theme;
    this.defaultTextStyle = defaultTextStyle;
    this.options = options || {};
  }
  setText(text) {
    this.text = text === undefined || text === null ? "" : String(text);
    return this;
  }
  getText() {
    return this.text;
  }
  invalidate() {}
  render(width) {
    const theme = this.theme || __pi_sdk_default_markdown_theme();
    const totalWidth = Math.max(1, Math.floor(Number(width) || 1));
    const paddingX = Math.max(0, Math.min(Math.floor(this.paddingX), Math.floor((totalWidth - 1) / 2)));
    const contentWidth = Math.max(1, totalWidth - paddingX * 2);
    const left = " ".repeat(paddingX);
    const out = [];
    let inCode = false;
    for (const sourceLine of this.text.split(/\r\n|\r|\n/)) {
      if (/^\s*```/.test(sourceLine)) {
        inCode = !inCode;
        out.push("");
        continue;
      }
      if (inCode) {
        for (const line of __pi_sdk_wrap_text(theme.codeBlock(sourceLine), contentWidth)) out.push(line);
        continue;
      }
      let text = sourceLine;
      let prefix = "";
      const heading = /^(#{1,6})\s+(.*)$/.exec(text);
      if (heading) {
        text = theme.heading(heading[2]);
      } else {
        const bullet = /^(\s*)([-*+])\s+(.*)$/.exec(text);
        const ordered = bullet ? null : /^(\s*)(\d+)[.)]\s+(.*)$/.exec(text);
        const quote = bullet || ordered ? null : /^(\s*)>\s?(.*)$/.exec(text);
        if (bullet) {
          prefix = bullet[1] + theme.listBullet("* ");
          text = bullet[3];
        } else if (ordered) {
          prefix = ordered[1] + ordered[2] + ". ";
          text = ordered[3];
        } else if (quote) {
          prefix = quote[1] + theme.quoteBorder("| ");
          text = theme.quote(quote[2]);
        }
      }
      text = text.replace(/\[([^\]]*)\]\(([^)]+)\)/g, (match, label, url) => theme.link(label) + " (" + theme.linkUrl(url) + ")");
      text = text.replace(/\*\*([^*]+)\*\*/g, (match, bold) => theme.bold(bold));
      text = text.replace(/(^|\s)\*([^*]+)\*/g, (match, lead, italic) => lead + theme.italic(italic));
      text = text.replace(/`([^`]+)`/g, (match, code) => theme.code(code));
      for (const line of __pi_sdk_wrap_text(prefix + text, contentWidth)) {
        out.push(left + line + " ".repeat(Math.max(0, totalWidth - __pi_sdk_visible_width(line) - paddingX)));
      }
    }
    const emptyLines = [];
    for (let i = 0; i < Math.max(0, Math.floor(this.paddingY)); i++) emptyLines.push(" ".repeat(totalWidth));
    return emptyLines.concat(out, emptyLines);
  }
}

class DynamicBorder {
  constructor(color) {
    this.color = typeof color === "function" ? color : __pi_sdk_identity;
  }
  invalidate() {}
  render(width) {
    return [this.color("-".repeat(Math.max(1, Math.floor(Number(width) || 1))))];
  }
}

class Input {
  constructor(options) {
    this.options = options || {};
    this.prompt = typeof this.options.prompt === "string" ? this.options.prompt : "> ";
    this.placeholder = typeof this.options.placeholder === "string" ? this.options.placeholder : "";
    this.value = typeof this.options.value === "string" ? this.options.value : "";
    this.onSubmit = typeof this.options.onSubmit === "function" ? this.options.onSubmit : undefined;
    this.onChange = typeof this.options.onChange === "function" ? this.options.onChange : undefined;
  }
  getValue() {
    return this.value;
  }
  setValue(value) {
    this.value = value === undefined || value === null ? "" : String(value);
    if (this.onChange) this.onChange(this.value);
    return this;
  }
  invalidate() {}
  handleInput(data) {
    if (typeof data !== "string" || data.length === 0) return;
    if (data === "\r" || data === "\n") {
      if (this.onSubmit) this.onSubmit(this.value);
      return;
    }
    if (data === "\x7f" || data === "\b") {
      this.setValue(this.value.slice(0, -1));
      return;
    }
    if (data.charCodeAt(0) === 27) return;
    this.setValue(this.value + data);
  }
  render(width) {
    const totalWidth = Math.max(1, Math.floor(Number(width) || 1));
    const body = this.value !== "" ? this.value : this.placeholder;
    return [__pi_sdk_truncate_to_width(this.prompt + body, totalWidth, "", true)];
  }
}

class Editor {
  constructor(tui, theme, options) {
    this.tui = tui;
    this.theme = theme || __pi_sdk_default_editor_theme();
    this.options = options || {};
    this.text = typeof this.options.initialText === "string" ? this.options.initialText : "";
    this.onSubmit = typeof this.options.onSubmit === "function" ? this.options.onSubmit : undefined;
    this.onChange = typeof this.options.onChange === "function" ? this.options.onChange : undefined;
    // Recall entries pushed through `addToHistory`. They stay local until
    // the editor is bound to a host composer (see `__piBindHost`); an
    // editor used standalone — `new Editor(...)` as a plain component —
    // keeps them here and never touches a host.
    this.history = [];
    this.__piHost = null;
  }
  getText() {
    return this.__piHost ? this.__piHost.getText() : this.text;
  }
  setText(text) {
    this.text = text === undefined || text === null ? "" : String(text);
    if (this.__piHost) this.__piHost.setText(this.text);
    if (this.onChange) this.onChange(this.text);
    return this;
  }
  getCursor() {
    return this.__piHost ? this.__piHost.getText().length : this.text.length;
  }
  invalidate() {}
  /**
   * Add a prompt to the recall history — upstream `addToHistory(text)`
   * (`packages/tui/src/components/editor.ts:415`).
   *
   * Standalone it buffers locally; bound, it forwards to the host
   * composer so `Up` / `Down` recall it alongside the user's own prompts.
   * Entries arrive oldest-first and the host unshifts, so the newest ends
   * up at the head — the order upstream produces.
   */
  addToHistory(text) {
    const value = text === undefined || text === null ? "" : String(text);
    if (value.length === 0) return;
    if (this.__piHost) {
      this.__piHost.addToHistory(value);
      return;
    }
    this.history.push(value);
  }
  /**
   * Bind this editor to the host's own composer.
   *
   * The port's editor is Rust-owned and this class is a value buffer with
   * no key handling behind it, so installing it as the editor region
   * would replace a working input box (history, autocomplete, paste
   * chips, `Enter` submit) with one that cannot submit. Binding instead
   * makes the instance a handle onto the real composer: `getText` /
   * `setText` read and write the live draft, and `addToHistory` joins the
   * host's recall list. The entries buffered before binding are replayed
   * once, in the order they arrived.
   */
  __piBindHost(bridge) {
    this.__piHost = bridge;
    const pending = this.history;
    this.history = [];
    for (const entry of pending) bridge.addToHistory(entry);
    return this;
  }
  handleInput(data) {
    // Bound: the host composer owns the keyboard and this instance is
    // never mounted, so a local edit would only desynchronise the two.
    if (this.__piHost) return;
    if (typeof data !== "string" || data.length === 0) return;
    if (data === "\r" || data === "\n") {
      if (this.onSubmit) this.onSubmit(this.text);
      return;
    }
    if (data === "\x7f" || data === "\b") {
      this.setText(this.text.slice(0, -1));
      return;
    }
    if (data.charCodeAt(0) === 27) return;
    this.setText(this.text + data);
  }
  render(width) {
    const totalWidth = Math.max(1, Math.floor(Number(width) || 1));
    return this.text.split(/\r\n|\r|\n/).map((line) => __pi_sdk_truncate_to_width(line, totalWidth, "", true));
  }
}

class CustomEditor extends Editor {
  constructor(tui, theme, keybindings, options) {
    super(tui, theme, options);
    this.keybindings = keybindings;
    this.actionHandlers = new Map();
    this.embedWorkingStatus = !!(options && options.embedWorkingStatus);
  }
  setWorkingStatusIndicator(indicator) {
    this.workingStatusIndicator = indicator;
  }
}

class Loader {
  constructor(tui, spinnerColor, messageColor, message) {
    this.tui = tui;
    this.spinnerColor = typeof spinnerColor === "function" ? spinnerColor : __pi_sdk_identity;
    this.messageColor = typeof messageColor === "function" ? messageColor : __pi_sdk_identity;
    this.message = message === undefined ? "" : String(message);
    this.frame = 0;
  }
  setMessage(message) {
    this.message = message === undefined ? "" : String(message);
  }
  invalidate() {}
  render(width) {
    const totalWidth = Math.max(1, Math.floor(Number(width) || 1));
    const spinner = ["-", "\\", "|", "/"][this.frame % 4];
    const line = this.spinnerColor(spinner) + " " + this.messageColor(this.message);
    return [__pi_sdk_truncate_to_width(line, totalWidth, "", true)];
  }
}

class BorderedLoader extends Container {
  constructor(tui, theme, message, options) {
    super();
    this.cancellable = !(options && options.cancellable === false);
    const borderColor = theme && typeof theme.fg === "function" ? (text) => theme.fg("border", text) : __pi_sdk_identity;
    this.abortController = typeof AbortController === "function" ? new AbortController() : null;
    this.addChild(new DynamicBorder(borderColor));
    this.addChild(new Loader(tui, __pi_sdk_identity, __pi_sdk_identity, message));
    if (this.cancellable) this.addChild(new Text("(cancel)", 1, 0));
    this.addChild(new Spacer(1));
    this.addChild(new DynamicBorder(borderColor));
  }
  get signal() {
    return this.abortController ? this.abortController.signal : undefined;
  }
  start() {
    return this;
  }
  stop() {
    if (this.abortController) this.abortController.abort();
  }
}

class SelectList {
  constructor(items, maxVisible, theme, layout) {
    this.items = Array.isArray(items) ? items : [];
    this.filteredItems = this.items;
    this.maxVisible = Math.max(1, Math.floor(typeof maxVisible === "number" ? maxVisible : 5));
    this.theme = theme || __pi_sdk_default_select_list_theme();
    this.layout = layout || {};
    this.selectedIndex = 0;
  }
  setFilter(filter) {
    const needle = filter === undefined || filter === null ? "" : String(filter).toLowerCase();
    this.filteredItems = this.items.filter((item) => {
      const label = item && item.label !== undefined ? String(item.label) : String(item && item.value);
      return needle === "" || label.toLowerCase().indexOf(needle) !== -1;
    });
    this.selectedIndex = 0;
  }
  setSelectedIndex(index) {
    const count = this.filteredItems.length;
    if (count === 0) {
      this.selectedIndex = 0;
      return;
    }
    this.selectedIndex = Math.max(0, Math.min(count - 1, Math.floor(Number(index) || 0)));
  }
  getSelectedItem() {
    return this.filteredItems[this.selectedIndex] || null;
  }
  invalidate() {}
  handleInput(data) {
    if (__pi_sdk_matches_key(data, "up") || data === "k") this.setSelectedIndex(this.selectedIndex - 1);
    else if (__pi_sdk_matches_key(data, "down") || data === "j") this.setSelectedIndex(this.selectedIndex + 1);
  }
  render(width) {
    const totalWidth = Math.max(1, Math.floor(Number(width) || 1));
    const theme = this.theme;
    const items = this.filteredItems;
    if (items.length === 0) return [theme.noMatch("No matches")];
    const maxVisible = Math.min(this.maxVisible, items.length);
    let start = 0;
    if (items.length > maxVisible) {
      start = Math.min(Math.max(0, this.selectedIndex - Math.floor(maxVisible / 2)), items.length - maxVisible);
    }
    const lines = [];
    for (let i = start; i < start + maxVisible; i++) {
      const item = items[i];
      const selected = i === this.selectedIndex;
      const label = item && item.label !== undefined ? String(item.label) : String(item && item.value);
      let line = (selected ? theme.selectedPrefix("> ") : "  ") + (selected ? theme.selectedText(label) : label);
      if (item && item.description) line += " " + theme.description(String(item.description));
      lines.push(__pi_sdk_truncate_to_width(line, totalWidth, "...", true));
    }
    if (items.length > maxVisible) lines.push(theme.scrollInfo("(" + (this.selectedIndex + 1) + "/" + items.length + ")"));
    return lines;
  }
}

class SettingsList {
  constructor(items, maxVisible, theme, onChange, onCancel, options) {
    this.items = Array.isArray(items) ? items : [];
    this.filteredItems = this.items;
    this.maxVisible = Math.max(1, Math.floor(typeof maxVisible === "number" ? maxVisible : 8));
    this.theme = theme || __pi_sdk_default_settings_list_theme();
    this.onChange = typeof onChange === "function" ? onChange : () => {};
    this.onCancel = typeof onCancel === "function" ? onCancel : () => {};
    this.options = options || {};
    this.selectedIndex = 0;
  }
  setSelectedIndex(index) {
    const count = this.filteredItems.length;
    this.selectedIndex = count === 0 ? 0 : Math.max(0, Math.min(count - 1, Math.floor(Number(index) || 0)));
  }
  getSelectedItem() {
    return this.filteredItems[this.selectedIndex] || null;
  }
  invalidate() {}
  handleInput(data) {
    if (__pi_sdk_matches_key(data, "up") || data === "k") {
      this.setSelectedIndex(this.selectedIndex - 1);
      return;
    }
    if (__pi_sdk_matches_key(data, "down") || data === "j") {
      this.setSelectedIndex(this.selectedIndex + 1);
      return;
    }
    if (__pi_sdk_matches_key(data, "escape")) {
      this.onCancel();
      return;
    }
    if (data === "\r" || data === " ") {
      const item = this.getSelectedItem();
      if (!item || !Array.isArray(item.values) || item.values.length === 0) return;
      const current = item.values.indexOf(item.currentValue);
      const next = item.values[(current + 1) % item.values.length];
      item.currentValue = next;
      this.onChange(item.id, next);
    }
  }
  render(width) {
    const totalWidth = Math.max(1, Math.floor(Number(width) || 1));
    const theme = this.theme;
    const items = this.filteredItems;
    if (items.length === 0) return [__pi_sdk_truncate_to_width("(no settings)", totalWidth, "...", true)];
    const maxVisible = Math.min(this.maxVisible, items.length);
    let start = 0;
    if (items.length > maxVisible) {
      start = Math.min(Math.max(0, this.selectedIndex - Math.floor(maxVisible / 2)), items.length - maxVisible);
    }
    const lines = [];
    for (let i = start; i < start + maxVisible; i++) {
      const item = items[i];
      const selected = i === this.selectedIndex;
      let line = (selected ? theme.cursor : "  ") + theme.label(String(item.label), selected);
      line += "  " + theme.value(item.currentValue === undefined ? "" : String(item.currentValue), selected);
      lines.push(__pi_sdk_truncate_to_width(line, totalWidth, "...", true));
      if (selected && item.description) {
        lines.push(__pi_sdk_truncate_to_width("  " + theme.description(String(item.description)), totalWidth, "...", true));
      }
    }
    if (items.length > maxVisible) lines.push(theme.hint("(" + (this.selectedIndex + 1) + "/" + items.length + ")"));
    return lines;
  }
}
// --- pi-coding-agent helpers ----------------------------------------------

// `node:path` is Rust-owned now (`src/runtime/builtins/path.rs`); it is
// published into the registry at boot, so read it from there rather than
// holding a binding this file would have to keep in step.
function __pi_virtual(specifier) {
  const module = globalThis.__pi_virtual_modules[specifier];
  if (!module) throw new Error("virtual module not installed: " + specifier);
  return module;
}


function __pi_sdk_expand_home(input) {
  const value = String(input);
  if (value === "~") return __pi_virtual("node:os").homedir();
  if (value.indexOf("~/") === 0) {
    return __pi_virtual("node:path").join(__pi_virtual("node:os").homedir(), value.slice(2));
  }
  return value;
}

function __pi_sdk_get_agent_dir() {
  const env = globalThis.process.env || {};
  const fromEnv = env.PI_CODING_AGENT_DIR;
  if (typeof fromEnv === "string" && fromEnv.length > 0) return __pi_sdk_expand_home(fromEnv);
  return __pi_virtual("node:path").join(__pi_virtual("node:os").homedir(), ".pi", "agent");
}

function __pi_sdk_format_size(bytes) {
  const value = Number(bytes) || 0;
  if (value < 1024) return value + "B";
  if (value < 1024 * 1024) return (value / 1024).toFixed(1) + "KB";
  return (value / (1024 * 1024)).toFixed(1) + "MB";
}

function __pi_sdk_utf8_byte_length(value) {
  let total = 0;
  for (const ch of String(value)) {
    const code = ch.codePointAt(0);
    if (code < 0x80) total += 1;
    else if (code < 0x800) total += 2;
    else if (code < 0x10000) total += 3;
    else total += 4;
  }
  return total;
}

// Upstream `isToolCallEventType` (packages/coding-agent/src/core/extensions/
// types.ts) carries eight `event is XToolCallEvent` overload signatures above
// one runtime line. The overloads are compile-time only, so the whole runtime
// contract is `event.toolName === toolName` and nothing else — in particular it
// does not validate the shape of `event.input`, because a tool whose arguments
// fail to parse still reaches a handler under its registered name.
//
// The equality is load-bearing for real extensions: `pi-rtk-optimizer` uses
// this as its narrowing guard and then mutates `event.input.command` in place,
// so a truthy answer here is what routes a rewrite into the arguments the
// executor receives.
function __pi_sdk_is_tool_call_event_type(toolName, event) {
  return event.toolName === toolName;
}

// Upstream `keyText` / `keyHint` / `rawKeyHint` (packages/coding-agent/src/
// modes/interactive/components/keybinding-hints.ts) are a ~40-line pure
// formatter with exactly one host dependency: `getKeybindings().getKeys(name)`.
// The formatter is reproduced below; the lookup goes through the synchronous
// `host_keybinding_keys` import, which `pi-extensions` fills from the
// process-wide `KeybindingsManager` the TUI itself resolves input against.
//
// Synchronous for the same reason the autocomplete bridge is: the call site is
// a plain `keyText("app.tools.expand")` inside a string template
// (`pi-subagents/src/tui/render.js:52-56`), so nothing in the path can await.

/** The keys bound to `keybinding`, or `null` when this host cannot answer. */
function __pi_keybinding_host(keybinding) {
  if (typeof globalThis.host_keybinding_keys !== "function") return null;
  try {
    const raw = globalThis.host_keybinding_keys(String(keybinding));
    if (typeof raw !== "string") return null;
    const reply = JSON.parse(raw);
    if (!reply || reply.ok !== true || !Array.isArray(reply.keys)) return null;
    return reply.keys;
  } catch (_error) {
    return null;
  }
}

/**
 * A host that cannot resolve keybindings is a wiring gap, not an unbound key.
 *
 * Upstream's answer for a keybinding nothing is bound to is the empty string,
 * and `pi-subagents` branches on exactly that (`shortcut ? ... : "Configure
 * the expand key"`). Returning `""` here would make "this host has no
 * keybinding table" indistinguishable from "you have not bound this key", so
 * the two are kept apart end to end: `null` throws, `[]` formats to `""`.
 */
function __pi_keybinding_surface_error(keybinding) {
  const error = new Error(
    'keyText("' + keybinding + '") needs a keybinding surface, and this host installed none: ' +
      "the pi extension host was built without pi-tui's keybinding table. See docs/SDK_MODULES.md.",
  );
  error.code = "ERR_PI_SDK_NO_KEYBINDING_SURFACE";
  error.specifier = "@earendil-works/pi-coding-agent";
  error.exportName = "keyText";
  return error;
}

function __pi_sdk_format_key_part(part, options) {
  const displayPart = globalThis.process.platform === "darwin" && part.toLowerCase() === "alt" ? "option" : part;
  return options.capitalize ? displayPart.charAt(0).toUpperCase() + displayPart.slice(1) : displayPart;
}

function __pi_sdk_format_key_text(key, options) {
  return key
    .split("/")
    .map((k) =>
      k
        .split("+")
        .map((part) => __pi_sdk_format_key_part(part, options))
        .join("+"),
    )
    .join("/");
}

function __pi_sdk_format_keys(keys, options) {
  if (keys.length === 0) return "";
  return __pi_sdk_format_key_text(keys.join("/"), options);
}

function __pi_sdk_key_text(keybinding) {
  const keys = __pi_keybinding_host(keybinding);
  if (keys === null) throw __pi_keybinding_surface_error(keybinding);
  return __pi_sdk_format_keys(keys, {});
}

// `theme.fg` here is the shim's own identity style object, matching upstream's
// behaviour for the two levels these use: `dim` and `muted` both return the
// text unchanged, so the hint is `<keys> <description>`. `theme` is imported
// from an internal upstream module rather than the SDK, and no corpus
// extension imports it from the SDK either -- so there is no palette to wire.
function __pi_sdk_key_hint(keybinding, description) {
  return __pi_render_theme.fg("dim", __pi_sdk_key_text(keybinding)) + __pi_render_theme.fg("muted", " " + description);
}

function __pi_sdk_raw_key_hint(key, description) {
  return __pi_render_theme.fg("dim", __pi_sdk_format_key_text(String(key), {})) + __pi_render_theme.fg("muted", " " + description);
}

function __pi_sdk_split_lines_for_counting(content) {
  if (content.length === 0) return [];
  const lines = content.split("\n");
  if (content.charAt(content.length - 1) === "\n") lines.pop();
  return lines;
}

// Mirrors `truncateHead` from packages/coding-agent/src/core/tools/truncate.ts:
// options object, whole-line output, and the full TruncationResult shape.
function __pi_sdk_truncate_head(content, options) {
  const source = content === undefined || content === null ? "" : String(content);
  const opts = options || {};
  const maxLines = typeof opts.maxLines === "number" ? opts.maxLines : 2000;
  const maxBytes = typeof opts.maxBytes === "number" ? opts.maxBytes : 50 * 1024;

  const totalBytes = __pi_sdk_utf8_byte_length(source);
  const sourceLines = __pi_sdk_split_lines_for_counting(source);
  const totalLines = sourceLines.length;

  if (totalLines <= maxLines && totalBytes <= maxBytes) {
    return {
      content: source,
      truncated: false,
      truncatedBy: null,
      totalLines: totalLines,
      totalBytes: totalBytes,
      outputLines: totalLines,
      outputBytes: totalBytes,
      lastLinePartial: false,
      firstLineExceedsLimit: false,
      maxLines: maxLines,
      maxBytes: maxBytes,
    };
  }

  if (__pi_sdk_utf8_byte_length(sourceLines[0]) > maxBytes) {
    return {
      content: "",
      truncated: true,
      truncatedBy: "bytes",
      totalLines: totalLines,
      totalBytes: totalBytes,
      outputLines: 0,
      outputBytes: 0,
      lastLinePartial: false,
      firstLineExceedsLimit: true,
      maxLines: maxLines,
      maxBytes: maxBytes,
    };
  }

  const kept = [];
  let outputBytes = 0;
  let truncatedBy = "lines";
  for (let i = 0; i < sourceLines.length && i < maxLines; i++) {
    const lineBytes = __pi_sdk_utf8_byte_length(sourceLines[i]) + (i > 0 ? 1 : 0);
    if (outputBytes + lineBytes > maxBytes) {
      truncatedBy = "bytes";
      break;
    }
    kept.push(sourceLines[i]);
    outputBytes += lineBytes;
  }
  if (kept.length >= maxLines && outputBytes <= maxBytes) truncatedBy = "lines";

  const outputContent = kept.join("\n");
  return {
    content: outputContent,
    truncated: true,
    truncatedBy: truncatedBy,
    totalLines: totalLines,
    totalBytes: totalBytes,
    outputLines: kept.length,
    outputBytes: __pi_sdk_utf8_byte_length(outputContent),
    lastLinePartial: false,
    firstLineExceedsLimit: false,
    maxLines: maxLines,
    maxBytes: maxBytes,
  };
}

function __pi_sdk_truncate_line(line, maxChars) {
  const source = line === undefined || line === null ? "" : String(line);
  const limit = typeof maxChars === "number" && maxChars > 0 ? Math.floor(maxChars) : 500;
  if (source.length <= limit) return { text: source, wasTruncated: false };
  return { text: source.slice(0, limit) + "... [truncated]", wasTruncated: true };
}

function __pi_sdk_parse_yaml_scalar(raw) {
  const value = raw.trim();
  if (value === "" || value === "~" || value === "null") return null;
  if (value === "true") return true;
  if (value === "false") return false;
  if (/^-?\d+$/.test(value)) return Number(value);
  if (/^-?\d+\.\d+$/.test(value)) return Number(value);
  const first = value.charAt(0);
  const last = value.charAt(value.length - 1);
  if (value.length >= 2 && ((first === '"' && last === '"') || (first === "'" && last === "'"))) return value.slice(1, -1);
  if (first === "[" && last === "]") {
    return value.slice(1, -1).split(",").map((entry) => __pi_sdk_parse_yaml_scalar(entry));
  }
  if (first === "{" && last === "}") {
    const object = {};
    for (const entry of value.slice(1, -1).split(",")) {
      const separator = entry.indexOf(":");
      if (separator === -1) continue;
      object[entry.slice(0, separator).trim()] = __pi_sdk_parse_yaml_scalar(entry.slice(separator + 1));
    }
    return object;
  }
  return value;
}

// Mirrors `parseFrontmatter` from packages/coding-agent/src/utils/frontmatter.ts.
// Upstream parses YAML with the `yaml` package; this shim parses a flat/nested
// subset (scalars, inline flow collections, one nesting level) and leaves
// anchors, block scalars and comments after values as strings — see
// docs/SDK_MODULES.md.
function __pi_sdk_strip_bom(value) {
  return value.charCodeAt(0) === 0xfeff ? value.slice(1) : value;
}

function __pi_sdk_parse_frontmatter(content) {
  const normalized = __pi_sdk_strip_bom(String(content === undefined || content === null ? "" : content))
    .replace(/\r\n/g, "\n")
    .replace(/\r/g, "\n");
  if (normalized.indexOf("---", 0) !== 0) return { frontmatter: {}, body: normalized };
  const endIndex = normalized.indexOf("\n---", 3);
  if (endIndex === -1) return { frontmatter: {}, body: normalized };
  const yamlString = normalized.slice(4, endIndex);
  const body = normalized.slice(endIndex + 4).trim();
  const frontmatter = {};
  let currentKey = null;
  for (const rawLine of yamlString.split("\n")) {
    if (rawLine.trim() === "" || rawLine.trim().indexOf("#") === 0) continue;
    const indent = rawLine.length - rawLine.replace(/^\s+/, "").length;
    const separator = rawLine.indexOf(":");
    if (separator === -1) continue;
    if (indent > 0 && currentKey !== null) {
      const nestedKey = rawLine.slice(0, separator).trim();
      if (!frontmatter[currentKey] || typeof frontmatter[currentKey] !== "object" || Array.isArray(frontmatter[currentKey])) {
        frontmatter[currentKey] = {};
      }
      frontmatter[currentKey][nestedKey] = __pi_sdk_parse_yaml_scalar(rawLine.slice(separator + 1));
      continue;
    }
    currentKey = rawLine.slice(0, separator).trim();
    const rawValue = rawLine.slice(separator + 1);
    frontmatter[currentKey] = rawValue.trim() === "" ? {} : __pi_sdk_parse_yaml_scalar(rawValue);
  }
  return { frontmatter: frontmatter, body: body };
}

function __pi_sdk_strip_frontmatter(content) {
  return __pi_sdk_parse_frontmatter(content).body;
}

const __pi_sdk_file_mutation_queues = new Map();

function __pi_sdk_with_file_mutation_queue(filePath, fn) {
  const key = __pi_virtual("node:path").resolve(__pi_sdk_expand_home(String(filePath)));
  const previous = __pi_sdk_file_mutation_queues.get(key) || Promise.resolve();
  const run = previous.then(
    () => fn(),
    () => fn(),
  );
  const settled = run.then(
    () => {},
    () => {},
  );
  __pi_sdk_file_mutation_queues.set(key, settled);
  settled.then(() => {
    if (__pi_sdk_file_mutation_queues.get(key) === settled) __pi_sdk_file_mutation_queues.delete(key);
  });
  return run;
}

const __pi_sdk_compaction_summary_prefix =
  "The conversation history before this point was compacted into the following summary:\n\n<summary>\n";
const __pi_sdk_compaction_summary_suffix = "\n</summary>";
const __pi_sdk_branch_summary_prefix =
  "The following is a summary of a branch that this conversation came back from:\n\n<summary>\n";
const __pi_sdk_branch_summary_suffix = "</summary>";

function __pi_sdk_bash_execution_to_text(message) {
  let text = "Ran `" + message.command + "`\n";
  if (message.output) text += "```\n" + message.output + "\n```";
  else text += "(no output)";
  if (message.cancelled) text += "\n\n(command cancelled)";
  else if (message.exitCode !== null && message.exitCode !== undefined && message.exitCode !== 0) {
    text += "\n\nCommand exited with code " + message.exitCode;
  }
  if (message.truncated && message.fullOutputPath) text += "\n\n[Output truncated. Full output: " + message.fullOutputPath + "]";
  return text;
}

function __pi_sdk_convert_to_llm(messages) {
  const out = [];
  for (const message of Array.isArray(messages) ? messages : []) {
    if (!message || typeof message !== "object") continue;
    switch (message.role) {
      case "bashExecution":
        if (message.excludeFromContext) continue;
        out.push({
          role: "user",
          content: [{ type: "text", text: __pi_sdk_bash_execution_to_text(message) }],
          timestamp: message.timestamp,
        });
        break;
      case "custom":
        out.push({
          role: "user",
          content: typeof message.content === "string" ? [{ type: "text", text: message.content }] : message.content,
          timestamp: message.timestamp,
        });
        break;
      case "branchSummary":
        out.push({
          role: "user",
          content: [{ type: "text", text: __pi_sdk_branch_summary_prefix + message.summary + __pi_sdk_branch_summary_suffix }],
          timestamp: message.timestamp,
        });
        break;
      case "compactionSummary":
        out.push({
          role: "user",
          content: [{ type: "text", text: __pi_sdk_compaction_summary_prefix + message.summary + __pi_sdk_compaction_summary_suffix }],
          timestamp: message.timestamp,
        });
        break;
      case "user":
      case "assistant":
      case "toolResult":
        out.push(message);
        break;
      default:
        break;
    }
  }
  return out;
}

// --- Session context assembly (upstream `core/session-manager.ts`) ---------
//
// `buildSessionContext(entries, leafId?, byId?)` is a *pure* function over the
// session's entry tree: it walks parent links, resolves the newest compaction
// on the path, and projects the surviving entries into LLM messages. Nothing
// here reads a file or a clock, which is why it is a straight port rather than
// a host call — the entries are already JSON on this side, and a round trip
// through Rust would only marshal the same data back out again.
//
// Three installed plugins reach for it: pi-web-access and pi-background-tasks
// as the free function, pi-subagents through `ctx.sessionManager.…()`. All
// three pass entries the host already published, so one implementation serves
// all three, and the host keeps owning *how* the tree is built
// (`pi_session::build_tree`) — this only reads the tree it is handed.

function __pi_sdk_create_branch_summary_message(summary, fromId, timestamp) {
  return {
    role: "branchSummary",
    summary,
    fromId,
    timestamp: new Date(timestamp).getTime(),
  };
}

function __pi_sdk_create_compaction_summary_message(summary, tokensBefore, timestamp) {
  return {
    role: "compactionSummary",
    summary,
    tokensBefore,
    timestamp: new Date(timestamp).getTime(),
  };
}

function __pi_sdk_create_custom_message(customType, content, display, details, timestamp) {
  return {
    role: "custom",
    customType,
    content,
    display,
    details,
    timestamp: new Date(timestamp).getTime(),
  };
}

// `byId` is upstream's optimisation: the manager already holds the index, so
// it passes it in rather than letting every walk rebuild one. A caller without
// it — the free function — gets a fresh Map built here.
function __pi_sdk_session_entry_index(entries, byId) {
  if (byId) return byId;
  const index = new Map();
  for (const entry of Array.isArray(entries) ? entries : []) {
    index.set(entry.id, entry);
  }
  return index;
}

function __pi_sdk_session_path(entries, leafId, byId) {
  const index = __pi_sdk_session_entry_index(entries, byId);
  const list = Array.isArray(entries) ? entries : [];
  // `null` is a caller that means "no leaf, therefore empty context";
  // `undefined` falls back to the last entry. Collapsing the two would turn an
  // explicit "nothing" into "the newest message", which is the opposite ask.
  if (leafId === null) return [];
  let leaf = leafId ? index.get(leafId) : undefined;
  leaf ??= list[list.length - 1];
  if (!leaf) return [];
  const path = [];
  let current = leaf;
  while (current) {
    path.push(current);
    current = current.parentId ? index.get(current.parentId) : undefined;
  }
  path.reverse();
  return path;
}

function __pi_sdk_session_context_settings(path) {
  let thinkingLevel = "off";
  let model = null;
  for (const entry of path) {
    if (entry.type === "thinking_level_change") {
      thinkingLevel = entry.thinkingLevel;
    } else if (entry.type === "model_change") {
      model = { provider: entry.provider, modelId: entry.modelId };
    } else if (entry.type === "message" && entry.message && entry.message.role === "assistant") {
      model = { provider: entry.message.provider, modelId: entry.message.model };
    }
  }
  return { thinkingLevel, model };
}

// A `custom_message` *is* context — it becomes a user message the model sees.
// A plain `custom` entry is display/state only and returns nothing, which is
// why the entry `type` is checked and not the message role.
function __pi_sdk_session_entry_to_context_messages(entry) {
  if (entry.type === "message") {
    const message = entry.message;
    // Session files are parsed without validation; an old, forked or
    // hand-edited file can carry a message with null/missing content. Upstream
    // substitutes `[]` so the assembler downstream never trips on `null`.
    if (message && message.role === "system" && message.content == null) {
      return [{ ...message, content: "" }];
    }
    if (
      message &&
      (message.role === "user" || message.role === "assistant" || message.role === "toolResult") &&
      message.content == null
    ) {
      return [{ ...message, content: [] }];
    }
    return [message];
  }
  if (entry.type === "custom_message") {
    return [
      __pi_sdk_create_custom_message(
        entry.customType,
        entry.content ?? [],
        entry.display,
        entry.details,
        entry.timestamp,
      ),
    ];
  }
  if (entry.type === "branch_summary" && entry.summary) {
    return [__pi_sdk_create_branch_summary_message(entry.summary, entry.fromId, entry.timestamp)];
  }
  if (entry.type === "compaction") {
    const summary = __pi_sdk_create_compaction_summary_message(
      entry.summary,
      entry.tokensBefore,
      entry.timestamp,
    );
    return entry.systemMessage ? [entry.systemMessage, summary] : [summary];
  }
  return [];
}

// The compaction-aware entry list: once the path holds a compaction, the entry
// before it and its kept-prefix are dropped. This is the same rule the host
// applies when it projects `contextEntries`, ported so a plugin that hands in
// its *own* entries (a parent session it opened) gets the same answer.
function __pi_sdk_build_context_entries(entries, leafId, byId) {
  const path = __pi_sdk_session_path(entries, leafId, byId);
  let compaction = null;
  for (const entry of path) {
    if (entry.type === "compaction") compaction = entry;
  }
  if (!compaction) return path;
  const compactionIdx = path.findIndex((entry) => entry.id === compaction.id);
  if (compactionIdx < 0) return path;
  const contextEntries = [compaction];
  let foundFirstKept = false;
  for (let i = 0; i < compactionIdx; i++) {
    const entry = path[i];
    if (entry.id === compaction.firstKeptEntryId) foundFirstKept = true;
    if (foundFirstKept && !(entry.type === "message" && entry.message && entry.message.role === "system")) {
      contextEntries.push(entry);
    }
  }
  contextEntries.push(...path.slice(compactionIdx + 1));
  return contextEntries;
}

function __pi_sdk_build_session_context(entries, leafId, byId) {
  const path = __pi_sdk_session_path(entries, leafId, byId);
  const { thinkingLevel, model } = __pi_sdk_session_context_settings(path);
  const messages = __pi_sdk_build_context_entries(entries, leafId, byId).flatMap(
    __pi_sdk_session_entry_to_context_messages,
  );
  return { messages, thinkingLevel, model };
}

// `projectContextEntry` (upstream `core/session-manager.ts`): the messages of
// one context entry after a `context_edit` that targets it. A `null`
// replacement omits the entry; otherwise the replacement content swaps in on
// user / assistant / toolResult / custom messages (a string becomes a text
// block for assistant and toolResult).
function __pi_sdk_project_context_entry(entry, edit) {
  const messages = __pi_sdk_session_entry_to_context_messages(entry);
  if (!edit) return messages;
  const replacement = edit.replacement;
  if (replacement === null) return [];
  return messages.map((message) => {
    if (
      message.role !== "user" &&
      message.role !== "assistant" &&
      message.role !== "toolResult" &&
      message.role !== "custom"
    ) {
      return message;
    }
    const content =
      (message.role === "assistant" || message.role === "toolResult") &&
      typeof replacement.content === "string"
        ? [{ type: "text", text: replacement.content }]
        : replacement.content;
    return { ...message, content };
  });
}

// `buildSessionProjection(entries, leafId?, byId?)`: provenance-preserving,
// compaction-aware model context. `entries` pairs each context entry with the
// messages it contributes; only the newest compaction (index 0) contributes a
// checkpoint and summary.
function __pi_sdk_build_session_projection(entries, leafId, byId) {
  const path = __pi_sdk_session_path(entries, leafId, byId);
  const { thinkingLevel, model } = __pi_sdk_session_context_settings(path);
  const contextEntries = __pi_sdk_build_context_entries(entries, leafId, byId);
  const edits = new Map();
  for (const entry of contextEntries) {
    if (entry.type === "context_edit") edits.set(entry.targetId, entry);
  }
  const projected = contextEntries.map((sourceEntry, index) => ({
    sourceEntry,
    messages:
      sourceEntry.type === "compaction" && index > 0
        ? []
        : __pi_sdk_project_context_entry(sourceEntry, edits.get(sourceEntry.id)),
  }));
  return {
    entries: projected,
    messages: projected.flatMap((entry) => entry.messages),
    thinkingLevel,
    model,
  };
}

// --- `SessionManager` ------------------------------------------------------
//
// Upstream's `SessionManager` (`packages/coding-agent/src/core/session-manager.ts`)
// is a pure data structure over one JSONL session file: a header line plus
// append-only entries carrying `id` / `parentId`, and a leaf pointer. Nothing in
// it reaches the model, the agent loop or the TUI, so it ports whole — which is
// why `pi-subagents`' fork path (a static `import { SessionManager }`) binds
// here while `createAgentSession` still cannot.
//
// Ported in JS rather than Rust on purpose. `pi_session::export::render_jsonl`
// writes `{"type":"header",…}` with no `cwd`, and its own module docs record
// that divergence from this format; a Rust implementation would therefore be a
// second spelling of the same file, drifting from both. The rules below are
// transliterated from upstream, so a file pi.dev wrote loads with the same tree,
// the same labels and the same context messages.
//
// The one thing a caller must know: pi-rust's *own* interactive sessions live in
// SQLite (`{id}.sqlite`), so `open(ctx.sessionManager.getSessionFile())` here
// raises upstream's own `Session file is not a valid pi session: <path>`. That is
// the honest answer, not a port defect — `open()` reads pi.dev-format files, such
// as the parent session `pi-subagents` is asked to fork.
//
// Left unported: `list` / `listAll`, which project a `SessionInfo` per file
// (activity timestamps, branch name, first-message preview) for the TUI session
// picker. No plugin surface uses them, and the projection would be ~90 more lines
// of `getMessageActivityTime`. They are named gaps on the class below.

const __pi_sdk_session_version = 3;
const __pi_sdk_session_header_scan_limit = 1024 * 1024;

function __pi_sdk_session_invalid_file_error(filePath) {
  // `pi` is `APP_NAME` (`src/config.ts:502`); the wording is upstream's own, so a
  // caller matching on it keeps working.
  return new Error("Session file is not a valid pi session: " + filePath);
}

function __pi_sdk_session_assert_valid_id(id) {
  if (!/^[A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?$/.test(String(id))) {
    throw new Error(
      "Session id must be non-empty, contain only alphanumeric characters, '-', '_', and '.', and start and end with an alphanumeric character",
    );
  }
}

// `normalizePath` / `resolvePath` (`src/utils/paths.ts:75`, `:101`) under the
// defaults upstream calls them with: tilde expansion on, no trimming, no
// `@`-stripping. The Windows branch is not ported — this host's `node:path` is
// the POSIX one, and `normalizeWindowsShellPath` exists to hand a path to Win32
// APIs that never run here.
function __pi_sdk_session_normalize_path(input) {
  const path = __pi_virtual("node:path");
  const os = __pi_virtual("node:os");
  const value = String(input);
  if (value === "~") return os.homedir();
  if (value.indexOf("~/") === 0) return path.join(os.homedir(), value.slice(2));
  return value;
}

function __pi_sdk_session_resolve_path(input, baseDir) {
  const path = __pi_virtual("node:path");
  const base = baseDir === undefined ? globalThis.process.cwd() : baseDir;
  const normalized = __pi_sdk_session_normalize_path(input);
  const normalizedBase = __pi_sdk_session_normalize_path(base);
  return path.isAbsolute(normalized)
    ? path.resolve(normalized)
    : path.resolve(normalizedBase, normalized);
}

function __pi_sdk_session_create_id() {
  return __pi_sdk_uuid_v7();
}

// `generateId` (`:221`) — 8 hex chars, collision-checked against the live index,
// falling back to a whole UUID after 100 tries.
function __pi_sdk_session_generate_id(byId) {
  const crypto = __pi_virtual("node:crypto");
  for (let i = 0; i < 100; i++) {
    const id = String(crypto.randomUUID()).slice(0, 8);
    if (!byId.has(id)) return id;
  }
  return crypto.randomUUID();
}

function __pi_sdk_session_default_dir_path(cwd, agentDir) {
  const path = __pi_virtual("node:path");
  const resolvedCwd = __pi_sdk_session_resolve_path(cwd);
  const resolvedAgentDir = __pi_sdk_session_resolve_path(
    agentDir === undefined ? __pi_sdk_get_agent_dir() : agentDir,
  );
  const safePath = "--" + resolvedCwd.replace(/^[/\\]/, "").replace(/[/\\:]/g, "-") + "--";
  return path.join(resolvedAgentDir, "sessions", safePath);
}

function __pi_sdk_session_get_default_dir(cwd, agentDir) {
  const fs = __pi_virtual("node:fs");
  const dir = __pi_sdk_session_default_dir_path(cwd, agentDir);
  if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });
  return dir;
}

function __pi_sdk_session_parse_entry_line(line) {
  if (!line.trim()) return null;
  try {
    return JSON.parse(line);
  } catch {
    // Skip malformed lines, exactly as upstream's `parseSessionEntryLine` does.
    return null;
  }
}

function __pi_sdk_session_read_text(filePath) {
  const fs = __pi_virtual("node:fs");
  try {
    const content = fs.readFileSync(filePath, "utf8");
    return typeof content === "string" ? content : String(content);
  } catch {
    return null;
  }
}

// `loadEntriesFromFile` (`:514`). Upstream streams through a 1 MiB buffer and a
// `StringDecoder` so a huge session need not fit in memory twice; that is a cost
// optimisation over the same `split("\n")`. What makes the return value mean
// something is the validation that follows — line 0 must parse as
// `{type:"session", id:string}` — and that is what is ported.
function __pi_sdk_session_load_entries(filePath) {
  const fs = __pi_virtual("node:fs");
  const resolved = __pi_sdk_session_normalize_path(filePath);
  if (!fs.existsSync(resolved)) return [];
  const text = __pi_sdk_session_read_text(resolved);
  if (text === null) return [];
  const entries = [];
  for (const line of text.split("\n")) {
    const entry = __pi_sdk_session_parse_entry_line(line);
    if (entry) entries.push(entry);
  }
  if (entries.length === 0) return entries;
  const header = entries[0];
  if (!header || header.type !== "session" || typeof header.id !== "string") return [];
  return entries;
}

// `readSessionHeader` (`:572`) plus its caller's fallback (`SessionManager.open`,
// `:1566-1577`): the bounded scan is a discovery optimisation, and a file whose
// prefix is larger than the window falls back to a full load, which stays
// authoritative. Both tiers are ported; only the streaming read is not, which
// changes how much is read, never which header is found.
function __pi_sdk_session_read_header(filePath) {
  const text = __pi_sdk_session_read_text(filePath);
  if (text === null) return null;
  const window =
    text.length > __pi_sdk_session_header_scan_limit
      ? text.slice(0, __pi_sdk_session_header_scan_limit)
      : text;
  for (const line of window.split("\n")) {
    if (!line.trim()) continue;
    const entry = __pi_sdk_session_parse_entry_line(line);
    // A parsed non-header entry ends the scan with "no header", which is
    // upstream's `parseSessionHeaderCandidate` returning `null` (not
    // `undefined`, which would keep scanning).
    if (!entry) continue;
    if (entry.type === "session" && typeof entry.id === "string") return entry;
    return null;
  }
  const entries = __pi_sdk_session_load_entries(filePath);
  const first = entries[0];
  return first && first.type === "session" && typeof first.id === "string" ? first : null;
}

// `findMostRecentSession` (`:636`).
function __pi_sdk_session_find_most_recent(sessionDir, cwd) {
  const fs = __pi_virtual("node:fs");
  const path = __pi_virtual("node:path");
  const resolvedDir = __pi_sdk_session_normalize_path(sessionDir);
  const resolvedCwd = cwd ? __pi_sdk_session_resolve_path(cwd) : undefined;
  try {
    const files = fs
      .readdirSync(resolvedDir)
      .filter((name) => String(name).endsWith(".jsonl"))
      .map((name) => path.join(resolvedDir, String(name)))
      .map((filePath) => ({ path: filePath, header: __pi_sdk_session_read_header(filePath) }))
      .filter((file) => {
        if (!file.header) return false;
        if (!resolvedCwd) return true;
        const headerCwd = typeof file.header.cwd === "string" ? file.header.cwd : undefined;
        return (
          headerCwd !== undefined &&
          headerCwd !== "" &&
          __pi_sdk_session_resolve_path(headerCwd) === resolvedCwd
        );
      })
      .map((file) => ({ path: file.path, mtime: fs.statSync(file.path).mtime }))
      .sort((a, b) => b.mtime.getTime() - a.mtime.getTime());
    return files[0] ? files[0].path : null;
  } catch {
    // Directory access and stat races make discovery unavailable, not fatal.
    return null;
  }
}

// `migrateToCurrentVersion` (`:281`) with its two steps: v1 carried no tree (ids
// were positional), v2 named the hook-message role `hookMessage`. Both rewrite in
// place, and the caller rewrites the file when either ran.
function __pi_sdk_session_migrate(entries) {
  const header = entries.find((entry) => entry.type === "session");
  const version = header && typeof header.version === "number" ? header.version : 1;
  if (version >= __pi_sdk_session_version) return false;
  if (version < 2) {
    const ids = new Set();
    let prevId = null;
    for (const entry of entries) {
      if (entry.type === "session") {
        entry.version = 2;
        continue;
      }
      entry.id = __pi_sdk_session_generate_id(ids);
      entry.parentId = prevId;
      prevId = entry.id;
      // Upstream never adds the generated id back to its own set, so its
      // collision check is inert. Recording it here cannot change any outcome
      // except the one upstream does not want: two entries sharing an id.
      ids.add(entry.id);
      if (entry.type === "compaction" && typeof entry.firstKeptEntryIndex === "number") {
        const target = entries[entry.firstKeptEntryIndex];
        if (target && target.type !== "session") entry.firstKeptEntryId = target.id;
        delete entry.firstKeptEntryIndex;
      }
    }
  }
  if (version < 3) {
    for (const entry of entries) {
      if (entry.type === "session") {
        entry.version = 3;
        continue;
      }
      if (entry.type === "message" && entry.message && entry.message.role === "hookMessage") {
        entry.message.role = "custom";
      }
    }
  }
  return true;
}

class SessionManager {
  // Private upstream (`:869`); JS has no private constructor, so a caller who
  // reaches for `new SessionManager(...)` gets the same object the statics build
  // rather than a TypeError. Every static below is the supported entry point.
  constructor(cwd, sessionDir, sessionFile, persist, newSessionOptions, preloadedFileEntries) {
    this.sessionId = "";
    this.sessionFile = undefined;
    this.cwd = __pi_sdk_session_resolve_path(cwd);
    this.sessionDir = __pi_sdk_session_normalize_path(sessionDir);
    this.persist = persist;
    this.flushed = false;
    this.fileEntries = [];
    this.byId = new Map();
    this.labelsById = new Map();
    this.labelTimestampsById = new Map();
    this.leafId = null;

    const fs = __pi_virtual("node:fs");
    if (persist && this.sessionDir && !fs.existsSync(this.sessionDir)) {
      fs.mkdirSync(this.sessionDir, { recursive: true });
    }

    if (sessionFile) {
      this._setSessionFile(sessionFile, preloadedFileEntries);
    } else if (preloadedFileEntries && preloadedFileEntries.length) {
      this._loadEntries(preloadedFileEntries, newSessionOptions);
    } else {
      this.newSession(newSessionOptions);
    }
  }

  /** Switch to a different session file (used for resume and branching). */
  setSessionFile(sessionFile) {
    this._setSessionFile(sessionFile);
  }

  _setSessionFile(sessionFile, preloadedFileEntries) {
    const fs = __pi_virtual("node:fs");
    this.sessionFile = __pi_sdk_session_resolve_path(sessionFile);
    if (fs.existsSync(this.sessionFile)) {
      const entries = preloadedFileEntries || __pi_sdk_session_load_entries(this.sessionFile);
      // A file that was empty gets a valid header written into it. A file that
      // was *not* empty but did not parse as a pi session fails without being
      // modified — the behaviour that stops `open()` from clobbering, say, a
      // pi-rust SQLite session.
      if (entries.length === 0) {
        const explicitPath = this.sessionFile;
        if (fs.statSync(explicitPath).size > 0) {
          throw __pi_sdk_session_invalid_file_error(explicitPath);
        }
        this.newSession();
        this.sessionFile = explicitPath;
        this._rewriteFile();
        this.flushed = true;
        return;
      }
      this._loadEntries(entries);
      this.flushed = true;
    } else {
      const explicitPath = this.sessionFile;
      this.newSession();
      this.sessionFile = explicitPath; // preserve an explicit path from --session
    }
  }

  newSession(options) {
    const path = __pi_virtual("node:path");
    const opts = options || {};
    if (opts.id !== undefined) __pi_sdk_session_assert_valid_id(opts.id);
    this.sessionId = opts.id === undefined ? __pi_sdk_session_create_id() : opts.id;
    const timestamp = new Date().toISOString();
    const header = {
      type: "session",
      version: __pi_sdk_session_version,
      id: this.sessionId,
      timestamp,
      cwd: this.cwd,
      parentSession: opts.parentSession,
    };
    this.fileEntries = [header];
    this.byId.clear();
    this.labelsById.clear();
    this.labelTimestampsById.clear();
    this.leafId = null;
    this.flushed = false;

    if (this.persist) {
      const fileTimestamp = timestamp.replace(/[:.]/g, "-");
      this.sessionFile = path.join(this.getSessionDir(), fileTimestamp + "_" + this.sessionId + ".jsonl");
    }
    return this.sessionFile;
  }

  _loadEntries(entries, options) {
    const header = entries.find((entry) => entry.type === "session");
    if (header) {
      this.fileEntries = entries;
      this.sessionId = header.id;
      if (__pi_sdk_session_migrate(this.fileEntries)) this._rewriteFile();
    } else {
      this.newSession(options);
      this.fileEntries = this.fileEntries.concat(entries);
    }
    this._buildIndex();
  }

  _buildIndex() {
    this.byId.clear();
    this.labelsById.clear();
    this.labelTimestampsById.clear();
    this.leafId = null;
    for (const entry of this.fileEntries) {
      if (entry.type === "session") continue;
      this.byId.set(entry.id, entry);
      this.leafId = entry.id;
      if (entry.type === "label") {
        if (entry.label) {
          this.labelsById.set(entry.targetId, entry.label);
          this.labelTimestampsById.set(entry.targetId, entry.timestamp);
        } else {
          this.labelsById.delete(entry.targetId);
          this.labelTimestampsById.delete(entry.targetId);
        }
      }
    }
  }

  _rewriteFile() {
    if (!this.persist || !this.sessionFile) return;
    const fs = __pi_virtual("node:fs");
    fs.writeFileSync(
      this.sessionFile,
      this.fileEntries.map((entry) => JSON.stringify(entry) + "\n").join(""),
    );
  }

  isPersisted() {
    return this.persist;
  }

  getCwd() {
    return this.cwd;
  }

  getSessionDir() {
    return this.sessionDir;
  }

  usesDefaultSessionDir() {
    return this.sessionDir === __pi_sdk_session_default_dir_path(this.cwd);
  }

  getSessionId() {
    return this.sessionId;
  }

  getSessionFile() {
    return this.sessionFile;
  }

  _persist(entry) {
    if (!this.persist || !this.sessionFile) return;
    const fs = __pi_virtual("node:fs");
    const hasAssistant = this.fileEntries.some(
      (candidate) =>
        candidate.type === "message" && candidate.message && candidate.message.role === "assistant",
    );
    if (!hasAssistant) {
      if (this.flushed) {
        fs.appendFileSync(this.sessionFile, JSON.stringify(entry) + "\n");
      } else {
        // Stay unflushed so the first assistant message writes every entry at once.
        this.flushed = false;
      }
      return;
    }
    if (!this.flushed) {
      fs.writeFileSync(
        this.sessionFile,
        this.fileEntries.map((candidate) => JSON.stringify(candidate) + "\n").join(""),
        { flag: "wx" },
      );
      this.flushed = true;
    } else {
      fs.appendFileSync(this.sessionFile, JSON.stringify(entry) + "\n");
    }
  }

  _appendEntry(entry) {
    this.fileEntries.push(entry);
    this.byId.set(entry.id, entry);
    this.leafId = entry.id;
    this._persist(entry);
  }

  appendMessage(message) {
    const entry = {
      type: "message",
      id: __pi_sdk_session_generate_id(this.byId),
      parentId: this.leafId,
      timestamp: new Date().toISOString(),
      message,
    };
    this._appendEntry(entry);
    return entry.id;
  }

  appendThinkingLevelChange(thinkingLevel) {
    const entry = {
      type: "thinking_level_change",
      id: __pi_sdk_session_generate_id(this.byId),
      parentId: this.leafId,
      timestamp: new Date().toISOString(),
      thinkingLevel,
    };
    this._appendEntry(entry);
    return entry.id;
  }

  appendModelChange(provider, modelId) {
    const entry = {
      type: "model_change",
      id: __pi_sdk_session_generate_id(this.byId),
      parentId: this.leafId,
      timestamp: new Date().toISOString(),
      provider,
      modelId,
    };
    this._appendEntry(entry);
    return entry.id;
  }

  appendCompaction(summary, firstKeptEntryId, tokensBefore, details, fromHook, usage) {
    const entry = {
      type: "compaction",
      id: __pi_sdk_session_generate_id(this.byId),
      parentId: this.leafId,
      timestamp: new Date().toISOString(),
      summary,
      firstKeptEntryId,
      tokensBefore,
      details,
      usage,
      fromHook,
    };
    this._appendEntry(entry);
    return entry.id;
  }

  appendCustomEntry(customType, data) {
    const entry = {
      type: "custom",
      customType,
      data,
      id: __pi_sdk_session_generate_id(this.byId),
      parentId: this.leafId,
      timestamp: new Date().toISOString(),
    };
    this._appendEntry(entry);
    return entry.id;
  }

  appendSessionInfo(name) {
    const sanitizedName = String(name).replace(/[\r\n]+/g, " ").trim();
    const entry = {
      type: "session_info",
      id: __pi_sdk_session_generate_id(this.byId),
      parentId: this.leafId,
      timestamp: new Date().toISOString(),
      name: sanitizedName,
    };
    this._appendEntry(entry);
    return entry.id;
  }

  /** From the latest `session_info` entry; an empty name clears the title. */
  getSessionName() {
    const entries = this.getEntries();
    for (let i = entries.length - 1; i >= 0; i--) {
      const entry = entries[i];
      if (entry.type === "session_info") return entry.name && entry.name.trim() ? entry.name.trim() : undefined;
    }
    return undefined;
  }

  appendCustomMessageEntry(customType, content, display, details) {
    const entry = {
      type: "custom_message",
      customType,
      content,
      display,
      details,
      id: __pi_sdk_session_generate_id(this.byId),
      parentId: this.leafId,
      timestamp: new Date().toISOString(),
    };
    this._appendEntry(entry);
    return entry.id;
  }

  getLeafId() {
    return this.leafId;
  }

  getLeafEntry() {
    return this.leafId ? this.byId.get(this.leafId) : undefined;
  }

  getEntry(id) {
    return this.byId.get(id);
  }

  getChildren(parentId) {
    const children = [];
    for (const entry of this.byId.values()) {
      if (entry.parentId === parentId) children.push(entry);
    }
    return children;
  }

  getLabel(id) {
    return this.labelsById.get(id);
  }

  appendLabelChange(targetId, label) {
    if (!this.byId.has(targetId)) {
      throw new Error("Entry " + targetId + " not found");
    }
    const entry = {
      type: "label",
      id: __pi_sdk_session_generate_id(this.byId),
      parentId: this.leafId,
      timestamp: new Date().toISOString(),
      targetId,
      label,
    };
    this._appendEntry(entry);
    if (label) {
      this.labelsById.set(targetId, label);
      this.labelTimestampsById.set(targetId, entry.timestamp);
    } else {
      this.labelsById.delete(targetId);
      this.labelTimestampsById.delete(targetId);
    }
    return entry.id;
  }

  /**
   * Walk from an entry to the root, in path order, over every entry type.
   *
   * `fromId ?? this.leafId` — unlike `__pi_sdk_session_path`'s `null`-is-empty
   * rule, a `null` here collapses to the leaf. Both spellings are upstream's and
   * the difference is observable, so it is kept rather than unified.
   */
  getBranch(fromId) {
    const path = [];
    const startId = fromId === undefined || fromId === null ? this.leafId : fromId;
    let current = startId ? this.byId.get(startId) : undefined;
    while (current) {
      path.push(current);
      current = current.parentId ? this.byId.get(current.parentId) : undefined;
    }
    path.reverse();
    return path;
  }

  buildContextEntries() {
    return __pi_sdk_build_context_entries(this.getEntries(), this.leafId, this.byId);
  }

  buildSessionContext() {
    return __pi_sdk_build_session_context(this.getEntries(), this.leafId, this.byId);
  }

  buildSessionProjection() {
    return __pi_sdk_build_session_projection(this.getEntries(), this.leafId, this.byId);
  }

  getHeader() {
    const header = this.fileEntries.find((entry) => entry.type === "session");
    return header ? header : null;
  }

  /** Excludes the header. A fresh array; the entries themselves are live. */
  getEntries() {
    return this.fileEntries.filter((entry) => entry.type !== "session");
  }

  getTree() {
    const entries = this.getEntries();
    const nodeMap = new Map();
    const roots = [];

    for (const entry of entries) {
      nodeMap.set(entry.id, {
        entry,
        children: [],
        label: this.labelsById.get(entry.id),
        labelTimestamp: this.labelTimestampsById.get(entry.id),
      });
    }

    for (const entry of entries) {
      const node = nodeMap.get(entry.id);
      if (entry.parentId === null || entry.parentId === entry.id) {
        roots.push(node);
      } else {
        const parent = nodeMap.get(entry.parentId);
        // An orphan (a broken parent chain) is a root, not a lost subtree.
        if (parent) parent.children.push(node);
        else roots.push(node);
      }
    }

    // Oldest first, newest at the bottom. Iterative, because a deep tree would
    // blow the stack in a recursive sort.
    const stack = roots.slice();
    while (stack.length > 0) {
      const node = stack.pop();
      node.children.sort(
        (a, b) => new Date(a.entry.timestamp).getTime() - new Date(b.entry.timestamp).getTime(),
      );
      for (const child of node.children) stack.push(child);
    }

    return roots;
  }

  branch(branchFromId) {
    if (!this.byId.has(branchFromId)) {
      throw new Error("Entry " + branchFromId + " not found");
    }
    this.leafId = branchFromId;
  }

  resetLeaf() {
    this.leafId = null;
  }

  branchWithSummary(branchFromId, summary, details, fromHook, usage) {
    if (branchFromId !== null && !this.byId.has(branchFromId)) {
      throw new Error("Entry " + branchFromId + " not found");
    }
    const entry = {
      type: "branch_summary",
      id: __pi_sdk_session_generate_id(this.byId),
      parentId: branchFromId,
      timestamp: new Date().toISOString(),
      fromId: this.leafId !== null && this.leafId !== undefined ? this.leafId : "root",
      summary,
      details,
      usage,
      fromHook,
    };
    this.leafId = branchFromId;
    this._appendEntry(entry);
    return entry.id;
  }

  /**
   * Write a new session file holding only the root→leaf path, and return it.
   *
   * Labels are real tree entries whose children include later entries, so
   * dropping them means re-chaining what is kept; a compaction's
   * `firstKeptEntryId` is remapped through the same substitution. The file is
   * written only once the path holds an assistant message, which is the same
   * contract `newSession()` has — otherwise the first assistant response would
   * later find `flushed` false and write a second header.
   */
  createBranchedSession(leafId) {
    const path = __pi_virtual("node:path");
    const previousSessionFile = this.sessionFile;
    const branchPath = this.getBranch(leafId);
    if (branchPath.length === 0) {
      throw new Error("Entry " + leafId + " not found");
    }

    const pathWithoutLabels = [];
    const replacementByLabelId = new Map();
    const pendingLabelIds = [];
    let pathParentId = null;
    for (const entry of branchPath) {
      if (entry.type === "label") {
        pendingLabelIds.push(entry.id);
        continue;
      }
      for (const labelId of pendingLabelIds) replacementByLabelId.set(labelId, entry.id);
      pendingLabelIds.length = 0;
      pathWithoutLabels.push(
        entry.type === "compaction"
          ? {
              ...entry,
              parentId: pathParentId,
              firstKeptEntryId:
                replacementByLabelId.get(entry.firstKeptEntryId) !== undefined
                  ? replacementByLabelId.get(entry.firstKeptEntryId)
                  : entry.firstKeptEntryId,
            }
          : { ...entry, parentId: pathParentId },
      );
      pathParentId = entry.id;
    }

    const newSessionId = __pi_sdk_session_create_id();
    const timestamp = new Date().toISOString();
    const fileTimestamp = timestamp.replace(/[:.]/g, "-");
    const newSessionFile = path.join(this.getSessionDir(), fileTimestamp + "_" + newSessionId + ".jsonl");

    const header = {
      type: "session",
      version: __pi_sdk_session_version,
      id: newSessionId,
      timestamp,
      cwd: this.cwd,
      parentSession: this.persist ? previousSessionFile : undefined,
    };

    const pathEntryIds = new Set(pathWithoutLabels.map((entry) => entry.id));
    const labelsToWrite = [];
    for (const [targetId, label] of this.labelsById) {
      if (pathEntryIds.has(targetId)) {
        labelsToWrite.push({ targetId, label, timestamp: this.labelTimestampsById.get(targetId) });
      }
    }

    const buildLabelEntries = () => {
      const labelEntries = [];
      let parentId = pathWithoutLabels.length > 0 ? pathWithoutLabels[pathWithoutLabels.length - 1].id : null;
      for (const entry of labelsToWrite) {
        const labelEntry = {
          type: "label",
          id: __pi_sdk_session_generate_id(pathEntryIds),
          parentId,
          timestamp: entry.timestamp,
          targetId: entry.targetId,
          label: entry.label,
        };
        pathEntryIds.add(labelEntry.id);
        labelEntries.push(labelEntry);
        parentId = labelEntry.id;
      }
      return labelEntries;
    };

    if (this.persist) {
      const labelEntries = buildLabelEntries();
      this.fileEntries = [header, ...pathWithoutLabels, ...labelEntries];
      this.sessionId = newSessionId;
      this.sessionFile = newSessionFile;
      this._buildIndex();

      const hasAssistant = this.fileEntries.some(
        (candidate) =>
          candidate.type === "message" && candidate.message && candidate.message.role === "assistant",
      );
      if (hasAssistant) {
        this._rewriteFile();
        this.flushed = true;
      } else {
        this.flushed = false;
      }
      return newSessionFile;
    }

    const labelEntries = buildLabelEntries();
    this.fileEntries = [header, ...pathWithoutLabels, ...labelEntries];
    this.sessionId = newSessionId;
    this._buildIndex();
    return undefined;
  }

  static create(cwd, sessionDir, options) {
    const dir = sessionDir ? __pi_sdk_session_normalize_path(sessionDir) : __pi_sdk_session_get_default_dir(cwd);
    return new SessionManager(cwd, dir, undefined, true, options);
  }

  static open(sessionPath, sessionDir, cwdOverride) {
    const path = __pi_virtual("node:path");
    const resolvedPath = __pi_sdk_session_resolve_path(sessionPath);
    const header = cwdOverride === undefined ? __pi_sdk_session_read_header(resolvedPath) : null;
    const headerCwd = header && typeof header.cwd === "string" ? header.cwd : undefined;
    const cwd =
      cwdOverride !== undefined && cwdOverride !== null
        ? cwdOverride
        : headerCwd !== undefined && headerCwd !== null
          ? headerCwd
          : globalThis.process.cwd();
    // No sessionDir means "alongside the file being opened", which is what makes
    // branching a session from another project land next to its parent.
    const dir = sessionDir ? __pi_sdk_session_normalize_path(sessionDir) : path.resolve(resolvedPath, "..");
    return new SessionManager(cwd, dir, resolvedPath, true, undefined, undefined);
  }

  static continueRecent(cwd, sessionDir) {
    const dir = sessionDir ? __pi_sdk_session_normalize_path(sessionDir) : __pi_sdk_session_get_default_dir(cwd);
    const filterCwd = sessionDir !== undefined && dir !== __pi_sdk_session_default_dir_path(cwd);
    const mostRecent = __pi_sdk_session_find_most_recent(dir, filterCwd ? cwd : undefined);
    if (mostRecent) return new SessionManager(cwd, dir, mostRecent, true);
    return new SessionManager(cwd, dir, undefined, true);
  }

  static inMemory(cwd, options, entries) {
    return new SessionManager(
      cwd === undefined ? globalThis.process.cwd() : cwd,
      "",
      undefined,
      false,
      options,
      entries,
    );
  }

  /** Fork another project's session file into `targetCwd`, keeping the history. */
  static forkFrom(sourcePath, targetCwd, sessionDir, options) {
    const fs = __pi_virtual("node:fs");
    const path = __pi_virtual("node:path");
    const resolvedSourcePath = __pi_sdk_session_resolve_path(sourcePath);
    const resolvedTargetCwd = __pi_sdk_session_resolve_path(targetCwd);
    const sourceEntries = __pi_sdk_session_load_entries(resolvedSourcePath);
    if (sourceEntries.length === 0) {
      throw new Error("Cannot fork: source session file is empty or invalid: " + resolvedSourcePath);
    }
    const sourceHeader = sourceEntries.find((entry) => entry.type === "session");
    if (!sourceHeader) {
      throw new Error("Cannot fork: source session has no header: " + resolvedSourcePath);
    }

    const dir = sessionDir ? __pi_sdk_session_normalize_path(sessionDir) : __pi_sdk_session_get_default_dir(resolvedTargetCwd);
    if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });

    const opts = options || {};
    if (opts.id !== undefined) __pi_sdk_session_assert_valid_id(opts.id);
    const newSessionId = opts.id === undefined ? __pi_sdk_session_create_id() : opts.id;
    const timestamp = new Date().toISOString();
    const fileTimestamp = timestamp.replace(/[:.]/g, "-");
    const newSessionFile = path.join(dir, fileTimestamp + "_" + newSessionId + ".jsonl");

    const newHeader = {
      type: "session",
      version: __pi_sdk_session_version,
      id: newSessionId,
      timestamp,
      cwd: resolvedTargetCwd,
      parentSession: resolvedSourcePath,
    };
    fs.writeFileSync(newSessionFile, JSON.stringify(newHeader) + "\n", { flag: "wx" });
    for (const entry of sourceEntries) {
      if (entry.type !== "session") fs.appendFileSync(newSessionFile, JSON.stringify(entry) + "\n");
    }

    return new SessionManager(resolvedTargetCwd, dir, newSessionFile, true);
  }

  // The two statics left unported. They exist so a caller gets the named
  // `ERR_PI_SDK_UNIMPLEMENTED` with a reason it can act on, rather than "not a
  // function" on a class that otherwise works.
  static list() {
    throw __pi_sdk_gap_error(
      "@earendil-works/pi-coding-agent",
      "SessionManager.list",
      "the per-file `SessionInfo` projection (activity timestamp, branch name, first-message preview) is not ported; open a known session file with SessionManager.open(path) instead",
    );
  }

  static listAll() {
    throw __pi_sdk_gap_error(
      "@earendil-works/pi-coding-agent",
      "SessionManager.listAll",
      "the per-file `SessionInfo` projection (activity timestamp, branch name, first-message preview) is not ported; open a known session file with SessionManager.open(path) instead",
    );
  }
}

// --- `SettingsManager` ----------------------------------------------------
//
// Upstream's `SettingsManager`
// (`packages/coding-agent/src/core/settings-manager.ts`) is the global +
// project settings store: `<agentDir>/settings.json` and `<cwd>/.pi/settings.json`
// deep-merged into one view, with a per-field write journal so a save merges
// the fields this process touched into the file as it stands on disk rather
// than overwriting a concurrent writer's keys.
//
// Ported whole in JS, for the reason `SessionManager` is: it is file I/O over
// `node:fs` with no host state to call, so turning it into a `host_*` op would
// buy nothing and would add a signature to an import surface the plan pins
// stable. The merge rules, the migration rules and every default below are
// transliterated from upstream, so a settings file pi.dev wrote reads the same
// way here.
//
// Two substitutions for upstream's npm dependencies:
//
//  * `proper-lockfile` is not a virtual module in this host. The claim it
//    makes at this call site (`settings-manager.ts:236`, 10 attempts 20 ms
//    apart) is "the creator of `<path>.lock` wins, a second writer is told to
//    retry" — which `fs.openSync(lockPath, "wx")` gives directly: `wx` is
//    O_CREAT|O_EXCL, so the create either wins or fails `EEXIST`, and
//    `EEXIST` is exactly upstream's retry condition.
//  * `structuredClone` is replaced by `__pi_sdk_settings_clone`. The object
//    graph is plain JSON either way; the hand-written copy is chosen because
//    it reproduces the one difference that can be observed — an explicitly
//    `undefined` key survives, where a `structuredClone`-of-JSON and a
//    JSON round-trip would disagree.

const __pi_sdk_config_dir_name = ".pi";
const __pi_sdk_settings_global = "global";
const __pi_sdk_settings_project = "project";
const __pi_sdk_settings_max_agent_retry_delay_ms = 60000;
const __pi_sdk_settings_default_http_idle_timeout_ms = 300000;
const __pi_sdk_settings_default_compaction_tokens = {
  reserveTokens: 16384,
  keepRecentTokens: 20000,
};

function __pi_sdk_settings_clone(value) {
  if (Array.isArray(value)) return value.map(__pi_sdk_settings_clone);
  if (value !== null && typeof value === "object") {
    const out = {};
    for (const key of Object.keys(value)) out[key] = __pi_sdk_settings_clone(value[key]);
    return out;
  }
  return value;
}

function __pi_sdk_settings_is_mergeable(value) {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

// `deepMergeObjects` (`:164`). A nested object merges key by key; everything
// else — an array, a scalar, `null` — replaces. An override key set to
// `undefined` is skipped rather than written, which is what keeps
// `applyOverrides({theme: undefined})` from erasing a configured theme.
function __pi_sdk_settings_deep_merge(base, overrides) {
  const result = { ...base };
  for (const key of Object.keys(overrides)) {
    const overrideValue = overrides[key];
    if (overrideValue === undefined) continue;
    const baseValue = base[key];
    result[key] =
      __pi_sdk_settings_is_mergeable(baseValue) && __pi_sdk_settings_is_mergeable(overrideValue)
        ? __pi_sdk_settings_deep_merge(baseValue, overrideValue)
        : overrideValue;
  }
  return result;
}

function __pi_sdk_settings_deep_merge_settings(base, overrides) {
  return __pi_sdk_settings_deep_merge(base, overrides);
}

// `stripBom` (`src/utils/text.ts:7`): the editor that writes settings.json may
// have saved a UTF-8 BOM, and `JSON.parse` refuses the resulting text.
function __pi_sdk_settings_strip_bom(content) {
  return content.startsWith("﻿") ? content.slice(1) : content;
}

// `parseHttpIdleTimeoutMs` (`src/core/http-dispatcher.ts:19`). The string form
// is not decoration: `"disabled"` is the documented spelling of "no timeout"
// and reaches here through the settings file, so it has to mean `0` rather
// than failing the numeric check.
function __pi_sdk_settings_parse_timeout_number(value) {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) return undefined;
  return Math.floor(value);
}

function __pi_sdk_settings_parse_timeout(value, settingName) {
  let parsed;
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (trimmed.toLowerCase() === "disabled") parsed = 0;
    else if (trimmed.length === 0) parsed = undefined;
    else parsed = __pi_sdk_settings_parse_timeout_number(Number(trimmed));
  } else {
    parsed = __pi_sdk_settings_parse_timeout_number(value);
  }
  if (parsed !== undefined) return parsed;
  if (value !== undefined) {
    throw new Error("Invalid " + settingName + " setting: " + String(value));
  }
  return undefined;
}

function __pi_sdk_settings_error(scope, error, path) {
  const value = {
    scope: scope,
    error: error instanceof Error ? error : new Error(String(error)),
  };
  if (path) value.path = path;
  return value;
}

// `FileSettingsStorage` (`:225`). `withLock` is the whole storage protocol:
// hand the callback the file's current text, write whatever it returns (if
// anything) while holding the lock. A callback that returns `undefined` is a
// read, and a read of a missing file neither creates the directory nor takes
// the lock — which is why a `SettingsManager.create` on a clean checkout
// leaves no trace on disk.
class __pi_sdk_file_settings_storage {
  constructor(cwd, agentDir) {
    const path = __pi_virtual("node:path");
    const resolvedCwd = __pi_sdk_session_resolve_path(cwd);
    const resolvedAgentDir = __pi_sdk_session_resolve_path(agentDir);
    this.globalSettingsPath = path.join(resolvedAgentDir, "settings.json");
    this.projectSettingsPath = path.join(resolvedCwd, __pi_sdk_config_dir_name, "settings.json");
  }

  _acquire(path) {
    const fs = __pi_virtual("node:fs");
    const lockPath = path + ".lock";
    const maxAttempts = 10;
    const delayMs = 20;
    let lastError;
    for (let attempt = 1; attempt <= maxAttempts; attempt++) {
      try {
        const fd = fs.openSync(lockPath, "wx");
        return function release() {
          try {
            fs.closeSync(fd);
          } finally {
            fs.unlinkSync(lockPath);
          }
        };
      } catch (error) {
        const code =
          error !== null && typeof error === "object" ? String(error.code) : undefined;
        if (code !== "EEXIST" || attempt === maxAttempts) throw error;
        lastError = error;
        // A synchronous spin, as upstream does: the callback contract is
        // synchronous, so there is no event loop to yield to.
        const start = Date.now();
        while (Date.now() - start < delayMs) {
          // wait for the other writer
        }
      }
    }
    throw lastError || new Error("Failed to acquire settings lock");
  }

  withLock(scope, fn) {
    const fs = __pi_virtual("node:fs");
    const path = __pi_virtual("node:path");
    const filePath =
      scope === __pi_sdk_settings_global ? this.globalSettingsPath : this.projectSettingsPath;
    const dir = path.dirname(filePath);

    let release;
    try {
      const fileExists = fs.existsSync(filePath);
      if (fileExists) release = this._acquire(filePath);
      const current = fileExists ? fs.readFileSync(filePath, "utf8") : undefined;
      const next = fn(current);
      if (next !== undefined) {
        if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });
        if (!release) release = this._acquire(filePath);
        fs.writeFileSync(filePath, next, "utf8");
      }
    } finally {
      if (release) release();
    }
  }
}

// `InMemorySettingsStorage` (`:294`): the same protocol over two strings, so
// `SettingsManager.inMemory()` and a file-backed manager differ in no accessor.
class __pi_sdk_in_memory_settings_storage {
  constructor() {
    this.global = undefined;
    this.project = undefined;
  }

  withLock(scope, fn) {
    const current = scope === __pi_sdk_settings_global ? this.global : this.project;
    const next = fn(current);
    if (next === undefined) return;
    if (scope === __pi_sdk_settings_global) this.global = next;
    else this.project = next;
  }
}

class SettingsManager {
  constructor(
    storage,
    initialGlobal,
    initialProject,
    globalLoadError,
    projectLoadError,
    initialErrors,
    projectTrusted,
    settingsPaths,
  ) {
    this.storage = storage;
    this.globalSettings = initialGlobal;
    this.projectSettings = initialProject;
    this.projectTrusted = projectTrusted === undefined ? true : projectTrusted;
    this.globalSettingsLoadError = globalLoadError || null;
    this.projectSettingsLoadError = projectLoadError || null;
    this.errors = (initialErrors || []).slice();
    this.settingsPaths = settingsPaths || {};
    this.modifiedFields = new Set();
    this.modifiedNestedFields = new Map();
    this.modifiedProjectFields = new Set();
    this.modifiedProjectNestedFields = new Map();
    this.writeQueue = Promise.resolve();
    this.settings = __pi_sdk_settings_deep_merge_settings(this.globalSettings, this.projectSettings);
  }

  static create(cwd, agentDir, options) {
    const path = __pi_virtual("node:path");
    const dir = agentDir === undefined ? __pi_sdk_get_agent_dir() : agentDir;
    const opts = options === undefined ? {} : options;
    const resolvedCwd = __pi_sdk_session_resolve_path(cwd);
    const resolvedAgentDir = __pi_sdk_session_resolve_path(dir);
    const storage = new __pi_sdk_file_settings_storage(resolvedCwd, resolvedAgentDir);
    return SettingsManager._from_storage_with_paths(storage, opts, {
      global: path.join(resolvedAgentDir, "settings.json"),
      project: path.join(resolvedCwd, __pi_sdk_config_dir_name, "settings.json"),
    });
  }

  static fromStorage(storage, options) {
    return SettingsManager._from_storage_with_paths(
      storage,
      options === undefined ? {} : options,
      {},
    );
  }

  static _from_storage_with_paths(storage, options, settingsPaths) {
    const projectTrusted = options.projectTrusted === undefined ? true : options.projectTrusted;
    const globalLoad = SettingsManager._try_load(storage, __pi_sdk_settings_global);
    const projectLoad = SettingsManager._try_load(storage, __pi_sdk_settings_project, projectTrusted);
    const initialErrors = [];
    if (globalLoad.error) {
      initialErrors.push(
        __pi_sdk_settings_error(__pi_sdk_settings_global, globalLoad.error, settingsPaths.global),
      );
    }
    if (projectLoad.error) {
      initialErrors.push(
        __pi_sdk_settings_error(__pi_sdk_settings_project, projectLoad.error, settingsPaths.project),
      );
    }
    return new SettingsManager(
      storage,
      globalLoad.settings,
      projectLoad.settings,
      globalLoad.error,
      projectLoad.error,
      initialErrors,
      projectTrusted,
      settingsPaths,
    );
  }

  static inMemory(settings, options) {
    const storage = new __pi_sdk_in_memory_settings_storage();
    const initial = SettingsManager._migrate(
      __pi_sdk_settings_clone(settings === undefined ? {} : settings),
    );
    storage.withLock(__pi_sdk_settings_global, function () {
      return JSON.stringify(initial, null, 2);
    });
    return SettingsManager.fromStorage(storage, options);
  }

  static _load(storage, scope, projectTrusted) {
    const trusted = projectTrusted === undefined ? true : projectTrusted;
    if (scope === __pi_sdk_settings_project && !trusted) return {};

    let content;
    storage.withLock(scope, function (current) {
      content = current;
      return undefined;
    });

    if (!content) return {};
    return SettingsManager._migrate(JSON.parse(__pi_sdk_settings_strip_bom(content)));
  }

  static _try_load(storage, scope, projectTrusted) {
    try {
      return { settings: SettingsManager._load(storage, scope, projectTrusted), error: null };
    } catch (error) {
      return { settings: {}, error: error };
    }
  }

  // `migrateSettings` (`:436`). Each rule fires only when the *new* spelling is
  // absent, so a file already written by this version is passed through
  // untouched and a file migrated once cannot be migrated into a different
  // shape on the next read.
  static _migrate(settings) {
    if ("queueMode" in settings && !("steeringMode" in settings)) {
      settings.steeringMode = settings.queueMode;
      delete settings.queueMode;
    }

    if (!("transport" in settings) && typeof settings.websockets === "boolean") {
      settings.transport = settings.websockets ? "websocket" : "sse";
      delete settings.websockets;
    }

    if (
      "skills" in settings &&
      typeof settings.skills === "object" &&
      settings.skills !== null &&
      !Array.isArray(settings.skills)
    ) {
      const skillsSettings = settings.skills;
      if (
        skillsSettings.enableSkillCommands !== undefined &&
        settings.enableSkillCommands === undefined
      ) {
        settings.enableSkillCommands = skillsSettings.enableSkillCommands;
      }
      if (
        Array.isArray(skillsSettings.customDirectories) &&
        skillsSettings.customDirectories.length > 0
      ) {
        settings.skills = skillsSettings.customDirectories;
      } else {
        delete settings.skills;
      }
    }

    if (
      "retry" in settings &&
      typeof settings.retry === "object" &&
      settings.retry !== null &&
      !Array.isArray(settings.retry)
    ) {
      const retrySettings = settings.retry;
      const providerSettings =
        typeof retrySettings.provider === "object" && retrySettings.provider !== null
          ? retrySettings.provider
          : undefined;
      if (
        typeof retrySettings.maxDelayMs === "number" &&
        (providerSettings === undefined ||
          providerSettings.maxRetryDelayMs === undefined ||
          providerSettings.maxRetryDelayMs === null)
      ) {
        retrySettings.provider = {
          ...(providerSettings || {}),
          maxRetryDelayMs: retrySettings.maxDelayMs,
        };
      }
      delete retrySettings.maxDelayMs;
    }

    return settings;
  }

  getGlobalSettings() {
    return __pi_sdk_settings_clone(this.globalSettings);
  }

  getProjectSettings() {
    return __pi_sdk_settings_clone(this.projectSettings);
  }

  isProjectTrusted() {
    return this.projectTrusted;
  }

  setProjectTrusted(trusted) {
    if (this.projectTrusted === trusted) return;

    this.projectTrusted = trusted;
    this.modifiedProjectFields.clear();
    this.modifiedProjectNestedFields.clear();

    if (!trusted) {
      this.projectSettings = {};
      this.projectSettingsLoadError = null;
      this.settings = __pi_sdk_settings_deep_merge_settings(this.globalSettings, this.projectSettings);
      return;
    }

    const projectLoad = SettingsManager._try_load(this.storage, __pi_sdk_settings_project, trusted);
    this.projectSettings = projectLoad.settings;
    this.projectSettingsLoadError = projectLoad.error;
    if (projectLoad.error) this._record_error(__pi_sdk_settings_project, projectLoad.error);
    this.settings = __pi_sdk_settings_deep_merge_settings(this.globalSettings, this.projectSettings);
  }

  async reload() {
    await this.writeQueue;
    const globalLoad = SettingsManager._try_load(this.storage, __pi_sdk_settings_global);
    if (!globalLoad.error) {
      this.globalSettings = globalLoad.settings;
      this.globalSettingsLoadError = null;
    } else {
      this.globalSettingsLoadError = globalLoad.error;
      this._record_error(__pi_sdk_settings_global, globalLoad.error);
    }

    this.modifiedFields.clear();
    this.modifiedNestedFields.clear();
    this.modifiedProjectFields.clear();
    this.modifiedProjectNestedFields.clear();

    const projectLoad = SettingsManager._try_load(
      this.storage,
      __pi_sdk_settings_project,
      this.projectTrusted,
    );
    if (!projectLoad.error) {
      this.projectSettings = projectLoad.settings;
      this.projectSettingsLoadError = null;
    } else {
      this.projectSettingsLoadError = projectLoad.error;
      this._record_error(__pi_sdk_settings_project, projectLoad.error);
    }

    this.settings = __pi_sdk_settings_deep_merge_settings(this.globalSettings, this.projectSettings);
  }

  applyOverrides(overrides) {
    this.settings = __pi_sdk_settings_deep_merge_settings(this.settings, overrides);
  }

  _mark_modified(field, nestedKey) {
    this.modifiedFields.add(field);
    if (nestedKey) {
      if (!this.modifiedNestedFields.has(field)) this.modifiedNestedFields.set(field, new Set());
      this.modifiedNestedFields.get(field).add(nestedKey);
    }
  }

  _mark_project_modified(field, nestedKey) {
    this.modifiedProjectFields.add(field);
    if (nestedKey) {
      if (!this.modifiedProjectNestedFields.has(field)) {
        this.modifiedProjectNestedFields.set(field, new Set());
      }
      this.modifiedProjectNestedFields.get(field).add(nestedKey);
    }
  }

  _assert_project_trusted() {
    if (!this.projectTrusted) {
      throw new Error("Project is not trusted; refusing to write project settings");
    }
  }

  _record_error(scope, error) {
    this.errors.push(__pi_sdk_settings_error(scope, error, this.settingsPaths[scope]));
  }

  _clear_modified_scope(scope) {
    if (scope === __pi_sdk_settings_global) {
      this.modifiedFields.clear();
      this.modifiedNestedFields.clear();
      return;
    }
    this.modifiedProjectFields.clear();
    this.modifiedProjectNestedFields.clear();
  }

  // Writes are serialised through a promise chain, and a failure inside the
  // task is recorded rather than rethrown: a caller that cannot await
  // `save()` still gets the error out of `drainErrors()`, and one rejected
  // write does not wedge the queue for the next.
  _enqueue_write(scope, task) {
    this.writeQueue = this.writeQueue
      .then(() => {
        if (scope === __pi_sdk_settings_project) this._assert_project_trusted();
        task();
        this._clear_modified_scope(scope);
      })
      .catch((error) => {
        this._record_error(scope, error);
      });
  }

  _clone_modified_nested(source) {
    const snapshot = new Map();
    for (const [key, value] of source.entries()) snapshot.set(key, new Set(value));
    return snapshot;
  }

  // `persistScopedSettings` (`:632`). The file on disk is the base and only
  // the fields this process marked are lifted from memory — so two processes
  // editing different settings do not overwrite one another, and a field
  // modified *nested* (`terminal.images`) replaces just that key.
  _persist_scoped_settings(scope, snapshotSettings, modifiedFields, modifiedNestedFields) {
    this.storage.withLock(scope, (current) => {
      const currentFileSettings = current
        ? SettingsManager._migrate(JSON.parse(__pi_sdk_settings_strip_bom(current)))
        : {};
      const mergedSettings = { ...currentFileSettings };
      for (const field of modifiedFields) {
        const value = snapshotSettings[field];
        if (modifiedNestedFields.has(field) && typeof value === "object" && value !== null) {
          const nestedModified = modifiedNestedFields.get(field);
          const baseNested = currentFileSettings[field] || {};
          const mergedNested = { ...baseNested };
          for (const nestedKey of nestedModified) mergedNested[nestedKey] = value[nestedKey];
          mergedSettings[field] = mergedNested;
        } else {
          mergedSettings[field] = value;
        }
      }
      return JSON.stringify(mergedSettings, null, 2);
    });
  }

  _save() {
    this.settings = __pi_sdk_settings_deep_merge_settings(this.globalSettings, this.projectSettings);

    // A file that failed to parse is never written back: the in-memory view
    // came from `{}`, and persisting it would turn a syntax error the user can
    // fix into a settings file that has lost everything it held.
    if (this.globalSettingsLoadError) return;

    const snapshot = __pi_sdk_settings_clone(this.globalSettings);
    const modifiedFields = new Set(this.modifiedFields);
    const modifiedNestedFields = this._clone_modified_nested(this.modifiedNestedFields);

    this._enqueue_write(__pi_sdk_settings_global, () => {
      this._persist_scoped_settings(
        __pi_sdk_settings_global,
        snapshot,
        modifiedFields,
        modifiedNestedFields,
      );
    });
  }

  _save_project_settings(settings) {
    this._assert_project_trusted();
    this.projectSettings = __pi_sdk_settings_clone(settings);
    this.settings = __pi_sdk_settings_deep_merge_settings(this.globalSettings, this.projectSettings);

    if (this.projectSettingsLoadError) return;

    const snapshot = __pi_sdk_settings_clone(this.projectSettings);
    const modifiedFields = new Set(this.modifiedProjectFields);
    const modifiedNestedFields = this._clone_modified_nested(this.modifiedProjectNestedFields);
    this._enqueue_write(__pi_sdk_settings_project, () => {
      this._persist_scoped_settings(
        __pi_sdk_settings_project,
        snapshot,
        modifiedFields,
        modifiedNestedFields,
      );
    });
  }

  _update_project_settings(field, update) {
    this._assert_project_trusted();
    const projectSettings = __pi_sdk_settings_clone(this.projectSettings);
    update(projectSettings);
    this._mark_project_modified(field);
    this._save_project_settings(projectSettings);
  }

  async flush() {
    await this.writeQueue;
  }

  drainErrors() {
    const drained = this.errors.slice();
    this.errors = [];
    return drained;
  }

  getLastChangelogVersion() {
    return this.settings.lastChangelogVersion;
  }

  setLastChangelogVersion(version) {
    this.globalSettings.lastChangelogVersion = version;
    this._mark_modified("lastChangelogVersion");
    this._save();
  }

  getSessionDir() {
    const sessionDir = this.settings.sessionDir;
    return sessionDir ? __pi_sdk_session_normalize_path(sessionDir) : sessionDir;
  }

  getDefaultProvider() {
    return this.settings.defaultProvider;
  }

  getDefaultModel() {
    return this.settings.defaultModel;
  }

  setDefaultProvider(provider) {
    this.globalSettings.defaultProvider = provider;
    this._mark_modified("defaultProvider");
    this._save();
  }

  setDefaultModel(modelId) {
    this.globalSettings.defaultModel = modelId;
    this._mark_modified("defaultModel");
    this._save();
  }

  setDefaultModelAndProvider(provider, modelId) {
    this.globalSettings.defaultProvider = provider;
    this.globalSettings.defaultModel = modelId;
    this._mark_modified("defaultProvider");
    this._mark_modified("defaultModel");
    this._save();
  }

  getSteeringMode() {
    return this.settings.steeringMode || "one-at-a-time";
  }

  setSteeringMode(mode) {
    this.globalSettings.steeringMode = mode;
    this._mark_modified("steeringMode");
    this._save();
  }

  getFollowUpMode() {
    return this.settings.followUpMode || "one-at-a-time";
  }

  setFollowUpMode(mode) {
    this.globalSettings.followUpMode = mode;
    this._mark_modified("followUpMode");
    this._save();
  }

  getThemeSetting() {
    const value = this.settings.theme;
    return typeof value === "string" ? value : undefined;
  }

  // A theme name containing "/" is a *path*, not one of the built-in themes, so
  // it is deliberately not returned here — the caller that wants a name would
  // otherwise be handed a path it cannot resolve.
  getTheme() {
    const theme = this.getThemeSetting();
    return theme !== undefined && theme.includes("/") ? undefined : theme;
  }

  setTheme(theme) {
    this.globalSettings.theme = theme;
    this._mark_modified("theme");
    this._save();
  }

  getDefaultThinkingLevel() {
    return this.settings.defaultThinkingLevel;
  }

  setDefaultThinkingLevel(level) {
    this.globalSettings.defaultThinkingLevel = level;
    this._mark_modified("defaultThinkingLevel");
    this._save();
  }

  getModelThinkingLevel(provider, modelId) {
    const levels = this.settings.modelThinkingLevels;
    return levels === undefined ? undefined : levels[provider + "/" + modelId];
  }

  getAllModelThinkingLevels() {
    return { ...(this.settings.modelThinkingLevels || {}) };
  }

  setModelThinkingLevel(provider, modelId, level) {
    if (!this.globalSettings.modelThinkingLevels) this.globalSettings.modelThinkingLevels = {};
    this.globalSettings.modelThinkingLevels[provider + "/" + modelId] = level;
    this._mark_modified("modelThinkingLevels");
    this._save();
  }

  removeModelThinkingLevel(provider, modelId) {
    if (!this.globalSettings.modelThinkingLevels) return;
    delete this.globalSettings.modelThinkingLevels[provider + "/" + modelId];
    if (Object.keys(this.globalSettings.modelThinkingLevels).length === 0) {
      delete this.globalSettings.modelThinkingLevels;
    }
    this._mark_modified("modelThinkingLevels");
    this._save();
  }

  getTransport() {
    return this.settings.transport === undefined ? "auto" : this.settings.transport;
  }

  setTransport(transport) {
    this.globalSettings.transport = transport;
    this._mark_modified("transport");
    this._save();
  }

  getCompactionEnabled() {
    const compaction = this.settings.compaction;
    return compaction === undefined || compaction.enabled === undefined ? true : compaction.enabled;
  }

  setCompactionEnabled(enabled) {
    if (!this.globalSettings.compaction) this.globalSettings.compaction = {};
    this.globalSettings.compaction.enabled = enabled;
    this._mark_modified("compaction", "enabled");
    this._save();
  }

  // `getCompactionTokenSetting` (`:854`). The ordinary setting, the per-model
  // override and the built-in default are tried in that order, and a value that
  // is present but not a non-negative safe integer is a caller error rather
  // than something to fall back from — silently using the default would hide a
  // typo that changes how much context is kept.
  _get_compaction_token_setting(field, model) {
    const compaction = this.settings.compaction;
    const ordinary = compaction === undefined ? undefined : compaction[field];
    if (
      ordinary !== undefined &&
      (typeof ordinary !== "number" || !Number.isSafeInteger(ordinary) || ordinary < 0)
    ) {
      throw new Error(
        "Invalid compaction." +
          field +
          " setting: " +
          String(ordinary) +
          ". Expected a non-negative safe integer.",
      );
    }

    const modelKey = model ? model.provider + "/" + model.id : undefined;
    const overrides = compaction === undefined ? undefined : compaction.modelOverrides;
    const entry = modelKey !== undefined && overrides !== undefined ? overrides[modelKey] : undefined;
    if (entry !== undefined && !__pi_sdk_settings_is_mergeable(entry)) {
      throw new Error(
        'Invalid compaction.modelOverrides["' +
          modelKey +
          '"] setting: ' +
          String(entry) +
          ". Expected an object.",
      );
    }
    const override = entry === undefined ? undefined : entry[field];
    if (
      override !== undefined &&
      (typeof override !== "number" || !Number.isSafeInteger(override) || override < 0)
    ) {
      throw new Error(
        'Invalid compaction.modelOverrides["' +
          modelKey +
          '"].' +
          field +
          " setting: " +
          String(override) +
          ". Expected a non-negative safe integer.",
      );
    }
    if (override !== undefined) return override;
    if (ordinary !== undefined) return ordinary;
    return __pi_sdk_settings_default_compaction_tokens[field];
  }

  getCompactionReserveTokens(model) {
    return this._get_compaction_token_setting("reserveTokens", model);
  }

  getCompactionKeepRecentTokens(model) {
    return this._get_compaction_token_setting("keepRecentTokens", model);
  }

  getCompactionSettings(model) {
    return {
      enabled: this.getCompactionEnabled(),
      reserveTokens: this.getCompactionReserveTokens(model),
      keepRecentTokens: this.getCompactionKeepRecentTokens(model),
    };
  }

  getBranchSummarySettings() {
    const branchSummary = this.settings.branchSummary;
    return {
      reserveTokens:
        branchSummary === undefined || branchSummary.reserveTokens === undefined
          ? 16384
          : branchSummary.reserveTokens,
      skipPrompt:
        branchSummary === undefined || branchSummary.skipPrompt === undefined
          ? false
          : branchSummary.skipPrompt,
    };
  }

  getBranchSummarySkipPrompt() {
    const branchSummary = this.settings.branchSummary;
    return branchSummary === undefined || branchSummary.skipPrompt === undefined
      ? false
      : branchSummary.skipPrompt;
  }

  getRetryEnabled() {
    const retry = this.settings.retry;
    return retry === undefined || retry.enabled === undefined ? true : retry.enabled;
  }

  setRetryEnabled(enabled) {
    if (!this.globalSettings.retry) this.globalSettings.retry = {};
    this.globalSettings.retry.enabled = enabled;
    this._mark_modified("retry", "enabled");
    this._save();
  }

  getRetrySettings() {
    const retry = this.settings.retry || {};
    return {
      enabled: this.getRetryEnabled(),
      maxRetries: retry.maxRetries === undefined ? 3 : retry.maxRetries,
      baseDelayMs: retry.baseDelayMs === undefined ? 2000 : retry.baseDelayMs,
      maxAgentDelayMs:
        retry.maxAgentDelayMs === undefined
          ? __pi_sdk_settings_max_agent_retry_delay_ms
          : retry.maxAgentDelayMs,
    };
  }

  getHttpIdleTimeoutMs() {
    const parsed = __pi_sdk_settings_parse_timeout(
      this.settings.httpIdleTimeoutMs,
      "httpIdleTimeoutMs",
    );
    return parsed === undefined ? __pi_sdk_settings_default_http_idle_timeout_ms : parsed;
  }

  setHttpIdleTimeoutMs(timeoutMs) {
    if (!Number.isFinite(timeoutMs) || timeoutMs < 0) {
      throw new Error("Invalid httpIdleTimeoutMs setting: " + String(timeoutMs));
    }
    this.globalSettings.httpIdleTimeoutMs = Math.floor(timeoutMs);
    this._mark_modified("httpIdleTimeoutMs");
    this._save();
  }

  getProviderRetrySettings() {
    const provider = (this.settings.retry || {}).provider || {};
    return {
      timeoutMs: provider.timeoutMs,
      maxRetries: provider.maxRetries,
      maxRetryDelayMs: provider.maxRetryDelayMs === undefined ? 60000 : provider.maxRetryDelayMs,
    };
  }

  getWebSocketConnectTimeoutMs() {
    return __pi_sdk_settings_parse_timeout(
      this.settings.websocketConnectTimeoutMs,
      "websocketConnectTimeoutMs",
    );
  }

  getHideThinkingBlock() {
    return this.settings.hideThinkingBlock === undefined ? false : this.settings.hideThinkingBlock;
  }

  getShowCacheMissNotices() {
    const value = this.settings.showCacheMissNotices;
    return value === undefined ? false : value;
  }

  getExternalEditorCommand() {
    const env = globalThis.process.env || {};
    const configuredEditor = this.settings.externalEditor;
    if (typeof configuredEditor === "string" && configuredEditor.trim() !== "") {
      return configuredEditor;
    }
    const environmentEditor = env.VISUAL || env.EDITOR;
    if (environmentEditor) return environmentEditor;
    return globalThis.process.platform === "win32" ? "notepad" : "nano";
  }

  setHideThinkingBlock(hide) {
    this.globalSettings.hideThinkingBlock = hide;
    this._mark_modified("hideThinkingBlock");
    this._save();
  }

  setShowCacheMissNotices(show) {
    this.globalSettings.showCacheMissNotices = show;
    this._mark_modified("showCacheMissNotices");
    this._save();
  }

  getShellPath() {
    const shellPath = this.settings.shellPath;
    return shellPath ? __pi_sdk_session_normalize_path(shellPath) : shellPath;
  }

  setShellPath(value) {
    this.globalSettings.shellPath = value;
    this._mark_modified("shellPath");
    this._save();
  }

  getQuietStartup() {
    return this.settings.quietStartup === undefined ? false : this.settings.quietStartup;
  }

  setQuietStartup(quiet) {
    this.globalSettings.quietStartup = quiet;
    this._mark_modified("quietStartup");
    this._save();
  }

  getDefaultProjectTrust() {
    const value = this.globalSettings.defaultProjectTrust;
    return value === "always" || value === "never" ? value : "ask";
  }

  setDefaultProjectTrust(value) {
    this.globalSettings.defaultProjectTrust = value;
    this._mark_modified("defaultProjectTrust");
    this._save();
  }

  getShellCommandPrefix() {
    return this.settings.shellCommandPrefix;
  }

  setShellCommandPrefix(prefix) {
    this.globalSettings.shellCommandPrefix = prefix;
    this._mark_modified("shellCommandPrefix");
    this._save();
  }

  getNpmCommand() {
    return this.settings.npmCommand ? [...this.settings.npmCommand] : undefined;
  }

  setNpmCommand(command) {
    this.globalSettings.npmCommand = command ? [...command] : undefined;
    this._mark_modified("npmCommand");
    this._save();
  }

  getCollapseChangelog() {
    return this.settings.collapseChangelog === undefined ? false : this.settings.collapseChangelog;
  }

  setCollapseChangelog(collapse) {
    this.globalSettings.collapseChangelog = collapse;
    this._mark_modified("collapseChangelog");
    this._save();
  }

  getEnableInstallTelemetry() {
    const value = this.settings.enableInstallTelemetry;
    return value === undefined ? true : value;
  }

  setEnableInstallTelemetry(enabled) {
    this.globalSettings.enableInstallTelemetry = enabled;
    this._mark_modified("enableInstallTelemetry");
    this._save();
  }

  getEnableAnalytics() {
    return this.settings.enableAnalytics === undefined ? false : this.settings.enableAnalytics;
  }

  getTrackingId() {
    return this.settings.trackingId;
  }

  setEnableAnalytics(enabled) {
    this.globalSettings.enableAnalytics = enabled;
    this._mark_modified("enableAnalytics");
    if (enabled && !this.globalSettings.trackingId) {
      this.globalSettings.trackingId = __pi_virtual("node:crypto").randomUUID();
      this._mark_modified("trackingId");
    }
    this._save();
  }

  getPackages() {
    return [...(this.settings.packages || [])];
  }

  setPackages(packages) {
    this.globalSettings.packages = packages;
    this._mark_modified("packages");
    this._save();
  }

  setProjectPackages(packages) {
    this._update_project_settings("packages", (settings) => {
      settings.packages = packages;
    });
  }

  getExtensionPaths() {
    return [...(this.settings.extensions || [])];
  }

  setExtensionPaths(paths) {
    this.globalSettings.extensions = paths;
    this._mark_modified("extensions");
    this._save();
  }

  setProjectExtensionPaths(paths) {
    this._update_project_settings("extensions", (settings) => {
      settings.extensions = paths;
    });
  }

  getSkillPaths() {
    return [...(this.settings.skills || [])];
  }

  setSkillPaths(paths) {
    this.globalSettings.skills = paths;
    this._mark_modified("skills");
    this._save();
  }

  setProjectSkillPaths(paths) {
    this._update_project_settings("skills", (settings) => {
      settings.skills = paths;
    });
  }

  getPromptTemplatePaths() {
    return [...(this.settings.prompts || [])];
  }

  setPromptTemplatePaths(paths) {
    this.globalSettings.prompts = paths;
    this._mark_modified("prompts");
    this._save();
  }

  setProjectPromptTemplatePaths(paths) {
    this._update_project_settings("prompts", (settings) => {
      settings.prompts = paths;
    });
  }

  getThemePaths() {
    return [...(this.settings.themes || [])];
  }

  setThemePaths(paths) {
    this.globalSettings.themes = paths;
    this._mark_modified("themes");
    this._save();
  }

  setProjectThemePaths(paths) {
    this._update_project_settings("themes", (settings) => {
      settings.themes = paths;
    });
  }

  getEnableSkillCommands() {
    return this.settings.enableSkillCommands === undefined ? true : this.settings.enableSkillCommands;
  }

  setEnableSkillCommands(enabled) {
    this.globalSettings.enableSkillCommands = enabled;
    this._mark_modified("enableSkillCommands");
    this._save();
  }

  getThinkingBudgets() {
    return this.settings.thinkingBudgets;
  }

  // `getTerminalCapabilityOverrides` (`:1178`). The three-valued settings are
  // flattened to what the terminal probe understands: `images` is a name, or
  // `null` for "explicitly off", and an unset or `"auto"` value contributes no
  // key at all so the probe's own detection decides instead of a default here.
  getTerminalCapabilityOverrides() {
    const terminal = this.settings.terminal;
    const images = terminal === undefined ? undefined : terminal.images;
    const overrides = {};
    if (images === "kitty" || images === "iterm2") overrides.images = images;
    else if (images === false) overrides.images = null;
    if (terminal !== undefined && typeof terminal.trueColor === "boolean") {
      overrides.trueColor = terminal.trueColor;
    }
    if (terminal !== undefined && typeof terminal.hyperlinks === "boolean") {
      overrides.hyperlinks = terminal.hyperlinks;
    }
    return overrides;
  }

  getShowImages() {
    const terminal = this.settings.terminal;
    return terminal === undefined || terminal.showImages === undefined ? true : terminal.showImages;
  }

  setShowImages(show) {
    if (!this.globalSettings.terminal) this.globalSettings.terminal = {};
    this.globalSettings.terminal.showImages = show;
    this._mark_modified("terminal", "showImages");
    this._save();
  }

  getImageWidthCells() {
    const terminal = this.settings.terminal;
    const width = terminal === undefined ? undefined : terminal.imageWidthCells;
    if (typeof width !== "number" || !Number.isFinite(width)) return 60;
    return Math.max(1, Math.floor(width));
  }

  setImageWidthCells(width) {
    if (!this.globalSettings.terminal) this.globalSettings.terminal = {};
    this.globalSettings.terminal.imageWidthCells = Math.max(1, Math.floor(width));
    this._mark_modified("terminal", "imageWidthCells");
    this._save();
  }

  getClearOnShrink() {
    const terminal = this.settings.terminal;
    if (terminal !== undefined && terminal.clearOnShrink !== undefined) {
      return terminal.clearOnShrink;
    }
    return (globalThis.process.env || {}).PI_CLEAR_ON_SHRINK === "1";
  }

  setClearOnShrink(enabled) {
    if (!this.globalSettings.terminal) this.globalSettings.terminal = {};
    this.globalSettings.terminal.clearOnShrink = enabled;
    this._mark_modified("terminal", "clearOnShrink");
    this._save();
  }

  getShowTerminalProgress() {
    const terminal = this.settings.terminal;
    return terminal === undefined || terminal.showTerminalProgress === undefined
      ? false
      : terminal.showTerminalProgress;
  }

  setShowTerminalProgress(enabled) {
    if (!this.globalSettings.terminal) this.globalSettings.terminal = {};
    this.globalSettings.terminal.showTerminalProgress = enabled;
    this._mark_modified("terminal", "showTerminalProgress");
    this._save();
  }

  getTuiMode() {
    return this.settings.tuiMode === "fullscreen" ? "fullscreen" : "regular";
  }

  setTuiMode(mode) {
    this.globalSettings.tuiMode = mode;
    this._mark_modified("tuiMode");
    this._save();
  }

  getFullscreenExitOutput() {
    return this.settings.fullscreenExitOutput === "resume-hint" ? "resume-hint" : "transcript";
  }

  setFullscreenExitOutput(output) {
    this.globalSettings.fullscreenExitOutput = output;
    this._mark_modified("fullscreenExitOutput");
    this._save();
  }

  getFullscreenScrollbar() {
    const mode = this.settings.fullscreenScrollbar;
    return mode === "always" || mode === "hidden" ? mode : "auto";
  }

  setFullscreenScrollbar(mode) {
    this.globalSettings.fullscreenScrollbar = mode;
    this._mark_modified("fullscreenScrollbar");
    this._save();
  }

  getFullscreenCopyOnSelect() {
    const value = this.settings.fullscreenCopyOnSelect;
    return value === undefined ? true : value;
  }

  setFullscreenCopyOnSelect(enabled) {
    this.globalSettings.fullscreenCopyOnSelect = enabled;
    this._mark_modified("fullscreenCopyOnSelect");
    this._save();
  }

  getImageAutoResize() {
    const images = this.settings.images;
    return images === undefined || images.autoResize === undefined ? true : images.autoResize;
  }

  setImageAutoResize(enabled) {
    if (!this.globalSettings.images) this.globalSettings.images = {};
    this.globalSettings.images.autoResize = enabled;
    this._mark_modified("images", "autoResize");
    this._save();
  }

  getBlockImages() {
    const images = this.settings.images;
    return images === undefined || images.blockImages === undefined ? false : images.blockImages;
  }

  setBlockImages(blocked) {
    if (!this.globalSettings.images) this.globalSettings.images = {};
    this.globalSettings.images.blockImages = blocked;
    this._mark_modified("images", "blockImages");
    this._save();
  }

  getEnabledModels() {
    return this.settings.enabledModels;
  }

  getDefaultTools() {
    const tools = this.settings.defaultTools;
    return tools ? [...tools] : undefined;
  }

  setEnabledModels(patterns) {
    this.globalSettings.enabledModels = patterns;
    this._mark_modified("enabledModels");
    this._save();
  }

  getDoubleEscapeAction() {
    const action = this.settings.doubleEscapeAction;
    return action === undefined ? "tree" : action;
  }

  setDoubleEscapeAction(action) {
    this.globalSettings.doubleEscapeAction = action;
    this._mark_modified("doubleEscapeAction");
    this._save();
  }

  getTreeFilterMode() {
    const mode = this.settings.treeFilterMode;
    const valid = ["default", "no-tools", "user-only", "labeled-only", "all"];
    return mode !== undefined && valid.includes(mode) ? mode : "default";
  }

  setTreeFilterMode(mode) {
    this.globalSettings.treeFilterMode = mode;
    this._mark_modified("treeFilterMode");
    this._save();
  }

  getShowHardwareCursor() {
    const value = this.settings.showHardwareCursor;
    if (value !== undefined) return value;
    return (globalThis.process.env || {}).PI_HARDWARE_CURSOR === "1";
  }

  setShowHardwareCursor(enabled) {
    this.globalSettings.showHardwareCursor = enabled;
    this._mark_modified("showHardwareCursor");
    this._save();
  }

  getEditorPaddingX() {
    const value = this.settings.editorPaddingX;
    return value === undefined ? 0 : value;
  }

  setEditorPaddingX(padding) {
    this.globalSettings.editorPaddingX = Math.max(0, Math.min(3, Math.floor(padding)));
    this._mark_modified("editorPaddingX");
    this._save();
  }

  getOutputPad() {
    return this.settings.outputPad === 0 ? 0 : 1;
  }

  setOutputPad(padding) {
    this.globalSettings.outputPad = padding;
    this._mark_modified("outputPad");
    this._save();
  }

  getAutocompleteMaxVisible() {
    const value = this.settings.autocompleteMaxVisible;
    return value === undefined ? 5 : value;
  }

  setAutocompleteMaxVisible(maxVisible) {
    this.globalSettings.autocompleteMaxVisible = Math.max(3, Math.min(20, Math.floor(maxVisible)));
    this._mark_modified("autocompleteMaxVisible");
    this._save();
  }

  getCodeBlockIndent() {
    const markdown = this.settings.markdown;
    return markdown === undefined || markdown.codeBlockIndent === undefined
      ? "  "
      : markdown.codeBlockIndent;
  }

  getMermaidRenderingMode() {
    const markdown = this.settings.markdown;
    const mode = markdown === undefined ? undefined : markdown.mermaid;
    return mode === "off" || mode === "final" ? mode : "streaming";
  }

  setMermaidRenderingMode(mode) {
    if (!this.globalSettings.markdown) this.globalSettings.markdown = {};
    this.globalSettings.markdown.mermaid = mode;
    this._mark_modified("markdown", "mermaid");
    this._save();
  }

  getWarnings() {
    return { ...(this.settings.warnings || {}) };
  }

  setWarnings(warnings) {
    this.globalSettings.warnings = { ...warnings };
    this._mark_modified("warnings");
    this._save();
  }
}

// ---------------------------------------------------------------------------
// The resource stack: `DefaultPackageManager` and `DefaultResourceLoader`.
//
// These are the two objects an extension builds when it wants a *nested*
// session with its own resource set — `@quintinshaw/pi-dynamic-workflows`
// constructs one of each per workflow child. Both are ports of
// `packages/coding-agent/src/core/{package-manager,resource-loader}.ts`, and
// both are bounded on purpose:
//
//   * the package manager resolves and lists packages read-only. It does not
//     install, remove or update: that shells out to npm/git, which is the
//     host's job, not an in-process extension's. A configured package that is
//     not on disk is a named gap rather than a silent omission, because
//     omitting it would under-report the extension set.
//
//   * the resource loader discovers AGENTS files, the system prompt and the
//     append-system-prompt sources, and hands back an *empty* extension set
//     when there is nothing to load — the `noExtensions: true` case the
//     workflow child uses. A non-empty extension set is a named gap: the host
//     loads extensions in Rust, and an extension cannot load a nested
//     extension from inside the engine.
//
// Two families are deliberately *not* ported, each named as a gap where it
// would matter:
//
//   * glob and override patterns (`*`, `?`, `!`, `+`, `-`). A pattern changes
//     which resources are enabled; honouring one wrongly is worse than
//     refusing it, and the `ignore`/`minimatch` matchers upstream uses are not
//     in this engine.
//   * the front-matter parsers `loadSkills` / `loadPromptTemplates` /
//     `loadThemes`. They have no consumer here: the host discovers resources in
//     Rust and hands the session its prompt, so an empty skill/prompt/theme set
//     is the honest answer whenever there are no paths to parse.
const __pi_sdk_resource_types = ["extensions", "skills", "prompts", "themes"];

const __pi_sdk_resource_file_patterns = {
  extensions: /\.(ts|js)$/,
  skills: /\.md$/,
  prompts: /\.md$/,
  themes: /\.json$/,
};

// `isLocalPath` (`src/utils/paths.ts:50`) — a source is local unless it names a
// registry, a git host or a URL scheme. `file:` is deliberately local.
function __pi_sdk_is_local_path(value) {
  const trimmed = String(value).trim();
  for (const prefix of ["npm:", "git:", "github:", "http:", "https:", "ssh:"]) {
    if (trimmed.indexOf(prefix) === 0) return false;
  }
  return true;
}

// `isPattern` / `isOverridePattern` / `hasGlobPattern` (`package-manager.ts:275`).
function __pi_sdk_is_override_pattern(entry) {
  const value = String(entry);
  return value.indexOf("!") === 0 || value.indexOf("+") === 0 || value.indexOf("-") === 0;
}

function __pi_sdk_has_glob_pattern(entry) {
  const value = String(entry);
  return value.indexOf("*") !== -1 || value.indexOf("?") !== -1;
}

function __pi_sdk_is_pattern(entry) {
  return __pi_sdk_is_override_pattern(entry) || __pi_sdk_has_glob_pattern(entry);
}

// `resourcePrecedenceRank` (`package-manager.ts:188`) — project-local first,
// then user-local, then package-provided; a `local` source beats `auto`.
function __pi_sdk_resource_precedence_rank(metadata) {
  if (metadata.origin === "package") return 4;
  const scopeBase = metadata.scope === "project" ? 0 : 2;
  return scopeBase + (metadata.source === "local" ? 0 : 1);
}

// `resolveExtensionEntries` (`package-manager.ts`) — a directory that is itself
// an extension package resolves through `main`/`module`, then `index.*`.
function __pi_sdk_resolve_extension_entries(dir) {
  const fs = __pi_virtual("node:fs");
  const path = __pi_virtual("node:path");
  if (!fs.existsSync(dir)) return null;
  const packageJsonPath = path.join(dir, "package.json");
  if (fs.existsSync(packageJsonPath)) {
    try {
      const pkg = JSON.parse(String(fs.readFileSync(packageJsonPath, "utf8")));
      const entries = [];
      for (const key of ["main", "module"]) {
        const value = pkg[key];
        if (typeof value === "string" && value.length > 0) {
          const resolved = path.resolve(dir, value);
          if (fs.existsSync(resolved)) entries.push(resolved);
        }
      }
      if (entries.length > 0) return entries;
    } catch {
      // A malformed package.json falls through to the index probe, as upstream.
    }
  }
  for (const candidate of ["index.ts", "index.js"]) {
    const resolved = path.join(dir, candidate);
    if (fs.existsSync(resolved)) return [resolved];
  }
  return null;
}

// `collectFiles` (`package-manager.ts:312`). The `ignore`-package matcher
// upstream layers on top is not ported — it reads `.gitignore` files through a
// dependency this engine does not carry — so a dot-named or `node_modules`
// entry is skipped by name and a `.gitignore` rule is not honoured. That is a
// narrower net, never a wider one.
function __pi_sdk_collect_files(dir, filePattern, rootDir) {
  const fs = __pi_virtual("node:fs");
  const path = __pi_virtual("node:path");
  const files = [];
  if (!fs.existsSync(dir)) return files;
  const root = rootDir === undefined ? dir : rootDir;
  let entries;
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return files;
  }
  for (const entry of entries) {
    const name = String(entry.name);
    if (name.indexOf(".") === 0 || name === "node_modules") continue;
    const fullPath = path.join(dir, name);
    let isDir = entry.isDirectory();
    let isFile = entry.isFile();
    if (entry.isSymbolicLink()) {
      try {
        const stats = fs.statSync(fullPath);
        isDir = stats.isDirectory();
        isFile = stats.isFile();
      } catch {
        continue;
      }
    }
    void root;
    if (isDir) {
      for (const nested of __pi_sdk_collect_files(fullPath, filePattern, root)) files.push(nested);
    } else if (isFile && filePattern.test(name)) {
      files.push(fullPath);
    }
  }
  return files;
}

// `collectAutoExtensionEntries` (`package-manager.ts:587`) — the directory's own
// package/index first, otherwise top-level `.ts`/`.js` files plus any subdir
// that is itself a package.
function __pi_sdk_collect_auto_extension_entries(dir) {
  const fs = __pi_virtual("node:fs");
  const path = __pi_virtual("node:path");
  const entries = [];
  if (!fs.existsSync(dir)) return entries;
  const rootEntries = __pi_sdk_resolve_extension_entries(dir);
  if (rootEntries) return rootEntries;
  let dirEntries;
  try {
    dirEntries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return entries;
  }
  for (const entry of dirEntries) {
    const name = String(entry.name);
    if (name.indexOf(".") === 0 || name === "node_modules") continue;
    const fullPath = path.join(dir, name);
    let isDir = entry.isDirectory();
    let isFile = entry.isFile();
    if (entry.isSymbolicLink()) {
      try {
        const stats = fs.statSync(fullPath);
        isDir = stats.isDirectory();
        isFile = stats.isFile();
      } catch {
        continue;
      }
    }
    if (isFile && (name.endsWith(".ts") || name.endsWith(".js"))) {
      entries.push(fullPath);
    } else if (isDir) {
      const resolved = __pi_sdk_resolve_extension_entries(fullPath);
      if (resolved) for (const one of resolved) entries.push(one);
    }
  }
  return entries;
}

// `collectSkillEntries` (`package-manager.ts:365`) — a skills directory yields
// each immediate child that holds a `SKILL.md`.
function __pi_sdk_collect_skill_entries(dir) {
  const fs = __pi_virtual("node:fs");
  const path = __pi_virtual("node:path");
  const entries = [];
  if (!fs.existsSync(dir)) return entries;
  let dirEntries;
  try {
    dirEntries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return entries;
  }
  for (const entry of dirEntries) {
    const name = String(entry.name);
    if (name.indexOf(".") === 0 || name === "node_modules") continue;
    const fullPath = path.join(dir, name);
    let isDir = entry.isDirectory();
    if (entry.isSymbolicLink()) {
      try {
        isDir = fs.statSync(fullPath).isDirectory();
      } catch {
        continue;
      }
    }
    if (!isDir) continue;
    const skillFile = path.join(fullPath, "SKILL.md");
    if (fs.existsSync(skillFile)) entries.push(skillFile);
  }
  return entries;
}

// `collectResourceFiles` (`package-manager.ts:645`) — extensions and skills use
// their own discovery; prompts and themes are a plain recursive collect.
function __pi_sdk_collect_resource_files(dir, resourceType) {
  if (resourceType === "extensions") return __pi_sdk_collect_auto_extension_entries(dir);
  if (resourceType === "skills") return __pi_sdk_collect_skill_entries(dir);
  return __pi_sdk_collect_files(dir, __pi_sdk_resource_file_patterns[resourceType]);
}

// `readPiManifest` (`core/pi-manifest.ts:17`) — the `pi` field of a
// `package.json`, keeping only the resource arrays that are all strings.
function __pi_sdk_read_pi_manifest(packageJsonPath) {
  const fs = __pi_virtual("node:fs");
  if (!fs.existsSync(packageJsonPath)) return null;
  let pkg;
  try {
    pkg = JSON.parse(String(fs.readFileSync(packageJsonPath, "utf8")));
  } catch {
    return null;
  }
  const pi = pkg === null || typeof pkg !== "object" ? undefined : pkg.pi;
  if (pi === null || typeof pi !== "object") return null;
  const out = {};
  let any = false;
  for (const field of __pi_sdk_resource_types) {
    const value = pi[field];
    if (Array.isArray(value) && value.every((one) => typeof one === "string")) {
      out[field] = value;
      any = true;
    }
  }
  return any ? out : null;
}

// `loadContextFileFromDir` (`resource-loader.ts:71`) — the first present of the
// five AGENTS/CLAUDE spellings, with the BOM that a Windows editor leaves.
// `__pi_sdk_strip_bom` is shared with the front-matter helper above.
const __pi_sdk_context_file_names = [
  "AGENTS.override.md",
  "AGENTS.md",
  "AGENTS.MD",
  "CLAUDE.md",
  "CLAUDE.MD",
];

function __pi_sdk_load_context_file_from_dir(dir) {
  const fs = __pi_virtual("node:fs");
  const path = __pi_virtual("node:path");
  for (const filename of __pi_sdk_context_file_names) {
    const filePath = path.join(dir, filename);
    if (!fs.existsSync(filePath)) continue;
    try {
      if (!fs.statSync(filePath).isFile()) continue;
      return { path: filePath, content: __pi_sdk_strip_bom(String(fs.readFileSync(filePath, "utf8"))) };
    } catch {
      // An unreadable candidate is skipped, not fatal.
    }
  }
  return null;
}

// `loadProjectContextFiles` (`resource-loader.ts:119`) — the agent-dir context
// first, then the cwd's ancestors root-last. The git-worktree "shadowed context
// file" special case is not ported: it needs `git` plumbing this host does not
// expose to the engine, and a linked worktree simply loads both copies.
function __pi_sdk_load_project_context_files(cwd, agentDir) {
  const path = __pi_virtual("node:path");
  const resolvedCwd = __pi_sdk_session_resolve_path(cwd);
  const resolvedAgentDir = __pi_sdk_session_resolve_path(agentDir);
  const contextFiles = [];
  const seenPaths = new Set();
  const globalContext = __pi_sdk_load_context_file_from_dir(resolvedAgentDir);
  if (globalContext) {
    contextFiles.push(globalContext);
    seenPaths.add(globalContext.path);
  }
  const ancestorContextFiles = [];
  let currentDir = resolvedCwd;
  for (;;) {
    const contextFile = __pi_sdk_load_context_file_from_dir(currentDir);
    if (contextFile && !seenPaths.has(contextFile.path)) {
      ancestorContextFiles.unshift(contextFile);
      seenPaths.add(contextFile.path);
    }
    const parentDir = path.dirname(currentDir);
    if (parentDir === currentDir) break;
    currentDir = parentDir;
  }
  for (const one of ancestorContextFiles) contextFiles.push(one);
  return contextFiles;
}

// `resolvePromptInput` (`resource-loader.ts:54`) — a source path is read; a
// literal string is used as written. A read failure returns the input itself.
function __pi_sdk_resolve_prompt_input(input, description) {
  if (input === undefined || input === null) return undefined;
  const fs = __pi_virtual("node:fs");
  if (fs.existsSync(input)) {
    try {
      return __pi_sdk_strip_bom(String(fs.readFileSync(input, "utf8")));
    } catch (error) {
      globalThis.console.error(
        "Warning: Could not read " + description + " file " + input + ": " + String(error),
      );
      return input;
    }
  }
  return input;
}

// `createExtensionRuntime` (`extensions/loader.ts:177`). Action methods throw
// until a session binds a real runtime over them; the pieces an extension may
// touch during *load* — `refreshTools`, `flagValues`, the provider queues and
// the event-bus subscription tracker — are live from the start.
function createExtensionRuntime() {
  const notInitialized = () => {
    throw new Error(
      "Extension runtime not initialized. Action methods cannot be called during extension loading.",
    );
  };
  const state = { staleMessage: undefined };
  const eventBusUnsubscribers = new Set();
  const assertActive = () => {
    if (state.staleMessage) throw new Error(state.staleMessage);
  };
  const runtime = {
    sendMessage: notInitialized,
    sendUserMessage: notInitialized,
    appendEntry: notInitialized,
    setSessionName: notInitialized,
    getSessionName: notInitialized,
    setLabel: notInitialized,
    getActiveTools: notInitialized,
    getAllTools: notInitialized,
    setActiveTools: notInitialized,
    refreshTools: () => {},
    getCommands: notInitialized,
    setModel: () => Promise.reject(new Error("Extension runtime not initialized")),
    getThinkingLevel: notInitialized,
    setThinkingLevel: notInitialized,
    flagValues: new Map(),
    pendingProviderRegistrations: [],
    pendingNativeProviderRegistrations: [],
    assertActive,
    invalidate: (message) => {
      if (state.staleMessage) return;
      state.staleMessage =
        message === undefined
          ? "This extension ctx is stale after session replacement or reload. Do not use a captured pi or command ctx after ctx.newSession(), ctx.fork(), ctx.switchSession(), or ctx.reload(). For newSession, fork, and switchSession, move post-replacement work into withSession and use the ctx passed to withSession. For reload, do not use the old ctx after await ctx.reload()."
          : message;
      for (const unsubscribe of eventBusUnsubscribers) unsubscribe();
      eventBusUnsubscribers.clear();
    },
    trackEventBusSubscription: (unsubscribe) => {
      let active = true;
      const trackedUnsubscribe = () => {
        if (!active) return;
        active = false;
        eventBusUnsubscribers.delete(trackedUnsubscribe);
        unsubscribe();
      };
      eventBusUnsubscribers.add(trackedUnsubscribe);
      return trackedUnsubscribe;
    },
    registerProvider: (name, config, extensionPath) => {
      runtime.pendingProviderRegistrations.push({
        name,
        config,
        extensionPath: extensionPath === undefined ? "<unknown>" : extensionPath,
      });
    },
    registerNativeProvider: (provider, extensionPath) => {
      runtime.pendingNativeProviderRegistrations.push({
        provider,
        extensionPath: extensionPath === undefined ? "<unknown>" : extensionPath,
      });
    },
    unregisterProvider: (name) => {
      runtime.pendingProviderRegistrations = runtime.pendingProviderRegistrations.filter(
        (registration) => registration.name !== name,
      );
      runtime.pendingNativeProviderRegistrations = runtime.pendingNativeProviderRegistrations.filter(
        (registration) => registration.provider.id !== name,
      );
    },
  };
  return runtime;
}

const __pi_sdk_npm_resource_gap = "npm/git package installation";

class DefaultPackageManager {
  constructor(options) {
    const opts = options === undefined ? {} : options;
    this.cwd = __pi_sdk_session_resolve_path(
      opts.cwd === undefined ? globalThis.process.cwd() : opts.cwd,
    );
    this.agentDir = __pi_sdk_session_resolve_path(
      opts.agentDir === undefined ? __pi_sdk_get_agent_dir() : opts.agentDir,
    );
    this.settingsManager = opts.settingsManager;
  }

  // `parseSource` (`package-manager.ts:1446`). The semver range an npm spec
  // carries is not computed — nothing here compares versions, because nothing
  // here installs.
  parseSource(source) {
    const value = String(source).trim();
    if (value.indexOf("npm:") === 0) {
      const spec = value.slice("npm:".length).trim();
      const at = spec.lastIndexOf("@");
      const hasVersion = at > 0;
      return {
        type: "npm",
        spec,
        name: hasVersion ? spec.slice(0, at) : spec,
        version: hasVersion ? spec.slice(at + 1) : undefined,
      };
    }
    if (__pi_sdk_is_local_path(value)) return { type: "local", path: value };
    return { type: "git", url: value };
  }

  // `getManagedNpmInstallPath` (`package-manager.ts:2064`). The temporary scope
  // lands under the agent dir's extension temp folder, as upstream; the hash a
  // git temp install uses is not reproducible without a source hash, so a
  // temporary *git* source is a gap (see `getGitInstallPath`).
  getManagedNpmInstallPath(name, scope) {
    const path = __pi_virtual("node:path");
    if (scope === "temporary") {
      return path.join(this.agentDir, "tmp", "extensions", "npm", "node_modules", name);
    }
    if (scope === "project") {
      return path.join(this.cwd, __pi_sdk_config_dir_name, "npm", "node_modules", name);
    }
    return path.join(this.agentDir, "npm", "node_modules", name);
  }

  // `getGitInstallPath` (`package-manager.ts:2094`) — `<root>/<host>/<path>`.
  getGitInstallPath(source, scope) {
    const path = __pi_virtual("node:path");
    if (scope === "temporary") {
      throw __pi_sdk_gap_error(
        "@earendil-works/pi-coding-agent",
        "DefaultPackageManager",
        "a temporary git install needs a content hash of the checkout, which is not computed here",
      );
    }
    const root =
      scope === "project"
        ? path.join(this.cwd, __pi_sdk_config_dir_name, "git")
        : path.join(this.agentDir, "git");
    const url = String(source.url);
    const withoutScheme = url.replace(/^[a-z+]+:\/\//, "").replace(/^git@/, "");
    const segments = withoutScheme.split("/").filter((segment) => segment.length > 0);
    const host = segments.length > 0 ? segments[0] : "unknown";
    const rest = segments.slice(1).join("/").replace(/\.git$/, "");
    return path.join(root, host, rest);
  }

  // `getInstalledPath` (`package-manager.ts:873`) — the on-disk path of a
  // configured source, or `undefined` when it is not installed.
  getInstalledPath(source, scope) {
    const fs = __pi_virtual("node:fs");
    const parsed = this.parseSource(source);
    if (parsed.type === "local") {
      const resolved = __pi_sdk_session_resolve_path(parsed.path, this.cwd);
      return fs.existsSync(resolved) ? resolved : undefined;
    }
    const candidate =
      parsed.type === "npm"
        ? this.getManagedNpmInstallPath(parsed.name, scope)
        : this.getGitInstallPath(parsed, scope);
    return fs.existsSync(candidate) ? candidate : undefined;
  }

  // `listConfiguredPackages` (`package-manager.ts:977`).
  listConfiguredPackages() {
    if (!this.settingsManager) {
      throw __pi_sdk_gap_error(
        "@earendil-works/pi-coding-agent",
        "DefaultPackageManager",
        "no SettingsManager was supplied, so the configured package list is unknown",
      );
    }
    const configured = [];
    const globalSettings = this.settingsManager.getGlobalSettings();
    const projectSettings = this.settingsManager.getProjectSettings();
    for (const pkg of globalSettings.packages === undefined ? [] : globalSettings.packages) {
      const source = typeof pkg === "string" ? pkg : pkg.source;
      configured.push({
        source,
        scope: "user",
        filtered: typeof pkg === "object",
        installedPath: this.getInstalledPath(source, "user"),
      });
    }
    for (const pkg of projectSettings.packages === undefined ? [] : projectSettings.packages) {
      const source = typeof pkg === "string" ? pkg : pkg.source;
      configured.push({
        source,
        scope: "project",
        filtered: typeof pkg === "object",
        installedPath: this.getInstalledPath(source, "project"),
      });
    }
    return configured;
  }

  // `resolve` (`package-manager.ts:912`) — the configured packages of both
  // scopes, then the auto-discovered resources.
  async resolve() {
    const sources = [];
    for (const entry of this.listConfiguredPackages()) {
      sources.push({ pkg: entry.source, scope: entry.scope, filter: entry.filtered });
    }
    const accumulator = this._create_accumulator();
    this._resolve_package_sources(sources, accumulator);
    this._add_auto_discovered_resources(accumulator);
    return this._to_resolved_paths(accumulator);
  }

  // `resolveExtensionSources` (`package-manager.ts:966`).
  async resolveExtensionSources(sources, options) {
    const opts = options === undefined ? {} : options;
    const scope = opts.temporary ? "temporary" : opts.local ? "project" : "user";
    const accumulator = this._create_accumulator();
    this._resolve_package_sources(
      sources.map((source) => ({ pkg: source, scope, filter: false })),
      accumulator,
    );
    return this._to_resolved_paths(accumulator);
  }

  _create_accumulator() {
    return {
      extensions: new Map(),
      skills: new Map(),
      prompts: new Map(),
      themes: new Map(),
    };
  }

  _target_map(accumulator, resourceType) {
    return accumulator[resourceType];
  }

  // `addResource` (`package-manager.ts:2577`) — first write wins, so the
  // highest-precedence source registered first is the one that survives.
  _add_resource(target, resourcePath, metadata, enabled) {
    if (!resourcePath) return;
    if (!target.has(resourcePath)) target.set(resourcePath, { metadata, enabled });
  }

  _resolve_package_sources(sources, accumulator) {
    for (const { pkg, scope, filter } of sources) {
      const source = String(pkg);
      if (__pi_sdk_is_pattern(source)) {
        throw __pi_sdk_gap_error(
          "@earendil-works/pi-coding-agent",
          "DefaultPackageManager",
          "package filter pattern " + JSON.stringify(source) + " needs a glob matcher this engine does not carry",
        );
      }
      if (filter) {
        throw __pi_sdk_gap_error(
          "@earendil-works/pi-coding-agent",
          "DefaultPackageManager",
          "a filtered package source (object form) needs the per-type filter patterns, which are not ported",
        );
      }
      const parsed = this.parseSource(source);
      const installedPath = this.getInstalledPath(source, scope);
      if (installedPath === undefined) {
        throw __pi_sdk_gap_error(
          "@earendil-works/pi-coding-agent",
          "DefaultPackageManager",
          __pi_sdk_npm_resource_gap + ": configured package " + JSON.stringify(source) + " is not installed, and installing it is the host's job",
        );
      }
      const baseDir =
        parsed.type === "local"
          ? this.cwd
          : scope === "project"
            ? __pi_virtual("node:path").join(this.cwd, __pi_sdk_config_dir_name)
            : this.agentDir;
      const metadata = { source, scope, origin: "package", baseDir };
      this._collect_package_resources(installedPath, accumulator, metadata);
    }
  }

  // `collectPackageResources` (`package-manager.ts:2153`), the unfiltered path:
  // a `pi` manifest names the entries, otherwise the conventional directories.
  _collect_package_resources(packageRoot, accumulator, metadata) {
    const fs = __pi_virtual("node:fs");
    const path = __pi_virtual("node:path");
    const manifest = __pi_sdk_read_pi_manifest(path.join(packageRoot, "package.json"));
    if (manifest) {
      for (const resourceType of __pi_sdk_resource_types) {
        const entries = manifest[resourceType];
        if (entries === undefined) continue;
        this._add_manifest_entries(
          entries,
          packageRoot,
          resourceType,
          this._target_map(accumulator, resourceType),
          metadata,
        );
      }
      return;
    }
    for (const resourceType of __pi_sdk_resource_types) {
      const dir = path.join(packageRoot, resourceType);
      if (!fs.existsSync(dir)) continue;
      for (const file of __pi_sdk_collect_resource_files(dir, resourceType)) {
        this._add_resource(this._target_map(accumulator, resourceType), file, metadata, true);
      }
    }
  }

  // `addManifestEntries` (`package-manager.ts:2297`).
  _add_manifest_entries(entries, root, resourceType, target, metadata) {
    const path = __pi_virtual("node:path");
    const patternEntries = entries.filter(__pi_sdk_is_override_pattern);
    if (patternEntries.length > 0) {
      throw __pi_sdk_gap_error(
        "@earendil-works/pi-coding-agent",
        "DefaultPackageManager",
        "a `pi` manifest override pattern " + JSON.stringify(patternEntries[0]) + " is not honoured; it needs a glob matcher this engine does not carry",
      );
    }
    const resolved = [];
    for (const entry of entries) {
      if (__pi_sdk_has_glob_pattern(entry)) {
        throw __pi_sdk_gap_error(
          "@earendil-works/pi-coding-agent",
          "DefaultPackageManager",
          "a `pi` manifest glob entry " + JSON.stringify(entry) + " is not expanded; it needs a glob matcher this engine does not carry",
        );
      }
      resolved.push(path.resolve(root, entry));
    }
    for (const entry of resolved) {
      const stats = __pi_virtual("node:fs").existsSync(entry) ? __pi_virtual("node:fs").statSync(entry) : undefined;
      if (stats && stats.isDirectory()) {
        for (const file of __pi_sdk_collect_resource_files(entry, resourceType)) {
          this._add_resource(target, file, metadata, true);
        }
      } else if (stats && stats.isFile()) {
        this._add_resource(target, entry, metadata, true);
      }
    }
  }

  // `addAutoDiscoveredResources` (`package-manager.ts:2352`), without the
  // override patterns and the ancestor `.agents/skills` walk: the four `.pi`
  // directories of each scope, plus the user-scope `.agents/skills`.
  _add_auto_discovered_resources(accumulator) {
    const fs = __pi_virtual("node:fs");
    const path = __pi_virtual("node:path");
    const os = __pi_virtual("node:os");
    const projectTrusted = this.settingsManager ? this.settingsManager.isProjectTrusted() : true;
    const scopes = [
      {
        metadata: { source: "auto", scope: "user", origin: "top-level", baseDir: this.agentDir },
        baseDir: this.agentDir,
        trusted: true,
      },
      {
        metadata: {
          source: "auto",
          scope: "project",
          origin: "top-level",
          baseDir: path.join(this.cwd, __pi_sdk_config_dir_name),
        },
        baseDir: path.join(this.cwd, __pi_sdk_config_dir_name),
        trusted: projectTrusted,
      },
    ];
    for (const { metadata, baseDir, trusted } of scopes) {
      if (!trusted) continue;
      for (const resourceType of __pi_sdk_resource_types) {
        const dir = path.join(baseDir, resourceType);
        if (!fs.existsSync(dir)) continue;
        for (const file of __pi_sdk_collect_resource_files(dir, resourceType)) {
          this._add_resource(this._target_map(accumulator, resourceType), file, metadata, true);
        }
      }
    }
    const agentsSkillsDir = path.join(os.homedir(), ".agents", "skills");
    if (fs.existsSync(agentsSkillsDir)) {
      const metadata = {
        source: "auto",
        scope: "user",
        origin: "top-level",
        baseDir: path.dirname(agentsSkillsDir),
      };
      for (const file of __pi_sdk_collect_skill_entries(agentsSkillsDir)) {
        this._add_resource(accumulator.skills, file, metadata, true);
      }
    }
  }

  // `toResolvedPaths` (`package-manager.ts:2537`).
  _to_resolved_paths(accumulator) {
    const mapToResolved = (entries) => {
      const resolved = [];
      for (const [resourcePath, entry] of entries) {
        resolved.push({ path: resourcePath, enabled: entry.enabled, metadata: entry.metadata });
      }
      resolved.sort(
        (a, b) => __pi_sdk_resource_precedence_rank(a.metadata) - __pi_sdk_resource_precedence_rank(b.metadata),
      );
      const seen = new Set();
      const out = [];
      for (const entry of resolved) {
        // `canonicalizePath` upstream is a `realpath`; a path that cannot be
        // canonicalized (it does not exist yet) dedupes by its own spelling.
        let canonical = entry.path;
        try {
          canonical = __pi_virtual("node:fs").realpathSync(entry.path);
        } catch {
          canonical = entry.path;
        }
        if (seen.has(canonical)) continue;
        seen.add(canonical);
        out.push(entry);
      }
      return out;
    };
    return {
      extensions: mapToResolved(accumulator.extensions),
      skills: mapToResolved(accumulator.skills),
      prompts: mapToResolved(accumulator.prompts),
      themes: mapToResolved(accumulator.themes),
    };
  }

  // The mutators shell out to npm/git or rewrite settings; both are the host's
  // job, so each is a named gap rather than a silent no-op.
  _mutation_gap(name) {
    throw __pi_sdk_gap_error(
      "@earendil-works/pi-coding-agent",
      "DefaultPackageManager",
      name + " shells out to npm/git and rewrites settings.json, which the extension host owns; use the host's package command instead",
    );
  }

  install() {
    this._mutation_gap("install");
  }
  installAndPersist() {
    this._mutation_gap("installAndPersist");
  }
  remove() {
    this._mutation_gap("remove");
  }
  removeAndPersist() {
    this._mutation_gap("removeAndPersist");
  }
  update() {
    this._mutation_gap("update");
  }
  addSourceToSettings() {
    this._mutation_gap("addSourceToSettings");
  }
  removeSourceFromSettings() {
    this._mutation_gap("removeSourceFromSettings");
  }
}

// `DefaultResourceLoader` (`resource-loader.ts:198`). The `ResourceLoader`
// interface an extension embeds behind, ported for the paths an embedded
// workflow child takes: `reload()` with `noExtensions` and no additional paths
// yields the empty extension set, and the AGENTS files and system prompt are
// discovered for real.
class DefaultResourceLoader {
  constructor(options) {
    const opts = options === undefined ? {} : options;
    this.cwd = __pi_sdk_session_resolve_path(opts.cwd === undefined ? globalThis.process.cwd() : opts.cwd);
    this.agentDir = __pi_sdk_session_resolve_path(
      opts.agentDir === undefined ? __pi_sdk_get_agent_dir() : opts.agentDir,
    );
    this.settingsManager =
      opts.settingsManager === undefined
        ? SettingsManager.create(this.cwd, this.agentDir)
        : opts.settingsManager;
    this.eventBus = opts.eventBus === undefined ? null : opts.eventBus;
    this.packageManager = new DefaultPackageManager({
      cwd: this.cwd,
      agentDir: this.agentDir,
      settingsManager: this.settingsManager,
    });
    this.additionalExtensionPaths = opts.additionalExtensionPaths === undefined ? [] : opts.additionalExtensionPaths;
    this.additionalSkillPaths = opts.additionalSkillPaths === undefined ? [] : opts.additionalSkillPaths;
    this.additionalPromptTemplatePaths =
      opts.additionalPromptTemplatePaths === undefined ? [] : opts.additionalPromptTemplatePaths;
    this.additionalThemePaths = opts.additionalThemePaths === undefined ? [] : opts.additionalThemePaths;
    this.extensionFactories = opts.extensionFactories === undefined ? [] : opts.extensionFactories;
    this.noExtensions = opts.noExtensions === undefined ? false : opts.noExtensions;
    this.noSkills = opts.noSkills === undefined ? false : opts.noSkills;
    this.noPromptTemplates = opts.noPromptTemplates === undefined ? false : opts.noPromptTemplates;
    this.noThemes = opts.noThemes === undefined ? false : opts.noThemes;
    this.noContextFiles = opts.noContextFiles === undefined ? false : opts.noContextFiles;
    this.systemPromptSource = opts.systemPrompt;
    this.appendSystemPromptSource = opts.appendSystemPrompt;
    this.extensionsOverride = opts.extensionsOverride;
    this.skillsOverride = opts.skillsOverride;
    this.promptsOverride = opts.promptsOverride;
    this.themesOverride = opts.themesOverride;
    this.agentsFilesOverride = opts.agentsFilesOverride;
    this.systemPromptOverride = opts.systemPromptOverride;
    this.appendSystemPromptOverride = opts.appendSystemPromptOverride;

    this.extensionsResult = { extensions: [], errors: [], runtime: createExtensionRuntime() };
    this.skills = [];
    this.skillDiagnostics = [];
    this.prompts = [];
    this.promptDiagnostics = [];
    this.themes = [];
    this.themeDiagnostics = [];
    this.agentsFiles = [];
    this.systemPrompt = undefined;
    this.systemPromptSourcePath = undefined;
    this.appendSystemPrompt = [];
    this.appendSystemPromptSourcePaths = [];
    this.lastSkillPaths = [];
    this.lastPromptPaths = [];
    this.lastThemePaths = [];
    this.resourceMetadataByPath = new Map();
    this.loaded = false;
  }

  async reload() {
    await this.settingsManager.reload();

    const resolvedPaths = await this.packageManager.resolve();
    const cliExtensionPaths = await this.packageManager.resolveExtensionSources(this.additionalExtensionPaths, {
      temporary: true,
    });

    const metadataByPath = this.resourceMetadataByPath;

    const getEnabledResources = (resources) => {
      for (const resource of resources) {
        if (!metadataByPath.has(resource.path)) metadataByPath.set(resource.path, resource.metadata);
      }
      return resources.filter((resource) => resource.enabled);
    };
    const getEnabledPaths = (resources) => getEnabledResources(resources).map((resource) => resource.path);

    const enabledExtensions = getEnabledPaths(resolvedPaths.extensions);
    const cliEnabledExtensions = getEnabledPaths(cliExtensionPaths.extensions);
    const extensionPaths = this.noExtensions
      ? cliEnabledExtensions
      : this.mergePaths(cliEnabledExtensions, enabledExtensions);

    const extensionsResult = this.loadExtensionSet(extensionPaths);

    for (const additional of this.additionalExtensionPaths) {
      if (!__pi_sdk_is_local_path(additional)) continue;
      const resolved = this.resolveResourcePath(additional);
      if (!__pi_virtual("node:fs").existsSync(resolved)) {
        extensionsResult.errors.push({
          path: resolved,
          error: "Extension path does not exist: " + resolved,
        });
      }
    }

    this.extensionsResult = this.extensionsOverride ? this.extensionsOverride(extensionsResult) : extensionsResult;

    const cliEnabledSkills = getEnabledPaths(cliExtensionPaths.skills);
    const enabledSkills = getEnabledResources(resolvedPaths.skills).map((resource) =>
      this.mapSkillPath(resource, metadataByPath),
    );
    const skillPaths = this.noSkills
      ? this.mergePaths(cliEnabledSkills, this.additionalSkillPaths)
      : this.mergePaths([...cliEnabledSkills, ...enabledSkills], this.additionalSkillPaths);
    this.lastSkillPaths = skillPaths;
    this.updateSkillsFromPaths(skillPaths);

    const cliEnabledPrompts = getEnabledPaths(cliExtensionPaths.prompts);
    const enabledPrompts = getEnabledPaths(resolvedPaths.prompts);
    const promptPaths = this.noPromptTemplates
      ? this.mergePaths(cliEnabledPrompts, this.additionalPromptTemplatePaths)
      : this.mergePaths([...cliEnabledPrompts, ...enabledPrompts], this.additionalPromptTemplatePaths);
    this.lastPromptPaths = promptPaths;
    this.updatePromptsFromPaths(promptPaths);

    const cliEnabledThemes = getEnabledPaths(cliExtensionPaths.themes);
    const enabledThemes = getEnabledPaths(resolvedPaths.themes);
    const themePaths = this.noThemes
      ? this.mergePaths(cliEnabledThemes, this.additionalThemePaths)
      : this.mergePaths([...cliEnabledThemes, ...enabledThemes], this.additionalThemePaths);
    this.lastThemePaths = themePaths;
    this.updateThemesFromPaths(themePaths);

    const agentsFiles = {
      agentsFiles: this.noContextFiles
        ? []
        : __pi_sdk_load_project_context_files(this.cwd, this.agentDir),
    };
    const resolvedAgentsFiles = this.agentsFilesOverride ? this.agentsFilesOverride(agentsFiles) : agentsFiles;
    this.agentsFiles = resolvedAgentsFiles.agentsFiles;

    const systemPromptSource = this.systemPromptSource ?? this.discoverSystemPromptFile();
    const baseSystemPrompt = __pi_sdk_resolve_prompt_input(systemPromptSource, "system prompt");
    this.systemPrompt = this.systemPromptOverride
      ? this.systemPromptOverride(baseSystemPrompt)
      : baseSystemPrompt;
    this.systemPromptSourcePath =
      systemPromptSource && __pi_virtual("node:fs").existsSync(systemPromptSource)
        ? __pi_sdk_session_resolve_path(systemPromptSource)
        : undefined;

    let appendSources = this.appendSystemPromptSource;
    if (!appendSources) {
      const discovered = this.discoverAppendSystemPromptFile();
      appendSources = discovered ? [discovered] : [];
    }
    const baseAppend = appendSources
      .map((source) => __pi_sdk_resolve_prompt_input(source, "append system prompt"))
      .filter((value) => value !== undefined);
    this.appendSystemPrompt = this.appendSystemPromptOverride
      ? this.appendSystemPromptOverride(baseAppend)
      : baseAppend;
    this.appendSystemPromptSourcePaths = appendSources
      .filter((source) => __pi_virtual("node:fs").existsSync(source))
      .map((source) => __pi_sdk_session_resolve_path(source));
    this.loaded = true;
  }

  // The one place the host boundary shows. With nothing to load this is
  // upstream's `loadExtensionsCached([])`: an empty list, no errors, a
  // pre-bind runtime. With something to load it is a gap, because the host
  // resolves and evaluates extensions in Rust.
  loadExtensionSet(extensionPaths) {
    if (this.extensionFactories.length > 0) {
      throw __pi_sdk_gap_error(
        "@earendil-works/pi-coding-agent",
        "DefaultResourceLoader",
        "inline extension factories need the host's extension loader, which runs in Rust",
      );
    }
    if (extensionPaths.length === 0) {
      return { extensions: [], errors: [], runtime: createExtensionRuntime() };
    }
    throw __pi_sdk_gap_error(
      "@earendil-works/pi-coding-agent",
      "DefaultResourceLoader",
      "loading " +
        extensionPaths.length +
        " nested extension file(s) from inside an extension is not bridged; the host loads extensions in Rust and hands the session the result",
    );
  }

  mapSkillPath(resource, metadataByPath) {
    if (resource.metadata.source !== "auto" && resource.metadata.origin !== "package") return resource.path;
    const fs = __pi_virtual("node:fs");
    try {
      if (!fs.statSync(resource.path).isDirectory()) return resource.path;
    } catch {
      return resource.path;
    }
    const path = __pi_virtual("node:path");
    const skillFile = path.join(resource.path, "SKILL.md");
    if (fs.existsSync(skillFile)) {
      if (!metadataByPath.has(skillFile)) metadataByPath.set(skillFile, resource.metadata);
      return skillFile;
    }
    return resource.path;
  }

  // The skill/prompt/theme *parsers* are not ported (see the section header), so
  // a non-empty path list is a gap rather than a half-parsed object. An override
  // still applies, because an embedder that supplies its own data must see it.
  updateSkillsFromPaths(skillPaths) {
    let result;
    if (skillPaths.length === 0) {
      result = { skills: [], diagnostics: [] };
    } else {
      throw __pi_sdk_gap_error(
        "@earendil-works/pi-coding-agent",
        "DefaultResourceLoader",
        "skill discovery for " + skillPaths.length + " path(s) needs the SKILL.md front-matter parser, which is not ported",
      );
    }
    const resolved = this.skillsOverride ? this.skillsOverride(result) : result;
    this.skills = resolved.skills;
    this.skillDiagnostics = resolved.diagnostics;
  }

  updatePromptsFromPaths(promptPaths) {
    let result;
    if (promptPaths.length === 0) {
      result = { prompts: [], diagnostics: [] };
    } else {
      throw __pi_sdk_gap_error(
        "@earendil-works/pi-coding-agent",
        "DefaultResourceLoader",
        "prompt discovery for " + promptPaths.length + " path(s) needs the prompt-template parser, which is not ported",
      );
    }
    const resolved = this.promptsOverride ? this.promptsOverride(result) : result;
    this.prompts = resolved.prompts;
    this.promptDiagnostics = resolved.diagnostics;
  }

  updateThemesFromPaths(themePaths) {
    let result;
    if (themePaths.length === 0) {
      result = { themes: [], diagnostics: [] };
    } else {
      throw __pi_sdk_gap_error(
        "@earendil-works/pi-coding-agent",
        "DefaultResourceLoader",
        "theme discovery for " + themePaths.length + " path(s) needs the theme parser, which is not ported",
      );
    }
    const resolved = this.themesOverride ? this.themesOverride(result) : result;
    this.themes = resolved.themes;
    this.themeDiagnostics = resolved.diagnostics;
  }

  mergePaths(primary, additional) {
    const merged = [];
    const seen = new Set();
    for (const entry of [...primary, ...additional]) {
      const resolved = this.resolveResourcePath(entry);
      let canonical = resolved;
      try {
        canonical = __pi_virtual("node:fs").realpathSync(resolved);
      } catch {
        canonical = resolved;
      }
      if (seen.has(canonical)) continue;
      seen.add(canonical);
      merged.push(resolved);
    }
    return merged;
  }

  resolveResourcePath(entry) {
    return __pi_sdk_session_resolve_path(entry, this.cwd);
  }

  discoverSystemPromptFile() {
    const fs = __pi_virtual("node:fs");
    const path = __pi_virtual("node:path");
    const projectPath = path.join(this.cwd, __pi_sdk_config_dir_name, "SYSTEM.md");
    if (this.settingsManager.isProjectTrusted() && fs.existsSync(projectPath)) return projectPath;
    const globalPath = path.join(this.agentDir, "SYSTEM.md");
    if (fs.existsSync(globalPath)) return globalPath;
    return undefined;
  }

  discoverAppendSystemPromptFile() {
    const fs = __pi_virtual("node:fs");
    const path = __pi_virtual("node:path");
    const projectPath = path.join(this.cwd, __pi_sdk_config_dir_name, "APPEND_SYSTEM.md");
    if (this.settingsManager.isProjectTrusted() && fs.existsSync(projectPath)) return projectPath;
    const globalPath = path.join(this.agentDir, "APPEND_SYSTEM.md");
    if (fs.existsSync(globalPath)) return globalPath;
    return undefined;
  }

  getExtensions() {
    return this.extensionsResult;
  }

  getSkills() {
    return { skills: this.skills, diagnostics: this.skillDiagnostics };
  }

  getPrompts() {
    return { prompts: this.prompts, diagnostics: this.promptDiagnostics };
  }

  getThemes() {
    return { themes: this.themes, diagnostics: this.themeDiagnostics };
  }

  getAgentsFiles() {
    return { agentsFiles: this.agentsFiles };
  }

  getSystemPrompt() {
    return this.systemPrompt;
  }

  getSystemPromptSource() {
    return this.systemPromptSourcePath === undefined ? undefined : { path: this.systemPromptSourcePath };
  }

  getAppendSystemPrompt() {
    return this.appendSystemPrompt;
  }

  getAppendSystemPromptSources() {
    return this.appendSystemPromptSourcePaths.map((sourcePath) => ({ path: sourcePath }));
  }

  // `extendResources` (`resource-loader.ts:340`) — extra paths from an
  // extension's declared resources, re-run through the same updaters, so the
  // gap behaviour above applies unchanged.
  extendResources(paths) {
    const entries = paths === undefined ? {} : paths;
    const skillPaths = this.normalizeExtensionPaths(entries.skillPaths === undefined ? [] : entries.skillPaths);
    const promptPaths = this.normalizeExtensionPaths(entries.promptPaths === undefined ? [] : entries.promptPaths);
    const themePaths = this.normalizeExtensionPaths(entries.themePaths === undefined ? [] : entries.themePaths);
    if (skillPaths.length > 0) {
      this.lastSkillPaths = this.mergePaths(
        this.lastSkillPaths,
        skillPaths.map((entry) => entry.path),
      );
      this.updateSkillsFromPaths(this.lastSkillPaths);
    }
    if (promptPaths.length > 0) {
      this.lastPromptPaths = this.mergePaths(
        this.lastPromptPaths,
        promptPaths.map((entry) => entry.path),
      );
      this.updatePromptsFromPaths(this.lastPromptPaths);
    }
    if (themePaths.length > 0) {
      this.lastThemePaths = this.mergePaths(
        this.lastThemePaths,
        themePaths.map((entry) => entry.path),
      );
      this.updateThemesFromPaths(this.lastThemePaths);
    }
  }

  normalizeExtensionPaths(entries) {
    return entries.map((entry) => {
      const metadata = entry.metadata && entry.metadata.baseDir
        ? { ...entry.metadata, baseDir: this.resolveResourcePath(entry.metadata.baseDir) }
        : entry.metadata;
      return { path: this.resolveResourcePath(entry.path), metadata };
    });
  }
}

const __pi_sdk_tool_result_max_chars = 2000;

function __pi_sdk_content_text(content, separator) {
  const joiner = separator === undefined ? "\n" : String(separator);
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .filter((block) => block && block.type === "text")
    .map((block) => String(block.text))
    .join(joiner);
}

function __pi_sdk_serialize_conversation(messages) {
  const parts = [];
  for (const message of Array.isArray(messages) ? messages : []) {
    if (!message || typeof message !== "object") continue;
    if (message.role === "user") {
      const content = __pi_sdk_content_text(message.content, "");
      if (content) parts.push("[User]: " + content);
      continue;
    }
    if (message.role === "assistant") {
      const thinking = [];
      const toolCalls = [];
      const blocks = Array.isArray(message.content) ? message.content : [];
      for (const block of blocks) {
        if (!block) continue;
        if (block.type === "thinking") thinking.push(String(block.thinking));
        else if (block.type === "toolCall") {
          const args = block.arguments && typeof block.arguments === "object" ? block.arguments : {};
          const rendered = Object.keys(args)
            .map((key) => key + "=" + JSON.stringify(args[key]))
            .join(", ");
          toolCalls.push(String(block.name) + "(" + rendered + ")");
        }
      }
      if (thinking.length > 0) parts.push("[Assistant thinking]: " + thinking.join("\n"));
      if (blocks.some((block) => block && block.type === "text")) parts.push("[Assistant]: " + __pi_sdk_content_text(message.content));
      if (toolCalls.length > 0) parts.push("[Assistant tool calls]: " + toolCalls.join("; "));
      continue;
    }
    if (message.role === "toolResult") {
      const content = __pi_sdk_content_text(message.content, "");
      if (!content) continue;
      const truncated =
        content.length > __pi_sdk_tool_result_max_chars
          ? content.slice(0, __pi_sdk_tool_result_max_chars) +
            "\n\n[... " +
            (content.length - __pi_sdk_tool_result_max_chars) +
            " more characters truncated]"
          : content;
      parts.push("[Tool result]: " + truncated);
    }
  }
  return parts.join("\n\n");
}

function __pi_sdk_define_tool(tool) {
  return tool;
}

// --- built-in tool factories ----------------------------------------------
//
// `createReadTool` / `createWriteTool` / … wrap the host's built-in tool
// bundle so an extension can delegate to the same implementation the agent
// uses (upstream's `built-in-tool-renderer.ts` re-registers a built-in tool
// with custom rendering but the original `execute`).
//
// The host exposes two imports: `host_builtin_tool_definition(name)` is
// synchronous, so the factory can hand out the exact schema the Rust
// executor coerces arguments against, and `host_builtin_tool(name, argsJson,
// cwd)` is async and actually runs the tool. Without a runner the factory
// still returns an object (with a permissive schema) and `execute` rejects
// with `ERR_PI_BUILTIN_TOOL` instead of the import failing the whole
// extension.

function __pi_builtin_tool_definition(name) {
  if (typeof globalThis.host_builtin_tool_definition !== "function") return null;
  let envelope;
  try {
    envelope = JSON.parse(globalThis.host_builtin_tool_definition(name));
  } catch (_e) {
    return null;
  }
  if (envelope && envelope.ok === true && envelope.definition) return envelope.definition;
  return null;
}

function __pi_builtin_tool_error(message, details) {
  const error = new Error(message);
  error.code = "ERR_PI_BUILTIN_TOOL";
  if (details !== undefined) error.details = details;
  return error;
}

function __pi_builtin_tool_fields(name) {
  const info = __pi_builtin_tool_definition(name);
  return {
    name: info && typeof info.name === "string" ? info.name : name,
    label: info && typeof info.label === "string" ? info.label : name,
    description: info && typeof info.description === "string" ? info.description : name,
    parameters: info && info.parameters ? info.parameters : { type: "object" },
  };
}

function __pi_make_builtin_tool(name, cwd) {
  const fields = __pi_builtin_tool_fields(name);
  const resolvedCwd = cwd === undefined || cwd === null ? globalThis.process.cwd() : String(cwd);
  return {
    name: fields.name,
    label: fields.label,
    description: fields.description,
    parameters: fields.parameters,
    /**
     * Run the built-in tool through the host.
     *
     * Two call conventions reach this function and both work:
     *
     *   1. upstream `AgentTool.execute(toolCallId, params, signal, onUpdate)`
     *      – a string first argument is the tool-call id;
     *   2. the shim's own registered-tool convention
     *      `execute(args, ctx)` – a non-string first argument is the params
     *      object.
     *
     * Resolves to `{ content, details, isError }`; `isError` is passed
     * through so a failed built-in surfaces as a structured tool result the
     * way a `pi.registerTool` tool does. Rejects only when the host bridge
     * itself failed (no runner, unknown name, malformed reply).
     */
    execute: function (a, b) {
      const params = typeof a === "string" ? b : a;
      const args = params && typeof params === "object" ? params : {};
      let raw;
      try {
        if (typeof globalThis.host_builtin_tool !== "function") {
          return Promise.reject(
            __pi_builtin_tool_error(
              'built-in tool "' + name + '" is not available: the extension host exposes no host_builtin_tool bridge',
            ),
          );
        }
        raw = globalThis.host_builtin_tool(name, JSON.stringify(args), resolvedCwd);
      } catch (e) {
        return Promise.reject(e);
      }
      return Promise.resolve(raw).then(function (json) {
        let envelope;
        try {
          envelope = JSON.parse(json);
        } catch (e) {
          throw __pi_builtin_tool_error(
            'built-in tool "' + name + '" returned an unparsable host reply',
          );
        }
        if (!envelope || envelope.ok !== true) {
          throw __pi_builtin_tool_error(
            envelope && typeof envelope.error === "string"
              ? envelope.error
              : 'built-in tool "' + name + '" failed in the host',
          );
        }
        return {
          content: Array.isArray(envelope.content) ? envelope.content : [],
          details: envelope.details === undefined ? null : envelope.details,
          isError: envelope.isError === true,
        };
      });
    },
  };
}

function __pi_sdk_create_builtin_tool(name) {
  return function (cwd, _options) {
    // Upstream `createBashTool(cwd, { spawnHook })` takes a second options
    // argument; the hook has no host equivalent, so it is accepted and
    // ignored (documented in docs/SDK_MODULES.md).
    return __pi_make_builtin_tool(name, cwd);
  };
}

const __pi_sdk_create_read_tool = __pi_sdk_create_builtin_tool("read");
const __pi_sdk_create_write_tool = __pi_sdk_create_builtin_tool("write");
const __pi_sdk_create_edit_tool = __pi_sdk_create_builtin_tool("edit");
const __pi_sdk_create_bash_tool = __pi_sdk_create_builtin_tool("bash");
const __pi_sdk_create_find_tool = __pi_sdk_create_builtin_tool("find");
const __pi_sdk_create_grep_tool = __pi_sdk_create_builtin_tool("grep");
const __pi_sdk_create_ls_tool = __pi_sdk_create_builtin_tool("ls");

/**
 * Upstream's composite constructors (`core/tools/index.ts`).
 *
 * `createCodingTools` / `createReadOnlyTools` bundle the built-in tools into
 * the two sets extensions actually ask for, and the `*ToolDefinitions`
 * variants return the same metadata without the `execute` half. Neither
 * adds a capability — every tool they name is already bridged — so they are
 * composition, and the order below is upstream's, not ours: an extension
 * that renders a tool picker shows these in array order.
 *
 * `options.<name>` is forwarded per tool for the same reason
 * {@link __pi_sdk_create_builtin_tool} accepts and drops it.
 */
function __pi_sdk_tool_options(options, key) {
  return options && typeof options === "object" ? options[key] : undefined;
}

function __pi_sdk_create_coding_tools(cwd, options) {
  return [
    __pi_sdk_create_read_tool(cwd, __pi_sdk_tool_options(options, "read")),
    __pi_sdk_create_bash_tool(cwd, __pi_sdk_tool_options(options, "bash")),
    __pi_sdk_create_edit_tool(cwd, __pi_sdk_tool_options(options, "edit")),
    __pi_sdk_create_write_tool(cwd, __pi_sdk_tool_options(options, "write")),
  ];
}

function __pi_sdk_create_read_only_tools(cwd, options) {
  return [
    __pi_sdk_create_read_tool(cwd, __pi_sdk_tool_options(options, "read")),
    __pi_sdk_create_grep_tool(cwd, __pi_sdk_tool_options(options, "grep")),
    __pi_sdk_create_find_tool(cwd, __pi_sdk_tool_options(options, "find")),
    __pi_sdk_create_ls_tool(cwd, __pi_sdk_tool_options(options, "ls")),
  ];
}

function __pi_sdk_create_coding_tool_definitions() {
  return [
    __pi_builtin_tool_fields("read"),
    __pi_builtin_tool_fields("bash"),
    __pi_builtin_tool_fields("edit"),
    __pi_builtin_tool_fields("write"),
  ];
}

function __pi_sdk_create_read_only_tool_definitions() {
  return [
    __pi_builtin_tool_fields("read"),
    __pi_builtin_tool_fields("grep"),
    __pi_builtin_tool_fields("find"),
    __pi_builtin_tool_fields("ls"),
  ];
}

// --- pi-ai helpers --------------------------------------------------------

function __pi_sdk_string_enum(values, options) {
  const schema = { type: "string", enum: Array.isArray(values) ? values.slice() : [] };
  const opts = options || {};
  if (opts.description !== undefined) schema.description = opts.description;
  if (opts.default !== undefined) schema.default = opts.default;
  // `typebox` is Rust-owned and installs after this prelude, so the lookup
  // happens when the helper runs -- never at module-evaluation time.
  return globalThis.__pi_virtual_modules["typebox"].Type.Unsafe(schema);
}

const __pi_sdk_uuid_v7_max_timestamp = 0xffffffffffff;
const __pi_sdk_uuid_v7_max_sequence = (1n << 42n) - 1n;
let __pi_sdk_uuid_v7_last_timestamp = 0;
let __pi_sdk_uuid_v7_sequence;

function __pi_sdk_uuid_v7(timestampMs) {
  const requested = timestampMs === undefined ? Date.now() : Number(timestampMs);
  if (!Number.isInteger(requested) || requested < 0 || requested > __pi_sdk_uuid_v7_max_timestamp) {
    throw new RangeError("UUIDv7 timestamp must be an integer between 0 and " + __pi_sdk_uuid_v7_max_timestamp);
  }
  const effective = timestampMs === undefined ? Math.max(requested, __pi_sdk_uuid_v7_last_timestamp) : requested;
  if (timestampMs === undefined) __pi_sdk_uuid_v7_last_timestamp = effective;

  // The module object is Rust-owned and installed after this file runs, so
  // the lookup happens at call time — this function only runs once an
  // extension is loading, by which point the registry exists.
  const bytes = globalThis.__pi_virtual_modules["node:crypto"].randomBytes(16);
  if (__pi_sdk_uuid_v7_sequence === undefined) {
    __pi_sdk_uuid_v7_sequence =
      (BigInt(bytes[1]) << 32n) |
      (BigInt(bytes[2]) << 24n) |
      (BigInt(bytes[3]) << 16n) |
      (BigInt(bytes[4]) << 8n) |
      BigInt(bytes[5]);
  } else {
    if (__pi_sdk_uuid_v7_sequence === __pi_sdk_uuid_v7_max_sequence) {
      throw new RangeError("UUIDv7 generator sequence exhausted");
    }
    __pi_sdk_uuid_v7_sequence += 1n;
  }
  const sequence = __pi_sdk_uuid_v7_sequence;

  const timestamp = BigInt(effective);
  for (let index = 5; index >= 0; index--) {
    bytes[index] = Number((timestamp >> BigInt((5 - index) * 8)) & 0xffn);
  }
  bytes[6] = 0x70 | Number((sequence >> 37n) & 0x0fn);
  bytes[7] = Number((sequence >> 29n) & 0xffn);
  bytes[8] = 0x80 | Number((sequence >> 23n) & 0x3fn);
  bytes[9] = Number((sequence >> 15n) & 0xffn);
  bytes[10] = Number((sequence >> 7n) & 0xffn);
  bytes[11] = Number((sequence & 0x7fn) << 1n) | (bytes[11] & 0x01);

  const hex = [];
  for (let i = 0; i < 16; i++) hex.push((bytes[i] & 0xff).toString(16).padStart(2, "0"));
  return (
    hex.slice(0, 4).join("") +
    "-" +
    hex.slice(4, 6).join("") +
    "-" +
    hex.slice(6, 8).join("") +
    "-" +
    hex.slice(8, 10).join("") +
    "-" +
    hex.slice(10).join("")
  );
}

function __pi_sdk_calculate_cost(model, usage) {
  if (!model || !model.cost || !usage || !usage.cost) {
    throw new Error("calculateCost(model, usage) requires model.cost rates and a usage.cost object");
  }
  const rates = model.cost;
  const inputTokens = (usage.input || 0) + (usage.cacheRead || 0) + (usage.cacheWrite || 0);
  let matched = rates;
  let matchedThreshold = -1;
  for (const tier of rates.tiers || []) {
    if (inputTokens > tier.inputTokensAbove && tier.inputTokensAbove > matchedThreshold) {
      matched = tier;
      matchedThreshold = tier.inputTokensAbove;
    }
  }
  const longWrite = usage.cacheWrite1h || 0;
  const shortWrite = (usage.cacheWrite || 0) - longWrite;
  usage.cost.input = ((matched.input || 0) / 1000000) * (usage.input || 0);
  usage.cost.output = ((matched.output || 0) / 1000000) * (usage.output || 0);
  usage.cost.cacheRead = ((matched.cacheRead || 0) / 1000000) * (usage.cacheRead || 0);
  usage.cost.cacheWrite = ((matched.cacheWrite || 0) * shortWrite + (matched.input || 0) * 2 * longWrite) / 1000000;
  usage.cost.total = usage.cost.input + usage.cost.output + usage.cost.cacheRead + usage.cost.cacheWrite;
  return usage.cost;
}

// --- pi-ai event stream (utils/event-stream.ts) ---------------------------

// Upstream `packages/ai/src/utils/event-stream.ts` is pure JS: a FIFO queue
// behind an `AsyncIterable`, plus a promise the terminal event resolves. It
// needs no host bridge — the earlier "streaming needs a model-streaming
// bridge" gap note was wrong for this class — so it is ported verbatim here.
// The async iterator is hand-rolled (like `node:readline`) instead of an
// `async function*`, matching how the rest of the shim targets the engine.
class __pi_sdk_fifo_queue {
  constructor() {
    this.__incoming = [];
    this.__outgoing = [];
  }

  get length() {
    return this.__incoming.length + this.__outgoing.length;
  }

  enqueue(value) {
    this.__incoming.push(value);
  }

  dequeue() {
    if (this.__outgoing.length === 0) {
      while (this.__incoming.length > 0) {
        this.__outgoing.push(this.__incoming.pop());
      }
    }
    return this.__outgoing.pop();
  }
}

class EventStream {
  constructor(isComplete, extractResult) {
    this.__queue = new __pi_sdk_fifo_queue();
    this.__waiting = new __pi_sdk_fifo_queue();
    this.__done = false;
    this.__isComplete = isComplete;
    this.__extractResult = extractResult;
    this.__finalResultPromise = new Promise((resolve) => {
      this.__resolveFinalResult = resolve;
    });
  }

  push(event) {
    if (this.__done) return;

    if (this.__isComplete(event)) {
      this.__done = true;
      this.__resolveFinalResult(this.__extractResult(event));
    }

    // Deliver to a waiting consumer, or queue it.
    const waiter = this.__waiting.dequeue();
    if (waiter) {
      waiter({ value: event, done: false });
    } else {
      this.__queue.enqueue(event);
    }
  }

  end(result) {
    this.__done = true;
    if (result !== undefined) {
      this.__resolveFinalResult(result);
    }
    while (this.__waiting.length > 0) {
      const waiter = this.__waiting.dequeue();
      waiter({ value: undefined, done: true });
    }
  }

  [Symbol.asyncIterator]() {
    const self = this;
    return {
      next: () => self.__next(),
      return: () => Promise.resolve({ done: true, value: undefined }),
      [Symbol.asyncIterator]() {
        return this;
      },
    };
  }

  __next() {
    if (this.__queue.length > 0) {
      return Promise.resolve({ value: this.__queue.dequeue(), done: false });
    }
    if (this.__done) {
      return Promise.resolve({ done: true, value: undefined });
    }
    return new Promise((resolve) => this.__waiting.enqueue(resolve));
  }

  result() {
    return this.__finalResultPromise;
  }
}

class AssistantMessageEventStream extends EventStream {
  constructor() {
    super(
      (event) => event.type === "done" || event.type === "error",
      (event) => {
        if (event.type === "done") return event.message;
        if (event.type === "error") return event.error;
        throw new Error("Unexpected event type for final result");
      },
    );
  }
}

function __pi_sdk_create_assistant_message_event_stream() {
  return new AssistantMessageEventStream();
}

// --- pi-ai/compat provider registry (compat.ts) ---------------------------

// Upstream `compat.ts` keeps a module-level `Map<Api, RegisteredApiProvider>`
// and exposes `registerApiProvider` / `stream` / `streamSimple` so an
// extension can plug its own streaming implementation in — that is exactly
// what `packages/coding-agent/examples/extensions/custom-provider-*` does.
// The registry itself is pure JS. The *builtin* provider factories
// (`anthropicMessagesApi` / `openAIResponsesApi` / `openAICompletionsApi` /
// `googleGenerativeAIApi` / `azureOpenAIResponsesApi`) are driven over the
// host streaming bridge below, so they no longer need to stay gaps.
const __pi_sdk_api_providers = new Map();

function __pi_sdk_wrap_api_stream(api, stream) {
  return (model, context, options) => {
    if (!model || model.api !== api) {
      throw new Error("Mismatched api: " + (model && model.api) + " expected " + api);
    }
    return stream(model, context, options);
  };
}

function __pi_sdk_wrap_api_stream_simple(api, streamSimple) {
  return (model, context, options) => {
    if (!model || model.api !== api) {
      throw new Error("Mismatched api: " + (model && model.api) + " expected " + api);
    }
    return streamSimple(model, context, options);
  };
}

function __pi_sdk_register_api_provider(provider, sourceId) {
  if (!provider || typeof provider !== "object") {
    throw new TypeError("registerApiProvider: provider must be an object");
  }
  __pi_sdk_api_providers.set(provider.api, {
    provider: {
      api: provider.api,
      stream: __pi_sdk_wrap_api_stream(provider.api, provider.stream),
      streamSimple: __pi_sdk_wrap_api_stream_simple(provider.api, provider.streamSimple),
    },
    sourceId: sourceId,
  });
}

function __pi_sdk_get_api_provider(api) {
  const entry = __pi_sdk_api_providers.get(api);
  return entry ? entry.provider : undefined;
}

function __pi_sdk_get_api_providers() {
  const providers = [];
  for (const entry of __pi_sdk_api_providers.values()) providers.push(entry.provider);
  return providers;
}

function __pi_sdk_unregister_api_providers(sourceId) {
  for (const entry of Array.from(__pi_sdk_api_providers.entries())) {
    if (entry[1].sourceId === sourceId) __pi_sdk_api_providers.delete(entry[0]);
  }
}

function __pi_sdk_resolve_api_provider(api) {
  const provider = __pi_sdk_get_api_provider(api);
  if (!provider) {
    throw new Error("No API provider registered for api: " + api);
  }
  return provider;
}

function __pi_sdk_compat_stream(model, context, options) {
  return __pi_sdk_resolve_api_provider(model.api).stream(model, context, options);
}

function __pi_sdk_compat_stream_simple(model, context, options) {
  return __pi_sdk_resolve_api_provider(model.api).streamSimple(model, context, options);
}

function __pi_sdk_compat_complete(model, context, options) {
  return __pi_sdk_compat_stream(model, context, options).result();
}

function __pi_sdk_compat_complete_simple(model, context, options) {
  return __pi_sdk_compat_stream_simple(model, context, options).result();
}

// --- pi-ai/compat built-in model catalog ---------------------------------

// Upstream `compat.ts` re-exports the generated catalog reads as
// `getModels` / `getModel` / `getProviders`. They are marked deprecated
// upstream in favour of `Models.getModels()`, but extensions still use
// them, and the gateway providers use `getModels` at *module scope*:
//
//     const BUILTIN_MODELS = { anthropic: new Map(getModels("anthropic").map((m) => [m.id, m])) };
//
// so the read has to be synchronous and cannot be deferred to a promise.
//
// The host answers through one import, `host_builtin_models(provider)`. An
// empty provider asks for the provider list instead, which is upstream's
// `getProviders`. Results are cached per provider: the catalog cannot
// change while the process runs, and a module-scope call site would
// otherwise re-parse the same JSON for every import of the module graph.
//
// The models carry the fields the Rust catalog holds. `input` modalities,
// `compat` and `thinkingLevelMap` are absent — the Rust `ModelSpec` cannot
// represent them — which is a documented divergence, not an oversight;
// see docs/SDK_MODULES.md.
const __pi_sdk_model_cache = new Map();
let __pi_sdk_provider_ids = null;

function __pi_sdk_builtin_models_call(provider) {
  if (typeof globalThis.host_builtin_models !== "function") return null;
  try {
    return JSON.parse(globalThis.host_builtin_models(provider));
  } catch (_e) {
    return null;
  }
}

function __pi_sdk_get_builtin_models(provider) {
  const key = String(provider);
  let models = __pi_sdk_model_cache.get(key);
  if (models === undefined) {
    const envelope = __pi_sdk_builtin_models_call(key);
    models = envelope && envelope.ok === true && Array.isArray(envelope.models) ? envelope.models : [];
    __pi_sdk_model_cache.set(key, models);
  }
  // Upstream builds a fresh array per call (`Object.values(models)`), and
  // a caller that sorts or mutates the result must not reach the cache.
  return models.slice();
}

function __pi_sdk_get_builtin_model(provider, modelId) {
  const models = __pi_sdk_get_builtin_models(provider);
  for (const model of models) {
    if (model && model.id === modelId) return model;
  }
  return undefined;
}

function __pi_sdk_get_builtin_providers() {
  if (__pi_sdk_provider_ids === null) {
    const envelope = __pi_sdk_builtin_models_call("");
    __pi_sdk_provider_ids =
      envelope && envelope.ok === true && Array.isArray(envelope.providers)
        ? envelope.providers.slice()
        : [];
  }
  return __pi_sdk_provider_ids.slice();
}

// --- pi-ai/compat built-in provider factories (LUM-1180) ------------------

// Upstream `anthropicMessagesApi()` / `openAIResponsesApi()` return a
// `ProviderStreams` whose `stream` / `streamSimple` lazily import the concrete
// provider module (`api/*.lazy.ts` → `lazyApi`). The shim cannot import that
// TypeScript module, so the *host* runs the provider instead:
// `host_pi_ai_stream_start` opens one stream, `host_pi_ai_stream_next` yields
// one upstream-shaped `AssistantMessageEvent` at a time and
// `host_pi_ai_stream_cancel` aborts it. The events land in the pure-JS
// `AssistantMessageEventStream` above, so `for await` and `result()` behave
// exactly like upstream — setup failures and transport errors terminate the
// stream with an `error` event instead of throwing.
//
// The built-in apis whose Rust adapter the host can run: upstream's
// `azureOpenAIResponsesApi` / `googleGenerativeAIApi` / `openAICompletionsApi`
// join `anthropicMessagesApi` / `openAIResponsesApi` here (LUM-1204). The
// remaining five upstream lazy factories stay documented gaps — no Rust
// adapter the bridge can reach, except `mistral-conversations`, whose adapter
// exists but is not routed yet (see `__pi_sdk_stream_gaps` below).
const __pi_sdk_builtin_api_apis = [
  "anthropic-messages",
  "openai-responses",
  "openai-completions",
  "google-generative-ai",
  "azure-openai-responses",
];

// Provider-bridge protocol header (plan gap #10).
//
// The shim and the Rust host agree on the wire shape of
// `host_pi_ai_stream_*` by convention; this header makes a skew explicit.
// The host rejects a mismatched header with a named error instead of
// mis-reading the request. Keep both constants in sync with
// `pi_extensions::provider_protocol` — `tests/provider_protocol_parity.rs`
// asserts they match, so editing one without the other fails `cargo test`.
const __pi_sdk_provider_protocol = {
  version: 1,
  fingerprint: "8660e2d70ab56030",
};

// Mirrors upstream `builtinApiProviderInstances`: the registry entry each
// builtin api owns, so a later re-register can be told apart.
const __pi_sdk_builtin_instances = new Map();

function __pi_sdk_builtin_empty_message(model) {
  return {
    role: "assistant",
    content: [],
    api: model && model.api !== undefined ? model.api : "unknown",
    provider: model && model.provider !== undefined ? model.provider : "unknown",
    model: model && model.id !== undefined ? model.id : "unknown",
    usage: {
      input: 0,
      output: 0,
      cacheRead: 0,
      cacheWrite: 0,
      totalTokens: 0,
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
    },
    stopReason: "pending",
    timestamp: Date.now(),
  };
}

// Upstream `createSetupErrorMessage` (api/lazy.ts): the `error` field of an
// `error` event is a whole `AssistantMessage`, never a bare string.
function __pi_sdk_builtin_error_message(model, message, stopReason) {
  const output = __pi_sdk_builtin_empty_message(model);
  output.stopReason = stopReason || "error";
  output.errorMessage = message;
  return output;
}

// Best-effort partial for an abort: upstream keeps accumulating blocks and
// flips the stop reason at the end. The host sends `partial` with every event,
// so the last one seen is the closest equivalent.
function __pi_sdk_builtin_partial(model, lastEvent, stopReason, errorMessage) {
  const source =
    lastEvent && lastEvent.partial && typeof lastEvent.partial === "object"
      ? lastEvent.partial
      : __pi_sdk_builtin_empty_message(model);
  const output = Object.assign({}, source);
  if (Array.isArray(source.content)) output.content = source.content.slice();
  output.stopReason = stopReason;
  output.errorMessage = errorMessage;
  return output;
}

// Strip what JSON cannot carry: the `AbortSignal` travels out of band (the
// shim owns the cancel call) and callbacks stay on the JS side.
function __pi_sdk_builtin_serialize_options(options) {
  const out = {};
  if (!options || typeof options !== "object") return out;
  for (const key of Object.keys(options)) {
    if (key === "signal") continue;
    const value = options[key];
    if (value === undefined || typeof value === "function") continue;
    try {
      JSON.stringify(value);
    } catch (_error) {
      continue;
    }
    out[key] = value;
  }
  return out;
}

function __pi_sdk_builtin_envelope(raw, stage) {
  try {
    return typeof raw === "string" ? JSON.parse(raw) : raw;
  } catch (_error) {
    return { ok: false, error: "pi extension host returned malformed JSON for pi-ai stream " + stage };
  }
}

async function __pi_sdk_pump_builtin_api_stream(api, model, context, options, stream, state) {
  let hostId = null;
  try {
    const started = __pi_sdk_builtin_envelope(
      await globalThis.host_pi_ai_stream_start(
        JSON.stringify({
          api: api,
          model: model,
          context: context,
          options: options,
          protocol: __pi_sdk_provider_protocol,
        }),
      ),
      "start",
    );
    if (!started || started.ok !== true) {
      stream.push({
        type: "error",
        reason: "error",
        error: __pi_sdk_builtin_error_message(
          model,
          (started && started.error) || "the pi-ai provider stream failed to start",
        ),
      });
      return;
    }
    hostId = started.id;
    state.hostId = hostId;
    if (state.cancelled) return;
    for (;;) {
      const next = __pi_sdk_builtin_envelope(await globalThis.host_pi_ai_stream_next(hostId), "next");
      if (!next || next.ok !== true) {
        if (!state.cancelled) {
          stream.push({
            type: "error",
            reason: "error",
            error: __pi_sdk_builtin_error_message(
              model,
              (next && next.error) || "the pi-ai provider stream failed",
            ),
          });
        }
        return;
      }
      if (next.done) return;
      state.lastEvent = next.event;
      stream.push(next.event);
      if (state.cancelled) return;
      if (next.event && (next.event.type === "done" || next.event.type === "error")) return;
    }
  } catch (error) {
    if (!state.cancelled) {
      stream.push({
        type: "error",
        reason: "error",
        error: __pi_sdk_builtin_error_message(model, error && error.message ? error.message : String(error)),
      });
    }
  } finally {
    if (state.signal && typeof state.signal.removeEventListener === "function" && state.onAbort) {
      state.signal.removeEventListener("abort", state.onAbort);
    }
    // Releases the host-side stream (and its provider connection) even when
    // the consumer stops iterating early or the stream completed.
    if (hostId !== null && typeof globalThis.host_pi_ai_stream_cancel === "function") {
      globalThis.host_pi_ai_stream_cancel(hostId);
    }
    stream.end();
  }
}

// Synchronous `AssistantMessageEventStream`, async work behind it — the same
// contract as upstream `lazyStream`.
function __pi_sdk_builtin_api_stream(api, model, context, options) {
  const stream = new AssistantMessageEventStream();
  const opts = options && typeof options === "object" ? options : {};
  const signal = opts.signal && typeof opts.signal === "object" ? opts.signal : undefined;
  const state = { cancelled: false, hostId: null, lastEvent: null, signal: signal, onAbort: null };

  if (typeof globalThis.host_pi_ai_stream_start !== "function") {
    stream.push({
      type: "error",
      reason: "error",
      error: __pi_sdk_builtin_error_message(model, "pi-ai provider streaming is not available in this host build"),
    });
    stream.end();
    return stream;
  }

  if (signal && typeof signal.addEventListener === "function") {
    state.onAbort = () => {
      if (state.cancelled) return;
      state.cancelled = true;
      if (state.hostId !== null && typeof globalThis.host_pi_ai_stream_cancel === "function") {
        globalThis.host_pi_ai_stream_cancel(state.hostId);
      }
      stream.push({
        type: "error",
        reason: "aborted",
        error: __pi_sdk_builtin_partial(model, state.lastEvent, "aborted", "Request was aborted"),
      });
      stream.end();
    };
    signal.addEventListener("abort", state.onAbort);
  }

  if (signal && signal.aborted) {
    if (state.onAbort) {
      state.onAbort();
    } else {
      stream.push({
        type: "error",
        reason: "aborted",
        error: __pi_sdk_builtin_partial(model, null, "aborted", "Request was aborted"),
      });
      stream.end();
    }
    return stream;
  }

  __pi_sdk_pump_builtin_api_stream(
    api,
    model,
    context,
    __pi_sdk_builtin_serialize_options(opts),
    stream,
    state,
  );
  return stream;
}

// `ProviderStreams` for one builtin api. `stream` / `streamSimple` take the
// same host path: the Rust providers consume the simple option set directly.
function __pi_sdk_builtin_provider_streams(api) {
  return {
    stream: (model, context, options) => __pi_sdk_builtin_api_stream(api, model, context, options),
    streamSimple: (model, context, options) => __pi_sdk_builtin_api_stream(api, model, context, options),
  };
}

function __pi_sdk_anthropic_messages_api() {
  return __pi_sdk_builtin_provider_streams("anthropic-messages");
}

function __pi_sdk_openai_responses_api() {
  return __pi_sdk_builtin_provider_streams("openai-responses");
}

function __pi_sdk_openai_completions_api() {
  return __pi_sdk_builtin_provider_streams("openai-completions");
}

function __pi_sdk_google_generative_ai_api() {
  return __pi_sdk_builtin_provider_streams("google-generative-ai");
}

// Azure is the deployment-scoped dialect of the Responses API: it is a
// separate `api` id (and therefore a separate provider registry entry), but
// it travels the same host bridge. The host's Azure adapter owns the
// deployment-name / api-version resolution.
function __pi_sdk_azure_openai_responses_api() {
  return __pi_sdk_builtin_provider_streams("azure-openai-responses");
}

// Upstream `registerBuiltInApiProviders`: register without clobbering an
// existing entry, because compat can load after a test or extension already
// registered an override for a builtin api id.
function __pi_sdk_register_built_in_api_providers() {
  for (const api of __pi_sdk_builtin_api_apis) {
    if (!__pi_sdk_get_api_provider(api)) {
      const streams = __pi_sdk_builtin_provider_streams(api);
      __pi_sdk_register_api_provider({ api: api, stream: streams.stream, streamSimple: streams.streamSimple });
    }
    __pi_sdk_builtin_instances.set(api, __pi_sdk_get_api_provider(api));
  }
}

// Upstream `resetApiProviders`: drop *everything* (extension overrides
// included) and re-register the builtins, exactly like `clearApiProviders()`
// followed by `registerBuiltInApiProviders()`.
function __pi_sdk_reset_api_providers() {
  __pi_sdk_api_providers.clear();
  __pi_sdk_builtin_instances.clear();
  __pi_sdk_register_built_in_api_providers();
}

// Upstream calls this at module init, so the builtins are available to
// `stream` / `complete` even when an extension imports nothing but those.
__pi_sdk_register_built_in_api_providers();

// --- module plumbing ------------------------------------------------------

const __pi_sdk_manifest_data = {};

function __pi_sdk_gap_error(specifier, name, reason) {
  const error = new Error(
    'Import "' + name + '" from "' + specifier + '" is not implemented by the pi extension host: ' + reason + ". See docs/SDK_MODULES.md.",
  );
  error.code = "ERR_PI_SDK_UNIMPLEMENTED";
  error.specifier = specifier;
  error.exportName = name;
  return error;
}

// An SDK export whose implementation lives above `pi-extensions` (see
// `crates/pi-extensions/src/sdk_toolkit.rs`). The host installs the matching
// `host_sdk_*` global only when an embedder injected a toolkit, so the shim
// checks for it and reports the same `ERR_PI_SDK_UNIMPLEMENTED` an
// unimplemented export would. Going through the gap error rather than
// returning a default is the point: for `highlightCode` a default would mean
// "no colour", which an extension cannot tell apart from a broken theme.
function __pi_sdk_host_fn(specifier, exportName, hostName, reason) {
  return function () {
    const host = globalThis[hostName];
    if (typeof host !== "function") {
      throw __pi_sdk_gap_error(specifier, exportName, reason);
    }
    return host.apply(null, arguments);
  };
}

// Protocol / JS-internal property names the engine and bundlers probe on module
// namespaces. Returning `undefined` for these keeps `await import()`,
// `JSON.stringify`, interop and object inspection working instead of throwing a
// bogus "no export `then`" error.
const __pi_sdk_protocol_names = {
  then: true,
  catch: true,
  finally: true,
  toJSON: true,
  toString: true,
  valueOf: true,
  inspect: true,
  constructor: true,
  prototype: true,
  hasOwnProperty: true,
  __esModule: true,
  $$typeof: true,
};

// Symbol-keyed "does this module declare <name>" probe. The proxy's `has` trap
// deliberately excludes documented gaps, so it cannot answer this: a named
// import of a gap must still fail the load, while a property read of the same
// name must throw a different error. The probe covers implemented ∪ gaps, so
// it is the one question that separates "the module says it has this" from
// "the module never heard of it".
const __pi_sdk_declares_probe = typeof Symbol !== "undefined" ? Symbol.for("pi.sdk.declares") : null;

/**
 * Build one SDK namespace object.
 *
 * `lazy` is a map of export name -> thunk, for the names whose value does
 * not exist yet when this module is defined. It is needed exactly once, and
 * for one reason: `typebox` is Rust-owned and its install script runs
 * *after* this prelude, so `@earendil-works/pi-ai`'s `Type` re-export cannot
 * read it here. A thunk keeps the dependency in the right order -- the value
 * is resolved on first read, which is after boot -- without reordering the
 * prelude's evaluation, which is the one thing this file must not do (every
 * other `const` in it is order-sensitive and a TDZ here is a load failure).
 *
 * The thunk's result is *not* cached: `Type` is a namespace object the
 * fragment deliberately leaves mutable, and caching would freeze the first
 * reference an extension happened to take. `Object.keys` is unaffected -- a
 * lazy name is still an own, enumerable property, because the getter is
 * installed on `target` with `enumerable: true`.
 */
function __pi_sdk_module(specifier, implemented, gaps, lazy) {
  const moduleGaps = gaps || {};
  const lazyNames = lazy || {};
  const target = {};
  for (const name of Object.keys(implemented)) target[name] = implemented[name];
  for (const name of Object.keys(lazyNames)) {
    const thunk = lazyNames[name];
    Object.defineProperty(target, name, {
      get: function () {
        return thunk();
      },
      enumerable: true,
      configurable: true,
    });
  }

  const declared = new Set(Object.keys(implemented));
  declared.add("default");
  // A lazy export is still an export. It has to be in `declared` (a named
  // import of it must link) and in the manifest (the Rust linker reads that
  // to decide the same thing), or `import { Type } from
  // "@earendil-works/pi-ai"` would fail with `ERR_PI_SDK_UNKNOWN_EXPORT` on
  // a name the module really does have.
  for (const name of Object.keys(lazyNames)) declared.add(name);

  const handlers = {
    get: function (inner, key, receiver) {
      if (typeof key === "symbol") {
        if (typeof Symbol !== "undefined" && key === Symbol.toStringTag) return "Module";
        return Reflect.get(inner, key, receiver);
      }
      if (Object.prototype.hasOwnProperty.call(inner, key)) return inner[key];
      if (Object.prototype.hasOwnProperty.call(moduleGaps, key)) throw __pi_sdk_gap_error(specifier, key, moduleGaps[key]);
      if (Object.prototype.hasOwnProperty.call(__pi_sdk_protocol_names, key)) return undefined;
      // An undeclared name reads as `undefined`, which is what a real ESM
      // namespace object does. The link-time half of the rule lives in
      // `__pi_import_clause`, the only place a name is statically known: a
      // *named import* of this same name still fails the load.
      return undefined;
    },
    // `has` / `ownKeys` / `getOwnPropertyDescriptor` report the implemented
    // exports only, so `Object.keys(mod)` and `"name" in mod` agree with the
    // target object. Documented gaps stay readable (and throw a named error),
    // but they are not reported as properties: they are not exports the shim
    // can hand over.
    has: function (inner, key) {
      return Object.prototype.hasOwnProperty.call(inner, key);
    },
    ownKeys: function (inner) {
      return Reflect.ownKeys(inner);
    },
    getOwnPropertyDescriptor: function (inner, key) {
      return Reflect.getOwnPropertyDescriptor(inner, key);
    },
  };

  const proxy = new Proxy(target, handlers);
  target.default = proxy;
  for (const name of Object.keys(moduleGaps)) declared.add(name);
  if (__pi_sdk_declares_probe !== null) {
    Object.defineProperty(target, __pi_sdk_declares_probe, {
      value: function (name) {
        return declared.has(name);
      },
      enumerable: false,
    });
  }
  __pi_sdk_manifest_data[specifier] = {
    implemented: Object.keys(implemented)
      .concat(Object.keys(lazyNames))
      .sort(),
    unimplemented: Object.keys(moduleGaps).sort(),
    // The *reasons*, keyed by gap name. The name list above is the public
    // manifest (`__pi_sdk_manifest`) and stays a name list; the reason map
    // is what `__pi_virtual_export_table` hands the Rust linker so a
    // named import of a gap can fail with the module's own explanation
    // instead of a generic "no such export".
    reasons: moduleGaps,
  };
  return proxy;
}

// An alias shares the canonical module object and its manifest entry.
function __pi_sdk_alias(canonical, alias, proxy) {
  __pi_sdk_manifest_data[alias] = __pi_sdk_manifest_data[canonical];
  return proxy;
}

// -- the three pi-tui export names the installed corpus imports -----------
//
// `@earendil-works/pi-tui` publishes `MouseRegion` and the two Kitty helpers
// from `keys.ts`, and the Rust port had none of the three under those names:
// the component exists (`pi_tui::components::mouse_region`), the kitty
// decoding lives inside the input layer, and neither was reachable through
// the SDK module an extension imports. That is the whole gap — the behaviour
// is already here, the *name* was not.

/**
 * Whether the Kitty keyboard protocol is active.
 *
 * Upstream keeps one module-level flag (`keys.ts:28-44`) that the app flips
 * when it enables the protocol; `isKittyProtocolActive` reports it and
 * `setKittyProtocolActive` sets it. Both are exported because a flag with
 * only a reader cannot be driven, and an extension that queries this is
 * asking about the terminal, not about itself.
 */
let __pi_sdk_kitty_active = false;

function __pi_sdk_is_kitty_protocol_active() {
  return __pi_sdk_kitty_active;
}

function __pi_sdk_set_kitty_protocol_active(active) {
  __pi_sdk_kitty_active = active === true;
}

// `keys.ts:1333` — the CSI-u grammar, verbatim: codepoint, optional shifted
// and base codepoints, then the modifier/event group.
const __pi_sdk_kitty_csi_u = /^\x1b\[(\d+)(?::(\d*))?(?::(\d+))?(?:;(\d+))?(?::(\d+))?u$/;

// `MODIFIERS.shift | LOCK_MASK` (`keys.ts:292-299`): Shift, Caps Lock and
// Num Lock are the only bits a printable keystroke may carry.
const __PI_SDK_KITTY_ALLOWED_MODIFIERS = 1 | 64 | 128;
const __PI_SDK_KITTY_CTRL_ALT = 2 | 4;

/**
 * The keypad's functional codepoints, mapped to what they print
 * (`keys.ts:326-349`).
 *
 * The arrow and paging entries map to the negative sentinels upstream uses
 * for "a key, not a character", which the `< 32` gate below then rejects —
 * so a terminal that reports an arrow as CSI-u does not end up inserting
 * U+E000 into the composer.
 */
const __pi_sdk_kitty_functional = new Map([
  [57399, 48], [57400, 49], [57401, 50], [57402, 51], [57403, 52],
  [57404, 53], [57405, 54], [57406, 55], [57407, 56], [57408, 57],
  [57409, 46], [57410, 47], [57411, 42], [57412, 45], [57413, 43],
  [57415, 61], [57416, 44],
  [57417, -4], [57418, -3], [57419, -1], [57420, -2],
  [57421, -12], [57422, -13], [57423, -14], [57424, -15],
  [57425, -11], [57426, -10],
]);

/**
 * A printable character from a Kitty CSI-u sequence, or `undefined`.
 *
 * Ported from `keys.ts:1350` including its gates, because each one is
 * load-bearing: only plain or Shift-modified keys are printable (a Ctrl or
 * Alt chord belongs to keybinding matching), the shifted codepoint wins when
 * Shift is held, and the keypad's functional keys are normalized before the
 * printability test.
 */
function __pi_sdk_decode_kitty_printable(data) {
  const match = typeof data === "string" ? data.match(__pi_sdk_kitty_csi_u) : null;
  if (!match) return undefined;

  const codepoint = Number.parseInt(match[1] ?? "", 10);
  if (!Number.isFinite(codepoint)) return undefined;

  const shiftedKey =
    match[2] && match[2].length > 0 ? Number.parseInt(match[2], 10) : undefined;
  const modValue = match[4] ? Number.parseInt(match[4], 10) : 1;
  // Modifiers are 1-indexed in CSI-u; normalize to the bitmask.
  const modifier = Number.isFinite(modValue) ? modValue - 1 : 0;

  if ((modifier & ~__PI_SDK_KITTY_ALLOWED_MODIFIERS) !== 0) return undefined;
  if ((modifier & __PI_SDK_KITTY_CTRL_ALT) !== 0) return undefined;

  let effective = codepoint;
  if ((modifier & 1) !== 0 && typeof shiftedKey === "number") {
    effective = shiftedKey;
  }
  if (__pi_sdk_kitty_functional.has(effective)) {
    effective = __pi_sdk_kitty_functional.get(effective);
  }
  if (!Number.isFinite(effective) || effective < 32) return undefined;
  try {
    return String.fromCodePoint(effective);
  } catch (_error) {
    return undefined;
  }
}

/**
 * `MouseRegion(child, onMouse)` — the child, plus a mouse handler.
 *
 * `packages/tui/src/components/mouse-region.ts:12-34`: `render` and
 * `invalidate` delegate to the child, and `handleMouse` gives the child
 * first refusal (`dispatchMouseEvent(child, event) ?? onMouse(event)`), which
 * is what makes a nested button inside a region work. The dispatch helper is
 * the host's own `handleMouse` protocol, so this is a wrapper and not a
 * second dispatcher.
 */
class __pi_sdk_MouseRegion {
  constructor(child, onMouse) {
    if (child === null || typeof child !== "object") {
      throw new TypeError("MouseRegion: the child argument must be a component");
    }
    if (typeof onMouse !== "function") {
      throw new TypeError("MouseRegion: the onMouse argument must be a function");
    }
    this.child = child;
    this.onMouse = onMouse;
  }

  render(width) {
    return this.child.render(width);
  }

  handleMouse(event) {
    // The child first, then the region's own handler: a child that consumed
    // the event (a nested MouseRegion, a focusable control) wins, and only
    // an unhandled event reaches `onMouse`.
    let handled;
    if (typeof this.child.handleMouse === "function") {
      handled = this.child.handleMouse(event);
    }
    if (handled !== undefined && handled !== null) return handled;
    return this.onMouse(event);
  }

  invalidate() {
    if (typeof this.child.invalidate === "function") this.child.invalidate();
  }
}

// ---------------------------------------------------------------------------
// Colors and layout components, ported mechanically from
// `packages/tui/src/{oklab,colors}.ts` and `components/{stack,h-stack,v-stack,scroll-view}.ts`
// (types stripped, the `LAYOUT_NODE` host-layout hook dropped: the Rust host lays
// regions out itself). Wrapped in a scope so the helpers do not leak into the
// prelude's global namespace.
// ---------------------------------------------------------------------------
const __pi_sdk_colors_layout = (() => {

// ===== oklab.ts =====
/**
 * Oklab and OKHSL <-> sRGB conversion. `colors.ts` builds its OKLCH, OKHSL, and color mixing on it.
 *
 * Oklab and OKHSL are Björn Ottosson's color spaces; OKHSL's saturation is relative to the sRGB gamut at
 * each hue and lightness. This is a port of his reference implementation (https://bottosson.github.io/posts/colorpicker/),
 * Copyright (c) 2021 Björn Ottosson, used under the MIT license:
 *
 * Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
 * associated documentation files (the "Software"), to deal in the Software without restriction, including
 * without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
 * copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the
 * following conditions: The above copyright notice and this permission notice shall be included in all
 * copies or substantial portions of the Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
 * KIND, EXPRESS OR IMPLIED.
 */

                                                     

                                       
                                       

const multiply = (m        , [x, y, z]        )         =>
	m.map((row) => row[0] * x + row[1] * y + row[2] * z)          ;

// ============================================================================
// OKHSL <-> sRGB
// ============================================================================

const LINEAR_SRGB_TO_LMS         = [
	[0.4122214694707629, 0.5363325372617349, 0.0514459932675022],
	[0.2119034958178251, 0.6806995506452344, 0.1073969535369405],
	[0.0883024591900564, 0.2817188391361215, 0.6299787016738222],
];
const LMS_TO_LAB         = [
	[0.210454268309314, 0.793617774702305, -0.0040720430116193],
	[1.9779985324311684, -2.42859224204858, 0.450593709617411],
	[0.0259040424655478, 0.7827717124575296, -0.8086757549230774],
];
const LAB_TO_LMS         = [
	[1, 0.3963377773761749, 0.2158037573099136],
	[1, -0.1055613458156586, -0.0638541728258133],
	[1, -0.0894841775298119, -1.2914855480194092],
];
const LMS_TO_LINEAR_SRGB         = [
	[4.0767416360759583, -3.3077115392580629, 0.2309699031821043],
	[-1.2684379732850315, 2.6097573492876882, -0.341319376002657],
	[-0.0041960761386756, -0.7034186179359362, 1.7076146940746117],
];
/**
 * Per sRGB channel (red, green, blue): the (a, b) half-plane where that channel clips
 * first, and the polynomial approximating the maximum saturation there.
 */
const SATURATION_FIT                                 = [
	[
		[-1.8817031, -0.80936501],
		[1.19086277, 1.76576728, 0.59662641, 0.75515197, 0.56771245],
	],
	[
		[1.8144408, -1.19445267],
		[0.73956515, -0.45954404, 0.08285427, 0.12541073, -0.14503204],
	],
	[
		[0.13110758, 1.81333971],
		[1.35733652, -0.00915799, -1.1513021, -0.50559606, 0.00692167],
	],
];
const K1 = 0.206;
const K2 = 0.03;
const K3 = (1 + K1) / (1 + K2);

/** Oklab lightness to OKHSL lightness. */
const oklabToOkhslLightness = (x        )         =>
	0.5 * (K3 * x - K1 + Math.sqrt((K3 * x - K1) ** 2 + 4 * K2 * K3 * x));
/** OKHSL lightness to Oklab lightness. */
const okhslToOklabLightness = (x        )         => (x * x + K1 * x) / (K3 * (x + K2));

/** sRGB transfer function: linear to encoded channel, both 0-1. */
const linearToSrgb = (value        )         =>
	value > 0.0031308 ? 1.055 * value ** (1 / 2.4) - 0.055 : 12.92 * value;
/** Inverse sRGB transfer function: encoded to linear channel, both 0-1. */
const srgbToLinear = (value        )         => (value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4);

/** Oklab [L, a, b] to linear sRGB [r, g, b] (0-1, may leave the gamut). */
function oklabToLinearSrgb(lab        )         {
	return multiply(LMS_TO_LINEAR_SRGB, multiply(LAB_TO_LMS, lab).map((value) => value ** 3)          );
}

/** Linear sRGB [r, g, b] (0-1) to Oklab [L, a, b]. */
function linearSrgbToOklab(rgb        )         {
	return multiply(LMS_TO_LAB, multiply(LINEAR_SRGB_TO_LMS, rgb).map(Math.cbrt)          );
}

/** sRGB channels (0-255) to Oklab [L, a, b]. */
function rgbToOklab({ r, g, b }          )         {
	return linearSrgbToOklab([r / 255, g / 255, b / 255].map(srgbToLinear)          );
}

/** Linear sRGB [r, g, b] to sRGB channels (0-255, rounded), clipping out-of-gamut channels. */
function linearSrgbToRgb(linear        )           {
	const [r, g, b] = linear.map((value) => Math.round(Math.min(1, Math.max(0, linearToSrgb(value))) * 255));
	return { r, g, b };
}

/** Rate of change of each cube-root LMS component along a chroma direction (a, b). */
function lmsSlopes(a        , b        )         {
	return [LAB_TO_LMS[0], LAB_TO_LMS[1], LAB_TO_LMS[2]].map((row) => row[1] * a + row[2] * b)          ;
}

/** Largest saturation (C/L) inside sRGB for hue (a, b): polynomial fit plus one Halley step. */
function maxSaturation(a        , b        )         {
	const channel = SATURATION_FIT.findIndex(([[x, y]], index) => index === 2 || x * a + y * b > 1);
	const [k0, k1, k2, k3, k4] = SATURATION_FIT[channel][1];
	const weights = LMS_TO_LINEAR_SRGB[channel];
	const saturation = k0 + k1 * a + k2 * b + k3 * a * a + k4 * a * b;

	const slopes = lmsSlopes(a, b);
	const base = slopes.map((k) => 1 + saturation * k);
	const dot = (values          ) => values.reduce((sum, value, index) => sum + weights[index] * value, 0);
	const f = dot(base.map((value) => value ** 3));
	const f1 = dot(base.map((value, index) => 3 * slopes[index] * value ** 2));
	const f2 = dot(base.map((value, index) => 6 * slopes[index] ** 2 * value));
	return saturation - (f * f1) / (f1 * f1 - 0.5 * f * f2);
}

/** Oklab lightness and chroma of the most saturated sRGB color of hue (a, b). */
function cusp(a        , b        )                   {
	const saturation = maxSaturation(a, b);
	const lightness = Math.cbrt(1 / Math.max(...oklabToLinearSrgb([1, saturation * a, saturation * b])));
	return [lightness, lightness * saturation];
}

/** Chroma where the constant-lightness line at `lightness` leaves the sRGB gamut. */
function maxChroma(a        , b        , lightness        , [cuspL, cuspC]                  )         {
	if (lightness <= cuspL) return (cuspC * lightness) / cuspL;
	// Upper half: triangle edge, then one Halley step against each channel reaching 1.
	const t = (cuspC * (lightness - 1)) / (cuspL - 1);
	const slopes = lmsSlopes(a, b);
	const lms = slopes.map((k) => lightness + t * k);
	const cubes = lms.map((value) => value ** 3);
	const first = lms.map((value, index) => 3 * slopes[index] * value ** 2);
	const second = lms.map((value, index) => 6 * slopes[index] ** 2 * value);
	const dot = (row        , values          ) => row[0] * values[0] + row[1] * values[1] + row[2] * values[2];
	const steps = LMS_TO_LINEAR_SRGB.map((row) => {
		const f = dot(row, cubes) - 1;
		const f1 = dot(row, first);
		const f2 = dot(row, second);
		const u = f1 / (f1 * f1 - 0.5 * f * f2);
		return u >= 0 ? -f * u : Number.MAX_VALUE;
	});
	return t + Math.min(...steps);
}

/** OKHSL's chroma reference points at lightness L and hue (a, b): [c0, cMid, cMax]. */
function chromaStops(L        , a        , b        )                           {
	const peak = cusp(a, b);
	const cMax = maxChroma(a, b, L, peak);
	const k = cMax / Math.min(L * (peak[1] / peak[0]), (1 - L) * (peak[1] / (1 - peak[0])));
	const midS =
		0.11516993 +
		1 /
			(7.4477897 +
				4.1590124 * b +
				a *
					(-2.19557347 +
						1.75198401 * b +
						a * (-2.13704948 - 10.02301043 * b + a * (-4.24894561 + 5.38770819 * b + 4.69891013 * a))));
	const midT =
		0.11239642 +
		1 /
			(1.6132032 -
				0.68124379 * b +
				a *
					(0.40370612 +
						0.90148123 * b +
						a * (-0.27087943 + 0.6122399 * b + a * (0.00299215 - 0.45399568 * b - 0.14661872 * a))));
	const cMid = 0.9 * k * Math.sqrt(Math.sqrt(1 / (1 / (L * midS) ** 4 + 1 / ((1 - L) * midT) ** 4)));
	const c0 = Math.sqrt(1 / (1 / (L * 0.4) ** 2 + 1 / ((1 - L) * 0.8) ** 2));
	return [c0, cMid, cMax];
}

/**
 * Convert OKHSL to sRGB channels (0-255, rounded), clipping out-of-gamut channels.
 * @param hue Hue in degrees.
 * @param saturation Saturation, 0-1.
 * @param lightness Lightness, 0-1.
 */
function okhslToRgb(hue        , saturation        , lightness        )           {
	const L = okhslToOklabLightness(lightness);
	let lab         = [L, 0, 0];
	if (L > 0 && L < 1 && saturation > 0) {
		const angle = (2 * Math.PI * (((hue % 360) + 360) % 360)) / 360;
		const a = Math.cos(angle);
		const b = Math.sin(angle);
		const [c0, cMid, cMax] = chromaStops(L, a, b);
		// Chroma rises from 0 through cMid at s = 0.8 to cMax at s = 1.
		let chroma        ;
		if (saturation < 0.8) {
			const t = 1.25 * saturation;
			const k1 = 0.8 * c0;
			chroma = (t * k1) / (1 - (1 - k1 / cMid) * t);
		} else {
			const t = 5 * (saturation - 0.8);
			const k1 = (0.2 * cMid ** 2 * 1.25 ** 2) / c0;
			chroma = cMid + (t * k1) / (1 - (1 - k1 / (cMax - cMid)) * t);
		}
		lab = [L, chroma * a, chroma * b];
	}
	return linearSrgbToRgb(oklabToLinearSrgb(lab));
}

/**
 * Convert sRGB channels (0-255) to OKHSL.
 * @returns Hue `h` in degrees (0 for grays), saturation `s` and lightness `l` 0-1.
 */
function rgbToOkhsl(rgb          )                                      {
	const [L, labA, labB] = rgbToOklab(rgb);
	const chroma = Math.hypot(labA, labB);
	const lightness = oklabToOkhslLightness(L);
	if (chroma < 1e-9 || lightness <= 0 || lightness >= 1) return { h: 0, s: 0, l: lightness };

	const hue = ((Math.atan2(labB, labA) * 180) / Math.PI + 360) % 360;
	const [c0, cMid, cMax] = chromaStops(L, labA / chroma, labB / chroma);
	let saturation        ;
	if (chroma < cMid) {
		const k1 = 0.8 * c0;
		saturation = 0.8 * (chroma / (k1 + (1 - k1 / cMid) * chroma));
	} else {
		const k1 = (0.2 * cMid ** 2 * 1.25 ** 2) / c0;
		const offset = chroma - cMid;
		saturation = 0.8 + 0.2 * (offset / (k1 + (1 - k1 / (cMax - cMid)) * offset));
	}
	return { h: hue, s: Math.min(1, Math.max(0, saturation)), l: lightness };
}

// ===== colors.ts =====

/** A concrete color. Every color can be converted to sRGB, so color math never fails. */
                                                                   
                                                         
                                             

                                
	          
	          
	          
 

/**
 * OKHSL channels: hue in degrees, saturation and lightness 0-1. Saturation is relative to the most the
 * sRGB gamut allows at that hue and lightness, so every value is in gamut.
 */
                                
	          
	          
	          
 

                                 
	               
	              
	                 
	                    
	                  
	                        
 

                                                   
	           
	           
 

function requireFinite(value        , name        )       {
	if (!Number.isFinite(value)) throw new Error(`${name} must be finite`);
}

function indexedColor(index        )               {
	if (!Number.isInteger(index) || index < 0 || index > 255) {
		throw new Error(`ANSI color index must be an integer from 0 to 255: ${index}`);
	}
	return Object.freeze({ kind: "indexed", index });
}

function rgbColor(r        , g        , b        )                {
	for (const [name, value] of [
		["r", r],
		["g", g],
		["b", b],
	]         ) {
		requireFinite(value, name);
		if (value < 0 || value > 255) throw new Error(`${name} must be between 0 and 255: ${value}`);
	}
	return Object.freeze({ kind: "rgb", r, g, b });
}

function oklchColor(l        , c        , h        )                  {
	requireFinite(l, "l");
	requireFinite(c, "c");
	requireFinite(h, "h");
	if (l < 0 || l > 1) throw new Error(`l must be between 0 and 1: ${l}`);
	if (c < 0) throw new Error(`c must not be negative: ${c}`);
	return Object.freeze({ kind: "oklch", l, c, h: ((h % 360) + 360) % 360 });
}

const NUMBER_PATTERN = String.raw`[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?`;
const OKLCH_PATTERN = new RegExp(
	`^oklch\\(\\s*(${NUMBER_PATTERN})(%)?\\s+(${NUMBER_PATTERN})\\s+(${NUMBER_PATTERN})(?:deg)?\\s*\\)$`,
	"i",
);
const OKHSL_PATTERN = new RegExp(
	`^okhsl\\(\\s*(${NUMBER_PATTERN})(?:deg)?\\s+(${NUMBER_PATTERN})(%)?\\s+(${NUMBER_PATTERN})(%)?\\s*\\)$`,
	"i",
);

/**
 * An OKHSL color, converted to sRGB. Saturation is relative to the sRGB gamut at the hue and lightness,
 * so equal saturation looks equally colorful across hues and lightness.
 * @param h Hue in degrees.
 * @param s Saturation, 0-1.
 * @param l Lightness, 0-1.
 */
function okhslColor(h        , s        , l        )                {
	requireFinite(h, "h");
	requireFinite(s, "s");
	requireFinite(l, "l");
	if (s < 0 || s > 1) throw new Error(`s must be between 0 and 1: ${s}`);
	if (l < 0 || l > 1) throw new Error(`l must be between 0 and 1: ${l}`);
	const { r, g, b } = okhslToRgb(h, s, l);
	return rgbColor(r, g, b);
}

function colorToOkhsl(color       )                {
	return rgbToOkhsl(colorToRgb(color));
}

function parseColor(value                 )        {
	if (typeof value === "number") return indexedColor(value);

	const hex = /^#([\da-f]{3}|[\da-f]{6})$/i.exec(value);
	if (hex) {
		const digits = hex[1].length === 3 ? [...hex[1]].map((digit) => digit + digit).join("") : hex[1];
		return rgbColor(
			Number.parseInt(digits.slice(0, 2), 16),
			Number.parseInt(digits.slice(2, 4), 16),
			Number.parseInt(digits.slice(4, 6), 16),
		);
	}

	const oklch = OKLCH_PATTERN.exec(value);
	if (oklch) {
		const lightness = Number.parseFloat(oklch[1]) / (oklch[2] ? 100 : 1);
		return oklchColor(lightness, Number.parseFloat(oklch[3]), Number.parseFloat(oklch[4]));
	}

	const okhsl = OKHSL_PATTERN.exec(value);
	if (okhsl) {
		const saturation = Number.parseFloat(okhsl[2]) / (okhsl[3] ? 100 : 1);
		const lightness = Number.parseFloat(okhsl[4]) / (okhsl[5] ? 100 : 1);
		return okhslColor(Number.parseFloat(okhsl[1]), saturation, lightness);
	}

	throw new Error(`Invalid color value: ${value}`);
}

const BASIC_COLORS                      = [
	{ r: 0, g: 0, b: 0 },
	{ r: 128, g: 0, b: 0 },
	{ r: 0, g: 128, b: 0 },
	{ r: 128, g: 128, b: 0 },
	{ r: 0, g: 0, b: 128 },
	{ r: 128, g: 0, b: 128 },
	{ r: 0, g: 128, b: 128 },
	{ r: 192, g: 192, b: 192 },
	{ r: 128, g: 128, b: 128 },
	{ r: 255, g: 0, b: 0 },
	{ r: 0, g: 255, b: 0 },
	{ r: 255, g: 255, b: 0 },
	{ r: 0, g: 0, b: 255 },
	{ r: 255, g: 0, b: 255 },
	{ r: 0, g: 255, b: 255 },
	{ r: 255, g: 255, b: 255 },
];
const CUBE_VALUES = [0, 95, 135, 175, 215, 255]         ;
const GRAY_VALUES = Array.from({ length: 24 }, (_, index) => 8 + index * 10);

function indexedToRgb(index        )           {
	if (index < 16) return { ...BASIC_COLORS[index] };
	if (index < 232) {
		const cubeIndex = index - 16;
		return {
			r: CUBE_VALUES[Math.floor(cubeIndex / 36)],
			g: CUBE_VALUES[Math.floor((cubeIndex % 36) / 6)],
			b: CUBE_VALUES[cubeIndex % 6],
		};
	}
	const gray = 8 + (index - 232) * 10;
	return { r: gray, g: gray, b: gray };
}

function isInSrgbGamut(linear          )          {
	const epsilon = 1e-7;
	return linear.every((channel) => channel >= -epsilon && channel <= 1 + epsilon);
}

function oklchToRgb({ l, c, h }               )           {
	// Gamut mapping keeps the hue fixed, so its direction is computed once and scaled by chroma.
	const radians = (h * Math.PI) / 180;
	const cos = Math.cos(radians);
	const sin = Math.sin(radians);
	const atChroma = (chroma        ) => oklabToLinearSrgb([l, chroma * cos, chroma * sin]);

	const direct = atChroma(c);
	if (isInSrgbGamut(direct)) return linearSrgbToRgb(direct);

	// Reduce chroma until the color fits. The achromatic color is always in gamut, so it is the
	// fallback when no bisection step fits, e.g. `oklch(100% 0.3 150)` must map to white.
	let linear = atChroma(0);
	let low = 0;
	let high = c;
	for (let index = 0; index < 20; index++) {
		const chroma = (low + high) / 2;
		const candidate = atChroma(chroma);
		if (isInSrgbGamut(candidate)) {
			low = chroma;
			linear = candidate;
		} else {
			high = chroma;
		}
	}
	return linearSrgbToRgb(linear);
}

function colorToRgb(color       )           {
	switch (color.kind) {
		case "indexed":
			return indexedToRgb(color.index);
		case "rgb":
			return { r: color.r, g: color.g, b: color.b };
		case "oklch":
			return oklchToRgb(color);
	}
}

function colorToOklch(color       )                {
	if (color.kind === "oklch") return { l: color.l, c: color.c, h: color.h };
	const [l, a, b] = rgbToOklab(colorToRgb(color));
	return { l, c: Math.hypot(a, b), h: ((Math.atan2(b, a) * 180) / Math.PI + 360) % 360 };
}

function colorToHex(color       )         {
	const { r, g, b } = colorToRgb(color);
	const channel = (value        ) => Math.round(value).toString(16).padStart(2, "0");
	return `#${channel(r)}${channel(g)}${channel(b)}`;
}

function mixColors(first       , second       , amount        , space                = "oklch")        {
	requireFinite(amount, "amount");
	if (amount < 0 || amount > 1) throw new Error(`amount must be between 0 and 1: ${amount}`);

	if (space === "srgb") {
		const a = colorToRgb(first);
		const b = colorToRgb(second);
		return rgbColor(a.r + (b.r - a.r) * amount, a.g + (b.g - a.g) * amount, a.b + (b.b - a.b) * amount);
	}

	const a = colorToOklch(first);
	const b = colorToOklch(second);
	const firstHue = a.c < 1e-7 ? b.h : a.h;
	const secondHue = b.c < 1e-7 ? firstHue : b.h;
	const hueDelta = ((secondHue - firstHue + 540) % 360) - 180;
	return oklchColor(a.l + (b.l - a.l) * amount, a.c + (b.c - a.c) * amount, firstHue + hueDelta * amount);
}

function findClosest(values                   , target        )         {
	let closestIndex = 0;
	let closestDistance = Infinity;
	for (let index = 0; index < values.length; index++) {
		const distance = Math.abs(target - values[index]);
		if (distance < closestDistance) {
			closestIndex = index;
			closestDistance = distance;
		}
	}
	return closestIndex;
}

function colorDistance(first          , second          )         {
	const dr = first.r - second.r;
	const dg = first.g - second.g;
	const db = first.b - second.b;
	return dr * dr * 0.299 + dg * dg * 0.587 + db * db * 0.114;
}

function rgbToAnsi256(color          )         {
	const rIndex = findClosest(CUBE_VALUES, color.r);
	const gIndex = findClosest(CUBE_VALUES, color.g);
	const bIndex = findClosest(CUBE_VALUES, color.b);
	const cubeColor = { r: CUBE_VALUES[rIndex], g: CUBE_VALUES[gIndex], b: CUBE_VALUES[bIndex] };
	const cubeIndex = 16 + 36 * rIndex + 6 * gIndex + bIndex;

	const gray = Math.round(0.299 * color.r + 0.587 * color.g + 0.114 * color.b);
	const grayOffset = findClosest(GRAY_VALUES, gray);
	const grayValue = GRAY_VALUES[grayOffset];
	const spread = Math.max(color.r, color.g, color.b) - Math.min(color.r, color.g, color.b);
	if (
		spread < 10 &&
		colorDistance(color, { r: grayValue, g: grayValue, b: grayValue }) < colorDistance(color, cubeColor)
	) {
		return 232 + grayOffset;
	}
	return cubeIndex;
}

function colorAnsi(color       , mode                   , background         )         {
	if (color.kind === "indexed") return `\x1b[${background ? 48 : 38};5;${color.index}m`;

	const rgb = colorToRgb(color);
	if (mode === "truecolor") {
		return `\x1b[${background ? 48 : 38};2;${Math.round(rgb.r)};${Math.round(rgb.g)};${Math.round(rgb.b)}m`;
	}
	return `\x1b[${background ? 48 : 38};5;${rgbToAnsi256(rgb)}m`;
}

function foregroundAnsi(color       , mode                   )         {
	return colorAnsi(color, mode, false);
}

function backgroundAnsi(color       , mode                   )         {
	return colorAnsi(color, mode, true);
}

function styleText(text        , options           , mode                   )         {
	return styleTextWithAnsi(
		text,
		options.fg && foregroundAnsi(options.fg, mode),
		options.bg && backgroundAnsi(options.bg, mode),
		options,
	);
}

/**
 * Like `styleText()`, but with precomputed color escape sequences, e.g. cached theme colors.
 * Colors in `options` are ignored.
 */
function styleTextWithAnsi(
	text        ,
	fgAnsi                    ,
	bgAnsi                    ,
	options                ,
)         {
	// Resets are prepended so they close in reverse order of the opening sequences.
	let prefix = "";
	let suffix = "";
	if (fgAnsi) {
		prefix += fgAnsi;
		suffix = "\x1b[39m";
	}
	if (bgAnsi) {
		prefix += bgAnsi;
		suffix = `\x1b[49m${suffix}`;
	}
	if (options.bold) prefix += "\x1b[1m";
	if (options.dim) prefix += "\x1b[2m";
	if (options.bold || options.dim) suffix = `\x1b[22m${suffix}`;
	if (options.italic) {
		prefix += "\x1b[3m";
		suffix = `\x1b[23m${suffix}`;
	}
	if (options.underline) {
		prefix += "\x1b[4m";
		suffix = `\x1b[24m${suffix}`;
	}
	if (options.inverse) {
		prefix += "\x1b[7m";
		suffix = `\x1b[27m${suffix}`;
	}
	if (options.strikethrough) {
		prefix += "\x1b[9m";
		suffix = `\x1b[29m${suffix}`;
	}
	return `${prefix}${text}${suffix}`;
}

// ===== components/stack.ts =====


function isStackEntry(child            )                      {
	return !("render" in child);
}

function normalizeSize(value                    , fallback        )         {
	return value === undefined || !Number.isFinite(value) ? fallback : Math.max(0, Math.floor(value));
}

         class Stack extends Container {
	                   entries                     = [];
	                   gap        ;
	                   align                                        ;
	                                                            

	constructor(children               = [], options               = {}) {
		super();
		this.gap = normalizeSize(options.gap, 0);
		this.align = options.align ?? "stretch";
		for (const child of children) {
			if (isStackEntry(child)) this.addChild(child.component, child);
			else this.addChild(child);
		}
	}

	         addChild(component           , options                    = {})       {
		super.addChild(component);
		this.entries.push({
			component,
			...(options.basis === undefined ? {} : { basis: options.basis }),
			...(options.grow === undefined ? {} : { grow: normalizeSize(options.grow, 0) }),
			...(options.shrink === undefined ? {} : { shrink: normalizeSize(options.shrink, 1) }),
			...(options.minSize === undefined ? {} : { minSize: normalizeSize(options.minSize, 0) }),
			...(options.maxSize === undefined ? {} : { maxSize: normalizeSize(options.maxSize, Number.MAX_SAFE_INTEGER) }),
			...(options.visible === undefined ? {} : { visible: options.visible }),
		});
	}

	         removeChild(component           )       {
		super.removeChild(component);
		const index = this.entries.findIndex((entry) => entry.component === component);
		if (index !== -1) this.entries.splice(index, 1);
	}

	         clear()       {
		super.clear();
		this.entries.length = 0;
	}

}

function visibleStackEntries(
	entries                             ,
	viewport                ,
)                     {
	return entries.filter((entry) => entry.visible?.(viewport) ?? true);
}

function clampSize(size        , entry                  )         {
	const min = Math.max(0, Math.floor(entry.minSize ?? 0));
	const max = Math.max(min, Math.floor(entry.maxSize ?? Number.MAX_SAFE_INTEGER));
	return Math.max(min, Math.min(max, Math.max(0, Math.floor(size))));
}

function distribute(
	sizes          ,
	entries                             ,
	amount        ,
	mode                   ,
)       {
	let remaining = amount;
	while (remaining > 0) {
		const candidates = entries
			.map((entry, index) => ({ entry, index }))
			.filter(({ entry, index }) => {
				if (mode === "grow") {
					return (entry.grow ?? 0) > 0 && sizes[index]  < (entry.maxSize ?? Number.MAX_SAFE_INTEGER);
				}
				return (entry.shrink ?? 1) > 0 && sizes[index]  > (entry.minSize ?? 0);
			});
		if (candidates.length === 0) return;

		const totalWeight = candidates.reduce((sum, { entry, index }) => {
			return sum + (mode === "grow" ? (entry.grow ?? 0) : (entry.shrink ?? 1) * Math.max(1, sizes[index] ));
		}, 0);
		let distributed = 0;
		for (const { entry, index } of candidates) {
			if (remaining <= 0) break;
			const weight = mode === "grow" ? (entry.grow ?? 0) : (entry.shrink ?? 1) * Math.max(1, sizes[index] );
			const proposed = Math.max(1, Math.floor((remaining * weight) / totalWeight));
			const capacity =
				mode === "grow"
					? (entry.maxSize ?? Number.MAX_SAFE_INTEGER) - sizes[index] 
					: sizes[index]  - (entry.minSize ?? 0);
			const delta = Math.min(remaining, proposed, capacity);
			if (delta <= 0) continue;
			sizes[index] = sizes[index]  + (mode === "grow" ? delta : -delta);
			remaining -= delta;
			distributed += delta;
		}
		if (distributed === 0) return;
	}
}

function allocateStackSizes(
	entries                             ,
	intrinsicSizes                   ,
	availableSize                    ,
	gap        ,
)           {
	const sizes = entries.map((entry, index) =>
		clampSize(
			entry.basis === undefined || entry.basis === "auto" ? (intrinsicSizes[index] ?? 0) : entry.basis,
			entry,
		),
	);
	if (availableSize === undefined) return sizes;

	const contentSize = Math.max(0, Math.floor(availableSize) - Math.max(0, entries.length - 1) * gap);
	const total = sizes.reduce((sum, size) => sum + size, 0);
	if (total < contentSize) distribute(sizes, entries, contentSize - total, "grow");
	else if (total > contentSize) distribute(sizes, entries, total - contentSize, "shrink");
	return sizes;
}

// ===== components/h-stack.ts =====



class HStack extends Stack {
	                   layoutType = "hstack"         ;

	constructor(children               = [], options               = {}) {
		super(children, options);
	}

	         render(width        )           {
		const safeWidth = Math.max(1, width);
		const viewport = { width: safeWidth, height: Number.MAX_SAFE_INTEGER };
		const entries = visibleStackEntries(this.entries, viewport);
		if (entries.length === 0) return [];

		const intrinsicWidths = entries.map((entry) => {
			const lines = entry.component.render(safeWidth);
			return lines.reduce((max, line) => Math.max(max, __pi_sdk_visible_width(line)), 0);
		});
		const widths = allocateStackSizes(entries, intrinsicWidths, safeWidth, this.gap);
		const rendered = entries.map((entry, index) =>
			widths[index] === 0 ? [] : entry.component.render(widths[index] ),
		);
		const height = rendered.reduce((max, lines) => Math.max(max, lines.length), 0);
		const result = Array.from({ length: height }, () => "");
		let x = 0;
		for (let index = 0; index < rendered.length; index++) {
			const lines = rendered[index] ;
			const childWidth = widths[index] ;
			let offset = 0;
			if (this.align === "center") offset = Math.floor((height - lines.length) / 2);
			else if (this.align === "end") offset = height - lines.length;
			for (let row = 0; row < lines.length; row++) {
				const target = row + offset;
				if (target < 0 || target >= result.length) continue;
				result[target] = __pi_sdk_composite_tui_line(result[target] , lines[row] , x, childWidth, safeWidth);
			}
			x += childWidth + this.gap;
		}
		return result;
	}
}

// ===== components/v-stack.ts =====

class VStack extends Stack {
	                   layoutType = "vstack"         ;

	constructor(children               = [], options               = {}) {
		super(children, options);
	}

	         render(width        )           {
		const viewport = { width: Math.max(1, width), height: Number.MAX_SAFE_INTEGER };
		const entries = visibleStackEntries(this.entries, viewport);
		const rendered = entries.map((entry) => entry.component.render(viewport.width));
		const sizes = allocateStackSizes(
			entries,
			rendered.map((lines) => lines.length),
			undefined,
			this.gap,
		);
		const lines           = [];
		for (let index = 0; index < entries.length; index++) {
			if (index > 0) {
				for (let gap = 0; gap < this.gap; gap++) lines.push("");
			}
			const childLines = rendered[index] .slice(0, sizes[index]);
			lines.push(...childLines);
			for (let padding = childLines.length; padding < sizes[index] ; padding++) lines.push("");
		}
		return lines;
	}
}

                                                                                          

// ===== components/scroll-view.ts =====


class ScrollView extends Container {
	                 child           ;
	         followEnd         ;
	         primary         ;
	         overscroll                     ;
	         scrollbarTrackStyle                          ;
	         scrollbarThumbStyle                          ;
	        currentScrollbar                     ;
	                 scrollbarHideDelayMs        ;
	        currentScrollTop = 0;
	        contentHeight = 0;
	        currentViewportHeight = 0;
	        followingEnd         ;
	        followSuppressedAtEnd = false;
	        requestRenderCallback                          ;
	        transientScrollbarVisible = false;
	        scrollbarActive = false;
	        scrollbarHideTimer                            ;

	constructor(component           , options                    = {}) {
		super();
		if (options.axis !== undefined && options.axis !== "vertical") {
			throw new Error(`Unsupported ScrollView axis: ${options.axis}`);
		}
		this.child = component;
		this.children.push(component);
		this.followEnd = (options.follow ?? "none") === "end";
		this.followingEnd = this.followEnd;
		this.primary = options.primary ?? false;
		this.overscroll = options.overscroll ?? "chain";
		this.currentScrollbar = options.scrollbar ?? "hidden";
		this.scrollbarTrackStyle = options.scrollbarTrackStyle ?? ((text) => `\x1b[90m${text}\x1b[39m`);
		this.scrollbarThumbStyle = options.scrollbarThumbStyle ?? ((text) => `\x1b[37m${text}\x1b[39m`);
		this.scrollbarHideDelayMs = Math.max(0, Math.floor(options.scrollbarHideDelayMs ?? 1000));
	}

	get scrollTop()         {
		return this.currentScrollTop;
	}

	get isFollowingEnd()          {
		return this.followingEnd;
	}

	get viewportHeight()         {
		return this.currentViewportHeight;
	}

	get scrollbar()                      {
		return this.currentScrollbar;
	}

	get isScrollbarVisible()          {
		if (this.scrollbar === "always") return this.currentViewportHeight > 0;
		return (
			this.scrollbar === "auto" && this.contentHeight > this.currentViewportHeight && this.transientScrollbarVisible
		);
	}

	get isScrollbarActive()          {
		return this.scrollbarActive;
	}

	setScrollbar(scrollbar                     )       {
		if (scrollbar === this.currentScrollbar) return;
		this.currentScrollbar = scrollbar;
		if (scrollbar !== "auto") this.hideTransientScrollbar();
		else if (this.scrollbarActive) this.markScrollbarActivity();
		this.requestRenderCallback?.();
	}

	getContentWidth(width        )         {
		return this.scrollbar === "always" && width > 1 ? width - 1 : width;
	}

	        markScrollbarActivity()       {
		if (this.scrollbar !== "auto" || this.contentHeight <= this.currentViewportHeight) return;
		this.transientScrollbarVisible = true;
		if (this.scrollbarHideTimer) {
			clearTimeout(this.scrollbarHideTimer);
			this.scrollbarHideTimer = undefined;
		}
		if (this.scrollbarActive) return;
		this.scrollbarHideTimer = setTimeout(() => {
			this.scrollbarHideTimer = undefined;
			this.transientScrollbarVisible = false;
			this.requestRenderCallback?.();
		}, this.scrollbarHideDelayMs);
		if (typeof this.scrollbarHideTimer.unref === "function") this.scrollbarHideTimer.unref();
	}

	        hideTransientScrollbar()       {
		this.transientScrollbarVisible = false;
		if (!this.scrollbarHideTimer) return;
		clearTimeout(this.scrollbarHideTimer);
		this.scrollbarHideTimer = undefined;
	}

	setScrollbarActive(active         )       {
		if (active === this.scrollbarActive) return;
		this.scrollbarActive = active;
		this.markScrollbarActivity();
		this.requestRenderCallback?.();
	}

	scrollTo(scrollTop        , options                            = {})       {
		const requested = Number.isFinite(scrollTop) ? Math.trunc(scrollTop) : this.currentScrollTop;
		const maxScrollTop = Math.max(0, this.contentHeight - this.currentViewportHeight);
		const next = Math.max(0, Math.min(maxScrollTop, requested));
		const nextFollowSuppressedAtEnd = options.disableFollow === true && next === maxScrollTop;
		const nextFollowingEnd = !nextFollowSuppressedAtEnd && this.followEnd && next === maxScrollTop;
		if (
			next === this.currentScrollTop &&
			nextFollowingEnd === this.followingEnd &&
			nextFollowSuppressedAtEnd === this.followSuppressedAtEnd
		) {
			return;
		}
		const moved = next !== this.currentScrollTop;
		this.currentScrollTop = next;
		this.followingEnd = nextFollowingEnd;
		this.followSuppressedAtEnd = nextFollowSuppressedAtEnd;
		if (moved) this.markScrollbarActivity();
		this.requestRenderCallback?.();
	}

	scrollBy(lines        )         {
		const requested = Number.isFinite(lines) ? Math.trunc(lines) : 0;
		if (requested === 0) return 0;
		const maxScrollTop = Math.max(0, this.contentHeight - this.currentViewportHeight);
		const start = this.followingEnd ? maxScrollTop : this.currentScrollTop;
		const next = Math.max(0, Math.min(maxScrollTop, start + requested));
		const moved = next - start;
		const wasFollowingEnd = this.followingEnd;
		this.currentScrollTop = next;
		this.followingEnd = this.followEnd && next === maxScrollTop;
		this.followSuppressedAtEnd = false;
		if (moved !== 0) this.markScrollbarActivity();
		if (moved !== 0 || this.followingEnd !== wasFollowingEnd) this.requestRenderCallback?.();
		return requested - moved;
	}

	scrollToStart()       {
		const changed =
			this.currentScrollTop !== 0 ||
			this.followingEnd !== (this.followEnd && this.contentHeight <= this.currentViewportHeight);
		this.currentScrollTop = 0;
		this.followingEnd = this.followEnd && this.contentHeight <= this.currentViewportHeight;
		this.followSuppressedAtEnd = false;
		if (changed) {
			this.markScrollbarActivity();
			this.requestRenderCallback?.();
		}
	}

	scrollToEnd()       {
		const next = Math.max(0, this.contentHeight - this.currentViewportHeight);
		const changed = this.currentScrollTop !== next || this.followingEnd !== this.followEnd;
		this.currentScrollTop = next;
		this.followingEnd = this.followEnd;
		this.followSuppressedAtEnd = false;
		if (changed) {
			this.markScrollbarActivity();
			this.requestRenderCallback?.();
		}
	}

	updateLayout(contentHeight        , viewportHeight        , requestRender            )       {
		this.contentHeight = Math.max(0, Math.floor(contentHeight));
		this.currentViewportHeight = Math.max(0, Math.floor(viewportHeight));
		this.requestRenderCallback = requestRender;
		const maxScrollTop = Math.max(0, this.contentHeight - this.currentViewportHeight);
		if (this.followingEnd) this.currentScrollTop = maxScrollTop;
		else this.currentScrollTop = Math.max(0, Math.min(this.currentScrollTop, maxScrollTop));
		if (this.currentScrollTop < maxScrollTop) this.followSuppressedAtEnd = false;
		if (this.followEnd && this.currentScrollTop === maxScrollTop && !this.followSuppressedAtEnd) {
			this.followingEnd = true;
		}
		if (this.contentHeight <= this.currentViewportHeight) this.hideTransientScrollbar();
	}

	         addChild(_component           )       {
		throw new Error("ScrollView has exactly one child");
	}

	         removeChild(_component           )       {
		throw new Error("ScrollView child cannot be removed");
	}

	         clear()       {
		throw new Error("ScrollView child cannot be cleared");
	}

	         render(width        )           {
		const contentWidth = this.getContentWidth(width);
		const lines = this.child.render(contentWidth);
		return contentWidth === width ? lines : lines.map((line) => `${line} `);
	}

}

return { indexedColor, rgbColor, oklchColor, okhslColor, parseColor, colorToRgb, colorToOklch, colorToOkhsl, colorToHex, mixColors, foregroundAnsi, backgroundAnsi, styleText, styleTextWithAnsi, oklabToOkhslLightness, HStack, VStack, ScrollView };
})();

// -- remaining `@earendil-works/pi-tui` exports an extension can import ---------
//
// Pure-JS or host-owned names added so a TS extension that imports them links.
// What is *not* here and why:
//
//   * `Marked` / `Token` / `Tokens` re-export the `marked` library's token tree;
//     the `Markdown` shim is a line-oriented subset and has no tree to expose.
//   * `StdinBuffer`, `TUI`, `TuiAltScreen`, `TuiMainScreen`, `ProcessTerminal`
//     are *hosts*: they own the terminal. The pi extension host owns it in Rust,
//     so constructing one from an extension is an error with that explanation
//     (the names exist so `import { TUI }` and `instanceof` checks link).

const __PI_SEGMENT_RESET = "\u001b[0m\u001b]8;;\u0007";

/**
 * Pure-JS column slice for hosts without the text toolkit: keeps every escape
 * sequence up to the end of the range (so styles stay active) and only the
 * characters whose cells fall inside `[start, start + length)`.
 */
function __pi_sdk_slice_columns(line, start, length) {
  const end = start + length;
  const ansi = /\u001b\[[0-9;?]*[ -\/]*[@-~]|\u001b\](?:[^\u0007\u001b]|\u001b(?!\\))*(?:\u0007|\u001b\\)/y;
  let out = "";
  let col = 0;
  let i = 0;
  while (i < line.length) {
    ansi.lastIndex = i;
    const match = ansi.exec(line);
    if (match) {
      if (col < end) out += match[0];
      i += match[0].length;
      continue;
    }
    const ch = String.fromCodePoint(line.codePointAt(i));
    const width = __pi_sdk_visible_width(ch);
    if (col >= start && col + width <= end) out += ch;
    col += width;
    i += ch.length;
  }
  return out;
}

/** Composite `overlayLine` into `baseLine` at `startCol` (`tui.ts:426`), minus the image-line special case. */
function __pi_sdk_composite_tui_line(baseLine, overlayLine, startCol, overlayWidth, totalWidth) {
  const slice = (line, start, length) =>
    typeof globalThis.host_sdk_slice_by_column === "function"
      ? __pi_sdk_pi_tui.sliceByColumn(String(line), start, length, true)
      : __pi_sdk_slice_columns(String(line), start, length);
  const afterStart = startCol + overlayWidth;
  const before = slice(baseLine, 0, startCol);
  const overlay = slice(overlayLine, 0, overlayWidth);
  const after = slice(baseLine, afterStart, Math.max(0, totalWidth - afterStart));
  const beforeWidth = __pi_sdk_visible_width(before);
  const overlayVisible = __pi_sdk_visible_width(overlay);
  const afterWidth = __pi_sdk_visible_width(after);
  const beforePad = Math.max(0, startCol - beforeWidth);
  const overlayPad = Math.max(0, overlayWidth - overlayVisible);
  const actualBefore = Math.max(startCol, beforeWidth);
  const actualOverlay = Math.max(overlayWidth, overlayVisible);
  const afterPad = Math.max(0, Math.max(0, totalWidth - actualBefore - actualOverlay) - afterWidth);
  const result =
    before + " ".repeat(beforePad) + __PI_SEGMENT_RESET + overlay + " ".repeat(overlayPad) +
    __PI_SEGMENT_RESET + after + " ".repeat(afterPad);
  return __pi_sdk_visible_width(result) <= totalWidth ? result : slice(result, 0, totalWidth);
}

/** Whether `data` matches a keybinding id, falling back to the TUI defaults when the host has no table. */
function __pi_sdk_kb_matches(data, id) {
  const keys = __pi_keybinding_host(id);
  const effective = keys !== null ? keys : id === "tui.select.cancel" ? ["escape", "ctrl+c"] : [];
  for (const key of effective) if (__pi_sdk_matches_key(data, key)) return true;
  return false;
}

/** `getKeybindings()`: the read half of the host's `KeybindingsManager`. */
function __pi_sdk_get_keybindings() {
  return Object.freeze({
    matches: (data, id) => __pi_sdk_kb_matches(data, id),
    getKeys: (id) => __pi_keybinding_host(id) ?? [],
  });
}

/** `CancellableLoader`: a `Loader` Escape (`tui.select.cancel`) aborts (`cancellable-loader.ts`). */
class CancellableLoader extends Loader {
  constructor(tui, spinnerColor, messageColor, message) {
    super(tui, spinnerColor, messageColor, message);
    this.abortController = new AbortController();
    this.onAbort = undefined;
  }
  get signal() {
    return this.abortController.signal;
  }
  get aborted() {
    return this.abortController.signal.aborted;
  }
  handleInput(data) {
    if (__pi_sdk_kb_matches(data, "tui.select.cancel")) {
      this.abortController.abort();
      if (typeof this.onAbort === "function") this.onAbort();
    }
  }
  dispose() {
    if (typeof this.stop === "function") this.stop();
  }
}

/** PNG `{ widthPx, heightPx }` from base64 data, or `null` (the IHDR chunk sits in the first 24 bytes). */
function __pi_sdk_png_dimensions(base64Data) {
  try {
    const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const head = String(base64Data).slice(0, 36).replace(/=+$/, "");
    const bytes = [];
    let bits = 0;
    let value = 0;
    for (const ch of head) {
      const index = alphabet.indexOf(ch);
      if (index < 0) return null;
      value = (value << 6) | index;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        bytes.push((value >> bits) & 0xff);
      }
    }
    const signature = [0x89, 0x50, 0x4e, 0x47];
    if (bytes.length < 24 || signature.some((byte, i) => bytes[i] !== byte)) return null;
    const be32 = (o) => ((bytes[o] << 24) | (bytes[o + 1] << 16) | (bytes[o + 2] << 8) | bytes[o + 3]) >>> 0;
    return { widthPx: be32(16), heightPx: be32(20) };
  } catch (_error) {
    return null;
  }
}

let __pi_sdk_image_transcoder = undefined;

/**
 * `Image`: the text fallback only. A region's lines pass through the host's
 * styled-line parser, which cannot carry a kitty / iTerm2 graphics sequence, so
 * the component always renders upstream's `imageFallback` row.
 */
class Image {
  constructor(base64Data, mimeType, theme, options, dimensions) {
    this.base64Data = String(base64Data);
    this.mimeType = String(mimeType);
    this.theme = theme || { fallbackColor: __pi_sdk_identity };
    this.options = options || {};
    this.dimensions =
      dimensions || __pi_sdk_png_dimensions(this.base64Data) || { widthPx: 800, heightPx: 600 };
    this.imageId = this.options.imageId;
  }
  getImageId() {
    return this.imageId;
  }
  invalidate() {}
  render(width) {
    const parts = [];
    if (this.options.filename) parts.push(String(this.options.filename));
    parts.push("[" + this.mimeType + "]");
    parts.push(this.dimensions.widthPx + "x" + this.dimensions.heightPx);
    const fallback = "[Image: " + parts.join(" ") + "]";
    return [__pi_sdk_truncate_to_width(this.theme.fallbackColor(fallback), Math.max(1, Math.floor(Number(width) || 1)))];
  }
}

function __pi_sdk_host_owned_class(name) {
  const host = class {
    constructor() {
      const error = new Error(
        name + " is owned by the pi host (it drives the terminal from Rust); an extension " +
          "receives a TUI through ctx.ui.custom(factory) instead of constructing one.",
      );
      error.code = "ERR_PI_SDK_HOST_OWNED";
      error.specifier = "@earendil-works/pi-tui";
      error.exportName = name;
      throw error;
    }
  };
  Object.defineProperty(host, "name", { value: name });
  return host;
}

/** `getOsc8LinkAtColumn(line, column)` (`utils.ts:359`): the OSC 8 URL active at a display column. */
function __pi_sdk_get_osc8_link_at_column(line, column) {
  let activeUrl;
  let currentCol = 0;
  const text = String(line);
  const ansi = /\u001b\[[0-9;?]*[ -\/]*[@-~]|\u001b\](?:[^\u0007\u001b]|\u001b(?!\\))*(?:\u0007|\u001b\\)/y;
  let i = 0;
  while (i < text.length) {
    ansi.lastIndex = i;
    const match = ansi.exec(text);
    if (match) {
      const link = /^\u001b\]8;[^;]*;([^\u0007\u001b]*)(?:\u0007|\u001b\\)$/.exec(match[0]);
      if (link) activeUrl = link[1] || undefined;
      i += match[0].length;
      continue;
    }
    const cp = text.codePointAt(i);
    const ch = String.fromCodePoint(cp);
    const width = ch === "\t" ? 3 : __pi_sdk_visible_width(ch);
    if (column >= currentCol && column < currentCol + width) return activeUrl;
    currentCol += width;
    i += ch.length;
  }
  return undefined;
}

/** `formatProgramStatus(status)` (OSC 7501, `program-status.ts:46`). */
function __pi_sdk_format_program_status(status) {
  const pairs = ["state=" + status.state];
  if (status.app !== undefined && /^[A-Za-z0-9_.+-]{1,32}$/.test(status.app)) pairs.push("app=" + status.app);
  if (status.state === "blocked" && status.kind) pairs.push("kind=" + status.kind);
  let message = String(status.message === undefined ? "" : status.message)
    .replace(/[\u0000-\u001f\u007f-\u009f]+/g, " ")
    .trim();
  const byteLength = (text) => globalThis.Buffer.byteLength(text, "utf8");
  if (byteLength(message) > 2048) {
    let bytes = 0;
    let end = 0;
    for (const char of message) {
      const size = byteLength(char);
      if (bytes + size > 2048) break;
      bytes += size;
      end += char.length;
    }
    message = message.slice(0, end);
  }
  if (message) pairs.push("msg=" + globalThis.Buffer.from(message, "utf8").toString("base64"));
  return "\u001b]7501;" + pairs.join(":") + "\u001b\\";
}

const __pi_sdk_pi_tui = __pi_sdk_module("@earendil-works/pi-tui", {
  MouseRegion: __pi_sdk_MouseRegion,
  CancellableLoader: CancellableLoader,
  HStack: __pi_sdk_colors_layout.HStack,
  VStack: __pi_sdk_colors_layout.VStack,
  ScrollView: __pi_sdk_colors_layout.ScrollView,
  Image: Image,
  setImageTranscoder: function (transcoder) {
    __pi_sdk_image_transcoder = typeof transcoder === "function" ? transcoder : undefined;
  },
  backgroundAnsi: __pi_sdk_colors_layout.backgroundAnsi,
  foregroundAnsi: __pi_sdk_colors_layout.foregroundAnsi,
  colorToHex: __pi_sdk_colors_layout.colorToHex,
  colorToOkhsl: __pi_sdk_colors_layout.colorToOkhsl,
  colorToOklch: __pi_sdk_colors_layout.colorToOklch,
  colorToRgb: __pi_sdk_colors_layout.colorToRgb,
  indexedColor: __pi_sdk_colors_layout.indexedColor,
  mixColors: __pi_sdk_colors_layout.mixColors,
  okhslColor: __pi_sdk_colors_layout.okhslColor,
  oklchColor: __pi_sdk_colors_layout.oklchColor,
  parseColor: __pi_sdk_colors_layout.parseColor,
  rgbColor: __pi_sdk_colors_layout.rgbColor,
  styleText: __pi_sdk_colors_layout.styleText,
  styleTextWithAnsi: __pi_sdk_colors_layout.styleTextWithAnsi,
  oklabToOkhslLightness: __pi_sdk_colors_layout.oklabToOkhslLightness,
  compositeTuiLine: __pi_sdk_composite_tui_line,
  getKeybindings: __pi_sdk_get_keybindings,
  getOsc8LinkAtColumn: __pi_sdk_get_osc8_link_at_column,
  formatProgramStatus: __pi_sdk_format_program_status,
  isViewportTUI: function (tui) {
    return tui !== null && tui !== undefined && Object(tui)[Symbol.for("@earendil-works/pi-tui/viewport-tui")] === true;
  },
  TUI: __pi_sdk_host_owned_class("TUI"),
  TuiAltScreen: __pi_sdk_host_owned_class("TuiAltScreen"),
  TuiMainScreen: __pi_sdk_host_owned_class("TuiMainScreen"),
  ProcessTerminal: __pi_sdk_host_owned_class("ProcessTerminal"),
  StdinBuffer: __pi_sdk_host_owned_class("StdinBuffer"),
  decodeKittyPrintable: __pi_sdk_decode_kitty_printable,
  isKittyProtocolActive: __pi_sdk_is_kitty_protocol_active,
  setKittyProtocolActive: __pi_sdk_set_kitty_protocol_active,
  Box: Box,
  CURSOR_MARKER: __pi_sdk_cursor_marker,
  renderFakeCursor: __pi_sdk_render_fake_cursor,
  Container: Container,
  CustomEditor: CustomEditor,
  Editor: Editor,
  Input: Input,
  Key: __pi_sdk_Key,
  Loader: Loader,
  Markdown: Markdown,
  SelectList: SelectList,
  SettingsList: SettingsList,
  Spacer: Spacer,
  Text: Text,
  TruncatedText: TruncatedText,
  fuzzyFilter: __pi_sdk_fuzzy_filter,
  fuzzyMatch: __pi_sdk_fuzzy_match,
  getMarkdownTheme: __pi_sdk_default_markdown_theme,
  getSelectListTheme: __pi_sdk_default_select_list_theme,
  getSettingsListTheme: __pi_sdk_default_settings_list_theme,
  hyperlink: __pi_sdk_hyperlink,
  // `isFocusable` is upstream's structural type guard
  // (`component !== null && "focused" in component`,
  // `packages/tui/src/tui.ts:158`), and it is deliberately *not* routed
  // through `host_sdk_slice_by_column` and friends: the operand is a live
  // JavaScript object, so a property probe has to happen on this side of the
  // bridge. Marshalling it to Rust and back would buy nothing.
  //
  // `Object(component)` boxes a primitive where upstream's `in` would throw a
  // TypeError. The answer is the same `false` for the two values a caller can
  // actually pass (a component, or `null`), and a primitive is a caller bug
  // that should not become a crash inside a type guard.
  isFocusable: function (component) {
    return component !== null && component !== undefined && "focused" in Object(component);
  },
  isKeyRelease: function (data) {
    return __pi_sdk_is_event(data, "3");
  },
  isKeyRepeat: function (data) {
    return __pi_sdk_is_event(data, "2");
  },
  matchesKey: __pi_sdk_matches_key,
  parseKey: __pi_sdk_parse_key,
  // `sliceByColumn(line, startCol, length, strict?)`
  // (`packages/tui/src/utils.ts:1206`). The Rust side is
  // `pi_tui::utils::segments::slice_with_width`, which keeps the ANSI
  // sequences active inside the range and the ones that preceded it, and
  // segments by grapheme cluster so an emoji is never cut in half. The
  // `util::slice_by_column` of the same name in `pi-tui` is a different
  // function: it strips ANSI first and takes an end column rather than a
  // length, so it is not the one upstream exports.
  sliceByColumn: __pi_sdk_host_fn(
    "@earendil-works/pi-tui",
    "sliceByColumn",
    "host_sdk_slice_by_column",
    "the host did not inject a text toolkit, so a rendered line cannot be cut " +
      "to a cell range without losing its styling. Embedders wire it through " +
      "HostOptions::with_sdk_toolkit.",
  ),
  stripTerminalSequences: __pi_sdk_strip_terminal_sequences,
  truncateToWidth: __pi_sdk_truncate_to_width,
  visibleWidth: __pi_sdk_visible_width,
  wrapTextWithAnsi: __pi_sdk_wrap_text,
}, {
  Marked:
    "upstream re-exports the `marked` library, whose token tree the Rust host does not carry: " +
    "the `Markdown` component is a line-oriented renderer with no token tree to hand out.",
});

// ---------------------------------------------------------------------------
// The session stack — `AgentSession` and `createAgentSession`.
//
// Upstream's `createAgentSession` (`packages/coding-agent/src/core/sdk.ts:174`)
// is what an extension reaches for when it wants a model-backed agent of its
// own, and two installed packages do exactly that: `pi-goal-x`'s
// `goal-auditor.ts` builds a read-only auditor to review a finished run, and
// `@quintinshaw/pi-dynamic-workflows` builds one per workflow child. Both were
// failing to link on the name.
//
// The split of work is the one the whole prelude uses, applied one level up:
//
//   * the agent is the `class Agent` below — `pi_agent_core::Agent` on a tokio
//     task — so a nested session runs the real model loop, and its built-ins
//     reach the same `host_builtin_tool` bridge the parent uses. Nothing about
//     the loop is re-implemented here;
//   * the session is the part JS owns, because every piece of it is `node:fs`
//     plus a fold: the entry tree (`SessionManager`, ported whole), the tool
//     registry and its active set, the event fold, and the two statistics.
//
// Named gaps, each because the host owns the piece:
//
//   * auto-compaction and branch summarisation — the outer session's settings
//     govern the outer session, and a nested session that compacted itself
//     would write compaction entries its caller never asked for;
//   * retry-on-error around a turn (`auto_retry_start` / `auto_retry_end`) —
//     the retry budget is a property of the loop the host drives;
//   * the system prompt is taken from the resource loader and appended to,
//     not rebuilt from skills and context files, which is a resource-loader
//     round trip the host does once per process;
//   * `extensionRunner` has no handlers. The host loads extensions in Rust and
//     hands the *outer* session its set; a nested session's extension set is
//     empty, so `emit` resolves with no result, which is what upstream's own
//     empty-runner path does.
// ---------------------------------------------------------------------------

/** `defaultActiveToolNames` (`core/sdk.ts:186`), used when nothing narrows it. */
const __PI_DEFAULT_ACTIVE_TOOL_NAMES = ["read", "bash", "edit", "write"];

/** `DEFAULT_THINKING_LEVEL` (`core/defaults.ts:3`). */
const __PI_DEFAULT_THINKING_LEVEL = "medium";

/**
 * The built-in tools a session may hold, in upstream's registry order.
 *
 * A name is skipped unless the host actually defines it, so an embedder that
 * wired no `host_builtin_tool_definition` gets an empty tool set rather than
 * seven entries that fail at the first call.
 */
const __PI_SESSION_BUILTIN_TOOL_NAMES = ["read", "bash", "edit", "write", "find", "grep", "ls"];

/** A settings getter, or `undefined` when the manager is absent or older. */
function __pi_session_setting(manager, method) {
  return manager && typeof manager[method] === "function" ? manager[method]() : undefined;
}

/**
 * Normalise one tool into the entry `__pi_run_tool_entry` dispatches on.
 *
 * Two shapes reach here. An entry that already has `_exec` passes through
 * untouched — that is the `_pi.tools` form a `pi.registerTool` registration
 * produces. Everything else is an upstream `ToolDefinition` (`defineTool`,
 * `createReadTool`, a workflow's `structured_output`) whose `execute` is
 * positional — `(toolCallId, params, signal, onUpdate)` — which is exactly what
 * the shim's built-ins already accept under their string-first-arg convention,
 * so one call site serves both.
 */
function __pi_session_tool_entry(tool) {
  if (!tool || typeof tool !== "object" || typeof tool.name !== "string" || tool.name === "") {
    return null;
  }
  if (typeof tool._exec === "function") return tool;
  if (typeof tool.execute !== "function") return null;
  const execute = tool.execute;
  return {
    name: tool.name,
    label: typeof tool.label === "string" ? tool.label : tool.name,
    description: typeof tool.description === "string" ? tool.description : "",
    parameters:
      tool.parameters && typeof tool.parameters === "object" ? tool.parameters : { type: "object" },
    metadata: tool.metadata,
    executionMode: tool.executionMode,
    promptSnippet: tool.promptSnippet,
    promptGuidelines: tool.promptGuidelines,
    _exec: function (toolCallId, args, signal, onUpdate, ctx) {
      return execute(toolCallId, args, signal, onUpdate, ctx);
    },
  };
}

class AgentSession {
  constructor(options) {
    const opts = options || {};
    this.cwd =
      opts.cwd === undefined || opts.cwd === null
        ? globalThis.process.cwd()
        : String(opts.cwd);
    this.agentDir = opts.agentDir;
    this.agentId = opts.agentId;
    this.sessionManager = opts.sessionManager;
    this.settingsManager = opts.settingsManager;
    this.modelRegistry = opts.modelRegistry || makeModelRegistry();
    this.scopedModels = opts.scopedModels || {};
    this.allowedToolNames = Array.isArray(opts.allowedToolNames) ? opts.allowedToolNames : undefined;
    this.model = opts.model;
    this.thinkingLevel =
      opts.thinkingLevel === undefined ? __PI_DEFAULT_THINKING_LEVEL : opts.thinkingLevel;
    this.steeringMode =
      opts.steeringMode || __pi_session_setting(this.settingsManager, "getSteeringMode") || "one-at-a-time";
    this.followUpMode =
      opts.followUpMode || __pi_session_setting(this.settingsManager, "getFollowUpMode") || "continue";

    // -- the tool registry ------------------------------------------------
    // Built-ins first, then the caller's `customTools` over the top. That is
    // the order upstream's name-keyed lookup gives: a workflow that
    // re-registers `read` with a custom renderer hands that object in
    // `customTools`, and the later entry wins.
    this.__tools = new Map();
    for (const name of __PI_SESSION_BUILTIN_TOOL_NAMES) {
      if (__pi_builtin_tool_definition(name) === null) continue;
      const entry = __pi_session_tool_entry(__pi_make_builtin_tool(name, this.cwd));
      if (entry) this.__tools.set(entry.name, entry);
    }
    for (const tool of Array.isArray(opts.customTools) ? opts.customTools : []) {
      const entry = __pi_session_tool_entry(tool);
      if (entry) this.__tools.set(entry.name, entry);
    }

    // Every definition, in registry order. The *model* sees the narrowed set
    // (`initialState.activeTools`), so a tool can stay registered and be
    // switched on later without the agent being rebuilt — which is what
    // `setActiveToolsByName` does for ten installed packages.
    this.__definitions = [];
    for (const name of this.__tools.keys()) {
      const entry = this.__tools.get(name);
      const definition = {
        name: entry.name,
        label: entry.label,
        description: entry.description,
        parameters: entry.parameters,
      };
      if (entry.metadata !== undefined) definition.metadata = entry.metadata;
      if (entry.executionMode !== undefined) definition.executionMode = entry.executionMode;
      this.__definitions.push(definition);
    }

    const requested = Array.isArray(opts.tools)
      ? opts.tools
      : opts.noTools
        ? []
        : __pi_session_setting(this.settingsManager, "getDefaultTools") ||
          __PI_DEFAULT_ACTIVE_TOOL_NAMES;
    const excluded =
      opts.excludedToolNames instanceof Set
        ? opts.excludedToolNames
        : new Set(Array.isArray(opts.excludedToolNames) ? opts.excludedToolNames : []);
    // Filtered against the registry rather than passed through, so the model
    // is never offered a name nothing can run — the Rust side drops those too,
    // but `getActiveToolNames()` reads this list and must not report them.
    this.__activeToolNames = requested
      .map(String)
      .filter(
        (name) =>
          this.__tools.has(name) &&
          !excluded.has(name) &&
          (this.allowedToolNames === undefined || this.allowedToolNames.includes(name)),
      );

    // -- the parts that only exist once a run starts ----------------------
    this.__agent = null;
    this.__unsubscribe = null;
    this.__listeners = new Set();
    this.__errors = [];
    this.__extensionRunner = __pi_session_extension_runner(opts.extensionsResult);
    this.systemPrompt =
      typeof opts.systemPrompt === "string"
        ? opts.systemPrompt
        : __pi_session_loader_system_prompt(opts.resourceLoader);
  }

  /**
   * The agent, built on first use.
   *
   * Lazy because the tool set is finished by the time the first `prompt`
   * arrives but not by the time the constructor returns, and because a host
   * with no agent bridge should fail on the call that needs one rather than
   * on a factory the caller may only pass around.
   *
   * Every definition is handed over, not just the active ones, with
   * `activeTools` seeding the allowlist: `setActiveToolsByName` then switches
   * a tool on without the model having to relearn its definition.
   */
  __ensureAgent() {
    if (this.__agent) return this.__agent;
    const restored = this.sessionManager ? this.sessionManager.buildSessionContext() : undefined;
    const messages = restored && Array.isArray(restored.messages) ? restored.messages : [];
    const agent = new Agent({
      initialState: {
        systemPrompt: this.systemPrompt,
        model: this.model,
        thinkingLevel: this.thinkingLevel,
        tools: this.__definitions,
        activeTools: this.__activeToolNames,
        messages,
      },
      toolExecution: "parallel",
      // This session's own map. `pi-dynamic-workflows` runs children
      // concurrently, and the process-global `_pi.tools` is the parent's —
      // resolving through it would run the wrong entry or none at all.
      toolRegistry: this.__tools,
    });
    this.__agent = agent;
    // Upstream subscribes in its own constructor and keeps the unsubscribe
    // function for `dispose`. Same pairing here, so a disposed session stops
    // folding events instead of leaking a listener per run.
    this.__unsubscribe = agent.subscribe((event) => this.__handleEvent(event));
    return agent;
  }

  /**
   * Fold one event: extensions, then listeners, then persistence.
   *
   * The order is upstream's (`agent-session.ts:648-710`) and it is load
   * bearing in both directions. Listeners run before the entry lands, so a
   * handler that reacts by appending is telling the tree something that
   * still does not contain the message it just saw. Persistence covers only
   * the three roles `sessionManager` stores as messages — `bashExecution`,
   * `compactionSummary` and `branchSummary` are persisted by their own
   * producers, which a nested session does not run.
   */
  async __handleEvent(event) {
    if (!event || typeof event !== "object") return;
    try {
      await this.extensionRunner.emit(event);
    } catch (error) {
      this.__errors.push({
        event: event.type,
        error: error && error.message ? error.message : String(error),
      });
    }
    for (const listener of Array.from(this.__listeners)) {
      const answer = listener(event, this.__agent ? this.__agent.signal : undefined);
      if (answer && typeof answer.then === "function") await answer;
    }
    if (event.type !== "message_end") return;
    const message = event.message;
    if (!message || typeof message !== "object" || !this.sessionManager) return;
    if (message.role === "custom") {
      this.sessionManager.appendCustomMessageEntry(
        message.customType,
        message.content,
        message.display,
        message.details,
      );
      return;
    }
    if (message.role === "user" || message.role === "assistant" || message.role === "toolResult") {
      this.sessionManager.appendMessage(message);
    }
  }

  // -- the public surface --------------------------------------------------

  /** The `Agent` behind this session. Built on first access. */
  get agent() {
    return this.__ensureAgent();
  }

  get messages() {
    return this.__ensureAgent().state.messages;
  }

  get isStreaming() {
    return this.__ensureAgent().state.isStreaming;
  }

  get isIdle() {
    return !this.isStreaming;
  }

  get sessionFile() {
    return this.sessionManager ? this.sessionManager.sessionFile : undefined;
  }

  get sessionId() {
    return this.sessionManager ? this.sessionManager.sessionId : undefined;
  }

  get sessionName() {
    return this.sessionManager && typeof this.sessionManager.getName === "function"
      ? this.sessionManager.getName()
      : undefined;
  }

  /** Hand the session its extension set. Always empty on this host. */
  bindExtensions(extensionsResult) {
    this.__extensionRunner = __pi_session_extension_runner(extensionsResult);
  }

  get extensionRunner() {
    return this.__extensionRunner;
  }

  get extensionErrors() {
    return this.__errors.slice();
  }

  /**
   * The names the model can call right now.
   *
   * Read from the same list `setActiveToolsByName` writes, so the two cannot
   * disagree: reporting a name nothing defines would make an extension count
   * a tool the model cannot call.
   */
  getActiveToolNames() {
    return this.__activeToolNames.slice();
  }

  /**
   * Narrow or widen the model's tool set.
   *
   * Upstream iterates the **caller's** array and keeps each name the registry
   * knows (`agent-session.ts:966-976`), so the order the model sees is the
   * order the caller wrote — which is why this is not a set.
   */
  async setActiveToolsByName(names) {
    const resolved = [];
    for (const name of Array.isArray(names) ? names : []) {
      if (this.__tools.has(String(name))) resolved.push(String(name));
    }
    this.__activeToolNames = resolved;
    await this.__ensureAgent().__pi_queue_op("setActiveTools", { names: resolved });
  }

  /** Subscribe to session events. Returns the unsubscribe function. */
  subscribe(listener) {
    this.__listeners.add(listener);
    const self = this;
    return function unsubscribe() {
      self.__listeners.delete(listener);
    };
  }

  /** Run one turn. Resolves when the agent is idle again. */
  async prompt(input, options) {
    const agent = this.__ensureAgent();
    const before = (options && options.beforeToolCall) || undefined;
    if (before && typeof before === "function") {
      // Upstream installs per-call tool hooks around the agent, not inside
      // it; the shim's agent is shared for the session's lifetime, so the
      // hook is installed for this run and taken down after.
      agent.__pi_runHooks = { beforeToolCall: before };
    }
    try {
      await agent.prompt(input, options);
    } finally {
      agent.__pi_runHooks = undefined;
    }
  }

  /** Abort the current turn, if one is running. */
  abort() {
    if (this.__agent) this.__agent.abort();
  }

  /** Resolve once the current turn and its listeners have finished. */
  waitForIdle() {
    return this.__agent ? this.__agent.waitForIdle() : Promise.resolve();
  }

  /**
   * Stop the session.
   *
   * Unsubscribe first, then abort, then invalidate the extension runner: a
   * listener that is still attached when the abort lands would observe
   * `agent_end` on a session the caller has already released.
   */
  async dispose() {
    if (this.__unsubscribe) {
      this.__unsubscribe();
      this.__unsubscribe = null;
    }
    this.abort();
    this.__listeners.clear();
    this.__errors.length = 0;
    if (this.__agent) {
      await this.__agent.waitForIdle();
      this.__agent = null;
    }
  }

  /**
   * Session statistics, folded over every entry including compacted-away
   * history (`agent-session.ts:3362-3404`).
   *
   * The fold is upstream's, including the two places it looks outside the
   * message count: a `branch_summary` / `compaction` entry's usage counts
   * toward the totals even though it is not a message, and an assistant
   * message's `toolCall` blocks are what `toolCalls` counts.
   */
  getSessionStats() {
    const totals = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, cost: 0 };
    const addUsage = (usage) => {
      if (!usage || typeof usage !== "object") return;
      totals.input += usage.input || 0;
      totals.output += usage.output || 0;
      totals.cacheRead += usage.cacheRead || 0;
      totals.cacheWrite += usage.cacheWrite || 0;
      totals.cost += (usage.cost && usage.cost.total) || 0;
    };
    let userMessages = 0;
    let assistantMessages = 0;
    let toolResults = 0;
    let totalMessages = 0;
    let toolCalls = 0;
    for (const entry of this.__entries()) {
      if ((entry.type === "branch_summary" || entry.type === "compaction") && entry.usage) {
        addUsage(entry.usage);
      }
      if (entry.type !== "message") continue;
      totalMessages++;
      const message = entry.message;
      if (!message || typeof message !== "object") continue;
      if (message.role === "user") {
        userMessages++;
      } else if (message.role === "toolResult") {
        toolResults++;
        addUsage(message.usage);
      } else if (message.role === "assistant") {
        assistantMessages++;
        if (Array.isArray(message.content)) {
          for (const block of message.content) {
            if (block && block.type === "toolCall") toolCalls++;
          }
        }
        addUsage(message.usage);
      }
    }
    return {
      sessionFile: this.sessionFile,
      sessionId: this.sessionId,
      userMessages,
      assistantMessages,
      toolCalls,
      toolResults,
      totalMessages,
      tokens: {
        input: totals.input,
        output: totals.output,
        cacheRead: totals.cacheRead,
        cacheWrite: totals.cacheWrite,
        total: totals.input + totals.output + totals.cacheRead + totals.cacheWrite,
      },
      cost: totals.cost,
      contextUsage: this.getContextUsage(),
    };
  }

  /**
   * Context occupancy against the model's window
   * (`agent-session.ts:3406-3447`).
   *
   * The post-compaction branch is upstream's and matters: after a compaction
   * the last assistant usage counts a context that has since been thrown
   * away, so until an assistant has answered *after* the boundary the count
   * is unknown rather than wrong, and `null` is the answer that says so.
   */
  getContextUsage() {
    const model = this.model;
    if (!model) return undefined;
    const contextWindow = model.contextWindow || 0;
    if (contextWindow <= 0) return undefined;

    const branch = this.sessionManager ? this.sessionManager.getBranch() : [];
    let compactionIndex = -1;
    for (let i = branch.length - 1; i >= 0; i--) {
      if (branch[i].type === "compaction") {
        compactionIndex = i;
        break;
      }
    }
    if (compactionIndex >= 0) {
      let hasPostCompactionUsage = false;
      for (let i = branch.length - 1; i > compactionIndex; i--) {
        const entry = branch[i];
        const message = entry && entry.type === "message" ? entry.message : undefined;
        if (
          message &&
          message.role === "assistant" &&
          message.stopReason !== "aborted" &&
          message.stopReason !== "error" &&
          __pi_session_context_tokens(message.usage) > 0
        ) {
          hasPostCompactionUsage = true;
          break;
        }
      }
      if (!hasPostCompactionUsage) return { tokens: null, contextWindow, percent: null };
    }

    const messages = this.__agent ? this.__agent.state.messages : [];
    const estimate = __pi_session_estimate_context_tokens(messages);
    return { tokens: estimate, contextWindow, percent: (estimate / contextWindow) * 100 };
  }

  __entries() {
    return this.sessionManager && typeof this.sessionManager.getEntries === "function"
      ? this.sessionManager.getEntries()
      : [];
  }
}

/** `calculateContextTokens` (`compaction.ts:146`) — `totalTokens`, or the sum. */
function __pi_session_context_tokens(usage) {
  if (!usage || typeof usage !== "object") return 0;
  return usage.totalTokens || usage.input + usage.output + usage.cacheRead + usage.cacheWrite;
}

/**
 * `estimateContextTokens` (`compaction.ts:202-222`), reduced to the one
 * number `getContextUsage` reports.
 *
 * The last assistant usage is the ground truth for what the provider actually
 * sent; only the messages after it are estimated, at the chars/4 heuristic
 * `estimateTokens` uses. With no assistant message yet, every message is
 * estimated. A chars/4 estimate deliberately over-counts, which is the safe
 * direction for a compaction trigger.
 */
function __pi_session_estimate_context_tokens(messages) {
  let usageIndex = -1;
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i];
    if (
      message &&
      message.role === "assistant" &&
      message.stopReason !== "aborted" &&
      message.stopReason !== "error" &&
      __pi_session_context_tokens(message.usage) > 0
    ) {
      usageIndex = i;
      break;
    }
  }
  let tokens = 0;
  if (usageIndex >= 0) tokens = __pi_session_context_tokens(messages[usageIndex].usage);
  for (let i = usageIndex + 1; i < messages.length; i++) {
    tokens += __pi_session_estimate_tokens(messages[i]);
  }
  return tokens;
}

/** `estimateTokens` (`compaction.ts:266-307`) — chars/4, per role. */
function __pi_session_estimate_tokens(message) {
  if (!message || typeof message !== "object") return 0;
  let chars = 0;
  if (message.role === "user" || message.role === "custom" || message.role === "toolResult") {
    chars = __pi_session_content_chars(message.content);
  } else if (message.role === "assistant") {
    for (const block of Array.isArray(message.content) ? message.content : []) {
      if (!block) continue;
      if (block.type === "text") chars += (block.text || "").length;
      else if (block.type === "thinking") chars += (block.thinking || "").length;
      else if (block.type === "toolCall") {
        chars += String(block.name || "").length + JSON.stringify(block.arguments).length;
      }
    }
  } else if (message.role === "bashExecution") {
    chars = (message.command || "").length + (message.output || "").length;
  } else if (message.role === "branchSummary" || message.role === "compactionSummary") {
    chars = (message.summary || "").length;
  } else {
    return 0;
  }
  return Math.ceil(chars / 4);
}

/** `estimateTextAndImageContentChars` (`compaction.ts:247-259`). */
function __pi_session_content_chars(content) {
  if (typeof content === "string") return content.length;
  if (!Array.isArray(content)) return 0;
  let chars = 0;
  for (const block of content) {
    if (!block) continue;
    if (block.type === "text" && block.text) chars += block.text.length;
    // Upstream charges a flat 4800 chars for an image (`ESTIMATED_IMAGE_CHARS`),
    // which is what makes the estimate pessimistic in the safe direction.
    else if (block.type === "image") chars += 4800;
  }
  return chars;
}

/**
 * A `ResourceLoader`'s system prompt, if it offers one.
 *
 * Duck-typed on purpose: `pi-goal-x` passes its own loader object with
 * `getExtensions` / `getSystemPrompt` / … and no prototype of ours
 * (`goal-auditor.ts:234-247`), and upstream likewise reads the interface
 * rather than a class.
 */
function __pi_session_loader_system_prompt(resourceLoader) {
  if (!resourceLoader) return "";
  if (typeof resourceLoader.getSystemPrompt === "function") {
    try {
      const prompt = resourceLoader.getSystemPrompt();
      if (typeof prompt === "string") return prompt;
    } catch (_error) {
      // A loader that cannot answer its system prompt has none; the session
      // runs with an empty one rather than failing to exist.
    }
  }
  return "";
}

/**
 * The session's `extensionRunner` (`extensions/runner.ts:851-880`).
 *
 * The loop is upstream's: every extension's handlers for the event type, in
 * registration order, each awaited, each caught — a throwing handler reports
 * and the next one still runs. What is empty here is the extension set, so
 * the result is always `undefined`, which is upstream's own answer from a
 * runner with no handlers.
 */
function __pi_session_extension_runner(extensionsResult) {
  const extensions =
    extensionsResult && Array.isArray(extensionsResult.extensions) ? extensionsResult.extensions : [];
  const run = async (event) => {
    for (const extension of extensions) {
      const handlers = extension && extension.handlers;
      if (!handlers || typeof handlers.get !== "function") continue;
      const forEvent = handlers.get(event && event.type);
      if (!Array.isArray(forEvent) || forEvent.length === 0) continue;
      for (const handler of forEvent) {
        try {
          await handler(event, undefined);
        } catch (error) {
          // Upstream routes this to `emitError`, which feeds the diagnostics
          // pane. There is no pane for a nested session, so the failure is
          // recorded on the session instead of being swallowed.
          // eslint-disable-next-line no-console
          console.error(
            "[pi] extension handler for " + String(event && event.type) + " failed:",
            error && error.message ? error.message : String(error),
          );
        }
      }
    }
    return undefined;
  };
  return {
    extensions,
    hasHandlers: () => extensions.length > 0,
    emit: run,
    emitContext: async (messages) => messages,
    emitBeforeProviderRequest: async (payload) => payload,
    emitBeforeProviderHeaders: async (headers) => headers,
    emitError: () => undefined,
    onError: () => undefined,
    invalidate: () => undefined,
  };
}

/**
 * `createAgentSession` (`core/sdk.ts:174-399`).
 *
 * Resolution order is upstream's: the caller's model, else the one the
 * session file last recorded, else the settings default, else whatever the
 * host is currently running. Two differences are deliberate and both are
 * recorded rather than hidden:
 *
 *   * there is no `ModelRuntime` here — the host owns one per process and
 *     exposes it through `ctx.modelRegistry`, which is what this resolves
 *     against;
 *   * `resourceLoaderOptions` is not an upstream option. `pi-goal-x` passes
 *     it (`goal-auditor.ts:355`) expecting the runtime to build a loader with
 *     those flags, and upstream's own code ignores it and builds its default,
 *     so ignoring it here is the behaviour that package was written against.
 */
async function createAgentSession(options) {
  const opts = options || {};
  const cwd =
    opts.cwd === undefined || opts.cwd === null
      ? opts.sessionManager && typeof opts.sessionManager.getCwd === "function"
        ? opts.sessionManager.getCwd()
        : globalThis.process.cwd()
      : String(opts.cwd);
  const agentDir = opts.agentDir === undefined ? __pi_sdk_get_agent_dir() : opts.agentDir;
  const settingsManager =
    opts.settingsManager || SettingsManager.create(cwd, agentDir);
  const sessionManager =
    opts.sessionManager ||
    SessionManager.create(cwd, __pi_session_default_session_dir(cwd, agentDir));
  const modelRegistry = opts.modelRegistry || makeModelRegistry();

  const existing = sessionManager.buildSessionContext();
  const hasExistingSession = Array.isArray(existing.messages) && existing.messages.length > 0;

  let model = opts.model;
  let modelFallbackMessage;
  if (!model && hasExistingSession && existing.model) {
    const restored = modelRegistry.find(existing.model.provider, existing.model.modelId);
    if (restored) model = restored;
    else {
      modelFallbackMessage =
        "Could not restore model " + existing.model.provider + "/" + existing.model.modelId;
    }
  }
  if (!model) {
    const provider = __pi_session_setting(settingsManager, "getDefaultProvider");
    const modelId = __pi_session_setting(settingsManager, "getDefaultModel");
    if (provider && modelId) model = modelRegistry.find(provider, modelId);
  }
  if (!model) {
    // Upstream falls back to the *first provider's* default model. The host's
    // live session already made that choice, so its model is the better
    // instance of the same answer; `getAvailable()` is the last resort and
    // covers an embedder that runs a session with no session at all.
    const snapshot = __pi_session_snapshot();
    if (snapshot && snapshot.model) model = snapshot.model;
  }
  if (!model) {
    const available = modelRegistry.getAvailable();
    if (Array.isArray(available) && available.length > 0) model = available[0];
  }
  if (!model) {
    throw new Error(
      "No model configured. Set a model in ~/.pi/agent/settings.json or pass `model`.",
    );
  }

  let thinkingLevel = opts.thinkingLevel;
  if (thinkingLevel === undefined && hasExistingSession && existing.thinkingLevel) {
    thinkingLevel = existing.thinkingLevel;
  }
  if (thinkingLevel === undefined && model) {
    // Per-model override first, then the global default, then upstream's
    // constant — `model-resolver.ts:669` composes them in that order.
    const perModel =
      typeof settingsManager.getModelThinkingLevel === "function"
        ? settingsManager.getModelThinkingLevel(model.provider, model.id)
        : undefined;
    thinkingLevel =
      perModel ||
      __pi_session_setting(settingsManager, "getDefaultThinkingLevel") ||
      __PI_DEFAULT_THINKING_LEVEL;
  }
  if (thinkingLevel === undefined) thinkingLevel = __PI_DEFAULT_THINKING_LEVEL;

  let resourceLoader = opts.resourceLoader;
  if (!resourceLoader) {
    resourceLoader = new DefaultResourceLoader({ cwd, agentDir, settingsManager });
    await resourceLoader.reload();
  }
  const extensionsResult =
    typeof resourceLoader.getExtensions === "function"
      ? resourceLoader.getExtensions()
      : { extensions: [], errors: [] };

  const session = new AgentSession({
    cwd,
    agentDir,
    agentId: opts.agentId,
    sessionManager,
    settingsManager,
    modelRegistry,
    scopedModels: opts.scopedModels,
    resourceLoader,
    extensionsResult,
    customTools: opts.customTools,
    allowedToolNames: opts.allowedToolNames,
    excludedToolNames: opts.excludedToolNames,
    tools: opts.tools,
    noTools: opts.noTools,
    model,
    thinkingLevel,
    systemPrompt: __pi_session_loader_system_prompt(resourceLoader),
    steeringMode: opts.steeringMode,
    followUpMode: opts.followUpMode,
  });

  // Two entries appended so the file itself records the session this run
  // belongs to. `appendModelChange` is skipped when the file already carries
  // that exact pair, because re-appending on every open would grow the file
  // with a no-op per session and `buildSessionContext` would then walk it.
  if (sessionManager && typeof sessionManager.appendModelChange === "function") {
    const recorded = existing.model;
    if (!recorded || recorded.provider !== model.provider || recorded.modelId !== model.id) {
      sessionManager.appendModelChange(model.provider, model.id);
    }
    if (opts.thinkingLevel !== undefined) {
      const recordedLevel = existing.thinkingLevel;
      if (recordedLevel !== thinkingLevel) sessionManager.appendThinkingLevelChange(thinkingLevel);
    }
  }

  const result = { session, extensionsResult };
  if (modelFallbackMessage) result.modelFallbackMessage = modelFallbackMessage;
  return result;
}

/** `getDefaultSessionDir` — `<agentDir>/sessions`, matching `SessionManager.create`. */
function __pi_session_default_session_dir(cwd, agentDir) {
  const path = __pi_virtual("node:path");
  return path.join(
    agentDir === undefined ? __pi_sdk_get_agent_dir() : String(agentDir),
    "sessions",
  );
}

const __pi_sdk_pi_coding_agent = __pi_sdk_module(
  "@earendil-works/pi-coding-agent",
  {
    // `AgentSession` / `createAgentSession` — the session stack (see the
    // section header above `class AgentSession`). Both are classes/factories
    // an extension constructs for its own model-backed agent: `pi-goal-x`'s
    // auditor and one child session per `@quintinshaw/pi-dynamic-workflows`
    // workflow step.
    AgentSession: AgentSession,
    BorderedLoader: BorderedLoader,
    CONFIG_DIR_NAME: __pi_sdk_config_dir_name,
    CustomEditor: CustomEditor,
    DEFAULT_MAX_BYTES: 50 * 1024,
    DEFAULT_MAX_LINES: 2000,
    // `DefaultPackageManager` / `DefaultResourceLoader` — the resource stack a
    // nested-session builder constructs (see the note above
    // `class DefaultPackageManager`). Both are ports bounded at the host
    // boundary: the package manager resolves read-only and names a gap for
    // anything that would install, and the resource loader returns the empty
    // extension set for the `noExtensions` case and names a gap for a
    // non-empty one.
    DefaultPackageManager: DefaultPackageManager,
    DefaultResourceLoader: DefaultResourceLoader,
    DynamicBorder: DynamicBorder,
    VERSION: "0.85.1-pi-rust",
    // `buildSessionContext(entries, leafId?, byId?)` — a pure fold over a
    // session entry tree (see the port above). pi-web-access calls it with the
    // list from `ctx.sessionManager.getBranch()`; pi-background-tasks passes a
    // parent session's entries plus its own index. Both get the same answer the
    // host would, because the rule itself is ported, not approximated.
    buildSessionContext: __pi_sdk_build_session_context,
    buildSessionProjection: __pi_sdk_build_session_projection,
    convertToLlm: __pi_sdk_convert_to_llm,
    // `copyToClipboard(text)` is async upstream
    // (`packages/coding-agent/src/utils/clipboard.ts:46`) and stays async
    // here: the host shells out to a platform tool, which is a Promise for
    // the same reason on both sides.
    //
    // A `false` from the host becomes upstream's throw rather than a
    // resolved promise. An extension that awaits this and then reads the
    // clipboard has to be able to tell "copied" from "did not copy", and
    // resolving either way would erase the difference.
    copyToClipboard: async function (text) {
      const copied = await __pi_sdk_host_fn(
        "@earendil-works/pi-coding-agent",
        "copyToClipboard",
        "host_sdk_copy_to_clipboard",
        "the host did not inject a text toolkit, so nothing can be put on the " +
          "clipboard. Embedders wire it through HostOptions::with_sdk_toolkit.",
      )(String(text));
      if (copied !== true) {
        throw new Error("Failed to copy to clipboard");
      }
    },
    createAgentSession: createAgentSession,
    createBashTool: __pi_sdk_create_bash_tool,
    createBashToolDefinition: __pi_sdk_create_tool_definition_factory("bash"),
    createEditToolDefinition: __pi_sdk_create_tool_definition_factory("edit"),
    createFindToolDefinition: __pi_sdk_create_tool_definition_factory("find"),
    createGrepToolDefinition: __pi_sdk_create_tool_definition_factory("grep"),
    createLsToolDefinition: __pi_sdk_create_tool_definition_factory("ls"),
    createReadToolDefinition: __pi_sdk_create_tool_definition_factory("read"),
    createWriteToolDefinition: __pi_sdk_create_tool_definition_factory("write"),
    formatReadLineRange: __pi_sdk_format_read_line_range,
    createCodingToolDefinitions: __pi_sdk_create_coding_tool_definitions,
    createCodingTools: __pi_sdk_create_coding_tools,
    createEditTool: __pi_sdk_create_edit_tool,
    // `createExtensionRuntime()` — the runtime handle a `ResourceLoader`
    // returns alongside its extension list. `pi-goal-x` returns one from
    // `getExtensions()`; `@quintinshaw/pi-dynamic-workflows` inherits it on the
    // loader below. It is a whole-JS port (see `createExtensionRuntime` above):
    // pre-bind it is a set of throwing action stubs plus the live pieces an
    // extension may touch during load, which is exactly what upstream's is.
    createExtensionRuntime: createExtensionRuntime,
    createFindTool: __pi_sdk_create_find_tool,
    createGrepTool: __pi_sdk_create_grep_tool,
    createLsTool: __pi_sdk_create_ls_tool,
    createReadOnlyToolDefinitions: __pi_sdk_create_read_only_tool_definitions,
    createReadOnlyTools: __pi_sdk_create_read_only_tools,
    createReadTool: __pi_sdk_create_read_tool,
    createWriteTool: __pi_sdk_create_write_tool,
    defineTool: __pi_sdk_define_tool,
    formatSize: __pi_sdk_format_size,
    getAgentDir: __pi_sdk_get_agent_dir,
    getEditorTheme: __pi_sdk_default_editor_theme,
    // `getLanguageFromPath(filePath)` returns `string | undefined`
    // (`packages/coding-agent/src/modes/interactive/theme/theme.ts:1102`). The
    // Rust side is `pi_tui::utils::highlight::get_language_from_path`, which
    // ports the same table including its two quirks: the lookup key is
    // everything after the *last* dot, and a path with no dot is looked up
    // whole, so `Makefile` resolves but `dir/Makefile` does not.
    getLanguageFromPath: __pi_sdk_host_fn(
      "@earendil-works/pi-coding-agent",
      "getLanguageFromPath",
      "host_sdk_get_language_from_path",
      "the host did not inject a text toolkit, so a file path cannot be mapped " +
        "to a highlighter language. Embedders wire it through " +
        "HostOptions::with_sdk_toolkit.",
    ),
    getMarkdownTheme: __pi_sdk_default_markdown_theme,
    getSelectListTheme: __pi_sdk_default_select_list_theme,
    getSettingsListTheme: __pi_sdk_default_settings_list_theme,
    // `highlightCode(code, lang?)` returns `string[]`
    // (`.../theme/theme.ts:1078`). Two upstream details are reproduced here
    // rather than left to the host:
    //
    //  * The host returns one ANSI string and the split happens on this side,
    //    because upstream splits the *highlighter's* output, not the input.
    //  * `lang` is validated before it is forwarded, and an unsupported one
    //    becomes `undefined` so the host falls back to the plain code-block
    //    colour. Upstream skips highlighting entirely in that case rather
    //    than letting `cli-highlight` guess, because its auto-detection
    //    colours ordinary English prose as keywords.
    highlightCode: function (code, lang) {
      const valid = typeof lang === "string" && lang !== "" ? lang : undefined;
      const rendered = __pi_sdk_host_fn(
        "@earendil-works/pi-coding-agent",
        "highlightCode",
        "host_sdk_highlight_code",
        "the host did not inject a text toolkit, so source cannot be syntax " +
          "highlighted. Embedders wire it through HostOptions::with_sdk_toolkit.",
      )(String(code), valid, "mdCodeBlock");
      return rendered.split("\n");
    },
    isToolCallEventType: __pi_sdk_is_tool_call_event_type,
    keyHint: __pi_sdk_key_hint,
    keyText: __pi_sdk_key_text,
    // `ModelRegistry` — the class form of `ctx.modelRegistry` (see the note
    // above `class ModelRegistry`). Upstream's is a thin wrapper over a
    // `ModelRuntime`; this host has one process-global catalog, so the class
    // wraps that catalog directly and `runtime` is deliberately absent.
    ModelRegistry: ModelRegistry,
    parseFrontmatter: __pi_sdk_parse_frontmatter,
    rawKeyHint: __pi_sdk_raw_key_hint,
    // `renderDiff(diffText, options?)` returns a single string, not a list
    // (`.../components/diff.ts:79`). `options.filePath` is documented upstream
    // as unused ("kept for API compatibility"), so the second argument is
    // accepted and dropped rather than rejected: an extension written against
    // upstream passes it, and making it an error would break that call for a
    // parameter that never had an effect.
    renderDiff: function (diffText, options) {
      void options;
      return __pi_sdk_host_fn(
        "@earendil-works/pi-coding-agent",
        "renderDiff",
        "host_sdk_render_diff",
        "the host did not inject a text toolkit, so a unified diff cannot be " +
          "coloured. Embedders wire it through HostOptions::with_sdk_toolkit.",
      )(String(diffText));
    },
    serializeConversation: __pi_sdk_serialize_conversation,
    // `SettingsManager` — the global + project settings store over two JSON
    // files, ported whole (see the class and its notes above). Every accessor
    // upstream publishes is present, including the write journal that keeps a
    // save from clobbering a key another process owns, and the migrations that
    // read a settings file written by an older pi. `create` / `inMemory` /
    // `fromStorage` build one; `drainErrors` reports the reads and writes that
    // failed without throwing at the call site.
    SettingsManager: SettingsManager,
    // `SessionManager` — the entry-tree store over a JSONL session file, ported
    // whole (see the class and its notes above). `open` / `create` /
    // `continueRecent` / `inMemory` / `forkFrom` and the full read surface are
    // real; `list` / `listAll` are named gaps on the class itself, because they
    // project a `SessionInfo` per file for the TUI session picker.
    SessionManager: SessionManager,
    stripFrontmatter: __pi_sdk_strip_frontmatter,
    truncateHead: __pi_sdk_truncate_head,
    truncateLine: __pi_sdk_truncate_line,
    withFileMutationQueue: __pi_sdk_with_file_mutation_queue,
    // The rest of upstream's runtime export list (P0-3): see `sdk_exports.mjs`.
    ...__pi_sdk_ca_extra_exports(),
  },
  {
    ...__pi_sdk_ca_gap_reasons(),
    // `createAllTools` / `createAllToolDefinitions` return a record keyed by
    // every `ToolName`, and one of those names is `powershell`. This build
    // has no PowerShell runner, so the record cannot be filled in honestly:
    // a `powershell` key that is `undefined` would fail later, at the call
    // site, with no indication which of the eight entries was missing.
    createAllToolDefinitions:
      "this build has no PowerShell tool, so the all-tools record cannot be completed; use createCodingTools or createReadOnlyTools",
    createAllTools:
      "this build has no PowerShell tool, so the all-tools record cannot be completed; use createCodingTools or createReadOnlyTools",
  },
  __pi_sdk_ca_lazy_exports(),
);

// The five upstream lazy apis this build still cannot run. Each reason names
// the missing piece — a concrete Rust adapter the host does not have — instead
// of the flat "needs a provider implementation" a reader cannot act on.
const __pi_sdk_stream_gaps = {
  bedrockConverseStreamApi:
    "the host has no `bedrock-converse-stream` adapter: Bedrock authenticates with AWS SigV4 credentials and a region, which the Rust credential path does not carry",
  googleVertexApi:
    "the host has no `google-vertex` adapter: Vertex needs a GCP project plus location and ADC/access-token credentials, which the Rust credential path does not carry; use `googleGenerativeAIApi` (Gemini API key) instead",
  mistralConversationsApi:
    "the host adapter exists (`pi_ai::providers::MistralProvider`, api `mistral-conversations`) but the extension bridge does not route to it yet, so the factory stays a gap until a follow-up slice wires, tests and documents it",
  openAICodexResponsesApi:
    "the host has no `openai-codex-responses` adapter: the Codex Responses dialect is authenticated with a ChatGPT account token rather than an API key, and the Rust port implements neither that auth path nor the dialect",
  piMessagesApi:
    "the host has no `pi-messages` adapter: it is the first-party pi gateway protocol and this build has no endpoint or credential for it",
};

// -- the two pi-ai names the installed corpus imports ----------------------
//
// `pi-subagents`' declaration pinning imports three helpers from
// `@earendil-works/pi-ai` (`src/extension/declaration-pinning.js:1`). The
// upstream checkout this port tracks does not define them, so the contract is
// taken from the call sites — which is what makes two of them implementable
// and the third not (see the `PENDING` row for `toToolDeclaration`).

/**
 * Whether two tool declarations describe the same tool.
 *
 * The call site is a drift check — `!declarationsEqual(pin.declaration, tool)`
 * decides whether a pinned declaration still describes the tool the user
 * approved — so a key-order difference must not read as a change.
 * `JSON.stringify` comparison would report one, which is why this walks the
 * structure instead of comparing text.
 *
 * Declarations are JSON (name / description / parameters schema), so the walk
 * covers exactly what JSON carries: objects, arrays, primitives. Two values of
 * different *types* are never equal even when they stringify alike, so
 * `"1"` and `1` differ.
 */
function __pi_sdk_declarations_equal(left, right) {
  if (left === right) return true;
  if (typeof left !== typeof right) return false;
  if (left === null || right === null) return false;
  if (typeof left !== "object") return false;
  const leftArray = Array.isArray(left);
  if (leftArray !== Array.isArray(right)) return false;
  if (leftArray) {
    if (left.length !== right.length) return false;
    for (let i = 0; i < left.length; i += 1) {
      if (!__pi_sdk_declarations_equal(left[i], right[i])) return false;
    }
    return true;
  }
  const leftKeys = Object.keys(left);
  const rightKeys = Object.keys(right);
  if (leftKeys.length !== rightKeys.length) return false;
  for (const key of leftKeys) {
    if (!Object.prototype.hasOwnProperty.call(right, key)) return false;
    if (!__pi_sdk_declarations_equal(left[key], right[key])) return false;
  }
  return true;
}

/**
 * A tool definition reduced to the part that is a *declaration*.
 *
 * `declaration-pinning.js:22` builds a cache key from this plus the two
 * prompt fields the declaration deliberately leaves out, and the same file
 * reads `description`, `parameters` and `constrainedSampling` back off a
 * pinned declaration (`:7-12`) — so those three plus `name` are exactly the
 * fields the call sites treat as the declaration. `execute` and `label` are
 * absent because they change nothing the model sees, which is the point of
 * keying on this rather than on the definition.
 *
 * Absent optional members are omitted rather than set to `undefined`: the
 * result is stringified into a key, and a key that differs between "no
 * constrainedSampling" and "constrainedSampling: undefined" would defeat the
 * re-registration check this exists for.
 */
function __pi_sdk_to_tool_declaration(definition) {
  if (definition === null || typeof definition !== "object") return undefined;
  const declaration = {
    name: definition.name,
    description: definition.description,
    parameters: definition.parameters,
  };
  if (definition.constrainedSampling !== undefined) {
    declaration.constrainedSampling = definition.constrainedSampling;
  }
  return declaration;
}

/**
 * The current system message in a message list, or `undefined`.
 *
 * `declaration-pinning.js:90` reads it out of
 * `sessionManager.buildSessionContext().messages`, and what it wants is the
 * *message* — the caller compares it against what the session was pinned to,
 * not against its text. The search runs backwards because a session context
 * can carry more than one system entry and the live one is the last; a list
 * with none answers `undefined` rather than an empty message, so a caller can
 * tell "no system message" from "an empty one".
 */
function __pi_sdk_get_current_system_message(messages) {
  if (!Array.isArray(messages)) return undefined;
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const message = messages[i];
    if (message !== null && typeof message === "object" && message.role === "system") {
      return message;
    }
  }
  return undefined;
}

const __pi_sdk_pi_ai_implemented = {
  collapseSystemMessages: __pi_sdk_collapse_system_messages,
  getCurrentSystemPrompt: __pi_sdk_get_current_system_prompt,
  getCurrentTools: __pi_sdk_get_current_tools,
  declarationsEqual: __pi_sdk_declarations_equal,
  getCurrentSystemMessage: __pi_sdk_get_current_system_message,
  toToolDeclaration: __pi_sdk_to_tool_declaration,
  AssistantMessageEventStream: AssistantMessageEventStream,
  EventStream: EventStream,
  StringEnum: __pi_sdk_string_enum,
  calculateCost: __pi_sdk_calculate_cost,
  contentText: __pi_sdk_content_text,
  createAssistantMessageEventStream: __pi_sdk_create_assistant_message_event_stream,
  uuidv7: __pi_sdk_uuid_v7,
};
const __pi_sdk_pi_ai = __pi_sdk_module("@earendil-works/pi-ai", __pi_sdk_pi_ai_implemented, {}, {
  ...__pi_sdk_ai_extra_lazy_exports(__pi_sdk_pi_ai_implemented),
  // `typebox` is Rust-owned (`src/runtime/builtins/typebox.rs`) and its
  // install script runs after this prelude, so `Type` is read on first
  // access rather than captured here. It stays an own enumerable property,
  // so `Object.keys(piAi)` and the manifest are unchanged.
  Type: function () {
    return globalThis.__pi_virtual_modules["typebox"].Type;
  },
});

const __pi_sdk_pi_ai_compat = __pi_sdk_module(
  "@earendil-works/pi-ai/compat",
  {
    anthropicMessagesApi: __pi_sdk_anthropic_messages_api,
    collapseSystemMessages: __pi_sdk_collapse_system_messages,
    getCurrentSystemPrompt: __pi_sdk_get_current_system_prompt,
    getCurrentTools: __pi_sdk_get_current_tools,
    azureOpenAIResponsesApi: __pi_sdk_azure_openai_responses_api,
    complete: __pi_sdk_compat_complete,
    completeSimple: __pi_sdk_compat_complete_simple,
    createAssistantMessageEventStream: __pi_sdk_create_assistant_message_event_stream,
    getApiProvider: __pi_sdk_get_api_provider,
    getApiProviders: __pi_sdk_get_api_providers,
    getModel: __pi_sdk_get_builtin_model,
    getModels: __pi_sdk_get_builtin_models,
    getProviders: __pi_sdk_get_builtin_providers,
    googleGenerativeAIApi: __pi_sdk_google_generative_ai_api,
    openAICompletionsApi: __pi_sdk_openai_completions_api,
    openAIResponsesApi: __pi_sdk_openai_responses_api,
    registerApiProvider: __pi_sdk_register_api_provider,
    registerBuiltInApiProviders: __pi_sdk_register_built_in_api_providers,
    resetApiProviders: __pi_sdk_reset_api_providers,
    stream: __pi_sdk_compat_stream,
    streamSimple: __pi_sdk_compat_stream_simple,
    unregisterApiProviders: __pi_sdk_unregister_api_providers,
  },
  {
    bedrockConverseStreamApi: __pi_sdk_stream_gaps.bedrockConverseStreamApi,
    googleVertexApi: __pi_sdk_stream_gaps.googleVertexApi,
    mistralConversationsApi: __pi_sdk_stream_gaps.mistralConversationsApi,
    openAICodexResponsesApi: __pi_sdk_stream_gaps.openAICodexResponsesApi,
    piMessagesApi: __pi_sdk_stream_gaps.piMessagesApi,
  },
);

// `@earendil-works/pi-agent-core`.
//
// The upstream *examples* only import types from here, which is why this
// used to be an empty table that only had to resolve. The **installed
// corpus** is a different question, and it is the one that matters: two
// packages import `Agent` as a value (`pi-subagents`' watchdog and
// `pi-background-tasks`), and an empty table makes that a link-time failure
// for the whole package rather than a missing feature.
//
// The loop is in Rust — `pi_agent_core::Agent` on a tokio task — and this
// class is its driver. See `crates/pi-extensions/src/sdk_agent.rs` for why
// the split is this way round and not the other one.

/**
 * One `Agent` (upstream `packages/agent/src/agent.ts`).
 *
 * Two things here are not transliterations.
 *
 * `state` is a *synchronous* getter upstream, so it cannot read the loop's
 * own lock — a run holds it for a whole turn, and blocking the JS thread
 * behind it would be worse than a slightly stale read. Instead the four
 * changing fields are derived from the event stream this class already
 * receives, and the three fixed ones came back from the constructor. That
 * means a listener and `state` can never disagree: both read the same
 * events.
 *
 * `prompt()` is a `for` loop over the host's `next`, not a single call.
 * Each iteration is either an event to fan out, a tool call to run against
 * an extension's `execute`, or the end. There is no loop in Rust that
 * re-enters JavaScript, because there is no way to: the host's JS context
 * is behind a non-reentrant lock that the calling op already holds.
 */
class Agent {
  constructor(options) {
    const created = __pi_agent_create(options || {});
    if (created && created.ok === false) {
      throw new Error(created.error);
    }
    // A private slot, like the WebAssembly namespace: `Object.keys(agent)`
    // answers `[]` for a handle-bearing object, and an extension cannot
    // reach the handle by guessing a property name.
    const initial = (options && options.initialState) || {};
    Object.defineProperty(this, "__pi", {
      value: {
        handle: created.handle,
        systemPrompt: created.systemPrompt,
        model: created.model,
        // A restored transcript. `createAgentSession` threads the existing
        // session's messages through `initialState.messages` so a session
        // resumed from a JSONL file starts the JS-side log where the file
        // left off, which is what `session.messages` must report.
        messages: Array.isArray(initial.messages) ? initial.messages.slice() : [],
        thinkingLevel: initial.thinkingLevel || "off",
        isStreaming: false,
        pendingToolCalls: new Set(),
        errorMessage: undefined,
        listeners: new Set(),
        idle: [],
        signal: undefined,
        // The tool map this agent dispatches through. `AgentSession` passes
        // its own so concurrent nested sessions keep their tools apart;
        // `null` falls back to the process-global `_pi.tools`, which is what
        // a bare `new Agent({...})` from `pi-subagents` gets.
        tools: options && options.toolRegistry instanceof Map ? options.toolRegistry : null,
      },
      enumerable: false,
      writable: false,
      configurable: false,
    });
  }

  /** Subscribe to lifecycle events. Returns the unsubscribe function. */
  subscribe(listener) {
    this.__pi.listeners.add(listener);
    const self = this;
    return function unsubscribe() {
      self.__pi.listeners.delete(listener);
    };
  }

  /**
   * The live snapshot.
   *
   * A fresh object each read, because upstream's is a live mutable state
   * and a caller that keeps the reference sees the *next* state through it.
   * Handing out a copy is the safer half of the same contract: assignment
   * to `agent.state.x` throws either way, and nothing upstream reads it.
   */
  get state() {
    const pi = this.__pi;
    return {
      systemPrompt: pi.systemPrompt,
      model: pi.model,
      thinkingLevel: pi.thinkingLevel,
      messages: pi.messages,
      isStreaming: pi.isStreaming,
      pendingToolCalls: new Set(pi.pendingToolCalls),
      errorMessage: pi.errorMessage,
    };
  }

  /** Active abort signal for the current run, if any. */
  get signal() {
    return this.__pi.signal;
  }

  get steeringMode() {
    return this.__pi.steeringMode || "one-at-a-time";
  }

  set steeringMode(mode) {
    this.__pi.steeringMode = mode;
  }

  get followUpMode() {
    return this.__pi.followUpMode || "one-at-a-time";
  }

  set followUpMode(mode) {
    this.__pi.followUpMode = mode;
  }

  /**
   * Run a prompt to completion.
   *
   * `input` is a string, one `AgentMessage`, or a batch — upstream's three
   * overloads, collapsed onto the one the host accepts, which is the content
   * block list either way.
   */
  async prompt(input) {
    const pi = this.__pi;
    const payload = typeof input === "string" ? input : input;
    const started = await __pi_agent_start(pi.handle, JSON.stringify(payload ?? ""));
    if (started && started.ok === false) {
      throw new Error(started.error);
    }
    const run = started.run;
    pi.isStreaming = true;
    pi.errorMessage = undefined;
    const controller = typeof AbortController === "function" ? new AbortController() : undefined;
    pi.signal = controller ? controller.signal : undefined;
    // The messages this run adds, recorded before the first event so a
    // listener that reads `state` on `agent_start` sees the prompt it was
    // answering.
    const queued = typeof payload === "string"
      ? [{ role: "user", content: [{ type: "text", text: payload }], timestamp: Date.now() }]
      : Array.isArray(payload)
        ? payload
        : [payload];
    for (const message of queued) pi.messages.push(message);

    let resolveIdle;
    let rejectIdle;
    const settled = new Promise((resolve, reject) => {
      resolveIdle = resolve;
      rejectIdle = reject;
    });
    pi.idle.push({ resolve: resolveIdle, reject: rejectIdle });

    try {
      await this.__pi_drive(run, pi);
    } catch (error) {
      pi.isStreaming = false;
      pi.pendingToolCalls.clear();
      pi.signal = undefined;
      for (const waiter of pi.idle.splice(0)) waiter.resolve();
      throw error;
    }
    pi.isStreaming = false;
    pi.pendingToolCalls.clear();
    pi.signal = undefined;
    for (const waiter of pi.idle.splice(0)) waiter.resolve();
  }

  /**
   * One run, step by step.
   *
   * Split out from `prompt` so `waitForIdle` and the event fan-out share
   * exactly one loop — the point of the whole design is that there is one.
   */
  async __pi_drive(run, pi) {
    for (;;) {
      const step = await __pi_agent_next(run);
      if (step === null || step === undefined || step.ok === false) {
        const message = step && step.error ? step.error : "the agent run ended without an answer";
        pi.errorMessage = message;
        throw new Error(message);
      }
      if (step.kind === "done") return;
      if (step.kind === "failed") {
        pi.errorMessage = step.message;
        const failure = new Error(step.message);
        failure.name = "Error";
        throw failure;
      }
      if (step.kind === "tool") {
        pi.pendingToolCalls.add(step.toolCallId);
        let answer;
        try {
          answer = await __pi_agent_run_tool(step, pi.tools);
        } finally {
          pi.pendingToolCalls.delete(step.toolCallId);
        }
        __pi_agent_reply(run, step.id, answer);
        continue;
      }
      if (step.kind === "event") {
        await this.__pi_apply_event(step.event, pi);
        continue;
      }
      // An unknown step is a host the shim does not know about. Throwing
      // is the right answer: continuing would spin on a step nothing
      // consumes.
      throw new Error("Agent: unknown host step " + JSON.stringify(step.kind));
    }
  }

  /**
   * Fold one event into the state the snapshot reads, then hand it to the
   * subscribers.
   *
   * State first, listeners second — the order upstream observes, and the
   * one that makes a listener reading `state` see its own event already
   * applied.
   */
  async __pi_apply_event(event, pi) {
    switch (event.type) {
      case "message_end":
        pi.messages.push(event.message);
        break;
      case "message_start":
        // Upstream replaces the streaming placeholder with the final block
        // at `message_end`; there is no placeholder here, so nothing to
        // undo. Recorded rather than skipped silently because the
        // asymmetry is a real difference from upstream, not a detail.
        break;
      case "message_update":
        break;
      case "tool_execution_end":
        pi.messages.push({
          role: "toolResult",
          toolCallId: event.toolCallId,
          toolName: event.toolName,
          content: event.result,
          isError: event.isError,
          timestamp: Date.now(),
        });
        break;
      case "agent_end":
        // The authoritative transcript, when the host sends one. Preferred
        // over accumulating, because the loop owns the order and a delta
        // that arrived out of band would otherwise accumulate in the
        // wrong place.
        if (Array.isArray(event.messages)) pi.messages = event.messages;
        break;
      default:
        break;
    }
    for (const listener of Array.from(pi.listeners)) {
      const answer = listener(event, pi.signal);
      if (answer && typeof answer.then === "function") await answer;
    }
  }

  /** Abort the current run, if one is active. */
  abort() {
    this.__pi.pendingToolCalls.clear();
    __pi_agent_abort(this.__pi.handle);
  }

  /** Resolve when the current run and its listeners have finished. */
  waitForIdle() {
    const pi = this.__pi;
    if (pi.idle.length === 0) return Promise.resolve();
    return Promise.all(pi.idle.map((waiter) => new Promise((resolve) => waiter.resolve.then(resolve))));
  }

  /** Clear the transcript, the per-turn override, and the queue. */
  async reset() {
    const answer = await __pi_agent_reset(this.__pi.handle);
    if (answer && answer.ok === false) throw new Error(answer.error);
    this.__pi.messages = [];
    this.__pi.errorMessage = undefined;
    this.__pi.pendingToolCalls.clear();
  }

  /** Queue a message to be injected after the current turn. */
  async steer(message) {
    await this.__pi_queue("steer", message);
  }

  /** Queue a message to run only after the agent would otherwise stop. */
  async followUp(message) {
    await this.__pi_queue("followUp", message);
  }

  async __pi_queue(op, message) {
    return this.__pi_queue_op(op, { message: message || null });
  }

  /**
   * Any op of the host's `host_sdk_agent_queue` table, with the payload the
   * op itself documents.
   *
   * Split from `__pi_queue` because that one is the steering / follow-up pair,
   * whose payload is always `{message}`, while the table's other ops answer
   * other shapes (`{names}` for `setActiveTools`). The op names are the host's
   * own — an unknown one is refused there, which is the right place for it.
   */
  async __pi_queue_op(op, payload) {
    const answer = await __pi_agent_queue(this.__pi.handle, op, JSON.stringify(payload || {}));
    if (answer && answer.ok === false) throw new Error(answer.error);
    return answer;
  }

  /** Remove all queued steering and follow-up messages. */
  async clearAllQueues() {
    const answer = await this.__pi_queue("clearAll", null);
    if (answer && answer.ok === false) throw new Error(answer.error);
  }

  /** True when the queue still holds a pending message. */
  async hasQueuedMessages() {
    const answer = await this.__pi_queue("hasQueued", null);
    if (answer && answer.ok === false) throw new Error(answer.error);
    return answer.value === true;
  }

  /**
   * Continue from the current transcript.
   *
   * Not available on this host, and it says so rather than pretending. The
   * Rust loop has no continuation entry point: `prompt_content` always
   * enqueues a user message, and a continuation run would have to enqueue
   * nothing. Answering it with a `prompt("")` would look like it worked
   * and produce a turn the model never asked for.
   */
  async continue() {
    throw new Error(
      "Agent.continue() is not available on this host: the loop has no continuation entry point. " +
        "Use prompt() with the message you want to add.",
    );
  }
}

/**
 * Run one tool call the host asked for, against the extension that
 * registered it, and answer in the envelope `_pi_execute_tool` already
 * speaks.
 *
 * The call is a plain JavaScript call with no native frame underneath it,
 * which is the only reason it is legal here: the op that started the run
 * has already returned, so the host's JS context is free.
 */
async function __pi_agent_run_tool(step, toolMap) {
  // A session's own map wins over the process-global one. Two nested
  // `AgentSession`s run concurrently under `pi-dynamic-workflows`, and each
  // registers tools the other never added; resolving through the global map
  // would run the wrong entry, or none at all.
  const entry = toolMap && toolMap.get(String(step.name));
  const raw = entry
    ? await globalThis.__pi_run_tool_entry(
        entry,
        JSON.stringify(step.args == null ? {} : step.args),
        step.toolCallId,
      )
    : await globalThis._pi_execute_tool(
        step.name,
        JSON.stringify(step.args == null ? {} : step.args),
        step.toolCallId,
      );
  let outcome;
  try {
    outcome = typeof raw === "string" ? JSON.parse(raw) : raw;
  } catch (_error) {
    outcome = {
      isError: true,
      content: [{ type: "text", text: "tool " + step.name + " returned a malformed result" }],
      details: null,
    };
  }
  // The host keys the reply by its own id, and the tool call id travels
  // alongside so the loop's `ToolResult` echoes the provider's id rather
  // than the bridge's.
  outcome.toolCallId = step.toolCallId;
  return outcome;
}

// -- the `host_sdk_agent_*` imports ---------------------------------------
//
// Each wrapper refuses by name when the host wired no agent bridge, so an
// embedder that left it out gets `ERR_PI_SDK_UNIMPLEMENTED` from the
// ordinary SDK gap machinery instead of a `TypeError` about an undefined
// function — the same rule every other optional block in the shim follows.

function __pi_agent_import(name) {
  const fn = globalThis[name];
  if (typeof fn !== "function") {
    throw new Error("ERR_PI_SDK_UNIMPLEMENTED: " + name + " is not available on this host");
  }
  return fn;
}

function __pi_agent_create(options) {
  return JSON.parse(__pi_agent_import("host_sdk_agent_create")(JSON.stringify(options ?? {})));
}

async function __pi_agent_start(handle, inputJson) {
  return JSON.parse(await __pi_agent_import("host_sdk_agent_start")(String(handle), inputJson));
}

async function __pi_agent_next(run) {
  return JSON.parse(await __pi_agent_import("host_sdk_agent_next")(String(run)));
}

function __pi_agent_reply(run, id, answer) {
  return JSON.parse(
    __pi_agent_import("host_sdk_agent_reply")(String(run), String(id), JSON.stringify(answer)),
  );
}

function __pi_agent_abort(handle) {
  return JSON.parse(__pi_agent_import("host_sdk_agent_abort")(String(handle)));
}

async function __pi_agent_queue(handle, op, payloadJson) {
  return JSON.parse(
    await __pi_agent_import("host_sdk_agent_queue")(String(handle), String(op), payloadJson),
  );
}

async function __pi_agent_reset(handle) {
  return JSON.parse(await __pi_agent_import("host_sdk_agent_reset")(String(handle)));
}

const __pi_sdk_pi_agent_core = __pi_sdk_module(
  "@earendil-works/pi-agent-core",
  { Agent },
  {},
  __pi_sdk_agent_core_lazy_exports(),
);

const __pi_sdk_gondolin_gap = "the gondolin sandbox is a third-party VM package and is not bundled with the extension host";
const __pi_sdk_gondolin = __pi_sdk_module(
  "@earendil-works/gondolin",
  {},
  {
    RealFSProvider: __pi_sdk_gondolin_gap,
    VM: __pi_sdk_gondolin_gap,
  },
);

const __pi_sdk_specifiers = {
  "@earendil-works/pi-tui": __pi_sdk_pi_tui,
  "@earendil-works/pi-coding-agent": __pi_sdk_pi_coding_agent,
  "@earendil-works/pi-ai": __pi_sdk_pi_ai,
  "@earendil-works/pi-ai/compat": __pi_sdk_pi_ai_compat,
  // Type-only entry point upstream, so the runtime module has no exports.
  "@earendil-works/pi-ai/oauth": __pi_sdk_module("@earendil-works/pi-ai/oauth", {}, {}),
  "@earendil-works/pi-ai/providers/all": __pi_sdk_module(
    "@earendil-works/pi-ai/providers/all",
    __pi_sdk_pi_ai_providers_all_exports(),
    {},
  ),
  "@earendil-works/pi-agent-core": __pi_sdk_pi_agent_core,
  "@earendil-works/gondolin": __pi_sdk_gondolin,
};

// Register the historical `@mariozechner/…` scope and the bare package name so
// extensions written against either naming keep loading.
for (const canonical of Object.keys(__pi_sdk_specifiers)) {
  const proxy = __pi_sdk_specifiers[canonical];
  const bare = canonical.indexOf("@earendil-works/") === 0 ? canonical.slice("@earendil-works/".length) : canonical;
  for (const alias of ["@mariozechner/" + bare, bare]) {
    if (Object.prototype.hasOwnProperty.call(__pi_sdk_specifiers, alias)) continue;
    __pi_sdk_specifiers[alias] = __pi_sdk_alias(canonical, alias, proxy);
  }
}

// Machine-readable inventory consumed by `tests/sdk_modules.rs`.
globalThis.__pi_sdk_manifest = function () {
  return JSON.stringify(__pi_sdk_manifest_data);
};

// The specifier list, for the host's Rust module resolver.
//
// The host installs a real QuickJS module loader (see
// `pi-extensions/src/runtime/loader.rs`), and that loader has to answer
// one question this file owns: is `specifier` a module this shim has
// already registered? The host reads this list **once** at boot and
// builds its own `HashSet` from it, because the resolver runs on the
// engine's module-resolution path — once per import, inside the engine's
// own recursion — where calling back into JS would re-enter the runtime
// that is mid-resolution.
//
// A JSON string rather than the array itself, matching
// `__pi_sdk_manifest` above and every other host-facing hand-off in this
// file: the boundary between the engine and the host is text.
globalThis.__pi_virtual_specifier_list = function () {
  return JSON.stringify(Object.keys(globalThis.__pi_virtual_modules));
};

// The export table for one virtual specifier.
//
// A real ES module has a *static* export list, and QuickJS checks a named
// import against it at link time. The shim's modules are objects (or
// `__pi_sdk_module` proxies) whose keys are the answer, so the host reads
// the names once and generates an ESM facade that re-exports them from the
// live object — which keeps the module namespace real without giving up
// the object identity every existing extension depends on.
//
// `default` is excluded on purpose: the facade declares its own, and two
// declarations of the same name is a syntax error rather than a shadow.
//
// A *documented gap* is not in this list. That is a deliberate change: a
// name the shim cannot answer used to throw when the Proxy was read, and
// now the named import fails at link time instead — which is what a real
// module does, and a load-time error rather than a call-site one.
globalThis.__pi_virtual_export_table = function (specifier) {
  const module = globalThis.__pi_virtual_modules[specifier];
  if (!module) return null;
  const implemented = Object.keys(module).filter((name) => name !== "default");
  // A *declared gap* is a name the module says it has but cannot answer.
  // The SDK modules carry one map (`__pi_sdk_manifest`), and the read of a
  // gap is what throws the named `ERR_PI_SDK_UNIMPLEMENTED`; the facade
  // needs the name list so the import still links, and reads the value at
  // the import site the way `__pi_sdk_module` always has.
  const declared = [];
  try {
    const probe = Symbol.for("pi.sdk.declares");
    const declares = module[probe];
    if (typeof declares === "function") {
      const manifest = JSON.parse(globalThis.__pi_sdk_manifest() || "{}")[specifier];
      const reasons = (manifest && manifest.reasons) || {};
      if (manifest && manifest.unimplemented) {
        for (const name of manifest.unimplemented) {
          declared.push({ name: name, reason: reasons[name] || "not implemented" });
        }
      }
    }
  } catch (_) {
    /* A plain object (the `node:*` modules) carries no probe. */
  }
  // An *accessor* property (`process.env`) must not be snapshotted: reading
  // it during module evaluation runs whatever the getter does, and for
  // `env` that is a host call the capability policy judges. The name is
  // still exported — the facade reads it inside a lazy proxy instead.
  const accessors = [];
  for (const name of implemented) {
    const descriptor = Object.getOwnPropertyDescriptor(module, name);
    if (descriptor && typeof descriptor.get === "function") accessors.push(name);
  }
  return JSON.stringify({ implemented, declared, accessors });
};




// Every `node:*` module object is deliberately left mutable, even though a
// real ESM namespace object is frozen. Node's builtins are plain mutable
// objects and the npm ecosystem depends on it: `graceful-fs`, which
// `@llmgates_api/pi-llmgates-provider` reaches through `proper-lockfile`,
// opens with
//
//     function publishQueue(context, queue) {
//       Object.defineProperty(context, gracefulQueue, { get: () => queue })
//     }
//     publishQueue(fs, queue)
//
// and then replaces `fs.close` / `fs.closeSync`. A frozen `fs` made that
// throw `object is not extensible` and the package failed to load at all.
// Monkey-patching builtins is how this ecosystem works.
//
// Built last so the module objects above are initialized before they are
// referenced (a `const` declared later in the file would otherwise throw
// a TDZ ReferenceError here).
//
// Left unfrozen on purpose too: the host evaluates the Rust-owned modules
// (`src/runtime/builtins/*`) immediately after this prelude, and each one
// publishes its object here; the host seals the registry once they are in.
globalThis.__pi_virtual_modules = {
  // `node:fs` / `node:fs/promises` are Rust-owned — see
  // `src/runtime/builtins/fs.rs`; that fragment registers all four
  // specifiers into this map itself.
  // `node:events` / `node:stream` / `node:readline` are Rust-owned — see
  // `src/runtime/builtins/{events,stream,readline}.rs`; those fragments
  // register their specifiers into this map themselves.
  // `node:child_process` is Rust-owned — see
  // `src/runtime/builtins/child_process.rs`; that fragment
  // registers both specifiers into this map itself.
  // `node:module` is Rust-owned — see `src/runtime/builtins/module.rs`;
  // that fragment registers both specifiers into this map itself.
  // `node:timers` / `node:timers/promises` / `node:async_hooks` are
  // Rust-owned — see `src/runtime/builtins/{timers,async_hooks}.rs`; those
  // fragments register their specifiers into this map themselves.
  // `typebox` / `@sinclair/typebox` are Rust-owned -- see
  // `src/runtime/builtins/typebox.rs`; that fragment registers both
  // specifiers into this map itself.
  ...__pi_sdk_specifiers,
};

// `process` is a Node global, not just a module export: upstream examples
// use it without importing (`notify.ts` reads `process.env`). It is not
// installed here because the object is Rust-owned (`node:process` in
// `src/runtime/builtins/process.rs`) and does not exist until that script
// runs; that script installs the global itself.

// `global` is Node's other name for `globalThis`, and a bundler's idea of a
// browser-neutral global. Bundled dependencies reach for it without importing
// anything — `@hono/node-server`'s `globals.js` opens with
// `if (typeof global.crypto === "undefined") global.crypto = …`, and
// `undici` reads `global` at module scope — so its absence is a
// ReferenceError that takes the whole importing package down before any of
// its own code runs. It is an alias, not a copy: Node's `global === globalThis`
// holds, and code that assigns `global.foo` expects `globalThis.foo` to appear.
if (typeof globalThis.global === "undefined") {
  globalThis.global = globalThis;
}
