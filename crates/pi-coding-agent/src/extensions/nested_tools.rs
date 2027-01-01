//! `ctx.tools` / `ctx.executeTool()` of an extension tool's `execute` context.
//!
//! Upstream's `ExtensionToolContext` lets a tool run other tools "through the same validation,
//! hooks, and permission checks as model-issued calls". The Rust port already has that pipeline
//! for codemode scripts ([`CodemodeHost`]): argument preparation and validation, the permission
//! gate, `tool_call` / `tool_result` hooks, abort handling, `<caller id>/<n>` numbering and the
//! nested-call record. This module only adapts it to the extension host's
//! [`NestedToolRunner`] port, so a JS tool's `ctx.executeTool()` and a codemode script's
//! `tools.x()` are the same code path.
//!
//! Late binding: the host is built before the session's final executor exists (the executor is
//! layered over the host's own tools), so the runner handed to the host is a [`NestedToolSlot`]
//! that [`NestedToolSlot::install`] fills once the executor chain is complete. Until then
//! `ctx.tools` is empty and `ctx.executeTool()` answers an `isError` outcome.
//!
//! Known limits, shared with the codemode path: nested tool results carry no `usage`, the
//! `signal` / `onUpdate` of `ExecuteToolOptions` are not forwarded across the
//! host bridge (see the shim's `__pi_execute_nested_tool`).

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use parking_lot::RwLock;
use pi_extensions::{BuiltinToolDefinition, NestedToolOutcome, NestedToolRunner};
use pi_protocol::Content;
use serde_json::Value;

use crate::codemode_tool::CodemodeHost;
use crate::tool_executor::SessionEnvironmentSlot;
use crate::tools::AbortLike;

struct Installed {
    host: Arc<CodemodeHost>,
    cwd: PathBuf,
    session: SessionEnvironmentSlot,
}

/// The [`NestedToolRunner`] of one extension host, bound to the tool pipeline after load.
#[derive(Default)]
pub struct NestedToolSlot {
    installed: RwLock<Option<Installed>>,
}

impl std::fmt::Debug for NestedToolSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NestedToolSlot")
            .field("installed", &self.installed.read().is_some())
            .finish()
    }
}

impl NestedToolSlot {
    /// Bind the slot to the pipeline nested calls run through. A second call replaces the first
    /// (a `/reload` rebuilds the executor).
    pub fn install(&self, host: Arc<CodemodeHost>, cwd: PathBuf, session: SessionEnvironmentSlot) {
        *self.installed.write() = Some(Installed { host, cwd, session });
    }

    /// Whether [`Self::install`] has run.
    pub fn is_installed(&self) -> bool {
        self.installed.read().is_some()
    }
}

fn error_outcome(caller_id: &str, text: &str) -> NestedToolOutcome {
    NestedToolOutcome {
        tool_call_id: format!("{caller_id}/0"),
        content: vec![serde_json::json!({"type": "text", "text": text})],
        is_error: true,
        details: None,
        duration_ms: None,
    }
}

impl NestedToolRunner for NestedToolSlot {
    fn tools(&self) -> Vec<BuiltinToolDefinition> {
        let Some(host) = self.installed.read().as_ref().map(|i| i.host.clone()) else {
            return Vec::new();
        };
        host.callable_tools()
            .iter()
            .map(|tool| BuiltinToolDefinition {
                name: tool.name().to_string(),
                label: tool.label().to_string(),
                description: tool.description().to_string(),
                parameters: tool.parameters(),
            })
            .collect()
    }

    fn run<'a>(
        &'a self,
        caller_id: String,
        name: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = NestedToolOutcome> + Send + 'a>> {
        Box::pin(async move {
            let (host, cwd, session) = {
                let guard = self.installed.read();
                match guard.as_ref() {
                    Some(installed) => (
                        installed.host.clone(),
                        installed.cwd.clone(),
                        installed.session.read().clone(),
                    ),
                    None => {
                        return error_outcome(
                            &caller_id,
                            "ctx.executeTool is not ready: the tool pipeline is not bound yet",
                        )
                    }
                }
            };
            let started = Instant::now();
            let result = host
                .execute_by_name(&caller_id, &name, args, AbortLike::none(), cwd, session)
                .await;
            let mut content = vec![serde_json::to_value(&*result.content).unwrap_or(Value::Null)];
            content.extend(
                result
                    .images
                    .iter()
                    .filter_map(|image| serde_json::to_value(Content::Image(image.clone())).ok()),
            );
            NestedToolOutcome {
                tool_call_id: result.tool_call_id,
                content,
                is_error: result.is_error,
                details: result.details,
                duration_ms: Some(started.elapsed().as_millis() as u64),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codemode_tool::NestedHooks;
    use crate::tool_executor::BuiltinToolExecutor;

    fn bound_slot(cwd: &std::path::Path) -> NestedToolSlot {
        let executor: Arc<dyn pi_agent_core::tools::ToolExecutor> =
            Arc::new(BuiltinToolExecutor::with_default_tools().with_cwd(cwd.to_path_buf()));
        let host = Arc::new(CodemodeHost::new(
            executor,
            None,
            NestedHooks::default(),
            None,
        ));
        let slot = NestedToolSlot::default();
        slot.install(host, cwd.to_path_buf(), Arc::default());
        slot
    }

    #[test]
    fn an_unbound_slot_lists_nothing_and_answers_an_error_outcome() {
        let slot = NestedToolSlot::default();
        assert!(slot.tools().is_empty());
        let outcome = futures::executor::block_on(slot.run(
            "call-1".into(),
            "read".into(),
            serde_json::json!({}),
        ));
        assert!(outcome.is_error);
        assert!(!slot.is_installed());
    }

    #[tokio::test]
    async fn nested_calls_run_the_tool_pipeline_and_number_under_the_caller() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("note.txt"), "hello nested").expect("write");
        let slot = bound_slot(dir.path());
        assert!(slot.is_installed());
        let listed: Vec<String> = slot.tools().into_iter().map(|tool| tool.name).collect();
        assert!(listed.iter().any(|name| name == "read"), "{listed:?}");
        // The codemode / tool_search tools are model-only: never callable.
        assert!(!listed.iter().any(|name| name == "codemode"));

        let ok = slot
            .run(
                "call-7".into(),
                "read".into(),
                serde_json::json!({"path": "note.txt"}),
            )
            .await;
        assert!(!ok.is_error, "{ok:?}");
        assert_eq!(ok.tool_call_id, "call-7/1");
        assert!(
            ok.content[0]["text"]
                .as_str()
                .unwrap()
                .contains("hello nested"),
            "{ok:?}"
        );
        assert!(ok.duration_ms.is_some());

        let second = slot
            .run(
                "call-7".into(),
                "read".into(),
                serde_json::json!({"path": "note.txt"}),
            )
            .await;
        assert_eq!(second.tool_call_id, "call-7/2");

        // Failures come back as `is_error` outcomes, never as a panic or an Err.
        let unknown = slot
            .run(
                "call-7".into(),
                "no_such_tool".into(),
                serde_json::json!({}),
            )
            .await;
        assert!(unknown.is_error);
        assert!(unknown.content[0]["text"]
            .as_str()
            .unwrap()
            .contains("not found"));
        let invalid = slot
            .run(
                "call-7".into(),
                "read".into(),
                serde_json::json!({"path": 5}),
            )
            .await;
        assert!(invalid.is_error, "{invalid:?}");
    }
}
