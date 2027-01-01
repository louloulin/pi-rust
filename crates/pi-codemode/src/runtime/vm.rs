//! Drives one QuickJS VM through one script, independent of the transport that connects it to the
//! host. The VM thread of [`crate::runtime::host`], the in-thread launcher of
//! [`crate::runtime::inline`], and the remote server all run the VM through this module, so the
//! bridge between prelude and host exists once.
//!
//! Contract with the caller:
//! - `post` receives every message for the host, synchronously from inside VM callbacks. It must
//!   not re-enter the VM (no `deliver`, no `dispose`): the launchers only enqueue the message.
//! - `deliver` hands the VM a tool result and runs the script until it waits again. It takes
//!   `&mut self`, so it can only run while the VM is idle.
//! - `should_interrupt` is polled by QuickJS while the script runs, and here between batches of
//!   promise jobs. Returning true throws an uncatchable error in the script; the VM then reports
//!   `crash` or a failed `done`. The job batches matter for a script such as
//!   `while (true) await null`: every iteration is a separate job that executes only a few
//!   opcodes, so QuickJS's own polling, which counts opcodes, would let it run for a long time
//!   between polls.
//! - The VM never decides on its own when it is finished: after `done` or `crash` it stays alive
//!   until the caller disposes it.
//!
//! Failures after the VM exists are reported as a `crash` message; [`start_vm`] only fails when
//! the VM cannot be created at all.
//!
//! Deterministic mode (`data.deterministic`, used by `CodemodeSandbox::start`): a script must
//! make the same calls with the same arguments every time it runs with the same results, so a
//! host can replay it after a restart. The VM is otherwise deterministic, because it only runs
//! when the host delivers something and has no timers. What remains is fixed here:
//! - Time: `Date` and `performance` read virtual time, `started_at` and then the `now` of the
//!   result being processed, never going backwards (`deterministic.js`).
//! - Randomness: `Math.random` is a PRNG over the seed (`deterministic.js`).
//! - Timezone: UTC, not the host's (`deterministic.js`).
//! - Garbage collection: `WeakRef` and `FinalizationRegistry` are not available.
//! - Delivery order: results carry a `seq` and are applied strictly in that order, buffering early
//!   ones, because a transport may deliver them in another order than the host sent them.
//!
//! The VM reports `started` with its fingerprint before the script runs, and `idle` with the
//! number of calls issued after each drain, so the host can check a replay step by step.

use super::protocol::{HostToVm, VmStartData, VmToHost};
use crate::types::{CallTarget, CodemodeDuring, CodemodeOutputItem};
use rquickjs_core::context::intrinsic::{
    DOMException, Date, Eval, Json, MapSet, Performance, Promise, Proxy, RegExp, RegExpCompiler,
    TypedArrays,
};
use rquickjs_core::context::EvalOptions;
use rquickjs_core::{
    CatchResultExt, CaughtError, Context, Ctx, Function, Object, Persistent, Runtime, Value,
};
use serde_json::Value as Json_;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// The prelude: evaluates to `(bridge, toolsJson, globalsJson, storeJson) => { settle, run, stalled }`.
/// Generated from the TypeScript package's `prelude-source.ts` and kept byte-identical in behavior.
pub const PRELUDE_SOURCE: &str = include_str!("prelude.js");
const DETERMINISTIC_SOURCE: &str = include_str!("deterministic.js");

/// Version of the `rquickjs-core` crate this port embeds (QuickJS-ng inside).
pub const ENGINE_VERSION: &str = "0.14.0";

/// Promise jobs run between two `should_interrupt` polls while draining the job queue.
const JOBS_PER_POLL: u64 = 50;

/// Bumped whenever this module or the prelude changes what a deterministic script observes,
/// beyond what the fingerprint's other parts (engine version, prelude hash, limits) already capture.
const DETERMINISTIC_VERSION: u32 = 1;

/// Called by the prelude with primitives only. QuickJS passes them as one JSON array string, which
/// keeps the native function free of engine lifetimes. The adapter runs before the prelude
/// freezes the built-ins and captures what it needs. Lone surrogates are replaced, as the wasm
/// engine's string conversion does, because JSON text with them is not valid UTF-8 on this side.
const BRIDGE_ADAPTER: &str = r#"(function (raw) {
	const stringify = JSON.stringify;
	const test = RegExp.prototype.test;
	const replace = String.prototype.replace;
	const anySurrogate = /[\ud800-\udfff]/;
	const lone = /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g;
	const clean = (value) =>
		typeof value === "string" && test.call(anySurrogate, value) ? replace.call(value, lone, "�") : value;
	return function (...args) {
		raw(stringify(args.map(clean)));
	};
})"#;

/// FNV-1a over UTF-16 code units, as 8 hex digits: identifies the prelude in the fingerprint.
fn fnv1a(text: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for unit in text.encode_utf16() {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{hash:08x}")
}

/// A virtual clock shared between the session and the script's `Date`/`performance`.
#[derive(Debug)]
struct VirtualClock {
    /// `f64` bits.
    now: AtomicU64,
}

impl VirtualClock {
    fn now(&self) -> f64 {
        f64::from_bits(self.now.load(Ordering::SeqCst))
    }

    /// Never backwards: a resumed host's clock may be behind the one that started the run.
    fn advance(&self, to: f64) {
        if to.is_finite() && to > self.now() {
            self.now.store(to.to_bits(), Ordering::SeqCst);
        }
    }
}

pub type PostFn = Arc<dyn Fn(VmToHost) + Send + Sync>;
pub type InterruptFn = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct StartVmOptions {
    pub data: VmStartData,
    /// QuickJS's guard on its own stack, which turns deep recursion into a catchable
    /// `RangeError`. The engine's frames use the host thread's native stack, so the guard must
    /// trip before that stack runs out: a host overflow aborts the whole process.
    pub max_stack_size: usize,
    /// Interrupt polls this VM may use, if the launcher counts them; part of the fingerprint.
    pub interrupt_budget: Option<u64>,
    pub post: PostFn,
    pub should_interrupt: InterruptFn,
}

type Callable = Persistent<Function<'static>>;

/// A running VM. Drop order matters: the persistent handles go before the context and runtime.
pub struct VmSession {
    settle: Callable,
    stalled: Callable,
    clock: Option<Arc<VirtualClock>>,
    /// Calls the script has issued, tools and globals; reported with every `idle`.
    issued: Arc<AtomicU64>,
    /// The result being processed, 0 during the script's first run; reported with `done`.
    current: Arc<AtomicU64>,
    /// Deterministic mode: the next result to apply.
    next_seq: u64,
    /// Deterministic mode: results that arrived before it.
    early: BTreeMap<u64, HostToVm>,
    post: PostFn,
    should_interrupt: InterruptFn,
    context: Context,
    runtime: Runtime,
}

// SAFETY: the engine has no thread affinity apart from its stack bounds, which rquickjs refreshes
// on every entry. With the `parallel` feature all access to a runtime goes through its lock, and
// the persistent handles are raw engine values that are only touched inside `Context::with` on
// this session's own context. A session is only ever used by one thread at a time: callers hold
// it behind a `Mutex` or on a single thread, and every method takes `&mut self`.
unsafe impl Send for VmSession {}

fn eval_options(filename: &str) -> EvalOptions {
    let mut options = EvalOptions::default();
    // The script is an async function body in sloppy mode, like the TypeScript original.
    options.strict = false;
    options.filename = Some(filename.to_string());
    options
}

/// `{ name, message, stack }` of whatever a failed engine call threw.
struct Thrown {
    name: Option<String>,
    message: String,
    stack: Option<String>,
}

fn describe_caught<'a>(ctx: &Ctx<'a>, error: CaughtError<'a>) -> Thrown {
    let from_object = |object: &Object<'_>| -> Thrown {
        let text = |key: &str| object.get::<_, Option<String>>(key).ok().flatten();
        Thrown {
            name: text("name"),
            message: text("message").unwrap_or_default(),
            stack: text("stack"),
        }
    };
    match error {
        CaughtError::Exception(exception) => from_object(exception.as_object()),
        CaughtError::Value(value) => match value.as_object() {
            Some(object) => from_object(object),
            None => Thrown {
                name: None,
                message: value_to_string(ctx, &value),
                stack: None,
            },
        },
        CaughtError::Error(error) => Thrown {
            name: None,
            message: error.to_string(),
            stack: None,
        },
    }
}

fn value_to_string<'a>(ctx: &Ctx<'a>, value: &Value<'a>) -> String {
    match ctx.json_stringify(value.clone()) {
        Ok(Some(text)) => text.to_string().unwrap_or_default(),
        _ => String::new(),
    }
}

fn describe_exception_json(thrown: &Thrown) -> String {
    let name = thrown.name.clone().unwrap_or_else(|| "Error".to_string());
    let head = if thrown.message.is_empty() {
        name.clone()
    } else {
        format!("{name}: {}", thrown.message)
    };
    let stack = thrown.stack.as_deref().map(str::trim_end).unwrap_or("");
    let stack = if stack.is_empty() {
        head
    } else {
        format!("{head}\n{stack}")
    };
    serde_json::json!({ "name": name, "message": thrown.message, "stack": stack }).to_string()
}

fn crash_message(thrown: &Thrown) -> VmToHost {
    VmToHost::Crash {
        message: match &thrown.name {
            Some(name) => format!("{name}: {}", thrown.message),
            None => thrown.message.clone(),
        },
    }
}

/// One `bridge(...)` call from the prelude, decoded from the adapter's JSON array.
fn handle_bridge(
    payload: &str,
    post: &PostFn,
    issued: &AtomicU64,
    current: &AtomicU64,
    deterministic: bool,
) {
    let Ok(Json_::Array(args)) = serde_json::from_str::<Json_>(payload) else {
        post(VmToHost::Crash {
            message: "Bridge call is not a JSON array".to_string(),
        });
        return;
    };
    let text = |index: usize| -> String {
        args.get(index)
            .and_then(Json_::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let optional = |index: usize| -> Option<String> {
        args.get(index).and_then(Json_::as_str).map(str::to_string)
    };
    match args.first().and_then(Json_::as_str) {
        Some(kind @ ("call" | "global")) => {
            issued.fetch_add(1, Ordering::SeqCst);
            post(VmToHost::Call {
                id: args.get(1).and_then(Json_::as_u64).unwrap_or(0),
                target: if kind == "call" {
                    CallTarget::Tool
                } else {
                    CallTarget::Global
                },
                name: text(2),
                args: optional(3),
            });
        }
        Some("output") => {
            let item = match text(1).as_str() {
                "image" => CodemodeOutputItem::Image {
                    data: text(2),
                    mime_type: text(3),
                },
                "console" => CodemodeOutputItem::Text {
                    text: text(2),
                    console: true,
                },
                _ => CodemodeOutputItem::Text {
                    text: text(2),
                    console: false,
                },
            };
            post(VmToHost::Output { item });
        }
        Some("done") => {
            // The host stops the VM on `done`, so the `idle` of this drain never arrives: report
            // its numbers here.
            let during = deterministic.then(|| CodemodeDuring {
                seq: current.load(Ordering::SeqCst),
                issued: issued.load(Ordering::SeqCst),
            });
            if args.get(1).and_then(Json_::as_bool) == Some(true) {
                post(VmToHost::Done {
                    ok: true,
                    value: optional(2),
                    writes: Some(text(3)),
                    error: None,
                    during,
                });
            } else {
                post(VmToHost::Done {
                    ok: false,
                    value: None,
                    writes: None,
                    error: Some(text(2)),
                    during,
                });
            }
        }
        _ => {}
    }
}

/// Creates the VM, evaluates the prelude, and runs the script until it first waits. Fails only
/// when the engine cannot be created; later failures are reported as `crash` or a failed `done`.
pub fn start_vm(options: StartVmOptions) -> Result<VmSession, String> {
    let StartVmOptions {
        data,
        max_stack_size,
        interrupt_budget,
        post,
        should_interrupt,
    } = options;
    let runtime =
        Runtime::new().map_err(|error| format!("Failed to create the QuickJS runtime: {error}"))?;
    if let Some(limit) = data.memory_limit_bytes {
        runtime.set_memory_limit(limit);
    }
    runtime.set_max_stack_size(max_stack_size);
    {
        let interrupt = should_interrupt.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || interrupt())));
    }
    let deterministic = data.deterministic;
    let clock = deterministic.map(|det| {
        Arc::new(VirtualClock {
            now: AtomicU64::new(det.started_at.to_bits()),
        })
    });
    let context = if deterministic.is_some() {
        // No `WeakRef` (and with it no `FinalizationRegistry`): collection timing is not
        // deterministic.
        Context::custom::<(
            Date,
            Eval,
            RegExpCompiler,
            RegExp,
            Json,
            Proxy,
            MapSet,
            TypedArrays,
            Promise,
            Performance,
            DOMException,
        )>(&runtime)
    } else {
        Context::full(&runtime)
    }
    .map_err(|error| format!("Failed to create the QuickJS context: {error}"))?;

    let issued = Arc::new(AtomicU64::new(0));
    let current = Arc::new(AtomicU64::new(0));
    let is_deterministic = deterministic.is_some();

    let setup = context.with(|ctx| -> Result<(Callable, Callable, Callable), String> {
        let attempt = || -> rquickjs_core::Result<(Callable, Callable, Callable)> {
            let bridge_post = post.clone();
            let bridge_issued = issued.clone();
            let bridge_current = current.clone();
            let raw = Function::new(ctx.clone(), move |payload: String| {
                handle_bridge(
                    &payload,
                    &bridge_post,
                    &bridge_issued,
                    &bridge_current,
                    is_deterministic,
                );
            })?;
            let adapter: Function =
                ctx.eval_with_options(BRIDGE_ADAPTER, eval_options("codemode-bridge.js"))?;
            let bridge: Function = adapter.call((raw,))?;
            if let (Some(clock), Some(det)) = (&clock, deterministic) {
                let shim: Function = ctx.eval_with_options(
                    DETERMINISTIC_SOURCE,
                    eval_options("codemode-deterministic.js"),
                )?;
                let reader = clock.clone();
                let read = Function::new(ctx.clone(), move || reader.now())?;
                shim.call::<_, ()>((read, det.started_at, det.seed))?;
            }
            let prelude: Function =
                ctx.eval_with_options(PRELUDE_SOURCE, eval_options("codemode-prelude.js"))?;
            let api: Object = prelude.call((
                bridge,
                serde_json::to_string(&data.tools).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&data.globals).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&data.store).unwrap_or_else(|_| "{}".into()),
            ))?;
            let settle: Function = api.get("settle")?;
            let run: Function = api.get("run")?;
            let stalled: Function = api.get("stalled")?;
            Ok((
                Persistent::save(&ctx, settle),
                Persistent::save(&ctx, stalled),
                Persistent::save(&ctx, run),
            ))
        };
        attempt().catch(&ctx).map_err(|error| {
            let thrown = describe_caught(&ctx, error);
            match thrown.name {
                Some(name) => format!("{name}: {}", thrown.message),
                None => thrown.message,
            }
        })
    });

    let (settle, stalled, run) = match setup {
        Ok(handles) => handles,
        // The session needs the prelude's handles, so a VM that cannot evaluate its own prelude
        // fails creation; the launcher reports it as a crash or a sandbox error.
        Err(message) => return Err(format!("Failed to initialize the sandbox: {message}")),
    };

    let mut session = VmSession {
        settle,
        stalled,
        clock: clock.clone(),
        issued,
        current,
        next_seq: 1,
        early: BTreeMap::new(),
        post,
        should_interrupt,
        context,
        runtime,
    };
    session.run_script(&data, run, max_stack_size, interrupt_budget);
    Ok(session)
}

impl VmSession {
    fn run_script(
        &mut self,
        data: &VmStartData,
        run: Callable,
        max_stack_size: usize,
        interrupt_budget: Option<u64>,
    ) {
        if self.clock.is_some() {
            let heap = data
                .memory_limit_bytes
                .map_or_else(|| "none".to_string(), |bytes| bytes.to_string());
            let budget = interrupt_budget.map_or_else(|| "none".to_string(), |b| b.to_string());
            (self.post)(VmToHost::Started {
                fingerprint: format!(
                    "rquickjs-core {ENGINE_VERSION}, prelude {}, deterministic {DETERMINISTIC_VERSION}, stack {max_stack_size}, heap {heap}, budget {budget}",
                    fnv1a(&format!("{PRELUDE_SOURCE}{DETERMINISTIC_SOURCE}{BRIDGE_ADAPTER}")),
                ),
            });
        }

        // The prefix shares the first line with the script so reported line numbers match the
        // script as written.
        let source = format!("(async (tools, console) => {{{}\n}})", data.code);
        let post = self.post.clone();
        let started = self.context.with(|ctx| -> Result<(), VmToHost> {
            let attempt = || -> rquickjs_core::Result<()> {
                let function: Function =
                    ctx.eval_with_options(source.as_str(), eval_options("codemode.js"))?;
                let run = run.restore(&ctx)?;
                run.call::<_, ()>((function,))
            };
            attempt().catch(&ctx).map_err(|error| {
                let is_syntax = matches!(&error, CaughtError::Exception(_) | CaughtError::Value(_));
                let thrown = describe_caught(&ctx, error);
                if is_syntax && thrown.name.as_deref() == Some("SyntaxError") {
                    VmToHost::Done {
                        ok: false,
                        value: None,
                        writes: None,
                        error: Some(describe_exception_json(&thrown)),
                        during: None,
                    }
                } else {
                    crash_message(&thrown)
                }
            })
        });
        if let Err(message) = started {
            post(message);
            return;
        }
        if let Err(message) = self.drain() {
            post(message);
            return;
        }
        if self.clock.is_some() {
            post(VmToHost::Idle {
                seq: 0,
                issued: self.issued.load(Ordering::SeqCst),
            });
        }
    }

    /// Run queued jobs, then fail a script that waits on nothing that can ever resume it.
    fn drain(&mut self) -> Result<(), VmToHost> {
        let mut jobs: u64 = 0;
        while self.runtime.is_job_pending() {
            // A job only fails for uncatchable errors, such as an interrupt.
            if self.runtime.execute_pending_job().is_err() {
                return Err(VmToHost::Crash {
                    message: "Error: Promise job failed".to_string(),
                });
            }
            jobs += 1;
            if jobs % JOBS_PER_POLL == 0 && (self.should_interrupt)() {
                return Err(VmToHost::Crash {
                    message: "Error: Execution interrupted".to_string(),
                });
            }
        }
        let stalled = self.stalled.clone();
        self.context.with(|ctx| {
            let attempt = || -> rquickjs_core::Result<()> {
                stalled.restore(&ctx)?.call::<_, bool>(())?;
                Ok(())
            };
            attempt()
                .catch(&ctx)
                .map_err(|error| crash_message(&describe_caught(&ctx, error)))
        })
    }

    fn apply(&mut self, message: &HostToVm) -> Result<(), VmToHost> {
        let settle = self.settle.clone();
        let id = message.id as f64;
        let ok = message.ok;
        let payload = message.payload.clone();
        let properties = message.properties.clone();
        self.context.with(|ctx| {
            let attempt = || -> rquickjs_core::Result<()> {
                settle
                    .restore(&ctx)?
                    .call::<_, ()>((id, ok, payload, properties))
            };
            attempt()
                .catch(&ctx)
                .map_err(|error| crash_message(&describe_caught(&ctx, error)))
        })?;
        self.drain()
    }

    /// Hand the VM a result and run the script until it waits again. Failures are posted as
    /// `crash`.
    pub fn deliver(&mut self, message: HostToVm) {
        if let Err(crash) = self.deliver_inner(message) {
            (self.post)(crash);
        }
    }

    fn deliver_inner(&mut self, message: HostToVm) -> Result<(), VmToHost> {
        let Some(clock) = self.clock.clone() else {
            return self.apply(&message);
        };
        let crash = |text: String| VmToHost::Crash {
            message: format!("Error: {text}"),
        };
        let seq = match message.seq {
            Some(seq) if seq >= self.next_seq && !self.early.contains_key(&seq) => seq,
            other => {
                return Err(crash(format!(
                    "Result {} has sequence number {}, expected {} or later, once",
                    message.id,
                    other.map_or_else(|| "undefined".to_string(), |s| s.to_string()),
                    self.next_seq
                )))
            }
        };
        self.early.insert(seq, message);
        while let Some(next) = self.early.remove(&self.next_seq) {
            if let Some(now) = next.now {
                clock.advance(now);
            }
            self.current.store(self.next_seq, Ordering::SeqCst);
            self.apply(&next)?;
            (self.post)(VmToHost::Idle {
                seq: self.next_seq,
                issued: self.issued.load(Ordering::SeqCst),
            });
            self.next_seq += 1;
        }
        Ok(())
    }

    /// Releases the VM. The session must not be used afterwards.
    pub fn dispose(self) {
        // Field order drops the persistent handles before the context and the runtime.
        drop(self);
    }
}
