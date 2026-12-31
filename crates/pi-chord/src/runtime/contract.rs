//! Contracts — port of `packages/chord/src/contract.ts`.
//!
//! A contract is a runtime value: a name, a version, an input schema and a set
//! of members (state schemas, methods, opaque native handles) grouped in
//! variants. Its [`Description`] is what travels over links and what the
//! fingerprint is computed from, so the JSON shape and [`canonical_json`] must
//! match the TypeScript runtime for hosts of both languages to bind.
//!
//! The TypeScript static types (`Ref`, `ImplementationOf`, ...) have no Rust
//! counterpart: members are dynamic and validated against their schemas.

use std::collections::BTreeMap;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use super::errors::{invalid, ChordError, ChordErrorCode, ChordResult};
use super::schema::{canonical_json, fits, hash64};
use super::service::Implementation;

/// A contract definition mistake (upstream throws `TypeError`).
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct DefinitionError(pub String);

fn definition(message: impl Into<String>) -> DefinitionError {
    DefinitionError(message.into())
}

/// Names a reference uses itself; members may not use them.
pub const RESERVED_MEMBERS: [&str; 10] = [
    "variant", "status", "ready", "shape", "error", "onShape", "onStatus", "release", "then",
    "contract",
];

/// Local contracts have one unnamed variant.
pub const LOCAL_VARIANT: &str = "";

/// A method's arguments and result schemas; `None`: takes no arguments, or
/// returns nothing (void).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MethodSpec {
    /// Argument schema.
    pub args: Option<Value>,
    /// Result schema.
    pub result: Option<Value>,
}

/// `method()`.
pub fn method() -> MethodSpec {
    MethodSpec::default()
}

/// `method(args)`.
pub fn method_with_args(args: Value) -> MethodSpec {
    MethodSpec {
        args: Some(args),
        result: None,
    }
}

/// `method(args, result)` / `method(undefined, result)`.
pub fn method_returning(args: Option<Value>, result: Value) -> MethodSpec {
    MethodSpec {
        args,
        result: Some(result),
    }
}

/// A member of a contract definition.
#[derive(Clone, Debug, PartialEq)]
pub enum Member {
    /// A method.
    Method(MethodSpec),
    /// A native in-process object identified by `name@version` (local only).
    Opaque(String),
    /// A state member described by its schema.
    State(Value),
}

/// `opaque(id)`: the id must be `name@version`.
pub fn opaque(id: &str) -> Result<Member, DefinitionError> {
    let valid = id.rsplit_once('@').is_some_and(|(name, version)| {
        !name.is_empty()
            && !name.chars().any(char::is_whitespace)
            && !name.contains('@')
            && !version.is_empty()
            && version.bytes().all(|b| b.is_ascii_digit())
    });
    if valid {
        Ok(Member::Opaque(id.to_owned()))
    } else {
        Err(definition(format!("opaque id must be name@version: {id}")))
    }
}

/// A member as it appears in a description.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum MemberDescription {
    /// A method; absent `args`: takes none; absent `result`: returns nothing.
    Method {
        /// Argument schema.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<Value>,
        /// Result schema.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
    },
    /// A state member.
    State {
        /// The member's schema.
        schema: Value,
    },
    /// An opaque native handle.
    Opaque {
        /// `name@version`.
        id: String,
    },
}

/// Where objects of a remote type live: one named host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostNamed {
    /// Host name.
    pub name: String,
}

/// Where objects of a remote type live: the host `prefix` + the input's string
/// field `key`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostFamily {
    /// Host-name prefix.
    pub prefix: String,
    /// Input field whose value completes the host name.
    pub key: String,
}

/// A remote type's placement: data only, so a description carries it and every
/// host can check it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Placement {
    /// One named host.
    Named(HostNamed),
    /// A family of hosts.
    Family(HostFamily),
}

/// `hostNamed("server")`.
pub fn host_named(name: &str) -> Result<Placement, DefinitionError> {
    if name.is_empty() {
        return Err(definition("hostNamed needs a host name"));
    }
    Ok(Placement::Named(HostNamed { name: name.into() }))
}

/// `hostFamily("session:", "session")`.
pub fn host_family(prefix: &str, key: &str) -> Result<Placement, DefinitionError> {
    if prefix.is_empty() {
        return Err(definition("hostFamily needs a host-name prefix"));
    }
    if key.is_empty() {
        return Err(definition("hostFamily needs an input field name"));
    }
    Ok(Placement::Family(HostFamily {
        prefix: prefix.into(),
        key: key.into(),
    }))
}

impl Placement {
    fn is_valid(&self) -> bool {
        match self {
            Self::Named(named) => !named.name.is_empty(),
            Self::Family(family) => !family.prefix.is_empty() && !family.key.is_empty(),
        }
    }

    /// Whether the host named `host_name` may serve a type of this placement.
    pub fn placed_on(&self, host_name: &str) -> bool {
        match self {
            Self::Named(named) => named.name == host_name,
            Self::Family(family) => {
                host_name.starts_with(&family.prefix) && host_name.len() > family.prefix.len()
            }
        }
    }

    /// Human-readable placement for messages.
    pub fn text(&self) -> String {
        match self {
            Self::Named(named) => named.name.clone(),
            Self::Family(family) => format!("{}<{}>", family.prefix, family.key),
        }
    }
}

/// The host an object of `placement` with this (normalized) input lives on.
/// Fails with `invalid/placement`.
pub fn resolve_host(type_name: &str, placement: &Placement, input: &Value) -> ChordResult<String> {
    match placement {
        Placement::Named(named) => Ok(named.name.clone()),
        Placement::Family(family) => match input.get(&family.key) {
            Some(Value::String(value)) if !value.is_empty() => {
                Ok(format!("{}{value}", family.prefix))
            }
            _ => Err(invalid(
                "placement",
                format!("{type_name}: input field {} names no host", family.key),
                None,
            )),
        },
    }
}

/// One variant of a remote type.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VariantDef {
    /// State members by name.
    pub state: BTreeMap<String, Value>,
    /// Methods by name.
    pub methods: BTreeMap<String, MethodSpec>,
}

/// A remote contract definition.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteDef {
    /// Positive contract version.
    pub version: u64,
    /// Input schema.
    pub input: Value,
    /// Where its objects live. Part of the contract (and its fingerprint).
    pub host: Placement,
    /// Variants by name; at least one.
    pub variants: BTreeMap<String, VariantDef>,
}

/// A local contract definition.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalDef {
    /// Positive contract version.
    pub version: u64,
    /// Input schema.
    pub input: Value,
    /// Members by name.
    pub members: BTreeMap<String, Member>,
}

/// Whether a contract lives on one host or travels between hosts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Served across links.
    Remote,
    /// In-process only.
    Local,
}

/// A contract description: what travels as a reference's contract token.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Description {
    /// Type name.
    pub name: String,
    /// Remote or local.
    pub scope: Scope,
    /// Contract version.
    pub version: u64,
    /// Input schema.
    pub input: Value,
    /// Remote types only (required there): where their objects live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<Placement>,
    /// Members by variant, then name.
    pub variants: BTreeMap<String, BTreeMap<String, MemberDescription>>,
}

impl Description {
    /// The description as a JSON value (what the wire and the fingerprint see).
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// A contract token: a description plus its fingerprint.
#[derive(Clone, Debug, PartialEq)]
pub struct Contract {
    /// Type name.
    pub name: String,
    /// Contract version.
    pub version: u64,
    /// Remote or local.
    pub scope: Scope,
    /// Input schema.
    pub input: Value,
    /// The transferable description.
    pub description: Description,
    /// `hash64` of the canonical description.
    pub fingerprint: String,
}

impl Contract {
    fn finish(description: Description) -> Self {
        let fingerprint = hash64(&canonical_json(&description.to_value()));
        Self {
            name: description.name.clone(),
            version: description.version,
            scope: description.scope,
            input: description.input.clone(),
            description,
            fingerprint,
        }
    }
}

fn describe_member(
    name: &str,
    member: &Member,
    scope: Scope,
) -> Result<MemberDescription, DefinitionError> {
    if RESERVED_MEMBERS.contains(&name) {
        return Err(definition(format!("member name is reserved: {name}")));
    }
    Ok(match member {
        Member::Method(spec) => MemberDescription::Method {
            args: spec.args.clone(),
            result: spec.result.clone(),
        },
        Member::Opaque(id) => {
            if scope == Scope::Remote {
                return Err(definition(format!(
                    "remote contracts cannot expose opaque members: {name}"
                )));
            }
            MemberDescription::Opaque { id: id.clone() }
        }
        Member::State(schema) => MemberDescription::State {
            schema: schema.clone(),
        },
    })
}

fn check_header(name: &str, version: u64) -> Result<(), DefinitionError> {
    if name.is_empty() {
        return Err(definition("contract name is empty"));
    }
    if version < 1 {
        return Err(definition("contract version must be a positive integer"));
    }
    Ok(())
}

/// `remote(name, def)`.
pub fn remote(name: &str, def: &RemoteDef) -> Result<Contract, DefinitionError> {
    check_header(name, def.version)?;
    if !def.host.is_valid() {
        return Err(definition(format!(
            "remote contract {name} needs `host`: hostNamed(…) or hostFamily(…)"
        )));
    }
    if def.variants.is_empty() {
        return Err(definition(format!(
            "remote contract {name} has no variants"
        )));
    }
    let mut variants = BTreeMap::new();
    for (kind, variant) in &def.variants {
        let mut members = BTreeMap::new();
        for (key, schema) in &variant.state {
            members.insert(
                key.clone(),
                describe_member(key, &Member::State(schema.clone()), Scope::Remote)?,
            );
        }
        for (key, spec) in &variant.methods {
            if members.contains_key(key) {
                return Err(definition(format!(
                    "member {key} is both state and method in {name}.{kind}"
                )));
            }
            members.insert(
                key.clone(),
                describe_member(key, &Member::Method(spec.clone()), Scope::Remote)?,
            );
        }
        variants.insert(kind.clone(), members);
    }
    Ok(Contract::finish(Description {
        name: name.into(),
        scope: Scope::Remote,
        version: def.version,
        input: def.input.clone(),
        host: Some(def.host.clone()),
        variants,
    }))
}

/// `local(name, def)`.
pub fn local(name: &str, def: &LocalDef) -> Result<Contract, DefinitionError> {
    check_header(name, def.version)?;
    let mut members = BTreeMap::new();
    for (key, member) in &def.members {
        members.insert(key.clone(), describe_member(key, member, Scope::Local)?);
    }
    Ok(Contract::finish(Description {
        name: name.into(),
        scope: Scope::Local,
        version: def.version,
        input: def.input.clone(),
        host: None,
        variants: BTreeMap::from([(LOCAL_VARIANT.to_owned(), members)]),
    }))
}

/// A consumer token received over a link (only its description travels).
/// Fails with `invalid/token` when it is malformed.
pub fn contract_from_description(description: Description) -> ChordResult<Contract> {
    if description.version < 1
        || description.name.is_empty()
        || (description.scope == Scope::Remote) != description.host.is_some()
        || description
            .host
            .as_ref()
            .is_some_and(|host| !host.is_valid())
    {
        return Err(ChordError::with_reason(
            ChordErrorCode::Invalid,
            "token",
            "malformed contract token",
        ));
    }
    Ok(Contract::finish(description))
}

/// Parse a description received as JSON.
pub fn description_from_value(value: &Value) -> ChordResult<Description> {
    serde_json::from_value(value.clone()).map_err(|error| {
        ChordError::with_reason(
            ChordErrorCode::Invalid,
            "token",
            format!("malformed contract token: {error}"),
        )
    })
}

fn same_placement(a: &Description, b: &Description) -> bool {
    let value = |d: &Description| match &d.host {
        Some(host) => serde_json::to_value(host).unwrap_or(Value::Null),
        None => Value::Null,
    };
    canonical_json(&value(a)) == canonical_json(&value(b))
}

fn placement_of(description: &Description) -> String {
    description
        .host
        .as_ref()
        .map_or_else(|| "(local)".to_owned(), Placement::text)
}

/// Returns why `provider` does not cover `consumer`, or `None` when it does.
pub fn coverage(provider: &Description, consumer: &Description) -> Option<String> {
    if provider.name != consumer.name || provider.scope != consumer.scope {
        return Some("different type".into());
    }
    if !same_placement(provider, consumer) {
        return Some("host".into());
    }
    if !fits(&consumer.input, &provider.input) {
        return Some("input".into());
    }
    for (kind, consumer_members) in &consumer.variants {
        let Some(provider_members) = provider.variants.get(kind) else {
            return Some(format!("variant {kind} missing"));
        };
        for (name, wanted) in consumer_members {
            let Some(offered) = provider_members.get(name) else {
                return Some(format!("{kind}.{name} missing or of another kind"));
            };
            match (offered, wanted) {
                (
                    MemberDescription::Method {
                        args: offered_args,
                        result: offered_result,
                    },
                    MemberDescription::Method {
                        args: wanted_args,
                        result: wanted_result,
                    },
                ) => {
                    // Both take arguments or neither does; a consumer that
                    // expects no result accepts any.
                    if wanted_args.is_some() != offered_args.is_some() {
                        return Some(format!("{kind}.{name} arguments"));
                    }
                    if let (Some(wanted), Some(offered)) = (wanted_args, offered_args) {
                        if !fits(wanted, offered) {
                            return Some(format!("{kind}.{name} arguments"));
                        }
                    }
                    if let Some(wanted) = wanted_result {
                        match offered_result {
                            Some(offered) if fits(offered, wanted) => {}
                            _ => return Some(format!("{kind}.{name} result")),
                        }
                    }
                }
                (
                    MemberDescription::State { schema: offered },
                    MemberDescription::State { schema: wanted },
                ) => {
                    if !fits(offered, wanted) {
                        return Some(format!("{kind}.{name} state"));
                    }
                }
                (
                    MemberDescription::Opaque { id: offered },
                    MemberDescription::Opaque { id: wanted },
                ) => {
                    if offered != wanted {
                        return Some(format!("{kind}.{name} opaque {offered} != {wanted}"));
                    }
                }
                _ => return Some(format!("{kind}.{name} missing or of another kind")),
            }
        }
    }
    None
}

/// Maps the provider's current implementation to the view a consumer of an
/// older contract version expects.
pub type Adapter = Rc<dyn Fn(&Implementation) -> Implementation>;

/// Adapters by consumer version.
pub type Accepts = BTreeMap<u64, Adapter>;

/// How a consumer token binds to a provider: directly (`None`) or through an
/// `accepts` adapter. Fails with `contract_mismatch`.
pub fn bind(
    provider: &Contract,
    accepts: Option<&Accepts>,
    consumer: &Contract,
) -> ChordResult<Option<Adapter>> {
    let mismatch = |message: String| ChordError::new(ChordErrorCode::ContractMismatch, message);
    if provider.fingerprint == consumer.fingerprint {
        return Ok(None);
    }
    // A moved type is another type for its consumers: no adapter reaches
    // across hosts.
    if !same_placement(&provider.description, &consumer.description) {
        return Err(mismatch(format!(
            "{} lives on {}, the consumer expects {}",
            provider.name,
            placement_of(&provider.description),
            placement_of(&consumer.description)
        )));
    }
    if provider.version == consumer.version {
        return match coverage(&provider.description, &consumer.description) {
            None => Ok(None),
            Some(reason) => Err(mismatch(format!(
                "{}@{} does not cover the consumer's description ({reason}); forgotten version bump?",
                provider.name, provider.version
            ))),
        };
    }
    match accepts.and_then(|accepts| accepts.get(&consumer.version)) {
        Some(adapter) => Ok(Some(Rc::clone(adapter))),
        None => Err(mismatch(format!(
            "{}: provider version {}, consumer version {}, no accepts adapter",
            provider.name, provider.version, consumer.version
        ))),
    }
}

/// Whether `contract`'s method `name` takes no arguments.
pub fn takes_no_args(contract: &Contract, name: &str) -> bool {
    for members in contract.description.variants.values() {
        if let Some(MemberDescription::Method { args, .. }) = members.get(name) {
            return args.is_none();
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn view() -> Value {
        json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]})
    }

    fn chat_v1() -> RemoteDef {
        RemoteDef {
            version: 1,
            input: json!({
                "type":"object",
                "properties":{"session":{"type":"string"},"conversation":{"type":"number","default":0}},
                "required":["session"]
            }),
            host: host_family("session:", "session").unwrap(),
            variants: BTreeMap::from([
                (
                    "viewer".into(),
                    VariantDef {
                        state: BTreeMap::from([("view".into(), view())]),
                        methods: BTreeMap::new(),
                    },
                ),
                (
                    "participant".into(),
                    VariantDef {
                        state: BTreeMap::from([("view".into(), view())]),
                        methods: BTreeMap::from([(
                            "send".into(),
                            method_returning(
                                Some(view()),
                                json!({"type":"object","properties":{"id":{"type":"number"}},"required":["id"]}),
                            ),
                        )]),
                    },
                ),
            ]),
        }
    }

    fn with_participant(def: &RemoteDef, participant: VariantDef) -> RemoteDef {
        let mut next = def.clone();
        next.variants.insert("participant".into(), participant);
        next
    }

    #[test]
    fn fingerprint_matches_the_typescript_runtime() {
        // Generated by hashing the TS description of this contract under node.
        let contract = remote("t.chat", &chat_v1()).unwrap();
        assert_eq!(contract.fingerprint, "67bff0e5db051c26");
    }

    #[test]
    fn fingerprints_are_stable_and_description_based() {
        let a = remote("t.chat", &chat_v1()).unwrap();
        let b = remote("t.chat", &chat_v1()).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        let mut v2 = chat_v1();
        v2.version = 2;
        assert_ne!(remote("t.chat", &v2).unwrap().fingerprint, a.fingerprint);
    }

    #[test]
    fn rejects_reserved_members_and_opaque_remote_members() {
        let reserved = LocalDef {
            version: 1,
            input: json!({"type":"object"}),
            members: BTreeMap::from([("status".into(), Member::Method(method()))]),
        };
        assert!(local("t.x", &reserved).is_err());
        let mut def = chat_v1();
        def.variants.get_mut("viewer").unwrap().state.clear();
        assert!(opaque("x@1").is_ok());
        assert!(opaque("x").is_err());
        assert!(opaque("x@one").is_err());
        assert!(opaque("a b@1").is_err());
    }

    #[test]
    fn covers_additive_changes_and_refuses_breaking_ones() {
        let v1 = remote("t.chat", &chat_v1()).unwrap();
        let additive = remote(
            "t.chat",
            &with_participant(
                &chat_v1(),
                VariantDef {
                    state: BTreeMap::from([(
                        "view".into(),
                        json!({"type":"object","properties":{"text":{"type":"string"},"extra":{"type":"number"}},"required":["text","extra"]}),
                    )]),
                    methods: BTreeMap::from([(
                        "send".into(),
                        method_returning(
                            Some(json!({"type":"object","properties":{"text":{"type":"string"},"urgent":{"type":"boolean"}},"required":["text"]})),
                            json!({"type":"object","properties":{"id":{"type":"number"},"at":{"type":"number"}},"required":["id","at"]}),
                        ),
                    )]),
                },
            ),
        )
        .unwrap();
        assert_eq!(coverage(&additive.description, &v1.description), None);
        assert!(bind(&additive, None, &v1).unwrap().is_none());

        let required = remote(
            "t.chat",
            &with_participant(
                &chat_v1(),
                VariantDef {
                    state: BTreeMap::from([("view".into(), view())]),
                    methods: BTreeMap::from([(
                        "send".into(),
                        method_returning(
                            Some(json!({"type":"object","properties":{"text":{"type":"string"},"urgent":{"type":"boolean"}},"required":["text","urgent"]})),
                            json!({"type":"object","properties":{"id":{"type":"number"}},"required":["id"]}),
                        ),
                    )]),
                },
            ),
        )
        .unwrap();
        assert!(coverage(&required.description, &v1.description)
            .unwrap()
            .contains("arguments"));
        let error = bind(&required, None, &v1).err().unwrap();
        assert_eq!(error.code, ChordErrorCode::ContractMismatch);

        let mut retyped = chat_v1();
        retyped.variants.get_mut("viewer").unwrap().state.insert(
            "view".into(),
            json!({"type":"object","properties":{"text":{"type":"number"}},"required":["text"]}),
        );
        let retyped = remote("t.chat", &retyped).unwrap();
        assert!(coverage(&retyped.description, &v1.description)
            .unwrap()
            .contains("state"));
    }

    #[test]
    fn methods_without_arguments_or_result_are_described_without_them() {
        let of = |spec: MethodSpec| {
            local(
                "t.methods",
                &LocalDef {
                    version: 1,
                    input: json!({"type":"object"}),
                    members: BTreeMap::from([("m".into(), Member::Method(spec))]),
                },
            )
            .unwrap()
            .description
        };
        let none = of(method());
        assert_eq!(
            serde_json::to_value(&none.variants[""]["m"]).unwrap(),
            json!({"kind": "method"})
        );
        let with_args = of(method_with_args(json!({"type":"string"})));
        let with_result = of(method_returning(None, json!({"type":"number"})));
        assert_eq!(coverage(&none, &none), None);
        assert!(coverage(&with_args, &none).unwrap().contains("arguments"));
        assert!(coverage(&none, &with_args).unwrap().contains("arguments"));
        assert_eq!(
            coverage(&with_result, &none),
            None,
            "a void consumer ignores a result"
        );
        assert!(coverage(&none, &with_result).unwrap().contains("result"));
    }

    #[test]
    fn binds_other_versions_only_through_accepts_adapters() {
        let v1 = remote("t.chat", &chat_v1()).unwrap();
        let mut def = chat_v1();
        def.version = 2;
        def.variants = BTreeMap::from([(
            "viewer".into(),
            VariantDef {
                state: BTreeMap::from([("body".into(), view())]),
                methods: BTreeMap::new(),
            },
        )]);
        let v2 = remote("t.chat", &def).unwrap();
        assert_eq!(
            bind(&v2, None, &v1).err().unwrap().code,
            ChordErrorCode::ContractMismatch
        );
        let adapter: Adapter = Rc::new(|current| Implementation {
            variant: Some("viewer".into()),
            members: current
                .members
                .iter()
                .filter(|(name, _)| name.as_str() == "body")
                .map(|(_, member)| ("view".to_owned(), member.clone()))
                .collect(),
        });
        let accepts: Accepts = BTreeMap::from([(1, Rc::clone(&adapter))]);
        let bound = bind(&v2, Some(&accepts), &v1).unwrap().unwrap();
        assert!(Rc::ptr_eq(&bound, &adapter));
    }

    #[test]
    fn a_moved_type_is_another_type() {
        let v1 = remote("t.chat", &chat_v1()).unwrap();
        let mut moved = chat_v1();
        moved.host = host_named("server").unwrap();
        let moved = remote("t.chat", &moved).unwrap();
        let error = bind(&moved, None, &v1).err().unwrap();
        assert!(
            error.message.contains("lives on server"),
            "{}",
            error.message
        );
    }

    #[test]
    fn compares_opaque_members_by_name_and_version() {
        let make = |id: &str| {
            local(
                "t.idx",
                &LocalDef {
                    version: 1,
                    input: json!({"type":"object"}),
                    members: BTreeMap::from([("harness".into(), opaque(id).unwrap())]),
                },
            )
            .unwrap()
        };
        let reason = coverage(&make("h@2").description, &make("h@1").description).unwrap();
        assert!(reason.contains("opaque"), "{reason}");
    }

    #[test]
    fn placement_resolves_hosts_from_input() {
        let family = host_family("session:", "session").unwrap();
        assert_eq!(
            resolve_host("t", &family, &json!({"session": "S1"})).unwrap(),
            "session:S1"
        );
        let error = resolve_host("t", &family, &json!({"session": ""})).unwrap_err();
        assert_eq!(error.reason.as_deref(), Some("placement"));
        assert!(family.placed_on("session:S1"));
        assert!(!family.placed_on("session:"));
        assert!(!family.placed_on("server"));
        assert_eq!(family.text(), "session:<session>");
    }

    #[test]
    fn descriptions_round_trip_and_tokens_are_checked() {
        let contract = remote("t.chat", &chat_v1()).unwrap();
        let value = contract.description.to_value();
        let parsed = description_from_value(&value).unwrap();
        let rebuilt = contract_from_description(parsed).unwrap();
        assert_eq!(rebuilt.fingerprint, contract.fingerprint);
        let mut bad = contract.description.clone();
        bad.host = None;
        assert_eq!(
            contract_from_description(bad)
                .unwrap_err()
                .reason
                .as_deref(),
            Some("token")
        );
        assert!(!takes_no_args(&contract, "nothing"));
    }
}
