//! Port of `packages/codemode/test/portable.test.ts`: the in-thread and remote sandboxes.

mod common;

use common::clone_json;
use futures::future::BoxFuture;
use pi_codemode::{
    serve_codemode_remote, AbortSignal, CodemodeErrorKind, CodemodeOutputItem, CodemodeRemote,
    CodemodeSandbox, CodemodeTool, Deadline, ExecuteOptions, InlineOptions, RemoteExchange,
    RemoteOptions, RemoteRequest, SandboxOptions, ServeOptions,
};
use serde_json::{json, Map};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

fn infinite() -> ExecuteOptions {
    ExecuteOptions {
        timeout: Deadline::Infinite,
        ..ExecuteOptions::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inline_fails_a_script_that_computes_past_its_interrupt_budget_as_a_timeout() {
    let sandbox = CodemodeSandbox::inline(
        SandboxOptions::default(),
        InlineOptions {
            interrupt_budget: 1_000,
            ..InlineOptions::default()
        },
    )
    .unwrap();
    for code in ["while (true) {}", "while (true) await null"] {
        let result = sandbox.execute(code, infinite()).await.unwrap();
        let error = result.error().expect("failure");
        assert_eq!(error.kind, CodemodeErrorKind::Timeout, "{code}");
        assert_eq!(
            error.message, "Execution exceeded its interrupt budget of 1000",
            "{code}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inline_counts_the_budget_across_waits_on_tools() {
    let sandbox = CodemodeSandbox::inline(
        SandboxOptions {
            tools: vec![CodemodeTool::sync("tick", |_| Ok(Some(json!(1))))],
            ..SandboxOptions::default()
        },
        InlineOptions {
            interrupt_budget: 1_000,
            ..InlineOptions::default()
        },
    )
    .unwrap();
    let result = sandbox
        .execute(
            "for (;;) { for (let i = 0; i < 1e5; i++); await tools.tick(); }",
            ExecuteOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        result.error().expect("failure").kind,
        CodemodeErrorKind::Timeout
    );
    assert!(result.calls.len() > 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inline_honours_the_deadline_while_waiting_on_a_tool() {
    let sandbox = CodemodeSandbox::inline(
        SandboxOptions {
            tools: vec![CodemodeTool::new("hang", |_, _| std::future::pending())],
            ..SandboxOptions::default()
        },
        InlineOptions::default(),
    )
    .unwrap();
    let result = sandbox
        .execute(
            "await tools.hang()",
            ExecuteOptions {
                timeout: Deadline::After(Duration::from_millis(100)),
                ..ExecuteOptions::default()
            },
        )
        .await
        .unwrap();
    let error = result.error().expect("failure");
    assert_eq!(error.kind, CodemodeErrorKind::Timeout);
    assert_eq!(error.message, "Execution timed out after 100 ms");
}

/// An in-process remote that records what crosses the boundary, cloned as a transport would.
#[derive(Clone, Default)]
struct RecordingRemote {
    serve: ServeOptions,
    exchanges: Arc<Mutex<Vec<usize>>>,
    started: Arc<AtomicUsize>,
    finished: Arc<AtomicUsize>,
}

impl RecordingRemote {
    fn with(serve: ServeOptions) -> Self {
        Self {
            serve,
            ..Self::default()
        }
    }

    fn options(&self, interrupt_budget: Option<u64>) -> RemoteOptions {
        let remote = self.clone();
        RemoteOptions {
            remote: Arc::new(move || Ok(Arc::new(remote.clone()) as Arc<dyn CodemodeRemote>)),
            interrupt_budget,
        }
    }

    async fn all_served(&self) {
        while self.finished.load(Ordering::SeqCst) < self.started.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

impl CodemodeRemote for RecordingRemote {
    fn execute(
        &self,
        request: RemoteRequest,
        exchange: RemoteExchange,
    ) -> BoxFuture<'static, Result<(), String>> {
        let exchanges = self.exchanges.clone();
        let wrapped: RemoteExchange = Arc::new(move |messages| {
            exchanges.lock().unwrap().push(messages.len());
            let exchange = exchange.clone();
            Box::pin(async move { Ok(clone_json(&exchange(clone_json(&messages)).await?)) })
        });
        self.started.fetch_add(1, Ordering::SeqCst);
        let finished = self.finished.clone();
        let serving = serve_codemode_remote(clone_json(&request), wrapped, self.serve);
        Box::pin(async move {
            serving.await;
            finished.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_runs_tools_in_the_caller_and_the_script_on_the_remote() {
    let remote = RecordingRemote::with(ServeOptions::default());
    let seen: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let recorder = seen.clone();
    let sandbox = CodemodeSandbox::remote(
        SandboxOptions {
            tools: vec![CodemodeTool::sync("add", move |args| {
                let args = args.unwrap();
                recorder.lock().unwrap().push(args.clone());
                Ok(Some(json!(args["a"].as_i64().unwrap() + 1)))
            })],
            ..SandboxOptions::default()
        },
        remote.options(None),
    )
    .unwrap();
    let mut store = Map::new();
    store.insert("k".into(), json!(1));
    let result = sandbox
        .execute(
            "text('hi'); return await tools.add({ a: 1 })",
            ExecuteOptions {
                store,
                ..ExecuteOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(result.value(), Some(&json!(2)));
    assert_eq!(
        result.output,
        vec![CodemodeOutputItem::Text {
            text: "hi".into(),
            console: false
        }]
    );
    assert_eq!(*seen.lock().unwrap(), vec![json!({"a": 1})]);
    assert_eq!(result.calls[0].name, "add");
    remote.all_served().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_batches_output_instead_of_making_one_exchange_per_line() {
    let remote = RecordingRemote::with(ServeOptions::default());
    let sandbox = CodemodeSandbox::remote(SandboxOptions::default(), remote.options(None)).unwrap();
    let result = sandbox
        .execute(
            "for (let i = 0; i < 5000; i++) console.log(i); return 'ok'",
            ExecuteOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(result.value(), Some(&json!("ok")));
    assert_eq!(result.output.len(), 5000);
    assert_eq!(
        result.output[4999],
        CodemodeOutputItem::Text {
            text: "4999".into(),
            console: true
        }
    );
    assert!(remote.exchanges.lock().unwrap().len() <= 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_caps_the_interrupt_budget_and_memory_at_the_remotes_limits() {
    let remote = RecordingRemote::with(ServeOptions {
        max_interrupt_budget: Some(1_000),
        max_memory_limit_bytes: Some(8 * 1024 * 1024),
    });
    let sandbox = CodemodeSandbox::remote(
        SandboxOptions::default(),
        remote.options(Some(1_000_000_000)),
    )
    .unwrap();
    let result = sandbox
        .execute("while (true) {}", ExecuteOptions::default())
        .await
        .unwrap();
    let error = result.error().expect("failure");
    assert_eq!(error.kind, CodemodeErrorKind::Timeout);
    assert_eq!(
        error.message,
        "Execution exceeded its interrupt budget of 1000"
    );

    let memory = sandbox
        .execute(
            "const parts = []; for (;;) parts.push('x'.repeat(1 << 20) + parts.length);",
            ExecuteOptions::default(),
        )
        .await
        .unwrap();
    assert!(!memory.is_ok());
    assert!(
        format!("{memory:?}").contains("out of memory"),
        "{memory:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_is_told_to_stop_when_the_caller_aborts() {
    let remote = RecordingRemote::with(ServeOptions::default());
    let started = Arc::new(Notify::new());
    let notify = started.clone();
    let sandbox = Arc::new(
        CodemodeSandbox::remote(
            SandboxOptions {
                tools: vec![CodemodeTool::new("hang", move |_, _| {
                    notify.notify_one();
                    std::future::pending()
                })],
                ..SandboxOptions::default()
            },
            remote.options(None),
        )
        .unwrap(),
    );
    let controller = AbortSignal::new();
    let pending = {
        let sandbox = sandbox.clone();
        let signal = controller.clone();
        tokio::spawn(async move {
            sandbox
                .execute(
                    "await tools.hang(); return 'never'",
                    ExecuteOptions {
                        signal: Some(signal),
                        ..ExecuteOptions::default()
                    },
                )
                .await
        })
    };
    started.notified().await;
    controller.abort();
    let result = pending.await.unwrap().unwrap();
    assert_eq!(
        result.error().expect("failure").kind,
        CodemodeErrorKind::Aborted
    );
    // The remote's pending exchange is answered with "stop", so its VM is disposed and serving ends.
    tokio::time::timeout(Duration::from_secs(5), remote.all_served())
        .await
        .expect("the remote stopped");
}

struct FailingRemote(Result<(), String>);

impl CodemodeRemote for FailingRemote {
    fn execute(
        &self,
        _: RemoteRequest,
        _: RemoteExchange,
    ) -> BoxFuture<'static, Result<(), String>> {
        Box::pin(std::future::ready(self.0.clone()))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_reports_a_failing_or_vanishing_remote_as_a_sandbox_error() {
    let options =
        |remote: Arc<dyn Fn() -> Result<Arc<dyn CodemodeRemote>, String> + Send + Sync>| {
            CodemodeSandbox::remote(
                SandboxOptions::default(),
                RemoteOptions {
                    remote,
                    interrupt_budget: None,
                },
            )
            .unwrap()
        };
    let failing = options(Arc::new(|| {
        Ok(Arc::new(FailingRemote(Err("object reset".into()))) as Arc<dyn CodemodeRemote>)
    }));
    let result = failing
        .execute("return 1", Default::default())
        .await
        .unwrap();
    let error = result.error().expect("failure");
    assert_eq!(error.kind, CodemodeErrorKind::Sandbox);
    assert_eq!(error.message, "Remote sandbox failed: object reset");

    let silent = options(Arc::new(|| {
        Ok(Arc::new(FailingRemote(Ok(()))) as Arc<dyn CodemodeRemote>)
    }));
    let result = silent
        .execute("return 1", Default::default())
        .await
        .unwrap();
    let error = result.error().expect("failure");
    assert_eq!(error.kind, CodemodeErrorKind::Sandbox);
    assert_eq!(
        error.message,
        "Remote sandbox returned before the script settled"
    );

    let unreachable = options(Arc::new(|| Err("no binding".to_string())));
    let result = unreachable
        .execute("return 1", Default::default())
        .await
        .unwrap();
    let error = result.error().expect("failure");
    assert_eq!(error.kind, CodemodeErrorKind::Sandbox);
    assert_eq!(
        error.message,
        "Failed to reach the remote sandbox: no binding"
    );
}
