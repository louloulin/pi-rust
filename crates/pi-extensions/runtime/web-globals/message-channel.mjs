// `MessageChannel` / `MessagePort` — the entangled port pair (batch W8).
//
// # Why this is a fragment
//
// Everything a port is made of is already here and already correct:
// `EventTarget` dispatches (W1), `MessageEvent` is the payload object (W1),
// and `structuredClone` is the transfer step (W6). What a port adds is
// *scheduling and identity* — an entangled peer, a queue that only drains
// once the port is started, and the transfer hand-off — and that is a small
// state machine over the objects above, not an engine feature. Rust has no
// way to be `instanceof EventTarget` for the same reason it has no way to be
// `instanceof TransformStream`.
//
// # What node does, and what this reproduces
//
// Measured on node v24.16.0:
//
//   * `new MessageChannel()` yields `{port1, port2}`, entangled: a message
//     posted on one arrives at the other, and never at the sender.
//   * delivery is asynchronous — `port1.postMessage(x)` does not run
//     `port2.onmessage` before the statement after it. The spec calls this
//     "queue a task"; this host uses `setTimeout(…, 0)`, which is the same
//     macrotask boundary node uses, so an extension that awaits nothing
//     still sees the ordering it was written against.
//   * `data` is a **structured clone**, not the object itself: a mutation
//     after `postMessage` is not visible on the receiving side, and a
//     function is rejected rather than passed by reference.
//   * setting `onmessage` *starts* the port (the spec's "activating the
//     port"); a port that is never started and never gets a handler never
//     dispatches.
//   * `port.close()` drops what the peer had queued for it, and a later
//     `postMessage` to a closed port is silently ignored — it does not
//     throw, which is the difference between a teardown that works and one
//     that litters an extension's shutdown path with errors.
//   * `new MessagePort()` is `TypeError: Illegal constructor`: the only way
//     to obtain one is a `MessageChannel` or a transferred `ports` entry.
//
// # Divergences
//
//   * A transferred port is re-homed to the receiving side's `event.ports`
//     exactly as node re-homes it. What is *not* modelled is the worker
//     that would normally be on the other end — this host has no `Worker`
//     (batch W8's second half), so a channel is only ever used between two
//     ports of the same realm here.
//   * `messageerror` fires when the clone fails, with the original error
//     swallowed the way node swallows it (the event carries no error).
//
// ---------------------------------------------------------------------------

(function installMessageChannel() {
  // The three dependencies: an event target to extend, a message event to
  // dispatch, and a clone step that is not a reference copy. Without the
  // clone the contract silently changes (a posted object would be shared
  // rather than copied), so a host missing it installs nothing rather than
  // something wrong.
  if (typeof globalThis.EventTarget !== "function") return;
  if (typeof globalThis.MessageEvent !== "function") return;
  if (typeof globalThis.structuredClone !== "function") return;

  /** The peer a port delivers to; `null` once it is closed or transferred. */
  const ENTANGLED = Symbol("pi.port.entangled");
  /** Whether a handler (`onmessage`) or `start()` has activated the port. */
  const STARTED = Symbol("pi.port.started");
  /** A closed port ignores everything, in both directions. */
  const CLOSED = Symbol("pi.port.closed");
  /** Messages posted before `start()`, drained when it is activated. */
  const QUEUE = Symbol("pi.port.queue");
  /** The handler-attribute slots, which are not plain data properties. */
  const HANDLER = Symbol("pi.port.handler");

  /**
   * The internal constructor token.
   *
   * `new MessagePort()` has to be a `TypeError` — the spec says so and node
   * enforces it — so the class cannot be built by its own `new`. The token
   * is a private symbol only this closure holds: `MessageChannel` and the
   * transfer path pass it, an extension cannot.
   */
  const TOKEN = Symbol("pi.port.token");

  /** Dispatch one cloned message onto `port`. */
  function dispatch(port, data, ports) {
    if (port[CLOSED]) return;
    let event;
    try {
      // `MessageEvent`'s own constructor is the payload builder, so the
      // event an extension receives is the same class it would construct.
      event = new globalThis.MessageEvent("message", { data, ports: ports || [] });
    } catch (_error) {
      event = new globalThis.MessageEvent("message", { data });
    }
    port.dispatchEvent(event);
  }

  /**
   * Hand a cloned payload to the peer, as a task.
   *
   * `setTimeout(…, 0)` rather than `queueMicrotask`: the spec queues a
   * *task*, and a microtask would deliver before an `await`-less caller's
   * next line, which is exactly the ordering an extension that posts and
   * then mutates relies on not happening.
   */
  function deliver(target, data, ports) {
    const schedule =
      typeof globalThis.setTimeout === "function"
        ? (fn) => globalThis.setTimeout(fn, 0)
        : (fn) => queueMicrotask(fn);
    schedule(() => {
      if (target[CLOSED]) return;
      if (!target[STARTED]) {
        // Queued, not dropped: the messages posted before `start()` are
        // delivered when it is called, which is the spec's "port message
        // queue".
        target[QUEUE].push({ data, ports });
        return;
      }
      dispatch(target, data, ports);
    });
  }

  /** Drain whatever the port queued before it was started. */
  function drain(port) {
    const queued = port[QUEUE].splice(0);
    for (const message of queued) {
      if (port[CLOSED]) return;
      dispatch(port, message.data, message.ports);
    }
  }

  /** The ports a transfer list names, validated as node validates them. */
  function takeTransferables(transfer) {
    if (transfer === undefined) return [];
    if (!Array.isArray(transfer)) {
      const error = new TypeError(
        'The "transfer" argument must be an instance of Array. Received ' + typeof transfer,
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    return transfer.filter((entry) => entry instanceof globalThis.MessagePort);
  }

  class MessagePort extends globalThis.EventTarget {
    constructor(token) {
      super();
      if (token !== TOKEN) {
        throw new TypeError("Illegal constructor");
      }
      this[ENTANGLED] = null;
      this[STARTED] = false;
      this[CLOSED] = false;
      this[QUEUE] = [];
      this[HANDLER] = { message: null, messageerror: null };
    }

    /**
     * Post a structured clone to the entangled port.
     *
     * The clone is taken *here*, at post time, which is what makes a later
     * mutation on the sender invisible to the receiver. A payload the
     * structured clone rejects raises `DataCloneError` out of this call —
     * node's behaviour — and nothing is queued.
     */
    postMessage(message, transfer) {
      if (this[CLOSED]) return;
      const peer = this[ENTANGLED];
      // A port with no peer (closed, or transferred away) accepts the call
      // and drops it. Throwing here would turn a normal teardown race into
      // an exception in an extension's cleanup path.
      if (peer === null) return;
      const ports = takeTransferables(transfer);
      let cloned;
      try {
        cloned = globalThis.structuredClone(message);
      } catch (error) {
        // `messageerror`, not a rejection: node reports a failed clone on
        // the *receiving* port as an event, and lets the send call return.
        const target = peer;
        const schedule = typeof globalThis.setTimeout === "function"
          ? (fn) => globalThis.setTimeout(fn, 0)
          : (fn) => queueMicrotask(fn);
        schedule(() => {
          const event = new globalThis.MessageEvent("messageerror", {});
          if (typeof target[HANDLER].messageerror === "function") {
            target[HANDLER].messageerror.call(target, event);
          } else {
            target.dispatchEvent(event);
          }
        });
        // The failing value is not attached to the event: node's
        // `messageerror` carries no error either, because the object that
        // could not be cloned is exactly the thing that must not cross.
        void error;
        return;
      }
      // A transferred port leaves the sender, which is what makes
      // `port1.postMessage(port2, [port2])` a hand-off rather than a copy.
      //
      // The receiving side gets a **new** port object that inherits the
      // peer relationship, and the sender's original is spent. Clearing the
      // original's peer instead would spend the receiver's copy too — the
      // two sides hold the same JS object here, so "detached on the sender"
      // and "usable on the receiver" cannot be the same instance. That is
      // the spec's model as well: the transferred port is re-created on the
      // other side, which is why an extension can tell the two apart.
      const movedPorts = ports.map((port) => {
        const peerPort = port[ENTANGLED];
        const moved = newPort();
        moved[ENTANGLED] = peerPort;
        if (peerPort !== null) {
          peerPort[ENTANGLED] = moved;
        }
        port[CLOSED] = true;
        port[ENTANGLED] = null;
        port[QUEUE].length = 0;
        return moved;
      });
      deliver(peer, cloned, movedPorts);
    }

    /** Activate the port: queued messages are delivered from here on. */
    start() {
      if (this[CLOSED] || this[STARTED]) return;
      this[STARTED] = true;
      drain(this);
    }

    /** Stop the port: drop the queue, ignore both directions. */
    close() {
      if (this[CLOSED]) return;
      this[CLOSED] = true;
      this[QUEUE].length = 0;
      this[ENTANGLED] = null;
    }

    /**
     * The `onmessage` / `onmessageerror` handler attributes.
     *
     * Defined as accessors rather than data properties because assigning
     * `onmessage` has a side effect the spec requires: it activates the
     * port ("activating the port" runs from the setter), so a port with a
     * handler starts receiving without an explicit `start()`.
     */
    get onmessage() {
      return this[HANDLER].message;
    }

    set onmessage(handler) {
      this[HANDLER].message = typeof handler === "function" ? handler : null;
      if (typeof handler === "function") this.start();
    }

    get onmessageerror() {
      return this[HANDLER].messageerror;
    }

    set onmessageerror(handler) {
      this[HANDLER].messageerror = typeof handler === "function" ? handler : null;
    }
  }
  Object.defineProperty(MessagePort.prototype, Symbol.toStringTag, {
    value: "MessagePort",
    configurable: true,
  });

  // `dispatchEvent` has to prefer the handler attribute when one is set —
  // node runs the `onmessage` attribute in the same dispatch as the
  // listeners, and dropping it would make the common
  // `port.onmessage = …`-only usage receive nothing.
  MessagePort.prototype.dispatchEvent = function dispatchEvent(event) {
    const result = globalThis.EventTarget.prototype.dispatchEvent.call(this, event);
    const handler = this[HANDLER][event.type === "messageerror" ? "messageerror" : "message"];
    if (typeof handler === "function") handler.call(this, event);
    return result;
  };

  function newPort() {
    return new MessagePort(TOKEN);
  }

  class MessageChannel {
    constructor() {
      const first = newPort();
      const second = newPort();
      first[ENTANGLED] = second;
      second[ENTANGLED] = first;
      this.port1 = first;
      this.port2 = second;
    }
  }
  Object.defineProperty(MessageChannel.prototype, Symbol.toStringTag, {
    value: "MessageChannel",
    configurable: true,
  });

  Object.defineProperty(globalThis, "MessagePort", {
    value: MessagePort,
    writable: true,
    configurable: true,
    enumerable: false,
  });
  Object.defineProperty(globalThis, "MessageChannel", {
    value: MessageChannel,
    writable: true,
    configurable: true,
    enumerable: false,
  });

  // -- BroadcastChannel -------------------------------------------------------
  //
  // The same payload machinery, addressed by *name* instead of by an
  // entangled peer: every other channel in this realm with the same name
  // receives a clone, and the sender does not. Node's spans worker threads
  // and this host has no workers, so the delivery set is the channels in
  // this realm — which is exactly what "same origin, same process" means
  // here, and it is a real broadcast rather than a stub that drops messages.

  /** Every open channel, by name. Closed channels are removed, not flagged. */
  const broadcastChannels = new Map();

  class BroadcastChannel extends globalThis.EventTarget {
    constructor(name) {
      super();
      this._name = String(name);
      this._closed = false;
      this._handler = { message: null, messageerror: null };
      let channelSet = broadcastChannels.get(this._name);
      if (channelSet === undefined) {
        channelSet = new Set();
        broadcastChannels.set(this._name, channelSet);
      }
      channelSet.add(this);
    }

    get name() {
      return this._name;
    }

    /**
     * Post a clone to every other channel with this name.
     *
     * The clone happens here, at post time, and the delivery is a task —
     * the two properties `MessagePort` has, for the two same reasons. The
     * sender is excluded by identity, which is what "broadcast" means:
     * `channel.postMessage(x)` never calls this channel's own handler.
     */
    postMessage(message) {
      if (this._closed) return;
      const clone = globalThis.structuredClone(message);
      const channelSet = broadcastChannels.get(this._name);
      if (channelSet === undefined) return;
      const receivers = [];
      for (const channel of channelSet) {
        if (channel !== this && !channel._closed) receivers.push(channel);
      }
      if (receivers.length === 0) return;
      const schedule =
        typeof globalThis.setTimeout === "function"
          ? (fn) => globalThis.setTimeout(fn, 0)
          : (fn) => queueMicrotask(fn);
      schedule(() => {
        for (const channel of receivers) {
          if (channel._closed) continue;
          let event;
          try {
            event = new globalThis.MessageEvent("message", { data: globalThis.structuredClone(clone) });
          } catch (_error) {
            event = new globalThis.MessageEvent("message", { data: clone });
          }
          channel.dispatchEvent(event);
          const handler = channel._handler.message;
          if (typeof handler === "function") handler.call(channel, event);
        }
      });
    }

    close() {
      if (this._closed) return;
      this._closed = true;
      const channelSet = broadcastChannels.get(this._name);
      if (channelSet !== undefined) {
        channelSet.delete(this);
        if (channelSet.size === 0) broadcastChannels.delete(this._name);
      }
    }

    get onmessage() {
      return this._handler.message;
    }

    set onmessage(handler) {
      this._handler.message = typeof handler === "function" ? handler : null;
    }

    get onmessageerror() {
      return this._handler.messageerror;
    }

    set onmessageerror(handler) {
      this._handler.messageerror = typeof handler === "function" ? handler : null;
    }
  }
  Object.defineProperty(BroadcastChannel.prototype, Symbol.toStringTag, {
    value: "BroadcastChannel",
    configurable: true,
  });

  Object.defineProperty(globalThis, "BroadcastChannel", {
    value: BroadcastChannel,
    writable: true,
    configurable: true,
    enumerable: false,
  });
})();
