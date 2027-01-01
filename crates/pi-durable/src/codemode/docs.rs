//! Documents and detail types of durable code mode. The stored shapes are those of `codemode/codemode.ts`, so a
//! database written by either implementation reads the same.
//!
//! - `pi.codemode.run` (task scope): the start data, written once before the VM starts, and the outcome, written once
//!   when the call decides it, so a rerun after that returns it without a VM.
//! - `pi.codemode.journal` (task scope): one entry per delivered result, in delivery order.
//! - `pi.codemode.store` (conversation scope, rewindable, copied as of the fork point): what scripts keep with
//!   `store()` and read with `load()`.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::documents::{define_doc, DocToken};
use crate::types::{DocumentSemantics, ForkPolicy, HistoryPolicy, JsonObject};

/// Version of everything in this module that turns stored results into what a script sees: result mapping, globals,
/// start data. Bump it when that changes, so a call started before an upgrade is not replayed by different code.
pub const CODEMODE_MODULE_VERSION: u32 = 2;

/// Name of the code mode tool.
pub const CODEMODE_TOOL_NAME: &str = "codemode";

fn is_false(value: &bool) -> bool {
    !*value
}

/// One tool as the script sees it: `tools.<jsName>`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclaredTool {
    /// The tool's name.
    pub name: String,
    /// The identifier scripts use.
    pub js_name: String,
    /// The tool's sample: description and declaration.
    pub description: String,
    /// The tool declares `structured_output_schema`, so an error result with a value resolves with it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub structured: bool,
    /// An internal tool of this extension (`pi.codemode.*`), which scripts reach only through a global such as
    /// `models.classify()`; never in `tools`, `ALL_TOOLS`, or tool search.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
}

/// A namespace as the start data records it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartNamespace {
    /// Namespace name.
    pub name: String,
    /// Description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Names of its tools.
    pub tools: Vec<String>,
}

/// A global as the start data records it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartGlobal {
    /// Name.
    pub name: String,
    /// Receives all call arguments as a list.
    pub spread: bool,
}

/// What a call starts with; a rerun starts the VM from exactly this.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Start {
    /// [`CODEMODE_MODULE_VERSION`] at the first run.
    pub version: u32,
    /// The VM clock's start, in ms since the epoch.
    pub started_at: u64,
    /// Seeds `Math.random()`.
    pub seed: u32,
    /// The VM's fingerprint, recorded by the first run before any call is admitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// `started_at + timeout_ms` when the script set one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<u64>,
    /// The callable tools.
    pub tools: Vec<DeclaredTool>,
    /// The namespaces of the tools, as `describeNamespace()` and `searchTools()` see them.
    pub namespaces: Vec<StartNamespace>,
    /// The globals.
    pub globals: Vec<StartGlobal>,
    /// `max_output_tokens` of the script's options line, or the default.
    pub max_output_tokens: u64,
    /// The conversation's `store()` values at the start.
    pub store: BTreeMap<String, Value>,
}

/// Value of `pi.codemode.run`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunState {
    /// The start data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<Start>,
    /// Directory of the result's files (the full output, images), created once: a rerun writes the same files again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_dir: Option<String>,
    /// The outcome, decided once: `{ output, isError, details }`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
}

/// A global's call and outcome; a tool's result is its nested call's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JournalGlobal {
    /// The global's name.
    pub name: String,
    /// The arguments the script passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    /// The outcome: `{ ok: true, value? }` or `{ ok: false, message, properties? }`.
    pub outcome: Value,
}

/// One delivered result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalEntry {
    /// The VM's call ID. Its result is the entry's position + 1 (`seq`).
    pub id: u64,
    /// The VM clock while it processes this result.
    pub at: u64,
    /// Calls the VM had issued after processing this result; absent until acknowledged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued_after: Option<u64>,
    /// A global's call and outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global: Option<JournalGlobal>,
}

/// Value of `pi.codemode.journal`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalState {
    /// Delivered results, in delivery order.
    pub entries: Vec<JournalEntry>,
    /// Calls the VM had issued after the script's first run, before any result; absent until acknowledged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_issued: Option<u64>,
}

/// Value of `pi.codemode.store`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StoreState {
    /// `store()` values by key.
    pub values: BTreeMap<String, Value>,
}

static RUN_DOC: LazyLock<DocToken> = LazyLock::new(|| {
    define_doc(
        "pi.codemode.run",
        1,
        DocumentSemantics::Task,
        JsonObject::new,
    )
    .build()
    .expect("pi.codemode.run is valid")
});

static JOURNAL_DOC: LazyLock<DocToken> = LazyLock::new(|| {
    define_doc("pi.codemode.journal", 1, DocumentSemantics::Task, || {
        let mut object = JsonObject::new();
        object.insert("entries".into(), Value::Array(Vec::new()));
        object
    })
    .build()
    .expect("pi.codemode.journal is valid")
});

static STORE_DOC: LazyLock<DocToken> = LazyLock::new(|| {
    define_doc(
        "pi.codemode.store",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Rewindable,
            fork: ForkPolicy::AsOf,
        },
        || {
            let mut object = JsonObject::new();
            object.insert("values".into(), Value::Object(JsonObject::new()));
            object
        },
    )
    .build()
    .expect("pi.codemode.store is valid")
});

/// `pi.codemode.run`, a document of the code mode call's task ([`RunState`]).
pub fn codemode_run_doc() -> &'static DocToken {
    &RUN_DOC
}

/// `pi.codemode.journal`, a document of the code mode call's task ([`JournalState`]).
pub fn codemode_journal_doc() -> &'static DocToken {
    &JOURNAL_DOC
}

/// `pi.codemode.store`, a document of the conversation ([`StoreState`]).
pub fn codemode_store_doc() -> &'static DocToken {
    &STORE_DOC
}

/// One tool call a script made, as the code mode call's details show it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeNestedCall {
    /// The VM's number for the call; its nested call ID is `<callId>/c<id>`.
    pub id: u64,
    /// The tool's name.
    pub name: String,
    /// Compact JSON of the arguments, cut for display.
    pub args: String,
    /// `running`, `ok`, `error` or `cancelled`.
    pub status: String,
    /// Execution time of the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Error text, cut for display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The code mode call's details, in its result: its tool calls in the order it made them, with their status. Calls to
/// globals are not listed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeToolDetails {
    /// The tool calls.
    pub calls: Vec<CodemodeNestedCall>,
    /// Temp file with the complete text output, when the output was cut to its token budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_output_path: Option<String>,
}
