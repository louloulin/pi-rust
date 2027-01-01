//! What a type is served as — the declarative half of
//! `packages/chord/src/object.ts`: services, implementations, and the
//! declarations one factory run makes.

use std::any::Any;
use std::collections::BTreeMap;
use std::rc::Rc;

use futures::future::LocalBoxFuture;
use serde_json::Value;

use super::cell::{Cell, Derived};
use super::contract::{Accepts, Contract, MemberDescription, Scope, LOCAL_VARIANT};
use super::declare::{ListenerDecl, ResourceDeclaration};
use super::errors::{invalid, ChordResult};
use super::object::{Ctx, Reference, ResourceHandle, SelfDecl};
use super::registry::Registration;
use super::schema::normalize;
use super::types::Readable;

/// Insertion-ordered map keyed by name: declarations keep the order they were
/// made in (tasks start, registrations apply, in that order).
#[derive(Clone)]
pub struct OrderedMap<T>(Vec<(String, T)>);

impl<T> Default for OrderedMap<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> OrderedMap<T> {
    /// The value under `key`.
    pub fn get(&self, key: &str) -> Option<&T> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Whether `key` is present.
    pub fn contains_key(&self, key: &str) -> bool {
        self.0.iter().any(|(k, _)| k == key)
    }

    /// Sets `key`, keeping its position when it exists.
    pub fn insert(&mut self, key: String, value: T) {
        match self.0.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => self.0.push((key, value)),
        }
    }

    /// Entries in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &T)> {
        self.0.iter().map(|(k, v)| (k, v))
    }

    /// Keys in insertion order.
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.iter().map(|(k, _)| k)
    }

    /// Values in insertion order.
    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.0.iter().map(|(_, v)| v)
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A method's implementation: arguments (`Null` when it takes none) and the
/// call's context in, the result out (`Null` for void).
pub type MethodFn = Rc<dyn Fn(Value, Ctx) -> LocalBoxFuture<'static, ChordResult<Value>>>;

/// One member of an implementation.
#[derive(Clone)]
pub enum ImplMember {
    /// A method.
    Method(MethodFn),
    /// A state source: a cell, a derivation, or a held object's state member.
    State(Rc<dyn Readable>),
    /// A native in-process object (local contracts only).
    Opaque(Rc<dyn Any>),
    /// A member backed by one of this object's resources: references read the
    /// resource's value once the object is live.
    Exposed(ResourceHandle),
}

/// What a factory returns for a contract.
#[derive(Clone, Default)]
pub struct Implementation {
    /// The variant of a remote type; `None` for local types.
    pub variant: Option<String>,
    /// Members by name.
    pub members: BTreeMap<String, ImplMember>,
}

/// How long objects of a type live.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Lifetime {
    /// Created at the first `get` of an address, disposed after the last
    /// reference is released (plus `linger`).
    #[default]
    Referenced,
    /// One object, created when its facet loads and kept until the host closes
    /// or a reload removes its facet.
    Host,
}

/// `serve` options.
#[derive(Clone, Default)]
pub struct ServeOptions {
    /// Lifetime of the type's objects.
    pub lifetime: Lifetime,
    /// Milliseconds an object stays alive after its last reference is
    /// released. Not for `Lifetime::Host`.
    pub linger: Option<f64>,
    /// Adapters for consumers built against older contract versions.
    pub accepts: Option<Accepts>,
}

/// A type's factory: `(input, principal, self) -> implementation`. Runs
/// synchronously.
pub type Factory = Rc<dyn Fn(&Value, &Value, &mut SelfDecl) -> ChordResult<Implementation>>;

/// A contract with the code that serves it.
pub struct Service {
    /// The contract.
    pub contract: Rc<Contract>,
    /// The factory.
    pub factory: Factory,
    /// Serve options.
    pub options: ServeOptions,
    /// The facet that served it (empty for `host.serve`).
    pub facet: String,
}

impl Service {
    /// Builds a service, refusing lifetimes the type cannot have.
    pub fn new(
        contract: Rc<Contract>,
        factory: Factory,
        options: ServeOptions,
        facet: &str,
    ) -> Result<Self, super::contract::DefinitionError> {
        check_lifetime(&contract, &options)?;
        Ok(Self {
            contract,
            factory,
            options,
            facet: facet.to_owned(),
        })
    }

    /// Whether objects of this service have `Lifetime::Host`.
    pub fn host_lifetime(&self) -> bool {
        self.options.lifetime == Lifetime::Host
    }
}

fn check_lifetime(
    contract: &Contract,
    options: &ServeOptions,
) -> Result<(), super::contract::DefinitionError> {
    let fail = |message: String| super::contract::DefinitionError(message);
    if options.lifetime != Lifetime::Host {
        return Ok(());
    }
    if contract.scope != Scope::Local {
        return Err(fail(format!(
            "{}: lifetime \"host\" needs a local type (remote types are referenced)",
            contract.name
        )));
    }
    if options.linger.is_some() {
        return Err(fail(format!(
            "{}: an object of lifetime \"host\" does not linger (it lives as long as the host)",
            contract.name
        )));
    }
    if normalize(&contract.input, &serde_json::json!({}), "input").is_err() {
        return Err(fail(format!(
            "{}: lifetime \"host\" needs an input that accepts {{}} (the object's one address)",
            contract.name
        )));
    }
    Ok(())
}

/// A task: long-running work of the live object.
pub type TaskFn = Rc<dyn Fn(Ctx) -> LocalBoxFuture<'static, ChordResult<()>>>;

/// Migrates a cell's value from an older version.
pub type MigrateFn = Rc<dyn Fn(&Value, i64) -> ChordResult<Value>>;

/// Fills a cell from its source before the object goes live.
pub type InitFn = Rc<dyn Fn(Ctx) -> LocalBoxFuture<'static, ChordResult<Value>>>;

/// Everything one factory run declared, by kind and key.
#[derive(Default, Clone)]
pub struct Decls {
    /// State cells.
    pub cells: OrderedMap<Rc<Cell>>,
    /// Cell schemas.
    pub cell_schemas: OrderedMap<Value>,
    /// Cell versions.
    pub cell_versions: OrderedMap<i64>,
    /// Cell migrations.
    pub cell_migrations: OrderedMap<MigrateFn>,
    /// References the object holds, by address.
    pub refs: OrderedMap<Rc<dyn Reference>>,
    /// Resources.
    pub resources: OrderedMap<ResourceHandle>,
    /// Resources this run kept from the previous one, with this run's
    /// declarations (adopted at commit).
    pub adopted: Vec<(ResourceHandle, ResourceDeclaration)>,
    /// Listeners.
    pub listeners: OrderedMap<ListenerDecl>,
    /// By position (`#0`, `#1`, ...): tasks have no names.
    pub tasks: OrderedMap<TaskFn>,
    /// By position: derivations have no names and are new at every run.
    pub derives: OrderedMap<Rc<Derived>>,
    /// Registry contributions.
    pub registrations: OrderedMap<Registration>,
}

/// What one factory run created and must undo if it is abandoned.
#[derive(Default)]
pub struct Created {
    /// References it created.
    pub refs: Vec<Rc<dyn Reference>>,
    /// Resources it created.
    pub resources: Vec<ResourceHandle>,
    /// Derivations it created.
    pub derives: Vec<Rc<Derived>>,
    /// Cells it created with `init`, which fills them before they are used.
    pub inits: Vec<(Rc<Cell>, InitFn)>,
}

/// One factory run: its implementation, declarations and what it created.
pub struct Run {
    /// What the factory returned.
    pub implementation: Rc<Implementation>,
    /// Its declarations.
    pub decls: Rc<std::cell::RefCell<Decls>>,
    /// What it created.
    pub created: Created,
}

/// An implementation installed for one code version.
#[derive(Clone)]
pub struct Installed {
    /// The code version.
    pub code_version: u64,
    /// The service.
    pub service: Rc<Service>,
    /// The implementation.
    pub implementation: Rc<Implementation>,
    /// Its declarations.
    pub decls: Rc<std::cell::RefCell<Decls>>,
}

/// Fails with `invalid/implementation` unless `implementation` has what the
/// contract describes.
pub fn validate_implementation(
    service: &Service,
    implementation: &Implementation,
) -> ChordResult<()> {
    let contract = &service.contract;
    let fail = |message: String| {
        Err(invalid(
            "implementation",
            format!("{}: {message}", contract.name),
            None,
        ))
    };
    let members: BTreeMap<String, MemberDescription>;
    if contract.scope == Scope::Remote {
        let Some(variant) = &implementation.variant else {
            return fail("unknown variant undefined".into());
        };
        let Some(described) = contract.description.variants.get(variant) else {
            return fail(format!("unknown variant {variant}"));
        };
        members = described.clone();
        for key in implementation.members.keys() {
            if !members.contains_key(key) {
                return fail(format!("{key} is not in variant {variant}"));
            }
        }
    } else {
        members = contract
            .description
            .variants
            .get(LOCAL_VARIANT)
            .cloned()
            .unwrap_or_default();
    }
    for (name, description) in &members {
        let value = implementation.members.get(name);
        match (description, value) {
            (MemberDescription::Method { .. }, Some(ImplMember::Method(_))) => {}
            (MemberDescription::Method { .. }, _) => {
                return fail(format!("{name} must be a method"))
            }
            (MemberDescription::State { .. }, Some(ImplMember::State(_))) => {}
            (MemberDescription::State { .. }, _) => {
                return fail(format!(
                    "{name} must be a cell, a derivation or a held object's state member"
                ))
            }
            (MemberDescription::Opaque { .. }, None) => return fail(format!("{name} is missing")),
            (MemberDescription::Opaque { .. }, Some(_)) => {}
        }
    }
    Ok(())
}

/// The address of a source's plumbing, to match sources by identity.
pub fn source_key(readable: &dyn Readable) -> Option<usize> {
    readable
        .as_source()
        .map(|core| core as *const super::cell::SourceCore as usize)
}

/// The remote state-member schemas an implementation exposes, by source.
pub fn member_schemas(service: &Service, implementation: &Implementation) -> Vec<(usize, Value)> {
    let contract = &service.contract;
    if contract.scope != Scope::Remote {
        return Vec::new();
    }
    let variant = implementation.variant.clone().unwrap_or_default();
    let Some(members) = contract.description.variants.get(&variant) else {
        return Vec::new();
    };
    let mut schemas = Vec::new();
    for (name, description) in members {
        let MemberDescription::State { schema } = description else {
            continue;
        };
        if let Some(ImplMember::State(source)) = implementation.members.get(name) {
            if let Some(key) = source_key(source.as_ref()) {
                schemas.push((key, schema.clone()));
            }
        }
    }
    schemas
}
