//! Objects, references and contexts — port of `packages/chord/src/object.ts`.
//!
//! An object is state plus code at an address, created on demand and alive
//! while someone references it. Everyone holds a [`Reference`], never the
//! object. This module has the call context ([`Ctx`]), resources, the
//! reference types, the object's lifecycle (activation, calls, listeners,
//! tasks, disposal) and the factory's `self` ([`SelfDecl`]).
//!
//! Deviations from upstream, all forced by the language:
//!
//! * No `Proxy`: a reference exposes `call(name, args, ctx)`, `state(name)` and
//!   `opaque(name)` instead of properties.
//! * A method takes `(args, ctx)` always; one without arguments gets `Null`.
//! * Promises are futures run on the host's [`Runtime`]; timers go through its
//!   clock.
//! * `self.on` takes an explicit selector id ([`Select`]) because closures
//!   cannot be compared by source text.
//! * An `AggregateError` becomes one `unavailable` error that lists the
//!   failures in its details.

use std::any::Any;
use std::cell::{Cell as StdCell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::rc::{Rc, Weak};

use futures::future::LocalBoxFuture;
use serde_json::Value;

use super::cell::{Cell, DeriveFn, Derived, SourceOptions, WriteGuard};
use super::contract::{
    bind, takes_no_args, Adapter, Contract, MemberDescription, Scope, LOCAL_VARIANT,
};
use super::declare::{
    Dep, ListenSource, ListenTarget, ListenerDecl, ListenerFn, ResourceDeclaration, ResourceValue,
    Select, SelectInput, Subscribable,
};
use super::errors::{invalid, ChordError, ChordErrorCode, ChordResult};
use super::host::HostImpl;
use super::publish::enqueue;
use super::registry::{Registration, Registry};
use super::sched::{race_cancel, CancelToken, Inflight, InflightGuard, Outcome, Remove, Settle};
use super::schema::{assert_valid, clean_value};
use super::service::{
    member_schemas, validate_implementation, Created, Decls, ImplMember, Implementation, InitFn,
    Installed, MigrateFn, Run, Service, TaskFn,
};
use super::types::{
    not_ready, EventListener, GetOptions, Hydration, Readable, RefStatus, Shape, Shared,
    StateEvent, Unsubscribe, ValueListener,
};

// ─── errors ──────────────────────────────────────────────────────────────────

/// Runs every step, then fails with one error, or one `unavailable` error that
/// lists the failures when several failed (upstream's `AggregateError`).
pub async fn run_all(
    steps: Vec<LocalBoxFuture<'static, ChordResult<()>>>,
    message: &str,
) -> ChordResult<()> {
    let mut errors = Vec::new();
    for step in steps {
        if let Err(error) = step.await {
            errors.push(error);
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

// ─── contexts ────────────────────────────────────────────────────────────────

struct CtxInner {
    host: Weak<HostImpl>,
    host_id: usize,
    signal: CancelToken,
    root_id: String,
    code_version: u64,
    principal: Value,
    /// Code holders (tasks): every call they make starts a fresh root.
    holder: bool,
    refs: RefCell<Vec<Rc<dyn Reference>>>,
    release: RefCell<Option<Remove>>,
    /// Aborted when the ctx closes: awaited `get`s give up.
    closing: CancelToken,
    closed: StdCell<bool>,
}

/// The explicit call context of one root (a short Chord call tree). Calls
/// made with it carry its root id and code version; `get` references are
/// released when the call that received it settles.
#[derive(Clone)]
pub struct Ctx(Rc<CtxInner>);

/// What a new context is made of.
pub struct CtxFields {
    /// The context is aborted with the first of these.
    pub signals: Vec<CancelToken>,
    /// Root id.
    pub root_id: String,
    /// Code version.
    pub code_version: u64,
    /// Principal.
    pub principal: Value,
    /// Whether this is a code holder (a task).
    pub holder: bool,
}

impl std::fmt::Debug for Ctx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ctx")
            .field("root_id", &self.0.root_id)
            .field("code_version", &self.0.code_version)
            .finish()
    }
}

impl Ctx {
    pub(crate) fn new(host: &Rc<HostImpl>, fields: CtxFields) -> Self {
        let (signal, release) = CancelToken::linked(&fields.signals);
        Self(Rc::new(CtxInner {
            host: Rc::downgrade(host),
            host_id: host.id(),
            signal,
            root_id: fields.root_id,
            code_version: fields.code_version,
            principal: fields.principal,
            holder: fields.holder,
            refs: RefCell::new(Vec::new()),
            release: RefCell::new(Some(release)),
            closing: CancelToken::new(),
            closed: StdCell::new(false),
        }))
    }

    /// A context that belongs to no host (tests of state cells).
    pub fn detached(root_id: &str, code_version: u64, principal: Value) -> Self {
        Self(Rc::new(CtxInner {
            host: Weak::new(),
            host_id: 0,
            signal: CancelToken::new(),
            root_id: root_id.to_owned(),
            code_version,
            principal,
            holder: false,
            refs: RefCell::new(Vec::new()),
            release: RefCell::new(None),
            closing: CancelToken::new(),
            closed: StdCell::new(false),
        }))
    }

    /// Cancellation of the call tree.
    pub fn signal(&self) -> &CancelToken {
        &self.0.signal
    }

    /// The root's id.
    pub fn root_id(&self) -> &str {
        &self.0.root_id
    }

    /// The code version the root started on.
    pub fn code_version(&self) -> u64 {
        self.0.code_version
    }

    /// Who the root acts as: the caller at ingress, the host's own principal
    /// inside objects.
    pub fn principal(&self) -> &Value {
        &self.0.principal
    }

    /// Whether this is a code holder (a task).
    pub fn holder(&self) -> bool {
        self.0.holder
    }

    /// True after the call or root that received this ctx settled: it may no
    /// longer start work.
    pub fn closed(&self) -> bool {
        self.0.closed.get()
    }

    pub(crate) fn host(&self) -> Option<Rc<HostImpl>> {
        self.0.host.upgrade()
    }

    /// Fails unless this ctx may start work on the host with `host_id` now:
    /// not expired, aborted or foreign.
    pub fn check(&self, host_id: usize) -> ChordResult<()> {
        if self.0.host_id != host_id {
            return Err(invalid("foreign_ctx", "ctx belongs to another host", None));
        }
        if self.0.closed.get() {
            return Err(ChordError::with_reason(
                ChordErrorCode::Aborted,
                "expired",
                "ctx expired: its call already settled",
            ));
        }
        if let Some(reason) = self.0.signal.reason() {
            // A forced retirement aborted the root: its code version is gone,
            // so the next call is `superseded` (retryable).
            if reason.code == ChordErrorCode::Superseded {
                return Err(ChordError::new(ChordErrorCode::Superseded, reason.message));
            }
            return Err(ChordError::new(
                ChordErrorCode::Aborted,
                format!("ctx aborted: {}", reason.message),
            ));
        }
        Ok(())
    }

    /// A reference for this call, released when the call settles. Resolves
    /// once it is ready: live, with every state member of its variant (unless
    /// `state: false`).
    pub fn get(
        &self,
        contract: &Rc<Contract>,
        input: Value,
        options: Option<GetOptions>,
    ) -> LocalBoxFuture<'static, ChordResult<Rc<dyn Reference>>> {
        let ctx = self.clone();
        let contract = Rc::clone(contract);
        Box::pin(async move {
            let host = ctx
                .host()
                .ok_or_else(|| invalid("foreign_ctx", "ctx belongs to no host", None))?;
            ctx.check(host.id())?;
            let mut options = options.unwrap_or_default();
            options
                .principal
                .get_or_insert_with(|| ctx.0.principal.clone());
            let reference =
                host.acquire(&contract, input, Some(options), RefOwner::Call, None, false)?;
            ctx.0.refs.borrow_mut().push(Rc::clone(&reference));
            await_ready(
                &host,
                &reference,
                &[ctx.0.signal.clone(), ctx.0.closing.clone()],
                host.ready_timeout(),
            )
            .await?;
            Ok(reference)
        })
    }

    /// A context for a call into `object`: same root and code version, its
    /// own call-owned references, aborted on forced disposal. Code inside an
    /// object acts as the host principal.
    pub(crate) fn child(&self, object: &ObjectImpl) -> Ctx {
        let host = self.host().expect("a child context needs its host");
        Ctx::new(
            &host,
            CtxFields {
                signals: vec![self.0.signal.clone(), object.call_abort.clone()],
                root_id: self.0.root_id.clone(),
                code_version: self.0.code_version,
                principal: host.principal().clone(),
                holder: false,
            },
        )
    }

    /// Ends the context: expired, its references released.
    pub fn close(&self) {
        self.0.closed.set(true);
        self.0.closing.abort(ChordError::with_reason(
            ChordErrorCode::Aborted,
            "expired",
            "ctx expired: its call already settled",
        ));
        if let Some(release) = self.0.release.borrow_mut().take() {
            release();
        }
        let refs: Vec<_> = self.0.refs.borrow_mut().drain(..).collect();
        for reference in refs {
            reference.release();
        }
    }
}

/// Waits until `reference` is ready, at most `ms` and until a signal aborts;
/// on failure the reference is released (only it: a binding other references
/// share stays) and the error is returned: the activation error, `aborted`,
/// or `unavailable/ready_timeout`.
pub async fn await_ready(
    host: &Rc<HostImpl>,
    reference: &Rc<dyn Reference>,
    signals: &[CancelToken],
    ms: f64,
) -> ChordResult<()> {
    let (linked, release) = CancelToken::linked(signals);
    let address = reference.address();
    let ready = reference.ready();
    let outcome = host
        .runtime()
        .within(ms, race_cancel(ready.wait(), &linked), move || {
            ChordError::with_reason(
                ChordErrorCode::Unavailable,
                "ready_timeout",
                format!("{address} was not ready after {ms} ms"),
            )
        })
        .await;
    release();
    let flat = match outcome {
        Ok(Ok(Ok(()))) => return Ok(()),
        Ok(Ok(Err(error))) => error,
        Ok(Err(error)) | Err(error) => error,
    };
    reference.release();
    Err(flat)
}

// ─── resources ───────────────────────────────────────────────────────────────

/// Lifecycle of a resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceState {
    /// Not open.
    Closed,
    /// Opening.
    Opening,
    /// Open: the value can be read.
    Open,
    /// A close/reopen failed during a reload rollback; the value is gone for
    /// good.
    Unavailable,
}

/// A resource of an object.
pub struct ResourceImpl {
    /// Its name.
    pub key: String,
    /// The declaration of the factory run whose code is current: a kept
    /// resource adopts the new one at commit.
    pub spec: RefCell<ResourceDeclaration>,
    /// What it depends on.
    pub deps: Vec<Dep>,
    state: StdCell<ResourceState>,
    value: RefCell<Option<ResourceValue>>,
}

impl ResourceImpl {
    /// A closed resource.
    pub fn new(key: &str, spec: ResourceDeclaration, deps: Vec<Dep>) -> Rc<Self> {
        Rc::new(Self {
            key: key.to_owned(),
            spec: RefCell::new(spec),
            deps,
            state: StdCell::new(ResourceState::Closed),
            value: RefCell::new(None),
        })
    }

    /// Current state.
    pub fn state(&self) -> ResourceState {
        self.state.get()
    }

    /// Whether this resource is replaced at the gate.
    pub fn exclusive(&self) -> bool {
        self.spec.borrow().exclusive
    }

    /// The opened value; `not_ready` until opened.
    pub fn value(&self) -> ChordResult<ResourceValue> {
        match self.state.get() {
            ResourceState::Unavailable => Err(ChordError::new(
                ChordErrorCode::Unavailable,
                format!("resource {} could not be restored", self.key),
            )),
            ResourceState::Open => Ok(self
                .value
                .borrow()
                .clone()
                .expect("open resource has a value")),
            _ => Err(not_ready(&format!("resource {}", self.key))),
        }
    }

    /// Opens the resource. An open that completes after `signal` aborted
    /// closes the value it produced at once: nobody owns it any more.
    pub async fn open(
        self: &Rc<Self>,
        signal: &CancelToken,
        order: &RefCell<Vec<ResourceHandle>>,
    ) -> ChordResult<()> {
        if self.state.get() != ResourceState::Closed {
            return Ok(());
        }
        self.state.set(ResourceState::Opening);
        let open = Rc::clone(&self.spec.borrow().open);
        let value = match open(signal.clone()).await {
            Ok(value) => value,
            Err(error) => {
                self.state.set(ResourceState::Closed);
                return Err(error);
            }
        };
        if signal.aborted() {
            self.state.set(ResourceState::Closed);
            let close = self.spec.borrow().close.clone();
            if let Some(close) = close {
                let _ = close(value).await;
            }
            return Err(ChordError::new(
                ChordErrorCode::Aborted,
                format!("resource {} opened after abort", self.key),
            ));
        }
        *self.value.borrow_mut() = Some(value);
        self.state.set(ResourceState::Open);
        order.borrow_mut().push(ResourceHandle {
            imp: Rc::clone(self),
            host: Weak::new(),
        });
        Ok(())
    }

    /// Closes the resource.
    pub async fn close(self: &Rc<Self>, order: &RefCell<Vec<ResourceHandle>>) -> ChordResult<()> {
        if self.state.get() != ResourceState::Open {
            return Ok(());
        }
        self.state.set(ResourceState::Closed);
        order.borrow_mut().retain(|r| !Rc::ptr_eq(&r.imp, self));
        let value = self
            .value
            .borrow_mut()
            .take()
            .expect("open resource has a value");
        let close = self.spec.borrow().close.clone();
        match close {
            Some(close) => close(value).await,
            None => Ok(()),
        }
    }

    /// A close/reopen failed during a rollback.
    pub fn mark_unavailable(&self) {
        self.state.set(ResourceState::Unavailable);
        *self.value.borrow_mut() = None;
    }

    /// A reload kept this resource (same version, deps and exclusivity): its
    /// later `close` is the new declaration's.
    pub fn adopt(&self, spec: ResourceDeclaration) {
        *self.spec.borrow_mut() = spec;
    }
}

/// What `self.resource` returns: the resource, except that `value()` fails
/// `not_ready` while any factory runs, even if the resource is open (a
/// reload's prepare rerun must not touch the native resource the old code
/// uses).
#[derive(Clone)]
pub struct ResourceHandle {
    pub(crate) imp: Rc<ResourceImpl>,
    host: Weak<HostImpl>,
}

impl ResourceHandle {
    pub(crate) fn new(imp: Rc<ResourceImpl>, host: &Rc<HostImpl>) -> Self {
        Self {
            imp,
            host: Rc::downgrade(host),
        }
    }

    /// The resource's name.
    pub fn key(&self) -> &str {
        &self.imp.key
    }

    /// The underlying resource.
    pub fn resource(&self) -> &Rc<ResourceImpl> {
        &self.imp
    }

    /// The opened value; fails `not_ready` while any factory runs.
    pub fn value(&self) -> ChordResult<ResourceValue> {
        if self
            .host
            .upgrade()
            .is_some_and(|host| host.in_factory() > 0)
        {
            return Err(not_ready(&format!(
                "resource {} (inside a factory)",
                self.imp.key
            )));
        }
        self.imp.value()
    }
}

// ─── references ──────────────────────────────────────────────────────────────

/// Who a reference belongs to. `Connection`: a peer host over a link;
/// `Client`: a browser (not a reload participant).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefOwner {
    /// Held by an object's `self.get`.
    Object,
    /// Held by a call's `ctx.get`.
    Call,
    /// Held by the host for a `lifetime: "host"` object.
    Host,
    /// Held by application code through `host.get`.
    External,
    /// Held for a peer host over a link.
    Connection,
    /// Held for a browser client.
    Client,
}

/// Listener of status changes.
pub type StatusListener = Rc<dyn Fn(RefStatus, Option<&ChordError>)>;

/// Observer of a reference's shape.
pub type ShapeListener = Rc<dyn Fn(&Shape)>;

/// Queues a status notification (after the change that caused it is complete,
/// like every publication).
pub fn notify_status(
    listeners: &[(u64, StatusListener)],
    status: RefStatus,
    error: Option<ChordError>,
    report: Rc<dyn Fn(ChordError)>,
) {
    if listeners.is_empty() {
        return;
    }
    let current: Vec<StatusListener> = listeners.iter().map(|(_, l)| Rc::clone(l)).collect();
    enqueue(move || {
        for listener in current {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                listener(status, error.as_ref())
            }))
            .is_err()
            {
                report(ChordError::new(
                    ChordErrorCode::Unavailable,
                    "a status listener panicked",
                ));
            }
        }
    });
}

/// A claim on an object, local or remote.
pub trait Reference {
    /// The object's address.
    fn address(&self) -> String;
    /// The consumer contract this reference was bound with.
    fn contract(&self) -> Rc<Contract>;
    /// Lifecycle status.
    fn status(&self) -> RefStatus;
    /// Settles when the reference is live (with its state) or fails.
    fn ready(&self) -> Outcome;
    /// Why the reference is gone, if it is.
    fn error(&self) -> Option<ChordError>;
    /// Active variant.
    fn variant(&self) -> Option<String>;
    /// What the reference knows about its provider.
    fn shape(&self) -> Option<Shape>;
    /// Called when the shape changes.
    fn on_shape(&self, listener: Rc<dyn Fn(&Shape)>) -> Remove;
    /// Called after every status change.
    fn on_status(&self, listener: StatusListener) -> Remove;
    /// Releases the reference.
    fn release(&self);
    /// The local object behind it (none for a remote reference).
    fn object(&self) -> Option<Rc<ObjectImpl>>;
    /// Calls method `name`. Without `ctx`, or with a code holder's ctx, the
    /// call starts a root of its own.
    fn call(
        &self,
        name: &str,
        args: Value,
        ctx: Option<&Ctx>,
    ) -> LocalBoxFuture<'static, ChordResult<Value>>;
    /// The state member `name`.
    fn state(&self, name: &str) -> ChordResult<Rc<dyn Readable>>;
    /// The opaque (or exposed) member `name`, `None` before the object is
    /// live or when the member does not exist.
    fn opaque(&self, name: &str) -> ChordResult<Option<Rc<dyn Any>>>;
}

/// The variant an implementation is in.
pub fn variant_of(implementation: &Implementation) -> Option<String> {
    implementation.variant.clone()
}

struct Listeners<T> {
    items: RefCell<Vec<(u64, T)>>,
    next: StdCell<u64>,
}

impl<T: Clone> Listeners<T> {
    fn new() -> Self {
        Self {
            items: RefCell::new(Vec::new()),
            next: StdCell::new(0),
        }
    }
    fn add(&self, item: T) -> u64 {
        self.next.set(self.next.get() + 1);
        self.items.borrow_mut().push((self.next.get(), item));
        self.next.get()
    }
    fn remove(&self, id: u64) {
        self.items.borrow_mut().retain(|(i, _)| *i != id);
    }
    fn contains(&self, id: u64) -> bool {
        self.items.borrow().iter().any(|(i, _)| *i == id)
    }
    fn snapshot(&self) -> Vec<(u64, T)> {
        self.items.borrow().clone()
    }
    fn is_empty(&self) -> bool {
        self.items.borrow().is_empty()
    }
    fn clear(&self) {
        self.items.borrow_mut().clear();
    }
}

/// A reference's state member: a stable readable that follows whatever source
/// the current implementation exposes under that name. Reading fails
/// `not_ready` until the reference is live, `not_in_variant` while the variant
/// lacks the member. A listener added before the member is readable gets its
/// snapshot then. Rebinding (reload, variant) delivers a reset. Upstream is
/// subscribed only while someone listens.
pub struct MemberReadable {
    weak: Weak<MemberReadable>,
    reference: Weak<RefImpl>,
    name: String,
    values: Listeners<ValueListener>,
    events: Listeners<EventListener>,
    /// Event listeners that have not had their snapshot yet (added while the
    /// member was not readable).
    unseen: RefCell<HashSet<u64>>,
    source: RefCell<Option<Rc<dyn Readable>>>,
    upstream: RefCell<Option<Unsubscribe>>,
    /// The value listeners last saw; a first upstream snapshot equal to it is
    /// not re-announced.
    seen: RefCell<Option<Shared>>,
}

impl MemberReadable {
    fn new(reference: &Rc<RefImpl>, name: &str) -> Rc<Self> {
        Rc::new_cyclic(|weak| Self {
            weak: weak.clone(),
            reference: Rc::downgrade(reference),
            name: name.to_owned(),
            values: Listeners::new(),
            events: Listeners::new(),
            unseen: RefCell::new(HashSet::new()),
            source: RefCell::new(None),
            upstream: RefCell::new(None),
            seen: RefCell::new(None),
        })
    }

    fn reference(&self) -> Rc<RefImpl> {
        self.reference
            .upgrade()
            .expect("the reference outlives its members")
    }

    fn current(&self) -> Option<Rc<dyn Readable>> {
        let reference = self.reference();
        let view = reference.current_view()?;
        if !reference.in_variant(&view, &self.name) {
            return None;
        }
        match view.members.get(&self.name) {
            Some(ImplMember::State(source)) => Some(Rc::clone(source)),
            _ => None,
        }
    }

    /// The current source if its value can be read now (live, in the variant,
    /// hydrated).
    fn readable(&self) -> Option<Rc<dyn Readable>> {
        let source = self.current()?;
        match source.hydration() {
            Some(hydration) if !hydration.hydrated() => None,
            _ => Some(source),
        }
    }

    fn safe(&self, f: impl FnOnce()) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
            if let Some(host) = self.reference().object.host() {
                host.report(ChordError::new(
                    ChordErrorCode::Unavailable,
                    "a state listener panicked",
                ));
            }
        }
    }

    /// (Re)subscribes upstream to the current source; a changed source is
    /// announced as a reset.
    pub(crate) fn bind(&self) {
        let wanted = if self.values.is_empty() && self.events.is_empty() {
            None
        } else {
            self.current()
        };
        let same = match (&wanted, &*self.source.borrow()) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        };
        if same {
            return;
        }
        if let Some(stop) = self.upstream.borrow_mut().take() {
            stop();
        }
        *self.source.borrow_mut() = wanted.clone();
        let Some(source) = wanted else { return };
        let this = self.weak.clone();
        let first = Rc::new(StdCell::new(true));
        let stop = source.events(Rc::new(move |event: &StateEvent| {
            let Some(this) = this.upgrade() else { return };
            let is_first = first.replace(false);
            let value = Rc::clone(event.value());
            if is_first
                && this.unseen.borrow().is_empty()
                && this
                    .seen
                    .borrow()
                    .as_ref()
                    .is_some_and(|seen| Rc::ptr_eq(seen, &value))
            {
                return;
            }
            *this.seen.borrow_mut() = Some(Rc::clone(&value));
            let translated = if is_first {
                StateEvent::Reset {
                    value: Rc::clone(&value),
                }
            } else {
                event.clone()
            };
            let events = this.events.snapshot();
            let values = this.values.snapshot();
            let unseen: HashSet<u64> = this.unseen.borrow_mut().drain().collect();
            // Queued: a rebind during a commit must not run observers before
            // the commit completes.
            let target = Rc::clone(&this);
            enqueue(move || {
                for (id, listener) in events {
                    if !target.events.contains(id) {
                        continue;
                    }
                    let delivered = if unseen.contains(&id) {
                        StateEvent::Snap {
                            value: Rc::clone(&value),
                        }
                    } else {
                        translated.clone()
                    };
                    target.safe(|| listener(&delivered));
                }
                for (id, listener) in values {
                    if target.values.contains(id) {
                        target.safe(|| listener(&value));
                    }
                }
            });
        }));
        *self.upstream.borrow_mut() = Some(stop);
    }

    /// Drops every listener and the upstream subscription.
    pub(crate) fn stop(&self) {
        self.values.clear();
        self.events.clear();
        self.unseen.borrow_mut().clear();
        self.bind();
    }
}

struct MemberHydration {
    member: Weak<MemberReadable>,
}

impl Hydration for MemberHydration {
    fn hydrated(&self) -> bool {
        false
    }

    fn when_hydrated(&self, done: Box<dyn FnOnce(ChordResult<()>)>) {
        let Some(member) = self.member.upgrade() else {
            done(Ok(()));
            return;
        };
        let reference = member.reference();
        let ready = reference.ready();
        let again = Rc::clone(&member);
        ready.on_settled(move |outcome| match outcome {
            Err(error) => done(Err(error.clone())),
            Ok(()) => match again.current().and_then(|source| source.hydration()) {
                Some(hydration) => hydration.when_hydrated(done),
                None => done(Ok(())),
            },
        });
    }
}

impl Readable for MemberReadable {
    fn value(&self) -> ChordResult<Shared> {
        let reference = self.reference();
        match reference.status() {
            RefStatus::Released | RefStatus::Gone => return Err(reference.terminal_error()),
            RefStatus::Live => {}
            _ => return Err(not_ready(&format!("{}.{}", reference.address, self.name))),
        }
        let view = reference
            .current_view()
            .ok_or_else(|| not_ready(&format!("{}.{}", reference.address, self.name)))?;
        match self.current() {
            Some(source) => source.value(),
            None => Err(ChordError::new(
                ChordErrorCode::NotInVariant,
                format!(
                    "{}: {} is not a state member of variant {}",
                    reference.address,
                    self.name,
                    view.variant.as_deref().unwrap_or("(local)")
                ),
            )),
        }
    }

    fn subscribe(&self, listener: ValueListener) -> Unsubscribe {
        let id = self.values.add(Rc::clone(&listener));
        if let Some(source) = self.readable() {
            if let Ok(value) = source.value() {
                *self.seen.borrow_mut() = Some(Rc::clone(&value));
                self.safe(|| listener(&value));
            }
        }
        self.bind();
        let this = self.weak.clone();
        Box::new(move || {
            if let Some(this) = this.upgrade() {
                this.values.remove(id);
                this.bind();
            }
        })
    }

    fn events(&self, listener: EventListener) -> Unsubscribe {
        let id = self.events.add(Rc::clone(&listener));
        match self.readable().and_then(|source| source.value().ok()) {
            Some(value) => {
                *self.seen.borrow_mut() = Some(Rc::clone(&value));
                let snap = StateEvent::Snap { value };
                self.safe(|| listener(&snap));
            }
            None => {
                self.unseen.borrow_mut().insert(id);
            }
        }
        self.bind();
        let this = self.weak.clone();
        Box::new(move || {
            if let Some(this) = this.upgrade() {
                this.unseen.borrow_mut().remove(&id);
                this.events.remove(id);
                this.bind();
            }
        })
    }

    /// Not hydrated while the reference is not live, or while its source (a
    /// forwarded remote member) is not.
    fn hydration(&self) -> Option<Rc<dyn Hydration>> {
        let reference = self.reference();
        if reference.status() == RefStatus::Live {
            return self.current().and_then(|source| source.hydration());
        }
        Some(Rc::new(MemberHydration {
            member: self.weak.clone(),
        }))
    }
}

/// One reference on a local object.
pub struct RefImpl {
    weak: Weak<RefImpl>,
    /// The object.
    pub object: Rc<ObjectImpl>,
    contract: Rc<Contract>,
    /// Who holds it.
    pub owner: RefOwner,
    /// The object's address.
    pub address: String,
    ready: Outcome,
    status: StdCell<RefStatus>,
    error: RefCell<Option<ChordError>>,
    shape_listeners: Listeners<ShapeListener>,
    status_listeners: Listeners<StatusListener>,
    readables: RefCell<BTreeMap<String, Rc<MemberReadable>>>,
    /// Weak: a retired code version's service (and the factory code it holds)
    /// must not be kept alive by its consumers.
    bindings: RefCell<Vec<(Weak<Service>, Option<Adapter>)>>,
    views: RefCell<Vec<(Weak<Implementation>, Rc<Implementation>)>>,
}

impl RefImpl {
    pub(crate) fn new(
        object: &Rc<ObjectImpl>,
        contract: &Rc<Contract>,
        owner: RefOwner,
    ) -> Rc<Self> {
        let ready: Outcome = Settle::new();
        let reference = Rc::new_cyclic(|weak| Self {
            weak: weak.clone(),
            object: Rc::clone(object),
            contract: Rc::clone(contract),
            owner,
            address: object.address.clone(),
            ready: ready.clone(),
            status: StdCell::new(if object.status() == ObjectStatus::Live {
                RefStatus::Live
            } else {
                RefStatus::Loading
            }),
            error: RefCell::new(None),
            shape_listeners: Listeners::new(),
            status_listeners: Listeners::new(),
            readables: RefCell::new(BTreeMap::new()),
            bindings: RefCell::new(Vec::new()),
            views: RefCell::new(Vec::new()),
        });
        // Mirrors `object.ready.then(...)`: a gone or released reference fails.
        let target = Rc::downgrade(&reference);
        object.ready().on_settled(move |outcome| {
            let Some(reference) = target.upgrade() else {
                return;
            };
            let result = match outcome {
                Err(error) => Err(error.clone()),
                Ok(()) => match reference.status.get() {
                    RefStatus::Gone => Err(reference
                        .error
                        .borrow()
                        .clone()
                        .unwrap_or_else(|| ChordError::new(ChordErrorCode::Gone, "gone"))),
                    RefStatus::Released => Err(ChordError::new(
                        ChordErrorCode::Released,
                        format!("reference {} released", reference.address),
                    )),
                    _ => Ok(()),
                },
            };
            reference.ready.set(result);
        });
        reference
    }

    fn rc(&self) -> Rc<RefImpl> {
        self.weak
            .upgrade()
            .expect("a reference is alive while it is used")
    }

    fn host(&self) -> Rc<HostImpl> {
        self.object
            .host()
            .expect("the host outlives its references")
    }

    fn report(&self, error: ChordError) {
        if let Some(host) = self.object.host() {
            host.report(error);
        }
    }

    /// Internal: called when the object is live.
    pub(crate) fn live(&self) {
        if self.status.get() != RefStatus::Loading {
            return;
        }
        self.status.set(RefStatus::Live);
        self.status_changed();
        self.shape_changed();
    }

    /// Internal: the reference ended.
    pub(crate) fn gone(&self, error: ChordError) {
        if matches!(self.status.get(), RefStatus::Released | RefStatus::Gone) {
            return;
        }
        self.status.set(RefStatus::Gone);
        *self.error.borrow_mut() = Some(error.clone());
        self.stop_readables();
        self.status_changed();
    }

    fn status_changed(&self) {
        let host = self.object.host.clone();
        notify_status(
            &self.status_listeners.snapshot(),
            self.status.get(),
            self.error.borrow().clone(),
            Rc::new(move |error| {
                if let Some(host) = host.upgrade() {
                    host.report(error);
                }
            }),
        );
    }

    /// Internal: the implementation changed under this reference.
    pub(crate) fn shape_changed(&self) {
        let readables: Vec<_> = self.readables.borrow().values().cloned().collect();
        for readable in readables {
            readable.bind();
        }
        let Some(shape) = self.shape() else { return };
        let listeners = self.shape_listeners.snapshot();
        let host = self.object.host.clone();
        enqueue(move || {
            for (_, listener) in listeners {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(&shape)))
                    .is_err()
                {
                    if let Some(host) = host.upgrade() {
                        host.report(ChordError::new(
                            ChordErrorCode::Unavailable,
                            "a shape listener panicked",
                        ));
                    }
                }
            }
        });
    }

    pub(crate) fn terminal_error(&self) -> ChordError {
        if self.status.get() == RefStatus::Gone {
            self.error
                .borrow()
                .clone()
                .unwrap_or_else(|| ChordError::new(ChordErrorCode::Gone, "gone"))
        } else {
            ChordError::new(
                ChordErrorCode::Released,
                format!("reference {} released", self.address),
            )
        }
    }

    fn stop_readables(&self) {
        let readables: Vec<_> = self.readables.borrow().values().cloned().collect();
        for readable in readables {
            readable.stop();
        }
    }

    /// The implementation as this consumer sees it (through an accepts adapter
    /// when bound to another version).
    pub(crate) fn view_of(&self, installed: &Installed) -> ChordResult<Rc<Implementation>> {
        let adapter = {
            let mut bindings = self.bindings.borrow_mut();
            bindings.retain(|(service, _)| service.upgrade().is_some());
            match bindings
                .iter()
                .find(|(service, _)| std::ptr::eq(service.as_ptr(), Rc::as_ptr(&installed.service)))
            {
                Some((_, adapter)) => adapter.clone(),
                None => {
                    let adapter = bind(
                        &installed.service.contract,
                        installed.service.options.accepts.as_ref(),
                        &self.contract,
                    )?;
                    bindings.push((Rc::downgrade(&installed.service), adapter.clone()));
                    adapter
                }
            }
        };
        let Some(adapter) = adapter else {
            return Ok(Rc::clone(&installed.implementation));
        };
        let mut views = self.views.borrow_mut();
        views.retain(|(key, _)| key.upgrade().is_some());
        if let Some((_, view)) = views
            .iter()
            .find(|(key, _)| std::ptr::eq(key.as_ptr(), Rc::as_ptr(&installed.implementation)))
        {
            return Ok(Rc::clone(view));
        }
        let view = Rc::new(adapter(&installed.implementation));
        views.push((Rc::downgrade(&installed.implementation), Rc::clone(&view)));
        Ok(view)
    }

    pub(crate) fn current_view(&self) -> Option<Rc<Implementation>> {
        if self.status.get() != RefStatus::Live {
            return None;
        }
        let installed = self.object.current_installed()?;
        self.safe_view(&installed)
    }

    /// The view, or `None` when this consumer no longer binds (reported; calls
    /// fail with the bind error).
    fn safe_view(&self, installed: &Installed) -> Option<Rc<Implementation>> {
        match self.view_of(installed) {
            Ok(view) => Some(view),
            Err(error) => {
                self.report(error);
                None
            }
        }
    }

    pub(crate) fn describe(
        &self,
        variant: Option<&str>,
        member: &str,
    ) -> Option<MemberDescription> {
        let variants = &self.contract.description.variants;
        match variant {
            Some(variant) => variants.get(variant)?.get(member).cloned(),
            None => variants
                .values()
                .find_map(|members| members.get(member).cloned()),
        }
    }

    /// Remote consumers see only the members their contract lists for the
    /// current variant.
    pub(crate) fn in_variant(&self, view: &Implementation, name: &str) -> bool {
        self.contract.scope != Scope::Remote
            || self.describe(view.variant.as_deref(), name).is_some()
    }
}

impl Reference for RefImpl {
    fn address(&self) -> String {
        self.address.clone()
    }

    fn contract(&self) -> Rc<Contract> {
        Rc::clone(&self.contract)
    }

    fn status(&self) -> RefStatus {
        self.status.get()
    }

    fn ready(&self) -> Outcome {
        self.ready.clone()
    }

    fn error(&self) -> Option<ChordError> {
        self.error.borrow().clone()
    }

    fn variant(&self) -> Option<String> {
        self.current_view().and_then(|view| view.variant.clone())
    }

    fn shape(&self) -> Option<Shape> {
        if self.status.get() != RefStatus::Live {
            return None;
        }
        let installed = self.object.current_installed()?;
        let view = self.safe_view(&installed)?;
        Some(Shape {
            variant: view.variant.clone(),
            members: view.members.keys().cloned().collect(),
            contract: installed.service.contract.fingerprint.clone(),
        })
    }

    fn on_shape(&self, listener: Rc<dyn Fn(&Shape)>) -> Remove {
        let id = self.shape_listeners.add(listener);
        let weak = self.weak.clone();
        Box::new(move || {
            if let Some(this) = weak.upgrade() {
                this.shape_listeners.remove(id);
            }
        })
    }

    fn on_status(&self, listener: StatusListener) -> Remove {
        let id = self.status_listeners.add(listener);
        let weak = self.weak.clone();
        Box::new(move || {
            if let Some(this) = weak.upgrade() {
                this.status_listeners.remove(id);
            }
        })
    }

    fn release(&self) {
        if matches!(self.status.get(), RefStatus::Released | RefStatus::Gone) {
            return;
        }
        self.status.set(RefStatus::Released);
        self.stop_readables();
        self.status_changed();
        self.object.release_ref(&self.rc());
    }

    fn object(&self) -> Option<Rc<ObjectImpl>> {
        Some(Rc::clone(&self.object))
    }

    fn call(
        &self,
        name: &str,
        args: Value,
        ctx: Option<&Ctx>,
    ) -> LocalBoxFuture<'static, ChordResult<Value>> {
        let this = self.rc();
        let name = name.to_owned();
        let ctx = ctx.cloned();
        Box::pin(async move {
            let host = this.host();
            if host.in_factory() > 0 {
                return Err(ChordError::new(
                    ChordErrorCode::NotReady,
                    format!("{}.{} called inside a factory", this.address, name),
                ));
            }
            let args = if takes_no_args(&this.contract, &name) {
                Value::Null
            } else {
                args
            };
            match ctx {
                Some(ctx) if !ctx.holder() => this.object.call(&this, &name, args, &ctx).await,
                ctx => {
                    // A code holder (task) starts a fresh root per call,
                    // cancelled with the holder.
                    if let Some(ctx) = &ctx {
                        ctx.check(host.id())?;
                    }
                    let signal = ctx.as_ref().map(|c| c.signal().clone());
                    let object = Rc::clone(&this.object);
                    let reference = Rc::clone(&this);
                    host.root(
                        move |root| {
                            Box::pin(
                                async move { object.call(&reference, &name, args, &root).await },
                            )
                        },
                        super::host::RootOptions {
                            signal,
                            ..Default::default()
                        },
                    )
                    .await
                }
            }
        })
    }

    fn state(&self, name: &str) -> ChordResult<Rc<dyn Readable>> {
        let declared = self.describe(None, name);
        let view = self.current_view();
        let value = view.as_ref().and_then(|v| v.members.get(name));
        let is_state = matches!(declared, Some(MemberDescription::State { .. }))
            || (declared.is_none() && matches!(value, Some(ImplMember::State(_))));
        if !is_state {
            return Err(ChordError::new(
                ChordErrorCode::NotInVariant,
                format!("{}: {name} is not a state member", self.address),
            ));
        }
        let mut readables = self.readables.borrow_mut();
        if let Some(readable) = readables.get(name) {
            return Ok(Rc::clone(readable) as Rc<dyn Readable>);
        }
        let readable = MemberReadable::new(&self.rc(), name);
        readables.insert(name.to_owned(), Rc::clone(&readable));
        Ok(readable as Rc<dyn Readable>)
    }

    fn opaque(&self, name: &str) -> ChordResult<Option<Rc<dyn Any>>> {
        let Some(view) = self.current_view() else {
            return Ok(None);
        };
        if !self.in_variant(&view, name) {
            return Ok(None);
        }
        match view.members.get(name) {
            Some(ImplMember::Opaque(value)) => Ok(Some(Rc::clone(value))),
            Some(ImplMember::Exposed(resource)) => resource.value().map(Some),
            _ => Ok(None),
        }
    }
}

// ─── objects ─────────────────────────────────────────────────────────────────

/// Lifecycle of an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectStatus {
    /// Running the factory, opening resources, waiting for references.
    Activating,
    /// Serving calls.
    Live,
    /// Activation failed.
    Failed,
    /// Being disposed.
    Disposing,
    /// Gone.
    Disposed,
}

/// A reload's gate on one object: only grandfathered roots may still enter.
pub struct Gate {
    /// Roots that touched the object before the gate closed.
    pub grandfathered: HashSet<String>,
    /// Listener events held until the gate opens.
    pub queue: Vec<(String, Value)>,
    /// Called when the last grandfathered root ended.
    pub drained: Rc<dyn Fn()>,
}

struct Subscription {
    /// What the listener was declared on: the resource (not its facade), or
    /// the source itself.
    origin: usize,
    select_id: Option<String>,
    unsubscribe: Option<Remove>,
}

struct RunningTask {
    token: CancelToken,
    done: Settle<()>,
}

/// What names an object.
pub struct ObjectIdentity {
    /// Address.
    pub address: String,
    /// Type name.
    pub type_name: String,
    /// Normalized input.
    pub input: Value,
    /// The principal it is created for.
    pub principal: Value,
    /// The one object of a `lifetime: "host"` type.
    pub host_lifetime: bool,
}

/// Listener subscriptions made ahead of a commit: `activate` switches over,
/// `discard` drops them.
pub struct StagedListeners {
    /// Switches to the staged subscriptions.
    pub activate: Box<dyn FnOnce()>,
    /// Drops the staged subscriptions.
    pub discard: Box<dyn FnOnce()>,
}

/// One object: state plus code at an address.
pub struct ObjectImpl {
    pub(crate) host: Weak<HostImpl>,
    /// Address.
    pub address: String,
    /// Type name.
    pub type_name: String,
    /// Normalized input.
    pub input: Value,
    /// The principal it was created for.
    pub principal: Value,
    /// The one object of a `lifetime: "host"` type: only such objects may
    /// register.
    pub host_lifetime: bool,
    status: StdCell<ObjectStatus>,
    ready: RefCell<Outcome>,
    service: RefCell<Option<Rc<Service>>>,
    /// Calls carrying an older code version are rejected `upgrade_conflict`
    /// (state bump or exclusive resource replaced).
    pub min_code_version: StdCell<u64>,
    decls: RefCell<Rc<RefCell<Decls>>>,
    /// Declarations of a factory run that has not been installed yet
    /// (activation or reload candidate).
    pub pending: RefCell<Vec<Rc<RefCell<Decls>>>>,
    /// Implementations by code version.
    pub implementations: RefCell<BTreeMap<u64, Installed>>,
    refs: RefCell<Vec<Rc<RefImpl>>>,
    /// Roots that touched this object, with their code versions.
    pub leases: RefCell<HashMap<String, u64>>,
    /// Open resources in open order.
    pub open_order: RefCell<Vec<ResourceHandle>>,
    /// Aborted on forced disposal.
    pub call_abort: CancelToken,
    activation_abort: CancelToken,
    /// A reload's gate.
    pub gate: RefCell<Option<Gate>>,
    /// Served only by a running reload's pending code version: listeners,
    /// tasks and registrations start at its commit.
    pub deferred_runtime: StdCell<bool>,
    subscriptions: RefCell<Vec<(String, Subscription)>>,
    invocations: Inflight,
    tasks: RefCell<Vec<(String, RunningTask)>>,
    /// Aborted task runs that have not finished yet.
    stopped: RefCell<Vec<Settle<()>>>,
    /// Bumped by every start and stop of the tasks: a delayed start that is no
    /// longer the latest is dropped.
    task_runs: StdCell<u64>,
    linger_active: StdCell<bool>,
    linger_gen: StdCell<u64>,
    disposal: RefCell<Option<Settle<ChordResult<()>>>>,
}

/// Holds an object alive while an invocation runs; ends it, and checks for
/// idleness, when dropped.
struct InvocationGuard {
    object: Weak<ObjectImpl>,
    guard: Option<InflightGuard>,
}

impl Drop for InvocationGuard {
    fn drop(&mut self) {
        self.guard.take();
        if let Some(object) = self.object.upgrade() {
            if object.invocations.is_empty() {
                object.maybe_idle();
            }
        }
    }
}

fn hydration_future(
    hydration: Rc<dyn Hydration>,
) -> impl Future<Output = ChordResult<()>> + 'static {
    let settled: Outcome = Settle::new();
    let target = settled.clone();
    hydration.when_hydrated(Box::new(move |result| {
        target.set(result);
    }));
    settled.wait()
}

impl ObjectImpl {
    pub(crate) fn new(host: &Rc<HostImpl>, identity: ObjectIdentity) -> Rc<Self> {
        Rc::new(Self {
            host: Rc::downgrade(host),
            address: identity.address,
            type_name: identity.type_name,
            input: identity.input,
            principal: identity.principal,
            host_lifetime: identity.host_lifetime,
            status: StdCell::new(ObjectStatus::Activating),
            ready: RefCell::new(Settle::new()),
            service: RefCell::new(None),
            min_code_version: StdCell::new(0),
            decls: RefCell::new(Rc::new(RefCell::new(Decls::default()))),
            pending: RefCell::new(Vec::new()),
            implementations: RefCell::new(BTreeMap::new()),
            refs: RefCell::new(Vec::new()),
            leases: RefCell::new(HashMap::new()),
            open_order: RefCell::new(Vec::new()),
            call_abort: CancelToken::new(),
            activation_abort: CancelToken::new(),
            gate: RefCell::new(None),
            deferred_runtime: StdCell::new(false),
            subscriptions: RefCell::new(Vec::new()),
            invocations: Inflight::new(),
            tasks: RefCell::new(Vec::new()),
            stopped: RefCell::new(Vec::new()),
            task_runs: StdCell::new(0),
            linger_active: StdCell::new(false),
            linger_gen: StdCell::new(0),
            disposal: RefCell::new(None),
        })
    }

    /// The host, while it lives.
    pub fn host(&self) -> Option<Rc<HostImpl>> {
        self.host.upgrade()
    }

    fn h(&self) -> Rc<HostImpl> {
        self.host().expect("the host outlives its objects")
    }

    /// Lifecycle status.
    pub fn status(&self) -> ObjectStatus {
        self.status.get()
    }

    /// Settles when activation finished.
    pub fn ready(&self) -> Outcome {
        self.ready.borrow().clone()
    }

    /// The service this object is served by.
    pub fn service(&self) -> Option<Rc<Service>> {
        self.service.borrow().clone()
    }

    /// The current declarations.
    pub fn decls(&self) -> Rc<RefCell<Decls>> {
        Rc::clone(&self.decls.borrow())
    }

    /// Replaces the current declarations (reload commit).
    pub fn set_decls(&self, decls: Rc<RefCell<Decls>>) {
        *self.decls.borrow_mut() = decls;
    }

    /// Whether any reference is held.
    pub fn has_refs(&self) -> bool {
        !self.refs.borrow().is_empty()
    }

    /// Starts activation, after `after` (a previous object at this address
    /// still being disposed).
    pub(crate) fn start(self: &Rc<Self>, after: Option<Outcome>) {
        let ready: Outcome = Settle::new();
        *self.ready.borrow_mut() = ready.clone();
        let this = Rc::clone(self);
        let host = self.h();
        host.runtime().spawn(async move {
            match this.activate(after).await {
                Ok(()) => {
                    let refs: Vec<_> = this.refs.borrow().clone();
                    for reference in refs {
                        reference.live();
                    }
                    this.maybe_idle();
                    ready.set(Ok(()));
                }
                Err(error) => {
                    if this.status.get() == ObjectStatus::Activating {
                        this.status.set(ObjectStatus::Failed);
                    }
                    if let Some(host) = this.host() {
                        host.forget(&this);
                    }
                    let refs: Vec<_> = this.refs.borrow().clone();
                    for reference in refs {
                        reference.gone(error.clone());
                    }
                    ready.set(Err(error));
                }
            }
        });
    }

    /// Activation as one transaction: factory, opens, then a synchronous
    /// finalization (registry check and publication, implementations,
    /// runtime). Every failure, including one during finalization or a
    /// release while listeners start, unwinds everything this activation did.
    async fn activate(self: &Rc<Self>, after: Option<Outcome>) -> ChordResult<()> {
        if let Some(after) = after {
            let _ = after.wait().await;
        }
        let signal = self.activation_abort.clone();
        let abandoned = || {
            ChordError::new(
                ChordErrorCode::Aborted,
                format!("{} abandoned", self.address),
            )
        };
        if signal.aborted() {
            return Err(abandoned());
        }
        let host = self.h();
        let Some(service) = host.service(&self.type_name) else {
            return Err(ChordError::with_reason(
                ChordErrorCode::Unavailable,
                "unknown_type",
                format!("{} is not served", self.type_name),
            ));
        };
        *self.service.borrow_mut() = Some(Rc::clone(&service));
        let run = self.run(&service, None)?;
        let result = self.activate_run(&run, &service, &signal).await;
        if let Err(error) = &result {
            // Invocations started during finalization (listener roots) end
            // before their resources close.
            self.call_abort.abort(error.clone());
            self.stop_listeners();
            self.stop_tasks();
            let registered =
                !self.decls().borrow().registrations.is_empty() && !self.deferred_runtime.get();
            self.implementations.borrow_mut().clear();
            self.set_decls(Rc::new(RefCell::new(Decls::default())));
            if registered {
                host.registries_changed(None);
            }
            self.invocations.idle().await;
            let stopped: Vec<_> = self.stopped.borrow().clone();
            for done in stopped {
                done.wait().await;
            }
            if let Err(cleanup) = self.unwind(&run).await {
                host.report(cleanup);
            }
        }
        self.pending
            .borrow_mut()
            .retain(|decls| !Rc::ptr_eq(decls, &run.decls));
        result
    }

    async fn activate_run(
        self: &Rc<Self>,
        run: &Run,
        service: &Rc<Service>,
        signal: &CancelToken,
    ) -> ChordResult<()> {
        let host = self.h();
        let abandoned = || {
            ChordError::new(
                ChordErrorCode::Aborted,
                format!("{} abandoned", self.address),
            )
        };
        self.open(&run.created.resources, &run.created.refs, signal)
            .await?;
        if signal.aborted() {
            return Err(abandoned());
        }
        self.wait_hydrated(run).await?;
        if signal.aborted() {
            return Err(abandoned());
        }
        self.init_cells(run, signal).await?;
        if signal.aborted() {
            return Err(abandoned());
        }
        host.check_registrations(self, &run.decls.borrow())?;
        self.set_decls(Rc::clone(&run.decls));
        for (retained, services) in host.retained_code_versions() {
            let same = services
                .get(&self.type_name)
                .is_some_and(|candidate| Rc::ptr_eq(candidate, service));
            if same {
                self.implementations.borrow_mut().insert(
                    retained,
                    Installed {
                        code_version: retained,
                        service: Rc::clone(service),
                        implementation: Rc::clone(&run.implementation),
                        decls: Rc::clone(&run.decls),
                    },
                );
            }
        }
        let pending = host.pending_code_version();
        let has = |version: u64| self.implementations.borrow().contains_key(&version);
        if !has(host.current_code_version()) && pending.is_none_or(|p| !has(p)) {
            return Err(ChordError::new(
                ChordErrorCode::Superseded,
                format!("{}: code changed during activation", self.address),
            ));
        }
        for derived in &run.created.derives {
            derived.attach(None)?;
        }
        self.refresh_schemas();
        // Served only by a running reload's pending code version: new code
        // must not run (listeners, tasks, registrations) before that reload
        // commits.
        self.deferred_runtime.set(!has(host.current_code_version()));
        if !self.deferred_runtime.get() {
            if !run.decls.borrow().registrations.is_empty() {
                host.registries_changed(Some(self));
            }
            self.start_runtime()?;
        }
        // A listener starting up may have released the last reference
        // synchronously: no resurrection.
        if signal.aborted() {
            return Err(abandoned());
        }
        self.status.set(ObjectStatus::Live);
        Ok(())
    }

    /// Runs the factory synchronously. With `previous`, runs in recording mode
    /// for a reload prepare. The run's declarations stay in `pending` (visible
    /// to the cycle check) until the caller installs or discards them.
    pub fn run(
        self: &Rc<Self>,
        service: &Rc<Service>,
        previous: Option<Rc<RefCell<Decls>>>,
    ) -> ChordResult<Run> {
        let host = self.h();
        let mut declare = SelfDecl::new(self, previous);
        self.pending.borrow_mut().push(Rc::clone(&declare.decls));
        host.enter_factory();
        let outcome = (service.factory)(&self.input, &self.principal, &mut declare);
        host.exit_factory();
        let (decls, created) = declare.finish();
        let discard = |this: &Rc<Self>, decls: &Rc<RefCell<Decls>>, created: Created| {
            this.pending.borrow_mut().retain(|d| !Rc::ptr_eq(d, decls));
            let run = Run {
                implementation: Rc::new(Implementation::default()),
                decls: Rc::clone(decls),
                created,
            };
            let object = Rc::clone(this);
            let host = this.h();
            let reporter = Rc::clone(&host);
            host.runtime().spawn(async move {
                if let Err(error) = object.unwind(&run).await {
                    reporter.report(error);
                }
            });
        };
        let implementation = match outcome {
            Ok(implementation) => implementation,
            Err(error) => {
                discard(self, &decls, created);
                return Err(error);
            }
        };
        if let Err(error) = validate_implementation(service, &implementation) {
            discard(self, &decls, created);
            return Err(error);
        }
        Ok(Run {
            implementation: Rc::new(implementation),
            decls,
            created,
        })
    }

    /// Opens resources (dependencies first) and waits for references; settles
    /// all before failing.
    pub async fn open(
        self: &Rc<Self>,
        resources: &[ResourceHandle],
        refs: &[Rc<dyn Reference>],
        signal: &CancelToken,
    ) -> ChordResult<()> {
        let host = self.h();
        let done: HashMap<usize, Outcome> = resources
            .iter()
            .map(|r| (Rc::as_ptr(&r.imp) as usize, Settle::new()))
            .collect();
        let mut work: Vec<LocalBoxFuture<'_, ChordResult<()>>> = Vec::new();
        for resource in resources {
            let imp = Rc::clone(&resource.imp);
            let done = done.clone();
            let this = Rc::clone(self);
            let signal = signal.clone();
            work.push(Box::pin(async move {
                let outcome: ChordResult<()> = async {
                    for dep in &imp.deps {
                        match dep {
                            Dep::Ref(reference) => reference.ready().wait().await?,
                            Dep::Resource(dependency) => {
                                if let Some(settle) =
                                    done.get(&(Rc::as_ptr(&dependency.imp) as usize))
                                {
                                    settle.wait().await?;
                                }
                            }
                        }
                    }
                    imp.open(&signal, &this.open_order).await
                }
                .await;
                if let Some(settle) = done.get(&(Rc::as_ptr(&imp) as usize)) {
                    settle.set(outcome.clone());
                }
                outcome
            }));
        }
        let waiting: Vec<Rc<dyn Reference>> = refs.to_vec();
        let all_ready = {
            let readies: Vec<_> = refs.iter().map(|r| r.ready().wait()).collect();
            async move {
                for outcome in futures::future::join_all(readies).await {
                    outcome?;
                }
                Ok::<(), ChordError>(())
            }
        };
        let address = self.address.clone();
        let ready = self.within_ready_timeout(all_ready, move || {
            waiting
                .iter()
                .filter(|r| r.status() == RefStatus::Loading)
                .map(|r| r.address())
                .collect()
        });
        work.push(Box::pin(async move { ready.await? }));
        let _ = (&host, &address);
        let results = futures::future::join_all(work).await;
        results
            .into_iter()
            .collect::<ChordResult<Vec<()>>>()
            .map(|_| ())
    }

    /// Waits until the state sources a run exposes or derives from have their
    /// values: a local object goes live only with its state, also where it
    /// forwards or derives from a remote reference's member.
    pub async fn wait_hydrated(self: &Rc<Self>, run: &Run) -> ChordResult<()> {
        let mut sources: Vec<Rc<dyn Readable>> = run
            .created
            .derives
            .iter()
            .map(|d| Rc::clone(d) as Rc<dyn Readable>)
            .collect();
        let mut exposed: Vec<(String, Rc<dyn Readable>)> = Vec::new();
        for (name, member) in &run.implementation.members {
            if let ImplMember::State(source) = member {
                sources.push(Rc::clone(source));
                exposed.push((name.clone(), Rc::clone(source)));
            }
        }
        let pending = super::cell::unhydrated(&sources);
        if pending.is_empty() {
            return Ok(());
        }
        let address = self.address.clone();
        let derives = run.created.derives.clone();
        let waiting = move || {
            let mut list: Vec<String> = exposed
                .iter()
                .filter(|(_, value)| value.hydration().is_some_and(|h| !h.hydrated()))
                .map(|(name, _)| format!("{address}.{name}"))
                .collect();
            list.extend(
                derives
                    .iter()
                    .filter(|d| d.hydration().is_some())
                    .map(|d| format!("derive {}", d.core().key)),
            );
            list
        };
        let work = async move {
            for outcome in
                futures::future::join_all(pending.into_iter().map(hydration_future)).await
            {
                outcome?;
            }
            Ok::<(), ChordError>(())
        };
        self.within_ready_timeout(work, waiting).await?
    }

    /// `work` within the host's `readyTimeout`; a timeout names what is still
    /// awaited.
    pub async fn within_ready_timeout<T>(
        self: &Rc<Self>,
        work: impl Future<Output = T>,
        waiting: impl FnOnce() -> Vec<String>,
    ) -> ChordResult<T> {
        let host = self.h();
        let ms = host.ready_timeout();
        let address = self.address.clone();
        host.runtime()
            .within(ms, work, move || {
                let list = waiting();
                ChordError::with_reason(
                    ChordErrorCode::Unavailable,
                    "ready_timeout",
                    format!(
                        "{address} was not ready after {ms} ms{} (a reference cycle across hosts?)",
                        if list.is_empty() {
                            String::new()
                        } else {
                            format!(", waiting on {}", list.join(", "))
                        }
                    ),
                )
            })
            .await
    }

    /// Fills the cells `run` created with `init`, each in a root of its own,
    /// in parallel; settles all before failing. Runs after the run's
    /// resources are open and its references live, before anything reads the
    /// cells.
    pub async fn init_cells(self: &Rc<Self>, run: &Run, signal: &CancelToken) -> ChordResult<()> {
        if run.created.inits.is_empty() {
            return Ok(());
        }
        let host = self.h();
        let mut work: Vec<LocalBoxFuture<'static, ChordResult<()>>> = Vec::new();
        for (cell, init) in &run.created.inits {
            let cell = Rc::clone(cell);
            let init: InitFn = Rc::clone(init);
            let host = Rc::clone(&host);
            let signal = signal.clone();
            work.push(Box::pin(async move {
                let value = host
                    .root(
                        move |ctx| init(ctx),
                        super::host::RootOptions {
                            signal: Some(signal.clone()),
                            ..Default::default()
                        },
                    )
                    .await?;
                if !signal.aborted() {
                    cell.initialize(value)?;
                }
                Ok(())
            }));
        }
        futures::future::join_all(work)
            .await
            .into_iter()
            .collect::<ChordResult<Vec<()>>>()
            .map(|_| ())
    }

    /// Undoes the objects a run created: closes its resources (reverse order)
    /// and releases its references.
    pub async fn unwind(self: &Rc<Self>, run: &Run) -> ChordResult<()> {
        for derived in &run.created.derives {
            derived.detach();
        }
        let order: Vec<usize> = self
            .open_order
            .borrow()
            .iter()
            .map(|r| Rc::as_ptr(&r.imp) as usize)
            .collect();
        let position = |r: &ResourceHandle| {
            order
                .iter()
                .position(|p| *p == Rc::as_ptr(&r.imp) as usize)
                .unwrap_or(0)
        };
        let mut resources = run.created.resources.clone();
        resources.sort_by_key(|r| std::cmp::Reverse(position(r)));
        let mut steps: Vec<LocalBoxFuture<'static, ChordResult<()>>> = Vec::new();
        for resource in resources {
            let this = Rc::clone(self);
            steps.push(Box::pin(async move {
                resource.imp.close(&this.open_order).await
            }));
        }
        for reference in &run.created.refs {
            let reference = Rc::clone(reference);
            steps.push(Box::pin(async move {
                reference.release();
                Ok(())
            }));
        }
        run_all(steps, &format!("{}: cleanup failed", self.address)).await
    }

    /// The implementation for the host's current code version, or the newest.
    pub fn current_installed(&self) -> Option<Installed> {
        let host = self.host()?;
        let implementations = self.implementations.borrow();
        implementations
            .get(&host.current_code_version())
            .or_else(|| implementations.values().next_back())
            .cloned()
    }

    /// Every state source exposed as a remote state member gets that member's
    /// schema (checked per write in dev mode).
    pub fn refresh_schemas(&self) {
        let mut schemas: HashMap<usize, Vec<Value>> = HashMap::new();
        for installed in self.implementations.borrow().values() {
            for (key, schema) in member_schemas(&installed.service, &installed.implementation) {
                schemas.entry(key).or_default().push(schema);
            }
        }
        for decls in self.all_decls() {
            let decls = decls.borrow();
            let cells = decls.cells.values().map(|c| c.core());
            let derives = decls.derives.values().map(|d| d.core());
            for core in cells.chain(derives) {
                let key = core as *const super::cell::SourceCore as usize;
                *core.schemas.borrow_mut() = schemas.get(&key).cloned().unwrap_or_default();
            }
        }
    }

    /// The current declarations, pending ones and those of every installed
    /// implementation.
    pub fn all_decls(&self) -> Vec<Rc<RefCell<Decls>>> {
        let mut result: Vec<Rc<RefCell<Decls>>> = vec![self.decls()];
        result.extend(self.pending.borrow().iter().cloned());
        result.extend(
            self.implementations
                .borrow()
                .values()
                .map(|i| Rc::clone(&i.decls)),
        );
        let mut unique: Vec<Rc<RefCell<Decls>>> = Vec::new();
        for decls in result {
            if !unique.iter().any(|seen| Rc::ptr_eq(seen, &decls)) {
                unique.push(decls);
            }
        }
        unique
    }

    // ─── runtime: listeners and tasks of the current declarations ───

    fn origin_of(decl: &ListenerDecl) -> usize {
        match &decl.source {
            ListenSource::Readable(r) => Rc::as_ptr(r) as *const () as usize,
            ListenSource::Resource(h) => Rc::as_ptr(&h.imp) as usize,
            ListenSource::Events(e) => Rc::as_ptr(e) as *const () as usize,
        }
    }

    /// Resolves a listener's target: `select(resource value)`,
    /// `select(source)` or the source itself.
    fn listen_target(key: &str, decl: &ListenerDecl) -> ChordResult<ListenTarget> {
        match (&decl.source, &decl.select) {
            (ListenSource::Resource(handle), select) => {
                let value = handle.value()?;
                match select {
                    Some(select) => (select.func)(SelectInput::Resource(value)),
                    None => value
                        .downcast_ref::<Rc<dyn Subscribable>>()
                        .map(|events| ListenTarget::Events(Rc::clone(events)))
                        .ok_or_else(|| {
                            invalid(
                                "implementation",
                                format!("listener {key}: source has no subscribe()"),
                                None,
                            )
                        }),
                }
            }
            (source, Some(select)) => (select.func)(SelectInput::Source(source.clone())),
            (ListenSource::Readable(readable), None) => {
                Ok(ListenTarget::Readable(Rc::clone(readable)))
            }
            (ListenSource::Events(events), None) => Ok(ListenTarget::Events(Rc::clone(events))),
        }
    }

    /// Subscribes the listeners of `decls` without delivering: events are
    /// buffered until `activate`. A listener declared on the same resource (or
    /// source) with the same `select` keeps its subscription without calling
    /// `select` again (only its function is swapped, by name), so sources that
    /// accept a single subscriber survive reloads. Fails, with nothing left
    /// subscribed, if any source fails.
    pub fn stage_listeners(self: &Rc<Self>, decls: &Decls) -> ChordResult<StagedListeners> {
        struct Fresh {
            key: String,
            origin: usize,
            select_id: Option<String>,
            unsubscribe: Rc<RefCell<Option<Remove>>>,
            buffer: Rc<RefCell<Option<Vec<Value>>>>,
            subscribe: Option<Box<dyn FnOnce()>>,
        }
        let mut fresh: Vec<Fresh> = Vec::new();
        let mut kept: HashSet<String> = HashSet::new();
        let discard_all = |fresh: &mut Vec<Fresh>| {
            for entry in fresh.drain(..) {
                if let Some(stop) = entry.unsubscribe.borrow_mut().take() {
                    stop();
                }
            }
        };
        for (key, decl) in decls.listeners.iter() {
            let origin = Self::origin_of(decl);
            let select_id = decl.select.as_ref().map(|s| s.id.clone());
            let previous_matches = self
                .subscriptions
                .borrow()
                .iter()
                .any(|(k, s)| k == key && s.origin == origin && s.select_id == select_id);
            if previous_matches {
                kept.insert(key.clone());
                continue;
            }
            let target = match Self::listen_target(key, decl) {
                Ok(target) => target,
                Err(error) => {
                    discard_all(&mut fresh);
                    return Err(error);
                }
            };
            let entry_unsubscribe: Rc<RefCell<Option<Remove>>> = Rc::new(RefCell::new(None));
            let buffer: Rc<RefCell<Option<Vec<Value>>>> = Rc::new(RefCell::new(Some(Vec::new())));
            let mut entry = Fresh {
                key: key.clone(),
                origin,
                select_id,
                unsubscribe: Rc::clone(&entry_unsubscribe),
                buffer: Rc::clone(&buffer),
                subscribe: None,
            };
            match target {
                // State (a readable) is subscribed when the listener activates:
                // it delivers the value current then, not one of the candidate
                // before the commit (a new derivation computes its value at the
                // commit).
                ListenTarget::Readable(readable) => {
                    *buffer.borrow_mut() = None;
                    let this = Rc::downgrade(self);
                    let key = key.clone();
                    let slot = Rc::clone(&entry_unsubscribe);
                    entry.subscribe = Some(Box::new(move || {
                        let stop = readable.subscribe(Rc::new(move |value: &Shared| {
                            if let Some(this) = this.upgrade() {
                                this.deliver(&key, (**value).clone());
                            }
                        }));
                        *slot.borrow_mut() = Some(stop);
                    }));
                }
                ListenTarget::Events(events) => {
                    let this = Rc::downgrade(self);
                    let key = key.clone();
                    let held = Rc::clone(&buffer);
                    let stop = events.subscribe(Rc::new(move |event: Value| {
                        if let Some(buffered) = held.borrow_mut().as_mut() {
                            buffered.push(event);
                            return;
                        }
                        if let Some(this) = this.upgrade() {
                            this.deliver(&key, event);
                        }
                    }));
                    *entry_unsubscribe.borrow_mut() = Some(stop);
                }
            }
            fresh.push(entry);
        }
        let this = Rc::clone(self);
        let discard_fresh: Vec<Rc<RefCell<Option<Remove>>>> =
            fresh.iter().map(|f| Rc::clone(&f.unsubscribe)).collect();
        Ok(StagedListeners {
            activate: Box::new(move || {
                let outgoing: Vec<(String, Subscription)> = {
                    let mut subscriptions = this.subscriptions.borrow_mut();
                    let (keep, drop): (Vec<_>, Vec<_>) = subscriptions
                        .drain(..)
                        .partition(|(key, _)| kept.contains(key));
                    *subscriptions = keep;
                    drop
                };
                for (_, mut subscription) in outgoing {
                    if let Some(stop) = subscription.unsubscribe.take() {
                        stop();
                    }
                }
                for mut entry in fresh {
                    if let Some(subscribe) = entry.subscribe.take() {
                        subscribe();
                    }
                    let buffered = entry.buffer.borrow_mut().take().unwrap_or_default();
                    let stop = entry.unsubscribe.borrow_mut().take();
                    this.subscriptions.borrow_mut().push((
                        entry.key.clone(),
                        Subscription {
                            origin: entry.origin,
                            select_id: entry.select_id.clone(),
                            unsubscribe: stop,
                        },
                    ));
                    for event in buffered {
                        this.deliver(&entry.key, event);
                    }
                }
            }),
            discard: Box::new(move || {
                for slot in discard_fresh {
                    if let Some(stop) = slot.borrow_mut().take() {
                        stop();
                    }
                }
            }),
        })
    }

    /// Starts listeners and tasks of the current declarations.
    pub fn start_runtime(self: &Rc<Self>) -> ChordResult<()> {
        let decls = self.decls();
        let staged = self.stage_listeners(&decls.borrow())?;
        (staged.activate)();
        self.start_tasks();
        Ok(())
    }

    /// Starts the tasks of the current declarations. Runs aborted by
    /// `stop_tasks` (a reload, a gate) may still be finishing: their
    /// replacements start once they all finished, or after `taskStopDeadline`
    /// (reported), so the old and the new run of a task never work side by
    /// side. A later start or stop, or the object leaving `live`, cancels a
    /// delayed start.
    pub fn start_tasks(self: &Rc<Self>) {
        let run = self.task_runs.get() + 1;
        self.task_runs.set(run);
        let this = Rc::clone(self);
        let start = move || {
            let keys: Vec<String> = this.decls().borrow().tasks.keys().cloned().collect();
            let version = this.h().current_code_version();
            for key in keys {
                this.start_task(&key, version);
            }
        };
        if self.stopped.borrow().is_empty() {
            start();
            return;
        }
        let host = self.h();
        let deadline = host.task_stop_deadline();
        let stopped: Vec<Settle<()>> = self.stopped.borrow().clone();
        let this = Rc::clone(self);
        let clock = Rc::clone(&host.runtime().clock);
        host.runtime().spawn(async move {
            let all = async {
                for done in stopped {
                    done.wait().await;
                }
            };
            futures::pin_mut!(all);
            let timer = clock.sleep(deadline);
            futures::pin_mut!(timer);
            let missed = matches!(
                futures::future::select(all, timer).await,
                futures::future::Either::Right(_)
            );
            if run != this.task_runs.get() || this.status.get() != ObjectStatus::Live {
                return;
            }
            if missed {
                this.h().report(ChordError::new(
                    ChordErrorCode::Aborted,
                    format!(
                        "{}: aborted tasks still running after {deadline} ms; starting their replacements anyway",
                        this.address
                    ),
                ));
            }
            start();
        });
    }

    /// Drops every listener subscription.
    pub fn stop_listeners(&self) {
        let all: Vec<(String, Subscription)> = self.subscriptions.borrow_mut().drain(..).collect();
        for (_, mut subscription) in all {
            if let Some(stop) = subscription.unsubscribe.take() {
                stop();
            }
        }
    }

    fn start_task(self: &Rc<Self>, key: &str, code_version: u64) {
        let Some(task) = self.decls().borrow().tasks.get(key).cloned() else {
            return;
        };
        let host = self.h();
        let token = CancelToken::new();
        let ctx = Ctx::new(
            &host,
            CtxFields {
                signals: vec![token.clone(), self.call_abort.clone()],
                root_id: format!("task:{}:{key}", self.address),
                code_version,
                principal: host.principal().clone(),
                holder: true,
            },
        );
        let done: Settle<()> = Settle::new();
        let this = Rc::clone(self);
        let finished = done.clone();
        let own = token.clone();
        let name = key.to_owned();
        let run_ctx = ctx.clone();
        host.runtime().spawn(async move {
            if let Err(error) = task(run_ctx.clone()).await {
                if !run_ctx.signal().aborted() {
                    this.h().report(error);
                }
            }
            run_ctx.close();
            this.tasks
                .borrow_mut()
                .retain(|(k, t)| !(k == &name && t.token.same(&own)));
            finished.set(());
        });
        self.tasks
            .borrow_mut()
            .push((key.to_owned(), RunningTask { token, done }));
    }

    /// Aborts running tasks (and cancels a delayed start). Their completion is
    /// awaited by the next `start_tasks` and at disposal; each leaves
    /// `stopped` when it finishes.
    pub fn stop_tasks(self: &Rc<Self>) {
        self.task_runs.set(self.task_runs.get() + 1);
        let tasks: Vec<(String, RunningTask)> = self.tasks.borrow_mut().drain(..).collect();
        for (_, task) in tasks {
            task.token
                .abort(ChordError::new(ChordErrorCode::Aborted, "task stopped"));
            let done = task.done.clone();
            self.stopped.borrow_mut().push(done.clone());
            let this = Rc::clone(self);
            let target = done.clone();
            done.on_settled(move |_| {
                this.stopped
                    .borrow_mut()
                    .retain(|s| !Settle::ptr_eq(s, &target));
            });
        }
    }

    /// Delivers one listener event, in publication order. The invocation is a
    /// root that references a lease on this object (a reload gate waits for it
    /// like for any other root that touched the object), counts as an
    /// invocation (disposal waits for it) and is cancelled by forced disposal.
    pub(crate) fn deliver(self: &Rc<Self>, key: &str, event: Value) {
        let this = Rc::clone(self);
        let key = key.to_owned();
        enqueue(move || {
            if let Some(gate) = this.gate.borrow_mut().as_mut() {
                gate.queue.push((key, event));
                return;
            }
            let Some(decl) = this.decls().borrow().listeners.get(&key).cloned() else {
                return;
            };
            if !matches!(
                this.status.get(),
                ObjectStatus::Live | ObjectStatus::Activating
            ) {
                return;
            }
            let host = this.h();
            let object = Rc::clone(&this);
            let reporter = Rc::clone(&host);
            let invocation = host.root(
                move |root| {
                    object.lease(&root);
                    let child = root.child(&object);
                    let guard = object.invocation();
                    let handler = Rc::clone(&decl.func);
                    Box::pin(async move {
                        let result = handler(event, child.clone()).await;
                        child.close();
                        drop(guard);
                        result
                    })
                },
                super::host::RootOptions::default(),
            );
            host.runtime().spawn(async move {
                if let Err(error) = invocation.await {
                    reporter.report(error);
                }
            });
        });
    }

    /// Opens the object's gate and replays queued listener events through the
    /// current listeners.
    pub fn open_gate(self: &Rc<Self>) {
        let gate = self.gate.borrow_mut().take();
        for (key, event) in gate.map(|g| g.queue).unwrap_or_default() {
            self.deliver(&key, event);
        }
    }

    // ─── calls ───

    /// Admission for a call or write carrying `ctx`.
    pub fn admit(&self, ctx: &Ctx) -> ChordResult<()> {
        let host = self.h();
        if host.failed().is_some() {
            return Err(ChordError::with_reason(
                ChordErrorCode::Unavailable,
                "host_failed",
                format!("{} failed and admits no work", host.name()),
            ));
        }
        if !host.has_code_version(ctx.code_version()) {
            return Err(ChordError::new(
                ChordErrorCode::Superseded,
                format!("code version {} is retired", ctx.code_version()),
            ));
        }
        if ctx.code_version() < self.min_code_version.get() {
            return Err(ChordError::new(
                ChordErrorCode::UpgradeConflict,
                format!(
                    "{} was upgraded in code version {}",
                    self.address,
                    self.min_code_version.get()
                ),
            ));
        }
        if let Some(gate) = self.gate.borrow().as_ref() {
            if !gate.grandfathered.contains(ctx.root_id()) {
                return Err(ChordError::new(
                    ChordErrorCode::UpgradeConflict,
                    format!("{} is being upgraded", self.address),
                ));
            }
        }
        Ok(())
    }

    /// Records that the root of `ctx` touched this object (a reload gate
    /// grandfathers it).
    pub fn lease(self: &Rc<Self>, ctx: &Ctx) {
        let mut leases = self.leases.borrow_mut();
        if leases.contains_key(ctx.root_id()) {
            return;
        }
        leases.insert(ctx.root_id().to_owned(), ctx.code_version());
        drop(leases);
        self.h().touch(ctx.root_id(), self);
    }

    /// The guard cells of this object use: refuses writes during a factory,
    /// with an expired or aborted ctx, to a disposed object, or from a retired
    /// code version.
    pub fn guard(self: &Rc<Self>) -> WriteGuard {
        let this = Rc::downgrade(self);
        Rc::new(move |ctx: &Ctx| {
            let Some(this) = this.upgrade() else {
                return Err(ChordError::new(ChordErrorCode::Gone, "object is gone"));
            };
            let host = this.h();
            if host.in_factory() > 0 {
                return Err(invalid(
                    "read_only",
                    "cells cannot be written while a factory runs",
                    None,
                ));
            }
            if ctx.host().is_some() {
                ctx.check(host.id())?;
            }
            if ctx.signal().aborted() {
                return Err(ChordError::new(
                    ChordErrorCode::Aborted,
                    "write with an aborted ctx",
                ));
            }
            if this.status.get() == ObjectStatus::Disposed {
                return Err(ChordError::new(
                    ChordErrorCode::Gone,
                    format!("{} is disposed", this.address),
                ));
            }
            if ctx.root_id().starts_with("task:") {
                return Ok(());
            }
            this.admit(ctx)
        })
    }

    /// Calls method `name` of `reference` with `ctx`.
    pub async fn call(
        self: &Rc<Self>,
        reference: &Rc<RefImpl>,
        name: &str,
        args: Value,
        ctx: &Ctx,
    ) -> ChordResult<Value> {
        let host = self.h();
        ctx.check(host.id())?;
        match reference.status() {
            RefStatus::Released | RefStatus::Gone => return Err(reference.terminal_error()),
            RefStatus::Loading => {
                match race_cancel(reference.ready().wait(), ctx.signal()).await? {
                    Ok(()) => {}
                    Err(error) => return Err(error),
                }
            }
            RefStatus::Live => {}
        }
        if reference.status() != RefStatus::Live || self.status.get() != ObjectStatus::Live {
            return Err(if reference.status() == RefStatus::Live {
                ChordError::new(
                    ChordErrorCode::Gone,
                    format!("{} is {:?}", self.address, self.status.get()),
                )
            } else {
                reference.terminal_error()
            });
        }
        self.admit(ctx)?;
        let installed = self
            .implementations
            .borrow()
            .get(&ctx.code_version())
            .cloned()
            .ok_or_else(|| {
                ChordError::new(
                    ChordErrorCode::Superseded,
                    format!(
                        "{} has no implementation for code version {}",
                        self.address,
                        ctx.code_version()
                    ),
                )
            })?;
        let view = reference.view_of(&installed)?;
        let variant = view.variant.clone();
        let remote = reference.contract.scope == Scope::Remote;
        let wanted = reference.describe(
            if remote {
                variant.as_deref()
            } else {
                Some(LOCAL_VARIANT)
            },
            name,
        );
        let handler = match view.members.get(name) {
            Some(ImplMember::Method(handler))
                if !remote || matches!(wanted, Some(MemberDescription::Method { .. })) =>
            {
                Rc::clone(handler)
            }
            _ => {
                return Err(ChordError::new(
                    ChordErrorCode::NotInVariant,
                    format!(
                        "{}: {name} is not a method of variant {}",
                        self.address,
                        variant.as_deref().unwrap_or("(local)")
                    ),
                ))
            }
        };
        let direct = Rc::ptr_eq(&view, &installed.implementation);
        let schema = if direct {
            installed
                .service
                .contract
                .description
                .variants
                .get(variant.as_deref().unwrap_or(LOCAL_VARIANT))
                .and_then(|members| members.get(name).cloned())
        } else {
            wanted.clone()
        };
        let method = match schema {
            Some(MemberDescription::Method { args, result }) => Some((args, result)),
            _ => None,
        };
        let validated = if remote { method.clone() } else { None };
        // No arguments: the caller gets undefined for a void method, whatever
        // the handler returned.
        let takes_args = method.as_ref().is_none_or(|(args, _)| args.is_some());
        let returns = method.as_ref().is_none_or(|(_, result)| result.is_some());
        let mut input = Value::Null;
        if takes_args {
            // The additive rule assumes a consumer sends only what its own
            // schema knows, and a provider sees only what its schema knows:
            // strip with both before validating.
            let own = match (&wanted, remote) {
                (Some(MemberDescription::Method { args, .. }), true) => args.clone(),
                _ => None,
            };
            let sent = match own {
                Some(own) => clean_value(&own, &args),
                None => args,
            };
            input = match validated.as_ref().and_then(|(args, _)| args.as_ref()) {
                Some(schema) => clean_value(schema, &sent),
                None => sent,
            };
            if let Some(schema) = validated.as_ref().and_then(|(args, _)| args.as_ref()) {
                assert_valid(
                    "args",
                    &format!("{}.{name} args", self.address),
                    schema,
                    &input,
                )?;
            }
        }
        self.lease(ctx);
        let child = ctx.child(self);
        let guard = self.invocation();
        let result = handler(input, child.clone()).await;
        child.close();
        drop(guard);
        let result = result?;
        if !returns {
            return Ok(Value::Null);
        }
        if let Some(schema) = validated.as_ref().and_then(|(_, result)| result.as_ref()) {
            assert_valid(
                "result",
                &format!("{}.{name} result", self.address),
                schema,
                &result,
            )?;
        }
        Ok(result)
    }

    /// An invocation (method or listener) that keeps the object alive until
    /// the returned guard drops.
    fn invocation(self: &Rc<Self>) -> InvocationGuard {
        InvocationGuard {
            object: Rc::downgrade(self),
            guard: Some(self.invocations.begin()),
        }
    }

    /// A root of this object ended: its lease ends, and the gate may drain.
    pub fn root_ended(&self, root_id: &str) {
        self.leases.borrow_mut().remove(root_id);
        let drained = {
            let mut gate = self.gate.borrow_mut();
            match gate.as_mut() {
                Some(gate) => {
                    if gate.grandfathered.remove(root_id) && gate.grandfathered.is_empty() {
                        Some(Rc::clone(&gate.drained))
                    } else {
                        None
                    }
                }
                None => None,
            }
        };
        if let Some(drained) = drained {
            drained();
        }
    }

    // ─── lifetime ───

    pub(crate) fn add_ref(&self, reference: &Rc<RefImpl>) {
        self.refs.borrow_mut().push(Rc::clone(reference));
        self.cancel_linger();
    }

    pub(crate) fn release_ref(self: &Rc<Self>, reference: &Rc<RefImpl>) {
        let before = self.refs.borrow().len();
        self.refs.borrow_mut().retain(|r| !Rc::ptr_eq(r, reference));
        if self.refs.borrow().len() != before {
            self.maybe_idle();
        }
    }

    fn cancel_linger(&self) {
        self.linger_gen.set(self.linger_gen.get() + 1);
        self.linger_active.set(false);
    }

    /// No references and no invocations: dispose (after `linger` for a live
    /// object).
    fn maybe_idle(self: &Rc<Self>) {
        if !self.refs.borrow().is_empty()
            || !self.invocations.is_empty()
            || self.linger_active.get()
        {
            return;
        }
        match self.status.get() {
            ObjectStatus::Activating => {
                self.background_dispose();
                return;
            }
            ObjectStatus::Live => {}
            _ => return,
        }
        let linger = self
            .service()
            .and_then(|service| service.options.linger)
            .unwrap_or(0.0);
        if linger <= 0.0 {
            self.background_dispose();
            return;
        }
        self.linger_active.set(true);
        let generation = self.linger_gen.get() + 1;
        self.linger_gen.set(generation);
        let this = Rc::clone(self);
        let host = self.h();
        let sleep = host.runtime().clock.sleep(linger);
        host.runtime().spawn(async move {
            sleep.await;
            if this.linger_gen.get() != generation || !this.linger_active.get() {
                return;
            }
            this.linger_active.set(false);
            if this.refs.borrow().is_empty()
                && this.invocations.is_empty()
                && this.status.get() == ObjectStatus::Live
            {
                this.background_dispose();
            }
        });
    }

    fn background_dispose(self: &Rc<Self>) {
        let disposal = self.dispose(false, None);
        let host = self.h();
        disposal.on_settled(move |outcome| {
            if let Err(error) = outcome {
                host.report(error.clone());
            }
        });
    }

    /// Disposes the object. Forced: references become gone at once (new calls
    /// are rejected) and running invocations are cancelled. Either way,
    /// resources close only after every invocation settled.
    pub fn dispose(
        self: &Rc<Self>,
        forced: bool,
        reason: Option<ChordError>,
    ) -> Settle<ChordResult<()>> {
        if let Some(disposal) = self.disposal.borrow().as_ref() {
            return disposal.clone();
        }
        let disposal: Settle<ChordResult<()>> = Settle::new();
        *self.disposal.borrow_mut() = Some(disposal.clone());
        let this = Rc::clone(self);
        let target = disposal.clone();
        self.h().runtime().spawn(async move {
            target.set(this.dispose_inner(forced, reason).await);
        });
        disposal
    }

    async fn dispose_inner(
        self: &Rc<Self>,
        forced: bool,
        reason: Option<ChordError>,
    ) -> ChordResult<()> {
        let host = self.h();
        let was_activating = self.status.get() == ObjectStatus::Activating;
        self.status.set(ObjectStatus::Disposing);
        host.forget(self);
        self.cancel_linger();
        let error = reason.unwrap_or_else(|| {
            ChordError::new(
                ChordErrorCode::Gone,
                format!("{} was disposed", self.address),
            )
        });
        if forced {
            let refs: Vec<_> = self.refs.borrow().clone();
            for reference in refs {
                reference.gone(error.clone());
            }
            self.call_abort.abort(error.clone());
        }
        self.activation_abort.abort(error.clone());
        if was_activating {
            let _ = self.ready().wait().await;
        }
        let refs: Vec<_> = self.refs.borrow().clone();
        for reference in refs {
            reference.gone(error.clone());
        }
        let decls = self.all_decls();
        self.stop_tasks();
        self.stop_listeners();
        self.invocations.idle().await;
        let registered = decls.iter().any(|d| !d.borrow().registrations.is_empty())
            && !self.deferred_runtime.get();
        self.implementations.borrow_mut().clear();
        self.set_decls(Rc::new(RefCell::new(Decls::default())));
        if registered {
            host.registries_changed(None);
        }
        let mut held: Vec<Rc<dyn Reference>> = Vec::new();
        for set in &decls {
            for derived in set.borrow().derives.values() {
                derived.detach();
            }
            for reference in set.borrow().refs.values() {
                if !held
                    .iter()
                    .any(|h| std::ptr::addr_eq(Rc::as_ptr(h), Rc::as_ptr(reference)))
                {
                    held.push(Rc::clone(reference));
                }
            }
        }
        let mut steps: Vec<LocalBoxFuture<'static, ChordResult<()>>> = Vec::new();
        let stopped: Vec<_> = self.stopped.borrow().clone();
        steps.push(Box::pin(async move {
            for done in stopped {
                done.wait().await;
            }
            Ok(())
        }));
        let order: Vec<ResourceHandle> = self.open_order.borrow().iter().rev().cloned().collect();
        for resource in order {
            let this = Rc::clone(self);
            steps.push(Box::pin(async move {
                resource.imp.close(&this.open_order).await
            }));
        }
        for reference in held {
            steps.push(Box::pin(async move {
                reference.release();
                Ok(())
            }));
        }
        let result = run_all(steps, &format!("{}: disposal failed", self.address)).await;
        self.status.set(ObjectStatus::Disposed);
        host.disposed(self);
        result
    }
}

// ─── the factory's `self` ────────────────────────────────────────────────────

/// Options of `self.state`.
#[derive(Clone, Default)]
pub struct StateOptions {
    /// The meaning of the cell's value (default 1). A reload that raises it
    /// runs `migrate`.
    pub version: Option<i64>,
    /// Maps the value of an older version (`from`) to this version's, at the
    /// reload that raised the version.
    pub migrate: Option<MigrateFn>,
}

/// A cell's first value.
#[derive(Clone)]
pub enum StateInitial {
    /// The value itself (validated).
    Value(Value),
    /// Read the first value from its source after the object's resources are
    /// open and its references are live, before the object goes live. Runs in
    /// a root of its own (acting as the host principal); the inits of one
    /// object run in parallel.
    Init(InitFn),
}

/// What a factory declares through: state cells, references, resources,
/// listeners, tasks, derivations and registrations. One value per factory run.
pub struct SelfDecl {
    object: Rc<ObjectImpl>,
    previous: Option<Rc<RefCell<Decls>>>,
    pub(crate) decls: Rc<RefCell<Decls>>,
    created: Created,
}

fn definition(message: impl Into<String>) -> ChordError {
    invalid("definition", message, None)
}

impl SelfDecl {
    pub(crate) fn new(object: &Rc<ObjectImpl>, previous: Option<Rc<RefCell<Decls>>>) -> Self {
        Self {
            object: Rc::clone(object),
            previous,
            decls: Rc::new(RefCell::new(Decls::default())),
            created: Created::default(),
        }
    }

    pub(crate) fn finish(self) -> (Rc<RefCell<Decls>>, Created) {
        (self.decls, self.created)
    }

    fn duplicate(&self, present: bool, kind: &str, name: &str) -> ChordResult<()> {
        if name.is_empty() {
            return Err(definition(format!("{kind} needs a name")));
        }
        if present {
            return Err(invalid(
                "duplicate",
                format!("{}: duplicate {kind} name {name}", self.object.type_name),
                None,
            ));
        }
        Ok(())
    }

    fn host(&self) -> Rc<HostImpl> {
        self.object.h()
    }

    /// A state cell named `name`: its schema and its initial value
    /// (validated), or an `init` that reads the first value from its source
    /// before the object goes live. The name identifies the cell across
    /// reloads: a reload keeps the cell and its value (`initial` is ignored,
    /// `init` does not run), migrates it when its version rises, and refuses a
    /// schema change without a version bump.
    pub fn state(
        &mut self,
        name: &str,
        schema: Value,
        initial: StateInitial,
        options: StateOptions,
    ) -> ChordResult<Rc<Cell>> {
        self.duplicate(self.decls.borrow().cells.contains_key(name), "state", name)?;
        let version = options.version.unwrap_or(1);
        if version < 1 {
            return Err(definition(format!(
                "state {name}: version must be a positive integer"
            )));
        }
        let host = self.host();
        let kept = self
            .previous
            .as_ref()
            .and_then(|previous| previous.borrow().cells.get(name).cloned());
        let cell = match kept {
            Some(cell) => cell,
            None => {
                let reporter = Rc::clone(&host);
                let (value, init) = match initial {
                    StateInitial::Value(value) => (Some(value), None),
                    StateInitial::Init(init) => (None, Some(init)),
                };
                let cell = Cell::new(
                    name,
                    schema.clone(),
                    value,
                    self.object.guard(),
                    SourceOptions {
                        dev: host.dev(),
                        report: Rc::new(move |error| reporter.report(error)),
                    },
                )?;
                if let Some(init) = init {
                    self.created.inits.push((Rc::clone(&cell), init));
                }
                cell
            }
        };
        let mut decls = self.decls.borrow_mut();
        decls.cells.insert(name.to_owned(), Rc::clone(&cell));
        decls.cell_schemas.insert(name.to_owned(), schema);
        decls.cell_versions.insert(name.to_owned(), version);
        if let Some(migrate) = options.migrate {
            decls.cell_migrations.insert(name.to_owned(), migrate);
        }
        Ok(cell)
    }

    /// An object-owned reference, identified by its address.
    pub fn get(
        &mut self,
        contract: &Rc<Contract>,
        input: Value,
        options: Option<GetOptions>,
    ) -> ChordResult<Rc<dyn Reference>> {
        let host = self.host();
        // A prepare rerun (recording mode) binds new references against the
        // reload's pending contracts: a breaking provider change and its
        // updated consumer reload together.
        let candidate = self.previous.is_some();
        let principal = options
            .as_ref()
            .and_then(|o| o.principal.clone())
            .unwrap_or_else(|| host.principal().clone());
        let address = host.address_of(contract, &input, &principal, candidate)?;
        let declared = self.decls.borrow().refs.get(&address).cloned();
        if let Some(declared) = declared {
            if declared.contract().fingerprint != contract.fingerprint {
                return Err(invalid(
                    "duplicate",
                    format!(
                        "{}: {} held twice with different contracts",
                        self.object.type_name, contract.name
                    ),
                    None,
                ));
            }
            return Ok(declared);
        }
        let existing = self
            .previous
            .as_ref()
            .and_then(|previous| previous.borrow().refs.get(&address).cloned());
        if let Some(existing) = existing {
            if existing.contract().fingerprint == contract.fingerprint
                && !matches!(existing.status(), RefStatus::Gone | RefStatus::Released)
            {
                self.decls
                    .borrow_mut()
                    .refs
                    .insert(address, Rc::clone(&existing));
                return Ok(existing);
            }
        }
        let reference = host.acquire(
            contract,
            input,
            options,
            RefOwner::Object,
            Some(&self.object),
            candidate,
        )?;
        self.decls
            .borrow_mut()
            .refs
            .insert(address, Rc::clone(&reference));
        self.created.refs.push(Rc::clone(&reference));
        Ok(reference)
    }

    /// A resource named `name`: opened before the object goes live, closed
    /// after it is disposed. A reload keeps it unless its `version`, `deps` or
    /// `exclusive` changed.
    pub fn resource(
        &mut self,
        name: &str,
        declaration: ResourceDeclaration,
    ) -> ChordResult<ResourceHandle> {
        self.duplicate(
            self.decls.borrow().resources.contains_key(name),
            "resource",
            name,
        )?;
        let same_dep = |a: &Dep, b: &Dep| match (a, b) {
            (Dep::Ref(a), Dep::Ref(b)) => std::ptr::addr_eq(Rc::as_ptr(a), Rc::as_ptr(b)),
            (Dep::Resource(a), Dep::Resource(b)) => Rc::ptr_eq(&a.imp, &b.imp),
            _ => false,
        };
        let existing = self
            .previous
            .as_ref()
            .and_then(|previous| previous.borrow().resources.get(name).cloned());
        let kept = existing.filter(|existing| {
            let spec = existing.imp.spec.borrow();
            spec.version == declaration.version
                && existing.imp.exclusive() == declaration.exclusive
                && existing.imp.deps.len() == declaration.deps.len()
                && existing
                    .imp
                    .deps
                    .iter()
                    .zip(&declaration.deps)
                    .all(|(a, b)| same_dep(a, b))
        });
        let handle = match kept {
            Some(existing) => {
                self.decls
                    .borrow_mut()
                    .adopted
                    .push((existing.clone(), declaration.clone()));
                existing
            }
            None => {
                let imp = ResourceImpl::new(name, declaration.clone(), declaration.deps.clone());
                let handle = ResourceHandle::new(imp, &self.host());
                self.created.resources.push(handle.clone());
                handle
            }
        };
        self.decls
            .borrow_mut()
            .resources
            .insert(name.to_owned(), handle.clone());
        Ok(handle)
    }

    /// Reacts to `source` once the object is live: a readable delivers its
    /// current value, then every new value; an event source delivers its
    /// events. With `select`, subscribes to the selected target instead. Each
    /// event runs `handler` in a fresh root. The name keeps the subscription
    /// across reloads while its source and `select` id are unchanged; a
    /// listener on state whose source the reload replaced (a derivation is new
    /// at every reload) subscribes again and gets the current value again, so a
    /// handler of state must reconcile, not count.
    pub fn on(
        &mut self,
        name: &str,
        source: ListenSource,
        select: Option<Select>,
        handler: ListenerFn,
    ) -> ChordResult<()> {
        self.duplicate(
            self.decls.borrow().listeners.contains_key(name),
            "listener",
            name,
        )?;
        self.decls.borrow_mut().listeners.insert(
            name.to_owned(),
            ListenerDecl {
                source,
                select,
                func: handler,
            },
        );
        Ok(())
    }

    /// Long-running work of the live object (a code holder: its calls start
    /// fresh roots), restarted at every reload.
    pub fn task(&mut self, task: TaskFn) {
        let mut decls = self.decls.borrow_mut();
        let key = format!("#{}", decls.tasks.len());
        decls.tasks.insert(key, task);
    }

    /// A synchronous projection of readables, recomputed when they change; a
    /// new one at every reload.
    pub fn derive(&mut self, sources: Vec<Rc<dyn Readable>>, func: DeriveFn) -> Rc<Derived> {
        let host = self.host();
        let key = format!("#{}", self.decls.borrow().derives.len());
        let reporter = Rc::clone(&host);
        let derived = Derived::new(
            &key,
            sources,
            func,
            SourceOptions {
                dev: host.dev(),
                report: Rc::new(move |error| reporter.report(error)),
            },
        );
        self.created.derives.push(Rc::clone(&derived));
        self.decls
            .borrow_mut()
            .derives
            .insert(key, Rc::clone(&derived));
        derived
    }

    /// A member backed by one of this object's resources, for local
    /// contracts: references read the resource's value once the object is
    /// live.
    pub fn expose(&self, resource: &ResourceHandle) -> ChordResult<ImplMember> {
        let known = self
            .decls
            .borrow()
            .resources
            .values()
            .any(|r| Rc::ptr_eq(&r.imp, &resource.imp));
        if !known {
            return Err(definition(
                "expose takes a resource declared by this object",
            ));
        }
        Ok(ImplMember::Exposed(resource.clone()))
    }

    /// Objects of lifetime `"host"` only. Keys are the registry's own keys.
    pub fn register(
        &mut self,
        registry: &Registry,
        entries: Vec<(String, Rc<dyn Any>)>,
    ) -> ChordResult<()> {
        if !self.object.host_lifetime {
            return Err(invalid(
                "not_host_lifetime",
                format!(
                    "{}: only objects of lifetime \"host\" may register",
                    self.object.type_name
                ),
                None,
            ));
        }
        for (key, value) in entries {
            let id = format!("{}\u{0}{key}", registry.name);
            self.duplicate(
                self.decls.borrow().registrations.contains_key(&id),
                "register",
                &id,
            )?;
            self.decls.borrow_mut().registrations.insert(
                id,
                Registration {
                    registry: registry.clone(),
                    key,
                    value,
                },
            );
        }
        Ok(())
    }
}
