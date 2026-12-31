//! Each execution gets its own OS thread and QuickJS VM.
//!
//! The thread keeps script execution off the executor: QuickJS runs synchronously, so a spinning
//! script on an executor thread would starve every other task on it. A fresh thread per run
//! keeps termination simple: a runaway script, including one that only spins the job queue, is
//! stopped through a shared interrupt flag that the VM polls, and cannot poison a later run.
//! Stopping requests the interrupt without waiting for the thread to exit, like the TypeScript
//! worker host: the result is decided as soon as the host asked the VM to stop.
//!
//! This is the Rust counterpart of the TypeScript `CodemodeSandbox` (worker thread) host.

use super::execution::{CodemodeSandbox, SandboxError, VmChannel, VmEvents, VmLauncher};
use super::protocol::{HostToVm, VmStartData, VmToHost};
use super::vm::{start_vm, StartVmOptions};
use crate::types::{CodemodeError, CodemodeErrorKind, SandboxOptions};
use futures::future::{BoxFuture, FutureExt, Shared};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use tokio::sync::oneshot;

/// Native stack of a VM thread. QuickJS frames are far smaller than the wasm frames the
/// TypeScript package budgets for, so this is generous.
pub const HOST_THREAD_STACK_SIZE: usize = 16 * 1024 * 1024;
/// QuickJS's own guard on recursion depth; trips well before [`HOST_THREAD_STACK_SIZE`] runs out.
/// About 1.4 KB per call frame in an unoptimized build, so a few thousand calls deep.
pub const HOST_MAX_STACK_SIZE: usize = 4 * 1024 * 1024;

/// Resolves when a VM thread has actually exited, which may be after the result and `close()`
/// resolve.
pub type WorkerExited = Shared<BoxFuture<'static, ()>>;

/// Reserves capacity immediately before a VM thread is created. Return `Err` to deny admission
/// without starting a thread, or a release callback that is called once when thread creation
/// fails or when the thread actually exits, not when the result resolves. The callback must not
/// panic.
pub type AcquireWorker =
    Arc<dyn Fn() -> Result<Box<dyn FnOnce() + Send>, String> + Send + Sync>;

/// Called once for each thread started by `execute()` or `start()`. Use it to keep the thread
/// counted against host concurrency limits until it exits. An `Err` fails the execution and
/// requests the thread's termination.
pub type OnWorkerStarted = Arc<dyn Fn(WorkerExited) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Default)]
pub struct HostOptions {
    pub acquire_worker: Option<AcquireWorker>,
    pub on_worker_started: Option<OnWorkerStarted>,
}

struct HostChannel {
    tx: Mutex<Option<mpsc::Sender<HostToVm>>>,
    interrupt: Arc<AtomicBool>,
}

impl VmChannel for HostChannel {
    fn post(&self, message: HostToVm) {
        if let Some(tx) = self.tx.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(message);
        }
    }

    fn stop(&self) -> BoxFuture<'static, ()> {
        self.interrupt.store(true, Ordering::SeqCst);
        // Closing the command channel ends the thread's loop once the script yields.
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        Box::pin(std::future::ready(()))
    }
}

pub struct HostLauncher {
    options: HostOptions,
}

impl HostLauncher {
    pub fn new(options: HostOptions) -> Self {
        Self { options }
    }
}

impl VmLauncher for HostLauncher {
    fn launch(
        &self,
        data: VmStartData,
        events: VmEvents,
    ) -> BoxFuture<'static, Result<Box<dyn VmChannel>, String>> {
        let options = self.options.clone();
        Box::pin(async move {
            let release = match &options.acquire_worker {
                Some(acquire) => Some(acquire()?),
                None => None,
            };
            let interrupt = Arc::new(AtomicBool::new(false));
            let (tx, rx) = mpsc::channel::<HostToVm>();
            let (exited_tx, exited_rx) = oneshot::channel::<()>();
            let exited: WorkerExited = async move {
                let _ = exited_rx.await;
            }
            .boxed()
            .shared();

            let thread_interrupt = interrupt.clone();
            let thread_events = events.clone();
            let spawned = std::thread::Builder::new()
                .name("codemode-vm".to_string())
                .stack_size(HOST_THREAD_STACK_SIZE)
                .spawn(move || {
                    let outcome = catch_unwind(AssertUnwindSafe(|| {
                        let post_events = thread_events.clone();
                        let started = start_vm(StartVmOptions {
                            data,
                            max_stack_size: HOST_MAX_STACK_SIZE,
                            interrupt_budget: None,
                            post: Arc::new(move |message: VmToHost| post_events.message(message)),
                            should_interrupt: {
                                let flag = thread_interrupt.clone();
                                Arc::new(move || flag.load(Ordering::SeqCst))
                            },
                        });
                        match started {
                            Ok(mut session) => {
                                // The VM lives until the host stops it.
                                while let Ok(message) = rx.recv() {
                                    session.deliver(message);
                                }
                                session.dispose();
                            }
                            Err(message) => thread_events.message(VmToHost::Crash { message }),
                        }
                    }));
                    if let Err(panic) = outcome {
                        let reason = panic
                            .downcast_ref::<&str>()
                            .map(|s| s.to_string())
                            .or_else(|| panic.downcast_ref::<String>().cloned())
                            .unwrap_or_else(|| "unknown panic".to_string());
                        thread_events.failure(CodemodeError::new(
                            CodemodeErrorKind::Sandbox,
                            format!("VM thread panicked before the script settled: {reason}"),
                        ));
                    }
                    if let Some(release) = release {
                        release();
                    }
                    let _ = exited_tx.send(());
                });
            if let Err(error) = spawned {
                // The closure, and with it the release callback, never ran.
                return Err(format!("Failed to start worker: {error}"));
            }

            let channel = HostChannel {
                tx: Mutex::new(Some(tx)),
                interrupt,
            };
            if let Some(on_started) = &options.on_worker_started {
                if let Err(message) = on_started(exited) {
                    let _ = channel.stop();
                    return Err(message);
                }
            }
            Ok(Box::new(channel) as Box<dyn VmChannel>)
        })
    }
}

impl CodemodeSandbox {
    /// Runs each execution's QuickJS VM on its own thread. Script execution stays off the
    /// executor: QuickJS runs synchronously, so a spinning script only occupies its own thread.
    pub fn host(options: SandboxOptions, host: HostOptions) -> Result<Self, SandboxError> {
        Self::with_launcher(options, Arc::new(HostLauncher::new(host)))
    }
}
