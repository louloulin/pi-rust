//! Shared vocabulary of the runtime — port of `packages/chord/src/types.ts`.
//!
//! The runtime is single-threaded per host, like the JavaScript event loop it
//! comes from ([`super::publish`] keeps one queue per thread), so readables are
//! `Rc` handles and values are shared `Rc<Value>` that are immutable by
//! contract.

use std::rc::Rc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::errors::{ChordError, ChordResult};
use crate::delta::op::Op;

/// A shared immutable JSON value.
pub type Shared = Rc<Value>;

/// One delivery of a state stream.
#[derive(Clone, Debug)]
pub enum StateEvent {
    /// The current value, delivered on subscribing.
    Snap {
        /// The value.
        value: Shared,
    },
    /// Delta operations that turn the previous value into `value`.
    Ops {
        /// The operations.
        ops: Vec<Op>,
        /// The value after applying them.
        value: Shared,
    },
    /// The value was replaced after a migration or rebind.
    Reset {
        /// The new value.
        value: Shared,
    },
}

impl StateEvent {
    /// The value after this event.
    pub fn value(&self) -> &Shared {
        match self {
            Self::Snap { value } | Self::Ops { value, .. } | Self::Reset { value } => value,
        }
    }
}

/// Stops a subscription when called.
pub type Unsubscribe = Box<dyn FnOnce()>;

/// Value listener.
pub type ValueListener = Rc<dyn Fn(&Shared)>;

/// Event listener.
pub type EventListener = Rc<dyn Fn(&StateEvent)>;

/// Whether a state source has its value: a remote reference's member before
/// its first snapshot has none, and neither has anything derived from or
/// forwarding it. Sources without hydration always have their value.
pub trait Hydration {
    /// True once the value is there.
    fn hydrated(&self) -> bool;
    /// Calls `done` once hydrated, or with an error if the source ends first.
    /// Calls it at once when already hydrated.
    fn when_hydrated(&self, done: Box<dyn FnOnce(ChordResult<()>)>);
}

/// A readable state source: a cell, a derivation, or a reference's state
/// member. Values are immutable by contract.
pub trait Readable {
    /// The current value; `not_ready` before it exists.
    fn value(&self) -> ChordResult<Shared>;
    /// Called with the current value immediately, then with every new value.
    fn subscribe(&self, listener: ValueListener) -> Unsubscribe;
    /// A snapshot immediately, then ops, or a reset after a migration.
    fn events(&self, listener: EventListener) -> Unsubscribe;
    /// The hydration of this readable, or `None` for a source that always has
    /// its value.
    fn hydration(&self) -> Option<Rc<dyn Hydration>> {
        None
    }
    /// The object-owned source behind this readable, when it is one. Sources
    /// recompute their dependents atomically with a write.
    fn as_source(&self) -> Option<&super::cell::SourceCore> {
        None
    }
}

/// The lifecycle of a reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefStatus {
    /// Not live yet, or live again after a link reconnect.
    Loading,
    /// Live, with its state.
    Live,
    /// Released by its holder.
    Released,
    /// Ended; see the error.
    Gone,
}

/// What a reference knows about its provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shape {
    /// Active variant.
    pub variant: Option<String>,
    /// Member names.
    pub members: Vec<String>,
    /// Fingerprint of the provider contract.
    pub contract: String,
}

/// Options of `get`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GetOptions {
    /// Principal the object is created for. Defaults to the host's own.
    pub principal: Option<Value>,
    /// `Some(false)`: a method-only reference, with no state.
    pub state: Option<bool>,
}

/// Thrown by placeholders used before activation finished.
pub fn not_ready(what: &str) -> ChordError {
    ChordError::new(
        super::errors::ChordErrorCode::NotReady,
        format!("{what} is not ready"),
    )
}
