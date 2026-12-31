//! Runs the VM in another isolate, reached over an exchange such as a socket or RPC stub, while
//! tools keep running in the caller.
//!
//! Problem: a VM on the calling thread blocks that thread while the script computes. In a process
//! that serves an interactive session, a CPU-heavy script would stall every other request of the
//! session (including the user's abort) until its interrupt budget runs out.
//!
//! Solution: the caller keeps the host role (tools, call records, deadline, abort) and the
//! remote side only runs the VM ([`serve_codemode_remote`]).
//!
//! Protocol, one `execute` per execution:
//!
//! ```text
//! client                                      remote
//! remote.execute(request, exchange) -------> starts the VM (in-thread, with interrupt budget)
//!                                   <------- exchange([...outputs, call])   one call per tool call
//! runs the tool, replies with result ------> VM continues
//!                                   <------- exchange([...outputs, done])   terminal, reply ignored
//! execute() resolves <---------------------- VM disposed
//! ```
//!
//! `exchange` is a function the client passes in; over a transport it becomes a stub that calls
//! back into the client. Output is buffered on the remote side and sent with the next call or the
//! terminal message, so a script that prints in a loop does not make one exchange per line. Each
//! `exchange` carries at most one call, so concurrent tool calls are concurrent exchanges. Calls
//! are made in order, which keeps output ordered before the call or result that follows.
//!
//! Termination: the client cannot interrupt a remote VM that is computing. When the client
//! finishes first (deadline, abort, `close()`), it answers every pending and later `exchange`
//! with [`RemoteReply::Stop`], and the remote stops the VM at that point. A script that computes
//! without calling a tool runs until its interrupt budget is used up. The remote reports that as
//! a `failure` message, which the client turns into the same `kind: timeout` error an in-thread
//! VM produces.
//!
//! Failure: if `execute` fails (the remote crashed, hit its CPU limit, or was redeployed) or
//! returns without a terminal message, the execution fails with `kind: sandbox`.
//!
//! All message types are serde serializable, so a transport can carry them as JSON.

use super::execution::{CodemodeSandbox, SandboxError, VmChannel, VmEvents, VmLauncher};
use super::inline::{InlineLauncher, DEFAULT_INTERRUPT_BUDGET};
use super::protocol::{HostToVm, VmStartData, VmToHost};
use crate::types::{CodemodeError, CodemodeErrorKind, CodemodeOutputItem, SandboxOptions};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteRequest {
    pub data: VmStartData,
    /// Requested interrupt budget. The remote may lower it, see [`ServeOptions`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupt_budget: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FailureTag {
    Failure,
}

/// What the remote sends to the client: VM messages, or a failure outside the VM bridge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RemoteMessage {
    Failure {
        r#type: FailureTag,
        error: CodemodeError,
    },
    Vm(VmToHost),
}

impl RemoteMessage {
    pub fn failure(error: CodemodeError) -> Self {
        RemoteMessage::Failure {
            r#type: FailureTag::Failure,
            error,
        }
    }
}

/// The client's answer to an exchange: the result of the call the exchange carried, `None` when
/// it carried no call, or `Stop` once the client no longer wants the execution.
///
/// Wire form (as in TypeScript `CodemodeRemoteReply`): `{"type":"result",...}`,
/// `{"type":"stop"}`, or `null`.
#[derive(Debug, Clone, PartialEq)]
pub enum RemoteReply {
    Result(HostToVm),
    Stop,
    None,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum TaggedReply {
    // The inner message carries its own `type: "result"`, so it is flattened by hand below.
    Stop,
}

impl Serialize for RemoteReply {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            RemoteReply::Result(message) => message.serialize(serializer),
            RemoteReply::Stop => TaggedReply::Stop.serialize(serializer),
            RemoteReply::None => serializer.serialize_none(),
        }
    }
}

impl<'de> Deserialize<'de> for RemoteReply {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Option::<serde_json::Value>::deserialize(deserializer)?;
        let Some(value) = value else {
            return Ok(RemoteReply::None);
        };
        match value.get("type").and_then(|t| t.as_str()) {
            Some("stop") => Ok(RemoteReply::Stop),
            Some("result") => serde_json::from_value(value)
                .map(RemoteReply::Result)
                .map_err(serde::de::Error::custom),
            _ => Err(serde::de::Error::custom("unknown remote reply")),
        }
    }
}

/// An `Err` means the transport failed.
pub type RemoteExchange = Arc<
    dyn Fn(Vec<RemoteMessage>) -> BoxFuture<'static, Result<RemoteReply, String>> + Send + Sync,
>;

/// The remote end, usually a stub for a process that runs [`serve_codemode_remote`]. Anything
/// with this method works, for example an in-process object in tests.
pub trait CodemodeRemote: Send + Sync {
    /// Resolves when the script has settled or was stopped.
    fn execute(
        &self,
        request: RemoteRequest,
        exchange: RemoteExchange,
    ) -> BoxFuture<'static, Result<(), String>>;
}

#[derive(Clone)]
pub struct RemoteOptions {
    /// Returns the remote that runs one execution, called once per `execute()`.
    pub remote: Arc<dyn Fn() -> Result<Arc<dyn CodemodeRemote>, String> + Send + Sync>,
    /// Interrupt budget requested from the remote. Default: the remote's default.
    pub interrupt_budget: Option<u64>,
}

/// Output buffered on the remote before it is flushed without waiting for a call.
const FLUSH_ITEMS: usize = 1_000;
const FLUSH_CHARS: usize = 1 << 20;

#[derive(Debug, Clone, Copy, Default)]
pub struct ServeOptions {
    /// Upper bound for a request's interrupt budget, and the budget when a request names none.
    pub max_interrupt_budget: Option<u64>,
    /// Upper bound for a request's VM memory, and the limit when a request names none.
    pub max_memory_limit_bytes: Option<usize>,
}

/// Polls a future once with a waker that does nothing. A future that is still pending must be
/// polled again with a real waker, which `tokio::spawn` or `.await` does.
fn poll_once<T>(future: &mut BoxFuture<'static, T>) -> std::task::Poll<T> {
    let waker = futures::task::noop_waker();
    let mut context = std::task::Context::from_waker(&waker);
    future.as_mut().poll(&mut context)
}

fn reply_event(result: Result<RemoteReply, String>) -> ServeEvent {
    match result {
        Ok(reply) => ServeEvent::Reply(reply),
        Err(_) => ServeEvent::ExchangeFailed,
    }
}

enum ServeEvent {
    Message(VmToHost),
    Failure(CodemodeError),
    Reply(RemoteReply),
    ExchangeFailed,
}

/// Remote side of the remote sandbox: runs one execution's VM on this thread and forwards
/// everything it reports through `exchange`. Resolves once the VM has stopped and the terminal
/// message has been delivered, or the client asked to stop. Never fails.
pub fn serve_codemode_remote(
    request: RemoteRequest,
    exchange: RemoteExchange,
    options: ServeOptions,
) -> BoxFuture<'static, ()> {
    let max_budget = options
        .max_interrupt_budget
        .unwrap_or(DEFAULT_INTERRUPT_BUDGET);
    let budget = request
        .interrupt_budget
        .unwrap_or(max_budget)
        .min(max_budget);
    let memory_limit_bytes = match (
        request.data.memory_limit_bytes,
        options.max_memory_limit_bytes,
    ) {
        (None, max) => max,
        (requested, None) => requested,
        (Some(requested), Some(max)) => Some(requested.min(max)),
    };
    let mut data = request.data;
    data.memory_limit_bytes = memory_limit_bytes;

    Box::pin(async move {
        let (tx, mut rx) = mpsc::unbounded_channel::<ServeEvent>();
        let events = {
            let failures = tx.clone();
            let messages = tx.clone();
            VmEvents::new(
                move |message| {
                    let _ = messages.send(ServeEvent::Message(message));
                },
                move |error| {
                    let _ = failures.send(ServeEvent::Failure(error));
                },
            )
        };

        let launched = InlineLauncher::new(budget).launch(data, events).await;
        let channel = match launched {
            Ok(channel) => channel,
            Err(message) => {
                let terminal =
                    RemoteMessage::failure(CodemodeError::new(CodemodeErrorKind::Sandbox, message));
                let _ = exchange(vec![terminal]).await;
                return;
            }
        };

        let mut buffered: Vec<RemoteMessage> = Vec::new();
        let mut buffered_chars = 0usize;
        // Exchanges run concurrently; their replies come back through the event queue. Each
        // exchange is polled once where it is created, so its synchronous part (delivering the
        // messages) happens in the order the VM produced them, like a function call in the
        // TypeScript original; only the wait for the reply continues in a task.
        let send = |batch: Vec<RemoteMessage>| {
            let mut pending = exchange(batch);
            let replies = tx.clone();
            match poll_once(&mut pending) {
                std::task::Poll::Ready(result) => {
                    let _ = replies.send(reply_event(result));
                }
                std::task::Poll::Pending => {
                    tokio::spawn(async move {
                        let _ = replies.send(reply_event(pending.await));
                    });
                }
            }
        };

        let mut terminal: Option<Option<RemoteMessage>> = None;
        while let Some(event) = rx.recv().await {
            match event {
                ServeEvent::Message(message) => match message {
                    VmToHost::Output { ref item } => {
                        buffered_chars += match item {
                            CodemodeOutputItem::Text { text, .. } => text.len(),
                            CodemodeOutputItem::Image { data, .. } => data.len(),
                        };
                        buffered.push(RemoteMessage::Vm(message));
                        if buffered.len() >= FLUSH_ITEMS || buffered_chars >= FLUSH_CHARS {
                            buffered_chars = 0;
                            send(std::mem::take(&mut buffered));
                        }
                    }
                    VmToHost::Started { .. } => buffered.push(RemoteMessage::Vm(message)),
                    // Sent at once: a host replaying a script waits for it to see that the
                    // script issued no further call.
                    VmToHost::Call { .. } | VmToHost::Idle { .. } => {
                        buffered_chars = 0;
                        let mut batch = std::mem::take(&mut buffered);
                        batch.push(RemoteMessage::Vm(message));
                        send(batch);
                    }
                    VmToHost::Done { .. } | VmToHost::Crash { .. } => {
                        terminal = Some(Some(RemoteMessage::Vm(message)));
                        break;
                    }
                },
                ServeEvent::Failure(error) => {
                    terminal = Some(Some(RemoteMessage::failure(error)));
                    break;
                }
                ServeEvent::Reply(RemoteReply::None) => {}
                ServeEvent::Reply(RemoteReply::Stop) | ServeEvent::ExchangeFailed => {
                    terminal = Some(None);
                    break;
                }
                ServeEvent::Reply(RemoteReply::Result(message)) => channel.post(message),
            }
        }

        if let Some(Some(message)) = terminal {
            let mut batch = std::mem::take(&mut buffered);
            batch.push(message);
            let mut pending = exchange(batch);
            // Started in order after the exchanges before it, see `send`.
            if poll_once(&mut pending).is_pending() {
                let _ = pending.await;
            }
        }
        channel.stop().await;
    })
}

struct RemoteChannel {
    waiting: Arc<Mutex<HashMap<u64, oneshot::Sender<RemoteReply>>>>,
    stopped: Arc<AtomicBool>,
}

impl VmChannel for RemoteChannel {
    fn post(&self, message: HostToVm) {
        let sender = self
            .waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&message.id);
        if let Some(sender) = sender {
            let _ = sender.send(RemoteReply::Result(message));
        }
    }

    fn stop(&self) -> BoxFuture<'static, ()> {
        self.stopped.store(true, Ordering::SeqCst);
        let waiting: Vec<_> = self
            .waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .collect();
        for (_, sender) in waiting {
            let _ = sender.send(RemoteReply::Stop);
        }
        Box::pin(std::future::ready(()))
    }
}

pub struct RemoteLauncher {
    options: RemoteOptions,
}

impl RemoteLauncher {
    pub fn new(options: RemoteOptions) -> Self {
        Self { options }
    }
}

impl VmLauncher for RemoteLauncher {
    fn launch(
        &self,
        data: VmStartData,
        events: VmEvents,
    ) -> BoxFuture<'static, Result<Box<dyn VmChannel>, String>> {
        let options = self.options.clone();
        Box::pin(async move {
            let stopped = Arc::new(AtomicBool::new(false));
            let settled = Arc::new(AtomicBool::new(false));
            let waiting: Arc<Mutex<HashMap<u64, oneshot::Sender<RemoteReply>>>> = Arc::default();

            let exchange: RemoteExchange = {
                let (stopped, settled, waiting, events) = (
                    stopped.clone(),
                    settled.clone(),
                    waiting.clone(),
                    events.clone(),
                );
                Arc::new(move |messages: Vec<RemoteMessage>| {
                    let (stopped, settled, waiting, events) = (
                        stopped.clone(),
                        settled.clone(),
                        waiting.clone(),
                        events.clone(),
                    );
                    Box::pin(async move {
                        if stopped.load(Ordering::SeqCst) {
                            return Ok(RemoteReply::Stop);
                        }
                        // Register the waiter first: the host may answer a call at once, for
                        // example when the tool fails before returning a future.
                        let call = messages.iter().find_map(|message| match message {
                            RemoteMessage::Vm(VmToHost::Call { id, .. }) => Some(*id),
                            _ => None,
                        });
                        let receiver = call.map(|id| {
                            let (sender, receiver) = oneshot::channel();
                            waiting
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(id, sender);
                            receiver
                        });
                        for message in messages {
                            match message {
                                RemoteMessage::Failure { error, .. } => {
                                    settled.store(true, Ordering::SeqCst);
                                    events.failure(error);
                                }
                                RemoteMessage::Vm(message) => {
                                    let terminal = message.is_terminal();
                                    events.message(message);
                                    if terminal {
                                        settled.store(true, Ordering::SeqCst);
                                    }
                                }
                            }
                        }
                        match receiver {
                            Some(receiver) => Ok(receiver.await.unwrap_or(RemoteReply::Stop)),
                            None => Ok(RemoteReply::None),
                        }
                    }) as BoxFuture<'static, Result<RemoteReply, String>>
                })
            };

            let target = (options.remote)()
                .map_err(|message| format!("Failed to reach the remote sandbox: {message}"))?;
            let request = RemoteRequest {
                data,
                interrupt_budget: options.interrupt_budget,
            };
            {
                let (stopped, settled) = (stopped.clone(), settled.clone());
                let running = target.execute(request, exchange);
                tokio::spawn(async move {
                    match running.await {
                        Ok(()) => {
                            if !settled.load(Ordering::SeqCst) && !stopped.load(Ordering::SeqCst) {
                                events.failure(CodemodeError::new(
                                    CodemodeErrorKind::Sandbox,
                                    "Remote sandbox returned before the script settled",
                                ));
                            }
                        }
                        Err(message) => {
                            if !stopped.load(Ordering::SeqCst) {
                                events.failure(CodemodeError::new(
                                    CodemodeErrorKind::Sandbox,
                                    format!("Remote sandbox failed: {message}"),
                                ));
                            }
                        }
                    }
                });
            }
            Ok(Box::new(RemoteChannel { waiting, stopped }) as Box<dyn VmChannel>)
        })
    }
}

impl CodemodeSandbox {
    /// Runs each execution's VM on a remote while tools run here. Same API and results as the
    /// other sandboxes, so it can replace them. Differences: a script that computes without
    /// calling a tool is limited by the remote's interrupt budget rather than the deadline, and
    /// after a deadline or abort the remote VM keeps computing until it next calls a tool or uses
    /// up that budget.
    pub fn remote(options: SandboxOptions, remote: RemoteOptions) -> Result<Self, SandboxError> {
        Self::with_launcher(options, Arc::new(RemoteLauncher::new(remote)))
    }
}
