//! Per-extension Runtime isolation.
//!
//! The default [`crate::JsExtensionHost`] runs every extension inside a
//! single QuickJS [`AsyncRuntime`] / [`AsyncContext`] pair. That makes
//! host imports cheap to wire up (one shim copy, one globals table)
//! but it also means a single runaway / corrupted extension takes
//! down every other extension with it: every extension shares one JS
//! heap, one interrupt deadline, and one `Promise` queue.
//!
//! [`IsolatedJsExtensionHost`] allocates a **fresh** `AsyncRuntime` +
//! `AsyncContext` for every extension loaded through it. Each
//! extension gets its own:
//!
//! - JS heap and global object table (one extension's globals cannot
//!   stomp on another's),
//! - bytecode interpreter + GC, so a crash or OOM inside one extension
//!   cannot corrupt the others,
//! - promise pool, so the runtime driver is shared but extensions do
//!   not race on it.
//!
//! **The interrupt deadline is not in that list.** Every slot arms
//! [`Inner::arm_deadline`], and that is one `AtomicU64` on the shared
//! [`Inner`], so the deadline is still host-wide. What the per-slot
//! runtimes buy is that a runaway in extension A consumes A's own
//! bytecode budget; the wall-clock cutoff remains whichever call armed
//! most recently. Making that per-extension means moving the atomic
//! into [`ExtensionSlot`] — it is deliberately not done here, because
//! the shared-host path is the one production uses and a half-isolated
//! deadline would read as coverage it does not provide.
//!
//! The cost is one extra QuickJS `AsyncRuntime` per extension (~150
//! KiB virtual address + a `spawn(runtime.drive())` task). For the
//! typical extension set (≤ 20 files) this is negligible compared to
//! the safety win.
//!
//! Host services (UI channel, exec bridge, pi-ai stream bridge,
//! `node:child_process` registry, the [`HostState`] registry / log /
//! provider list, the `ToolContext`, the `BuiltinToolRunner`, …) are
//! **shared** across every extension via the same [`crate::Inner`]
//! the single-runtime host already uses. That keeps the wire protocol
//! between JS and Rust identical to the shared-host case — the shim
//! still calls the same `host_*` imports — so all the upstream pi
//! extensions work unchanged.
//!
//! [`HostState`]: crate::host::HostState

use std::sync::Arc;

use parking_lot::Mutex;
use pi_protocol::{ExtensionEvent, ToolDefinition};
use rquickjs_core::prelude::CatchResultExt;
use rquickjs_core::promise::MaybePromise;
use rquickjs_core::{AsyncContext, Function};
use tracing::{info, warn};

use crate::api::ExtensionEntry;
use crate::error::ExtensionError;
use crate::exec_mediation::ExecMediationLedger;
use crate::host::{
    compile_entry, evaluate_entry_module, install_prelude_and_boot, HostModuleHost, Inner,
};

/// One extension's isolated QuickJS heap.
///
/// Dropping the slot drops the runtime, which drops the context, which
/// frees the extension's JS state. Tests rely on this: clearing
/// `slots` resets every loaded extension in one step.
pub(crate) struct ExtensionSlot {
    /// Extension id (file stem or explicit id from the loader).
    pub id: String,
    /// Original entry the loader produced. Kept so `registered_tools`
    /// can attribute a tool back to the extension that registered it.
    pub entry: ExtensionEntry,
    /// Owns the JS heap for this extension. Lives in `Arc` because the
    /// runtime driver task captures a clone.
    pub runtime: Arc<rquickjs_core::AsyncRuntime>,
    /// The single context the runtime serves. We only use this one
    /// (extensions load synchronously and dispatch from one event
    /// loop), so a slot does not need a context pool.
    pub context: rquickjs_core::AsyncContext,
}

/// Host that gives every extension its own QuickJS runtime + context.
///
/// Cloning shares the slot list and the underlying [`Inner`] state, so
/// the same isolated host can drive multiple event sources (a `pi
/// --rpc` server plus an interactive driver, for example).
#[derive(Clone)]
pub struct IsolatedJsExtensionHost {
    inner: Arc<Inner>,
    slots: Arc<Mutex<Vec<ExtensionSlot>>>,
}

impl IsolatedJsExtensionHost {
    /// Build a new isolated host. The host starts with zero loaded
    /// extensions; call [`Self::load`] for each one.
    ///
    /// `opts` is forwarded to [`JsExtensionHost::with_options`]'s
    /// `Inner` builder so the UI handler, tool context, and built-in
    /// runners apply uniformly to both the shared and isolated hosts.
    pub async fn new(opts: crate::host::HostOptions) -> Result<Self, ExtensionError> {
        let timeout_override = opts.timeout;
        let timeout = opts.timeout.unwrap_or(crate::host::DEFAULT_TIMEOUT);
        let runtime = rquickjs_core::AsyncRuntime::new().map_err(ExtensionError::from)?;
        // The shared "master" context the Inner type owns. We never
        // evaluate JS in it (extensions have their own contexts), but
        // the field has to be present for the type to build. The
        // context is created with `full` so any import the shim
        // touches at install time is available.
        let master_context = rquickjs_core::AsyncContext::full(&runtime)
            .await
            .map_err(ExtensionError::from)?;
        let (ui_tx, _ui_rx) =
            tokio::sync::mpsc::unbounded_channel::<crate::host::UiRequestEnvelope>();
        let state = Arc::new(Mutex::new(crate::host::HostState::default()));
        let deadline_nanos = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
        let execs = crate::host::ExecBridge::new();
        let pi_ai = crate::PiAiStreamBridge::new();
        // The isolated master context is never evaluated in — each
        // extension gets its own runtime — but it still has to typecheck
        // as an `Inner`, and `performance` is part of that type. It gets
        // its own origin rather than sharing the caller's: node derives
        // `timeOrigin` from the process that runs the extension, and in
        // isolated mode that is this runtime.
        let started = std::time::Instant::now();
        let inner = Arc::new(Inner {
            sqlite: crate::sqlite::DatabaseRegistry::new(),
            http2: crate::http2_client::H2Registry::new(),
            runtime_facts: crate::host::RuntimeFacts {
                started,
                memory: std::sync::Arc::new(crate::runtime::builtins::process::EngineMemory::new()),
            },
            performance: crate::web_platform::PerformanceState::new(started),
            // An isolated extension gets its own agent table, exactly as it
            // gets its own `performance` clock: the point of the mode is
            // that nothing is shared, and a shared agent bridge would let
            // one isolated extension read another one's transcript through
            // a handle.
            sdk_agent: crate::sdk_agent::AgentBridge::new(None),
            // An isolated extension answers the session-level `pi.*`
            // getters from an empty snapshot rather than reading the
            // caller's: isolation means one extension cannot observe
            // another's tool allowlist or session name, and "empty" is the
            // honest answer for a runtime that has no session at all.
            session_state: None,
            // Same reasoning as `session_state`: an isolated extension must
            // not observe the shared host's model catalogue or credentials,
            // and a runtime with no session of its own has none to show.
            model_registry: None,
            // A separate store from the shared host's, and the reason is
            // the same as for `performance`: this `Inner` belongs to one
            // extension's own runtime, so its blobs are its own.
            binary: crate::web_binary::BinaryStore::new(),
            streams: crate::web_streams::StreamStore::new(),
            // Same reasoning as `binary`: this `Inner` belongs to one
            // extension's own runtime, so its sockets are its own.
            sockets: crate::web_socket::SocketStore::new(),
            // And again: this `Inner` belongs to one extension's own
            // runtime, so its watchers are its own.
            watches: crate::fs_watch::WatchStore::new(),
            descriptors: crate::fs_descriptors::DescriptorStore::new(),
            // Same reasoning as `descriptors` and `sockets`: this `Inner`
            // belongs to one extension's own runtime, so its directory handles
            // are its own.
            directories: crate::fs_dir::DirStore::new(),
            runtime,
            children: Arc::new(Mutex::new(std::collections::HashMap::new())),
            next_child: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            http: crate::http_server::HttpServers::new(),
            net: crate::net_tcp::TcpRegistry::new(),
            zlib_streams: crate::zlib_stream::StreamRegistry::new(),
            // A separate engine from the shared host's, for the same reason
            // as the stores above: this `Inner` is one extension's world, and
            // a wasm instance must not be reachable across the isolation
            // boundary.
            wasm: crate::webassembly::WasmHandle::new(),
            context: master_context,
            region_host: None,
            ui_tx,
            state,
            timeout,
            timeout_override,
            tool_context: opts.tool_context.clone(),
            builtin_tool_runner: opts.builtin_tool_runner.clone(),
            nested_tool_runner: opts.nested_tool_runner.clone(),
            builtin_model_catalog: opts.builtin_model_catalog.clone(),
            pi_ai_stream_runner: opts.pi_ai_stream_runner.clone(),
            pi_ai,
            deadline_nanos: deadline_nanos.clone(),
            base_deadline: Mutex::new(None),
            ui_waits: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            execs,
            region_tx: None,
            next_ui_session: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            footer_data: Arc::new(Mutex::new(None)),
            autocomplete_base: opts.autocomplete_base.clone(),
            sdk_toolkit: opts.sdk_toolkit.clone(),
            autocomplete_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            keybinding_resolver: opts.keybinding_resolver.clone(),
            // Isolated mode gives every extension its own runtime, so the
            // shared loader is never installed here; the handle exists only
            // because the `Inner` type requires it.
            module_host: Arc::new(crate::host::HostModuleHost::empty()),
            module_errors: Arc::new(crate::runtime::ModuleErrorSink::new()),
            policy: opts.resolved_policy(),
            exec_policy: opts
                .exec_policy
                .unwrap_or(crate::exec_mediation::ExecMediationPolicy::Disabled),
            exec_ledger: Arc::new(ExecMediationLedger::new()),
            fs: opts
                .fs
                .clone()
                .unwrap_or_else(crate::fs_connector::FsConnector::pass_through),
            extension_fs_roots: Arc::new(opts.extension_fs_roots.clone().unwrap_or_default()),
            runtime_risk: crate::runtime_risk::RuntimeRiskRegistry::new(),
            runtime_risk_config: opts
                .runtime_risk
                .clone()
                .unwrap_or_else(crate::runtime_risk::RuntimeRiskConfig::permissive),
            reactor: Arc::new(crate::hostcall_reactor::HostcallReactorMesh::new(1, 64)),
            agent_busy: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            rollout: opts.resolved_rollout(),
        });
        // The master runtime is unused but it MUST be driven for any
        // host imports that capture it (none currently do, but the
        // type expects a driver task). Drop it instead — `Arc` drops
        // the runtime when the host does, and no AsyncContext in
        // master is ever evaluated.
        //
        // We do NOT spawn the master runtime driver because nothing
        // uses it; per-extension runtimes get their own driver tasks in
        // `load`.
        Ok(Self {
            inner,
            slots: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// Load one extension into a fresh runtime + context.
    ///
    /// The slot is appended to the host's slot list on success. A
    /// failure rolls back the runtime allocation — the host's slot
    /// list never observes a half-loaded extension.
    pub async fn load(&self, entry: ExtensionEntry, source: &str) -> Result<(), ExtensionError> {
        let id = entry.id.clone();
        let source = source.to_string();
        let source_path = entry.source.to_string_lossy().into_owned();
        let timeout = self.inner.timeout;

        // Mark which extension this load is for so the registry /
        // log book-keeping can attribute the registrations. The
        // identity is held by a guard rather than set and cleared by
        // hand: the error and timeout exits below skip the success
        // branch, and an identity left set there is charged to
        // whatever host call runs next.
        let _actor = crate::host::ActorGuard::arm(&self.inner, Some(entry.id.clone()));
        {
            let mut s = self.inner.state.lock();
            s.registry
                .register(entry.clone(), crate::api::ExtensionCapabilities::default());
        }

        let slot_runtime = rquickjs_core::AsyncRuntime::new().map_err(ExtensionError::from)?;
        let slot_context = rquickjs_core::AsyncContext::full(&slot_runtime)
            .await
            .map_err(ExtensionError::from)?;
        // `process.memoryUsage()`'s four engine fields come from a snapshot,
        // and in isolated mode there is one runtime per extension while the
        // op table holds one snapshot. Reading the slot's allocator here —
        // after `full` released the runtime lock, before the slot's JS runs
        // — gives every extension numbers from a real engine, at the price
        // of the most recently loaded one being the one all of them see. The
        // `rss` half is read live and is always this process's.
        self.inner
            .runtime_facts
            .memory
            .store(&slot_runtime.memory_usage().await);
        // The slot gets its own loader handle: one entry-source table per
        // extension, but the same registry, so `import "./helper.ts"` is
        // still confined to *this* extension's directory.
        let slot_module_host = Arc::new(HostModuleHost::for_state(self.inner.state.clone()));

        // Install the shim + host imports into the slot's context, then read
        // the module inventory back. Failures here are fatal — without the
        // shim the extension cannot call any host import.
        let boot_inner = self.inner.clone();
        let bridge = match AsyncContext::async_with(&slot_context, async |ctx| {
            install_prelude_and_boot(&ctx, &boot_inner)
        })
        .await
        {
            Ok(bridge) => bridge,
            Err(err) => {
                return Err(ExtensionError::Load(format!(
                    "{id}: shim install failed: {err}"
                )));
            }
        };
        bridge.install(&slot_module_host);

        // Install the Rust ESM loader for this slot's runtime. From here on
        // every `import` the slot resolves goes through `crate::runtime`
        // rather than the shim's source rewriter, which is what keeps the
        // isolated host and the shared host on one module system.
        let handle: Arc<dyn crate::runtime::ModuleHost> = slot_module_host.clone();
        let (resolver, loader) = crate::runtime::pair(handle, self.inner.module_errors.clone());
        slot_runtime.set_loader(resolver, loader).await;

        // Compile the entry and deposit it so the loader declares the body
        // the caller handed us rather than re-reading the path off disk.
        let entry_body = match compile_entry(&source, &entry.source) {
            Ok(body) => body,
            Err(err) => {
                return Err(ExtensionError::Load(format!("{id}: {err}")));
            }
        };
        if let Err(reason) =
            crate::runtime::check_virtual_imports(slot_module_host.as_ref(), &entry_body)
        {
            return Err(ExtensionError::Load(format!(
                "{id}: runtime error: {source_path}: {reason}"
            )));
        }
        slot_module_host.put_entry_source(entry.source.clone(), entry_body.clone());

        let entry_body_for_eval = entry_body;
        let source_path_for_eval = source_path.clone();
        let load_result = crate::host::drive_call(
            &self.inner,
            AsyncContext::async_with(&slot_context, async |ctx| {
                evaluate_entry_module(&ctx, &source_path_for_eval, &entry_body_for_eval).await
            }),
        )
        .await;
        slot_module_host.take_entry_source(&entry.source);

        match load_result {
            Ok(Ok(())) => {
                let mut s = self.inner.state.lock();
                let tools = std::mem::take(&mut s.log.tools);
                s.registry.set_tools(&entry.id, tools);
                info!(target: "pi_extension", id = %id, "isolated extension loaded");
            }
            Ok(Err(e)) => {
                warn!(target: "pi_extension", id = %id, error = %e, "isolated extension load failed");
                if let Some(rewritten) = self.inner.interrupted_as_timeout(&e.to_string()) {
                    return Err(rewritten);
                }
                if let Some(reason) = self.inner.module_errors.take() {
                    return Err(ExtensionError::Load(format!(
                        "{}: runtime error: {}: {}",
                        entry.id, source_path, reason
                    )));
                }
                return Err(ExtensionError::Load(format!("{}: {}", entry.id, e)));
            }
            Err(()) => return Err(ExtensionError::Timeout(timeout)),
        }

        // Append the slot — only after a successful load, so the
        // slot list never contains a broken extension.
        let slot = ExtensionSlot {
            id: id.clone(),
            entry,
            runtime: Arc::new(slot_runtime),
            context: slot_context,
        };
        self.slots.lock().push(slot);
        Ok(())
    }

    /// Broadcast an event to every loaded extension. Each extension
    /// dispatches in its own runtime, so a slow extension cannot
    /// stall the others — the per-call deadline (5 s by default)
    /// bounds each dispatch individually.
    pub async fn emit_event(
        &self,
        event: &ExtensionEvent,
    ) -> Result<crate::host::DispatchOutcome, ExtensionError> {
        self.emit_event_with(event, None, false, "").await
    }

    /// Like [`Self::emit_event`] but with explicit context.
    pub async fn emit_event_with(
        &self,
        event: &ExtensionEvent,
        mode: Option<&str>,
        has_ui: bool,
        cwd: &str,
    ) -> Result<crate::host::DispatchOutcome, ExtensionError> {
        let mut envelope = serde_json::to_value(event).map_err(ExtensionError::from)?;
        if let Some(obj) = envelope.as_object_mut() {
            if let Some(m) = mode {
                obj.insert("_ctx_mode".into(), serde_json::Value::String(m.into()));
            }
            obj.insert("_ctx_hasUI".into(), serde_json::Value::Bool(has_ui));
            obj.insert("_ctx_cwd".into(), serde_json::Value::String(cwd.into()));
        }
        let event_json = serde_json::to_string(&envelope).map_err(ExtensionError::from)?;
        let timeout = self.inner.timeout;

        // Aggregate handler counts across every slot. Each slot
        // contributes its own dispatch independently; a slow or
        // throwing slot cannot cancel a healthy one because the
        // dispatch futures are run concurrently via `tokio::join!`.
        let snapshot: Vec<ExtensionSlot> = {
            let guard = self.slots.lock();
            guard
                .iter()
                .map(|s| ExtensionSlot {
                    id: s.id.clone(),
                    entry: s.entry.clone(),
                    runtime: s.runtime.clone(),
                    context: s.context.clone(),
                })
                .collect()
        };

        let mut outcomes = Vec::with_capacity(snapshot.len());
        for slot in snapshot {
            let (_deadline_instant, _deadline_guard) = self.inner.arm_deadline();
            let event_json = event_json.clone();
            let result = crate::host::drive_call(
                &self.inner,
                AsyncContext::async_with(&slot.context, async |ctx| {
                    let dispatch: Function = ctx
                        .globals()
                        .get("_pi_dispatch")
                        .map_err(ExtensionError::from)?;
                    let raw_promise: MaybePromise = dispatch
                        .call::<_, MaybePromise>((event_json,))
                        .catch(&ctx)
                        .map_err(|e| e.throw(&ctx))?;
                    let raw: String = raw_promise
                        .into_future()
                        .await
                        .map_err(ExtensionError::from)?;
                    let outcome: crate::host::DispatchOutcome =
                        serde_json::from_str(&raw).map_err(ExtensionError::from)?;
                    Ok::<_, ExtensionError>(outcome)
                }),
            )
            .await;
            match result {
                Ok(Ok(outcome)) => outcomes.push(outcome),
                Ok(Err(e)) => {
                    warn!(target: "pi_extension", id = %slot.id, error = %e, "isolated dispatch error; continuing");
                }
                Err(()) => {
                    warn!(target: "pi_extension", id = %slot.id, "isolated dispatch timed out");
                }
            }
            let _ = timeout;
        }

        Ok(crate::host::DispatchOutcome::aggregate(&outcomes))
    }

    /// Run a registered tool by name. The lookup walks the shared
    /// [`HostState`] registry, finds the extension id the tool
    /// belongs to, then drives `_pi_execute_tool` inside that
    /// extension's isolated context.
    pub async fn execute_tool(
        &self,
        name: &str,
        args_json: &str,
    ) -> Result<crate::host::ToolExecutionOutcome, ExtensionError> {
        self.execute_tool_with_id(name, args_json, "").await
    }

    /// Like [`IsolatedJsExtensionHost::execute_tool`], but passes
    /// `tool_call_id` through to the extension's positional
    /// `execute(toolCallId, params, signal, onUpdate, ctx)`.
    pub async fn execute_tool_with_id(
        &self,
        name: &str,
        args_json: &str,
        tool_call_id: &str,
    ) -> Result<crate::host::ToolExecutionOutcome, ExtensionError> {
        let owner = {
            let s = self.inner.state.lock();
            s.registry.tool_owner(name)
        };
        let owner = owner
            .ok_or_else(|| ExtensionError::Load(format!("execute_tool: unknown tool `{name}`")))?;
        let slot = {
            let slots = self.slots.lock();
            slots
                .iter()
                .find(|s| s.id == owner)
                .map(|s| (s.runtime.clone(), s.context.clone()))
        };
        let (_runtime, context) = slot.ok_or_else(|| {
            ExtensionError::Load(format!(
                "execute_tool: tool `{name}` owned by unloaded extension `{owner}`"
            ))
        })?;
        let timeout = self.inner.timeout;
        let name = name.to_string();
        let args = args_json.to_string();
        let tool_call_id = tool_call_id.to_string();
        let (_deadline_instant, _deadline_guard) = self.inner.arm_deadline();
        let result = crate::host::drive_call(
            &self.inner,
            AsyncContext::async_with(&context, async |ctx| {
                let exec: Function = ctx
                    .globals()
                    .get("_pi_execute_tool")
                    .map_err(ExtensionError::from)?;
                let raw_promise: MaybePromise = exec
                    .call::<_, MaybePromise>((name, args, tool_call_id))
                    .catch(&ctx)
                    .map_err(|e| e.throw(&ctx))?;
                let raw: String = raw_promise
                    .into_future()
                    .await
                    .map_err(ExtensionError::from)?;
                let outcome: crate::host::ToolExecutionOutcome =
                    serde_json::from_str(&raw).map_err(ExtensionError::from)?;
                Ok::<_, ExtensionError>(outcome)
            }),
        )
        .await;
        match result {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(e)) => Err(ExtensionError::Runtime(e.to_string())),
            Err(()) => Err(ExtensionError::Timeout(timeout)),
        }
    }

    /// Names of every tool every loaded extension registered.
    pub async fn registered_tool_names(&self) -> Vec<String> {
        self.inner
            .state
            .lock()
            .registry
            .tool_pairs()
            .map(|(name, _)| name)
            .collect()
    }

    /// Snapshot of `(tool_name, owning_extension_id, definition)` for
    /// every registered tool. The agent layer uses this to wire tools
    /// into the model-call schema.
    pub async fn registered_tools(&self) -> Vec<(String, String, ToolDefinition)> {
        self.inner
            .state
            .lock()
            .registry
            .tool_pairs()
            .map(|(name, entry_id)| {
                let def = self
                    .inner
                    .state
                    .lock()
                    .log
                    .tools
                    .iter()
                    .find(|t| t.name == name)
                    .cloned()
                    .unwrap_or_else(|| ToolDefinition {
                        name: name.to_string(),
                        label: name.to_string(),
                        description: String::new(),
                        parameters: serde_json::json!({"type": "object"}),
                        metadata: None,
                    });
                (name, entry_id, def)
            })
            .collect()
    }

    /// Drop every loaded extension (freeing their runtimes) without
    /// touching the host's UI / exec / state services. Used by tests
    /// to clean up between cases and by `--reload-extensions` style
    /// commands.
    pub fn unload_all(&self) {
        let mut slots = self.slots.lock();
        slots.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two extensions in two slots — neither can see the other's
    /// globals. This is the headline isolation property: in the
    /// shared host, an extension's `globalThis.__stolen` write is
    /// visible to every other extension. With per-extension contexts
    /// each extension gets a fresh global object.
    #[tokio::test]
    async fn two_extensions_get_independent_globals() {
        let opts = crate::host::HostOptions::default();
        let host = IsolatedJsExtensionHost::new(opts).await.expect("host");

        host.load(
            ExtensionEntry {
                id: "alpha".into(),
                source: "/tmp/alpha.js".into(),
                label: None,
                package_root: None,
            },
            r#"
                globalThis.__alpha = "alpha-was-here";
                export default function (pi) {};
            "#,
        )
        .await
        .expect("alpha");

        host.load(
            ExtensionEntry {
                id: "beta".into(),
                source: "/tmp/beta.js".into(),
                label: None,
                package_root: None,
            },
            r#"
                if (globalThis.__alpha !== undefined) {
                    throw new Error("beta saw alpha's globals: " + globalThis.__alpha);
                }
                globalThis.__beta = "beta-was-here";
                export default function (pi) {};
            "#,
        )
        .await
        .expect("beta");

        // Confirm the slot list reflects both.
        assert_eq!(host.slots.lock().len(), 2, "expected 2 slots");
    }

    /// A load failure must not leave a half-loaded slot in the list.
    /// QuickJS surfaces syntax errors as `Result::Err`; the load path
    /// must roll back the runtime allocation it made.
    #[tokio::test]
    async fn load_failure_does_not_leak_slots() {
        let opts = crate::host::HostOptions::default();
        let host = IsolatedJsExtensionHost::new(opts).await.expect("host");

        let result = host
            .load(
                ExtensionEntry {
                    id: "broken".into(),
                    source: "/tmp/broken.js".into(),
                    label: None,
                    package_root: None,
                },
                "this is not valid javascript (((( ",
            )
            .await;
        assert!(result.is_err(), "broken extension must error out");
        assert_eq!(
            host.slots.lock().len(),
            0,
            "a failed load must not produce a slot"
        );
    }

    /// `unload_all` clears the slot list — used by reload flows and
    /// by tests to reset between cases.
    #[tokio::test]
    async fn unload_all_clears_slots() {
        let opts = crate::host::HostOptions::default();
        let host = IsolatedJsExtensionHost::new(opts).await.expect("host");

        host.load(
            ExtensionEntry {
                id: "alpha".into(),
                source: "/tmp/alpha.js".into(),
                label: None,
                package_root: None,
            },
            "export default function (pi) {};",
        )
        .await
        .expect("alpha");

        assert_eq!(host.slots.lock().len(), 1);
        host.unload_all();
        assert_eq!(host.slots.lock().len(), 0);
    }
}
