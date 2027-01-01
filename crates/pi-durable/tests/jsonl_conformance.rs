//! Runs the shared storage conformance suite over `JsonlStorage`, directly and across a
//! close-and-reopen after every commit (`registerStorageConformance` in `test/jsonl-storage.test.ts`).

use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_chord::context::{background_context, Context};
use pi_durable::error::Result;
use pi_durable::ids::{ConversationId, DocumentId, EntryId, Seq, SubmissionId, TaskId};
use pi_durable::storage::jsonl::{open_local_jsonl_storage, JsonlStorage, JsonlStorageOptions};
use pi_durable::testing::{run_storage_conformance, StorageProvider, UseStorage};
use pi_durable::types::{
    ConversationQuery, ConversationRecord, Cursor, DocumentAddress, DocumentPoint, DocumentQuery,
    DocumentRecord, EntryQuery, EntryRecord, Page, Storage, StorageWrite, StoredDocument,
    StoredEntry, SubmissionQuery, SubmissionRecord, TaskQuery, TaskRecord,
};
use tempfile::TempDir;

async fn open(directory: &TempDir) -> Result<JsonlStorage> {
    open_local_jsonl_storage(
        directory.path().to_str().unwrap(),
        background_context(),
        JsonlStorageOptions::default(),
    )
    .await
}

struct DirectProvider;

#[async_trait]
impl StorageProvider for DirectProvider {
    async fn with_storage(&self, use_storage: UseStorage) {
        let directory = TempDir::new().unwrap();
        let storage = Arc::new(open(&directory).await.unwrap());
        use_storage(storage.clone()).await;
        storage.close(background_context()).await.unwrap();
    }
}

#[tokio::test]
async fn jsonl_storage_conforms() {
    run_storage_conformance(&DirectProvider).await;
}

/// Reopens the directory after every commit so reads only ever see recovered state.
struct ReopeningStorage {
    current: Mutex<Arc<JsonlStorage>>,
    directory: std::path::PathBuf,
    closed: Mutex<bool>,
}

impl ReopeningStorage {
    fn current(&self) -> Arc<JsonlStorage> {
        self.current.lock().clone()
    }
}

#[async_trait]
impl Storage for ReopeningStorage {
    async fn commit(&self, writes: &[StorageWrite], context: &Context) -> Result<Seq> {
        let current = self.current();
        let closed = *self.closed.lock();
        let result = current.commit(writes, context).await;
        if !closed {
            current.close(background_context()).await?;
            let reopened = open_local_jsonl_storage(
                self.directory.to_str().unwrap(),
                background_context(),
                JsonlStorageOptions::default(),
            )
            .await?;
            *self.current.lock() = Arc::new(reopened);
        }
        result
    }

    async fn mint_id(&self) -> Result<u64> {
        self.current().mint_id().await
    }

    async fn conversation(
        &self,
        id: ConversationId,
        context: &Context,
    ) -> Result<Option<ConversationRecord>> {
        self.current().conversation(id, context).await
    }

    async fn scan_conversations(
        &self,
        query: &ConversationQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<ConversationRecord>> {
        self.current()
            .scan_conversations(query, limit, cursor, context)
            .await
    }

    async fn entry(&self, id: EntryId, context: &Context) -> Result<Option<StoredEntry>> {
        self.current().entry(id, context).await
    }

    async fn visible_entry(
        &self,
        conversation_id: ConversationId,
        id: EntryId,
        context: &Context,
    ) -> Result<Option<StoredEntry>> {
        self.current()
            .visible_entry(conversation_id, id, context)
            .await
    }

    async fn find_latest_head_marker(
        &self,
        conversation_id: ConversationId,
        at_or_before_entry_id: Option<EntryId>,
        context: &Context,
    ) -> Result<Option<EntryRecord>> {
        self.current()
            .find_latest_head_marker(conversation_id, at_or_before_entry_id, context)
            .await
    }

    async fn scan_entries(
        &self,
        query: &EntryQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<EntryRecord>> {
        self.current()
            .scan_entries(query, limit, cursor, context)
            .await
    }

    async fn task(&self, id: TaskId, context: &Context) -> Result<Option<TaskRecord>> {
        self.current().task(id, context).await
    }

    async fn scan_tasks(
        &self,
        query: &TaskQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<TaskRecord>> {
        self.current()
            .scan_tasks(query, limit, cursor, context)
            .await
    }

    async fn submission(
        &self,
        id: SubmissionId,
        context: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        self.current().submission(id, context).await
    }

    async fn scan_submissions(
        &self,
        query: &SubmissionQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<SubmissionRecord>> {
        self.current()
            .scan_submissions(query, limit, cursor, context)
            .await
    }

    async fn submission_by_request(
        &self,
        conversation_id: ConversationId,
        request_id: &str,
        context: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        self.current()
            .submission_by_request(conversation_id, request_id, context)
            .await
    }

    async fn find_document(
        &self,
        address: &DocumentAddress,
        at: DocumentPoint,
        context: &Context,
    ) -> Result<Option<DocumentRecord>> {
        self.current().find_document(address, at, context).await
    }

    async fn document(
        &self,
        id: DocumentId,
        at: DocumentPoint,
        context: &Context,
    ) -> Result<Option<StoredDocument>> {
        self.current().document(id, at, context).await
    }

    async fn scan_documents(
        &self,
        query: &DocumentQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<DocumentRecord>> {
        self.current()
            .scan_documents(query, limit, cursor, context)
            .await
    }

    async fn close(&self, context: &Context) -> Result<()> {
        if std::mem::replace(&mut *self.closed.lock(), true) {
            return Ok(());
        }
        self.current().close(context).await
    }
}

struct ReopenProvider;

#[async_trait]
impl StorageProvider for ReopenProvider {
    async fn with_storage(&self, use_storage: UseStorage) {
        let directory = TempDir::new().unwrap();
        let storage = Arc::new(ReopeningStorage {
            current: Mutex::new(Arc::new(open(&directory).await.unwrap())),
            directory: directory.path().to_path_buf(),
            closed: Mutex::new(false),
        });
        use_storage(storage.clone()).await;
        storage.close(background_context()).await.unwrap();
    }
}

#[tokio::test]
async fn jsonl_storage_across_reopen_conforms() {
    run_storage_conformance(&ReopenProvider).await;
}
