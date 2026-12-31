//! Typed record IDs and commit sequences. Port of `src/ids.ts` and the `Id`/`Seq` brands of `types.ts`.
//!
//! The TypeScript package erases brands to plain numbers; the Rust port uses transparent newtypes so
//! the serialized form is the same JSON integer. IDs share one numeric namespace (see
//! `Storage::mint_id`), so a raw `u64` can be turned into any kind at a trusted boundary.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Largest integer JavaScript represents exactly; IDs above it cannot round-trip through the TypeScript package.
pub const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// A numeric record identity of one kind.
pub trait RecordId: Copy + From<u64> + fmt::Debug + Send + Sync + 'static {
    /// The erased number.
    fn get(self) -> u64;
}

macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub u64);

        impl From<u64> for $name {
            fn from(value: u64) -> Self {
                $name(value)
            }
        }

        impl From<$name> for u64 {
            fn from(value: $name) -> u64 {
                value.0
            }
        }

        impl RecordId for $name {
            fn get(self) -> u64 {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }
    };
}

define_id!(
    /// Identifies a conversation (transcript scope).
    ConversationId
);
define_id!(
    /// Identifies an immutable transcript entry.
    EntryId
);
define_id!(
    /// Identifies a durable task.
    TaskId
);
define_id!(
    /// Identifies an admitted submission.
    SubmissionId
);
define_id!(
    /// Identifies one create-to-retire document incarnation.
    DocumentId
);

/// Strictly increasing sequence assigned to one atomic storage commit; gaps are permitted.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Seq(pub u64);

impl fmt::Display for Seq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The root conversation always uses this reserved ID.
pub const ROOT_CONVERSATION_ID: ConversationId = ConversationId(1);
