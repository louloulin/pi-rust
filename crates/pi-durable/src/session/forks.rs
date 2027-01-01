//! Fork document-copy selection. Port of `src/session/forks.ts`.

use std::collections::HashSet;

use pi_chord::context::Context;

use crate::documents::address_id;
use crate::error::{Error, Result};
use crate::ids::{ConversationId, DocumentId, EntryId};
use crate::types::{
    mint, DocumentCopySource, DocumentCreate, DocumentPoint, DocumentQuery, DocumentScope,
    ForkPolicy, HistoryPolicy, Storage,
};

const SCAN_PAGE_SIZE: usize = 256;

/// One definition-free document copy to create with a forked conversation.
#[derive(Clone, Debug)]
pub struct ForkDocumentCopy {
    /// The child incarnation to create.
    pub record: DocumentCreate,
    /// The persisted source it copies.
    pub source: DocumentCopySource,
}

/// Select every persisted conversation document copied by one fork.
pub async fn prepare_fork_document_copies(
    storage: &dyn Storage,
    parent_conversation_id: ConversationId,
    at: EntryId,
    child_conversation_id: ConversationId,
    context: &Context,
) -> Result<Vec<ForkDocumentCopy>> {
    let entry = storage
        .visible_entry(parent_conversation_id, at, context)
        .await?
        .ok_or_else(|| {
            Error::msg(format!(
                "Entry {at} is not visible from conversation {parent_conversation_id}"
            ))
        })?;

    let mut copies = Vec::new();
    let mut copied_addresses = HashSet::new();
    collect_copies(
        storage,
        entry.entry.conversation_id,
        DocumentPoint::At(entry.commit_seq),
        ForkPolicy::AsOf,
        child_conversation_id,
        &mut copies,
        &mut copied_addresses,
        context,
    )
    .await?;
    collect_copies(
        storage,
        parent_conversation_id,
        DocumentPoint::Current,
        ForkPolicy::Current,
        child_conversation_id,
        &mut copies,
        &mut copied_addresses,
        context,
    )
    .await?;
    Ok(copies)
}

#[allow(clippy::too_many_arguments)]
async fn collect_copies(
    storage: &dyn Storage,
    source_conversation_id: ConversationId,
    at: DocumentPoint,
    policy: ForkPolicy,
    child_conversation_id: ConversationId,
    copies: &mut Vec<ForkDocumentCopy>,
    copied_addresses: &mut HashSet<String>,
    context: &Context,
) -> Result<()> {
    let query = DocumentQuery {
        scope: DocumentScope::Conversation {
            conversation_id: source_conversation_id,
        },
        at,
        kind: None,
    };
    let mut cursor = None;
    loop {
        let page = storage
            .scan_documents(&query, SCAN_PAGE_SIZE, cursor.as_ref(), context)
            .await?;
        for source in &page.items {
            if !matches!(source.scope, DocumentScope::Conversation { .. })
                || source.fork != Some(policy)
            {
                continue;
            }
            let id = mint::<DocumentId>(storage).await?;
            let record = DocumentCreate {
                id,
                kind: source.kind.clone(),
                key: source.key.clone(),
                scope: DocumentScope::Conversation {
                    conversation_id: child_conversation_id,
                },
                history: Some(match source.history {
                    Some(HistoryPolicy::Latest) => HistoryPolicy::Latest,
                    _ => HistoryPolicy::Rewindable,
                }),
                fork: source.fork,
            };
            let copy_address = address_id(&record.address());
            if !copied_addresses.insert(copy_address) {
                let member = match &record.key {
                    None => record.kind.clone(),
                    Some(key) => format!("{}/{}", record.kind, key),
                };
                return Err(Error::msg(format!(
                    "Fork selects multiple source documents for {member}"
                )));
            }
            copies.push(ForkDocumentCopy {
                record,
                source: DocumentCopySource { id: source.id, at },
            });
        }
        cursor = page.next;
        if cursor.is_none() {
            return Ok(());
        }
    }
}
