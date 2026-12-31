//! Shared helpers for the integration tests: one sandbox per place a VM can run.
#![allow(dead_code)]

use futures::future::BoxFuture;
use pi_codemode::{
    serve_codemode_remote, CodemodeRemote, CodemodeResult, CodemodeSandbox, CodemodeTool,
    ExecuteOptions, HostOptions, InlineOptions, RemoteExchange, RemoteOptions, RemoteRequest,
    SandboxOptions, ServeOptions,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// Small, so runaway scripts on the in-thread backends end quickly.
pub const INTERRUPT_BUDGET: u64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Host,
    Inline,
    Remote,
}

/// Round trip through JSON, as a transport between processes would do (the Rust counterpart of
/// `structuredClone` in the TypeScript tests).
pub fn clone_json<T: Serialize + DeserializeOwned>(value: &T) -> T {
    serde_json::from_value(serde_json::to_value(value).expect("serialize")).expect("deserialize")
}

/// A remote that serves executions in process and clones every message.
pub struct InProcessRemote {
    pub serve: ServeOptions,
    /// Holds the reply to the first result back, so later results reach the VM before it.
    pub delay_first_reply: bool,
}

impl CodemodeRemote for InProcessRemote {
    fn execute(
        &self,
        request: RemoteRequest,
        exchange: RemoteExchange,
    ) -> BoxFuture<'static, Result<(), String>> {
        let request = clone_json(&request);
        let serve = self.serve;
        let delay = self.delay_first_reply;
        let wrapped: RemoteExchange = Arc::new(move |messages| {
            let exchange = exchange.clone();
            Box::pin(async move {
                let reply = clone_json(&exchange(clone_json(&messages)).await?);
                if delay {
                    if let pi_codemode::RemoteReply::Result(result) = &reply {
                        if result.seq == Some(1) {
                            tokio::time::sleep(Duration::from_millis(30)).await;
                        }
                    }
                }
                Ok(reply)
            })
        });
        Box::pin(async move {
            serve_codemode_remote(request, wrapped, serve).await;
            Ok(())
        })
    }
}

pub fn remote_options(serve: ServeOptions, delay_first_reply: bool) -> RemoteOptions {
    RemoteOptions {
        remote: Arc::new(move || {
            Ok(Arc::new(InProcessRemote {
                serve,
                delay_first_reply,
            }) as Arc<dyn CodemodeRemote>)
        }),
        interrupt_budget: None,
    }
}

pub fn new_sandbox(backend: Backend, options: SandboxOptions) -> CodemodeSandbox {
    new_sandbox_with_budget(backend, options, INTERRUPT_BUDGET)
}

pub fn new_sandbox_with_budget(
    backend: Backend,
    options: SandboxOptions,
    budget: u64,
) -> CodemodeSandbox {
    let result = match backend {
        Backend::Host => CodemodeSandbox::host(options, HostOptions::default()),
        Backend::Inline => CodemodeSandbox::inline(
            options,
            InlineOptions {
                interrupt_budget: budget,
                ..InlineOptions::default()
            },
        ),
        Backend::Remote => CodemodeSandbox::remote(
            options,
            remote_options(
                ServeOptions {
                    max_interrupt_budget: Some(budget),
                    max_memory_limit_bytes: None,
                },
                false,
            ),
        ),
    };
    result.expect("valid sandbox options")
}

pub fn create_sandbox(backend: Backend, tools: Vec<CodemodeTool>) -> CodemodeSandbox {
    new_sandbox(
        backend,
        SandboxOptions {
            tools,
            timeout: Some(Duration::from_secs(10)),
            ..SandboxOptions::default()
        },
    )
}

pub async fn run(sandbox: &CodemodeSandbox, code: &str) -> CodemodeResult {
    sandbox
        .execute(code, ExecuteOptions::default())
        .await
        .expect("sandbox is open")
}

/// The value of a successful result, `Null` for `undefined`; panics with the error otherwise.
pub fn ok_value(result: &CodemodeResult) -> Value {
    match &result.outcome {
        Ok(ok) => ok.value.clone().unwrap_or(Value::Null),
        Err(error) => panic!("script failed: {error:?}\noutput: {:?}", result.output),
    }
}

pub fn echo() -> CodemodeTool {
    CodemodeTool::sync("echo", Ok)
}

/// Declares one `#[tokio::test]` per backend for an `async fn(Backend)`.
#[macro_export]
macro_rules! backend_tests {
    ($($name:ident),+ $(,)?) => {
        $(
            mod $name {
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                async fn host() { super::$name($crate::common::Backend::Host).await }
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                async fn inline() { super::$name($crate::common::Backend::Inline).await }
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                async fn remote() { super::$name($crate::common::Backend::Remote).await }
            }
        )+
    };
}
