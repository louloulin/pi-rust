//! `node:test` — the runner, and the tests it runs.
//!
//! An extension that imports `node:test` at the top of a file fails the whole
//! package at link time without this module, and twelve references in the
//! corpus do exactly that. So the assertion here is not "the import linked"
//! — a stub would pass that — but that the declared tests *ran*: a passing
//! one is reported as passing, a failing one is reported and marks the
//! process, and the hooks fire in node's order around them.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// A unique scratch directory, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_node_test/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn as_str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Load one extension and run its tool, returning the tool's `details`.
fn probe(name: &str, source: &str) -> serde_json::Value {
    rt().block_on(async {
        let scratch = Scratch::new(name);
        let host = JsExtensionHost::with_options(HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: scratch.as_str(),
                project_trusted: true,
            },
            ..HostOptions::default()
        })
        .await
        .expect("host");
        host.load(
            ExtensionEntry {
                source: PathBuf::from(format!("/tmp/pi_node_test/{name}.mjs")),
                id: name.to_string(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load probe extension");
        let outcome = host
            .execute_tool(name, &json!({ "dir": scratch.as_str() }).to_string())
            .await
            .expect("execute probe");
        assert!(!outcome.is_error, "{outcome:?}");
        outcome.details.expect("details")
    })
}

/// The declared tests run, hooks fire in order, and the three reporting
/// states are distinguishable.
#[test]
fn declared_tests_run_and_report_the_way_node_reports_them() {
    let details = probe(
        "node_test_run",
        r#"
            import test, { describe, it, before, after, beforeEach, afterEach } from "node:test";
            import assert from "node:assert";

            // Where the tests write what they observed. The runner is
            // scheduled as a microtask, so the tool reads it after a tick.
            globalThis.__pi_test_probe = { order: [], values: [], skipped: false, todo: false };

            before(() => globalThis.__pi_test_probe.order.push("before"));
            after(() => globalThis.__pi_test_probe.order.push("after"));

            test("a synchronous test runs", () => {
                globalThis.__pi_test_probe.order.push("sync");
                assert.strictEqual(1 + 1, 2);
            });

            test("an async test is awaited", async () => {
                await Promise.resolve();
                globalThis.__pi_test_probe.order.push("async");
            });

            test("a failing test is reported", () => {
                globalThis.__pi_test_probe.order.push("failing");
                assert.fail("this one is meant to fail");
            });

            test.skip("a skipped test does not run", () => {
                globalThis.__pi_test_probe.order.push("should-not-appear");
            });

            test.todo("a todo is recorded, not run", () => {
                globalThis.__pi_test_probe.order.push("should-not-appear-either");
            });

            describe("a nested suite", () => {
                beforeEach(() => globalThis.__pi_test_probe.order.push("beforeEach"));
                it("runs inside it", () => {
                    globalThis.__pi_test_probe.order.push("nested");
                });
            });

            export default function (pi) {
                pi.registerTool({
                    name: "node_test_run",
                    label: "node test run",
                    description: "reads what the runner did",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        // One tick for the runner's microtask, plus slack for
                        // the async test inside it.
                        await new Promise((resolve) => setTimeout(resolve, 50));
                        const seen = globalThis.__pi_test_probe;
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                order: seen.order,
                                exitCode: globalThis.process.exitCode,
                                ran: seen.order.indexOf("sync") !== -1,
                                asyncRan: seen.order.indexOf("async") !== -1,
                                failingRan: seen.order.indexOf("failing") !== -1,
                                skipDidNotRun: seen.order.indexOf("should-not-appear") === -1,
                                todoDidNotRun:
                                    seen.order.indexOf("should-not-appear-either") === -1,
                            },
                        };
                    },
                });
            }
        "#,
    );

    let order: Vec<String> = details["order"]
        .as_array()
        .expect("order")
        .iter()
        .map(|v| v.as_str().expect("string").to_string())
        .collect();
    assert_eq!(details["ran"], json!(true), "{details}");
    assert_eq!(
        details["asyncRan"],
        json!(true),
        "an async test is awaited: {details}"
    );
    assert_eq!(details["failingRan"], json!(true), "{details}");
    assert_eq!(details["skipDidNotRun"], json!(true), "{details}");
    assert_eq!(details["todoDidNotRun"], json!(true), "{details}");

    // The hooks bracket the suite: `before` first, `after` last.
    assert_eq!(
        order.first().map(String::as_str),
        Some("before"),
        "{order:?}"
    );
    assert_eq!(order.last().map(String::as_str), Some("after"), "{order:?}");
    assert!(
        order.contains(&"beforeEach".to_string()),
        "a nested suite's beforeEach runs: {order:?}"
    );
    assert!(
        order.iter().position(|step| step == "beforeEach")
            < order.iter().position(|step| step == "nested"),
        "beforeEach runs before the test it wraps: {order:?}"
    );

    assert_eq!(
        details["exitCode"],
        json!(1),
        "a failing test marks the process, as node does: {details}"
    );
}

/// `mock.fn` counts calls and `mock.method` replaces and restores, which is
/// what the test files in the corpus use them for.
#[test]
fn mocks_count_calls_and_restore() {
    let details = probe(
        "node_test_mock",
        r#"
            import { mock } from "node:test";

            export default function (pi) {
                pi.registerTool({
                    name: "node_test_mock",
                    label: "node test mock",
                    description: "exercises mock",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const doubled = [];
                        const fn = mock.fn((value) => {
                            doubled.push(value);
                            return value * 2;
                        });
                        const results = [fn(1), fn(2), fn(3)];

                        const target = { greet: () => "original" };
                        const replacement = mock.method(target, "greet", () => "mocked");
                        const whileMocked = target.greet();
                        replacement.mock.restore();
                        const afterRestore = target.greet();

                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                results,
                                callCount: fn.mock.callCount(),
                                arguments: fn.mock.calls.map((call) => call.arguments),
                                whileMocked,
                                afterRestore,
                            },
                        };
                    },
                });
            }
        "#,
    );

    assert_eq!(details["results"], json!([2, 4, 6]), "{details}");
    assert_eq!(details["callCount"], json!(3), "{details}");
    assert_eq!(
        details["arguments"],
        json!([[1], [2], [3]]),
        "each call's arguments are recorded: {details}"
    );
    assert_eq!(details["whileMocked"], json!("mocked"), "{details}");
    assert_eq!(
        details["afterRestore"],
        json!("original"),
        "restore puts the original back: {details}"
    );
}
