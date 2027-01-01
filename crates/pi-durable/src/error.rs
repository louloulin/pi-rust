//! Errors of the durable runtime. Port of `src/errors.ts` plus the JS error classes the TypeScript
//! code throws inline (`TypeError`, plain `Error`, `AbortError`).
//!
//! One cloneable enum replaces the class hierarchy because a Session delivers the same failure to
//! many waiters (`SessionFailed`, the `closed` result, every queued commit). Messages are part of
//! the contract: tests and callers match on substrings, so they are kept byte-for-byte.

use std::fmt;
use std::sync::Arc;

use pi_chord::context::AbortError;

/// Result alias used across the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Every failure the durable runtime reports.
#[derive(Clone, Debug)]
pub enum Error {
    /// A transaction read a table after its first table write. Read every required row before writing.
    ReadAfterWrite(String),
    /// A Storage read rejected an invalid request (unknown conversation, foreign cursor, history a
    /// document does not keep) with no durable effect. Fails only that read, not the Session.
    StorageRequest(String),
    /// The Session failed, so nothing runs or commits any more. `cause` is the first error.
    SessionFailed(Arc<Error>),
    /// A submission reached a busy conversation and was not admitted.
    ConversationBusy(crate::types::ConversationId),
    /// The caller's context was aborted.
    Aborted(AbortError),
    /// The JS `TypeError` class: a caller passed a value of the wrong shape.
    Type(String),
    /// A plain `Error`, optionally with the error that caused it (JS `cause`).
    Message {
        /// The message.
        message: String,
        /// The error that caused this one.
        cause: Option<Arc<Error>>,
    },
    /// JSONL storage found data it cannot interpret (see `JsonlCorruptionError`).
    JsonlCorruption {
        /// The message.
        message: String,
        /// The underlying error, if any.
        cause: Option<Arc<Error>>,
    },
    /// JSONL storage failed mid-write and must be reopened (see `JsonlStoragePoisonedError`).
    JsonlPoisoned(Arc<Error>),
    /// Any other error, kept as the original value so callers can downcast it.
    External(Arc<dyn std::error::Error + Send + Sync>),
}

impl Error {
    /// A plain `Error` with a message.
    pub fn msg(message: impl Into<String>) -> Self {
        Error::Message {
            message: message.into(),
            cause: None,
        }
    }

    /// A plain `Error` with a message and a cause.
    pub fn with_cause(message: impl Into<String>, cause: Error) -> Self {
        Error::Message {
            message: message.into(),
            cause: Some(Arc::new(cause)),
        }
    }

    /// A `TypeError`.
    pub fn type_error(message: impl Into<String>) -> Self {
        Error::Type(message.into())
    }

    /// A `StorageRequestError`.
    pub fn storage_request(message: impl Into<String>) -> Self {
        Error::StorageRequest(message.into())
    }

    /// A `JsonlCorruptionError`.
    pub fn corruption(message: impl Into<String>) -> Self {
        Error::JsonlCorruption {
            message: message.into(),
            cause: None,
        }
    }

    /// Wrap a foreign error, keeping it downcastable.
    pub fn external<E: std::error::Error + Send + Sync + 'static>(error: E) -> Self {
        Error::External(Arc::new(error))
    }

    /// The error that caused this one, when it records one.
    pub fn cause(&self) -> Option<&Error> {
        match self {
            Error::SessionFailed(cause) | Error::JsonlPoisoned(cause) => Some(cause),
            Error::Message { cause, .. } | Error::JsonlCorruption { cause, .. } => cause.as_deref(),
            _ => None,
        }
    }

    /// Whether this is a `StorageRequestError`.
    pub fn is_storage_request(&self) -> bool {
        matches!(self, Error::StorageRequest(_))
    }

    /// Whether this is a `SessionFailed`.
    pub fn is_session_failed(&self) -> bool {
        matches!(self, Error::SessionFailed(_))
    }

    /// Whether this is an abort caused by a cancelled context.
    pub fn is_aborted(&self) -> bool {
        matches!(self, Error::Aborted(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::ReadAfterWrite(method) => {
                write!(
                    f,
                    "Tx.{method}() cannot read tables after the first table write"
                )
            }
            Error::StorageRequest(message) | Error::Type(message) => f.write_str(message),
            Error::SessionFailed(_) => {
                f.write_str("Session failed after a storage error; close and reopen it")
            }
            Error::ConversationBusy(id) => write!(f, "Conversation {id} is busy"),
            Error::Aborted(error) => write!(f, "{error}"),
            Error::Message { message, .. } | Error::JsonlCorruption { message, .. } => {
                f.write_str(message)
            }
            Error::JsonlPoisoned(_) => {
                f.write_str("JSONL storage is poisoned and must be reopened")
            }
            Error::External(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::External(error) => Some(error.as_ref()),
            other => other
                .cause()
                .map(|cause| cause as &(dyn std::error::Error + 'static)),
        }
    }
}

impl From<AbortError> for Error {
    fn from(error: AbortError) -> Self {
        Error::Aborted(error)
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Error::external(error)
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Error::external(error)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Error::external(error)
    }
}

impl From<pi_chord::delta::DeltaError> for Error {
    fn from(error: pi_chord::delta::DeltaError) -> Self {
        Error::external(error)
    }
}

/// The message of any error-like value, never failing (port of `errorMessage`).
pub fn error_message(error: &dyn std::error::Error) -> String {
    error.to_string()
}
