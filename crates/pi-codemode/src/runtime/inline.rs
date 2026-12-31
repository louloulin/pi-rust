//! Runs the VM on the calling thread, for hosts that must not spawn a thread per script and for
//! the server side of the remote sandbox.
//!
//! Problem: QuickJS runs synchronously. While a script computes, the thread that runs it does
//! nothing else, so neither the deadline timer nor an abort signal can fire on that thread.
//! Example: with a dedicated VM thread, `while (true) {}` is stopped by the host's 200 ms timer;
//! on the calling thread that timer never gets a chance to run.
//!
//! Solution: an interrupt budget. QuickJS polls its interrupt handler periodically while a
//! script runs; this launcher counts the polls across the whole execution and interrupts the
//! script once the count passes the budget. The execution then fails with `kind: timeout`. The
//! deadline and abort signal still work whenever the script waits on a tool, since the executor
//! runs other tasks then.
//!
//! The rate of polls depends on the code and the machine, so the budget is a CPU bound, not a
//! time bound. The default of 100,000 matches the TypeScript package.
//!
//! Once the VM reports `done` or `crash`, the result is decided, so the VM is interrupted at the
//! next poll instead of running on until the host stops it. Example: a script that keeps printing
//! in a `for (;;)` loop after its output limit was reached would otherwise run until the budget
//! ran out and be reported as a timeout.
//!
//! Stack: the VM runs on the stack of whichever executor thread polls the pump (a tokio worker's
//! is 2 MiB by default), so QuickJS's stack guard defaults to [`INLINE_MAX_STACK_SIZE`].
//!
//! Reentrancy: VM callbacks run inside QuickJS. Messages from the VM are queued for the host's
//! event pump, so host code (tool calls, `finish`, disposal) never runs inside a VM callback and
//! never re-enters the VM.

use super::execution::{CodemodeSandbox, SandboxError, VmChannel, VmEvents, VmLauncher};
use super::protocol::{HostToVm, VmStartData, VmToHost};
use super::vm::{start_vm, StartVmOptions, VmSession};
use crate::types::{CodemodeError, CodemodeErrorKind, SandboxOptions};
use futures::future::BoxFuture;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub const DEFAULT_INTERRUPT_BUDGET: u64 = 100_000;

/// QuickJS's stack guard for an in-thread VM: it trips before a 2 MiB executor thread stack (the
/// tokio worker default) overflows. A native QuickJS frame costs about 1.4 KB in an unoptimized
/// build and far less in a release build, so this allows recursion hundreds to thousands of
/// calls deep. Lower it through [`InlineOptions::max_stack_size`] for smaller thread stacks.
pub const INLINE_MAX_STACK_SIZE: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct InlineOptions {
    /// Interrupt polls an execution may use before it fails with `kind: timeout`. The only limit
    /// on a script that computes without awaiting a tool. Default: [`DEFAULT_INTERRUPT_BUDGET`].
    pub interrupt_budget: u64,
    /// QuickJS's guard on its own stack, which turns deep recursion into a catchable
    /// `RangeError`. Must be well below the stack of the threads that poll the sandbox.
    /// Default: [`INLINE_MAX_STACK_SIZE`].
    pub max_stack_size: usize,
}

impl Default for InlineOptions {
    fn default() -> Self {
        Self {
            interrupt_budget: DEFAULT_INTERRUPT_BUDGET,
            max_stack_size: INLINE_MAX_STACK_SIZE,
        }
    }
}

/// Starts each VM on the thread that polls the execution's event pump.
#[derive(Debug, Clone, Copy)]
pub struct InlineLauncher {
    interrupt_budget: u64,
    max_stack_size: usize,
}

impl InlineLauncher {
    pub fn new(interrupt_budget: u64) -> Self {
        Self::with_options(InlineOptions {
            interrupt_budget,
            ..InlineOptions::default()
        })
    }

    pub fn with_options(options: InlineOptions) -> Self {
        Self {
            interrupt_budget: options.interrupt_budget,
            max_stack_size: options.max_stack_size,
        }
    }
}

struct InlineChannel {
    session: Mutex<Option<VmSession>>,
    stopped: Arc<AtomicBool>,
}

impl VmChannel for InlineChannel {
    fn post(&self, message: HostToVm) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = session.as_mut() {
            session.deliver(message);
        }
    }

    fn stop(&self) -> BoxFuture<'static, ()> {
        // The flag makes a script that is still computing on another thread hit its interrupt
        // handler, so taking the lock below waits only briefly.
        if !self.stopped.swap(true, Ordering::SeqCst) {
            let session = self
                .session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(session) = session {
                session.dispose();
            }
        }
        Box::pin(std::future::ready(()))
    }
}

impl VmLauncher for InlineLauncher {
    fn launch(
        &self,
        data: VmStartData,
        events: VmEvents,
    ) -> BoxFuture<'static, Result<Box<dyn VmChannel>, String>> {
        let budget = self.interrupt_budget;
        let max_stack_size = self.max_stack_size;
        Box::pin(async move {
            let stopped = Arc::new(AtomicBool::new(false));
            let settled = Arc::new(AtomicBool::new(false));
            let exhausted = Arc::new(AtomicBool::new(false));
            let polls = Arc::new(AtomicU64::new(0));

            let interrupt = {
                let (stopped, settled, exhausted) =
                    (stopped.clone(), settled.clone(), exhausted.clone());
                Arc::new(move || {
                    if stopped.load(Ordering::SeqCst)
                        || settled.load(Ordering::SeqCst)
                        || exhausted.load(Ordering::SeqCst)
                    {
                        return true;
                    }
                    if polls.fetch_add(1, Ordering::SeqCst) + 1 <= budget {
                        return false;
                    }
                    exhausted.store(true, Ordering::SeqCst);
                    true
                })
            };
            let post = {
                let (stopped, settled, exhausted) =
                    (stopped.clone(), settled.clone(), exhausted.clone());
                Arc::new(move |message: VmToHost| {
                    let terminal = message.is_terminal();
                    // Only the first terminal message counts: a crash caused by interrupting a
                    // settled VM is noise.
                    if terminal && settled.load(Ordering::SeqCst) {
                        return;
                    }
                    if terminal {
                        settled.store(true, Ordering::SeqCst);
                    }
                    if stopped.load(Ordering::SeqCst) {
                        return;
                    }
                    // The interrupt surfaces as a crash or a failed done; report what caused it
                    // instead.
                    if exhausted.load(Ordering::SeqCst) && terminal {
                        events.failure(CodemodeError::new(
                            CodemodeErrorKind::Timeout,
                            format!("Execution exceeded its interrupt budget of {budget}"),
                        ));
                        return;
                    }
                    events.message(message);
                })
            };

            let session = start_vm(StartVmOptions {
                data,
                max_stack_size,
                interrupt_budget: Some(budget),
                post,
                should_interrupt: interrupt,
            })?;
            Ok(Box::new(InlineChannel {
                session: Mutex::new(Some(session)),
                stopped,
            }) as Box<dyn VmChannel>)
        })
    }
}

impl CodemodeSandbox {
    /// Runs each execution's QuickJS VM on the calling thread. Needs no dedicated threads; a
    /// script that computes blocks that thread until it awaits a tool or uses up its interrupt
    /// budget, so prefer [`CodemodeSandbox::host`] where a thread per script is acceptable, and
    /// [`CodemodeSandbox::remote`] to keep scripts off a thread that must stay responsive.
    pub fn inline(options: SandboxOptions, inline: InlineOptions) -> Result<Self, SandboxError> {
        Self::with_launcher(options, Arc::new(InlineLauncher::with_options(inline)))
    }
}
