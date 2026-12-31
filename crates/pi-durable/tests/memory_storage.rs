//! Port of `test/memory-storage.test.ts`.

use std::sync::Arc;

use async_trait::async_trait;
use pi_chord::context::background_context;
use pi_durable::ids::Seq;
use pi_durable::storage::MemoryStorage;
use pi_durable::testing::{run_storage_conformance, StorageProvider, UseStorage};
use pi_durable::types::{
    ConversationRecord, EntryId, EntryRecord, Storage, StorageWrite, ROOT_CONVERSATION_ID,
};
use serde_json::json;

struct MemoryProvider;

#[async_trait]
impl StorageProvider for MemoryProvider {
    async fn with_storage(&self, use_storage: UseStorage) {
        use_storage(Arc::new(MemoryStorage::new())).await;
    }
}

// registerStorageConformance(..., "MemoryStorage", (use) => use(new MemoryStorage()))
#[tokio::test]
async fn memory_storage_conforms() {
    run_storage_conformance(&MemoryProvider).await;
}

// "does not expose retained state through a prepared commit"
//
// TS freezes the detached writes of a prepared commit and calls `apply()` twice (idempotent). In Rust
// the prepared commit owns its writes behind a shared reference (no mutation is possible) and `apply`
// consumes it, so neither check applies. What is kept: preparing detaches from the caller's writes,
// the prepared commit takes the next sequence, and the adopted state holds the prepared value.
#[tokio::test]
async fn does_not_expose_retained_state_through_a_prepared_commit() {
    let context = background_context();
    let storage = MemoryStorage::new();
    storage
        .commit(
            &[StorageWrite::Conversation {
                value: ConversationRecord {
                    id: ROOT_CONVERSATION_ID,
                    parent: None,
                    owner: None,
                },
            }],
            context,
        )
        .await
        .expect("root commit");
    let entry_id = EntryId(2);
    let mut writes = vec![StorageWrite::Entry {
        value: EntryRecord {
            id: entry_id,
            conversation_id: ROOT_CONVERSATION_ID,
            kind: "test".to_owned(),
            model: None,
            data: Some(json!({ "nested": [1] })),
            head: None,
            edits: None,
            by_task_id: None,
        },
    }];
    let prepared = storage.prepare_commit(&writes, None).expect("prepare");
    assert_eq!(prepared.seq, Seq(2));

    // Changing the caller's writes after preparing must not reach the prepared commit.
    if let StorageWrite::Entry { value } = &mut writes[0] {
        value.data.as_mut().expect("data")["nested"]
            .as_array_mut()
            .expect("array")
            .push(json!(2));
    }
    // Neither does a clone of the prepared writes.
    let mut exposed = prepared.writes().to_vec();
    if let StorageWrite::Entry { value } = &mut exposed[0] {
        value.data.as_mut().expect("data")["nested"]
            .as_array_mut()
            .expect("array")
            .push(json!(3));
    } else {
        panic!("Expected an entry write");
    }

    assert_eq!(storage.apply(prepared), Seq(2));
    let stored = storage
        .entry(entry_id, context)
        .await
        .expect("read")
        .expect("entry");
    assert_eq!(stored.entry.data, Some(json!({ "nested": [1] })));
}
