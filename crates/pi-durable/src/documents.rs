//! Document definitions and addressing. Port of `src/documents.ts`.
//!
//! TypeScript distinguishes tokens by scope through overloads (`SessionDocToken`, `ConversationDocToken`,
//! ...). The Rust port uses one [`DocToken`] and a runtime-checked [`DocOwner`], and reports a mismatch
//! as the same `TypeError` the TypeScript code throws when the owner argument has the wrong type.

use std::sync::Arc;

use pi_chord::delta::Op;
use pi_chord::json::JsonValue;

use crate::error::{Error, Result};
use crate::ids::{ConversationId, DocumentId, TaskId};
use crate::types::{
    CheckpointInfo, DocumentAddress, DocumentCreate, DocumentRecord, DocumentScope,
    DocumentSemantics, ForkPolicy, HistoryPolicy, JsonObject, StoredDocument,
};

/// Computes the first value of a document; a family member receives its seed.
pub type InitialFn = dyn Fn(Option<&JsonValue>) -> Result<JsonObject> + Send + Sync;
/// Converts a stored value of an older version to the current shape.
pub type MigrateFn = dyn Fn(JsonObject, u32) -> Result<JsonObject> + Send + Sync;
/// Decides whether an ordinary change is stored as a complete base instead of a delta.
pub type CheckpointWhenFn = dyn Fn(&JsonObject, &[Op], CheckpointInfo) -> bool + Send + Sync;

/// A document definition: stable kind, version, semantics and value hooks.
pub struct DocDefinition {
    /// Stable persisted kind; part of the public protocol.
    pub kind: String,
    /// Positive integer version of the stored value shape.
    pub version: u32,
    /// Ownership, history and fork behavior.
    pub semantics: DocumentSemantics,
    /// Whether this defines a keyed family rather than a singleton.
    pub family: bool,
    pub(crate) initial: Arc<InitialFn>,
    pub(crate) migrate: Option<Arc<MigrateFn>>,
    pub(crate) checkpoint_when: Option<Arc<CheckpointWhenFn>>,
}

impl DocDefinition {
    /// The initial value (the seed is ignored by singletons).
    pub fn initial(&self, seed: Option<&JsonValue>) -> Result<JsonObject> {
        (self.initial)(if self.family { seed } else { None })
    }

    /// Whether a `migrate` hook is defined.
    pub fn has_migrate(&self) -> bool {
        self.migrate.is_some()
    }

    /// The checkpoint predicate, when defined.
    pub fn checkpoint_when(&self) -> Option<&CheckpointWhenFn> {
        self.checkpoint_when.as_deref()
    }

    /// `history` of conversation documents.
    pub fn history(&self) -> Option<HistoryPolicy> {
        match self.semantics {
            DocumentSemantics::Conversation { history, .. } => Some(history),
            _ => None,
        }
    }

    /// `fork` of conversation documents.
    pub fn fork(&self) -> Option<ForkPolicy> {
        match self.semantics {
            DocumentSemantics::Conversation { fork, .. } => Some(fork),
            _ => None,
        }
    }
}

impl std::fmt::Debug for DocDefinition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocDefinition")
            .field("kind", &self.kind)
            .field("version", &self.version)
            .field("semantics", &self.semantics)
            .field("family", &self.family)
            .finish()
    }
}

/// A typed-by-convention token passed explicitly to document access. Cheap to clone.
#[derive(Clone, Debug)]
pub struct DocToken {
    /// The definition.
    pub definition: Arc<DocDefinition>,
}

/// Builder of a [`DocToken`] (`defineDoc` / `defineDocFamily`).
pub struct DocBuilder {
    kind: String,
    version: u32,
    semantics: DocumentSemantics,
    family: bool,
    initial: Arc<InitialFn>,
    migrate: Option<Arc<MigrateFn>>,
    checkpoint_when: Option<Arc<CheckpointWhenFn>>,
}

/// Start defining a singleton document (`defineDoc`).
pub fn define_doc(
    kind: impl Into<String>,
    version: u32,
    semantics: DocumentSemantics,
    initial: impl Fn() -> JsonObject + Send + Sync + 'static,
) -> DocBuilder {
    DocBuilder {
        kind: kind.into(),
        version,
        semantics,
        family: false,
        initial: Arc::new(move |_| Ok(initial())),
        migrate: None,
        checkpoint_when: None,
    }
}

/// Start defining a keyed document family (`defineDocFamily`); `initial` runs only when a member is
/// absent and receives its seed.
pub fn define_doc_family(
    kind: impl Into<String>,
    version: u32,
    semantics: DocumentSemantics,
    initial: impl Fn(&JsonValue) -> JsonObject + Send + Sync + 'static,
) -> DocBuilder {
    DocBuilder {
        kind: kind.into(),
        version,
        semantics,
        family: true,
        initial: Arc::new(move |seed| Ok(initial(seed.unwrap_or(&JsonValue::Null)))),
        migrate: None,
        checkpoint_when: None,
    }
}

impl DocBuilder {
    /// Replace the `initial` hook with a fallible one.
    pub fn try_initial(
        mut self,
        initial: impl Fn(Option<&JsonValue>) -> Result<JsonObject> + Send + Sync + 'static,
    ) -> Self {
        self.initial = Arc::new(initial);
        self
    }

    /// Convert a stored value of an older version.
    pub fn migrate(
        mut self,
        migrate: impl Fn(JsonObject, u32) -> Result<JsonObject> + Send + Sync + 'static,
    ) -> Self {
        self.migrate = Some(Arc::new(migrate));
        self
    }

    /// Return true to store an ordinary change as a complete base instead of a delta.
    pub fn checkpoint_when(
        mut self,
        predicate: impl Fn(&JsonObject, &[Op], CheckpointInfo) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.checkpoint_when = Some(Arc::new(predicate));
        self
    }

    /// Validate and finish the definition.
    pub fn build(self) -> Result<DocToken> {
        if self.version < 1 {
            return Err(Error::type_error(format!(
                "Document {} version must be a positive integer",
                self.kind
            )));
        }
        if let DocumentSemantics::Conversation { history, fork } = self.semantics {
            if history == HistoryPolicy::Latest && fork == ForkPolicy::AsOf {
                return Err(Error::type_error(format!(
                    "Document {} keeps only its latest state and cannot fork as of a cutoff",
                    self.kind
                )));
            }
        }
        Ok(DocToken {
            definition: Arc::new(DocDefinition {
                kind: self.kind,
                version: self.version,
                semantics: self.semantics,
                family: self.family,
                initial: self.initial,
                migrate: self.migrate,
                checkpoint_when: self.checkpoint_when,
            }),
        })
    }
}

/// Owner argument of document access: the exact scope of the address.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DocOwner {
    /// Session scope.
    Session,
    /// A conversation.
    Conversation(ConversationId),
    /// A task.
    Task(TaskId),
}

impl From<ConversationId> for DocOwner {
    fn from(id: ConversationId) -> Self {
        DocOwner::Conversation(id)
    }
}

impl From<TaskId> for DocOwner {
    fn from(id: TaskId) -> Self {
        DocOwner::Task(id)
    }
}

/// Logical address plus its string identity for maps.
#[derive(Clone, Debug)]
pub struct ResolvedAddress {
    /// The address.
    pub address: DocumentAddress,
    /// Its stable string identity ([`address_id`]).
    pub id: String,
}

/// Resolve the owner and family key of an access against a definition.
pub fn resolve_address(
    definition: &DocDefinition,
    owner: DocOwner,
    key: Option<&str>,
) -> Result<ResolvedAddress> {
    let scope = match definition.semantics {
        DocumentSemantics::Session => DocumentScope::Session,
        DocumentSemantics::Conversation { .. } => match owner {
            DocOwner::Conversation(conversation_id) => {
                DocumentScope::Conversation { conversation_id }
            }
            _ => {
                return Err(Error::type_error(format!(
                    "Document {} requires a conversation ID",
                    definition.kind
                )))
            }
        },
        DocumentSemantics::Task => match owner {
            DocOwner::Task(task_id) => DocumentScope::Task { task_id },
            _ => {
                return Err(Error::type_error(format!(
                    "Document {} requires a task ID",
                    definition.kind
                )))
            }
        },
    };
    let key = if definition.family {
        match key {
            Some(key) => Some(key.to_owned()),
            None => {
                return Err(Error::type_error(format!(
                    "Document {} requires a key",
                    definition.kind
                )))
            }
        }
    } else {
        None
    };
    let address = DocumentAddress {
        kind: definition.kind.clone(),
        scope,
        key,
    };
    let id = address_id(&address);
    Ok(ResolvedAddress { address, id })
}

/// Stable string identity of one logical address: `JSON.stringify([kind, scopeKind, ownerId | null, key | null])`.
pub fn address_id(address: &DocumentAddress) -> String {
    let (scope, owner) = match address.scope {
        DocumentScope::Session => ("session", JsonValue::Null),
        DocumentScope::Conversation { conversation_id } => {
            ("conversation", JsonValue::from(conversation_id.0))
        }
        DocumentScope::Task { task_id } => ("task", JsonValue::from(task_id.0)),
    };
    let key = address
        .key
        .as_ref()
        .map_or(JsonValue::Null, |key| JsonValue::String(key.clone()));
    JsonValue::Array(vec![
        JsonValue::String(address.kind.clone()),
        JsonValue::from(scope),
        owner,
        key,
    ])
    .to_string()
}

/// Build the storage create record for a new incarnation at an address.
pub fn document_create(
    definition: &DocDefinition,
    address: &DocumentAddress,
    id: DocumentId,
) -> DocumentCreate {
    DocumentCreate {
        id,
        kind: address.kind.clone(),
        key: address.key.clone(),
        scope: address.scope,
        history: definition.history(),
        fork: definition.fork(),
    }
}

fn scope_name(scope: &DocumentScope) -> &'static str {
    match scope {
        DocumentScope::Session => "session",
        DocumentScope::Conversation { .. } => "conversation",
        DocumentScope::Task { .. } => "task",
    }
}

fn semantics_scope_name(semantics: &DocumentSemantics) -> &'static str {
    match semantics {
        DocumentSemantics::Session => "session",
        DocumentSemantics::Conversation { .. } => "conversation",
        DocumentSemantics::Task => "task",
    }
}

/// Reject typed access whose token disagrees with the persisted scope, history or fork semantics.
pub fn check_record_scope(definition: &DocDefinition, record: &DocumentCreate) -> Result<()> {
    let mismatch = scope_name(&record.scope) != semantics_scope_name(&definition.semantics)
        || (matches!(record.scope, DocumentScope::Conversation { .. })
            && (record.history != definition.history() || record.fork != definition.fork()));
    if mismatch {
        return Err(Error::type_error(format!(
            "Document {} ({}) does not match the supplied definition semantics",
            record.id, record.kind
        )));
    }
    Ok(())
}

/// [`check_record_scope`] for a committed record.
pub fn check_stored_record_scope(
    definition: &DocDefinition,
    record: &DocumentRecord,
) -> Result<()> {
    check_record_scope(definition, &record.to_create())
}

/// Reject typed access to a stored version the supplied definition cannot use.
pub fn check_record_version(
    definition: &DocDefinition,
    id: DocumentId,
    kind: &str,
    version: u32,
) -> Result<()> {
    if version > definition.version {
        return Err(Error::msg(format!(
            "Document {id} ({kind}) has newer version {version} than {}",
            definition.version
        )));
    }
    if version < definition.version && definition.migrate.is_none() {
        return Err(Error::msg(format!(
            "Document {id} ({kind}) requires migration from version {version}"
        )));
    }
    Ok(())
}

/// Validate and materialize a detached stored value for typed access.
pub fn materialize_document(
    definition: &DocDefinition,
    stored: &StoredDocument,
) -> Result<JsonObject> {
    materialize_document_value(
        definition,
        &stored.record.to_create(),
        stored.version,
        stored.value.clone(),
    )
}

/// Validate and materialize one detached value before its first persisted incarnation.
pub fn materialize_document_value(
    definition: &DocDefinition,
    record: &DocumentCreate,
    version: u32,
    value: JsonObject,
) -> Result<JsonObject> {
    check_record_scope(definition, record)?;
    check_record_version(definition, record.id, &record.kind, version)?;
    if version == definition.version {
        return Ok(value);
    }
    let migrate = definition
        .migrate
        .as_ref()
        .expect("check_record_version guarantees a migration hook");
    migrate(value, version)
}
