//! Messages between the host (the side that owns tools, deadlines, and results) and a VM.
//!
//! Tool arguments, results, and values cross as JSON strings: a VM passes them into and out of
//! QuickJS as strings and never builds structured values itself. Every type here is serde
//! serializable, so a transport (a socket, an RPC) can carry them unchanged.

use crate::types::{CallTarget, CodemodeDuring, CodemodeOutputItem};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Everything a VM needs to run one script, independent of where it runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmStartData {
    pub code: String,
    pub tools: Vec<VmTool>,
    pub globals: Vec<VmGlobal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit_bytes: Option<usize>,
    /// Snapshot for `load()`: key to JSON text.
    pub store: BTreeMap<String, String>,
    /// Run deterministically (`CodemodeSandbox::start`): UTC, a virtual clock starting at
    /// `started_at` (ms since the epoch) that moves only with delivered results, randomness from
    /// `seed`, no `WeakRef`, results applied in `seq` order, and `started`/`idle` messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deterministic: Option<Deterministic>,
}

/// `js_name` is the identifier the script uses; `description` is listed in `ALL_TOOLS`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmTool {
    pub name: String,
    pub js_name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmGlobal {
    pub name: String,
    pub spread: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Deterministic {
    pub started_at: f64,
    pub seed: u32,
}

/// What a VM reports to its host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum VmToHost {
    /// The script called a tool or global. `args` is JSON text, absent for `undefined`.
    Call {
        id: u64,
        target: CallTarget,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<String>,
    },
    Output {
        item: CodemodeOutputItem,
    },
    /// The script ended. With `ok`: `value` is the JSON text of the return value (absent for
    /// `undefined`) and `writes` a JSON array of `[key, json]` for `store()` and `[key]` for
    /// deletions. Without `ok`: `error` is the JSON text of `{ name?, message, stack? }`.
    /// Deterministic mode: `during` is the result the VM was processing when the script
    /// finished (0: its first run) and the calls issued by then.
    Done {
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        writes: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        during: Option<CodemodeDuring>,
    },
    /// The VM failed outside the script's control.
    Crash {
        message: String,
    },
    /// Deterministic mode, before the script runs: what the VM is, so a replay can refuse a
    /// different one.
    Started {
        fingerprint: String,
    },
    /// Deterministic mode, after the script waits again: having processed result `seq` (0: the
    /// script's first run), it has issued `issued` calls in total.
    Idle {
        seq: u64,
        issued: u64,
    },
}

impl VmToHost {
    /// `done` or `crash`: the VM will report nothing more of use.
    pub fn is_terminal(&self) -> bool {
        matches!(self, VmToHost::Done { .. } | VmToHost::Crash { .. })
    }
}

/// The answer to a call. `payload` is the JSON result when `ok`, otherwise the error message.
/// Deterministic mode: `seq` numbers the results from 1 in the order the VM applies them, and the
/// VM's clock reads `now` while it processes this one.
///
/// On the wire it carries `type: "result"`, like the TypeScript `HostToWorkerMessage`; absent
/// options are omitted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "HostToVmWire", into = "HostToVmWire")]
pub struct HostToVm {
    pub id: u64,
    pub ok: bool,
    pub payload: Option<String>,
    pub seq: Option<u64>,
    pub now: Option<f64>,
    /// Deterministic mode, `ok: false`: a JSON object whose properties the script's `Error` gets.
    pub properties: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ResultTag {
    Result,
}

#[derive(Serialize, Deserialize)]
struct HostToVmWire {
    r#type: ResultTag,
    id: u64,
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    payload: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    now: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    properties: Option<String>,
}

impl From<HostToVmWire> for HostToVm {
    fn from(w: HostToVmWire) -> Self {
        Self {
            id: w.id,
            ok: w.ok,
            payload: w.payload,
            seq: w.seq,
            now: w.now,
            properties: w.properties,
        }
    }
}

impl From<HostToVm> for HostToVmWire {
    fn from(m: HostToVm) -> Self {
        Self {
            r#type: ResultTag::Result,
            id: m.id,
            ok: m.ok,
            payload: m.payload,
            seq: m.seq,
            now: m.now,
            properties: m.properties,
        }
    }
}
