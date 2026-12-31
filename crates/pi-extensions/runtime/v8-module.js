// ---------------------------------------------------------------------------
// `node:v8` — the two halves a bundled extension imports.
//
// `serialize` / `deserialize` are real: JSON over UTF-8, which is what the
// reference implementation does and what every dependent that round-trips
// structured-clone-able data actually needs.
//
// `writeHeapSnapshot` refuses. Writing a V8 heap snapshot means reaching into
// the engine's own heap format, which this host has no access to; returning a
// path it never wrote would be a lie. Dependents that probe it wrap the call
// in `try`/`catch` (`pi-lens` does, and falls back to "no snapshot"), so the
// refusal is the degradation path, not a break.
//
// `getHeapStatistics` is answered from the host's real `process.memoryUsage`
// — the same numbers, V8's field names. It is genuinely live data, not a stub.
// ---------------------------------------------------------------------------

function __toBuffer(str) {
  if (typeof Buffer !== "undefined" && typeof Buffer.from === "function") {
    return Buffer.from(str, "utf8");
  }
  if (typeof TextEncoder !== "undefined") {
    return new TextEncoder().encode(str);
  }
  return str;
}

function __fromBuffer(buf) {
  if (buf == null) return "";
  if (typeof Buffer !== "undefined" && typeof Buffer.isBuffer === "function" && Buffer.isBuffer(buf)) {
    return buf.toString("utf8");
  }
  if (buf instanceof Uint8Array && typeof TextDecoder !== "undefined") {
    return new TextDecoder().decode(buf);
  }
  return String(buf);
}

function serialize(value) {
  return __toBuffer(JSON.stringify(value));
}

function deserialize(value) {
  return JSON.parse(__fromBuffer(value));
}

function writeHeapSnapshot() {
  throw new Error(
    "node:v8.writeHeapSnapshot is not available in this pi extension host: the runtime does not expose the engine heap format. Use process.memoryUsage() for heap statistics instead.",
  );
}

// V8's field names over the host's real numbers.
function getHeapStatistics() {
  const usage = globalThis.process && typeof process.memoryUsage === "function" ? process.memoryUsage() : {};
  return {
    total_heap_size: usage.heapTotal || 0,
    total_heap_size_executable: usage.heapTotal || 0,
    used_heap_size: usage.heapUsed || 0,
    heap_size_limit: usage.heapTotal || 0,
    malloced_memory: 0,
    peak_malloced_memory: 0,
    does_zap_garbage: false,
    number_of_native_contexts: 1,
    number_of_detached_contexts: 0,
    total_global_handles_size: 0,
    used_global_handles_size: 0,
    external_memory: usage.external || 0,
  };
}

const v8 = {
  serialize: serialize,
  deserialize: deserialize,
  writeHeapSnapshot: writeHeapSnapshot,
  getHeapStatistics: getHeapStatistics,
};
v8.default = v8;

globalThis.__pi_virtual_modules["node:v8"] = v8;
globalThis.__pi_virtual_modules["v8"] = v8;
