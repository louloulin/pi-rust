//! Error codes callers see — port of `packages/chord/src/errors.ts`.
//!
//! One [`ChordError`] carries a [`ChordErrorCode`], an optional finer
//! `reason` (for logs and tests: `invalid` + `args`, `result`, `state`, ...),
//! and a message. A refused or aborted reload keeps the code of its cause.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Error codes callers see.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChordErrorCode {
    /// The call was cancelled.
    Aborted,
    /// Provider and consumer contracts do not match.
    ContractMismatch,
    /// The principal may not do this.
    Forbidden,
    /// The object or reference no longer exists.
    Gone,
    /// Arguments, results, state or input failed validation.
    Invalid,
    /// The object is not in the variant that has this member.
    NotInVariant,
    /// A state value is read before it exists.
    NotReady,
    /// The reference was released.
    Released,
    /// A newer request replaced this one (retryable).
    Superseded,
    /// The provider cannot be reached or failed.
    Unavailable,
    /// A concurrent upgrade changed the target (retryable).
    UpgradeConflict,
    /// The peer must upgrade before this works.
    UpgradeRequired,
}

/// Every code, in upstream order (`CHORD_ERROR_CODES`).
pub const CHORD_ERROR_CODES: [ChordErrorCode; 12] = [
    ChordErrorCode::Aborted,
    ChordErrorCode::ContractMismatch,
    ChordErrorCode::Forbidden,
    ChordErrorCode::Gone,
    ChordErrorCode::Invalid,
    ChordErrorCode::NotInVariant,
    ChordErrorCode::NotReady,
    ChordErrorCode::Released,
    ChordErrorCode::Superseded,
    ChordErrorCode::Unavailable,
    ChordErrorCode::UpgradeConflict,
    ChordErrorCode::UpgradeRequired,
];

impl ChordErrorCode {
    /// The wire / log spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Aborted => "aborted",
            Self::ContractMismatch => "contract_mismatch",
            Self::Forbidden => "forbidden",
            Self::Gone => "gone",
            Self::Invalid => "invalid",
            Self::NotInVariant => "not_in_variant",
            Self::NotReady => "not_ready",
            Self::Released => "released",
            Self::Superseded => "superseded",
            Self::Unavailable => "unavailable",
            Self::UpgradeConflict => "upgrade_conflict",
            Self::UpgradeRequired => "upgrade_required",
        }
    }

    /// Whether retrying the same request can succeed.
    pub fn retryable(self) -> bool {
        matches!(self, Self::Superseded | Self::UpgradeConflict)
    }
}

impl fmt::Display for ChordErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An error with a Chord code.
#[derive(Clone, Debug, PartialEq)]
pub struct ChordError {
    /// The code callers match on.
    pub code: ChordErrorCode,
    /// Finer cause inside the code.
    pub reason: Option<String>,
    /// The message without the `code/reason: ` prefix.
    pub message: String,
    /// Structured details (for example the first schema errors).
    pub details: Option<Value>,
}

impl ChordError {
    /// An error without a reason.
    pub fn new(code: ChordErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            reason: None,
            message: message.into(),
            details: None,
        }
    }

    /// An error with a reason.
    pub fn with_reason(
        code: ChordErrorCode,
        reason: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code,
            reason: Some(reason.into()),
            message: message.into(),
            details: None,
        }
    }

    /// Whether retrying the same request can succeed.
    pub fn retryable(&self) -> bool {
        self.code.retryable()
    }

    /// `is_chord_error(error, code)`: true when the code matches.
    pub fn is(&self, code: ChordErrorCode) -> bool {
        self.code == code
    }
}

impl fmt::Display for ChordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.reason {
            Some(reason) => write!(f, "{}/{}: {}", self.code, reason, self.message),
            None => write!(f, "{}: {}", self.code, self.message),
        }
    }
}

impl std::error::Error for ChordError {}

/// For factories and methods refusing a principal.
pub fn forbidden(message: impl Into<String>) -> ChordError {
    ChordError::new(ChordErrorCode::Forbidden, message)
}

/// An `invalid` error with a reason and optional details.
pub fn invalid(
    reason: impl Into<String>,
    message: impl Into<String>,
    details: Option<Value>,
) -> ChordError {
    ChordError {
        details,
        ..ChordError::with_reason(ChordErrorCode::Invalid, reason, message)
    }
}

/// Wrap a foreign error as `unavailable`, keeping a Chord error as it is.
pub fn as_chord_error(
    error: Box<dyn std::error::Error + Send + Sync + 'static>,
    context: &str,
) -> ChordError {
    match error.downcast::<ChordError>() {
        Ok(chord) => *chord,
        Err(other) => ChordError::new(ChordErrorCode::Unavailable, format!("{context}: {other}")),
    }
}

/// Results of Chord operations.
pub type ChordResult<T> = Result<T, ChordError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_carries_code_and_reason() {
        assert_eq!(forbidden("no").to_string(), "forbidden: no");
        assert_eq!(
            invalid("args", "bad", None).to_string(),
            "invalid/args: bad"
        );
    }

    #[test]
    fn only_superseded_and_upgrade_conflict_retry() {
        for code in CHORD_ERROR_CODES {
            let expected = matches!(
                code,
                ChordErrorCode::Superseded | ChordErrorCode::UpgradeConflict
            );
            assert_eq!(code.retryable(), expected, "{code}");
        }
    }

    #[test]
    fn codes_round_trip_through_serde() {
        for code in CHORD_ERROR_CODES {
            let text = serde_json::to_string(&code).unwrap();
            assert_eq!(text, format!("\"{}\"", code.as_str()));
            assert_eq!(serde_json::from_str::<ChordErrorCode>(&text).unwrap(), code);
        }
    }

    #[test]
    fn foreign_errors_become_unavailable() {
        let foreign: Box<dyn std::error::Error + Send + Sync> = "boom".into();
        let wrapped = as_chord_error(foreign, "link");
        assert_eq!(wrapped.code, ChordErrorCode::Unavailable);
        assert_eq!(wrapped.message, "link: boom");
        let kept = as_chord_error(Box::new(forbidden("x")), "link");
        assert_eq!(kept.code, ChordErrorCode::Forbidden);
    }
}
