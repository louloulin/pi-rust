//! The host: serves types, holds objects, runs roots — the local half of
//! `packages/chord/src/host.ts`.
//!
//! Ported here: serving, references (`get` / `hold`), roots and code
//! versions, registries, principal invalidation and `close`. Links
//! (`accept` / `connect` / routes), facets and reload arrive with
//! `connection`, `remote` and `reload`; a reference to a type placed on another
//! host fails `unavailable` until then.

use std::any::Any;
use std::cell::{Cell as StdCell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::{Rc, Weak};

use futures::future::LocalBoxFuture;
use serde_json::Value;

use super::contract::{bind, resolve_host, Contract, Scope};
use super::errors::{invalid, ChordError, ChordErrorCode, ChordResult};
use super::object::{
    await_ready, Ctx, CtxFields, ObjectIdentity, ObjectImpl, ObjectStatus, RefImpl, RefOwner,
    Reference,
};
use super::publish::enqueue;
use super::registry::{Registry, RegistryConflict};
use super::sched::{CancelToken, Outcome, Remove, Runtime};
use super::schema::{canonical_identity, canonical_json, deep_equal, normalize};
use super::service::{Decls, Factory, ServeOptions, Service};
use super::types::GetOptions;

/// An installed registry table: key and value in registration order.
pub type RegistryTable = Rc<Vec<(String, Rc<dyn Any>)>>;

type TableListener = Rc<dyn Fn(&RegistryTable, u64)>;

/// Maps a principal to its object key.
pub type PrincipalKeyFn = Rc<dyn Fn(&Value) -> String>;

/// What `create_host` takes.
pub struct HostOptions {
    /// The host's name (`server`, `session:S1`, ...).
    pub name: String,
    /// The principal of the host's own code: roots it starts, code inside its
    /// objects, and its `lifetime: "host"` objects. Compared by
    /// `principal_key`, so an equal principal from elsewhere reaches the same
    /// objects.
    pub principal: Value,
    /// Maps a principal to its object key (should include connection
    /// provenance and grant revision). Defaults to canonical JSON.
    pub principal_key: Option<PrincipalKeyFn>,
    /// Validates every cell write and exposed state value against its
    /// schemas.
    pub dev: bool,
    /// Errors from background work (disposal, listeners, tasks). Defaults to
    /// stderr.
    pub on_error: Option<Rc<dyn Fn(ChordError)>>,
    /// Milliseconds a reload waits for an object's aborted tasks to finish
    /// before it starts their replacements anyway (reported). Default 5000.
    pub task_stop_deadline: f64,
    /// Milliseconds an activation (or a reload's prepare) waits for its
    /// references to be ready and hydrated, and an awaited `get` for its
    /// reference, before failing with `unavailable/ready_timeout`. Default
    /// 60000.
    pub ready_timeout: f64,
    /// The event loop the host runs on.
    pub runtime: Runtime,
}

impl HostOptions {
    /// Options with the defaults.
    pub fn new(name: &str, principal: Value, runtime: Runtime) -> Self {
        Self {
            name: name.to_owned(),
            principal,
            principal_key: None,
            dev: false,
            on_error: None,
            task_stop_deadline: 5000.0,
            ready_timeout: 60_000.0,
            runtime,
        }
    }
}

/// Options of `root`.
#[derive(Default, Clone)]
pub struct RootOptions {
    /// The principal the root acts as (default: the host's own).
    pub principal: Option<Value>,
    /// Aborts the root.
    pub signal: Option<CancelToken>,
    /// Start the root in a retained code version. Defaults to the current one.
    pub code_version: Option<u64>,
}

/// One code version of the host.
pub struct CodeVersionState {
    /// Its id.
    pub id: u64,
    /// The services of this version.
    pub services: RefCell<BTreeMap<String, Rc<Service>>>,
    /// Registry tables of this version.
    pub tables: RefCell<HashMap<String, RegistryTable>>,
    /// Running roots with the number of their calls running here.
    pub roots: RefCell<HashMap<String, usize>>,
    /// Aborts every root of this code version (forced retirement).
    pub abort: CancelToken,
}

impl CodeVersionState {
    fn new(id: u64) -> Rc<Self> {
        Rc::new(Self {
            id,
            services: RefCell::new(BTreeMap::new()),
            tables: RefCell::new(HashMap::new()),
            roots: RefCell::new(HashMap::new()),
            abort: CancelToken::new(),
        })
    }
}

/// A live view of one registry.
pub struct RegistryView {
    host: Weak<HostImpl>,
    registry: Registry,
}

impl RegistryView {
    /// Table of `ctx.code_version`, or of the current code version without
    /// ctx.
    pub fn table(&self, ctx: Option<&Ctx>) -> ChordResult<RegistryTable> {
        let host = self
            .host
            .upgrade()
            .expect("the host outlives its registry views");
        let version = match ctx {
            None => Rc::clone(&host.current.borrow()),
            Some(ctx) => host
                .code_versions
                .borrow()
                .get(&ctx.code_version())
                .cloned()
                .ok_or_else(|| {
                    ChordError::new(
                        ChordErrorCode::Superseded,
                        format!("code version {} is retired", ctx.code_version()),
                    )
                })?,
        };
        let table = version.tables.borrow().get(&self.registry.name).cloned();
        Ok(table.unwrap_or_else(|| Rc::new(Vec::new())))
    }

    /// The value under `key`.
    pub fn get(&self, key: &str, ctx: Option<&Ctx>) -> ChordResult<Option<Rc<dyn Any>>> {
        Ok(self
            .table(ctx)?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| Rc::clone(v)))
    }

    /// Called with the current table immediately and whenever a new table is
    /// installed.
    pub fn subscribe(&self, listener: TableListener) -> Remove {
        let host = self
            .host
            .upgrade()
            .expect("the host outlives its registry views");
        let name = self.registry.name.clone();
        host.subscribers
            .borrow_mut()
            .entry(name.clone())
            .or_default()
            .push(Rc::clone(&listener));
        if let Ok(table) = self.table(None) {
            listener(&table, host.current_code_version());
        }
        let weak = Rc::downgrade(&host);
        Box::new(move || {
            if let Some(host) = weak.upgrade() {
                if let Some(listeners) = host.subscribers.borrow_mut().get_mut(&name) {
                    listeners.retain(|l| !Rc::ptr_eq(l, &listener));
                }
            }
        })
    }
}

/// A host whose principals are JSON values.
pub struct HostImpl {
    weak: Weak<HostImpl>,
    name: String,
    dev: bool,
    principal: Value,
    runtime: Runtime,
    in_factory: StdCell<usize>,
    failed: RefCell<Option<ChordError>>,
    objects: RefCell<HashMap<String, Rc<ObjectImpl>>>,
    code_versions: RefCell<BTreeMap<u64, Rc<CodeVersionState>>>,
    /// The host's own references to its `lifetime: "host"` objects, by type
    /// name.
    host_objects: RefCell<Vec<(String, Rc<dyn Reference>)>>,
    current: RefCell<Rc<CodeVersionState>>,
    pending: RefCell<Option<Rc<CodeVersionState>>>,
    /// Types behind a reload gate: new objects of these types are rejected
    /// `upgrade_conflict` until commit/abort.
    gating: RefCell<Option<HashSet<String>>>,
    task_stop_deadline: f64,
    ready_timeout: f64,
    principal_key: Rc<dyn Fn(&Value) -> String>,
    /// `principal_key(principal)`: an equal principal is the host's own,
    /// whatever object carries it.
    self_key: String,
    on_error: Rc<dyn Fn(ChordError)>,
    dying: RefCell<HashMap<String, Rc<ObjectImpl>>>,
    touches: RefCell<HashMap<String, Vec<Rc<ObjectImpl>>>>,
    /// First-registration order of keys, per registry.
    order: RefCell<HashMap<String, Vec<String>>>,
    subscribers: RefCell<HashMap<String, Vec<TableListener>>>,
    /// Roots started on this host that have not ended.
    local: RefCell<HashSet<String>>,
    incarnation: String,
    root_seq: StdCell<u64>,
}

/// Creates a host.
pub fn create_host(options: HostOptions) -> Rc<HostImpl> {
    HostImpl::new(options)
}

impl HostImpl {
    fn new(options: HostOptions) -> Rc<Self> {
        let principal_key: Rc<dyn Fn(&Value) -> String> = options
            .principal_key
            .unwrap_or_else(|| Rc::new(canonical_json));
        let self_key = principal_key(&options.principal);
        let current = CodeVersionState::new(1);
        let mut code_versions = BTreeMap::new();
        code_versions.insert(1, Rc::clone(&current));
        // The incarnation keeps root ids unique across restarts of a host
        // with the same name.
        let incarnation = format!(
            "{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos())
        );
        Rc::new_cyclic(|weak| Self {
            weak: weak.clone(),
            name: options.name,
            dev: options.dev,
            principal: options.principal,
            runtime: options.runtime,
            in_factory: StdCell::new(0),
            failed: RefCell::new(None),
            objects: RefCell::new(HashMap::new()),
            code_versions: RefCell::new(code_versions),
            host_objects: RefCell::new(Vec::new()),
            current: RefCell::new(current),
            pending: RefCell::new(None),
            gating: RefCell::new(None),
            task_stop_deadline: options.task_stop_deadline,
            ready_timeout: options.ready_timeout,
            principal_key,
            self_key,
            on_error: options
                .on_error
                .unwrap_or_else(|| Rc::new(|error| eprintln!("chord: {error}"))),
            dying: RefCell::new(HashMap::new()),
            touches: RefCell::new(HashMap::new()),
            order: RefCell::new(HashMap::new()),
            subscribers: RefCell::new(HashMap::new()),
            local: RefCell::new(HashSet::new()),
            incarnation,
            root_seq: StdCell::new(0),
        })
    }

    fn rc(&self) -> Rc<HostImpl> {
        self.weak.upgrade().expect("a host is alive while it runs")
    }

    /// Identity of this host (contexts remember whose they are).
    pub fn id(&self) -> usize {
        self as *const HostImpl as usize
    }

    /// The host's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether writes are validated.
    pub fn dev(&self) -> bool {
        self.dev
    }

    /// The host's own principal.
    pub fn principal(&self) -> &Value {
        &self.principal
    }

    /// The event loop.
    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    /// The `readyTimeout` option.
    pub fn ready_timeout(&self) -> f64 {
        self.ready_timeout
    }

    /// The `taskStopDeadline` option.
    pub fn task_stop_deadline(&self) -> f64 {
        self.task_stop_deadline
    }

    /// Nesting depth of running factories.
    pub fn in_factory(&self) -> usize {
        self.in_factory.get()
    }

    pub(crate) fn enter_factory(&self) {
        self.in_factory.set(self.in_factory.get() + 1);
    }

    pub(crate) fn exit_factory(&self) {
        self.in_factory.set(self.in_factory.get() - 1);
    }

    /// Set when a commit failed midway: the host admits no more work.
    pub fn failed(&self) -> Option<ChordError> {
        self.failed.borrow().clone()
    }

    /// A commit failed midway: from now on this host admits no work (calls
    /// fail `unavailable/host_failed`).
    pub fn fail(&self, error: ChordError) {
        if self.failed.borrow().is_none() {
            *self.failed.borrow_mut() = Some(error.clone());
        }
        self.report(error);
    }

    /// Reports an error from background work.
    pub fn report(&self, error: ChordError) {
        (self.on_error)(error);
    }

    /// Whether `principal` is the host's own: the same key as `self`.
    pub fn is_self(&self, principal: &Value) -> bool {
        *principal == self.principal || (self.principal_key)(principal) == self.self_key
    }

    /// The current code version id.
    pub fn code_version(&self) -> u64 {
        self.current.borrow().id
    }

    /// The current code version id.
    pub fn current_code_version(&self) -> u64 {
        self.code_version()
    }

    /// Whether `code_version` is retained.
    pub fn has_code_version(&self, code_version: u64) -> bool {
        self.code_versions.borrow().contains_key(&code_version)
    }

    /// Every retained code version with its services, plus a running reload's
    /// pending one.
    pub fn retained_code_versions(&self) -> Vec<(u64, BTreeMap<String, Rc<Service>>)> {
        let mut result: Vec<(u64, BTreeMap<String, Rc<Service>>)> = self
            .code_versions
            .borrow()
            .iter()
            .map(|(id, state)| (*id, state.services.borrow().clone()))
            .collect();
        if let Some(pending) = self.pending.borrow().as_ref() {
            result.push((pending.id, pending.services.borrow().clone()));
        }
        result
    }

    /// The code version a running reload will commit.
    pub fn pending_code_version(&self) -> Option<u64> {
        self.pending.borrow().as_ref().map(|p| p.id)
    }

    /// The current code for a type; a type a running reload adds is served
    /// from the pending code version.
    pub fn service(&self, type_name: &str) -> Option<Rc<Service>> {
        self.current
            .borrow()
            .services
            .borrow()
            .get(type_name)
            .cloned()
            .or_else(|| {
                self.pending
                    .borrow()
                    .as_ref()
                    .and_then(|p| p.services.borrow().get(type_name).cloned())
            })
    }

    // ─── serving ───

    /// Registers a factory for a type. A `lifetime: "host"` type's one object
    /// starts at once.
    pub fn serve(
        self: &Rc<Self>,
        contract: &Rc<Contract>,
        factory: Factory,
        options: ServeOptions,
    ) -> ChordResult<()> {
        let service = Rc::new(
            Service::new(Rc::clone(contract), factory, options, "")
                .map_err(|e| invalid("definition", e.0, None))?,
        );
        self.serve_into(&self.current.borrow(), Rc::clone(&service))?;
        if service.host_lifetime() {
            self.start_host_object(&service)?;
        }
        Ok(())
    }

    fn serve_into(&self, version: &CodeVersionState, service: Rc<Service>) -> ChordResult<()> {
        let name = service.contract.name.clone();
        if version.services.borrow().contains_key(&name) {
            return Err(invalid(
                "duplicate",
                format!("{name} is already served"),
                None,
            ));
        }
        if let Some(placement) = &service.contract.description.host {
            if !placement.placed_on(&self.name) {
                return Err(invalid(
                    "placement",
                    format!(
                        "{name} is declared for {}, but {} serves it",
                        placement.text(),
                        self.name
                    ),
                    None,
                ));
            }
        }
        version.services.borrow_mut().insert(name, service);
        Ok(())
    }

    fn start_host_object(self: &Rc<Self>, service: &Rc<Service>) -> ChordResult<Rc<dyn Reference>> {
        let reference = self.acquire(
            &service.contract,
            Value::Object(Default::default()),
            None,
            RefOwner::Host,
            None,
            false,
        )?;
        self.host_objects
            .borrow_mut()
            .push((service.contract.name.clone(), Rc::clone(&reference)));
        let host = Rc::clone(self);
        reference.ready().on_settled(move |outcome| {
            if let Err(error) = outcome {
                host.report(error.clone());
            }
        });
        Ok(reference)
    }

    /// Resolves once the host objects present at call time are ready.
    pub fn ready(&self) -> LocalBoxFuture<'static, ChordResult<()>> {
        let readies: Vec<Outcome> = self
            .host_objects
            .borrow()
            .iter()
            .map(|(_, reference)| reference.ready())
            .collect();
        Box::pin(async move {
            for outcome in futures::future::join_all(readies.iter().map(|r| r.wait())).await {
                outcome?;
            }
            Ok(())
        })
    }

    // ─── references ───

    /// Where an object of a remote type lives when that is another host: its
    /// name and the input normalized with the caller's contract. `None`: here
    /// (and every local type).
    fn elsewhere(
        &self,
        contract: &Contract,
        input: &Value,
    ) -> ChordResult<Option<(String, Value)>> {
        let Some(placement) = &contract.description.host else {
            return Ok(None);
        };
        if contract.scope != Scope::Remote {
            return Ok(None);
        }
        let normalized = normalize(&contract.input, input, &format!("{} input", contract.name))?;
        let at = resolve_host(&contract.name, placement, &normalized)?;
        Ok((at != self.name).then_some((at, normalized)))
    }

    fn principal_part(&self, principal: &Value) -> String {
        if self.is_self(principal) {
            "host".to_owned()
        } else {
            format!("p:{}", (self.principal_key)(principal))
        }
    }

    fn remote_key(&self, contract: &Contract, normalized: &Value, principal: &Value) -> String {
        let identity = canonical_identity(&contract.input, normalized);
        format!(
            "@{}\u{0}{identity}\u{0}{}\u{0}{}",
            contract.name,
            self.principal_part(principal),
            contract.fingerprint
        )
    }

    /// The service a reference binds against: the current one, or for a
    /// prepare rerun (`candidate`) the running reload's pending one, so
    /// consumer and provider of a breaking change can reload in one batch.
    fn binding_service(&self, type_name: &str, candidate: bool) -> Option<Rc<Service>> {
        if candidate {
            if let Some(pending) = self.pending.borrow().as_ref() {
                if let Some(service) = pending.services.borrow().get(type_name) {
                    return Some(Rc::clone(service));
                }
            }
        }
        self.service(type_name)
    }

    /// The address of `input` for `principal`, normalized. A `lifetime:
    /// "host"` type has one object: the empty input, for the host principal,
    /// whoever asks; another input is invalid.
    fn locate(
        &self,
        service: &Service,
        input: &Value,
        principal: &Value,
    ) -> ChordResult<(String, Value, Value)> {
        let contract = &service.contract;
        let name = &contract.name;
        let normalized = normalize(&contract.input, input, &format!("{name} input"))?;
        let identity = canonical_identity(&contract.input, &normalized);
        let mut principal = principal.clone();
        if service.host_lifetime() {
            let empty = normalize(
                &contract.input,
                &serde_json::json!({}),
                &format!("{name} input"),
            )?;
            if identity != canonical_identity(&contract.input, &empty) {
                return Err(invalid(
                    "input",
                    format!("{name} has lifetime \"host\": its one object has the empty input"),
                    None,
                ));
            }
            principal = self.principal.clone();
        }
        let address = format!(
            "{name}\u{0}{identity}\u{0}{}",
            self.principal_part(&principal)
        );
        Ok((address, normalized, principal))
    }

    fn unknown_type(&self, type_name: &str) -> ChordError {
        ChordError::with_reason(
            ChordErrorCode::Unavailable,
            "unknown_type",
            format!("{type_name} is not served by {}", self.name),
        )
    }

    /// The address a reference to `contract` with `input` has.
    pub fn address_of(
        &self,
        contract: &Contract,
        input: &Value,
        principal: &Value,
        candidate: bool,
    ) -> ChordResult<String> {
        if let Some((_, normalized)) = self.elsewhere(contract, input)? {
            return Ok(self.remote_key(contract, &normalized, principal));
        }
        let service = self
            .binding_service(&contract.name, candidate)
            .ok_or_else(|| self.unknown_type(&contract.name))?;
        Ok(self.locate(&service, input, principal)?.0)
    }

    /// Acquires a reference: creates the object if there is none at the
    /// address.
    pub fn acquire(
        self: &Rc<Self>,
        contract: &Rc<Contract>,
        input: Value,
        options: Option<GetOptions>,
        owner: RefOwner,
        from: Option<&Rc<ObjectImpl>>,
        candidate: bool,
    ) -> ChordResult<Rc<dyn Reference>> {
        if let Some((at, _)) = self.elsewhere(contract, &input)? {
            return Err(ChordError::new(
                ChordErrorCode::Unavailable,
                format!("no route to {at}"),
            ));
        }
        let service = self
            .binding_service(&contract.name, candidate)
            .ok_or_else(|| self.unknown_type(&contract.name))?;
        bind(
            &service.contract,
            service.options.accepts.as_ref(),
            contract,
        )?;
        let principal = options
            .as_ref()
            .and_then(|o| o.principal.clone())
            .unwrap_or_else(|| self.principal.clone());
        let (address, normalized, principal) = self.locate(&service, &input, &principal)?;
        // The provider's own placement decides, never where a request says it
        // is going (a client picks that).
        if let Some(placement) = &service.contract.description.host {
            let at = resolve_host(&contract.name, placement, &normalized)?;
            if at != self.name {
                return Err(invalid(
                    "placement",
                    format!(
                        "{} with this input lives on {at}, not {}",
                        contract.name, self.name
                    ),
                    None,
                ));
            }
        }
        let mut object = self.objects.borrow().get(&address).cloned();
        if let (Some(from), Some(existing)) = (from, &object) {
            if Rc::ptr_eq(existing, from) || reaches(existing, from) {
                return Err(invalid(
                    "cycle",
                    format!("{} -> {address} would create a ref cycle", from.address),
                    None,
                ));
            }
        }
        if object.is_none() {
            if self
                .gating
                .borrow()
                .as_ref()
                .is_some_and(|gating| gating.contains(&contract.name))
            {
                return Err(ChordError::with_reason(
                    ChordErrorCode::UpgradeConflict,
                    "gate",
                    format!("{} is being upgraded; retry", contract.name),
                ));
            }
            let dying = self.dying.borrow().get(&address).cloned();
            if dying
                .as_ref()
                .is_some_and(|d| d.status() == ObjectStatus::Disposed)
            {
                self.dying.borrow_mut().remove(&address);
            }
            let created = ObjectImpl::new(
                self,
                ObjectIdentity {
                    address: address.clone(),
                    type_name: contract.name.clone(),
                    input: normalized,
                    principal,
                    host_lifetime: service.host_lifetime(),
                },
            );
            self.objects
                .borrow_mut()
                .insert(address.clone(), Rc::clone(&created));
            // A new object for an address still being disposed waits for that
            // cleanup (exclusive resources).
            let after = dying
                .filter(|d| d.status() == ObjectStatus::Disposing)
                .map(|d| d.dispose(false, None));
            created.start(after);
            object = Some(created);
        }
        let object = object.expect("the object exists or was just created");
        let reference = RefImpl::new(&object, contract, owner);
        object.add_ref(&reference);
        Ok(reference as Rc<dyn Reference>)
    }

    /// An object finished activating badly or is being disposed: it no longer
    /// answers for its address.
    pub fn forget(&self, object: &Rc<ObjectImpl>) {
        let mut objects = self.objects.borrow_mut();
        if objects
            .get(&object.address)
            .is_some_and(|current| Rc::ptr_eq(current, object))
        {
            objects.remove(&object.address);
        }
        drop(objects);
        if object.status() == ObjectStatus::Disposing {
            self.dying
                .borrow_mut()
                .insert(object.address.clone(), Rc::clone(object));
        }
    }

    /// The object finished its disposal.
    pub fn disposed(&self, object: &Rc<ObjectImpl>) {
        let mut dying = self.dying.borrow_mut();
        if dying
            .get(&object.address)
            .is_some_and(|d| Rc::ptr_eq(d, object))
        {
            dying.remove(&object.address);
        }
    }

    /// A root touched `object`: remember it, to end its lease with the root.
    pub fn touch(&self, root_id: &str, object: &Rc<ObjectImpl>) {
        let mut touches = self.touches.borrow_mut();
        let touched = touches.entry(root_id.to_owned()).or_default();
        if !touched.iter().any(|o| Rc::ptr_eq(o, object)) {
            touched.push(Rc::clone(object));
        }
    }

    // ─── roots ───

    /// Starts a root: `f` runs with a context of its own, and the references
    /// it takes are released when it settles.
    pub fn root<T: 'static>(
        self: &Rc<Self>,
        f: impl FnOnce(Ctx) -> LocalBoxFuture<'static, ChordResult<T>> + 'static,
        options: RootOptions,
    ) -> LocalBoxFuture<'static, ChordResult<T>> {
        let host = Rc::clone(self);
        let seq = self.root_seq.get() + 1;
        self.root_seq.set(seq);
        let root_id = format!("{}#{}:{seq}", self.name, self.incarnation);
        self.local.borrow_mut().insert(root_id.clone());
        Box::pin(async move {
            let code_version = options
                .code_version
                .unwrap_or_else(|| host.current_code_version());
            host.join_root(&root_id, code_version, f, options).await
        })
    }

    /// Runs `f` inside root `root_id` of `code_version`. A root counts as
    /// running here (for retirement) while any of its calls runs here.
    pub async fn join_root<T>(
        self: &Rc<Self>,
        root_id: &str,
        code_version_id: u64,
        f: impl FnOnce(Ctx) -> LocalBoxFuture<'static, ChordResult<T>>,
        options: RootOptions,
    ) -> ChordResult<T> {
        let Some(code_version) = self.code_versions.borrow().get(&code_version_id).cloned() else {
            self.local.borrow_mut().remove(root_id);
            return Err(ChordError::new(
                ChordErrorCode::Superseded,
                format!(
                    "code version {code_version_id} is not retained by {}",
                    self.name
                ),
            ));
        };
        *code_version
            .roots
            .borrow_mut()
            .entry(root_id.to_owned())
            .or_insert(0) += 1;
        // Forced retirement aborts what still runs on a code version before
        // closing what only it used.
        let mut signals = Vec::new();
        if let Some(signal) = options.signal {
            signals.push(signal);
        }
        signals.push(code_version.abort.clone());
        let ctx = Ctx::new(
            self,
            CtxFields {
                signals,
                root_id: root_id.to_owned(),
                code_version: code_version.id,
                principal: options.principal.unwrap_or_else(|| self.principal.clone()),
                holder: false,
            },
        );
        struct Finish {
            host: Rc<HostImpl>,
            ctx: Ctx,
            code_version: Rc<CodeVersionState>,
            root_id: String,
        }
        impl Drop for Finish {
            fn drop(&mut self) {
                self.ctx.close();
                let count = {
                    let mut roots = self.code_version.roots.borrow_mut();
                    let count = roots.get(&self.root_id).copied().unwrap_or(1) - 1;
                    if count > 0 {
                        roots.insert(self.root_id.clone(), count);
                    } else {
                        roots.remove(&self.root_id);
                    }
                    count
                };
                if count == 0 {
                    self.host.end_root(&self.root_id);
                }
            }
        }
        let _finish = Finish {
            host: Rc::clone(self),
            ctx: ctx.clone(),
            code_version,
            root_id: root_id.to_owned(),
        };
        f(ctx).await
    }

    /// A root ended: end its leases.
    pub fn end_root(&self, root_id: &str) {
        self.local.borrow_mut().remove(root_id);
        let touched = self
            .touches
            .borrow_mut()
            .remove(root_id)
            .unwrap_or_default();
        for object in touched {
            object.root_ended(root_id);
        }
    }

    // ─── registries ───

    /// A live view of `registry`.
    pub fn registry(self: &Rc<Self>, registry: &Registry) -> RegistryView {
        RegistryView {
            host: Rc::downgrade(self),
            registry: registry.clone(),
        }
    }

    /// Builds registry tables from (object, declarations) pairs. Fails
    /// `invalid/registry_conflict`.
    pub fn build_tables(
        &self,
        entries: &[(Rc<ObjectImpl>, Rc<RefCell<Decls>>)],
    ) -> ChordResult<HashMap<String, RegistryTable>> {
        type Slot = (Rc<dyn Any>, Rc<ObjectImpl>);
        let mut by_registry: HashMap<String, Vec<(String, Slot)>> = HashMap::new();
        for (object, decls) in entries {
            for registration in decls.borrow().registrations.values() {
                let slots = by_registry
                    .entry(registration.registry.name.clone())
                    .or_default();
                match slots.iter_mut().find(|(key, _)| *key == registration.key) {
                    Some((_, existing)) => {
                        if !Rc::ptr_eq(&existing.1, object)
                            && registration.registry.conflict == RegistryConflict::Error
                        {
                            return Err(invalid(
                                "registry_conflict",
                                format!(
                                    "{}: {} registered by {} and {}",
                                    registration.registry.name,
                                    registration.key,
                                    existing.1.address,
                                    object.address
                                ),
                                None,
                            ));
                        }
                        *existing = (Rc::clone(&registration.value), Rc::clone(object));
                    }
                    None => slots.push((
                        registration.key.clone(),
                        (Rc::clone(&registration.value), Rc::clone(object)),
                    )),
                }
                let mut order = self.order.borrow_mut();
                let keys = order.entry(registration.registry.name.clone()).or_default();
                if !keys.contains(&registration.key) {
                    keys.push(registration.key.clone());
                }
            }
        }
        let order = self.order.borrow();
        let mut tables = HashMap::new();
        for (name, mut slots) in by_registry {
            let keys = order.get(&name).cloned().unwrap_or_default();
            slots.sort_by_key(|(key, _)| keys.iter().position(|k| k == key).unwrap_or(usize::MAX));
            tables.insert(
                name,
                Rc::new(
                    slots
                        .into_iter()
                        .map(|(key, (value, _))| (key, value))
                        .collect::<Vec<_>>(),
                ),
            );
        }
        Ok(tables)
    }

    /// Live objects with their current declarations; objects waiting for a
    /// reload's commit only with `candidates`.
    pub fn live_decls(&self, candidates: bool) -> Vec<(Rc<ObjectImpl>, Rc<RefCell<Decls>>)> {
        self.objects
            .borrow()
            .values()
            .filter(|o| {
                o.status() == ObjectStatus::Live && (candidates || !o.deferred_runtime.get())
            })
            .map(|o| (Rc::clone(o), o.decls()))
            .collect()
    }

    /// Fails if `decls` would conflict with the live objects' registrations.
    pub fn check_registrations(&self, object: &ObjectImpl, decls: &Decls) -> ChordResult<()> {
        if decls.registrations.is_empty() {
            return Ok(());
        }
        let this = self.objects.borrow().get(&object.address).cloned();
        let mut entries: Vec<(Rc<ObjectImpl>, Rc<RefCell<Decls>>)> = self
            .live_decls(false)
            .into_iter()
            .filter(|(other, _)| other.address != object.address)
            .collect();
        if let Some(this) = this {
            entries.push((this, Rc::new(RefCell::new(decls.clone()))));
        }
        self.build_tables(&entries).map(|_| ())
    }

    /// Rebuilds the current registry tables from live objects (plus
    /// `including`, which is finishing activation).
    pub fn registries_changed(&self, including: Option<&Rc<ObjectImpl>>) {
        let mut entries: Vec<_> = self
            .live_decls(false)
            .into_iter()
            .filter(|(object, _)| including.is_none_or(|i| !Rc::ptr_eq(object, i)))
            .collect();
        if let Some(including) = including {
            entries.push((Rc::clone(including), including.decls()));
        }
        match self.build_tables(&entries) {
            Ok(tables) => self.install_tables(&self.current.borrow(), tables, false),
            Err(error) => self.report(error),
        }
    }

    /// Installs tables for `code_version`; subscribers hear about changed
    /// tables of the current code version (all tables when `all`).
    pub fn install_tables(
        &self,
        code_version: &Rc<CodeVersionState>,
        tables: HashMap<String, RegistryTable>,
        all: bool,
    ) {
        let before = std::mem::replace(&mut *code_version.tables.borrow_mut(), tables.clone());
        if !Rc::ptr_eq(code_version, &self.current.borrow()) {
            return;
        }
        let empty: RegistryTable = Rc::new(Vec::new());
        let subscribers: Vec<(String, Vec<TableListener>)> = self
            .subscribers
            .borrow()
            .iter()
            .map(|(name, listeners)| (name.clone(), listeners.clone()))
            .collect();
        for (name, listeners) in subscribers {
            let next = tables
                .get(&name)
                .cloned()
                .unwrap_or_else(|| Rc::clone(&empty));
            let previous = before
                .get(&name)
                .cloned()
                .unwrap_or_else(|| Rc::clone(&empty));
            if !all && same_table(&previous, &next) {
                continue;
            }
            let id = code_version.id;
            enqueue(move || {
                for listener in listeners {
                    listener(&next, id);
                }
            });
        }
    }

    // ─── public API ───

    /// A reference held until `release()`. Resolves once it is ready: live,
    /// with every state member of its variant (unless `state: false`). Fails
    /// with the activation error, `aborted` (`signal`), or
    /// `unavailable/ready_timeout` after `readyTimeout`; the reference is
    /// released then.
    pub fn get(
        self: &Rc<Self>,
        contract: &Rc<Contract>,
        input: Value,
        options: Option<GetOptions>,
        signal: Option<CancelToken>,
    ) -> LocalBoxFuture<'static, ChordResult<Rc<dyn Reference>>> {
        let host = Rc::clone(self);
        let contract = Rc::clone(contract);
        Box::pin(async move {
            let reference =
                host.acquire(&contract, input, options, RefOwner::External, None, false)?;
            let signals: Vec<CancelToken> = signal.into_iter().collect();
            await_ready(&host, &reference, &signals, host.ready_timeout()).await?;
            Ok(reference)
        })
    }

    /// The same reference, synchronously, possibly still `loading`.
    pub fn hold(
        self: &Rc<Self>,
        contract: &Rc<Contract>,
        input: Value,
        options: Option<GetOptions>,
    ) -> ChordResult<Rc<dyn Reference>> {
        self.acquire(contract, input, options, RefOwner::External, None, false)
    }

    /// Force-disposes every object whose principal matches (never the host's
    /// own principal).
    pub fn invalidate_principal(
        self: &Rc<Self>,
        matches: impl Fn(&Value) -> bool + 'static,
    ) -> LocalBoxFuture<'static, ChordResult<()>> {
        let host = Rc::clone(self);
        Box::pin(async move {
            let reason = ChordError::new(ChordErrorCode::Gone, "principal invalidated");
            let matching: Vec<Rc<ObjectImpl>> = host
                .objects
                .borrow()
                .values()
                .filter(|o| !host.is_self(&o.principal) && matches(&o.principal))
                .cloned()
                .collect();
            dispose_holders_first(matching, reason, "invalidatePrincipal: disposal failed").await
        })
    }

    /// Disposes every object, holders before what they reference (a
    /// resource's `close` may still use the objects its object references).
    pub fn close(self: &Rc<Self>) -> LocalBoxFuture<'static, ChordResult<()>> {
        let host = Rc::clone(self);
        Box::pin(async move {
            host.host_objects.borrow_mut().clear();
            let reason =
                ChordError::new(ChordErrorCode::Gone, format!("host {} closed", host.name));
            let objects: Vec<Rc<ObjectImpl>> = host.objects.borrow().values().cloned().collect();
            dispose_holders_first(objects, reason, "host close: disposal failed").await
        })
    }

    /// Whether the objects map holds an object at `address` (tests).
    pub fn has_object(&self, address: &str) -> bool {
        self.objects.borrow().contains_key(address)
    }

    /// How many objects the host holds (tests).
    pub fn object_count(&self) -> usize {
        self.objects.borrow().len()
    }

    /// Matches a principal against a pattern: every field of `pattern` equal.
    pub fn matches_pattern(pattern: &Value, principal: &Value) -> bool {
        let (Value::Object(pattern), Value::Object(principal)) = (pattern, principal) else {
            return false;
        };
        pattern
            .iter()
            .all(|(key, value)| principal.get(key).is_some_and(|p| deep_equal(p, value)))
    }

    #[allow(dead_code)]
    fn self_rc(&self) -> Rc<HostImpl> {
        self.rc()
    }
}

/// Force-disposes `objects` in waves: an object goes once no object of the set
/// that references it is left, so holders are disposed (and their resources
/// closed) while what they reference is still live. In-host references are
/// acyclic. Errors of every disposal are collected.
async fn dispose_holders_first(
    objects: Vec<Rc<ObjectImpl>>,
    reason: ChordError,
    message: &str,
) -> ChordResult<()> {
    let held = |object: &Rc<ObjectImpl>| -> Vec<Rc<ObjectImpl>> {
        let mut result: Vec<Rc<ObjectImpl>> = Vec::new();
        for decls in object.all_decls() {
            for reference in decls.borrow().refs.values() {
                if let Some(target) = reference.object() {
                    if !result.iter().any(|r| Rc::ptr_eq(r, &target)) {
                        result.push(target);
                    }
                }
            }
        }
        result
    };
    let refs: Vec<(Rc<ObjectImpl>, Vec<Rc<ObjectImpl>>)> =
        objects.iter().map(|o| (Rc::clone(o), held(o))).collect();
    let mut remaining: Vec<Rc<ObjectImpl>> = objects;
    let mut errors: Vec<ChordError> = Vec::new();
    while !remaining.is_empty() {
        let held_by_remaining: Vec<Rc<ObjectImpl>> = remaining
            .iter()
            .flat_map(|o| {
                refs.iter()
                    .find(|(candidate, _)| Rc::ptr_eq(candidate, o))
                    .map(|(_, targets)| targets.clone())
                    .unwrap_or_default()
            })
            .collect();
        let (mut wave, rest): (Vec<_>, Vec<_>) = remaining
            .into_iter()
            .partition(|o| !held_by_remaining.iter().any(|h| Rc::ptr_eq(h, o)));
        remaining = rest;
        // A cycle cannot happen in-host; dispose the rest together rather than
        // loop.
        if wave.is_empty() {
            wave = std::mem::take(&mut remaining);
        }
        let disposals: Vec<_> = wave
            .iter()
            .map(|object| object.dispose(true, Some(reason.clone())))
            .collect();
        for outcome in futures::future::join_all(disposals.iter().map(|d| d.wait())).await {
            if let Err(error) = outcome {
                errors.push(error);
            }
        }
    }
    match errors.len() {
        0 => Ok(()),
        1 => Err(errors.remove(0)),
        count => {
            let mut error = ChordError::new(
                ChordErrorCode::Unavailable,
                format!("{message}: {count} errors"),
            );
            error.details = Some(Value::Array(
                errors
                    .iter()
                    .map(|e| Value::String(e.to_string()))
                    .collect(),
            ));
            Err(error)
        }
    }
}

fn same_table(a: &RegistryTable, b: &RegistryTable) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|((ka, va), (kb, vb))| ka == kb && Rc::ptr_eq(va, vb))
}

/// True if `from` references `to`, directly or transitively, through
/// object-owned references on this host.
fn reaches(from: &Rc<ObjectImpl>, to: &Rc<ObjectImpl>) -> bool {
    let mut seen: Vec<Rc<ObjectImpl>> = Vec::new();
    let mut stack = vec![Rc::clone(from)];
    while let Some(object) = stack.pop() {
        if Rc::ptr_eq(&object, to) {
            return true;
        }
        if seen.iter().any(|s| Rc::ptr_eq(s, &object)) {
            continue;
        }
        seen.push(Rc::clone(&object));
        // Remote references have no object here: cycles across hosts are
        // avoided by convention.
        for decls in object.all_decls() {
            for reference in decls.borrow().refs.values() {
                if let Some(target) = reference.object() {
                    stack.push(target);
                }
            }
        }
    }
    false
}
