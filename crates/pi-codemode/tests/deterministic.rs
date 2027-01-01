//! Port of `packages/codemode/test/deterministic.test.ts`. `start()` runs a script
//! deterministically with the caller answering its calls, so a durable host can replay it after a
//! restart. Every test runs on the thread sandbox and on the remote sandbox, whose transport
//! round-trips every message through JSON.

mod common;

use common::{new_sandbox, remote_options, Backend};
use pi_codemode::{
    CallTarget, CodemodeErrorKind, CodemodeHostCall, CodemodeOutcome, CodemodeResult, CodemodeRun,
    CodemodeRunOptions, CodemodeSandbox, HostOptions, SandboxOptions, ServeOptions,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const BUDGET: u64 = 50_000;
const STARTED_AT: f64 = 1_768_471_200_000.0; // 2026-01-15T10:00:00Z in ms since the epoch.

/// The first two `Math.random()` values with seed 0, and the first with seed 1. Pinned: a change
/// here changes what replayed scripts see, so it must change the fingerprint too.
const PINNED_SEED_ZERO: [f64; 2] = [0.3588899754427616, 0.6752904796446454];
const PINNED_FIRST_RANDOM: f64 = 0.18967728553554145;

fn sandbox(
    backend: Backend,
    memory_limit_bytes: Option<usize>,
    delay_first: bool,
) -> CodemodeSandbox {
    let options = SandboxOptions {
        memory_limit_bytes,
        ..SandboxOptions::default()
    };
    match backend {
        Backend::Remote => CodemodeSandbox::remote(
            options,
            remote_options(
                ServeOptions {
                    max_interrupt_budget: Some(BUDGET),
                    max_memory_limit_bytes: None,
                },
                delay_first,
            ),
        )
        .unwrap(),
        Backend::Host => CodemodeSandbox::host(options, HostOptions::default()).unwrap(),
        Backend::Inline => new_sandbox(Backend::Inline, options),
    }
}

type Answer = Arc<dyn Fn(&CodemodeHostCall) -> CodemodeOutcome + Send + Sync>;

struct Recorded {
    run: Arc<CodemodeRun>,
    calls: Arc<Mutex<Vec<CodemodeHostCall>>>,
    idles: Arc<Mutex<Vec<(u64, u64)>>>,
    events: Arc<Mutex<Vec<String>>>,
    fingerprint: Arc<Mutex<Option<String>>>,
}

impl Recorded {
    fn calls(&self) -> Vec<CodemodeHostCall> {
        self.calls.lock().unwrap().clone()
    }
    fn idles(&self) -> Vec<(u64, u64)> {
        self.idles.lock().unwrap().clone()
    }
    fn fingerprint(&self) -> String {
        self.fingerprint
            .lock()
            .unwrap()
            .clone()
            .expect("fingerprint")
    }
    async fn result(&self) -> CodemodeResult {
        tokio::time::timeout(Duration::from_secs(20), self.run.result())
            .await
            .expect("run result")
    }
}

#[derive(Default)]
struct Config {
    started_at: Option<f64>,
    seed: Option<u32>,
    answer: Option<Answer>,
    tools: Option<Vec<pi_codemode::CodemodeDeclaredTool>>,
    globals: Vec<pi_codemode::CodemodeDeclaredGlobal>,
    signal: Option<pi_codemode::AbortSignal>,
}

/// Start `code` with tools `echo` and `wait`. Every call but `wait` is answered at once, by
/// default with its argument, as result number 1, 2, ... with the clock at
/// `STARTED_AT + 1000 * seq`; `wait` is left for the test to answer.
fn start(sandbox: &CodemodeSandbox, code: &str, config: Config) -> Recorded {
    let calls: Arc<Mutex<Vec<CodemodeHostCall>>> = Arc::default();
    let idles: Arc<Mutex<Vec<(u64, u64)>>> = Arc::default();
    let events: Arc<Mutex<Vec<String>>> = Arc::default();
    let fingerprint: Arc<Mutex<Option<String>>> = Arc::default();
    let slot: Arc<OnceLock<Arc<CodemodeRun>>> = Arc::default();
    let seq = Arc::new(AtomicU64::new(0));
    let answer: Answer = config.answer.unwrap_or_else(|| {
        Arc::new(|call: &CodemodeHostCall| CodemodeOutcome::Ok(call.args.clone()))
    });

    let on_call = {
        let (calls, events, slot, seq) = (calls.clone(), events.clone(), slot.clone(), seq.clone());
        Arc::new(move |call: CodemodeHostCall| {
            calls.lock().unwrap().push(call.clone());
            events.lock().unwrap().push(format!("call {}", call.id));
            if call.name == "wait" {
                return;
            }
            // The number is taken now, in call order; the answer may arrive later and out of order.
            let number = seq.fetch_add(1, Ordering::SeqCst) + 1;
            let outcome = answer(&call);
            let slot = slot.clone();
            tokio::spawn(async move {
                let run = loop {
                    if let Some(run) = slot.get() {
                        break run.clone();
                    }
                    tokio::task::yield_now().await;
                };
                run.deliver(
                    number,
                    STARTED_AT + 1000.0 * number as f64,
                    call.id,
                    outcome,
                )
                .expect("deliver");
            });
        })
    };
    let mut options = CodemodeRunOptions::new(
        config.started_at.unwrap_or(STARTED_AT),
        config.seed.unwrap_or(1),
        on_call,
    );
    options.tools = config.tools.unwrap_or_else(|| {
        vec![
            pi_codemode::CodemodeDeclaredTool {
                name: "echo".into(),
                ..Default::default()
            },
            pi_codemode::CodemodeDeclaredTool {
                name: "wait".into(),
                ..Default::default()
            },
        ]
    });
    options.globals = config.globals;
    options.signal = config.signal;
    options.timeout = Some(Duration::from_secs(20));
    options.on_started = Some({
        let (fingerprint, events) = (fingerprint.clone(), events.clone());
        Arc::new(move |value| {
            *fingerprint.lock().unwrap() = Some(value);
            events.lock().unwrap().push("started".into());
        })
    });
    options.on_idle = Some({
        let (idles, events) = (idles.clone(), events.clone());
        Arc::new(move |seq, issued| {
            idles.lock().unwrap().push((seq, issued));
            events.lock().unwrap().push(format!("idle {seq}"));
        })
    });
    let run = Arc::new(sandbox.start(code, options).expect("start"));
    let _ = slot.set(run.clone());
    Recorded {
        run,
        calls,
        idles,
        events,
        fingerprint,
    }
}

fn plain(code: &str, sandbox: &CodemodeSandbox) -> Recorded {
    start(sandbox, code, Config::default())
}

async fn wait_for(check: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < deadline, "Condition was not reached");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn ok(value: Value) -> CodemodeOutcome {
    CodemodeOutcome::Ok(Some(value))
}

macro_rules! det_tests {
    ($($name:ident),+ $(,)?) => {
        $(
            mod $name {
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                async fn host() { super::$name(super::Backend::Host).await }
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                async fn remote() { super::$name(super::Backend::Remote).await }
            }
        )+
    };
}

async fn same_calls_and_output_for_same_start_seed_and_results(backend: Backend) {
    let code = r#"
        const values = [Date.now(), performance.now(), Math.random(), Math.random(), new Date().toISOString()];
        const first = await tools.echo(values);
        text(JSON.stringify([Date.now(), performance.now(), Math.random()]));
        return await tools.echo(first.concat(Math.random()));
    "#;
    let sandbox = sandbox(backend, None, false);
    let one = plain(code, &sandbox);
    let two = plain(code, &sandbox);
    let (a, b) = (one.result().await, two.result().await);
    // Call durations are wall-clock time; everything else is the same.
    let timeless = |result: &CodemodeResult| {
        (
            result.outcome.clone(),
            result.output.clone(),
            result
                .calls
                .iter()
                .map(|c| (c.name.clone(), c.status))
                .collect::<Vec<_>>(),
            result.during,
        )
    };
    assert_eq!(timeless(&a), timeless(&b));
    assert_eq!(one.calls(), two.calls());
    // The clock: started_at, then the time of the result being processed; performance.now()
    // counts from started_at.
    let first = one.calls()[0].args.clone().unwrap();
    assert_eq!(first[0], json!(STARTED_AT as i64));
    assert_eq!(first[1], json!(0));
    assert_eq!(first[4], json!("2026-01-15T10:00:00.000Z"));
    let random = first[2].as_f64().unwrap();
    let printed: Vec<f64> = match &a.output[0] {
        pi_codemode::CodemodeOutputItem::Text { text, .. } => serde_json::from_str(text).unwrap(),
        other => panic!("{other:?}"),
    };
    assert_eq!(printed[..2], [STARTED_AT + 1000.0, 1000.0]);
    assert_eq!(random, PINNED_FIRST_RANDOM);

    // The seed decides the random values, not the start time.
    let later = start(
        &sandbox,
        code,
        Config {
            started_at: Some(STARTED_AT + 5000.0),
            ..Default::default()
        },
    );
    let reseeded = start(
        &sandbox,
        code,
        Config {
            seed: Some(2),
            ..Default::default()
        },
    );
    later.result().await;
    reseeded.result().await;
    assert_eq!(
        later.calls()[0].args.as_ref().unwrap()[2].as_f64().unwrap(),
        random
    );
    assert_ne!(
        reseeded.calls()[0].args.as_ref().unwrap()[2]
            .as_f64()
            .unwrap(),
        random
    );
    // Seed 0 has its own values.
    let zero = start(
        &sandbox,
        "return [Math.random(), Math.random()]",
        Config {
            seed: Some(0),
            ..Default::default()
        },
    );
    let zero_result = zero.result().await;
    assert_eq!(zero_result.value(), Some(&json!(PINNED_SEED_ZERO)));
    assert!(!PINNED_SEED_ZERO.contains(&random));
}

async fn runs_without_weakref_and_in_utc(backend: Backend) {
    let sandbox = sandbox(backend, None, false);
    let code = "return [new Date(0).getHours(), new Date(0).getTimezoneOffset(), typeof WeakRef, typeof FinalizationRegistry, new Date(2026, 0, 15, 10).toISOString(), String(new Date(0))]";
    let result = plain(code, &sandbox).result().await;
    assert_eq!(
        result.value(),
        Some(&json!([
            0,
            0,
            "undefined",
            "undefined",
            "2026-01-15T10:00:00.000Z",
            "Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)"
        ]))
    );
    // execute() is unchanged: every intrinsic.
    let plain_run = sandbox
        .execute(
            "return [typeof WeakRef, typeof FinalizationRegistry]",
            Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(plain_run.value(), Some(&json!(["function", "function"])));
}

async fn applies_results_in_seq_order(backend: Backend) {
    let sandbox = sandbox(backend, None, false);
    let recorded = plain(
        r#"const order = [];
        await Promise.all([tools.wait("a").then(() => order.push("a")), tools.wait("b").then(() => order.push("b"))]);
        return order;"#,
        &sandbox,
    );
    wait_for(|| recorded.calls().len() == 2 && recorded.idles().len() == 1).await;
    let calls = recorded.calls();
    // b is result 1 and a result 2, but a arrives first.
    recorded
        .run
        .deliver(2, STARTED_AT + 2000.0, calls[0].id, ok(Value::Null))
        .unwrap();
    recorded
        .run
        .deliver(1, STARTED_AT + 1000.0, calls[1].id, ok(Value::Null))
        .unwrap();
    assert_eq!(recorded.result().await.value(), Some(&json!(["b", "a"])));
    // No idle after the last result: the script finished in that drain, and the host stopped the VM.
    assert_eq!(recorded.idles(), vec![(0, 2), (1, 2)]);
}

async fn reports_the_fingerprint_and_calls_issued_after_each_result(backend: Backend) {
    let sandbox = sandbox(backend, Some(64 * 1024 * 1024), false);
    let recorded = plain(
        "await tools.echo(1); await Promise.all([tools.echo(2), tools.echo(3)]);",
        &sandbox,
    );
    assert!(recorded.result().await.is_ok());
    assert_eq!(
        recorded.events.lock().unwrap()[..3],
        ["started", "call 1", "idle 0"]
    );
    assert_eq!(recorded.idles(), vec![(0, 1), (1, 3), (2, 3)]);
    let calls: Vec<_> = recorded
        .calls()
        .iter()
        .map(|c| (c.id, c.target, c.name.clone(), c.args.clone()))
        .collect();
    assert_eq!(
        calls,
        vec![
            (1, CallTarget::Tool, "echo".to_string(), Some(json!(1))),
            (2, CallTarget::Tool, "echo".to_string(), Some(json!(2))),
            (3, CallTarget::Tool, "echo".to_string(), Some(json!(3))),
        ]
    );
    let fingerprint = recorded.fingerprint();
    let parts: Vec<&str> = fingerprint.split(", ").collect();
    assert!(parts[0].starts_with("rquickjs-core "), "{fingerprint}");
    assert!(
        parts[1].starts_with("prelude ") && parts[1].len() == "prelude ".len() + 8,
        "{fingerprint}"
    );
    assert!(parts[2].starts_with("deterministic "), "{fingerprint}");
    assert!(parts[3].starts_with("stack "), "{fingerprint}");
    assert_eq!(parts[4], "heap 67108864");
    if backend == Backend::Remote {
        assert_eq!(parts[5], format!("budget {BUDGET}"));
    } else {
        assert_eq!(parts[5], "budget none");
    }

    let same = plain("return 1", &sandbox);
    let other = plain(
        "return 1",
        &self::sandbox(backend, Some(32 * 1024 * 1024), false),
    );
    same.result().await;
    other.result().await;
    assert_eq!(same.fingerprint(), fingerprint);
    assert_ne!(other.fingerprint(), fingerprint);
}

async fn numbers_calls_to_globals_with_tools_and_answers_errors_as_rejections(backend: Backend) {
    let sandbox = sandbox(backend, None, false);
    let recorded = start(
        &sandbox,
        r#"const found = await search("x", 2);
        try { await tools.echo("fail"); } catch (error) { text(error.message); }
        return found;"#,
        Config {
            globals: vec![pi_codemode::CodemodeDeclaredGlobal {
                name: "search".into(),
                spread: true,
            }],
            answer: Some(Arc::new(|call| {
                if call.args == Some(json!("fail")) {
                    CodemodeOutcome::Err {
                        message: "no".into(),
                        properties: None,
                    }
                } else if call.name == "search" {
                    ok(json!(["found"]))
                } else {
                    CodemodeOutcome::Ok(call.args.clone())
                }
            })),
            ..Default::default()
        },
    );
    let result = recorded.result().await;
    let calls = recorded.calls();
    assert_eq!(
        calls[0],
        CodemodeHostCall {
            id: 1,
            target: CallTarget::Global,
            name: "search".into(),
            args: Some(json!(["x", 2])),
        }
    );
    assert_eq!(result.value(), Some(&json!(["found"])));
    assert_eq!(
        result.output,
        vec![pi_codemode::CodemodeOutputItem::Text {
            text: "no".into(),
            console: false
        }]
    );
    assert_eq!(
        (calls[1].id, calls[1].target, calls[1].name.as_str()),
        (2, CallTarget::Tool, "echo")
    );
    // Calls to globals count as issued calls too.
    assert_eq!(recorded.idles()[..2], [(0, 1), (1, 2)]);
    assert_eq!(result.calls.len(), 1);
    assert_eq!(result.calls[0].name, "echo");
    assert_eq!(
        result.calls[0].status,
        pi_codemode::CodemodeCallStatus::Error
    );
}

async fn keeps_the_clock_monotonic_and_rejects_a_non_finite_clock_value(backend: Backend) {
    let sandbox = sandbox(backend, None, false);
    let recorded = plain(
        "const before = Date.now(); await tools.wait(1); return [before, Date.now(), performance.now()]",
        &sandbox,
    );
    wait_for(|| recorded.calls().len() == 1).await;
    let error = recorded
        .run
        .deliver(1, f64::NAN, 1, ok(Value::Null))
        .unwrap_err();
    assert!(error.to_string().contains("not a finite number"), "{error}");
    // A resumed host whose clock is behind the run's start.
    recorded
        .run
        .deliver(1, STARTED_AT - 2000.0, 1, ok(Value::Null))
        .unwrap();
    assert_eq!(
        recorded.result().await.value(),
        Some(&json!([STARTED_AT as i64, STARTED_AT as i64, 0]))
    );
}

async fn reports_the_result_the_vm_was_processing_when_the_script_ended(backend: Backend) {
    let sandbox = sandbox(backend, None, false);
    let returned = plain("await tools.echo(1); return await tools.echo(2)", &sandbox);
    let thrown = plain(
        "await tools.echo(1); await Promise.all([tools.echo(2), tools.echo(3)]); throw new Error('x')",
        &sandbox,
    );
    let first = plain("return 1", &sandbox);
    let returned = returned.result().await;
    assert_eq!(returned.value(), Some(&json!(2)));
    assert_eq!(
        returned.during,
        Some(pi_codemode::CodemodeDuring { seq: 2, issued: 2 })
    );
    let thrown = thrown.result().await;
    assert!(!thrown.is_ok());
    assert_eq!(
        thrown.during,
        Some(pi_codemode::CodemodeDuring { seq: 3, issued: 3 })
    );
    assert_eq!(
        first.result().await.during,
        Some(pi_codemode::CodemodeDuring { seq: 0, issued: 0 })
    );
    let plain_run = sandbox
        .execute("return 1", Default::default())
        .await
        .unwrap();
    assert_eq!(plain_run.during, None);
}

async fn rejects_with_an_error_carrying_the_answers_properties(backend: Backend) {
    let sandbox = sandbox(backend, None, false);
    let recorded = start(
        &sandbox,
        "try { await tools.echo(1); } catch (e) { return [e instanceof Error, e.message, e.name, e.structuredOutput]; }",
        Config {
            answer: Some(Arc::new(|_| CodemodeOutcome::Err {
                message: "denied".into(),
                properties: Some(json!({"structuredOutput": {"code": 7}, "name": "Ignored", "message": "ignored"})),
            })),
            ..Default::default()
        },
    );
    assert_eq!(
        recorded.result().await.value(),
        Some(&json!([true, "denied", "Error", {"code": 7}]))
    );
}

async fn rejects_invalid_properties_and_tools_sharing_a_script_name(backend: Backend) {
    let sandbox = sandbox(backend, None, false);
    let recorded = plain("return await tools.wait(1)", &sandbox);
    wait_for(|| recorded.calls().len() == 1).await;
    for properties in [Value::Null, json!([1])] {
        let error = recorded
            .run
            .deliver(
                1,
                STARTED_AT,
                1,
                CodemodeOutcome::Err {
                    message: "x".into(),
                    properties: Some(properties),
                },
            )
            .unwrap_err();
        assert!(error.to_string().contains("not an object"), "{error}");
    }
    recorded
        .run
        .deliver(1, STARTED_AT, 1, ok(json!(1)))
        .unwrap();
    assert_eq!(recorded.result().await.value(), Some(&json!(1)));

    let mut options = CodemodeRunOptions::new(STARTED_AT, 1, Arc::new(|_| {}));
    options.tools = vec![
        pi_codemode::CodemodeDeclaredTool {
            name: "a-b".into(),
            ..Default::default()
        },
        pi_codemode::CodemodeDeclaredTool {
            name: "a_b".into(),
            ..Default::default()
        },
    ];
    let error = sandbox
        .start("", options)
        .err()
        .expect("duplicate script names");
    assert!(
        error.to_string().contains("script names must be unique"),
        "{error}"
    );
}

async fn uses_the_script_names_the_run_passes(backend: Backend) {
    let sandbox = sandbox(backend, None, false);
    let recorded = start(
        &sandbox,
        "return [typeof tools.renamed, Object.keys(tools), ALL_TOOLS.map((tool) => tool.name)]",
        Config {
            tools: Some(vec![pi_codemode::CodemodeDeclaredTool {
                name: "my-tool".into(),
                js_name: Some("renamed".into()),
                description: None,
            }]),
            ..Default::default()
        },
    );
    assert_eq!(
        recorded.result().await.value(),
        Some(&json!(["function", ["renamed", "my-tool"], ["renamed"]]))
    );
}

async fn ends_with_an_error_the_script_cannot_catch_when_the_caller_aborts(backend: Backend) {
    let sandbox = sandbox(backend, None, false);
    let controller = pi_codemode::AbortSignal::new();
    let recorded = start(
        &sandbox,
        r#"try { await tools.wait(1); } catch { text("caught"); }
        text("after");"#,
        Config {
            signal: Some(controller.clone()),
            ..Default::default()
        },
    );
    wait_for(|| recorded.calls().len() == 1).await;
    controller.abort_with_reason("diverged");
    let result = recorded.result().await;
    let error = result.error().expect("failure");
    assert_eq!(error.kind, CodemodeErrorKind::Aborted);
    assert_eq!(error.message, "diverged");
    assert!(result.output.is_empty());
    // Answering a finished run is not an error.
    recorded
        .run
        .deliver(1, STARTED_AT, 1, ok(Value::Null))
        .unwrap();
}

async fn is_finished_once_it_has_its_outcome(backend: Backend) {
    let sandbox = sandbox(backend, None, false);
    let recorded = plain("await tools.wait(1); return 2", &sandbox);
    wait_for(|| recorded.calls().len() == 1).await;
    assert!(!recorded.run.finished());
    recorded
        .run
        .deliver(1, STARTED_AT, 1, ok(Value::Null))
        .unwrap();
    recorded.result().await;
    assert!(recorded.run.finished());
}

async fn rejects_a_call_that_is_not_waiting_and_a_result_number_used_twice(backend: Backend) {
    let sandbox = sandbox(backend, None, false);
    let recorded = plain(
        "await Promise.all([tools.wait(1), tools.wait(2)])",
        &sandbox,
    );
    wait_for(|| recorded.calls().len() == 2).await;
    let run = &recorded.run;
    let message = |result: Result<(), pi_codemode::SandboxError>| result.unwrap_err().to_string();
    assert!(
        message(run.deliver(1, STARTED_AT, 99, ok(Value::Null))).contains("Call 99 is not waiting")
    );
    run.deliver(1, STARTED_AT, 1, ok(Value::Null)).unwrap();
    assert!(message(run.deliver(1, STARTED_AT, 2, ok(Value::Null))).contains("used once"));
    assert!(message(run.deliver(0, STARTED_AT, 2, ok(Value::Null))).contains("used once"));
    run.deliver(2, STARTED_AT, 2, ok(Value::Null)).unwrap();
    assert!(recorded.result().await.is_ok());
}

det_tests!(
    same_calls_and_output_for_same_start_seed_and_results,
    runs_without_weakref_and_in_utc,
    applies_results_in_seq_order,
    reports_the_fingerprint_and_calls_issued_after_each_result,
    numbers_calls_to_globals_with_tools_and_answers_errors_as_rejections,
    keeps_the_clock_monotonic_and_rejects_a_non_finite_clock_value,
    reports_the_result_the_vm_was_processing_when_the_script_ended,
    rejects_with_an_error_carrying_the_answers_properties,
    rejects_invalid_properties_and_tools_sharing_a_script_name,
    uses_the_script_names_the_run_passes,
    ends_with_an_error_the_script_cannot_catch_when_the_caller_aborts,
    is_finished_once_it_has_its_outcome,
    rejects_a_call_that_is_not_waiting_and_a_result_number_used_twice,
);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_transport_applies_results_in_seq_order_when_replies_are_reordered() {
    let sandbox = sandbox(Backend::Remote, None, true);
    let recorded = plain(
        r#"const order = [];
        await Promise.all([tools.wait("a").then(() => order.push("a")), tools.wait("b").then(() => order.push("b"))]);
        return order;"#,
        &sandbox,
    );
    wait_for(|| recorded.calls().len() == 2).await;
    let calls = recorded.calls();
    recorded
        .run
        .deliver(1, STARTED_AT + 1000.0, calls[0].id, ok(Value::Null))
        .unwrap();
    recorded
        .run
        .deliver(2, STARTED_AT + 2000.0, calls[1].id, ok(Value::Null))
        .unwrap();
    assert_eq!(recorded.result().await.value(), Some(&json!(["a", "b"])));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn execute_reads_the_real_clock_and_real_randomness() {
    let sandbox = CodemodeSandbox::host(SandboxOptions::default(), HostOptions::default()).unwrap();
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64;
    let first = sandbox
        .execute("return [Date.now(), Math.random()]", Default::default())
        .await
        .unwrap();
    let second = sandbox
        .execute("return [Date.now(), Math.random()]", Default::default())
        .await
        .unwrap();
    let values = |result: &CodemodeResult| -> Vec<f64> {
        serde_json::from_value(result.value().cloned().unwrap()).unwrap()
    };
    let (a, b) = (values(&first), values(&second));
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64;
    assert!(a[0] >= before && a[0] <= after);
    assert_ne!(a[1], b[1]);
}
