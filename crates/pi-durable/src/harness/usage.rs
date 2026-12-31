//! The `pi.usage` document: a conversation's own spend. Port of `harness/usage.ts`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::docs::update_doc;
use super::messages::add_usage;
use crate::documents::{define_doc, DocToken};
use crate::error::Result;
use crate::ids::ConversationId;
use crate::session::Tx;
use crate::types::{DocumentSemantics, ForkPolicy, HistoryPolicy, JsonObject};

/// Ledger of one conversation's own spend: its entries, and compaction summarization attempts, which have none.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageState {
    /// Assistant entries and summarization attempts, keyed `provider/modelId`.
    #[serde(default)]
    pub models: JsonObject,
    /// Tool results, keyed by tool name; their usage has no model identity.
    #[serde(default)]
    pub tools: JsonObject,
}

static USAGE_DOC: LazyLock<DocToken> = LazyLock::new(|| {
    define_doc(
        "pi.usage",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Latest,
            fork: ForkPolicy::Initial,
        },
        || {
            let mut object = JsonObject::new();
            object.insert("models".into(), Value::Object(JsonObject::new()));
            object.insert("tools".into(), Value::Object(JsonObject::new()));
            object
        },
    )
    .checkpoint_when(|_, _, _| true)
    .build()
    .expect("pi.usage definition is valid")
});

/// Built-in usage document.
pub fn usage_doc() -> &'static DocToken {
    &USAGE_DOC
}

/// Which bucket of the ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageBucket {
    /// `models`.
    Models,
    /// `tools`.
    Tools,
}

/// Add `usage` to one bucket of the conversation's `pi.usage`, in the commit that records the response.
pub async fn record_usage(
    tx: &Tx,
    conversation_id: ConversationId,
    bucket: UsageBucket,
    key: &str,
    usage: &Value,
) -> Result<()> {
    update_doc::<UsageState, _>(tx, usage_doc(), conversation_id, |state| {
        let totals = match bucket {
            UsageBucket::Models => &mut state.models,
            UsageBucket::Tools => &mut state.tools,
        };
        let mut total = totals
            .get(key)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_else(|| {
                let mut fresh = JsonObject::new();
                if let Some(object) = super::messages::zero_usage().as_object() {
                    fresh = object.clone();
                }
                fresh
            });
        add_usage(&mut total, usage);
        totals.insert(key.to_owned(), Value::Object(total));
    })
    .await
}

/// Add every bucket of `state` into `sum`.
pub fn add_usage_state(sum: &mut UsageState, state: &UsageState) {
    for (target, source) in [
        (&mut sum.models, &state.models),
        (&mut sum.tools, &state.tools),
    ] {
        for (key, usage) in source {
            let mut total = target
                .get(key)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_else(|| {
                    super::messages::zero_usage()
                        .as_object()
                        .cloned()
                        .unwrap_or_default()
                });
            add_usage(&mut total, usage);
            target.insert(key.clone(), Value::Object(total));
        }
    }
}
