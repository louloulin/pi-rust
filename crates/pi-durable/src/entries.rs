//! Typed entry kinds. Port of `src/entries.ts`.
//!
//! The data types of the built-in kinds (`ToolDiagnostic`, `CompactionReason`) belong to the harness
//! layer; the kinds themselves are plain strings, so they are defined here and the harness layer attaches
//! typed accessors.

use serde::de::DeserializeOwned;

use crate::error::{Error, Result};
use crate::types::{EntryDraft, EntryRecord};

/// A typed entry kind whose [`Entry::is`] guard narrows by `EntryRecord::kind`.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Entry {
    kind: String,
}

/// Define an entry kind (`defineEntry`). Rejects an empty kind.
pub fn define_entry(kind: impl Into<String>) -> Result<Entry> {
    let kind = kind.into();
    if kind.is_empty() {
        return Err(Error::type_error("Entry kind must be a non-empty string"));
    }
    Ok(Entry { kind })
}

impl Entry {
    /// The persisted kind.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// Whether `entry` has this kind.
    pub fn is(&self, entry: Option<&EntryRecord>) -> bool {
        entry.is_some_and(|entry| entry.kind == self.kind)
    }

    /// The entry itself when it has this kind (`Tx.entry(token, id)` narrowing).
    pub fn narrow<'a>(&self, entry: Option<&'a EntryRecord>) -> Option<&'a EntryRecord> {
        entry.filter(|entry| entry.kind == self.kind)
    }

    /// The typed `data` payload of an entry of this kind; `None` when the kind differs or `data` is absent.
    pub fn data<D: DeserializeOwned>(&self, entry: &EntryRecord) -> Result<Option<D>> {
        if entry.kind != self.kind {
            return Ok(None);
        }
        match &entry.data {
            Some(data) => Ok(Some(serde_json::from_value(data.clone())?)),
            None => Ok(None),
        }
    }

    /// A draft of this kind (the token supplies `kind`).
    pub fn draft(&self) -> EntryDraft {
        EntryDraft::new(self.kind.clone())
    }
}

/// Kind of user input entries: `model` is `[UserMessage]`. Written by submissions.
pub const USER_ENTRY_KIND: &str = "pi.user";
/// Kind of provider results with any stop reason: `model` is `[AssistantMessage]`.
pub const ASSISTANT_ENTRY_KIND: &str = "pi.assistant";
/// Kind of positional prompt and tool change entries: `model` is `[SystemMessage]` with empty `content`.
pub const SYSTEM_ENTRY_KIND: &str = "pi.system";
/// Kind of tool result entries; `data` is `{ diagnostics: ToolDiagnostic[] }`.
pub const TOOL_RESULT_ENTRY_KIND: &str = "pi.tool-result";
/// Kind of context reset entries: always `head: "self"`.
pub const RESET_ENTRY_KIND: &str = "pi.reset";
/// Kind of compaction summary entries; `data` is `{ reason: CompactionReason }`.
pub const COMPACTION_ENTRY_KIND: &str = "pi.compaction";

macro_rules! builtin_entry {
    ($(#[$meta:meta])* $fn_name:ident, $kind:expr) => {
        $(#[$meta])*
        pub fn $fn_name() -> Entry {
            Entry { kind: $kind.to_owned() }
        }
    };
}

builtin_entry!(
    /// `UserEntry`.
    user_entry,
    USER_ENTRY_KIND
);
builtin_entry!(
    /// `AssistantEntry`.
    assistant_entry,
    ASSISTANT_ENTRY_KIND
);
builtin_entry!(
    /// `SystemEntry`.
    system_entry,
    SYSTEM_ENTRY_KIND
);
builtin_entry!(
    /// `ToolResultEntry`.
    tool_result_entry,
    TOOL_RESULT_ENTRY_KIND
);
builtin_entry!(
    /// `ResetEntry`.
    reset_entry,
    RESET_ENTRY_KIND
);
builtin_entry!(
    /// `CompactionEntry`.
    compaction_entry,
    COMPACTION_ENTRY_KIND
);
