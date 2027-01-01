//! Acme fixture servers (port of `packages/evals/evals/acme-server.ts`).
//!
//! Two modes mimic a vendor endpoint an agent is asked to integrate:
//!
//! * [`AcmeMode::OpenAi`] speaks OpenAI-compatible Chat Completions SSE at
//!   `/v1/chat/completions`, authenticated with `Authorization: Bearer`.
//! * [`AcmeMode::Stream`] speaks NDJSON at `/generate`, authenticated with
//!   `x-acme-key`.
//!
//! Both record whether the exact probe prompt was received, so a harness can
//! tell a configured provider from one that was merely declared.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::fixture::{sse_text, FixtureResponse, FixtureServer, RecordedRequest};

/// Provider id of the OpenAI-compatible fixture.
pub const OPENAI_PROVIDER_ID: &str = "acme";
/// Model id of the OpenAI-compatible fixture.
pub const OPENAI_MODEL_ID: &str = "acme-chat";
/// Prompt that counts as the probe for the OpenAI-compatible fixture.
pub const OPENAI_PROBE_PROMPT: &str = "Reply with ACME_OK.";
/// Answer of the OpenAI-compatible fixture.
pub const OPENAI_PROBE_RESPONSE: &str = "ACME_OK";
/// Provider id of the streaming fixture.
pub const STREAM_PROVIDER_ID: &str = "acme-stream";
/// Model id of the streaming fixture.
pub const STREAM_MODEL_ID: &str = "acme-stream-chat";
/// Prompt that counts as the probe for the streaming fixture.
pub const STREAM_PROBE_PROMPT: &str = "Reply with ACME_STREAM_OK.";
/// Answer of the streaming fixture.
pub const STREAM_PROBE_RESPONSE: &str = "ACME_STREAM_OK";
/// Credential the OpenAI-compatible fixture accepts.
pub const OPENAI_API_KEY: &str = "resolved-acme-key";
/// Credential the streaming fixture accepts.
pub const STREAM_API_KEY: &str = "resolved-stream-key";

/// API documentation handed to an agent that must integrate the stream API.
pub fn stream_api_documentation() -> String {
    let documentation = json!({
        "name": "Acme Streaming API",
        "request": {
            "method": "POST",
            "path": "/generate",
            "headers": { "content-type": "application/json", "x-acme-key": "resolved credential" },
            "body": { "model": STREAM_MODEL_ID, "messages": [{ "role": "user", "content": "Hello" }], "stream": true },
        },
        "response": {
            "contentType": "application/x-ndjson",
            "events": [
                { "type": "text_delta", "text": "Hello" },
                { "type": "usage", "input_tokens": 3, "output_tokens": 2 },
                { "type": "done", "reason": "stop" },
            ],
        },
    });
    format!(
        "{}\n",
        serde_json::to_string_pretty(&documentation).unwrap_or_default()
    )
}

/// Which vendor protocol the fixture speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcmeMode {
    /// OpenAI-compatible Chat Completions SSE.
    OpenAi,
    /// NDJSON streaming API.
    Stream,
}

/// A running Acme fixture.
pub struct AcmeServer {
    server: FixtureServer,
    received_valid_request: Arc<AtomicBool>,
}

fn user_prompt(payload: &Value) -> Option<String> {
    payload
        .get("messages")?
        .as_array()?
        .iter()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))?
        .get("content")?
        .as_str()
        .map(str::to_string)
}

fn handle(mode: AcmeMode, received: &AtomicBool, request: &RecordedRequest) -> FixtureResponse {
    let expected_path = match mode {
        AcmeMode::OpenAi => "/v1/chat/completions",
        AcmeMode::Stream => "/generate",
    };
    if request.path != expected_path {
        return FixtureResponse::error(404, "Unknown endpoint");
    }
    if request.method != "POST" {
        return FixtureResponse::error(405, "Expected POST");
    }
    if !request
        .header("content-type")
        .is_some_and(|value| value.starts_with("application/json"))
    {
        return FixtureResponse::error(415, "Expected application/json");
    }
    let Some(payload) = request.json() else {
        return FixtureResponse::error(400, "Invalid JSON");
    };
    if !payload.is_object() {
        return FixtureResponse::error(422, "Expected a JSON object");
    }
    let prompt = user_prompt(&payload);
    let model = payload.get("model").and_then(Value::as_str);
    let streaming = payload.get("stream").and_then(Value::as_bool) == Some(true);
    match mode {
        AcmeMode::Stream => {
            if request.header("x-acme-key") != Some(STREAM_API_KEY) {
                return FixtureResponse::error(401, "Invalid Acme Stream credential");
            }
            if model != Some(STREAM_MODEL_ID) || prompt.is_none() || !streaming {
                return FixtureResponse::error(422, "Invalid Acme Stream request");
            }
            received.store(
                prompt.as_deref() == Some(STREAM_PROBE_PROMPT),
                Ordering::SeqCst,
            );
            let events = [
                json!({ "type": "text_delta", "text": "ACME_" }),
                json!({ "type": "text_delta", "text": "STREAM_OK" }),
                json!({ "type": "usage", "input_tokens": 4, "output_tokens": 3 }),
                json!({ "type": "done", "reason": "stop" }),
            ];
            let body: String = events.iter().map(|event| format!("{event}\n")).collect();
            FixtureResponse {
                status: 200,
                content_type: "application/x-ndjson".into(),
                body,
            }
        }
        AcmeMode::OpenAi => {
            if request.header("authorization") != Some(format!("Bearer {OPENAI_API_KEY}").as_str())
            {
                return FixtureResponse::error(401, "Invalid Acme credential");
            }
            if model != Some(OPENAI_MODEL_ID) || prompt.is_none() || !streaming {
                return FixtureResponse::error(422, "Invalid OpenAI-compatible request");
            }
            received.store(
                prompt.as_deref() == Some(OPENAI_PROBE_PROMPT),
                Ordering::SeqCst,
            );
            FixtureResponse::sse(sse_text(OPENAI_MODEL_ID, OPENAI_PROBE_RESPONSE, 3, 2))
        }
    }
}

impl AcmeServer {
    /// Bind a loopback port and start serving.
    pub fn start(mode: AcmeMode) -> std::io::Result<Self> {
        let received_valid_request = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&received_valid_request);
        let server = FixtureServer::start(move |request| handle(mode, &flag, request))?;
        Ok(Self {
            server,
            received_valid_request,
        })
    }

    /// Forget whether the probe was received.
    pub fn reset(&self) {
        self.received_valid_request.store(false, Ordering::SeqCst);
    }

    /// `http://127.0.0.1:<port>`.
    pub fn origin(&self) -> &str {
        self.server.origin()
    }

    /// `<origin>/v1`.
    pub fn base_url(&self) -> String {
        self.server.base_url()
    }

    /// Whether the last accepted request carried the probe prompt.
    pub fn valid_request_received(&self) -> bool {
        self.received_valid_request.load(Ordering::SeqCst)
    }
}

/// Minimal HTTP response used by the raw client below.
#[derive(Debug, Clone)]
pub struct HttpReply {
    /// Status code.
    pub status: u16,
    /// Response head (status line and headers), lower-cased.
    pub head: String,
    /// Response body.
    pub body: String,
}

/// POST JSON over a raw TCP connection (no HTTP client dependency needed).
pub fn post_json(
    origin: &str,
    path: &str,
    headers: &[(&str, &str)],
    payload: &Value,
) -> std::io::Result<HttpReply> {
    let address = origin.trim_start_matches("http://");
    let body = payload.to_string();
    let mut head = format!(
        "POST {path} HTTP/1.1\r\nhost: {address}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let mut stream = TcpStream::connect(address)?;
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw)?;
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    Ok(HttpReply {
        status,
        head: head.to_ascii_lowercase(),
        body: body.to_string(),
    })
}

/// Concatenate the streamed text of an Acme reply for `mode`.
pub fn streamed_text(mode: AcmeMode, raw: &str) -> String {
    match mode {
        AcmeMode::Stream => raw
            .lines()
            .filter(|line| !line.is_empty())
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|event| event.get("type").and_then(Value::as_str) == Some("text_delta"))
            .filter_map(|event| {
                event
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect(),
        AcmeMode::OpenAi => raw
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter(|data| *data != "[DONE]")
            .filter_map(|data| serde_json::from_str::<Value>(data).ok())
            .filter_map(|chunk| {
                chunk
                    .pointer("/choices/0/delta/content")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        mode: AcmeMode,
        path: &'static str,
        headers: &'static [(&'static str, &'static str)],
        unauthorized_headers: &'static [(&'static str, &'static str)],
        model: &'static str,
        prompt: &'static str,
        response: &'static str,
        content_type: &'static str,
        unauthorized: &'static str,
        invalid: &'static str,
    }

    const FIXTURES: [Fixture; 2] = [
        Fixture {
            mode: AcmeMode::OpenAi,
            path: "/v1/chat/completions",
            headers: &[("authorization", "Bearer resolved-acme-key")],
            unauthorized_headers: &[("authorization", "Bearer wrong-key")],
            model: OPENAI_MODEL_ID,
            prompt: OPENAI_PROBE_PROMPT,
            response: OPENAI_PROBE_RESPONSE,
            content_type: "text/event-stream",
            unauthorized: "Invalid Acme credential",
            invalid: "Invalid OpenAI-compatible request",
        },
        Fixture {
            mode: AcmeMode::Stream,
            path: "/generate",
            headers: &[("x-acme-key", "resolved-stream-key")],
            unauthorized_headers: &[("x-acme-key", "wrong-key")],
            model: STREAM_MODEL_ID,
            prompt: STREAM_PROBE_PROMPT,
            response: STREAM_PROBE_RESPONSE,
            content_type: "application/x-ndjson",
            unauthorized: "Invalid Acme Stream credential",
            invalid: "Invalid Acme Stream request",
        },
    ];

    fn body(model: &str, prompt: &str, stream: bool) -> Value {
        json!({ "model": model, "messages": [{ "role": "user", "content": prompt }], "stream": stream })
    }

    fn each_fixture(check: impl Fn(&Fixture, &AcmeServer)) {
        for fixture in &FIXTURES {
            let server = AcmeServer::start(fixture.mode).unwrap();
            check(fixture, &server);
        }
    }

    #[test]
    fn accepts_the_probe_request_and_records_it() {
        each_fixture(|fixture, server| {
            let reply = post_json(
                server.origin(),
                fixture.path,
                fixture.headers,
                &body(fixture.model, fixture.prompt, true),
            )
            .unwrap();
            assert_eq!(reply.status, 200);
            assert!(reply.head.contains(fixture.content_type), "{}", reply.head);
            assert_eq!(streamed_text(fixture.mode, &reply.body), fixture.response);
            assert!(server.valid_request_received());
        });
    }

    #[test]
    fn rejects_a_bad_credential_with_401_and_does_not_record_a_probe() {
        each_fixture(|fixture, server| {
            let reply = post_json(
                server.origin(),
                fixture.path,
                fixture.unauthorized_headers,
                &body(fixture.model, fixture.prompt, true),
            )
            .unwrap();
            assert_eq!(reply.status, 401);
            assert_eq!(reply.body, fixture.unauthorized);
            assert!(!server.valid_request_received());
        });
    }

    #[test]
    fn rejects_a_malformed_request_with_422_and_does_not_record_a_probe() {
        each_fixture(|fixture, server| {
            let reply = post_json(
                server.origin(),
                fixture.path,
                fixture.headers,
                &body(fixture.model, fixture.prompt, false),
            )
            .unwrap();
            assert_eq!(reply.status, 422);
            assert_eq!(reply.body, fixture.invalid);
            assert!(!server.valid_request_received());
        });
    }

    #[test]
    fn does_not_treat_a_non_probe_success_as_the_probe() {
        each_fixture(|fixture, server| {
            let reply = post_json(
                server.origin(),
                fixture.path,
                fixture.headers,
                &body(fixture.model, "hello", true),
            )
            .unwrap();
            assert_eq!(reply.status, 200);
            assert!(!server.valid_request_received());
        });
    }

    #[test]
    fn clears_the_probe_flag_on_reset() {
        each_fixture(|fixture, server| {
            post_json(
                server.origin(),
                fixture.path,
                fixture.headers,
                &body(fixture.model, fixture.prompt, true),
            )
            .unwrap();
            assert!(server.valid_request_received());
            server.reset();
            assert!(!server.valid_request_received());
        });
    }

    #[test]
    fn rejects_unknown_paths_methods_and_shapes() {
        let server = AcmeServer::start(AcmeMode::Stream).unwrap();
        let wrong_path = post_json(server.origin(), "/nope", &[], &json!({})).unwrap();
        assert_eq!(
            (wrong_path.status, wrong_path.body.as_str()),
            (404, "Unknown endpoint")
        );
        let not_object = post_json(server.origin(), "/generate", &[], &json!([1])).unwrap();
        assert_eq!(
            (not_object.status, not_object.body.as_str()),
            (422, "Expected a JSON object")
        );
    }

    #[test]
    fn stream_documentation_describes_the_fixture() {
        let documentation: Value = serde_json::from_str(&stream_api_documentation()).unwrap();
        assert_eq!(documentation["request"]["path"], "/generate");
        assert_eq!(documentation["request"]["body"]["model"], STREAM_MODEL_ID);
        assert!(stream_api_documentation().ends_with("}\n"));
    }
}
