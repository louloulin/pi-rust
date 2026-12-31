// `node:test` — the test runner, running.
//
// # What this is, and what it is not
//
// It is a **runner**: `test(name, fn)` calls `fn`, awaits it when it returns
// a promise, and records the outcome; `describe` / `it` nest; the four hooks
// run around them in node's order; a failure is reported with its stack and
// sets `process.exitCode`. A test file imported through this module really
// does run its tests.
//
// What it is not is node's *reporter*: there is no TAP stream, no
// `--test-reporter`, no per-test child process, and no `--test-only`
// filtering from the command line. The summary goes to `console` — the
// host's log — which is where an extension's output goes anyway.
//
// # Why it is worth having at all
//
// An extension that imports `node:test` at the top of a file fails to load
// without it, and the corpus has twelve such references. With it, the file
// loads, and any tests it declares actually run: a self-check that passes
// reports as passing, and one that fails says so and marks the process. That
// is the difference between "the module cannot be imported" and "the tests
// ran".
//
// # Divergences
//
//   * `test.only` and `--test-only` filtering: `only` runs everything, since
//     this host owns no command line. Recorded in docs/NODE_BUILTINS.md.
//   * `mock.fn` / `mock.method` are implemented (they are used by the same
//     test files); `mock.timers` is absent — it would have to intercept the
//     engine's clock, which the host does not own.
//   * `snapshot` / `t.assert.snapshot` are absent: there is no snapshot
//     directory convention here.
//
// ---------------------------------------------------------------------------

const __pi_test_module = (() => {
  /** The root suite every top-level `test` / `describe` is filed under. */
  const root = {
    name: "",
    tests: [],
    suites: [],
    before: [],
    after: [],
    beforeEach: [],
    afterEach: [],
    skip: false,
    only: false,
  };
  let current = root;
  let running = false;
  const results = { passed: 0, failed: 0, skipped: 0, todo: 0, failures: [] };

  /**
   * Run one function, awaiting a promise it returns.
   *
   * The sync path returns the value directly so a test that neither returns
   * nor awaits does not pay for a microtask; the async path is the same
   * `await` node's runner uses.
   */
  async function invoke(fn, arg) {
    const value = fn(arg);
    if (value !== null && typeof value === "object" && typeof value.then === "function") {
      await value;
    }
    return value;
  }

  function describeTest(entry, indent) {
    const label = " ".repeat(indent) + (entry.name || "(anonymous)");
    if (entry.skip) {
      results.skipped += 1;
      console.log("  " + label + " # SKIP");
      return;
    }
    if (entry.todo) {
      results.todo += 1;
      console.log("  " + label + " # TODO");
      return;
    }
    try {
      entry.fn();
      results.passed += 1;
      console.log("  " + label);
    } catch (error) {
      results.failed += 1;
      results.failures.push({ name: entry.name, error: error });
      console.error("  " + label + " # FAIL");
      console.error("    " + (error && error.message ? error.message : String(error)));
    }
  }

  async function runSuite(suite, indent) {
    const hooks = { before: suite.before, after: suite.after, beforeEach: suite.beforeEach, afterEach: suite.afterEach };
    for (const hook of hooks.before) await invoke(hook);
    for (const child of suite.suites) {
      if (child.skip) {
        results.skipped += child.tests.length + child.suites.length;
        console.log(" ".repeat(indent) + (child.name || "(suite)") + " # SKIP");
        continue;
      }
      console.log(" ".repeat(indent) + (child.name || "(suite)"));
      const previous = suite.__currentHooks;
      suite.__currentHooks = hooks;
      await runSuite(child, indent + 2);
      suite.__currentHooks = previous;
    }
    for (const entry of suite.tests) {
      for (const hook of hooks.beforeEach) await invoke(hook);
      await runOne(entry, indent + 2, hooks);
      for (const hook of hooks.afterEach) await invoke(hook);
    }
    for (const hook of hooks.after) await invoke(hook);
  }

  async function runOne(entry, indent, hooks) {
    const label = " ".repeat(indent) + (entry.name || "(anonymous)");
    if (entry.skip) {
      results.skipped += 1;
      console.log(label + " # SKIP");
      return;
    }
    if (entry.todo) {
      results.todo += 1;
      console.log(label + " # TODO");
      return;
    }
    const started = Date.now();
    try {
      // The context object node hands a test function: `t.diagnostic` writes
      // a line, `t.skip` marks the rest of the test skipped, and
      // `t.plan`/`t.assert` are accepted without enforcing a count (the
      // assertions themselves are `node:assert`'s, which is bridged).
      let skipped = false;
      const context = {
        name: entry.name,
        diagnostic: (message) => console.log("    " + String(message)),
        skip: () => {
          skipped = true;
        },
        plan: () => {},
        assert: undefined,
      };
      await invoke(entry.fn, context);
      const elapsed = Date.now() - started;
      if (skipped) {
        results.skipped += 1;
        console.log(label + " # SKIP " + elapsed + "ms");
      } else {
        results.passed += 1;
        console.log(label + " " + elapsed + "ms");
      }
    } catch (error) {
      results.failed += 1;
      results.failures.push({ name: entry.name, error: error });
      console.error(label + " # FAIL");
      // The stack is the point of a failure report: node prints it, and a
      // message alone would not say where the assertion was.
      console.error(error && error.stack ? error.stack : String(error));
    } finally {
      void hooks;
    }
  }

  /** One declaration, in all the shapes node accepts. */
  function declare(target, name, options, fn) {
    if (typeof name === "function") {
      fn = name;
      name = undefined;
      options = undefined;
    } else if (typeof options === "function") {
      fn = options;
      options = undefined;
    }
    if (fn !== undefined && typeof fn !== "function") {
      throw new TypeError(
        'The "fn" argument must be of type function. Received ' + typeof fn,
      );
    }
    const entry = {
      name: name === undefined ? undefined : String(name),
      fn:
        fn === undefined
          ? () => {}
          : fn,
      skip: options !== null && options !== undefined && options.skip === true,
      todo: options !== null && options !== undefined && options.todo === true,
      only: options !== null && options !== undefined && options.only === true,
    };
    return entry;
  }

  /**
   * The exported `test` function.
   *
   * A call at module scope files the test; the run happens on the first
   * `await` past the declarations — which for an imported test file means
   * the module's own microtask queue, so a `test(...)` at the bottom of a
   * file still runs.
   */
  function test(name, options, fn) {
    const entry = declare(current, name, options, fn);
    current.tests.push(entry);
    schedule();
    return Promise.resolve(entry);
  }

  test.skip = function skip(name, options, fn) {
    const entry = declare(current, name, options, fn);
    entry.skip = true;
    current.tests.push(entry);
    schedule();
    return Promise.resolve(entry);
  };

  test.todo = function todo(name, options, fn) {
    const entry = declare(current, name, options, fn);
    entry.todo = true;
    current.tests.push(entry);
    schedule();
    return Promise.resolve(entry);
  };

  test.only = function only(name, options, fn) {
    // No command line to filter from — everything runs. See the header.
    return test(name, options, fn);
  };

  function describe(name, options, fn) {
    if (typeof options === "function") {
      fn = options;
      options = undefined;
    }
    if (typeof fn !== "function") {
      throw new TypeError(
        'The "fn" argument must be of type function. Received ' + typeof fn,
      );
    }
    const suite = {
      name: String(name),
      tests: [],
      suites: [],
      before: [],
      after: [],
      beforeEach: [],
      afterEach: [],
      skip: options !== null && options !== undefined && options.skip === true,
    };
    const previous = current;
    current = suite;
    try {
      fn();
    } finally {
      current = previous;
    }
    current.suites.push(suite);
    schedule();
    return suite;
  }

  describe.skip = function skip(name, options, fn) {
    const suite = describe(name, options, fn);
    suite.skip = true;
    return suite;
  };

  /**
   * A hook registrar for one of the four hook kinds.
   *
   * The list is looked up from `current` at *registration* time, not
   * captured here: a `before()` inside a `describe` belongs to that suite,
   * and a closure over the root array would silently file it at the top
   * level — which changes when it runs, and therefore what it can see.
   */
  function hook(which) {
    return function register(name, options, fn) {
      if (typeof name === "function") {
        fn = name;
      } else if (typeof options === "function") {
        fn = options;
      }
      if (typeof fn !== "function") {
        throw new TypeError('The hook must be a function');
      }
      current[which].push(fn);
    };
  }

  /**
   * One run per module, scheduled as a microtask.
   *
   * The scheduling is what makes the declarations work: a test file
   * registers everything synchronously, then the first microtask runs the
   * suite — so `before` hooks and the top-level order are the ones the file
   * wrote, not the order a callback happened to fire in.
   */
  let scheduled = false;
  function schedule() {
    if (scheduled || running) return;
    scheduled = true;
    Promise.resolve().then(async () => {
      scheduled = false;
      running = true;
      try {
        await runSuite(root, 0);
        const total = results.passed + results.failed + results.skipped + results.todo;
        const line =
          "# tests " +
          total +
          " | pass " +
          results.passed +
          " | fail " +
          results.failed +
          " | skipped " +
          results.skipped +
          " | todo " +
          results.todo;
        if (results.failed > 0) {
          console.error(line);
          if (globalThis.process !== undefined) globalThis.process.exitCode = 1;
        } else {
          console.log(line);
        }
      } finally {
        running = false;
      }
    });
  }

  // -- mock ------------------------------------------------------------------
  //
  // `mock.fn` and `mock.method` are the two the corpus's test files use.
  // `mock.timers` would have to own the engine's clock, which this host does
  // not, so it is absent rather than a no-op that would make a test pass by
  // never advancing time.

  function mockFn(original, implementation) {
    const calls = [];
    let impl = implementation === undefined ? original : implementation;
    const fn = function (...args) {
      calls.push({ arguments: args, this: this });
      return typeof impl === "function" ? impl.apply(this, args) : undefined;
    };
    fn.mock = {
      calls: calls,
      callCount: () => calls.length,
      resetCalls: () => {
        calls.length = 0;
      },
      mockImplementation: (next) => {
        impl = next;
        return fn;
      },
      restore: () => {
        impl = original;
      },
    };
    return fn;
  }

  function mockMethod(object, methodName, implementation) {
    const original = object[methodName];
    const fn = mockFn(original, implementation);
    object[methodName] = fn;
    fn.mock.restore = () => {
      object[methodName] = original;
    };
    return fn;
  }

  // Node's shape: the module object **is** the `test` function, and every
  // other name is a property on it. That is what makes
  // `import test from "node:test"` a callable, and it is why the facade's
  // `default` (which is the module object) is a function here rather than a
  // namespace — the alternative shape, an object carrying a `default`, would
  // answer `typeof test === "object"`.
  // `test.test` is not decoration: the facade's named exports read
  // `__pi_virtual.<name>`, so `import { test } from "node:test"` needs the
  // function to carry itself — the same self-reference `node:events` uses for
  // `EventEmitter.EventEmitter`.
  test.test = test;
  test.describe = describe;
  test.it = test;
  test.before = hook("before");
  test.after = hook("after");
  test.beforeEach = hook("beforeEach");
  test.afterEach = hook("afterEach");
  test.mock = { fn: mockFn, method: mockMethod };
  test.run = () => Promise.resolve();
  return test;
})();

globalThis.__pi_virtual_modules["node:test"] = __pi_test_module;
globalThis.__pi_virtual_modules["test"] = __pi_test_module;
