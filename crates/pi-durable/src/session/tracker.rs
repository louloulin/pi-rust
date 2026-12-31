//! Revision tracker of one loaded document: the Rust counterpart of Chord's `track()` / `beginChange()` /
//! `prepare()` / `adopt()` as the Session uses them.
//!
//! Chord's TypeScript tracker hands out a `Proxy` draft and records which paths were touched. Rust has no
//! property-access trap, so a [`DocDraft`] is a mutable copy of the value and `prepare()` reconstructs the
//! operation batch with [`pi_chord::delta::diff`] (the same reconstruction `pi_chord::delta::Tracker`
//! documents). Cost: `begin_change()` copies the document and `prepare()` diffs it, O(document) rather than
//! O(change). Semantics are unchanged: ops are exact (empty iff the value is deeply equal), published values
//! are immutable `Arc<Value>`s shared by every observer, and adoption is an infallible pointer swap.

use std::sync::Arc;

use parking_lot::Mutex;
use pi_chord::delta::{diff, Op};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::types::JsonObject;

/// Largest batch kept as operations; beyond it the whole value is replaced (Chord's `MAX_DELTA_OPERATIONS`).
pub const MAX_DELTA_OPERATIONS: usize = 4_096;

/// Immutable revision holder of one document value; a [`Change`] is begun against its current revision.
pub struct TrackedDoc {
    state: Mutex<TrackedState>,
}

struct TrackedState {
    value: Arc<Value>,
    revision: u64,
}

impl TrackedDoc {
    /// Track `value`, which must be a JSON object.
    pub fn new(value: JsonObject) -> Arc<Self> {
        Arc::new(TrackedDoc {
            state: Mutex::new(TrackedState {
                value: Arc::new(Value::Object(value)),
                revision: 0,
            }),
        })
    }

    /// The current immutable value (always a JSON object).
    pub fn value(&self) -> Arc<Value> {
        self.state.lock().value.clone()
    }

    /// The current revision number.
    pub fn revision(&self) -> u64 {
        self.state.lock().revision
    }

    /// Begin a change: a mutable draft over a copy of the current value.
    pub fn begin_change(self: &Arc<Self>) -> Change {
        let (base, base_revision) = {
            let state = self.state.lock();
            (state.value.clone(), state.revision)
        };
        let draft = match &*base {
            Value::Object(map) => map.clone(),
            _ => JsonObject::new(),
        };
        Change {
            tracker: self.clone(),
            base,
            base_revision,
            cell: Arc::new(DraftCell {
                state: Mutex::new(DraftState::Open(draft)),
            }),
            settled: false,
        }
    }

    /// Adopt a prepared change by swapping the value pointer. Rejects a stale or foreign change.
    pub fn adopt(self: &Arc<Self>, prepared: Prepared) -> Result<()> {
        if !Arc::ptr_eq(&prepared.tracker, self) {
            return Err(Error::msg("Prepared change belongs to a different tracker"));
        }
        let mut state = self.state.lock();
        if prepared.base_revision != state.revision || !Arc::ptr_eq(&state.value, &prepared.base) {
            return Err(Error::msg("Prepared change is stale"));
        }
        state.value = prepared.value;
        state.revision += 1;
        Ok(())
    }
}

enum DraftState {
    Open(JsonObject),
    Revoked,
}

struct DraftCell {
    state: Mutex<DraftState>,
}

/// A mutable transaction-scoped view of a document value (`Draft<T>`). Cheap to clone; every clone refers
/// to the same draft. Using it after the transaction settled fails.
#[derive(Clone)]
pub struct DocDraft {
    cell: Arc<DraftCell>,
}

impl std::fmt::Debug for DocDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DocDraft")
    }
}

impl DocDraft {
    /// Whether both handles refer to the same draft (the JS `===` on two `Draft` objects).
    pub fn same_draft(&self, other: &DocDraft) -> bool {
        Arc::ptr_eq(&self.cell, &other.cell)
    }

    /// Read the draft.
    pub fn read<R>(&self, read: impl FnOnce(&JsonObject) -> R) -> Result<R> {
        match &*self.cell.state.lock() {
            DraftState::Open(value) => Ok(read(value)),
            DraftState::Revoked => Err(Error::type_error("Cannot use a settled overlay")),
        }
    }

    /// Mutate the draft. The closure must not call back into the transaction.
    pub fn update<R>(&self, update: impl FnOnce(&mut JsonObject) -> R) -> Result<R> {
        match &mut *self.cell.state.lock() {
            DraftState::Open(value) => Ok(update(value)),
            DraftState::Revoked => Err(Error::type_error("Cannot use a settled overlay")),
        }
    }

    /// A copy of the current draft value.
    pub fn get(&self) -> Result<JsonObject> {
        self.read(JsonObject::clone)
    }

    /// Replace the whole draft value.
    pub fn replace(&self, value: JsonObject) -> Result<()> {
        self.update(|current| *current = value)
    }

    /// Set one top-level property.
    pub fn set(&self, key: impl Into<String>, value: impl Into<Value>) -> Result<()> {
        let key = key.into();
        let value = value.into();
        self.update(|current| {
            current.insert(key, value);
        })
    }

    /// Read one top-level property (cloned).
    pub fn field(&self, key: &str) -> Result<Option<Value>> {
        self.read(|current| current.get(key).cloned())
    }
}

/// One open change against a tracked document.
pub struct Change {
    tracker: Arc<TrackedDoc>,
    base: Arc<Value>,
    base_revision: u64,
    cell: Arc<DraftCell>,
    settled: bool,
}

/// A prepared change: the exact new value and the operations that produce it from `base`.
pub struct Prepared {
    tracker: Arc<TrackedDoc>,
    /// The value the change started from.
    pub base: Arc<Value>,
    /// The new immutable value.
    pub value: Arc<Value>,
    /// The operations that turn `base` into `value`; empty iff they are deeply equal.
    pub ops: Vec<Op>,
    /// Revision the change started from.
    pub base_revision: u64,
}

impl Change {
    /// The draft handle.
    pub fn draft(&self) -> DocDraft {
        DocDraft {
            cell: self.cell.clone(),
        }
    }

    /// Revoke the draft and compute the exact batch.
    pub fn prepare(&mut self) -> Result<Prepared> {
        if self.settled {
            return Err(Error::msg("Change has already been settled"));
        }
        self.settled = true;
        let value = match std::mem::replace(&mut *self.cell.state.lock(), DraftState::Revoked) {
            DraftState::Open(value) => Value::Object(value),
            DraftState::Revoked => return Err(Error::type_error("Cannot use a settled overlay")),
        };
        let mut ops = diff(&self.base, &value);
        if ops.len() > MAX_DELTA_OPERATIONS {
            ops = vec![Op::Replace(value.clone())];
        }
        Ok(Prepared {
            tracker: self.tracker.clone(),
            base: self.base.clone(),
            value: Arc::new(value),
            ops,
            base_revision: self.base_revision,
        })
    }

    /// Revoke the draft and discard it.
    pub fn abort(&mut self) {
        self.settled = true;
        *self.cell.state.lock() = DraftState::Revoked;
    }
}
