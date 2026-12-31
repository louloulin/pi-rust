//! Registry declarations — the data half of `packages/chord/src/registry.ts`.
//!
//! A registry is a named table objects contribute to by key. The live table
//! views (`RegistryView`) belong to the host and arrive with it.

use std::any::Any;
use std::rc::Rc;

/// What happens when two objects register one key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RegistryConflict {
    /// Reject the second registration (`invalid/registry_conflict`).
    #[default]
    Error,
    /// Keep the later registration.
    Last,
}

/// A named registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registry {
    /// Registry name.
    pub name: String,
    /// Conflict policy.
    pub conflict: RegistryConflict,
}

/// `defineRegistry(name, { conflict })`.
pub fn define_registry(name: impl Into<String>, conflict: RegistryConflict) -> Registry {
    Registry {
        name: name.into(),
        conflict,
    }
}

/// One contribution of an object to a registry.
#[derive(Clone)]
pub struct Registration {
    /// Target registry.
    pub registry: Registry,
    /// Table key.
    pub key: String,
    /// Contributed value.
    pub value: Rc<dyn Any>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_defaults_to_error() {
        assert_eq!(
            define_registry("tools", RegistryConflict::default()).conflict,
            RegistryConflict::Error
        );
    }
}
