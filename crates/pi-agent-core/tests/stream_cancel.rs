//! A turn that is aborted mid-stream stops there.
//!
//! Before this round `CancellationToken` only reached the tool batch and the
//! retry backoff — the provider stream itself was read to completion, so Esc
//! (which cancels the token) looked like a no-op while the model was talking.
//! These tests pin the new contract: a signal that fires while the stream is
//! waiting for the next chunk ends the read, closes the message with
//! `StopReason::Aborted`, and does not chain into another turn.
//!
//! The stream is observed through `Agent::subscribe` — the same feed the TUI
//! consumes — so this also covers the observer wiring.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream;
use futures::StreamExt;
use pi_agent_core::{Agent, AgentEvent, AgentOptions, AssistantMessageUpdate};
use pi_ai::stream::{AssistantMessageEventStream, StreamFn};
use pi_ai::types::SimpleStreamOptions;
use pi_ai::StreamError;
use pi_protocol::{
    Api, AssistantMessageEvent, Content, Context as AgentContext, Model, ProviderId, StopReason,
};
use tokio::sync::mpsc::UnboundedReceiver;

fn faux_model() -> Model {
    Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: Api::Faux,
        label: None,
        context_window: 1024,
        max_output_tokens: 256,
    }
}

/// Streams `Start` + a couple of text deltas and then never produces another
/// event — the shape of a model that is still generating.
struct HangingStream {
    calls: Mutex<usize>,
}

#[async_trait]
impl StreamFn for HangingStream {
    async fn stream_simple(
        &self,
        _model: &Model,
        _ctx: &AgentContext,
        _options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        *self.calls.lock().expect("calls") += 1;
        let events = vec![
            Ok(AssistantMessageEvent::Start {
                model: "faux-model".into(),
            }),
            Ok(AssistantMessageEvent::TextDelta {
                delta: "partial ".into(),
            }),
            Ok(AssistantMessageEvent::TextDelta {
                delta: "answer".into(),
            }),
        ];
        Ok(Box::pin(stream::iter(events).chain(stream::pending())))
    }
}

fn drain(rx: &mut UnboundedReceiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events
}

/// Never yields a stream at all: the connection completed but the provider
/// never sent the response head.
///
/// This is the one state the cancel signal used to be unable to reach. Every
/// later read is raced against it, and the retry backoff is raced in
/// `retry.rs`, but `stream_simple` itself was awaited bare — so a turn that
/// parked here ignored Esc entirely and had no deadline, and the session was
/// stuck until the process was killed.
struct NeverOpens {
    calls: Mutex<usize>,
}

#[async_trait]
impl StreamFn for NeverOpens {
    async fn stream_simple(
        &self,
        _model: &Model,
        _ctx: &AgentContext,
        _options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        *self.calls.lock().expect("calls") += 1;
        std::future::pending::<Result<AssistantMessageEventStream, StreamError>>().await
    }
}

#[tokio::test]
async fn cancelling_before_the_stream_opens_ends_the_turn_as_aborted() {
    let stream = Arc::new(NeverOpens {
        calls: Mutex::new(0),
    });
    let mut agent = Agent::new(AgentOptions::new(
        faux_model(),
        stream.clone(),
        "you are pi",
    ));
    let token = agent.loop_ref().cancellation_token();
    agent.loop_mut().set_cancellation_token(token.clone());
    let mut rx = agent.subscribe();

    let canceller = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        token.cancel();
    });
    // The bound that matters: an open phase the cancel signal cannot reach is
    // exactly what used to hang here until the outer timeout fired.
    tokio::time::timeout(Duration::from_secs(5), agent.prompt("go"))
        .await
        .expect("a cancelled open phase returns instead of hanging")
        .expect("an aborted turn is not an error");
    canceller.await.expect("canceller task");

    let events = drain(&mut rx);

    // Nothing was ever on screen, so there is no stream to close — the same
    // rule the loop applies to a cancel that beats the first event.
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AgentEvent::MessageEnd { .. })),
        "a turn that never opened emits no MessageEnd: {events:#?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, AgentEvent::TurnEnd { .. })),
        "the aborted turn still ends: {events:#?}"
    );
    assert_eq!(
        *stream.calls.lock().expect("calls"),
        1,
        "an aborted open phase must not be retried as a transport failure"
    );
}

#[tokio::test]
async fn cancelling_mid_stream_closes_the_message_as_aborted() {
    let stream = Arc::new(HangingStream {
        calls: Mutex::new(0),
    });
    let mut agent = Agent::new(AgentOptions::new(
        faux_model(),
        stream.clone(),
        "you are pi",
    ));
    let token = agent.loop_ref().cancellation_token();
    agent.loop_mut().set_cancellation_token(token.clone());
    let mut rx = agent.subscribe();

    // Cancel while the stream is parked waiting for the next chunk. The
    // prompt future must then return on its own — if the loop kept reading,
    // this would hang until the test's outer timeout.
    let canceller = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        token.cancel();
    });
    tokio::time::timeout(Duration::from_secs(5), agent.prompt("go"))
        .await
        .expect("a cancelled turn returns instead of hanging on the stream")
        .expect("an aborted turn is not an error");
    canceller.await.expect("canceller task");

    let events = drain(&mut rx);

    // The deltas the provider did deliver are still forwarded.
    let deltas: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::MessageUpdate(AssistantMessageUpdate::TextDelta { delta }) => {
                Some(delta.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(deltas, vec!["partial ", "answer"]);

    // The message closes — with no `Done` from the provider, the abort is what
    // owes consumers a `MessageEnd`.
    let end = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::MessageEnd { message } => Some(message),
            _ => None,
        })
        .expect("an aborted stream still emits MessageEnd");
    assert_eq!(end.stop_reason, StopReason::Aborted);
    // The partial answer is kept, so the aborted turn does not log an empty
    // assistant message into the next request.
    assert!(
        matches!(end.content.as_slice(), [Content::Text(text)] if text.text == "partial answer"),
        "unexpected aborted content: {:?}",
        end.content
    );

    assert!(
        events
            .iter()
            .any(|event| matches!(event, AgentEvent::TurnEnd { .. })),
        "the aborted turn still ends: {events:#?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, AgentEvent::AgentEnd { .. })),
        "the run still ends: {events:#?}"
    );
    assert_eq!(
        *stream.calls.lock().expect("calls"),
        1,
        "a cancelled turn must not chain into another provider request"
    );
}

/// Delivers a complete turn (`Start` + `Done`) and only then parks. A cancel
/// that lands during that trailing wait describes a turn that is already
/// over.
struct CompleteThenHang {
    calls: Mutex<usize>,
}

#[async_trait]
impl StreamFn for CompleteThenHang {
    async fn stream_simple(
        &self,
        _model: &Model,
        _ctx: &AgentContext,
        _options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        *self.calls.lock().expect("calls") += 1;
        let events = vec![
            Ok(AssistantMessageEvent::Start {
                model: "faux-model".into(),
            }),
            Ok(AssistantMessageEvent::Done {
                content: vec![Content::text("all done")],
                stop_reason: StopReason::Stop,
                usage: pi_protocol::Usage::default(),
            }),
        ];
        Ok(Box::pin(stream::iter(events).chain(stream::pending())))
    }
}

#[tokio::test]
async fn a_signal_that_fires_after_done_does_not_relabel_the_message() {
    // `Done` closes the message; a cancel that arrives while the loop is
    // waiting for the next chunk afterwards must leave that message alone
    // instead of stamping it `Aborted`.
    let stream = Arc::new(CompleteThenHang {
        calls: Mutex::new(0),
    });
    let mut agent = Agent::new(AgentOptions::new(faux_model(), stream, "you are pi"));
    let token = agent.loop_ref().cancellation_token();
    agent.loop_mut().set_cancellation_token(token.clone());
    let mut rx = agent.subscribe();

    let canceller = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        token.cancel();
    });
    tokio::time::timeout(Duration::from_secs(5), agent.prompt("go"))
        .await
        .expect("prompt returns")
        .expect("completed turn, not an error");
    canceller.await.expect("canceller task");

    let events = drain(&mut rx);
    let ends: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::MessageEnd { message } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(
        ends.len(),
        1,
        "`Done` already closed the message: {events:#?}"
    );
    assert_eq!(ends[0].stop_reason, StopReason::Stop);
    assert!(
        matches!(ends[0].content.as_slice(), [Content::Text(text)] if text.text == "all done"),
        "unexpected content: {:?}",
        ends[0].content
    );
}
