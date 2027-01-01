//! What a factory declares through `self` besides state cells — port of
//! `packages/chord/src/declare.ts`: the shapes of resources and listeners.

use std::any::Any;
use std::rc::Rc;

use futures::future::LocalBoxFuture;
use serde_json::Value;

use super::errors::ChordResult;
use super::sched::{CancelToken, Remove};
use super::types::Readable;

/// An event source: something a listener subscribes to.
pub trait Subscribable {
    /// Calls `listener` with every event; the returned function stops it.
    fn subscribe(&self, listener: Rc<dyn Fn(Value)>) -> Remove;
}

/// A value an object opened (a database, a watch, a socket).
pub type ResourceValue = Rc<dyn Any>;

/// Opens a resource. An open that completes after the token aborted is closed
/// at once by the caller.
pub type OpenFn = Rc<dyn Fn(CancelToken) -> LocalBoxFuture<'static, ChordResult<ResourceValue>>>;

/// Closes an opened value.
pub type CloseFn = Rc<dyn Fn(ResourceValue) -> LocalBoxFuture<'static, ChordResult<()>>>;

/// What a resource depends on: a reference or a resource of the same object.
#[derive(Clone)]
pub enum Dep {
    /// A reference of this object.
    Ref(Rc<dyn super::object::Reference>),
    /// Another resource of this object.
    Resource(super::object::ResourceHandle),
}

/// `self.resource(name, declaration)`: something the object opens and later
/// closes.
#[derive(Clone)]
pub struct ResourceDeclaration {
    /// Bump to replace the resource at the next reload (a native value has no
    /// schema to detect a change).
    pub version: i64,
    /// References or resources that must be live/open first. A change replaces
    /// the resource.
    pub deps: Vec<Dep>,
    /// Exclusive resources are replaced at the gate: old closed before new
    /// opened.
    pub exclusive: bool,
    /// Opens the resource.
    pub open: OpenFn,
    /// Closes it.
    pub close: Option<CloseFn>,
}

/// What `select` is applied to.
pub enum SelectInput {
    /// The opened value of a resource.
    Resource(ResourceValue),
    /// The source itself.
    Source(ListenSource),
}

/// Chooses the subscribable to listen to.
pub type SelectFn = Rc<dyn Fn(SelectInput) -> ChordResult<ListenTarget>>;

/// `select` with the identity that keeps a subscription across reloads.
///
/// TypeScript compares the source text of two `select` functions; closures
/// cannot be compared in Rust, so the caller names the selector: a reload keeps
/// the subscription while the id is unchanged.
#[derive(Clone)]
pub struct Select {
    /// Identity across reloads.
    pub id: String,
    /// The selector.
    pub func: SelectFn,
}

/// What a listener may be declared on.
#[derive(Clone)]
pub enum ListenSource {
    /// A readable (cell, derivation, reference state member): delivers its
    /// current value, then every new value.
    Readable(Rc<dyn Readable>),
    /// A resource whose value is selected or is itself an event source.
    Resource(super::object::ResourceHandle),
    /// An event source: delivers its events.
    Events(Rc<dyn Subscribable>),
}

/// What a listener ends up subscribed to.
#[derive(Clone)]
pub enum ListenTarget {
    /// A readable.
    Readable(Rc<dyn Readable>),
    /// An event source.
    Events(Rc<dyn Subscribable>),
}

/// A listener's handler: runs in a fresh root per event.
pub type ListenerFn =
    Rc<dyn Fn(Value, super::object::Ctx) -> LocalBoxFuture<'static, ChordResult<()>>>;

/// A listener as `self.on` declares it.
#[derive(Clone)]
pub struct ListenerDecl {
    /// What it listens to.
    pub source: ListenSource,
    /// Optional selector.
    pub select: Option<Select>,
    /// The handler.
    pub func: ListenerFn,
}
