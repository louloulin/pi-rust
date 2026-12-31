//! State cells and derivations — port of `packages/chord/src/cell.ts`.
//!
//! A [`Cell`] holds one JSON value validated against its schema. A
//! [`Derived`] recomputes from other readables synchronously. A write adopts
//! its revision and every dependent revision first, then queues all
//! notifications on [`super::publish`], so observers see revisions in adoption
//! order.
//!
//! Deviations from upstream, all in how a change is expressed:
//!
//! * TypeScript mutates a `Draft` proxy and publishes only the touched paths.
//!   [`Cell::change`] hands the closure a `&mut Value` copy and publishes
//!   `diff(before, after)`; the resulting value is identical, the ops may
//!   differ in shape. [`Cell::change_to`] is the "return a new value" form,
//!   which is always validated.
//! * [`Cell::replace`] sends one `Replace` op unless `diff` is requested:
//!   `Rc<Value>` revisions do not share containers the way JS objects do, so
//!   the structure-sharing heuristic has nothing to detect.
//! * Listener panics are caught and reported, as upstream reports listener
//!   throws.

use std::cell::{Cell as StdCell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::{Rc, Weak};

use serde_json::Value;

use super::errors::{ChordError, ChordErrorCode, ChordResult};
use super::object::Ctx;
use super::publish::{enqueue, hold_publications};
use super::schema::assert_valid;
use super::types::{
    not_ready, EventListener, Hydration, Readable, Shared, StateEvent, Unsubscribe, ValueListener,
};
use crate::delta::diff::diff;
use crate::delta::op::Op;

thread_local! {
    static SEQUENCE: StdCell<u64> = const { StdCell::new(0) };
}

fn next_sequence() -> u64 {
    SEQUENCE.with(|sequence| {
        sequence.set(sequence.get() + 1);
        sequence.get()
    })
}

/// Reports an error that has no caller to receive it.
pub type Report = Rc<dyn Fn(ChordError)>;

/// Settings every source of an object shares.
#[derive(Clone)]
pub struct SourceOptions {
    /// Validate every write against the schemas (dev mode).
    pub dev: bool,
    /// Where listener failures go.
    pub report: Report,
}

/// Checks that `ctx` may write an object's cells now.
pub type WriteGuard = Rc<dyn Fn(&Ctx) -> ChordResult<()>>;

struct Fanout {
    values: RefCell<Vec<(u64, ValueListener)>>,
    events: RefCell<Vec<(u64, EventListener)>>,
    next_id: StdCell<u64>,
    report: Report,
}

impl Fanout {
    fn new(report: Report) -> Rc<Self> {
        Rc::new(Self {
            values: RefCell::new(Vec::new()),
            events: RefCell::new(Vec::new()),
            next_id: StdCell::new(0),
            report,
        })
    }

    fn id(&self) -> u64 {
        self.next_id.set(self.next_id.get() + 1);
        self.next_id.get()
    }

    fn call<V>(&self, listener: &Rc<dyn Fn(&V)>, value: &V) {
        if catch_unwind(AssertUnwindSafe(|| listener(value))).is_err() {
            (self.report)(ChordError::new(
                ChordErrorCode::Unavailable,
                "a state listener panicked",
            ));
        }
    }

    fn subscribe(self: &Rc<Self>, listener: ValueListener, current: &Shared) -> Unsubscribe {
        let id = self.id();
        self.values.borrow_mut().push((id, Rc::clone(&listener)));
        self.call(&listener, current);
        let fanout = Rc::clone(self);
        Box::new(move || fanout.values.borrow_mut().retain(|(i, _)| *i != id))
    }

    fn events(self: &Rc<Self>, listener: EventListener, current: &Shared) -> Unsubscribe {
        let id = self.id();
        self.events.borrow_mut().push((id, Rc::clone(&listener)));
        self.call(
            &listener,
            &StateEvent::Snap {
                value: Rc::clone(current),
            },
        );
        let fanout = Rc::clone(self);
        Box::new(move || fanout.events.borrow_mut().retain(|(i, _)| *i != id))
    }

    /// Queues delivery to the listeners subscribed now. A listener that
    /// subscribes later already got this revision in its snapshot; one that
    /// unsubscribes before delivery is skipped.
    fn emit(self: &Rc<Self>, event: StateEvent) {
        let events: Vec<(u64, EventListener)> = self.events.borrow().clone();
        let values: Vec<(u64, ValueListener)> = self.values.borrow().clone();
        let fanout = Rc::clone(self);
        enqueue(move || {
            for (id, listener) in &events {
                if fanout.events.borrow().iter().any(|(i, _)| i == id) {
                    fanout.call(listener, &event);
                }
            }
            for (id, listener) in &values {
                if fanout.values.borrow().iter().any(|(i, _)| i == id) {
                    fanout.call(listener, event.value());
                }
            }
        });
    }
}

/// The hydrations among `sources` that are not hydrated yet.
pub fn unhydrated(sources: &[Rc<dyn Readable>]) -> Vec<Rc<dyn Hydration>> {
    sources
        .iter()
        .filter_map(|source| source.hydration())
        .filter(|hydration| !hydration.hydrated())
        .collect()
}

/// What cells and derivations share: identity, dependents, schemas, fan-out.
pub struct SourceCore {
    /// The key the object declared it under.
    pub key: String,
    /// Creation order; derivations recompute in this order.
    pub seq: u64,
    dependents: RefCell<Vec<Weak<Derived>>>,
    /// Schemas of remote state members currently exposing this source
    /// (checked per write in dev mode).
    pub schemas: RefCell<Vec<Value>>,
    options: SourceOptions,
    fanout: Rc<Fanout>,
}

impl SourceCore {
    fn new(key: &str, options: SourceOptions) -> Self {
        Self {
            key: key.to_owned(),
            seq: next_sequence(),
            dependents: RefCell::new(Vec::new()),
            schemas: RefCell::new(Vec::new()),
            fanout: Fanout::new(Rc::clone(&options.report)),
            options,
        }
    }

    /// Per-write validation, dev mode only.
    fn validate(&self, own: &[Value], value: &Value) -> ChordResult<()> {
        if !self.options.dev {
            return Ok(());
        }
        let what = format!("state {}", self.key);
        for schema in own.iter().chain(self.schemas.borrow().iter()) {
            assert_valid("state", &what, schema, value)?;
        }
        Ok(())
    }

    fn dependents(&self) -> Vec<Rc<Derived>> {
        self.dependents
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }
}

/// Recomputes every transitive dependent of `changed` against candidate
/// values and validates them. Returns them in adoption order.
fn compute_dependents(
    changed: &SourceCore,
    value: &Shared,
    validate: bool,
) -> ChordResult<Vec<(Rc<Derived>, Shared)>> {
    let mut pending: BTreeMap<u64, Rc<Derived>> = BTreeMap::new();
    fn visit(source: &SourceCore, pending: &mut BTreeMap<u64, Rc<Derived>>) {
        for derived in source.dependents() {
            if pending.contains_key(&derived.core.seq) {
                continue;
            }
            pending.insert(derived.core.seq, Rc::clone(&derived));
            visit(&derived.core, pending);
        }
    }
    visit(changed, &mut pending);
    let mut values: HashMap<u64, Shared> = HashMap::from([(changed.seq, Rc::clone(value))]);
    let mut result = Vec::new();
    for derived in pending.into_values() {
        let next = derived.compute(&|source: &dyn Readable| match source.as_source() {
            Some(core) if values.contains_key(&core.seq) => Ok(Rc::clone(&values[&core.seq])),
            _ => source.value(),
        })?;
        if validate {
            derived.core.validate(&[], &next)?;
        }
        values.insert(derived.core.seq, Rc::clone(&next));
        result.push((derived, next));
    }
    Ok(result)
}

/// A state cell holding any JSON value, validated against its schema at
/// creation and (dev mode) on writes.
pub struct Cell {
    core: SourceCore,
    schema: RefCell<Value>,
    value: RefCell<Option<Shared>>,
    guard: WriteGuard,
}

impl Cell {
    /// `initial` is always validated against `schema`. Without `initial`, the
    /// cell has no value until [`Cell::initialize`] (a cell declared with
    /// `init`, filled before its object goes live).
    pub fn new(
        key: &str,
        schema: Value,
        initial: Option<Value>,
        guard: WriteGuard,
        options: SourceOptions,
    ) -> ChordResult<Rc<Self>> {
        if let Some(initial) = &initial {
            assert_valid(
                "state",
                &format!("initial value of state {key}"),
                &schema,
                initial,
            )?;
        }
        Ok(Rc::new(Self {
            core: SourceCore::new(key, options),
            schema: RefCell::new(schema),
            value: RefCell::new(initial.map(Rc::new)),
            guard,
        }))
    }

    /// The source plumbing (key, sequence, schemas).
    pub fn core(&self) -> &SourceCore {
        &self.core
    }

    /// The cell's current schema.
    pub fn schema(&self) -> Value {
        self.schema.borrow().clone()
    }

    /// Sets the first value of a cell declared with `init`. Publishes nothing.
    pub fn initialize(&self, value: Value) -> ChordResult<()> {
        if self.value.borrow().is_some() {
            return Err(ChordError::new(
                ChordErrorCode::Invalid,
                format!("state {} is already initialized", self.core.key),
            ));
        }
        assert_valid(
            "state",
            &format!("initial value of state {}", self.core.key),
            &self.schema.borrow(),
            &value,
        )?;
        *self.value.borrow_mut() = Some(Rc::new(value));
        Ok(())
    }

    fn current(&self) -> ChordResult<Shared> {
        self.value
            .borrow()
            .clone()
            .ok_or_else(|| not_ready(&format!("state {} (its init has not run)", self.core.key)))
    }

    /// Mutates a copy of the value; only the difference is published. The
    /// result is validated in dev mode.
    pub fn change(&self, ctx: &Ctx, f: impl FnOnce(&mut Value)) -> ChordResult<()> {
        (self.guard)(ctx)?;
        let before = self.current()?;
        let mut draft = (*before).clone();
        f(&mut draft);
        self.publish_diff(&before, draft, false)
    }

    /// Replaces the value with the result of `f`. A returned value is always
    /// validated against the schema.
    pub fn change_to(&self, ctx: &Ctx, f: impl FnOnce(&Value) -> Value) -> ChordResult<()> {
        (self.guard)(ctx)?;
        let before = self.current()?;
        let next = f(&before);
        self.publish_diff(&before, next, true)
    }

    fn publish_diff(&self, before: &Shared, next: Value, always_validate: bool) -> ChordResult<()> {
        if always_validate && next != **before {
            assert_valid(
                "state",
                &format!("state {}", self.core.key),
                &self.schema.borrow(),
                &next,
            )?;
        }
        let ops = diff(before, &next);
        if ops.is_empty() {
            return Ok(());
        }
        self.publish(Rc::new(next), Published::Ops(ops), true)
    }

    /// Replaces the whole value. Subscribers get a structural diff when `diff`
    /// is true, otherwise a single `Replace` op.
    pub fn replace(&self, ctx: &Ctx, value: Value, diffed: bool) -> ChordResult<()> {
        (self.guard)(ctx)?;
        let before = self.current()?;
        let ops = if diffed {
            diff(&before, &value)
        } else {
            vec![Op::Replace(value.clone())]
        };
        if diffed && ops.is_empty() {
            return Ok(());
        }
        self.publish(Rc::new(value), Published::Ops(ops), true)
    }

    /// Installs a migrated value and its schema (reload commit). The caller
    /// validated the value and the derivations over it, so nothing is checked
    /// here. Subscribers receive a reset.
    pub fn reset(&self, value: Value, schema: Value) -> ChordResult<()> {
        *self.schema.borrow_mut() = schema;
        self.publish(Rc::new(value), Published::Reset, false)
    }

    /// Adopts this revision and every derived one, then queues all
    /// notifications (cell first, then derivations).
    fn publish(&self, value: Shared, kind: Published, validate: bool) -> ChordResult<()> {
        let candidates = {
            if validate {
                self.core
                    .validate(std::slice::from_ref(&*self.schema.borrow()), &value)?;
            }
            compute_dependents(&self.core, &value, validate)?
        };
        hold_publications(|| {
            *self.value.borrow_mut() = Some(Rc::clone(&value));
            self.core.fanout.emit(match kind {
                Published::Reset => StateEvent::Reset {
                    value: Rc::clone(&value),
                },
                Published::Ops(ops) => StateEvent::Ops {
                    ops,
                    value: Rc::clone(&value),
                },
            });
            for (derived, next) in candidates {
                derived.install(next);
            }
        });
        Ok(())
    }
}

enum Published {
    Ops(Vec<Op>),
    Reset,
}

impl Readable for Cell {
    fn value(&self) -> ChordResult<Shared> {
        self.current()
    }

    fn subscribe(&self, listener: ValueListener) -> Unsubscribe {
        match self.current() {
            Ok(current) => self.core.fanout.subscribe(listener, &current),
            Err(_) => self.core.fanout.subscribe(listener, &Rc::new(Value::Null)),
        }
    }

    fn events(&self, listener: EventListener) -> Unsubscribe {
        match self.current() {
            Ok(current) => self.core.fanout.events(listener, &current),
            Err(_) => self.core.fanout.events(listener, &Rc::new(Value::Null)),
        }
    }

    fn as_source(&self) -> Option<&SourceCore> {
        Some(&self.core)
    }
}

/// A derivation function: one value per source, in order.
pub type DeriveFn = Rc<dyn Fn(&[Shared]) -> ChordResult<Value>>;

/// A synchronous derivation. Sources are object cells/derivations (recomputed
/// atomically with the write) or other readables such as reference state
/// members (recomputed when they publish). Subscribers receive diffs.
pub struct Derived {
    core: SourceCore,
    sources: Vec<Rc<dyn Readable>>,
    func: DeriveFn,
    value: RefCell<Option<Shared>>,
    external: RefCell<Vec<Unsubscribe>>,
}

impl Derived {
    /// A derivation over `sources`; call [`Derived::attach`] to start it.
    pub fn new(
        key: &str,
        sources: Vec<Rc<dyn Readable>>,
        func: DeriveFn,
        options: SourceOptions,
    ) -> Rc<Self> {
        Rc::new(Self {
            core: SourceCore::new(key, options),
            sources,
            func,
            value: RefCell::new(None),
            external: RefCell::new(Vec::new()),
        })
    }

    /// The source plumbing (key, sequence, schemas).
    pub fn core(&self) -> &SourceCore {
        &self.core
    }

    /// The sources this derivation reads.
    pub fn sources(&self) -> &[Rc<dyn Readable>] {
        &self.sources
    }

    /// Computes the first value (or takes it from `precomputed`, a reload's
    /// validated dry run, keyed by sequence) and starts following the sources
    /// (at install, never inside a factory).
    pub fn attach(self: &Rc<Self>, precomputed: Option<&HashMap<u64, Shared>>) -> ChordResult<()> {
        let first = match precomputed.and_then(|map| map.get(&self.core.seq)) {
            Some(value) => Rc::clone(value),
            None => self.compute(&|source: &dyn Readable| source.value())?,
        };
        *self.value.borrow_mut() = Some(first);
        for source in &self.sources {
            match source.as_source() {
                Some(core) => core.dependents.borrow_mut().push(Rc::downgrade(self)),
                None => {
                    let this = Rc::downgrade(self);
                    let unsubscribe = source.subscribe(Rc::new(move |_| {
                        if let Some(this) = this.upgrade() {
                            this.refresh();
                        }
                    }));
                    self.external.borrow_mut().push(unsubscribe);
                }
            }
        }
        Ok(())
    }

    /// Stops following the sources.
    pub fn detach(self: &Rc<Self>) {
        for source in &self.sources {
            if let Some(core) = source.as_source() {
                core.dependents
                    .borrow_mut()
                    .retain(|weak| weak.upgrade().is_some_and(|d| !Rc::ptr_eq(&d, self)));
            }
        }
        for unsubscribe in self.external.borrow_mut().drain(..) {
            unsubscribe();
        }
    }

    fn compute(&self, read: &dyn Fn(&dyn Readable) -> ChordResult<Shared>) -> ChordResult<Shared> {
        let values: Vec<Shared> = self
            .sources
            .iter()
            .map(|source| read(source.as_ref()))
            .collect::<ChordResult<_>>()?;
        (self.func)(&values).map(Rc::new)
    }

    /// Recomputes and republishes, including dependents. Errors are reported
    /// (the source write already happened).
    pub fn refresh(self: &Rc<Self>) {
        let outcome = (|| {
            let next = self.compute(&|source: &dyn Readable| source.value())?;
            let dependents = compute_dependents(&self.core, &next, true)?;
            Ok::<_, ChordError>((next, dependents))
        })();
        match outcome {
            Ok((next, dependents)) => hold_publications(|| {
                self.install(next);
                for (derived, value) in dependents {
                    derived.install(value);
                }
            }),
            Err(error) => (self.core.options.report)(error),
        }
    }

    fn install(&self, next: Shared) {
        let before = self.value.borrow_mut().replace(Rc::clone(&next));
        let ops = match before {
            None => vec![Op::Replace((*next).clone())],
            Some(before) => diff(&before, &next),
        };
        if !ops.is_empty() {
            self.core.fanout.emit(StateEvent::Ops { ops, value: next });
        }
    }
}

impl Readable for Derived {
    fn value(&self) -> ChordResult<Shared> {
        self.value
            .borrow()
            .clone()
            .ok_or_else(|| not_ready(&format!("derive {} (not attached)", self.core.key)))
    }

    fn subscribe(&self, listener: ValueListener) -> Unsubscribe {
        let current = self
            .value
            .borrow()
            .clone()
            .unwrap_or_else(|| Rc::new(Value::Null));
        self.core.fanout.subscribe(listener, &current)
    }

    fn events(&self, listener: EventListener) -> Unsubscribe {
        let current = self
            .value
            .borrow()
            .clone()
            .unwrap_or_else(|| Rc::new(Value::Null));
        self.core.fanout.events(listener, &current)
    }

    /// Hydrated once every source is (a derivation over a remote member waits
    /// for its snapshot).
    fn hydration(&self) -> Option<Rc<dyn Hydration>> {
        let pending = unhydrated(&self.sources);
        if pending.is_empty() {
            return None;
        }
        Some(Rc::new(AllHydrated { pending }))
    }

    fn as_source(&self) -> Option<&SourceCore> {
        Some(&self.core)
    }
}

struct AllHydrated {
    pending: Vec<Rc<dyn Hydration>>,
}

impl Hydration for AllHydrated {
    fn hydrated(&self) -> bool {
        self.pending.iter().all(|hydration| hydration.hydrated())
    }

    fn when_hydrated(&self, done: Box<dyn FnOnce(ChordResult<()>)>) {
        let remaining = Rc::new(StdCell::new(self.pending.len()));
        let done = Rc::new(RefCell::new(Some(done)));
        for hydration in &self.pending {
            let remaining = Rc::clone(&remaining);
            let done = Rc::clone(&done);
            hydration.when_hydrated(Box::new(move |result| match result {
                Err(error) => {
                    if let Some(done) = done.borrow_mut().take() {
                        done(Err(error));
                    }
                }
                Ok(()) => {
                    remaining.set(remaining.get() - 1);
                    if remaining.get() == 0 {
                        if let Some(done) = done.borrow_mut().take() {
                            done(Ok(()));
                        }
                    }
                }
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ctx() -> Ctx {
        Ctx::detached("r", 1, Value::Null)
    }

    fn options(dev: bool) -> (SourceOptions, Rc<RefCell<Vec<ChordError>>>) {
        let reported = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&reported);
        (
            SourceOptions {
                dev,
                report: Rc::new(move |error| sink.borrow_mut().push(error)),
            },
            reported,
        )
    }

    fn allow() -> WriteGuard {
        Rc::new(|_| Ok(()))
    }

    fn number() -> Value {
        json!({"type": "number"})
    }

    fn cell(initial: Value, dev: bool) -> Rc<Cell> {
        Cell::new("n", number(), Some(initial), allow(), options(dev).0).unwrap()
    }

    fn recorder() -> (ValueListener, Rc<RefCell<Vec<Value>>>) {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        (
            Rc::new(move |v: &Shared| sink.borrow_mut().push((**v).clone())),
            seen,
        )
    }

    #[test]
    fn subscribers_get_the_current_value_then_every_change() {
        let cell = cell(json!(0), false);
        let (listener, seen) = recorder();
        let _keep = cell.subscribe(listener);
        cell.change_to(&ctx(), |n| json!(n.as_i64().unwrap() + 2))
            .unwrap();
        assert_eq!(*seen.borrow(), [json!(0), json!(2)]);
        assert_eq!(*cell.value().unwrap(), json!(2));
    }

    #[test]
    fn events_start_with_a_snapshot_then_ops() {
        let cell = Cell::new(
            "doc",
            json!({"type":"object"}),
            Some(json!({"a": 1})),
            allow(),
            options(false).0,
        )
        .unwrap();
        let log = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&log);
        let _keep = cell.events(Rc::new(move |event: &StateEvent| {
            sink.borrow_mut().push(match event {
                StateEvent::Snap { .. } => "snap".to_owned(),
                StateEvent::Ops { ops, .. } => format!("ops:{}", ops.len()),
                StateEvent::Reset { .. } => "reset".to_owned(),
            });
        }));
        cell.change(&ctx(), |draft| draft["a"] = json!(2)).unwrap();
        cell.change(&ctx(), |_| {}).unwrap(); // no change, nothing published
        cell.reset(json!({"a": 9}), json!({"type":"object"}))
            .unwrap();
        assert_eq!(*log.borrow(), ["snap", "ops:1", "reset"]);
    }

    #[test]
    fn a_returned_value_is_always_validated_but_drafts_only_in_dev() {
        let strict = cell(json!(0), false);
        let error = strict.change_to(&ctx(), |_| json!("x")).unwrap_err();
        assert_eq!(error.reason.as_deref(), Some("state"));
        assert_eq!(
            *strict.value().unwrap(),
            json!(0),
            "a refused write changes nothing"
        );

        let lax = cell(json!(0), false);
        lax.change(&ctx(), |draft| *draft = json!("x")).unwrap();
        let dev = cell(json!(0), true);
        assert!(dev.change(&ctx(), |draft| *draft = json!("x")).is_err());
    }

    #[test]
    fn the_write_guard_can_refuse() {
        let guard: WriteGuard = Rc::new(|_| {
            Err(ChordError::with_reason(
                ChordErrorCode::Invalid,
                "read_only",
                "no",
            ))
        });
        let cell = Cell::new("n", number(), Some(json!(0)), guard, options(false).0).unwrap();
        assert_eq!(
            cell.replace(&ctx(), json!(1), false)
                .unwrap_err()
                .reason
                .as_deref(),
            Some("read_only")
        );
    }

    #[test]
    fn a_cell_declared_with_init_is_not_ready_until_initialized() {
        let cell = Cell::new("n", number(), None, allow(), options(false).0).unwrap();
        assert_eq!(cell.value().unwrap_err().code, ChordErrorCode::NotReady);
        assert!(cell.change(&ctx(), |_| {}).is_err());
        cell.initialize(json!(5)).unwrap();
        assert_eq!(*cell.value().unwrap(), json!(5));
        assert!(cell.initialize(json!(6)).is_err());
        assert!(Cell::new("n", number(), Some(json!("bad")), allow(), options(false).0).is_err());
    }

    #[test]
    fn derivations_update_atomically_with_the_write() {
        let (opts, _) = options(false);
        let base = Cell::new("n", number(), Some(json!(1)), allow(), opts.clone()).unwrap();
        let double = Derived::new(
            "double",
            vec![base.clone() as Rc<dyn Readable>],
            Rc::new(|v| Ok(json!(v[0].as_i64().unwrap() * 2))),
            opts.clone(),
        );
        double.attach(None).unwrap();
        let plus = Derived::new(
            "plus",
            vec![double.clone() as Rc<dyn Readable>],
            Rc::new(|v| Ok(json!(v[0].as_i64().unwrap() + 1))),
            opts,
        );
        plus.attach(None).unwrap();
        assert_eq!(*plus.value().unwrap(), json!(3));

        let (listener, seen) = recorder();
        let _keep = plus.subscribe(listener);
        // Observers of the dependent see the cell's new revision already applied.
        let base_for_check = Rc::clone(&base);
        let consistent = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&consistent);
        let double_for_check = Rc::clone(&double);
        let _watch = double.subscribe(Rc::new(move |v: &Shared| {
            sink.borrow_mut().push((
                (**v).clone(),
                (*base_for_check.value().unwrap()).clone(),
                (*double_for_check.value().unwrap()).clone(),
            ));
        }));
        base.change_to(&ctx(), |_| json!(10)).unwrap();
        assert_eq!(*plus.value().unwrap(), json!(21));
        assert_eq!(*seen.borrow(), [json!(3), json!(21)]);
        assert_eq!(
            consistent.borrow().last().unwrap(),
            &(json!(20), json!(10), json!(20))
        );
    }

    #[test]
    fn a_derivation_that_fails_refuses_the_write() {
        let (opts, _) = options(false);
        let base = Cell::new("n", number(), Some(json!(1)), allow(), opts.clone()).unwrap();
        let guarded = Derived::new(
            "positive",
            vec![base.clone() as Rc<dyn Readable>],
            Rc::new(|v| {
                if v[0].as_i64().unwrap() < 0 {
                    Err(ChordError::new(ChordErrorCode::Invalid, "negative"))
                } else {
                    Ok((*v[0]).clone())
                }
            }),
            opts,
        );
        guarded.attach(None).unwrap();
        assert!(base.change_to(&ctx(), |_| json!(-1)).is_err());
        assert_eq!(*base.value().unwrap(), json!(1));
    }

    #[test]
    fn detached_derivations_stop_following() {
        let (opts, _) = options(false);
        let base = Cell::new("n", number(), Some(json!(1)), allow(), opts.clone()).unwrap();
        let copy = Derived::new(
            "copy",
            vec![base.clone() as Rc<dyn Readable>],
            Rc::new(|v| Ok((*v[0]).clone())),
            opts,
        );
        copy.attach(None).unwrap();
        copy.detach();
        base.change_to(&ctx(), |_| json!(2)).unwrap();
        assert_eq!(*copy.value().unwrap(), json!(1));
    }

    #[test]
    fn a_reentrant_write_does_not_overtake_the_one_being_published() {
        let cell = cell(json!(0), false);
        let (opts, _) = options(false);
        let _ = opts;
        let order = Rc::new(RefCell::new(Vec::new()));
        let writer = Rc::clone(&cell);
        let first = Rc::clone(&order);
        let _a = cell.subscribe(Rc::new(move |v: &Shared| {
            first.borrow_mut().push(("a", (**v).clone()));
            if **v == json!(1) {
                writer.change_to(&ctx(), |_| json!(2)).unwrap();
            }
        }));
        let second = Rc::clone(&order);
        let _b = cell.subscribe(Rc::new(move |v: &Shared| {
            second.borrow_mut().push(("b", (**v).clone()));
        }));
        order.borrow_mut().clear();
        cell.change_to(&ctx(), |_| json!(1)).unwrap();
        let seen_by_b: Vec<Value> = order
            .borrow()
            .iter()
            .filter(|(who, _)| *who == "b")
            .map(|(_, v)| v.clone())
            .collect();
        assert_eq!(seen_by_b, [json!(1), json!(2)]);
    }

    #[test]
    fn listener_panics_are_reported_not_thrown_at_the_writer() {
        let (opts, reported) = options(false);
        let cell = Cell::new("n", number(), Some(json!(0)), allow(), opts).unwrap();
        let armed = Rc::new(StdCell::new(false));
        let flag = Rc::clone(&armed);
        let _keep = cell.subscribe(Rc::new(move |_| {
            if flag.get() {
                panic!("listener failure");
            }
        }));
        armed.set(true);
        cell.change_to(&ctx(), |_| json!(1)).unwrap();
        assert_eq!(reported.borrow().len(), 1);
        assert_eq!(*cell.value().unwrap(), json!(1));
    }

    #[test]
    fn unsubscribed_listeners_are_skipped() {
        let cell = cell(json!(0), false);
        let (listener, seen) = recorder();
        let unsubscribe = cell.subscribe(listener);
        unsubscribe();
        cell.change_to(&ctx(), |_| json!(1)).unwrap();
        assert_eq!(*seen.borrow(), [json!(0)]);
    }
}
