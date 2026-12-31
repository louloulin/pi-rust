//! Port of `packages/codemode/test/worker-lifetime.test.ts` for the thread host: admission,
//! prompt settling of cancelled runs, and exit accounting. The Node/Bun process-lifetime and the
//! Bun `terminate()` cases have no counterpart: a Rust thread is stopped through the interrupt flag
//! and the process does not wait for it.

use pi_codemode::{
    AbortSignal, CodemodeErrorKind, CodemodeRunOptions, CodemodeSandbox, CodemodeTool, Deadline,
    ExecuteOptions, HostOptions, SandboxOptions, WorkerExited,
};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

#[derive(Clone, Default)]
struct Accounting {
    acquired: Arc<AtomicUsize>,
    released: Arc<AtomicUsize>,
    started: Arc<AtomicUsize>,
    exits: Arc<Mutex<Vec<WorkerExited>>>,
}

impl Accounting {
    fn options(
        &self,
        deny: Option<&'static str>,
        fail_started: Option<&'static str>,
    ) -> HostOptions {
        let (acquired, released) = (self.acquired.clone(), self.released.clone());
        let (started, exits) = (self.started.clone(), self.exits.clone());
        HostOptions {
            acquire_worker: Some(Arc::new(move || {
                acquired.fetch_add(1, Ordering::SeqCst);
                if let Some(reason) = deny {
                    return Err(reason.to_string());
                }
                let released = released.clone();
                Ok(Box::new(move || {
                    released.fetch_add(1, Ordering::SeqCst);
                }) as Box<dyn FnOnce() + Send>)
            })),
            on_worker_started: Some(Arc::new(move |exited| {
                started.fetch_add(1, Ordering::SeqCst);
                exits.lock().unwrap().push(exited);
                match fail_started {
                    Some(reason) => Err(reason.to_string()),
                    None => Ok(()),
                }
            })),
        }
    }

    async fn all_exited(&self) {
        let exits: Vec<_> = self.exits.lock().unwrap().clone();
        for exited in exits {
            tokio::time::timeout(Duration::from_secs(10), exited)
                .await
                .expect("thread exits");
        }
    }
}

// #10748: reject admission before creating a thread, not by terminating an excess thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn does_not_start_a_thread_when_admission_is_denied() {
    let accounting = Accounting::default();
    let sandbox = CodemodeSandbox::host(
        SandboxOptions::default(),
        accounting.options(Some("worker capacity exhausted"), None),
    )
    .unwrap();
    let result = sandbox
        .execute("while (true) {}", Default::default())
        .await
        .unwrap();
    let error = result.error().expect("failure");
    assert_eq!(error.kind, CodemodeErrorKind::Sandbox);
    assert_eq!(error.message, "worker capacity exhausted");
    assert_eq!(accounting.acquired.load(Ordering::SeqCst), 1);
    assert_eq!(accounting.started.load(Ordering::SeqCst), 0);
    assert_eq!(accounting.released.load(Ordering::SeqCst), 0);
}

// #10748: exit accounting applies to successful executions and host-controlled runs too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_the_actual_exit_of_execute_and_start_threads() {
    let accounting = Accounting::default();
    let sandbox =
        CodemodeSandbox::host(SandboxOptions::default(), accounting.options(None, None)).unwrap();
    let result = sandbox
        .execute("return 1", Default::default())
        .await
        .unwrap();
    assert_eq!(result.value(), Some(&json!(1)));
    let run = sandbox
        .start(
            "return 2",
            CodemodeRunOptions::new(0.0, 0, Arc::new(|_| {})),
        )
        .unwrap();
    assert_eq!(run.result().await.value(), Some(&json!(2)));
    assert!(run.finished());
    assert_eq!(accounting.exits.lock().unwrap().len(), 2);
    accounting.all_exited().await;
    assert_eq!(accounting.acquired.load(Ordering::SeqCst), 2);
    // The release callback runs when the thread has exited, after `all_exited` saw the signal.
    let deadline = Instant::now() + Duration::from_secs(5);
    while accounting.released.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(accounting.released.load(Ordering::SeqCst), 2);
}

// #10748: a failing lifetime hook must not leak the thread it was handed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requests_termination_when_on_worker_started_fails() {
    let accounting = Accounting::default();
    let sandbox = CodemodeSandbox::host(
        SandboxOptions::default(),
        accounting.options(None, Some("lifetime hook failed")),
    )
    .unwrap();
    let result = sandbox
        .execute("while (true) {}", Default::default())
        .await
        .unwrap();
    let error = result.error().expect("failure");
    assert_eq!(error.kind, CodemodeErrorKind::Sandbox);
    assert_eq!(error.message, "lifetime hook failed");
    accounting.all_exited().await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while accounting.released.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(accounting.released.load(Ordering::SeqCst), 1);
}

#[derive(Clone, Copy, Debug)]
enum How {
    Abort,
    Timeout,
    Close,
}

// #10748: results settle without waiting for the thread to exit, and the interrupted thread
// exits soon after.
async fn settles_promptly_while_the_vm_spins(how: How) {
    let accounting = Accounting::default();
    let ready = Arc::new(Notify::new());
    let notify = ready.clone();
    let sandbox = Arc::new(
        CodemodeSandbox::host(
            SandboxOptions {
                tools: vec![CodemodeTool::new("ready", move |_, _| {
                    notify.notify_one();
                    std::future::ready(Ok(None))
                })],
                ..SandboxOptions::default()
            },
            accounting.options(None, None),
        )
        .unwrap(),
    );
    let controller = AbortSignal::new();
    let started = Instant::now();
    let pending = {
        let sandbox = sandbox.clone();
        let signal = controller.clone();
        tokio::spawn(async move {
            sandbox
                .execute(
                    r#"text("partial"); await tools.ready(); while (true) {}"#,
                    ExecuteOptions {
                        signal: Some(signal),
                        timeout: match how {
                            How::Timeout => Deadline::After(Duration::from_millis(300)),
                            _ => Deadline::Infinite,
                        },
                        ..ExecuteOptions::default()
                    },
                )
                .await
        })
    };
    ready.notified().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    match how {
        How::Abort => controller.abort_with_reason("cancelled"),
        How::Close => {
            let sandbox = sandbox.clone();
            tokio::spawn(async move { sandbox.close().await });
        }
        How::Timeout => {}
    }
    let result = pending.await.unwrap().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{how:?} took {:?}",
        started.elapsed()
    );
    let error = result.error().expect("failure");
    assert_eq!(
        error.kind,
        if matches!(how, How::Timeout) {
            CodemodeErrorKind::Timeout
        } else {
            CodemodeErrorKind::Aborted
        }
    );
    assert_eq!(
        result.output,
        vec![pi_codemode::CodemodeOutputItem::Text {
            text: "partial".into(),
            console: false
        }]
    );
    // The thread was interrupted: it exits, and the release callback follows.
    accounting.all_exited().await;
    // Neither close() nor a repeated close may replace the decided outcome.
    sandbox.close().await;
    assert_eq!(accounting.started.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settles_abort_promptly() {
    settles_promptly_while_the_vm_spins(How::Abort).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settles_timeout_promptly() {
    settles_promptly_while_the_vm_spins(How::Timeout).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settles_close_promptly() {
    settles_promptly_while_the_vm_spins(How::Close).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_the_execute_future_stops_the_vm() {
    let accounting = Accounting::default();
    let sandbox =
        CodemodeSandbox::host(SandboxOptions::default(), accounting.options(None, None)).unwrap();
    let execution = sandbox.execute("while (true) {}", Default::default());
    // Poll it long enough for the thread to start, then drop it.
    let _ = tokio::time::timeout(Duration::from_millis(200), execution).await;
    accounting.all_exited().await;
}
