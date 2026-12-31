//! `node:diagnostics_channel` — named pub/sub for diagnostics.
//!
//! # Why a plain-JS module is the whole thing
//!
//! A channel is a name, a subscriber set, and a `publish` that walks them.
//! Node layers the "diagnostics" on top: its own internals publish through
//! these channels (`http`, `net`, `module`). This host has no instrumented
//! internals to publish, so what a subscriber gets is exactly what an
//! extension publishes — which is still the API's contract, and still the
//! mechanism a tracing extension uses to move its own events between two of
//! its own modules.

use super::VirtualModule;

/// `node:diagnostics_channel` (and the bare alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:diagnostics_channel",
    aliases: &["diagnostics_channel"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:diagnostics_channel` publishes, `default` excluded.
pub(crate) const EXPORTS: &[&str] = &[
    "channel",
    "hasSubscribers",
    "subscribe",
    "unsubscribe",
    "Channel",
    "tracingChannel",
];

const INSTALL_SCRIPT: &str = r#"
(() => {
  const __pi_diagnostics_channel_module = (() => {
  const channels = new Map();

  /** The subscriber set for a name, created on demand. */
  function channelSet(name) {
    const key = String(name);
    let set = channels.get(key);
    if (set === undefined) {
      set = new Set();
      channels.set(key, set);
    }
    return set;
  }

  /** `hasSubscribers(name)` — whether anything would receive a publish. */
  function hasSubscribers(name) {
    const set = channels.get(String(name));
    return set !== undefined && set.size > 0;
  }

  /** A `Channel` object: the name plus its live subscriber set. */
  class Channel {
    constructor(name) {
      this._name = String(name);
      this._subscribers = channelSet(name);
    }

    get name() {
      return this._name;
    }

    get hasSubscribers() {
      return this._subscribers.size > 0;
    }

    /**
     * `publish(message)` — walk the subscribers in subscription order.
     *
     * A throwing handler must not stop the walk: a diagnostics subscriber
     * that crashes would otherwise take the instrumented code down with it,
     * which is the one failure mode this API cannot afford.
     */
    publish(message) {
      for (const handler of this._subscribers) {
        try {
          handler(message, this._name);
        } catch (_error) {
          // The walk continues; the failing handler is the diagnostics
          // problem, not the publisher's.
        }
      }
    }

    subscribe(handler) {
      if (typeof handler !== "function") {
        throw new TypeError(
          'The "onMessage" argument must be of type function. Received ' +
            (handler === null ? "null" : typeof handler),
        );
      }
      this._subscribers.add(handler);
    }

    unsubscribe(handler) {
      return this._subscribers.delete(handler);
    }
  }
  Object.defineProperty(Channel.prototype, Symbol.toStringTag, {
    value: "Channel",
    configurable: true,
  });

  /** `channel(name)` — the shared `Channel` for a name. */
  function channel(name) {
    return new Channel(name);
  }

  /** `subscribe(name, handler)` — the object-free spelling. */
  function subscribe(name, handler) {
    channel(name).subscribe(handler);
  }

  /** `unsubscribe(name, handler)` — true when a handler was removed. */
  function unsubscribe(name, handler) {
    const set = channels.get(String(name));
    return set !== undefined ? set.delete(handler) : false;
  }

  /**
   * `tracingChannel(names)` — publish to every named channel at once,
   * with the `start` / `end` / `asyncStart` / `asyncEnd` suffixed names
   * node derives from the first.
   */
  function tracingChannel(names) {
    const list = Array.isArray(names) ? names.map(String) : [String(names)];
    const base = list[0];
    const suffixed = (suffix) => channel(base + ":" + suffix);
    return {
      start: suffixed("start"),
      end: suffixed("end"),
      asyncStart: suffixed("asyncStart"),
      asyncEnd: suffixed("asyncEnd"),
      get name() {
        return base;
      },
      publish(message) {
        for (const name of list) channel(name).publish(message);
      },
      subscribe(handlers) {
        for (const name of list) {
          const handler = handlers[name];
          if (typeof handler === "function") channel(name).subscribe(handler);
        }
      },
      unsubscribe(handlers) {
        for (const name of list) {
          const handler = handlers[name];
          if (typeof handler === "function") channel(name).unsubscribe(handler);
        }
      },
      traceCallback(fn, thisArg = undefined, ...args) {
        const startContext = {};
        this.start.publish(startContext);
        try {
          const result = fn.apply(thisArg, args);
          this.asyncEnd.publish(startContext);
          return result;
        } catch (error) {
          this.error.publish(startContext);
          throw error;
        }
      },
      tracePromise(fn, thisArg, ...args) {
        return fn.apply(thisArg, args);
      },
    };
  }

  const mod = {
    channel: channel,
    hasSubscribers: hasSubscribers,
    subscribe: subscribe,
    unsubscribe: unsubscribe,
    Channel: Channel,
    tracingChannel: tracingChannel,
  };
    mod.default = mod;
    return mod;
  })();

  globalThis.__pi_virtual_modules["node:diagnostics_channel"] = __pi_diagnostics_channel_module;
  globalThis.__pi_virtual_modules["diagnostics_channel"] = __pi_diagnostics_channel_module;
})();
"#;
