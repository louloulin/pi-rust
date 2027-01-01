//! The `pi.provider` document: stable provider-facing identity of one conversation. Port of `harness/provider.ts`.

use std::sync::LazyLock;

use pi_chord::context::Context;
use serde::{Deserialize, Serialize};

use super::docs::read_doc;
use super::messages::uuid;
use super::runtime::TaskRuntime;
use crate::documents::{define_doc, DocToken};
use crate::error::{Error, Result};
use crate::types::{DocumentSemantics, ForkPolicy, HistoryPolicy};

/// Stable provider-facing identity of one conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderState {
    /// The session id sent to the provider.
    pub session_id: String,
}

static PROVIDER_DOC: LazyLock<DocToken> = LazyLock::new(|| {
    define_doc(
        "pi.provider",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Latest,
            fork: ForkPolicy::Initial,
        },
        || {
            let mut object = crate::types::JsonObject::new();
            object.insert("sessionId".into(), uuid().into());
            object
        },
    )
    .checkpoint_when(|_, _, _| true)
    .build()
    .expect("pi.provider definition is valid")
});

/// Built-in provider state; every fork starts with a fresh identity instead of copying its parent.
pub fn provider_doc() -> &'static DocToken {
    &PROVIDER_DOC
}

/// Return the persisted identity without writing in the normal path. A legacy conversation without `pi.provider` gets
/// one migration commit whose `tx.doc()` runs `initial()` before the provider request starts.
pub async fn ensure_provider_session_id(
    runtime: &TaskRuntime,
    context: &Context,
) -> Result<String> {
    let conversation_id = runtime.conversation_id();
    if let Some(existing) = runtime
        .snapshot_as::<ProviderState>(provider_doc(), conversation_id, context)
        .await?
    {
        return Ok(existing.session_id);
    }
    let created = std::sync::Arc::new(parking_lot::Mutex::new(None::<String>));
    let slot = created.clone();
    runtime
        .commit(
            move |tx, _| {
                let slot = slot.clone();
                async move {
                    let state: ProviderState =
                        read_doc(&tx, provider_doc(), conversation_id).await?;
                    *slot.lock() = Some(state.session_id);
                    Ok(None)
                }
            },
            context,
        )
        .await?;
    let id = created.lock().take();
    id.ok_or_else(|| {
        Error::msg(format!(
            "Conversation {conversation_id} has no provider session ID"
        ))
    })
}
