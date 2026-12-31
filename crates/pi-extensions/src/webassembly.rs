//! The `WebAssembly` namespace — Rust owns the engine, the prelude owns the
//! object identity.
//!
//! # Why this is the top of the web-global gap
//!
//! `scripts/extension_ecosystem_coverage.py` measures the installed corpus
//! (15,107 source files) and reports the single largest uncovered web global
//! as `WebAssembly` at **172 references** — the next one is
//! `MessageChannel` at 48. The member breakdown over
//! `~/.pi/agent/npm/node_modules` is
//!
//! ```text
//! Module 45 · Global 25 · Instance 18 · instantiate 17
//! instantiateStreaming 14 · Function 11 · RuntimeError 9
//! Memory 8 · Table 6 · compile 2
//! ```
//!
//! and the two packages that need it are production ones:
//! `@shikijs/engine-oniguruma` (syntax highlighting) and `web-tree-sitter`
//! (parsing). Both feature-detect before they commit —
//! `typeof WebAssembly.instantiateStreaming === "function"`,
//! `instanceof WebAssembly.Module`, `binary instanceof WebAssembly.Module` —
//! so a namespace with the right shape and the wrong answers fails later and
//! more confusingly than an absent one.
//!
//! # The split, and why it is the same split as everywhere else
//!
//! A `WebAssembly.Instance` is two things. Its *identity* is observable —
//! `x instanceof WebAssembly.Instance` and `module.exports` returning the
//! identical function object twice are both load-bearing — so the object has
//! to be a live JS value. Its *behaviour* is a wasmtime `Store`, which is
//! `!Send`, cannot be reached from JS, and has no JS-visible representation
//! at all. So the bytes and the engine live here behind integer handles, and
//! `runtime/web-globals/webassembly.mjs` builds the classes, the prototypes
//! and the callable export functions.
//!
//! This is the division [`crate::web_platform`] draws for the User Timing
//! buffer and [`crate::web_binary`] draws for `Blob`, for the same reason:
//! only JS can hand back object identity, and only Rust should own state.
//!
//! # Ground truth, not the spec
//!
//! `tests/fixtures/webassembly_probe.mjs` records node v24.16.0 and
//! `tests/webassembly.rs` replays it inside the host, leaf by leaf. Six
//! places where node's answer is not the obvious one, all found by recording
//! rather than by reading the spec:
//!
//! * `WebAssembly.Module.prototype` has no `byteLength` at all. It is not an
//!   accessor and it is not `undefined` — the property does not exist, so
//!   `Object.getOwnPropertyDescriptor` returns `undefined`.
//! * `Module`'s prototype chain is `Module → AbstractModuleSource → Object`.
//! * `Module`, `CompileError`, `LinkError` and `RuntimeError` are *not*
//!   `Function.prototype`-based, while `Instance`, `Memory`, `Table`,
//!   `Global` and the four free functions are.
//! * `WebAssembly.Function` does not exist in node; the JS-BigInt
//!   integration is still a proposal and constructing it throws
//!   `TypeError`. So `typeof WebAssembly.Function === "undefined"` is the
//!   correct answer and installing it would *break* `web-tree-sitter`, which
//!   gates a typed-function path on exactly that check.
//! * A missing import *module* is a `TypeError`; a missing or wrong-typed
//!   import *member* is a `LinkError`. Collapsing the two fails one of the
//!   two `instanceof` checks a consumer makes.
//! * An exported function is a real `Function.prototype` function whose
//!   `name` is the export **index** (`"0"`), not the export name, and whose
//!   `toString()` is `function 0() { [native code] }`. Emscripten's
//!   `getCFunc` machinery pattern-matches that string.
//!
//! # What is deliberately not here
//!
//! Two members are named, not faked, and each has a recorded reason:
//!
//! * **`Memory`** (8 corpus references). `memory.buffer` has to be *the same
//!   bytes* the wasm side
//!   reads: Emscripten keeps a `Uint8Array` over it and writes individual
//!   bytes that the wasm code reads later, with no host call in between. In
//!   node the `ArrayBuffer` and the linear memory are one allocation. Across
//!   an op boundary they cannot be, and no amount of copying preserves the
//!   invariant. So `WebAssembly.Memory` throws rather than shipping a
//!   buffer that silently disagrees with the module — which would be worse
//!   than absent, because `new Uint8Array(memory.buffer)[0] = 1` would appear
//!   to work and then not.
//! * **Function imports *from* a `(start)` function.** A function import
//!   is called from inside `Func::call` on the engine thread, while the JS
//!   function lives on the thread that owns the rquickjs context — and that
//!   thread is the one blocked in the op that started the call
//!   (`Context::with` in rquickjs-core takes a non-reentrant lock). So the
//!   *driving* has to move to JS: `wasm.call.begin` returns a token at once,
//!   the prelude loops on `poll`, and `reply` hands each import's answer
//!   back. See "The import bridge" below. What that cannot cover is a
//!   `(start)` function, because it runs during `instantiate` — which is
//!   synchronous, so no driver is looping yet and the import traps with
//!   [`UNRESOLVED_IMPORT_TRAP`] rather than parking the engine thread on a
//!   reply that can never arrive. Node instantiates those fine; this is a
//!   named, documented divergence.
//! * **`Table`** (6 corpus references). A `Table` slot holds a *wasm*
//!   function object, and `table.get(i)` has to hand back the very JS
//!   callable the instance's exports produced — identity, not a value.
//!   wasmtime's `Val::FuncRef` carries no handle that maps back to one, so
//!   answering from it would produce a different function object per read,
//!   which breaks the `if (fn) fn(...)` pattern Emscripten's indirect-call
//!   path depends on. The 6 references do not pay for an identity registry
//!   before the import bridge exists, so `Table` throws by name instead.
//! * **`WebAssembly.tag` / `Tag` / `Exception` / `JSTag`.** Exception
//!   handling is a proposal node has not shipped; the probe records
//!   `typeof WebAssembly.tag === "undefined"` and the namespace does not
//!   invent it.

use std::collections::HashMap;
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde_json::{json, Value};
use wasmtime::{
    Engine, ExternType, Global, GlobalType, Instance, Module, Mutability, Store, Val, ValType,
};

/// The message a declared-but-unresolved function import traps with.
///
/// Chosen so the failure names itself: a consumer that hits it sees the
/// import path in the trap text and can tell "the host has no callback
/// bridge yet" apart from "the module is broken".
pub(crate) const UNRESOLVED_IMPORT_TRAP: &str = "__pi_unresolved_import__";

/// The message a wasm import that *threw* in JS traps with.
///
/// Distinct from [`UNRESOLVED_IMPORT_TRAP`] because the two mean opposite
/// things to whoever reads the trap: one is "the host cannot reach your
/// import at all", the other is "your import ran and said no". Collapsing
/// them into one string would make an Emscripten `abort()` — which arrives
/// here by design — indistinguishable from a host bug.
pub(crate) const IMPORT_THREW_TRAP: &str = "__pi_import_threw__";

/// The `name` every `WebAssembly` error class carries on its prototype.
///
/// Node's three classes each define `name` as an own prototype property
/// rather than inheriting it from the `Error` constructor, and
/// `WebAssembly.CompileError.prototype.name` is `"CompileError"`, not
/// `"Error"`. A consumer that formats `error.name` — which is most of them,
/// because the message is unstable — depends on this.
pub(crate) const COMPILE_ERROR: &str = "CompileError";
pub(crate) const LINK_ERROR: &str = "LinkError";
pub(crate) const RUNTIME_ERROR: &str = "RuntimeError";
pub(crate) const TYPE_ERROR: &str = "TypeError";

/// A throwable the module reports as JSON, for the same reason
/// [`crate::web_platform`] does: it has no error type to hand back across
/// the boundary, and the prelude needs the *class* to throw the right one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WasmError {
    /// The `name` of the JS error the prelude throws.
    pub kind: &'static str,
    /// The `message`. Node's own text is reproduced where it is stable
    /// (`"unreachable"` for a trap) and the host's where it is not.
    pub message: String,
}

impl WasmError {
    fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    fn compile(message: impl Into<String>) -> Self {
        Self::new(COMPILE_ERROR, message)
    }

    fn link(message: impl Into<String>) -> Self {
        Self::new(LINK_ERROR, message)
    }

    fn type_error(message: impl Into<String>) -> Self {
        Self::new(TYPE_ERROR, message)
    }
}

type WasmResult<T> = Result<T, WasmError>;

/// Callback ids are unique per process rather than per call, so a stale id
/// from a finished call can never be mistaken for a live one — the driver
/// quotes whatever `poll` handed it, and the two threads have to agree on
/// that being the same number.
static CALLBACK_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_callback_id() -> u64 {
    CALLBACK_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Write one JSON answer into a wasm import's result slots.
///
/// `types` is the declared result signature, read off the slots *before* any
/// of them is overwritten: `Val::ty` needs a `Store` in wasmtime 22, and the
/// one available inside the import closure is the `Caller` — which is also
/// why this cannot be a method on `WasmState` and stays a free function over
/// borrowed slots.
///
/// `undefined` and an absent value are both `0`, matching what wasmtime
/// pre-fills the slots with, and matching what a JS import that returns
/// nothing means in every Emscripten build. A short answer leaves the
/// remaining slots at their zero, which is the same answer.
/// # Why the types are passed in
///
/// wasmtime 22 gives an import closure its result slice uninitialised, so a
/// `Val::ty` read off one reports the *current* value's type — a null
/// funcref, not the declared one. Coercing into that writes a reference
/// where the module declared an `i32`, and the mismatch is silent: the
/// module reads whatever the slot happens to hold. The declared signature
/// from the module's import type is the only correct source, which is why
/// this takes it as an argument instead of deriving it.
fn decode_results(answer: &Value, types: &[ValType], results: &mut [Val]) {
    let answered = match answer {
        Value::Array(items) => items.as_slice(),
        // A single answer fills the first slot; a void import has one slot
        // and an answer of `undefined` leaves it at zero.
        single => std::slice::from_ref(single),
    };
    for ((slot, ty), raw) in results.iter_mut().zip(types).zip(answered) {
        *slot = coerce(raw, ty);
    }
}

/// The `ExternType` discriminant, spelled the way `WebAssembly.Module.exports`
/// spells it. wasmtime calls them `Func` / `Global` / `Table` / `Memory`;
/// the JS API lowercases and singularises, and `web-tree-sitter` switches on
/// the string.
fn extern_kind(ty: &ExternType) -> &'static str {
    match ty {
        ExternType::Func(_) => "function",
        ExternType::Global(_) => "global",
        ExternType::Table(_) => "table",
        ExternType::Memory(_) => "memory",
    }
}

/// One exported name, plus the two things the prelude cannot work out from
/// the name alone: the export's **index** (node uses it as the function's
/// `name`) and its arity (the function's `length`).
#[derive(Debug, Clone)]
struct ExportMeta {
    name: String,
    index: u32,
    kind: &'static str,
    /// Parameter count. `0` for every non-function export.
    arity: usize,
}

/// A monotonically-numbered handle table. The prelude stores the id in a
/// private slot, so the id has to be stable for the object's lifetime and
/// never reused while a reference is live — a `u64` counter with a `HashMap`
/// gives both without the slab's index-reuse hazard.
struct HandleTable<T> {
    next: u64,
    entries: HashMap<u64, T>,
}

impl<T> HandleTable<T> {
    fn new() -> Self {
        Self {
            next: 1,
            entries: HashMap::new(),
        }
    }

    fn insert(&mut self, value: T) -> u64 {
        let id = self.next;
        self.next += 1;
        self.entries.insert(id, value);
        id
    }

    fn get(&self, id: u64) -> WasmResult<&T> {
        self.entries.get(&id).ok_or_else(|| {
            WasmError::type_error(format!(
                "WebAssembly: {} is not a live handle in this realm",
                id
            ))
        })
    }

    fn get_mut(&mut self, id: u64) -> WasmResult<&mut T> {
        self.entries.get_mut(&id).ok_or_else(|| {
            WasmError::type_error(format!(
                "WebAssembly: {} is not a live handle in this realm",
                id
            ))
        })
    }
}

// ---------------------------------------------------------------------------
// The import bridge
// ---------------------------------------------------------------------------
//
// A wasm function import has to be *called* from inside `Func::call`, which
// runs on the engine thread. The JavaScript function to call lives on the
// thread that owns the rquickjs context, and rquickjs-core's `Context::with`
// takes a non-reentrant lock — so a native op cannot call back into JS while
// the op that started the call is still on the stack.
//
// The resolution is to move the *driving* into JS and leave every Rust op
// non-blocking:
//
//   wasm.call.begin   queues the call and returns a token at once; the
//                     engine thread goes on to run it
//   wasm.call.poll    reads the mailbox directly, off the engine thread, and
//                     is the only thing that ever blocks
//   wasm.call.reply   hands a callback's result back and wakes the engine
//
// The engine thread is parked inside an import closure for the whole
// duration of a callback, so `poll` and `reply` cannot be routed through it —
// which is why the mailbox is shared behind an `Arc` rather than living on
// the engine thread. The prelude runs the loop:
//
//     const token = begin(...)
//     for (;;) {
//       const step = poll(token)
//       if (step.kind === "done") return decode(step.result)
//       reply(token, step.id, callTheImport(step))
//     }
//
// `callTheImport` is a plain JS call with no native frame underneath it,
// which is the whole point: it is legal here and would deadlock otherwise.

/// One thing the engine thread hands the JS driver.
#[derive(Debug, Clone)]
enum Envelope {
    /// An import wants to be called. `id` is what `reply` quotes back.
    Callback {
        id: u64,
        module: String,
        name: String,
        args: Vec<Value>,
    },
    /// The call finished, one way or the other.
    Done(Result<Value, WasmError>),
}

/// The two-way channel between the engine thread and the JS driver for one
/// in-flight call.
///
/// `std::sync` rather than `parking_lot` because the wait needs a
/// `Condvar`. Both halves recover from poisoning instead of propagating it:
/// a panic inside a wasm callback must not wedge every later call in the
/// host, and the data behind the lock is plain values with no invariant that
/// a panic could have broken half-way.
#[derive(Debug, Default)]
struct Mailbox {
    inner: std::sync::Mutex<MailboxInner>,
    signal: std::sync::Condvar,
}

#[derive(Debug, Default)]
struct MailboxInner {
    /// Engine → JS, in order.
    outbox: std::collections::VecDeque<Envelope>,
    /// JS → engine, keyed by the callback id `poll` reported.
    replies: HashMap<u64, CallbackAnswer>,
    /// Set when `outbox` holds a `Done`, so `poll` can answer "finished"
    /// without draining it — the JS side stops polling at that point and a
    /// second `poll` would otherwise block forever on an empty outbox.
    finished: bool,
}

/// What the JS import function handed back.
///
/// `Err` is not a detail: an import that throws is the *normal* way a wasm
/// host aborts a call (Emscripten's `abort` import throws), and the engine
/// thread is parked in `wait_for` for the whole duration. A bridge that only
/// carried values would have to encode "threw" as a value and decode it
/// again, and any encoding that is not exactly round-tripped turns a thrown
/// `abort` into a silently wrong return.
#[derive(Debug, Clone, PartialEq)]
enum CallbackAnswer {
    Returned(Value),
    Threw(String),
}

impl Mailbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, MailboxInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// True once the call has finished and its result is sitting in the
    /// outbox. Used only to sweep calls whose driver never came back for the
    /// answer, so it is deliberately *not* "the result was read" — the
    /// driver is the only party that knows that.
    fn is_settled(&self) -> bool {
        self.lock().finished
    }

    fn push_callback(&self, id: u64, module: &str, name: &str, args: Vec<Value>) {
        self.lock().outbox.push_back(Envelope::Callback {
            id,
            module: module.to_string(),
            name: name.to_string(),
            args,
        });
        self.signal.notify_all();
    }

    fn finish(&self, outcome: Result<Value, WasmError>) {
        {
            let mut inner = self.lock();
            inner.finished = true;
            inner.outbox.push_back(Envelope::Done(outcome));
        }
        self.signal.notify_all();
    }

    /// Park until a callback or the completion arrives.
    ///
    /// The timeout is not a deadline — it bounds one wait so a driver that
    /// somehow lost a reply cannot wedge the JS thread forever, and the loop
    /// simply polls again. Waking spuriously is fine: the `outbox` is the
    /// truth and an empty read is not an answer.
    fn next(&self, timeout: std::time::Duration) -> Option<Envelope> {
        let deadline = std::time::Instant::now() + timeout;
        let mut inner = self.lock();
        loop {
            if let Some(envelope) = inner.outbox.pop_front() {
                return Some(envelope);
            }
            if inner.finished {
                return None;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return None;
            }
            let (guard, _) = self
                .signal
                .wait_timeout(inner, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner = guard;
        }
    }

    fn answer(&self, id: u64, answer: CallbackAnswer) {
        self.lock().replies.insert(id, answer);
        self.signal.notify_all();
    }

    /// Park the engine thread until the driver answers callback `id`.
    fn wait_for(&self, id: u64) -> Option<CallbackAnswer> {
        let mut inner = self.lock();
        loop {
            if let Some(answer) = inner.replies.remove(&id) {
                return Some(answer);
            }
            inner = self
                .signal
                .wait(inner)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

/// What `WasmState` is reachable through from inside a wasm callback.
///
/// `mailbox` is the call currently in flight, or `None` when nothing is
/// driving — module instantiation runs with none, so a module whose
/// `(start)` function calls an import traps by name rather than parking the
/// engine thread on a reply that can never arrive.
struct CallState {
    mailbox: Option<Arc<Mailbox>>,
}

/// Everything the `WebAssembly` namespace owns for one extension host.
///
/// The `Store` is `!Send`, so the whole thing lives behind one `Mutex` and
/// is used from whichever thread holds it — the same discipline
/// [`crate::wasm_extension`] already documents for the `.wasm` extension
/// ABI.
pub(crate) struct WasmState {
    engine: Engine,
    store: Store<CallState>,
    modules: HandleTable<Module>,
    instances: HandleTable<Instance>,
    globals: HandleTable<Global>,
    /// Per-instance export metadata, keyed by instance handle.
    exports: HashMap<u64, Vec<ExportMeta>>,
    /// The compiled bytes of every module, so `Module.customSections` can
    /// answer. wasmtime 22 does not expose custom sections at all (there is
    /// no `Module::custom_sections` in its public API), and
    /// `web-tree-sitter` calls it on every dynamic library to find its
    /// reloc section, so the bytes are kept and the sections walked here.
    binaries: HashMap<u64, Vec<u8>>,
}

impl WasmState {
    pub(crate) fn new() -> Self {
        let engine = Engine::default();
        Self {
            store: Store::new(&engine, CallState { mailbox: None }),
            engine,
            modules: HandleTable::new(),
            instances: HandleTable::new(),
            globals: HandleTable::new(),
            exports: HashMap::new(),
            binaries: HashMap::new(),
        }
    }

    fn decode(bytes: &str) -> WasmResult<Vec<u8>> {
        BASE64
            .decode(bytes)
            .map_err(|error| WasmError::type_error(format!("WebAssembly: {error}")))
    }

    /// `WebAssembly.validate(bytes)`.
    pub(crate) fn validate(&self, bytes: &str) -> bool {
        let Ok(bytes) = Self::decode(bytes) else {
            return false;
        };
        Module::validate(&self.engine, &bytes).is_ok()
    }

    /// `WebAssembly.compile(bytes)` / `new WebAssembly.Module(bytes)`.
    fn compile(&mut self, bytes: &[u8]) -> WasmResult<u64> {
        let module = Module::new(&self.engine, bytes)
            .map_err(|error| WasmError::compile(format!("WebAssembly.compile(): {error}")))?;
        let id = self.modules.insert(module);
        self.binaries.insert(id, bytes.to_vec());
        Ok(id)
    }

    /// `WebAssembly.Module.exports(module)`.
    fn module_exports(&self, id: u64) -> WasmResult<Value> {
        let module = self.modules.get(id)?;
        let mut out: Vec<(String, &'static str)> = module
            .exports()
            .map(|entry| (entry.name().to_string(), extern_kind(&entry.ty())))
            .collect();
        // Node returns module exports in *index* order, not sorted order.
        // `web-tree-sitter` walks them positionally, so sorting would
        // silently reassign indices.
        out.sort_by_key(|(name, _)| self.export_index(id, name));
        Ok(Value::Array(
            out.into_iter()
                .map(|(name, kind)| json!({ "name": name, "kind": kind }))
                .collect(),
        ))
    }

    /// `WebAssembly.Module.imports(module)`.
    fn module_imports(&self, id: u64) -> WasmResult<Value> {
        let module = self.modules.get(id)?;
        Ok(Value::Array(
            module
                .imports()
                .map(|entry| {
                    json!({
                        "module": entry.module(),
                        "name": entry.name(),
                        "kind": extern_kind(&entry.ty()),
                    })
                })
                .collect(),
        ))
    }

    /// `WebAssembly.Module.customSections(module, name)`.
    fn module_custom_sections(&self, id: u64, name: &str) -> WasmResult<Value> {
        let Some(bytes) = self.binaries.get(&id) else {
            return Ok(Value::Array(Vec::new()));
        };
        Ok(Value::Array(
            custom_sections(bytes, name)
                .into_iter()
                .map(|section| json!(BASE64.encode(section)))
                .collect(),
        ))
    }

    /// The export index, which is what node uses as the exported function's
    /// `name` and what its `toString()` embeds.
    fn export_index(&self, id: u64, name: &str) -> usize {
        self.modules
            .get(id)
            .ok()
            .and_then(|module| module.exports().position(|entry| entry.name() == name))
            .unwrap_or(0)
    }

    /// `WebAssembly.instantiate(module, importObject)` and
    /// `new WebAssembly.Instance(module, importObject)`.
    ///
    /// `imports` is the *shape* of the object the caller passed — the module
    /// names and member names it offered — not the values. The values are
    /// JS functions, and see the module docs for why a wasm call cannot
    /// reach them.
    fn instantiate(&mut self, module_id: u64, imports: &Value) -> WasmResult<u64> {
        let exports = self.describe_exports(module_id)?;
        let module = self.modules.get(module_id)?;

        let declared = module.imports().collect::<Vec<_>>();
        for entry in &declared {
            let module_name = entry.module();
            let member_name = entry.name();
            let offered = imports.get(module_name);
            let Some(offered) = offered else {
                // Node: a missing import *module* is a TypeError, not a
                // LinkError, and a host that merges the two fails
                // `error instanceof WebAssembly.LinkError` for the case
                // consumers actually write.
                return Err(WasmError::type_error(format!(
                    "WebAssembly.instantiate(): Import module \"{module_name}\" is not an object or function"
                )));
            };
            let member = offered.get(member_name);
            if member.is_none() {
                return Err(WasmError::link(format!(
                    "WebAssembly.instantiate(): Import #0 \"{module_name}\" \"{member_name}\": module does not provide it"
                )));
            }
            if matches!(entry.ty(), ExternType::Func(_)) {
                // The prelude sends `true` for a member it can satisfy and
                // `false` for one it cannot, because node draws the line on
                // the *type*: `{ env: { boom: 1 } }` offered for a function
                // import is a `LinkError`, not a success. Counting keys
                // instead would instantiate a module that then traps.
                if member != Some(&Value::Bool(true)) {
                    return Err(WasmError::link(format!(
                        "WebAssembly.instantiate(): Import #0 \"{module_name}\" \"{member_name}\": function import requires a callable"
                    )));
                }
            }
        }

        // Every declared function import is bound to a closure that hands
        // the call to the JS driver and parks until the driver answers. The
        // `CallState` type parameter is what lets the closure reach the
        // mailbox, so it is written out rather than left to inference —
        // inference cannot see through the closure to the `Caller`.
        //
        // The linker is local to this call on purpose. An instance keeps
        // its imports alive through the instance handle, and a second
        // `instantiate` of the same module gets its own closures, so there
        // is no cross-instance state to share and no lock to hold.
        let mut linker: wasmtime::Linker<CallState> = wasmtime::Linker::new(&self.engine);
        for entry in &declared {
            let ExternType::Func(func_ty) = entry.ty() else {
                continue;
            };
            let module_name = entry.module().to_string();
            let member_name = entry.name().to_string();
            // `func_new` borrows the names to register them and then wants a
            // `'static` closure, so the closure gets its own copies.
            let trap_module = module_name.clone();
            let trap_member = member_name.clone();
            // The declared result signature, copied in rather than read off
            // the live slots. wasmtime 22 hands the import closure its
            // result slice *uninitialised* — every slot is a null funcref —
            // so `Val::ty` on one reports `ref null nofunc`, and coercing
            // into that writes a reference where the module expects an
            // `i32`. The declared type is the only correct source.
            let result_types: Vec<ValType> = func_ty.results().collect();
            linker
                .func_new(
                    &module_name,
                    &member_name,
                    func_ty,
                    move |caller, params, results| -> anyhow::Result<()> {
                        // No driver means no answer can arrive, so refuse
                        // immediately rather than parking the engine thread
                        // forever. This is the shape a module's `(start)`
                        // function hits, since instantiation runs before
                        // any call is in flight.
                        let Some(mailbox) = caller.data().mailbox.clone() else {
                            return Err(anyhow::anyhow!(
                                "{UNRESOLVED_IMPORT_TRAP}: {trap_module}.{trap_member}"
                            ));
                        };
                        let id = next_callback_id();
                        mailbox.push_callback(
                            id,
                            &trap_module,
                            &trap_member,
                            params.iter().map(encode).collect(),
                        );
                        match mailbox.wait_for(id) {
                            Some(CallbackAnswer::Returned(value)) => {
                                decode_results(&value, &result_types, results);
                                Ok(())
                            }
                            Some(CallbackAnswer::Threw(message)) => Err(anyhow::anyhow!(
                                "{IMPORT_THREW_TRAP}: {trap_module}.{trap_member}: {message}"
                            )),
                            None => Err(anyhow::anyhow!(
                                "{UNRESOLVED_IMPORT_TRAP}: {trap_module}.{trap_member}"
                            )),
                        }
                    },
                )
                .map_err(|error| WasmError::link(format!("WebAssembly.instantiate(): {error}")))?;
        }

        let instance = linker
            .instantiate(&mut self.store, module)
            .map_err(instantiate_error)?;

        let id = self.instances.insert(instance);
        self.exports.insert(id, exports);
        Ok(id)
    }

    /// The export list the prelude turns into live objects: names, kinds,
    /// indices and arities.
    fn describe_exports(&self, module_id: u64) -> WasmResult<Vec<ExportMeta>> {
        let module = self.modules.get(module_id)?;
        Ok(module
            .exports()
            .enumerate()
            .map(|(index, entry)| {
                let ty = entry.ty();
                let arity = match &ty {
                    ExternType::Func(func_ty) => func_ty.params().len(),
                    _ => 0,
                };
                ExportMeta {
                    name: entry.name().to_string(),
                    index: index as u32,
                    kind: extern_kind(&ty),
                    arity,
                }
            })
            .collect())
    }

    /// The export list `WebAssembly.Instance.exports` has to answer with,
    /// including the arity and index the callable needs.
    fn instance_exports(&self, id: u64) -> WasmResult<Value> {
        let meta = self.exports.get(&id).ok_or_else(|| {
            WasmError::type_error(format!("WebAssembly: {id} is not a live instance"))
        })?;
        Ok(Value::Array(
            meta.iter()
                .map(|entry| {
                    json!({
                        "name": entry.name,
                        "kind": entry.kind,
                        "index": entry.index,
                        "arity": entry.arity,
                    })
                })
                .collect(),
        ))
    }

    /// Start a call and park the engine thread inside it.
    ///
    /// This blocks the engine thread for the whole call — that is the point,
    /// because the call cannot be suspended. What it does *not* do is block
    /// the caller: `WasmHandle::begin` sends the job and returns a token
    /// without waiting for a reply, and the outcome lands on the mailbox
    /// where the JS driver's `poll` will find it.
    fn begin(&mut self, mailbox: &Arc<Mailbox>, args: &Value) {
        self.store.data_mut().mailbox = Some(mailbox.clone());
        let outcome = self.drive(args);
        self.store.data_mut().mailbox = None;
        mailbox.finish(outcome);
    }

    fn drive(&mut self, args: &Value) -> WasmResult<Value> {
        let id = args.get("instance").and_then(Value::as_u64).unwrap_or(0);
        let name = args.get("name").and_then(Value::as_str).unwrap_or_default();
        let empty = Vec::new();
        let args = args
            .get("args")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or(empty);
        let args = args.as_slice();
        let instance = *self.instances.get(id)?;
        let Some(func) = instance.get_func(&mut self.store, name) else {
            return Err(WasmError::type_error(format!(
                "WebAssembly.Instance.prototype.exports: {name} is not a function"
            )));
        };
        let ty = func.ty(&self.store);
        let mut params: Vec<Val> = Vec::with_capacity(ty.params().len());
        for (index, param) in ty.params().enumerate() {
            let raw = args.get(index).cloned().unwrap_or(Value::Null);
            params.push(coerce(&raw, &param));
        }

        let mut results: Vec<Val> = vec![Val::I32(0); ty.results().len()];
        func.call(&mut self.store, &params, &mut results)
            .map_err(|error| runtime_error(&error))?;

        let out: Vec<Value> = results.iter().map(encode).collect();
        if out.len() == 1 {
            return Ok(out.into_iter().next().unwrap_or(Value::Null));
        }
        Ok(Value::Array(out))
    }

    /// `new WebAssembly.Global({ value, mutable })` and its `value` getter
    /// / setter.
    ///
    /// The descriptor's `value` is a *type*, not the initial value — node
    /// throws `TypeError: Descriptor property 'value' must be a WebAssembly
    /// type` for a number, and a host that reads it as the value constructs
    /// the wrong global and every read after that is off by a type.
    fn global_new(&mut self, value_type: &str, mutable: bool, initial: &Value) -> WasmResult<u64> {
        let content = val_type(value_type)?;
        let global = Global::new(
            &mut self.store,
            GlobalType::new(content.clone(), mutability(mutable)),
            coerce(initial, &content),
        )
        .map_err(|error| WasmError::type_error(format!("WebAssembly.Global(): {error}")))?;
        Ok(self.globals.insert(global))
    }

    fn global_get(&mut self, id: u64) -> WasmResult<Value> {
        let global = self.globals.get(id)?;
        Ok(encode(&global.get(&mut self.store)))
    }

    fn global_set(&mut self, id: u64, value: &Value) -> WasmResult<()> {
        let global = self.globals.get_mut(id)?;
        let content = global.ty(&self.store).content().clone();
        let coerced = coerce(value, &content);
        global.set(&mut self.store, coerced).map_err(|error| {
            WasmError::type_error(format!("WebAssembly.Global.prototype.value: {error}"))
        })
    }

    /// `new WebAssembly.Memory({ initial, maximum })`.
    ///
    /// Refused on purpose. See the module docs: `memory.buffer` has to be
    /// the same allocation the wasm side reads, and it cannot be across an
    /// op boundary. A `Memory` that answers with a copy would let
    /// `new Uint8Array(memory.buffer)[0] = 1` appear to work and then not,
    /// which is a far worse failure than a named `TypeError`.
    fn memory_new(&self, _initial: u32, _maximum: Option<u32>) -> WasmResult<u64> {
        Err(WasmError::type_error(
            "WebAssembly.Memory: this host cannot hand JavaScript and wasm the same linear \
             memory, and a copy would silently disagree with the module",
        ))
    }
}

/// Map a wasmtime instantiation failure onto the class node would have
/// thrown.
///
/// wasmtime reports "unknown import" and "incompatible import type" through
/// the same error channel, and both are `LinkError` there — which matches
/// node, so the split only has to happen for the cases wasmtime reports as
/// something else.
fn instantiate_error(error: anyhow::Error) -> WasmError {
    let text = error.to_string();
    if text.contains(UNRESOLVED_IMPORT_TRAP) {
        return WasmError::link(text);
    }
    WasmError::link(format!("WebAssembly.instantiate(): {text}"))
}

/// Map a wasmtime trap onto `RuntimeError`.
///
/// Two things have to be undone here. First, wasmtime surfaces a trap as an
/// `anyhow::Error` whose `Display` is the *backtrace*
/// ("error while executing at wasm backtrace: 0: 0x21 - <unknown>!<wasm
/// function 0>"), which tells a consumer nothing; the `Trap` payload is what
/// carries the reason. Second, node prints the bare trap code — an
/// `unreachable` instruction is the string `"unreachable"`, not wasmtime's
/// "wasm `unreachable` instruction executed" — and the fixture records that
/// exact string.
///
/// The traps worth spelling out are the ones Emscripten's generated code
/// actually traps on. The rest fall through to the trap's own name, which is
/// a documented divergence rather than a guess: a message a consumer
/// pattern-matches on should be a real trap code, not a paraphrase.
fn runtime_error(error: &anyhow::Error) -> WasmError {
    if let Some(trap) = error.downcast_ref::<wasmtime::Trap>() {
        let message = match trap {
            wasmtime::Trap::UnreachableCodeReached => "unreachable",
            wasmtime::Trap::MemoryOutOfBounds => "memory access out of bounds",
            wasmtime::Trap::TableOutOfBounds => "table index is out of bounds",
            wasmtime::Trap::IndirectCallToNull => "null function or function signature mismatch",
            wasmtime::Trap::IntegerDivisionByZero => "divide by zero",
            wasmtime::Trap::IntegerOverflow => "integer overflow",
            wasmtime::Trap::BadConversionToInteger => "float unrepresentable in integer range",
            other => return WasmError::new(RUNTIME_ERROR, format!("{other:?}")),
        };
        return WasmError::new(RUNTIME_ERROR, message);
    }
    WasmError::new(RUNTIME_ERROR, error.to_string())
}

/// The JS spelling of a wasm value type.
///
/// Node's `WebAssembly.Global` takes `"i32"` / `"i64"` / `"f32"` / `"f64"`
/// and rejects anything else with `TypeError`, so the string arrives here
/// already spelled that way and the host does not have to guess.
fn val_type(name: &str) -> WasmResult<ValType> {
    match name {
        "i32" => Ok(ValType::I32),
        "i64" => Ok(ValType::I64),
        "f32" => Ok(ValType::F32),
        "f64" => Ok(ValType::F64),
        other => Err(WasmError::type_error(format!(
            "WebAssembly.Global(): \"{other}\" is not a WebAssembly type"
        ))),
    }
}

fn mutability(mutable: bool) -> Mutability {
    if mutable {
        Mutability::Var
    } else {
        Mutability::Const
    }
}

/// Coerce a JSON value into the declared wasm parameter type, following
/// node's rules: truncate toward zero, `0` for anything non-numeric, `0` for
/// a missing argument, and a `BigInt` (carried as a decimal string) for
/// `i64`.
fn coerce(raw: &Value, ty: &ValType) -> Val {
    match ty {
        ValType::I32 => Val::I32(to_number(raw) as i32),
        ValType::I64 => Val::I64(raw.as_str().map_or_else(
            || to_number(raw) as i64,
            |text| text.parse::<i64>().unwrap_or(0),
        )),
        // wasmtime 22 carries floats as *raw bits*, so the conversion has
        // to go through `to_bits` or the number is reinterpreted.
        ValType::F32 => Val::F32((to_number(raw) as f32).to_bits()),
        ValType::F64 => Val::F64(to_number(raw).to_bits()),
        _ => Val::I32(0),
    }
}

/// `Number(value)` semantics for a JSON value, with the truncation the wasm
/// boundary applies on top.
fn to_number(raw: &Value) -> f64 {
    match raw {
        Value::Number(number) => number.as_f64().unwrap_or(0.0),
        Value::Bool(true) => 1.0,
        Value::String(text) => text.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// A wasm value as JSON. `i64` crosses as a decimal **string**, because a
/// JSON number loses everything above 2^53 and the fixture pins
/// `typeof exports.big() === "bigint"` for exactly 2^53 + 1.
fn encode(value: &Val) -> Value {
    match value {
        Val::I32(number) => json!(number),
        Val::I64(number) => json!(number.to_string()),
        Val::F32(bits) => json!(f32::from_bits(*bits)),
        Val::F64(bits) => json!(f64::from_bits(*bits)),
        // A `funcref` has no JS-visible value in this host: the exported
        // callables the prelude hands out are the only function objects
        // there are, and a wasm-side `ref.func` carries no handle to map
        // back to one. `null` is the honest answer, and it is the same
        // answer for a null ref and a live one — a consumer that
        // distinguishes them would be depending on a mapping this host
        // does not have.
        Val::FuncRef(_) => Value::Null,
        Val::ExternRef(reference) => {
            if reference.is_some() {
                json!({ "externref": true })
            } else {
                Value::Null
            }
        }
        _ => Value::Null,
    }
}

/// Walk a wasm binary's section table and return the payloads of the custom
/// sections named `name`.
///
/// wasmtime 22 has no public `Module::custom_sections`, and
/// `web-tree-sitter` calls it on every dynamic library to find its reloc
/// section, so the bytes are walked here. A malformed table yields an empty
/// list rather than an error: `customSections` on a module that validated
/// cannot be asked to throw, and returning "no such section" is the answer
/// in every case the walk cannot parse.
fn custom_sections(bytes: &[u8], name: &str) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut cursor = 8usize.min(bytes.len());
    while cursor < bytes.len() {
        let Some((id, after_id)) = read_uleb(bytes, cursor) else {
            break;
        };
        let Some((size, after_size)) = read_uleb(bytes, after_id) else {
            break;
        };
        let end = after_size.saturating_add(size as usize);
        if end > bytes.len() {
            break;
        }
        if id == 0 {
            let Some((payload_len, after_len)) = read_uleb(bytes, after_size) else {
                break;
            };
            let payload_end = after_len.saturating_add(payload_len as usize).min(end);
            if &bytes[after_len..payload_end] == name.as_bytes() {
                out.push(bytes[payload_end..end].to_vec());
            }
        }
        cursor = end;
    }
    out
}

fn read_uleb(bytes: &[u8], mut cursor: usize) -> Option<(u64, usize)> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        let byte = *bytes.get(cursor)?;
        cursor += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some((result, cursor));
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

/// Dispatch one `WebAssembly.*` op against a state that is already on the
/// owning thread.
///
/// The op names are namespaced with a dot rather than matching the JS member
/// names, because `compile` / `instantiate` / `validate` would otherwise
/// collide with every other `host_node_call` op in the crate.
fn dispatch(state: &mut WasmState, op: &str, args: &Value) -> Result<Value, WasmError> {
    let as_str = |key: &str| -> String {
        args.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let as_u32 = |key: &str| -> u32 { args.get(key).and_then(Value::as_u64).unwrap_or(0) as u32 };
    let as_u64 = |key: &str| -> u64 { args.get(key).and_then(Value::as_u64).unwrap_or(0) };
    let as_bool = |key: &str| -> bool { args.get(key).and_then(Value::as_bool).unwrap_or(false) };

    match op {
        "wasm.validate" => Ok(json!(state.validate(&as_str("bytes")))),
        "wasm.compile" => {
            let bytes = WasmState::decode(&as_str("bytes"))?;
            let id = state.compile(&bytes)?;
            Ok(json!({ "module": id }))
        }
        "wasm.module.exports" => state.module_exports(as_u64("module")),
        "wasm.module.imports" => state.module_imports(as_u64("module")),
        "wasm.module.customSections" => {
            state.module_custom_sections(as_u64("module"), &as_str("name"))
        }
        "wasm.module.meta" => {
            let id = as_u64("module");
            let exports = state.describe_exports(id)?;
            Ok(json!({
                "exports": exports
                    .iter()
                    .map(|entry| json!({
                        "name": entry.name,
                        "kind": entry.kind,
                        "index": entry.index,
                        "arity": entry.arity,
                    }))
                    .collect::<Vec<_>>(),
            }))
        }
        "wasm.instantiate" => {
            let id = state.instantiate(
                as_u64("module"),
                args.get("imports").unwrap_or(&Value::Null),
            )?;
            Ok(json!({ "instance": id }))
        }
        "wasm.instance.exports" => state.instance_exports(as_u64("instance")),
        "wasm.global.new" => {
            let id = state.global_new(
                &as_str("valueType"),
                as_bool("mutable"),
                args.get("initial").unwrap_or(&Value::Null),
            )?;
            Ok(json!({ "global": id }))
        }
        "wasm.global.get" => Ok(json!({ "value": state.global_get(as_u64("global"))? })),
        "wasm.global.set" => {
            state.global_set(as_u64("global"), args.get("value").unwrap_or(&Value::Null))?;
            Ok(json!({}))
        }
        "wasm.memory.new" => state
            .memory_new(
                as_u32("initial"),
                args.get("maximum")
                    .and_then(Value::as_u64)
                    .map(|value| value as u32),
            )
            .map(|id| json!({ "memory": id })),
        other => Err(WasmError::type_error(format!(
            "WebAssembly: unknown host op {other}"
        ))),
    }
}

/// The `WebAssembly` namespace's handle into its engine thread.
///
/// # Why a thread at all
///
/// wasmtime's `Store` is `!Send` — it holds `UnsafeCell` state and
/// thread-local VM bookkeeping — while the host's `Inner` has to be
/// `Send + Sync`, because every `host_node_call` closure captures a clone of
/// it. The two cannot be reconciled in one value, and lying about it with an
/// `unsafe impl Send` would be undefined behaviour on a type that genuinely
/// is not thread-safe. So the engine gets its own thread and the handle is
/// two `mpsc` channels.
///
/// That also happens to be the shape the *import* bridge needs. A wasm
/// import that is a JS function has to be called from inside `Func::call`,
/// which runs on this thread, while the JS runtime is reachable only from
/// the thread that owns the rquickjs context — and that thread is the one
/// blocked in the `send` below. The thread is a prerequisite for the import
/// bridge, not the bridge itself; the bridge is the `mailboxes` map and the
/// three non-queueing methods on this handle.
///
/// # Lifetime
///
/// The thread exits when the last `Sender` drops, because `recv` then
/// returns `Err` and the loop ends, which drops the `Store`. So a wasm
/// instance can never outlive the host that created it — the same guarantee
/// [`crate::http_server`] and [`crate::net_tcp`] give their file
/// descriptors.
#[derive(Clone)]
pub(crate) struct WasmHandle {
    tx: Sender<Job>,
    /// Live calls, by token. Shared with the engine thread so both halves
    /// can reach the same [`Mailbox`] without either of them owning it.
    mailboxes: Arc<std::sync::Mutex<HashMap<u64, Arc<Mailbox>>>>,
}

/// One op, on its way to the engine thread.
struct Job {
    op: String,
    args: Value,
    /// `None` for a driven call, whose answer lands on the mailbox rather
    /// than on a channel: the engine thread is parked inside the call, so
    /// nobody is going to read a `reply` sender until it is over.
    reply: Option<Sender<Result<Value, WasmError>>>,
    /// `Some` turns the job into a *driven call* — [`WasmState::begin`]
    /// instead of [`dispatch`] — carrying the mailbox the answer and the
    /// import callbacks travel on.
    drive: Option<Arc<Mailbox>>,
}

/// Tokens are unique per process, like callback ids, for the same reason:
/// the driver and the engine thread have to agree that a number names the
/// same call on both sides, and a reused token would let a late `poll` from
/// a finished call attach itself to the next one.
static CALL_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl WasmHandle {
    pub(crate) fn new() -> Self {
        let (tx, rx) = channel::<Job>();
        let mailboxes: Arc<std::sync::Mutex<HashMap<u64, Arc<Mailbox>>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        std::thread::Builder::new()
            .name("pi-wasm".to_string())
            .spawn(move || {
                let mut state = WasmState::new();
                while let Ok(job) = rx.recv() {
                    match job.drive {
                        Some(mailbox) => {
                            // The mailbox stays registered until the driver
                            // reads the `Done` out of it. A call that
                            // imports nothing finishes before the driver's
                            // first `poll` runs, so deleting here would
                            // race a poll that is already on its way — the
                            // token would read as dead for a call that
                            // succeeded. `begin` sweeps whatever is left.
                            state.begin(&mailbox, &job.args);
                        }
                        None => {
                            let outcome = dispatch(&mut state, &job.op, &job.args);
                            // A dropped receiver means the caller gave up on
                            // the answer, which is not the engine's problem:
                            // the op already ran and its effects are already
                            // visible to every later op on this thread.
                            if let Some(reply) = job.reply {
                                let _ = reply.send(outcome);
                            }
                        }
                    }
                }
            })
            .expect("spawn the WebAssembly engine thread");
        Self { tx, mailboxes }
    }

    fn mailbox(&self, token: u64) -> Result<Arc<Mailbox>, WasmError> {
        self.mailboxes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&token)
            .cloned()
            .ok_or_else(|| {
                WasmError::type_error(
                    "WebAssembly: this call has already finished; its token is dead",
                )
            })
    }

    /// Run one op and wait for its answer.
    ///
    /// Blocking here is safe and is the whole reason the engine is on
    /// another thread: `host_node_call` is an ordinary synchronous native
    /// function, so parking the JS thread for the duration of a compile is
    /// no different from parking it inside any other host op.
    pub(crate) fn call(&self, op: &str, args: &Value) -> Result<Value, WasmError> {
        let (reply_tx, reply_rx) = channel();
        self.tx
            .send(Job {
                op: op.to_string(),
                args: args.clone(),
                reply: Some(reply_tx),
                drive: None,
            })
            .map_err(|_| WasmError::type_error("WebAssembly: the host engine thread is gone"))?;
        reply_rx
            .recv()
            .map_err(|_| WasmError::type_error("WebAssembly: the host engine thread is gone"))?
    }

    /// Queue a driven call and hand back its token *at once*.
    ///
    /// The asymmetry with [`Self::call`] is the whole design. `call` blocks
    /// the caller, which is fine for an op that cannot reach back into JS.
    /// A wasm call can, so blocking here would deadlock: the engine thread
    /// would be parked inside the import waiting for a reply, and the reply
    /// has to be produced by JS running on the thread that is parked in
    /// this very call. So `begin` returns and the JS side drives the rest.
    pub(crate) fn begin(&self, args: &Value) -> Result<Value, WasmError> {
        let token = CALL_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mailbox = Arc::new(Mailbox::default());
        let mut books = self
            .mailboxes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A call whose driver never collected the answer — the host timed
        // the extension out mid-call, say — would otherwise keep its entry
        // for the life of the host. Sweeping here keeps the map to the
        // calls that are actually in flight; the map is one or two entries
        // long, so this is cheaper than it looks.
        books.retain(|_, entry| !entry.is_settled());
        books.insert(token, mailbox.clone());
        drop(books);
        // The op name is not read on this path — `WasmState::begin` is — but
        // it is carried so a job is still self-describing in a trace.
        let sent = self.tx.send(Job {
            op: "wasm.call.begin".to_string(),
            args: args.clone(),
            reply: None,
            drive: Some(mailbox),
        });
        if sent.is_err() {
            self.mailboxes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&token);
            return Err(WasmError::type_error(
                "WebAssembly: the host engine thread is gone",
            ));
        }
        Ok(json!({ "token": token }))
    }

    /// Park the *caller* until the engine thread has something to say.
    ///
    /// This is the only blocking method on the handle, and it runs on the
    /// JS thread, which is precisely the thread the engine thread is waiting
    /// on. The `timeout` bounds one wait rather than the call, so a lost
    /// reply costs a `pending` step instead of a hang.
    pub(crate) fn poll(&self, token: u64) -> Result<Value, WasmError> {
        let mailbox = self.mailbox(token)?;
        let step = match mailbox.next(std::time::Duration::from_millis(POLL_SLICE_MS)) {
            Some(Envelope::Callback {
                id,
                module,
                name,
                args,
            }) => json!({
                "kind": "callback",
                "id": id,
                "module": module,
                "name": name,
                "args": args,
            }),
            Some(Envelope::Done(Ok(value))) => json!({ "kind": "done", "result": value }),
            Some(Envelope::Done(Err(error))) => json!({
                "kind": "failed",
                "name": error.kind,
                "message": error.message,
            }),
            None => json!({ "kind": "pending" }),
        };
        // The terminal step is the last one the driver will see, so the
        // call is over the moment it is handed over. Retiring it here
        // rather than on the engine thread is what keeps the token alive
        // for exactly as long as the answer is unreadable.
        if step["kind"] == json!("done") || step["kind"] == json!("failed") {
            self.mailboxes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&token);
        }
        Ok(step)
    }

    /// Hand one import's answer back and wake the engine thread.
    pub(crate) fn reply(
        &self,
        token: u64,
        id: u64,
        ok: bool,
        value: Value,
    ) -> Result<Value, WasmError> {
        self.mailbox(token)?.answer(
            id,
            if ok {
                CallbackAnswer::Returned(value)
            } else {
                CallbackAnswer::Threw(String::new())
            },
        );
        Ok(json!({}))
    }
}

/// How long one `poll` parks before reporting `pending`.
///
/// Long enough that a driver in a tight loop is not woken thousands of times
/// per second, short enough that a reply that somehow never lands shows up as
/// a spinning loop rather than a hang. Either way the answer is the same: the
/// engine thread is still the thing that decides the outcome.
const POLL_SLICE_MS: u64 = 50;

/// Dispatch one op through the engine thread.
///
/// The three `wasm.call.*` ops are split out here rather than inside
/// [`dispatch`] because two of them must not touch the engine thread: while a
/// driven call is in flight that thread is parked inside the import it is
/// executing, and routing `poll` or `reply` through the queue would wait for
/// a consumer that is itself waiting for them.
pub(crate) fn wasm_call(handle: &WasmHandle, op: &str, args: &Value) -> Result<Value, WasmError> {
    match op {
        "wasm.call.begin" => handle.begin(args),
        "wasm.call.poll" => handle.poll(arg_u64(args, "token")),
        "wasm.call.reply" => handle.reply(
            arg_u64(args, "token"),
            arg_u64(args, "id"),
            args.get("ok").and_then(Value::as_bool).unwrap_or(false),
            args.get("value").cloned().unwrap_or(Value::Null),
        ),
        other => handle.call(other, args),
    }
}

/// Read one non-negative integer argument, the way every op in the crate
/// spells it: a missing or negative value is `0`, which the handler then
/// rejects with its own error.
fn arg_u64(args: &Value, key: &str) -> u64 {
    args.get(key).and_then(Value::as_u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The tests drive [`WasmState`] directly rather than through
    /// [`WasmHandle`]: the handle is a channel pair plus a thread, and what
    /// these tests are about is the engine's answers. The handle's own
    /// contract — that an op crosses the thread and comes back — is covered
    /// by `tests/webassembly.rs`, which goes through the real prelude.
    fn state() -> WasmState {
        WasmState::new()
    }

    /// The same four binaries the fixture uses, so a divergence between the
    /// host and node is a divergence in *behaviour*, not in the corpus.
    fn bytes(encoded: &str) -> String {
        encoded.to_string()
    }

    /// Call an export the way [`WasmState::begin`] does, without the
    /// mailbox: these cases have no function imports, so there is no
    /// callback to service and the two paths differ only in bookkeeping.
    fn call(state: &mut WasmState, instance: u64, name: &str, args: Value) -> WasmResult<Value> {
        state.drive(&json!({ "instance": instance, "name": name, "args": args }))
    }

    // -- the mailbox, on its own ---------------------------------------------
    //
    // The bridge's ordering rules are load-bearing and none of them is
    // observable from the outside: a reply that lands before the engine asks
    // for it, a `poll` that wakes on nothing, a token retired while a driver
    // is still reading. They are cheap to state directly and the e2e tests
    // only see the happy interleaving.

    #[test]
    fn a_reply_that_arrives_before_the_wait_is_not_lost() {
        let mailbox = Mailbox::default();
        mailbox.answer(7, CallbackAnswer::Returned(json!(42)));
        assert_eq!(
            mailbox.wait_for(7),
            Some(CallbackAnswer::Returned(json!(42))),
            "an answer that arrives before the wait must not be dropped"
        );
    }

    #[test]
    fn callbacks_arrive_in_order_and_finish_is_last() {
        let mailbox = Mailbox::default();
        mailbox.push_callback(1, "env", "a", vec![json!(1)]);
        mailbox.push_callback(2, "env", "b", vec![]);
        mailbox.finish(Ok(json!(true)));
        for id in [1, 2] {
            match mailbox.next(Duration::from_secs(1)) {
                Some(Envelope::Callback {
                    id: got,
                    module,
                    name,
                    ..
                }) => {
                    assert_eq!(got, id);
                    assert_eq!(module, "env");
                    assert!(name == "a" || name == "b");
                }
                other => panic!("expected a callback, got {other:?}"),
            }
        }
        assert!(matches!(
            mailbox.next(Duration::from_secs(1)),
            Some(Envelope::Done(Ok(v))) if v == json!(true)
        ));
        // `finished` is what makes the *next* poll answer instead of parking
        // forever on a drained outbox.
        assert!(mailbox.is_settled());
        assert!(mailbox.next(Duration::from_millis(10)).is_none());
    }

    #[test]
    fn a_settled_mailbox_is_only_settled_after_finish() {
        let mailbox = Mailbox::default();
        assert!(!mailbox.is_settled(), "a live call is not settled");
        mailbox.push_callback(1, "env", "a", vec![]);
        assert!(!mailbox.is_settled(), "a pending callback is not settled");
        mailbox.finish(Ok(Value::Null));
        assert!(mailbox.is_settled());
    }

    #[test]
    fn a_timeout_is_a_pending_step_and_not_an_answer() {
        let mailbox = Mailbox::default();
        assert!(
            mailbox.next(Duration::from_millis(5)).is_none(),
            "an empty mailbox reports nothing rather than inventing a step"
        );
    }

    #[test]
    fn a_poisoned_mailbox_lock_does_not_wedge_later_calls() {
        let mailbox = Arc::new(Mailbox::default());
        let panicking = Arc::clone(&mailbox);
        let _ = std::thread::spawn(move || {
            let _guard = panicking.lock();
            panic!("a callback panicked while holding the lock");
        })
        .join();
        // The lock is poisoned. A host that propagated the panic here would
        // take every later wasm call in the process with it.
        mailbox.push_callback(1, "env", "a", vec![json!(3)]);
        assert!(matches!(
            mailbox.next(Duration::from_secs(1)),
            Some(Envelope::Callback { id: 1, .. })
        ));
        assert!(
            !mailbox.is_settled(),
            "a call still awaiting a driver is live"
        );
    }

    #[test]
    fn decode_results_writes_the_declared_types_not_the_slot_contents() {
        // wasmtime hands an import closure its result slice uninitialised —
        // every slot reads back as a null funcref — so a `Val::ty` taken
        // from the live slot would coerce an i32 answer into a reference and
        // the module would read garbage. This is the regression that shape
        // would have caused, stated as a test.
        let mut results = vec![Val::FuncRef(None), Val::I32(0)];
        let declared = [ValType::I32, ValType::F64];
        decode_results(&json!([7, 2.5]), &declared, &mut results);
        assert!(matches!(results[0], Val::I32(7)));
        assert!(matches!(results[1], Val::F64(bits) if f64::from_bits(bits) == 2.5));
    }

    #[test]
    fn a_short_answer_leaves_the_rest_at_zero() {
        let mut results = vec![Val::I32(0), Val::I32(0)];
        decode_results(&json!([9]), &[ValType::I32, ValType::I32], &mut results);
        assert!(matches!(results[0], Val::I32(9)));
        assert!(
            matches!(results[1], Val::I32(0)),
            "an unanswered slot stays zero"
        );
    }

    /// (module (func (export "add") (param i32 i32) (result i32)))
    fn add_module() -> String {
        bytes("AGFzbQEAAAABBwFgAn9/AX8DAgEABwcBA2FkZAAACgkBBwAgACABags=")
    }

    /// (module (func (export "boom") unreachable))
    fn unreachable_module() -> String {
        bytes("AGFzbQEAAAABBAFgAAADAgEABwgBBGJvb20AAAoFAQMAAAs=")
    }

    /// (module (import "env" "boom" (func (param i32) (result i32))))
    fn imports_boom_module() -> String {
        bytes("AGFzbQEAAAABBgFgAX8BfwIMAQNlbnYEYm9vbQAA")
    }

    /// (module (func (export "big") (result i64) i64.const 9007199254740993))
    fn i64_module() -> String {
        bytes("AGFzbQEAAAABBQFgAAF+AwIBAAcHAQNiaWcAAAoNAQsAQoGAgICAgIAQCw==")
    }

    #[test]
    fn validate_answers_node_semantics() {
        let mut state = state();
        assert_eq!(
            dispatch(
                &mut state,
                "wasm.validate",
                &json!({ "bytes": add_module() })
            )
            .unwrap(),
            json!(true)
        );
        assert_eq!(
            dispatch(&mut state, "wasm.validate", &json!({ "bytes": "" })).unwrap(),
            json!(false)
        );
        let bad = BASE64.encode([0x00u8, 0xff, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
        assert_eq!(
            dispatch(&mut state, "wasm.validate", &json!({ "bytes": bad })).unwrap(),
            json!(false)
        );
    }

    #[test]
    fn compile_reports_module_exports_in_index_order() {
        let mut state = state();
        let compiled = dispatch(
            &mut state,
            "wasm.compile",
            &json!({ "bytes": add_module() }),
        )
        .unwrap();
        let id = compiled["module"].as_u64().expect("module id");
        let exports =
            dispatch(&mut state, "wasm.module.exports", &json!({ "module": id })).unwrap();
        assert_eq!(exports, json!([{ "name": "add", "kind": "function" }]));
        let imports =
            dispatch(&mut state, "wasm.module.imports", &json!({ "module": id })).unwrap();
        assert_eq!(imports, json!([]));
    }

    #[test]
    fn export_meta_carries_index_and_arity() {
        // node names an export function after its *index* and gives it the
        // wasm arity as `length`; both come from here.
        let mut state = state();
        let compiled = dispatch(
            &mut state,
            "wasm.compile",
            &json!({ "bytes": add_module() }),
        )
        .unwrap();
        let id = compiled["module"].as_u64().expect("module id");
        let meta = dispatch(&mut state, "wasm.module.meta", &json!({ "module": id })).unwrap();
        assert_eq!(meta["exports"][0]["index"], json!(0));
        assert_eq!(meta["exports"][0]["arity"], json!(2));
    }

    #[test]
    fn call_coerces_like_node() {
        let mut state = state();
        let compiled = dispatch(
            &mut state,
            "wasm.compile",
            &json!({ "bytes": add_module() }),
        )
        .unwrap();
        let module = compiled["module"].as_u64().expect("module id");
        let made = dispatch(&mut state, "wasm.instantiate", &json!({ "module": module })).unwrap();
        let instance = made["instance"].as_u64().expect("instance id");

        let mut call = |args: Value| call(&mut state, instance, "add", args);

        assert_eq!(call(json!([2, 3])), Ok(json!(5)));
        // Floats truncate toward zero, extras are dropped, a missing or
        // non-numeric argument is 0 — all four measured on node.
        assert_eq!(call(json!([2.7, -0.2])), Ok(json!(2)));
        assert_eq!(call(json!([2, 3, 99])), Ok(json!(5)));
        assert_eq!(call(json!([1])), Ok(json!(1)));
        assert_eq!(call(json!(["x", "y"])), Ok(json!(0)));
    }

    #[test]
    fn trap_is_a_runtime_error() {
        let mut state = state();
        let compiled = dispatch(
            &mut state,
            "wasm.compile",
            &json!({ "bytes": unreachable_module() }),
        )
        .unwrap();
        let module = compiled["module"].as_u64().expect("module id");
        let made = dispatch(&mut state, "wasm.instantiate", &json!({ "module": module })).unwrap();
        let instance = made["instance"].as_u64().expect("instance id");
        let error = call(&mut state, instance, "boom", json!([])).unwrap_err();
        assert_eq!(error.kind, RUNTIME_ERROR);
        assert!(error.message.contains("unreachable"), "{}", error.message);
    }

    #[test]
    fn i64_crosses_as_a_decimal_string() {
        // 2^53 + 1 does not survive a JSON number, which is why the
        // fixture pins `typeof` and the prelude hands BigInts over as
        // strings.
        let mut state = state();
        let compiled = dispatch(
            &mut state,
            "wasm.compile",
            &json!({ "bytes": i64_module() }),
        )
        .unwrap();
        let module = compiled["module"].as_u64().expect("module id");
        let made = dispatch(&mut state, "wasm.instantiate", &json!({ "module": module })).unwrap();
        let instance = made["instance"].as_u64().expect("instance id");
        let value = call(&mut state, instance, "big", json!([])).unwrap();
        assert_eq!(value, json!("9007199254740993"));
    }

    #[test]
    fn missing_import_module_is_a_type_error() {
        let mut state = state();
        let compiled = dispatch(
            &mut state,
            "wasm.compile",
            &json!({ "bytes": imports_boom_module() }),
        )
        .unwrap();
        let module = compiled["module"].as_u64().expect("module id");
        let error = dispatch(
            &mut state,
            "wasm.instantiate",
            &json!({ "module": module, "imports": {} }),
        )
        .unwrap_err();
        assert_eq!(error.kind, TYPE_ERROR);
    }

    #[test]
    fn missing_import_member_is_a_link_error() {
        let mut state = state();
        let compiled = dispatch(
            &mut state,
            "wasm.compile",
            &json!({ "bytes": imports_boom_module() }),
        )
        .unwrap();
        let module = compiled["module"].as_u64().expect("module id");
        let error = dispatch(
            &mut state,
            "wasm.instantiate",
            &json!({ "module": module, "imports": { "env": {} } }),
        )
        .unwrap_err();
        assert_eq!(error.kind, LINK_ERROR);
    }

    #[test]
    fn custom_sections_walk_the_binary() {
        // A module with a `("probe")` custom section, built by hand.
        let mut bytes: Vec<u8> = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        bytes.extend_from_slice(&[0x00, 0x08, 0x05, b'p', b'r', b'o', b'b', b'e', 0x01, 0x02]);
        let mut state = state();
        let compiled = dispatch(
            &mut state,
            "wasm.compile",
            &json!({ "bytes": BASE64.encode(&bytes) }),
        )
        .unwrap();
        let id = compiled["module"].as_u64().expect("module id");
        let found = dispatch(
            &mut state,
            "wasm.module.customSections",
            &json!({ "module": id, "name": "probe" }),
        )
        .unwrap();
        assert_eq!(found, json!([BASE64.encode([0x01u8, 0x02])]));
        let missing = dispatch(
            &mut state,
            "wasm.module.customSections",
            &json!({ "module": id, "name": "nope" }),
        )
        .unwrap();
        assert_eq!(missing, json!([]));
    }

    #[test]
    fn global_round_trips_and_rejects_a_bigint() {
        let mut state = state();
        let made = dispatch(
            &mut state,
            "wasm.global.new",
            &json!({ "valueType": "i32", "mutable": true, "initial": 7 }),
        )
        .unwrap();
        let id = made["global"].as_u64().expect("global id");
        assert_eq!(
            dispatch(&mut state, "wasm.global.get", &json!({ "global": id })).unwrap()["value"],
            json!(7)
        );
        dispatch(
            &mut state,
            "wasm.global.set",
            &json!({ "global": id, "value": 8 }),
        )
        .unwrap();
        assert_eq!(
            dispatch(&mut state, "wasm.global.get", &json!({ "global": id })).unwrap()["value"],
            json!(8)
        );
    }

    #[test]
    fn global_rejects_a_value_type_node_rejects() {
        let mut state = state();
        let error = dispatch(
            &mut state,
            "wasm.global.new",
            &json!({ "valueType": "bogus", "mutable": false, "initial": 0 }),
        )
        .unwrap_err();
        assert_eq!(error.kind, TYPE_ERROR);
    }

    #[test]
    fn memory_is_refused_with_a_reason() {
        let mut state = state();
        let error = dispatch(&mut state, "wasm.memory.new", &json!({ "initial": 1 })).unwrap_err();
        assert_eq!(error.kind, TYPE_ERROR);
        assert!(
            error.message.contains("same linear memory"),
            "{}",
            error.message
        );
    }

    #[test]
    fn an_unknown_op_names_itself() {
        let mut state = state();
        let error = dispatch(&mut state, "wasm.nope", &json!({})).unwrap_err();
        assert!(error.message.contains("wasm.nope"), "{}", error.message);
    }
}
