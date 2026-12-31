// ---------------------------------------------------------------------------
// `node:worker_threads` links the import; it does not provide workers.
//
// This host is a single-threaded QuickJS runtime: there is no second isolate
// to run a worker's script in, so a real `Worker` cannot exist here the way
// it exists in Node. What real bundled extensions need at *load* time is the
// module's static surface — `pi-lens`' bundle has three chunks importing
// `threadId` and `Worker`, and the module must link for the bundle to
// evaluate at all.
//
// The values are Node's for a main thread, which is what an extension's
// module scope runs in: `isMainThread` true, `threadId` 0, no `workerData`,
// no `parentPort`. `Worker` is present so the named import binds, and its
// constructor throws rather than pretend: an extension that actually spawns
// must be told the platform cannot, instead of receiving a worker that never
// starts and hangs its own `await worker.eof`.
class Worker {
  constructor(filename, options) {
    throw new Error(
      "node:worker_threads.Worker is not available in this pi extension host: the runtime is single-threaded and cannot spawn workers.",
    );
  }
}

const __pi_worker_threads_module = {
  isMainThread: true,
  threadId: 0,
  workerData: null,
  parentPort: null,
  Worker,
};
__pi_worker_threads_module.default = __pi_worker_threads_module;
// ---------------------------------------------------------------------------

globalThis.__pi_virtual_modules["node:worker_threads"] = __pi_worker_threads_module;
globalThis.__pi_virtual_modules["worker_threads"] = __pi_worker_threads_module;
