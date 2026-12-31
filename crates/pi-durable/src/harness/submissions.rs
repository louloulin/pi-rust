//! Admission, waits, and withdrawal of the durable submissions of one Harness. Port of `harness/submissions.ts`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures::FutureExt;
use pi_chord::context::Context;

use super::docs::update_doc;
use super::generation::start_run;
use super::inbox::{
    append_input, apply_boundary, entry_draft_to_json, has_queued_reset, inbox_doc,
    is_display_only, is_stale, pick_input_entry, prepare_boundary, remove_inbox_item, BoundaryAt,
    InboxItem, InboxMode, InboxState, QueueModes,
};
use super::live::{live_doc, LiveState};
use super::types::{InputEntry, SettledSubmissionRecord, SubmissionDraft};
use super::util::{closed_error, Waiters};
use crate::error::{Error, Result};
use crate::ids::{ConversationId, SubmissionId};
use crate::session::{Session, Tx};
use crate::types::{
    CommitChange, CommitPublication, SubmissionCreate, SubmissionKind, SubmissionRecord,
    SubmissionSettlement, SubmissionStatus,
};

/// Result of aborting a submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbortResult {
    /// Withdrawn.
    Aborted,
    /// A placed input; its run owns it.
    AlreadyPlaced,
    /// Already settled.
    Settled,
    /// Unknown, or of another conversation.
    NotFound,
}

pub(crate) struct SubmissionsInner {
    session: Session,
    now: Arc<dyn Fn() -> u64 + Send + Sync>,
    queue_modes: Arc<dyn Fn() -> QueueModes + Send + Sync>,
    resume: Arc<dyn Fn() + Send + Sync>,
    waiters: Waiters<SubmissionId, SubmissionRecord>,
    closed: AtomicBool,
}

/// Admission, waits, and withdrawal of the durable submissions of one Harness. Cheap to clone.
#[derive(Clone)]
pub struct Submissions {
    inner: Arc<SubmissionsInner>,
}

fn is_settled(record: &SubmissionRecord) -> bool {
    matches!(
        record.status,
        SubmissionStatus::Done | SubmissionStatus::Unanswered
    )
}

impl Submissions {
    /// Wire submissions to a Session. `queue_modes` is read at each admission, on the Session line; `resume` enables
    /// task scheduling.
    pub fn new(
        session: Session,
        now: Arc<dyn Fn() -> u64 + Send + Sync>,
        queue_modes: Arc<dyn Fn() -> QueueModes + Send + Sync>,
        resume: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self> {
        let inner = Arc::new(SubmissionsInner {
            session: session.clone(),
            now,
            queue_modes,
            resume,
            waiters: Waiters::new(),
            closed: AtomicBool::new(false),
        });
        let observer = inner.clone();
        let _unsub = session.observe_commits(move |publication: &CommitPublication, _| {
            for change in &publication.changes {
                if let CommitChange::Submission(record) = change {
                    if is_settled(record) {
                        observer.waiters.resolve(&record.id, record.clone());
                    }
                }
            }
        })?;
        let closer = inner.clone();
        let _unsub2 = session.subscribe_close(move || {
            closer.closed.store(true, Ordering::Release);
            closer.waiters.reject_all(closed_error(&closer.session));
        })?;
        Ok(Submissions { inner })
    }

    /// Admit a submission in one commit; see [`admit_submission`].
    pub async fn submit(
        &self,
        conversation_id: ConversationId,
        draft: SubmissionDraft,
        context: &Context,
    ) -> Result<Submission> {
        (self.inner.resume)();
        let now = self.inner.now.clone();
        let modes = self.inner.queue_modes.clone();
        let id = self
            .inner
            .session
            .commit_with(
                move |tx| async move {
                    admit_submission(&tx, conversation_id, &draft, now(), modes()).await
                },
                context,
                None,
            )
            .await?;
        Ok(Submission {
            id,
            submissions: self.clone(),
        })
    }

    /// Handle for an existing submission, or `None`.
    pub async fn get(&self, id: SubmissionId, context: &Context) -> Result<Option<Submission>> {
        let record = self.read(id, context).await?;
        Ok(record.map(|record| Submission {
            id: record.id,
            submissions: self.clone(),
        }))
    }

    async fn read(&self, id: SubmissionId, context: &Context) -> Result<Option<SubmissionRecord>> {
        let context = context.clone();
        self.inner
            .session
            .read_on_line(move |line| {
                async move { line.storage().submission(id, &context).await }.boxed()
            })
            .await
    }

    /// The committed record.
    pub async fn status(&self, id: SubmissionId, context: &Context) -> Result<SubmissionRecord> {
        self.read(id, context)
            .await?
            .ok_or_else(|| Error::msg(format!("Submission {id} does not exist")))
    }

    /// Wait for the submission to settle.
    pub async fn wait(
        &self,
        id: SubmissionId,
        context: &Context,
    ) -> Result<SettledSubmissionRecord> {
        (self.inner.resume)();
        // Check and register on the line so no settling publication falls between them.
        let inner = self.inner.clone();
        let ctx = context.clone();
        let found = self
            .inner
            .session
            .read_on_line(move |line| {
                async move {
                    let Some(record) = line.storage().submission(id, &ctx).await? else {
                        return Err(Error::msg(format!("Submission {id} does not exist")));
                    };
                    if is_settled(&record) {
                        return Ok(futures::future::ready(Ok(record)).boxed());
                    }
                    // Close rejects registered waiters synchronously and may begin during the read.
                    if inner.closed.load(Ordering::Acquire) {
                        return Err(closed_error(&inner.session));
                    }
                    Ok(inner.waiters.add(id, &ctx))
                }
                .boxed()
            })
            .await?;
        found.await
    }

    /// Withdraw a queued submission and remove its inbox item; placed inputs and settled submissions are reported.
    pub async fn abort(
        &self,
        id: SubmissionId,
        context: &Context,
        conversation_id: Option<ConversationId>,
    ) -> Result<AbortResult> {
        self.inner
            .session
            .commit_with(
                move |tx| async move {
                    let record = tx.submission(id).await?;
                    let Some(record) = record else {
                        return Ok(AbortResult::NotFound);
                    };
                    if conversation_id.is_some_and(|expected| record.conversation_id != expected) {
                        return Ok(AbortResult::NotFound);
                    }
                    match record.status {
                        SubmissionStatus::Queued => {
                            tx.settle_submission(
                                id,
                                SubmissionSettlement::Unanswered {
                                    reason: "aborted".to_owned(),
                                    detail: None,
                                },
                            )?;
                            remove_inbox_item(&tx, record.conversation_id, id).await?;
                            Ok(AbortResult::Aborted)
                        }
                        SubmissionStatus::Placed => Ok(AbortResult::AlreadyPlaced),
                        _ => Ok(AbortResult::Settled),
                    }
                },
                context,
                None,
            )
            .await
    }
}

/// Awaitable host object for one durably admitted submission.
#[derive(Clone)]
pub struct Submission {
    /// The submission's id.
    pub id: SubmissionId,
    submissions: Submissions,
}

impl Submission {
    /// The committed record.
    pub async fn status(&self, context: &Context) -> Result<SubmissionRecord> {
        self.submissions.status(self.id, context).await
    }

    /// Wait until `done` or `unanswered`.
    pub async fn wait(&self, context: &Context) -> Result<SettledSubmissionRecord> {
        self.submissions.wait(self.id, context).await
    }

    /// Withdraw a queued submission.
    pub async fn abort(&self, context: &Context) -> Result<AbortResult> {
        match self.submissions.abort(self.id, context, None).await? {
            AbortResult::NotFound => {
                Err(Error::msg(format!("Submission {} does not exist", self.id)))
            }
            result => Ok(result),
        }
    }
}

/// Reject an input entry an untyped caller got wrong: its kind must be a non-empty string outside the `pi.` prefix.
fn check_input_entry(entry: &InputEntry) -> Result<()> {
    if entry.kind.is_empty() || entry.kind.starts_with("pi.") {
        return Err(Error::type_error(format!(
            "An input entry's kind must be a non-empty string not starting with \"pi.\", got {}",
            entry.kind
        )));
    }
    Ok(())
}

/// Admit a submission inside a commit; `Conversation::submit` and conversation-owned compactions share it. A known
/// request ID returns its existing submission without writing. A display-only write (only `kind` and `data`) is
/// appended and settled `done` at once, busy or not; only behind a queued reset it queues. A busy conversation queues
/// anything else in `pi.inbox`, or rejects `whenBusy: reject` input with `ConversationBusy`. An idle conversation
/// with queued items queues it behind them and runs a final boundary. Otherwise idle input places its entry and
/// starts a run, and an idle write appends its entry and settles `done`, or `stale` when its head reaches before the
/// active range.
pub async fn admit_submission(
    tx: &Tx,
    conversation_id: ConversationId,
    draft: &SubmissionDraft,
    now: u64,
    queue_modes: QueueModes,
) -> Result<SubmissionId> {
    let (kind, request_id) = match draft {
        SubmissionDraft::Input(input) => {
            if let Some(entry) = &input.entry {
                check_input_entry(entry)?;
            }
            (SubmissionKind::Input, input.request_id.clone())
        }
        SubmissionDraft::Write(write) => (SubmissionKind::Write, write.request_id.clone()),
    };
    if let Some(request) = &request_id {
        if let Some(existing) = tx.submission_by_request(conversation_id, request).await? {
            if existing.kind != kind {
                let name = if existing.kind == SubmissionKind::Input {
                    "input"
                } else {
                    "write"
                };
                return Err(Error::msg(format!(
                    "Request {request} already identifies a submission of type {name}"
                )));
            }
            return Ok(existing.id);
        }
    }
    let done_write = |entry: crate::ids::EntryId| SubmissionCreate {
        conversation_id,
        request_id: request_id.clone(),
        kind: SubmissionKind::Write,
        status: SubmissionStatus::Done,
        entry: Some(entry),
        answer: None,
        reason: None,
        detail: None,
    };
    let inbox_items = |tx: &Tx| {
        let tx = tx.clone();
        async move { super::docs::read_doc::<InboxState>(&tx, inbox_doc(), conversation_id).await }
    };
    if let SubmissionDraft::Write(write) = draft {
        if is_display_only(&write.entry) && !has_queued_reset(&inbox_items(tx).await?.items) {
            let entry = tx
                .append_entry(conversation_id, write.entry.clone())
                .await?;
            return Ok(tx.create_submission(done_write(entry.id)).await?.id);
        }
    }
    let live: LiveState = super::docs::read_doc(tx, live_doc(), conversation_id).await?;
    let busy = live.run.is_some();
    if let SubmissionDraft::Input(input) = draft {
        if busy && input.when_busy == Some(super::types::WhenBusy::Reject) {
            return Err(Error::ConversationBusy(conversation_id));
        }
    }
    // A boundary reads the table, so it is prepared before the first table write; a busy one needs none.
    let mut boundary = if busy {
        None
    } else {
        Some(prepare_boundary(tx, conversation_id, queue_modes).await?)
    };
    let queue = match &boundary {
        None => true,
        Some(boundary) => !boundary.items.is_empty(),
    };
    if queue {
        let created = tx
            .create_submission(SubmissionCreate::queued(
                conversation_id,
                kind,
                request_id.clone(),
            ))
            .await?;
        let id = created.id;
        let item = match draft {
            SubmissionDraft::Write(write) => InboxItem {
                id,
                mode: InboxMode::Write,
                content: None,
                entry: Some(entry_draft_to_json(&write.entry)),
            },
            SubmissionDraft::Input(input) => InboxItem {
                id,
                mode: if input.when_busy == Some(super::types::WhenBusy::Steer) {
                    InboxMode::Steer
                } else {
                    InboxMode::FollowUp
                },
                content: Some(input.content.clone()),
                entry: input.entry.as_ref().map(pick_input_entry),
            },
        };
        match &mut boundary {
            None => {
                update_doc::<InboxState, _>(tx, inbox_doc(), conversation_id, |state| {
                    state.items.push(item)
                })
                .await?;
                return Ok(id);
            }
            Some(boundary) => boundary.items.push(item),
        }
        let boundary = boundary.as_mut().expect("boundary present");
        let result = apply_boundary(tx, boundary, BoundaryAt::Final, now).await?;
        if !result.users.is_empty() {
            start_run(tx, conversation_id, result.users).await?;
        }
        return Ok(id);
    }
    let boundary = boundary.expect("idle conversation has a boundary");
    match draft {
        SubmissionDraft::Write(write) => {
            if is_stale(&boundary, &write.entry) {
                let stale = SubmissionCreate {
                    conversation_id,
                    request_id: request_id.clone(),
                    kind: SubmissionKind::Write,
                    status: SubmissionStatus::Unanswered,
                    entry: None,
                    answer: None,
                    reason: Some("stale".to_owned()),
                    detail: None,
                };
                return Ok(tx.create_submission(stale).await?.id);
            }
            let entry = tx
                .append_entry(conversation_id, write.entry.clone())
                .await?;
            Ok(tx.create_submission(done_write(entry.id)).await?.id)
        }
        SubmissionDraft::Input(input) => {
            let entry = append_input(
                tx,
                conversation_id,
                &input.content,
                input.entry.as_ref(),
                now,
            )
            .await?;
            let created = tx
                .create_submission(SubmissionCreate {
                    conversation_id,
                    request_id: request_id.clone(),
                    kind: SubmissionKind::Input,
                    status: SubmissionStatus::Placed,
                    entry: Some(entry.id),
                    answer: None,
                    reason: None,
                    detail: None,
                })
                .await?;
            start_run(tx, conversation_id, vec![created.id]).await?;
            Ok(created.id)
        }
    }
}
