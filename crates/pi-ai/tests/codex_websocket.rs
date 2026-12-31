//! Codex Responses WebSocket transport against loopback servers: a real
//! `tungstenite` server for the happy path, and an HTTP-only server to
//! exercise the SSE fallback.

mod common;

use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use common::mock_http::{serve, Reply};
use futures::StreamExt;
use pi_ai::providers::openai_codex_responses::OpenAiCodexResponsesProvider;
use pi_ai::{SimpleStreamOptions, StreamFn, Transport};
use pi_protocol::{Api, AssistantMessageEvent, Content, Context, Message, Model, ProviderId, Role};
use serde_json::{json, Value};
use tungstenite::handshake::server::{Request, Response};
use tungstenite::Message as WsMessage;

fn token() -> String {
    let payload = URL_SAFE_NO_PAD.encode(
        json!({"https://api.openai.com/auth": {"chatgpt_account_id": "acct_1"}})
            .to_string()
            .as_bytes(),
    );
    format!("h.{payload}.s")
}

fn model() -> Model {
    Model {
        provider: ProviderId::new("openai-codex"),
        id: "gpt-5.1-codex".into(),
        api: Api::OpenAiCodexResponses,
        label: None,
        context_window: 0,
        max_output_tokens: 0,
    }
}

fn context() -> Context {
    let mut ctx = Context::new("sys");
    ctx.messages.push(Message {
        role: Role::User,
        content: vec![Content::text("hi")],
        model: None,
    });
    ctx
}

const COMPLETED: &str = r#"{"type":"response.completed","response":{"id":"resp_1","status":"completed","usage":{"input_tokens":3,"output_tokens":2,"total_tokens":5}}}"#;

async fn text_of(provider: &OpenAiCodexResponsesProvider, options: &SimpleStreamOptions) -> String {
    let mut stream = provider
        .stream_simple(&model(), &context(), options)
        .await
        .expect("stream");
    let mut deltas = String::new();
    let mut done = false;
    while let Some(event) = stream.next().await {
        match event.expect("event") {
            AssistantMessageEvent::TextDelta { delta } => deltas.push_str(&delta),
            AssistantMessageEvent::Done { .. } => done = true,
            _ => {}
        }
    }
    assert!(done, "stream must finish with Done");
    deltas
}

#[tokio::test]
async fn websocket_streams_frames_through_the_responses_parser() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<Mutex<(String, Vec<(String, String)>, Value)>> = Default::default();
    let server_seen = seen.clone();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let captured = server_seen.clone();
        let mut socket =
            tungstenite::accept_hdr(stream, move |request: &Request, response: Response| {
                let mut guard = captured.lock().unwrap();
                guard.0 = request.uri().path().to_string();
                guard.1 = request
                    .headers()
                    .iter()
                    .map(|(name, value)| {
                        (name.to_string(), value.to_str().unwrap_or("").to_string())
                    })
                    .collect();
                Ok(response)
            })
            .unwrap();
        let WsMessage::Text(frame) = socket.read().unwrap() else {
            panic!("expected a text frame");
        };
        server_seen.lock().unwrap().2 = serde_json::from_str(&frame).unwrap();
        for event in [
            r#"{"type":"response.created","response":{"id":"resp_1","model":"gpt-5.1-codex"}}"#,
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"msg_1","role":"assistant","content":[]}}"#,
            r#"{"type":"response.output_text.delta","output_index":0,"delta":"Hel"}"#,
            r#"{"type":"response.output_text.delta","output_index":0,"delta":"lo"}"#,
            COMPLETED,
        ] {
            socket.send(WsMessage::text(event)).unwrap();
        }
        let _ = socket.close(None);
    });

    let provider =
        OpenAiCodexResponsesProvider::with_base_url(token(), format!("http://127.0.0.1:{port}"));
    let options = SimpleStreamOptions {
        transport: Some(Transport::Websocket),
        session_id: Some("sess-1".into()),
        ..Default::default()
    };
    assert_eq!(text_of(&provider, &options).await, "Hello");

    let (path, headers, frame) = seen.lock().unwrap().clone();
    assert_eq!(path, "/codex/responses");
    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    };
    assert_eq!(
        header("openai-beta").as_deref(),
        Some("responses_websockets=2026-02-06")
    );
    assert_eq!(header("chatgpt-account-id").as_deref(), Some("acct_1"));
    assert_eq!(header("originator").as_deref(), Some("pi"));
    assert_eq!(header("session-id").as_deref(), Some("sess-1"));
    assert_eq!(header("x-client-request-id").as_deref(), Some("sess-1"));
    assert!(header("authorization").unwrap().starts_with("Bearer h."));
    assert_eq!(frame["type"], "response.create");
    assert_eq!(frame["model"], "gpt-5.1-codex");
    assert_eq!(frame["store"], false);
}

#[tokio::test]
async fn a_failed_websocket_handshake_falls_back_to_sse_and_sticks() {
    let sse = Reply::sse(format!(
        "data: {{\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{{\"type\":\"message\",\"id\":\"m\",\"role\":\"assistant\",\"content\":[]}}}}\n\n\
         data: {{\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"sse\"}}\n\n\
         data: {COMPLETED}\n\n"
    ));
    // Connection 1: the WebSocket upgrade, answered with plain JSON (not a
    // 101), so the handshake fails. Connections 2 and 3: SSE POSTs.
    let (base, seen) = serve(vec![
        Reply::json(200, json!({"not": "a websocket"})),
        sse.clone(),
        sse,
    ])
    .await;
    let provider = OpenAiCodexResponsesProvider::with_base_url(token(), base);
    let options = SimpleStreamOptions {
        // `auto` is the default transport; the session id makes the failure
        // sticky.
        session_id: Some("sess-fallback".into()),
        ..Default::default()
    };
    assert_eq!(text_of(&provider, &options).await, "sse");
    // The second request skips the WebSocket attempt entirely.
    assert_eq!(text_of(&provider, &options).await, "sse");

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "one failed upgrade, then two SSE requests");
    assert!(seen[0]
        .headers
        .get("upgrade")
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket")));
    assert!(seen[1].headers.get("upgrade").is_none());
    assert!(seen[2].headers.get("upgrade").is_none());
    assert_eq!(seen[1].headers["accept"], "text/event-stream");
    assert_eq!(seen[1].json()["type"], serde_json::Value::Null);
}

#[tokio::test]
async fn explicit_sse_never_touches_the_websocket() {
    let (base, seen) = serve(vec![Reply::sse(format!(
        "data: {{\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{{\"type\":\"message\",\"id\":\"m\",\"role\":\"assistant\",\"content\":[]}}}}\n\n\
         data: {{\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"ok\"}}\n\n\
         data: {COMPLETED}\n\n"
    ))])
    .await;
    let provider = OpenAiCodexResponsesProvider::with_base_url(token(), base);
    let options = SimpleStreamOptions {
        transport: Some(Transport::Sse),
        ..Default::default()
    };
    assert_eq!(text_of(&provider, &options).await, "ok");
    assert_eq!(seen.lock().unwrap().len(), 1);
}
