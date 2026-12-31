//! Session kernel: the mutation line, transactions, document trackers and observation.
//!
//! Port of `src/session/**`. See [`session::Session`] for the concurrency model.

mod forks;
pub mod observation;
mod ordered;
#[allow(clippy::module_inception)]
pub mod session;
pub mod tracker;
pub mod transaction;

pub use forks::{prepare_fork_document_copies, ForkDocumentCopy};
pub use observation::{
    CommittedWatch, DeliveryKind, DocumentState, ObservedValue, StateDelivery, WatchListener,
    MAX_PENDING_WATCH_FRAMES,
};
pub use session::{
    contained, create_session, document_retention, set_default_document_retention, CommitListener,
    DocumentCacheSizes, LineAccess, LineDocument, LoadedDocument, Session, SessionHooks,
    SessionOptions,
};
pub use tracker::{Change, DocDraft, Prepared, TrackedDoc};
pub use transaction::{TransactionScope, Tx};
