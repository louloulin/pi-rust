//! `pi --rpc` speaks both protocols, chosen from the first line.
//!
//! Upstream pi 1.1.0 does not use JSON-RPC on this transport: it uses a
//! command/response envelope (`packages/coding-agent/src/modes/rpc/
//! rpc-types.ts`). The Rust port originally spoke only strict JSON-RPC
//! 2.0, so a script written against either side failed against the other.
//! The dialect is now detected from the first stdin line, and these tests
//! pin both halves of that contract — including the commands this port
//! refuses, which must refuse *loudly* instead of answering `success`.

#![cfg(not(target_arch = "wasm32"))]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Per-read timeout. Generous enough for a cold debug build's first turn.
const TIMEOUT: Duration = Duration::from_secs(20);

/// A directory that deliberately holds no extension corpus, so a test's
/// result does not depend on what the developer has installed.
fn corpus_free_agent_dir() -> PathBuf {
    std::env::temp_dir().join(format!("pi-rpc-envelope-agent-dir-{}", std::process::id()))
}

/// An agent directory no other test in this file uses.
fn isolated_agent_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("pi-rpc-envelope-{name}-{}", std::process::id()))
}

/// A loopback model server that answers each request with a minimal
/// chat-completions SSE stream, delaying the first one.
///
/// It exists because the faux provider answers in the same tick as the
/// request: there is no window in which to send `steer` / `clear_queue`
/// against a running turn. Holding the first reply open turns "a turn is
/// in flight" into something the test establishes. It also records every
/// request body, which is what says whether a queued message was actually
/// sent to the model or dropped.
struct SlowModelServer {
    url: String,
    bodies: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl SlowModelServer {
    fn spawn(first_reply_delay: Duration) -> Self {
        Self::with_first_reply(first_reply_delay, false)
    }

    /// `fail_first` answers the first request with HTTP 500, which the agent
    /// retry loop classifies as transient. That is what puts a retry into a
    /// backoff long enough for a test to observe and cancel.
    fn with_first_reply(first_reply_delay: Duration, fail_first: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let url = format!("http://{}/", listener.local_addr().expect("local_addr"));
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let bodies_thread = Arc::clone(&bodies);
        let stop_thread = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            for (served, stream) in listener.incoming().enumerate() {
                if stop_thread.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { break };
                if served == 0 {
                    std::thread::sleep(first_reply_delay);
                }
                if let Some(body) = serve_chat_completion(stream, fail_first && served == 0) {
                    bodies_thread.lock().expect("bodies lock").push(body);
                }
            }
        });

        Self {
            url,
            bodies,
            stop,
            handle: Some(handle),
        }
    }

    /// Every request body the server has read so far.
    fn bodies(&self) -> Vec<String> {
        self.bodies.lock().expect("bodies lock").clone()
    }

    fn finish(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Unblock the accept loop without waiting on it: the child is
        // already gone by the time tests call this, and a listener that
        // has to be torn down by joining would make a failed test hang.
        let _ = self.handle.take();
    }
}

/// Read one HTTP request off `stream`, answer it with a one-chunk SSE
/// completion, and return the request body.
fn serve_chat_completion(mut stream: TcpStream, fail: bool) -> Option<String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(ref err)
                if err.kind() == std::io::ErrorKind::Interrupted
                    || err.kind() == std::io::ErrorKind::WouldBlock =>
            {
                continue
            }
            Err(_) => return None,
        }
    };

    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let length: usize = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())?
        })
        .unwrap_or(0);

    let mut body = raw[head_end..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }

    let (status, content_type, payload) = if fail {
        (
            "500 Internal Server Error",
            "application/json",
            // The wording the provider surfaces is what the retry loop
            // classifies on, so it has to read like a transient failure
            // rather than a quota or auth problem.
            r#"{"error":{"message":"internal server error","type":"server_error"}}"#.to_string(),
        )
    } else {
        (
            "200 OK",
            "text/event-stream",
            format!(
                "{}{}",
                sse_chunk(&json!({"role": "assistant", "content": "ok"})),
                "data: [DONE]\n\n"
            ),
        )
    };
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(response.as_bytes()).ok()?;
    stream.write_all(payload.as_bytes()).ok()?;
    stream.flush().ok()?;
    Some(String::from_utf8_lossy(&body).into_owned())
}

fn sse_chunk(value: &Value) -> String {
    format!(
        "data: {}\n\n",
        json!({
            "id": "chatcmpl-test",
            "object": "chat.completion.chunk",
            "model": "deepseek-chat",
            "choices": [{
                "index": 0,
                "delta": value,
                "finish_reason": Value::Null,
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
        })
    )
}

/// A live `pi --rpc` child with line-oriented stdin/stdout.
struct EnvelopeSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl EnvelopeSession {
    fn spawn() -> Self {
        Self::spawn_with_model("faux/faux-model", &[])
    }

    fn spawn_with_model(model: &str, env: &[(&str, &str)]) -> Self {
        Self::spawn_in(&corpus_free_agent_dir(), model, env)
    }

    /// A child with its own agent directory.
    ///
    /// `PI_CODING_AGENT_DIR` is where `settings.json` lives, and every
    /// session in this file shares one directory by default. A test that
    /// writes a setting therefore needs its own, or the next test to start
    /// reads what the last one wrote.
    fn spawn_in(agent_dir: &Path, model: &str, env: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pi"));
        command
            .args(["--rpc", "--model", model])
            .env("PI_CODING_AGENT_DIR", agent_dir);
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn pi --rpc");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn send(&mut self, command: Value) {
        writeln!(self.stdin, "{command}").expect("write command");
        self.stdin.flush().expect("flush");
    }

    /// Read one stdout line, failing with the child's stderr if it exits
    /// or the read times out.
    fn read_line(&mut self) -> Value {
        let mut line = String::new();
        let deadline = Instant::now() + TIMEOUT;
        loop {
            // `BufRead::read_line` blocks, so the deadline is enforced by
            // checking after each line; a hung child would still hang here,
            // which is why the tests below always pair a request with a
            // reply the server owes.
            let read = self.stdout.read_line(&mut line).expect("read stdout");
            assert!(read > 0, "pi --rpc closed stdout before replying");
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                return serde_json::from_str(trimmed).expect("stdout line is JSON");
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for a reply from pi --rpc"
            );
        }
    }

    /// Read lines until one is a `response` for `command`.
    fn read_response(&mut self, command: &str) -> Value {
        for _ in 0..200 {
            let value = self.read_line();
            if value["type"] == json!("response") && value["command"] == json!(command) {
                return value;
            }
        }
        panic!("no response for {command} arrived");
    }

    /// Drain stdout until the process exits, returning the exit status.
    /// Drop stdin and wait for the exit status, bounded by [`TIMEOUT`].
    /// `Child::wait` alone would hang the whole suite when the child is
    /// parked on a request that is never answered.
    fn finish(mut self) -> i32 {
        drop(self.stdin);
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match self.child.try_wait().expect("try_wait for pi") {
                Some(status) => return status.code().expect("pi exited with a signal"),
                None => {
                    assert!(
                        Instant::now() < deadline,
                        "pi --rpc did not exit within {TIMEOUT:?}"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    /// Drop stdin, wait for the exit status, and return everything the
    /// child wrote on the way out.
    ///
    /// The only reliable "the turn is over" barrier: `agent_settled` is
    /// emitted per agent *run*, and the automatic compaction runs after it,
    /// and `get_state` is answered from the server loop while a turn is
    /// still going. EOF cannot lie — the child drains its in-flight turn
    /// before exiting (`drain_in_flight`), so everything the turn produced
    /// has been written by the time this returns.
    fn finish_collecting_events(self) -> (i32, Vec<Value>) {
        let EnvelopeSession {
            child,
            stdin,
            mut stdout,
        } = self;
        drop(stdin);
        // Reading to EOF *is* the barrier: stdout closes when the child
        // exits, and it only exits after the in-flight turn has drained.
        let mut events = Vec::new();
        let mut line = String::new();
        while stdout.read_line(&mut line).expect("read stdout") > 0 {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                events.push(serde_json::from_str(trimmed).expect("stdout line is JSON"));
            }
            line.clear();
        }
        let mut child = child;
        let code = loop {
            match child.try_wait().expect("try_wait for pi") {
                Some(status) => break status.code().expect("pi exited with a signal"),
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        (code, events)
    }

    /// Send a command that the server refuses while a turn is in flight,
    /// retrying until the turn slot frees up.
    ///
    /// `agent_settled` reaches the client before the server has processed
    /// the turn's completion, so there is a window in which the turn is
    /// over as far as the stream is concerned and still occupies the slot.
    /// Any client hits this; polling is how it is supposed to be handled.
    fn retry_when_busy(&mut self, command: Value, command_name: &str) -> Value {
        for _ in 0..200 {
            self.send(command.clone());
            let response = self.read_response(command_name);
            // `prompt` says "Agent is already processing" and `compact`
            // says "a turn is in flight"; both mean the same thing here.
            let busy = response["error"].as_str().is_some_and(|message| {
                message.contains("in flight") || message.contains("already processing")
            });
            if !busy {
                return response;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("{command_name} stayed busy for the whole turn");
    }

    /// Read until the turn reports `agent_settled`.
    fn read_until_settled(&mut self) {
        for _ in 0..200 {
            if self.read_line()["type"] == json!("agent_settled") {
                return;
            }
        }
        panic!("the turn never settled");
    }
}

#[test]
fn get_state_uses_the_upstream_envelope_shape() {
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "a1", "type": "get_state"}));
    let response = session.read_response("get_state");

    assert_eq!(response["id"], json!("a1"));
    assert_eq!(response["type"], json!("response"));
    assert_eq!(response["success"], json!(true));
    // `RpcSessionState` (rpc-types.ts:96-108) — deliberately a different
    // object from the JSON-RPC `get_state` result.
    let state = &response["data"];
    assert!(state["thinkingLevel"].is_string(), "{state}");
    assert_eq!(state["isStreaming"], json!(false));
    // Upstream's default for both is `one-at-a-time`
    // (`SettingsManager.getSteeringMode`, `agent.ts:231`).
    assert_eq!(state["steeringMode"], json!("one-at-a-time"));
    assert_eq!(state["followUpMode"], json!("one-at-a-time"));
    assert_eq!(state["messageCount"], json!(0));
    assert_eq!(state["pendingMessageCount"], json!(0));
    assert!(state["sessionId"].as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(session.finish(), 0);
}

#[test]
fn clear_queue_drops_a_message_that_was_queued_during_the_turn() {
    // `clear_queue` used to answer `{"steering": [], "followUp": []}` while
    // leaving the messages where they were, so the turn went on to send
    // exactly what the client had just been told was dropped. The proof is
    // the request bodies: a cleared message never reaches the model.
    let server = SlowModelServer::spawn(Duration::from_millis(1500));
    let mut session = EnvelopeSession::spawn_with_model(
        "deepseek/deepseek-chat",
        &[
            ("DEEPSEEK_BASE_URL", server.url.as_str()),
            ("DEEPSEEK_API_KEY", "test-key"),
        ],
    );

    session.send(json!({"id": "p", "type": "prompt", "message": "first"}));
    assert_eq!(session.read_response("prompt")["success"], json!(true));

    session.send(json!({"id": "s", "type": "steer", "message": "dropped on arrival"}));
    assert_eq!(session.read_response("steer")["success"], json!(true));

    session.send(json!({"id": "g1", "type": "get_state"}));
    let queued = session.read_response("get_state");
    assert_eq!(
        queued["data"]["pendingMessageCount"],
        json!(1),
        "the steered message is waiting: {queued}"
    );

    session.send(json!({"id": "c", "type": "clear_queue"}));
    let cleared = session.read_response("clear_queue");
    assert_eq!(cleared["success"], json!(true), "{cleared}");
    assert_eq!(
        cleared["data"],
        json!({ "steering": ["dropped on arrival"], "followUp": [] }),
        "upstream `clearQueue()` returns the messages it removed: {cleared}"
    );

    session.send(json!({"id": "g2", "type": "get_state"}));
    let emptied = session.read_response("get_state");
    assert_eq!(
        emptied["data"]["pendingMessageCount"],
        json!(0),
        "clearing has to reset the reported depth too: {emptied}"
    );

    session.read_until_settled();
    assert_eq!(session.finish(), 0);

    let sent = server.bodies().join("\n");
    assert!(sent.contains("first"), "the prompt itself was sent: {sent}");
    assert!(
        !sent.contains("dropped on arrival"),
        "a cleared message must never be sent to the model: {sent}"
    );
    server.finish();
}

#[test]
fn an_uncleared_steer_is_sent_after_the_turn_it_arrived_during() {
    // The other half of the same contract, and the control for the test
    // above: without a `clear_queue`, the queued message is delivered, so
    // `pendingMessageCount` going 0 -> 1 -> 0 there is the clearing and not
    // the turn boundary.
    let server = SlowModelServer::spawn(Duration::from_millis(1500));
    let mut session = EnvelopeSession::spawn_with_model(
        "deepseek/deepseek-chat",
        &[
            ("DEEPSEEK_BASE_URL", server.url.as_str()),
            ("DEEPSEEK_API_KEY", "test-key"),
        ],
    );

    session.send(json!({"id": "p", "type": "prompt", "message": "first"}));
    assert_eq!(session.read_response("prompt")["success"], json!(true));
    session.send(json!({"id": "s", "type": "follow_up", "message": "kept"}));
    assert_eq!(session.read_response("follow_up")["success"], json!(true));

    session.send(json!({"id": "g", "type": "get_state"}));
    let state = session.read_response("get_state");
    assert_eq!(
        state["data"]["pendingMessageCount"],
        json!(1),
        "an uncleared message stays pending: {state}"
    );

    session.read_until_settled();
    assert_eq!(session.finish(), 0);

    let sent = server.bodies().join("\n");
    assert!(
        sent.contains("kept"),
        "an uncleared follow-up is the next prompt: {sent}"
    );
    server.finish();
}

/// Count how many requests the model server was asked to answer.
fn request_count(bodies: &[String]) -> usize {
    bodies.len()
}

#[test]
fn steering_mode_all_batches_queued_messages_into_one_request() {
    // `set_steering_mode` used to store a string that nothing read, so
    // "all" and "one-at-a-time" ran the same code. The difference is
    // observable in the request bodies: `all` hands the model every queued
    // message at once (one response covers all of them), `one-at-a-time`
    // spends a whole request per message.
    let server = SlowModelServer::spawn(Duration::from_millis(1500));
    let mut session = EnvelopeSession::spawn_with_model(
        "deepseek/deepseek-chat",
        &[
            ("DEEPSEEK_BASE_URL", server.url.as_str()),
            ("DEEPSEEK_API_KEY", "test-key"),
        ],
    );

    session.send(json!({"id": "m", "type": "set_steering_mode", "mode": "all"}));
    assert_eq!(
        session.read_response("set_steering_mode")["success"],
        json!(true)
    );

    session.send(json!({"id": "p", "type": "prompt", "message": "first"}));
    assert_eq!(session.read_response("prompt")["success"], json!(true));
    for (id, text) in [("s1", "second"), ("s2", "third")] {
        session.send(json!({"id": id, "type": "steer", "message": text}));
        assert_eq!(session.read_response("steer")["success"], json!(true));
    }

    session.read_until_settled();
    assert_eq!(session.finish(), 0);

    let bodies = server.bodies();
    assert_eq!(
        request_count(&bodies),
        2,
        "the two steered messages belong in the same request as each other: {bodies:#?}"
    );
    let batched = &bodies[1];
    assert!(
        batched.contains("second") && batched.contains("third"),
        "one response saw both queued messages: {batched}"
    );
    server.finish();
}

#[test]
fn the_default_queue_mode_is_one_at_a_time_and_survives_in_settings() {
    // Two things at once: the reported default has to be upstream's
    // `one-at-a-time`, and the verb has to persist, or `get_state` would
    // report a mode the next process does not start with.
    let agent_dir = isolated_agent_dir("queue-mode");
    let mut session = EnvelopeSession::spawn_in(&agent_dir, "faux/faux-model", &[]);

    session.send(json!({"id": "g0", "type": "get_state"}));
    let defaults = session.read_response("get_state");
    assert_eq!(
        defaults["data"]["steeringMode"],
        json!("one-at-a-time"),
        "{defaults}"
    );
    assert_eq!(
        defaults["data"]["followUpMode"],
        json!("one-at-a-time"),
        "{defaults}"
    );

    session.send(json!({"id": "m", "type": "set_follow_up_mode", "mode": "all"}));
    assert_eq!(
        session.read_response("set_follow_up_mode")["success"],
        json!(true)
    );
    session.send(json!({"id": "g1", "type": "get_state"}));
    let after = session.read_response("get_state");
    assert_eq!(after["data"]["followUpMode"], json!("all"), "{after}");
    assert_eq!(
        after["data"]["steeringMode"],
        json!("one-at-a-time"),
        "{after}"
    );
    assert_eq!(session.finish(), 0);

    let settings = std::fs::read_to_string(agent_dir.join("settings.json"))
        .expect("settings.json was written");
    let written: Value = serde_json::from_str(&settings).expect("settings.json is JSON");
    assert_eq!(written["followUpMode"], json!("all"), "{settings}");

    // And a second process starts from the file, not from the default.
    let mut session = EnvelopeSession::spawn_in(&agent_dir, "faux/faux-model", &[]);
    session.send(json!({"id": "g", "type": "get_state"}));
    let restored = session.read_response("get_state");
    assert_eq!(restored["data"]["followUpMode"], json!("all"), "{restored}");
    assert_eq!(session.finish(), 0);
}

#[test]
fn steering_is_delivered_before_a_follow_up_queued_in_the_same_window() {
    // Upstream drains `steeringQueue` at the top of its inner loop and
    // `followUpQueue` at the bottom, so a follow-up queued after a steer in
    // the same window goes second. One channel here, so the order is
    // restored from the verb each message arrived on.
    let server = SlowModelServer::spawn(Duration::from_millis(1500));
    let mut session = EnvelopeSession::spawn_with_model(
        "deepseek/deepseek-chat",
        &[
            ("DEEPSEEK_BASE_URL", server.url.as_str()),
            ("DEEPSEEK_API_KEY", "test-key"),
        ],
    );

    session.send(json!({"id": "p", "type": "prompt", "message": "first"}));
    assert_eq!(session.read_response("prompt")["success"], json!(true));
    session.send(json!({"id": "f", "type": "follow_up", "message": "follows the steer"}));
    assert_eq!(session.read_response("follow_up")["success"], json!(true));
    session.send(json!({"id": "s", "type": "steer", "message": "steers ahead"}));
    assert_eq!(session.read_response("steer")["success"], json!(true));

    session.read_until_settled();
    assert_eq!(session.finish(), 0);

    let bodies = server.bodies();
    let steered_at = bodies
        .iter()
        .position(|body| body.contains("steers ahead"))
        .unwrap_or_else(|| panic!("the steer was never sent: {bodies:#?}"));
    let followed_at = bodies
        .iter()
        .position(|body| body.contains("follows the steer"))
        .unwrap_or_else(|| panic!("the follow-up was never sent: {bodies:#?}"));
    assert!(
        steered_at < followed_at,
        "steering is drained first: {} requests, steer at {steered_at}, follow-up at {followed_at}",
        bodies.len()
    );
    server.finish();
}

#[test]
fn set_auto_compaction_round_trips_and_is_written_to_settings() {
    let agent_dir = isolated_agent_dir("auto-compaction");
    let mut session = EnvelopeSession::spawn_in(&agent_dir, "faux/faux-model", &[]);

    session.send(json!({"id": "a", "type": "set_auto_compaction", "enabled": false}));
    assert_eq!(
        session.read_response("set_auto_compaction")["success"],
        json!(true)
    );
    session.send(json!({"id": "g1", "type": "get_state"}));
    let after = session.read_response("get_state");
    assert_eq!(
        after["data"]["autoCompactionEnabled"],
        json!(false),
        "{after}"
    );
    assert_eq!(session.finish(), 0);

    let settings = std::fs::read_to_string(agent_dir.join("settings.json"))
        .expect("settings.json was written");
    let written: Value = serde_json::from_str(&settings).expect("settings.json is JSON");
    assert_eq!(written["compaction"]["enabled"], json!(false), "{settings}");

    let mut session = EnvelopeSession::spawn_in(&agent_dir, "faux/faux-model", &[]);
    session.send(json!({"id": "g2", "type": "get_state"}));
    let restored = session.read_response("get_state");
    assert_eq!(
        restored["data"]["autoCompactionEnabled"],
        json!(false),
        "the toggle has to survive a restart: {restored}"
    );
    assert_eq!(session.finish(), 0);
}

/// Seed an agent directory's `settings.json` before the child reads it.
fn write_settings(agent_dir: &Path, settings: Value) {
    std::fs::create_dir_all(agent_dir).expect("create agent dir");
    std::fs::write(agent_dir.join("settings.json"), settings.to_string())
        .expect("write settings.json");
}

/// Settings that make the automatic compaction check fire after any turn.
///
/// The reserve is larger than the faux model's whole 8k window, so the
/// threshold is always crossed; `keepRecentTokens: 1` puts the cut point at
/// the last turn boundary, which is the earliest one with something in front
/// of it to summarize.
fn eager_compaction_settings() -> Value {
    json!({
        "compaction": {
            "enabled": true,
            "reserveTokens": 8192,
            "keepRecentTokens": 1,
        }
    })
}

#[test]
fn auto_compaction_runs_between_turns_and_is_bracketed() {
    // `set_auto_compaction` used to store a flag nothing read, and the
    // check itself only existed in the interactive driver. With a reserve
    // bigger than the model's window every turn crosses the threshold, so
    // the bracket has to appear on the stream after the turn settles.
    let agent_dir = isolated_agent_dir("auto-compact-runs");
    write_settings(&agent_dir, eager_compaction_settings());
    let mut session = EnvelopeSession::spawn_in(&agent_dir, "faux/faux-model", &[]);

    // Three turns: the cut point always keeps the last one, so a
    // single-turn history has nothing to summarize no matter how small
    // `keepRecentTokens` is.
    for id in ["p1", "p2", "p3"] {
        let accepted = session.retry_when_busy(
            json!({"id": id, "type": "prompt", "message": format!("turn {id}")}),
            "prompt",
        );
        assert_eq!(accepted["success"], json!(true), "{accepted}");
        session.read_until_settled();
    }

    let (code, events) = session.finish_collecting_events();
    assert_eq!(code, 0);

    let started = events
        .iter()
        .find(|event| event["type"] == json!("compaction_start"))
        .expect("the threshold was crossed, so a compaction started");
    let ended = events
        .iter()
        .find(|event| event["type"] == json!("compaction_end"))
        .expect("the compaction bracket has to close");

    assert_eq!(started["reason"], json!("threshold"), "{started}");
    assert_eq!(ended["reason"], json!("threshold"), "{ended}");
    assert!(
        events.iter().any(|event| {
            event["type"] == json!("entry_appended")
                && event["entry"]["type"] == json!("compaction")
        }),
        "the compaction entry is announced like every other appended entry: {ended}"
    );
    assert!(
        ended["result"]["summary"].is_string(),
        "a successful compaction carries its result: {ended}"
    );
    assert_eq!(ended["aborted"], json!(false), "{ended}");
}

#[test]
fn set_auto_compaction_false_stops_the_check_entirely() {
    // The control for the test above. Same settings, so the threshold is
    // crossed either way; the only difference is the verb, and it has to
    // be the reason nothing is emitted.
    let agent_dir = isolated_agent_dir("auto-compact-off");
    write_settings(&agent_dir, eager_compaction_settings());
    let mut session = EnvelopeSession::spawn_in(&agent_dir, "faux/faux-model", &[]);

    session.send(json!({"id": "a", "type": "set_auto_compaction", "enabled": false}));
    assert_eq!(
        session.read_response("set_auto_compaction")["success"],
        json!(true)
    );

    session.send(json!({"id": "p", "type": "prompt", "message": "hello"}));
    assert_eq!(session.read_response("prompt")["success"], json!(true));

    let (code, events) = session.finish_collecting_events();
    assert_eq!(code, 0);
    assert!(
        !events
            .iter()
            .any(|event| event["type"] == json!("compaction_start")),
        "auto-compaction was switched off, so nothing may compact"
    );
}

#[test]
fn a_manual_compaction_reaches_the_session_file() {
    // The `compact` verb rewrote the in-memory history and announced an
    // entry, but never wrote one: a resumed session replayed the full
    // transcript and the summary the client was told about was gone.
    let agent_dir = isolated_agent_dir("manual-compact");
    // The toggle is off so the automatic check cannot compact the history
    // out from under this test; a manual compaction ignores it anyway,
    // which is exactly upstream's split between the two.
    write_settings(
        &agent_dir,
        json!({"compaction": {"enabled": false, "keepRecentTokens": 1}}),
    );
    let mut session = EnvelopeSession::spawn_in(&agent_dir, "faux/faux-model", &[]);
    session.send(json!({"id": "g", "type": "get_state"}));
    let before = session.read_response("get_state");
    let file = before["data"]["sessionFile"]
        .as_str()
        .unwrap_or_else(|| panic!("no sessionFile at startup: {before}"))
        .to_string();

    // Three turns: the cut point always keeps the last one, so a
    // single-turn history has nothing to summarize no matter how small
    // `keepRecentTokens` is.
    for id in ["p1", "p2", "p3"] {
        let accepted = session.retry_when_busy(
            json!({"id": id, "type": "prompt", "message": format!("turn {id}")}),
            "prompt",
        );
        assert_eq!(accepted["success"], json!(true), "{accepted}");
        session.read_until_settled();
    }

    let compacted = session.retry_when_busy(json!({"id": "c", "type": "compact"}), "compact");
    assert_eq!(compacted["success"], json!(true), "{compacted}");
    assert_eq!(session.finish(), 0);

    let raw = std::fs::read_to_string(&file).unwrap_or_else(|err| panic!("{file}: {err}"));
    let types: Vec<String> = raw
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|entry| entry["type"].as_str().map(str::to_string))
        .collect();
    assert!(
        types.iter().any(|entry| entry == "compaction"),
        "the compaction has to be in the transcript, not only on the wire: {raw}"
    );
}

#[test]
fn compact_aborts_the_turn_in_flight_instead_of_refusing() {
    // Upstream `session.compact()` opens with `await this.abort()`
    // (`agent-session.ts:1968`): compacting during a turn stops the turn.
    // This port answered "a turn is in flight", so a client could never
    // compact a session it was actively working in — which is the one case
    // compaction exists for.
    let server = SlowModelServer::spawn(Duration::from_millis(3000));
    let mut session = EnvelopeSession::spawn_with_model(
        "deepseek/deepseek-chat",
        &[
            ("DEEPSEEK_BASE_URL", server.url.as_str()),
            ("DEEPSEEK_API_KEY", "test-key"),
        ],
    );

    session.send(json!({"id": "p", "type": "prompt", "message": "hello"}));
    assert_eq!(session.read_response("prompt")["success"], json!(true));

    session.send(json!({"id": "c", "type": "compact"}));
    // The aborted turn's `turn_end` is written before the `compact`
    // response, so it has to be collected here rather than read after.
    let mut compacted = None;
    let mut saw_abort = false;
    for _ in 0..200 {
        let event = session.read_line();
        if event["type"] == json!("turn_end") && event["stop_reason"] == json!("aborted") {
            saw_abort = true;
        }
        if event["type"] == json!("response") && event["command"] == json!("compact") {
            compacted = Some(event);
            break;
        }
    }
    let compacted = compacted.expect("compact answered");
    assert!(
        !compacted["error"]
            .as_str()
            .is_some_and(|message| message.contains("in flight")),
        "compact stops the turn rather than refusing: {compacted}"
    );
    // One user message is still nothing to summarize, and saying so is the
    // right answer — the point is that the turn was stopped to find out.
    assert!(
        compacted["error"]
            .as_str()
            .is_some_and(|message| message.starts_with("compact: nothing to compact")),
        "{compacted}"
    );
    assert!(
        saw_abort,
        "the stopped turn has to report its own boundary to the client"
    );

    // And the slot it was holding is free again.
    session.send(json!({"id": "p2", "type": "prompt", "message": "again"}));
    let next = session.read_response("prompt");
    assert_eq!(next["success"], json!(true), "{next}");
    server.finish();
    assert_eq!(session.finish(), 0);
}

#[test]
fn switch_session_stops_the_turn_in_flight_instead_of_refusing() {
    // Same rule as `compact`, from the other direction: upstream's
    // `switchSession` runs `teardownCurrent`, which is
    // `await this.session.abort()` (`agent-session-runtime.ts:167-170`).
    // It even says why — "settle any active response first so the aborted
    // turn (including tool results) is persisted to the outgoing session
    // before it is replaced". This port answered
    // `"switch_session: a turn is in flight"` instead.
    let server = SlowModelServer::spawn(Duration::from_millis(3000));
    let mut session = EnvelopeSession::spawn_with_model(
        "deepseek/deepseek-chat",
        &[
            ("DEEPSEEK_BASE_URL", server.url.as_str()),
            ("DEEPSEEK_API_KEY", "test-key"),
        ],
    );

    session.send(json!({"id": "g", "type": "get_state"}));
    let state = session.read_response("get_state");
    let file = state["data"]["sessionFile"]
        .as_str()
        .unwrap_or_else(|| panic!("no sessionFile at startup: {state}"))
        .to_string();

    session.send(json!({"id": "p", "type": "prompt", "message": "hello"}));
    assert_eq!(session.read_response("prompt")["success"], json!(true));

    session.send(json!({"id": "sw", "type": "switch_session", "sessionPath": file}));
    let switched = session.read_response("switch_session");
    assert_eq!(
        switched["success"],
        json!(true),
        "switching stops the turn rather than refusing: {switched}"
    );

    // The stopped turn reports its own boundary, and the slot is free.
    session.send(json!({"id": "p2", "type": "prompt", "message": "again"}));
    let next = session.read_response("prompt");
    assert_eq!(next["success"], json!(true), "{next}");
    server.finish();
    assert_eq!(session.finish(), 0);
}

#[test]
fn a_switched_session_reports_the_file_it_reopened() {
    // The control for the test above: the switch really moved the server,
    // rather than answering success and staying where it was.
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "g1", "type": "get_state"}));
    let first = session.read_response("get_state");
    let first_file = first["data"]["sessionFile"]
        .as_str()
        .expect("sessionFile")
        .to_string();
    let first_id = first["data"]["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();

    session.send(json!({"id": "n", "type": "new_session"}));
    assert_eq!(session.read_response("new_session")["success"], json!(true));
    session.send(json!({"id": "g2", "type": "get_state"}));
    let second = session.read_response("get_state");
    let second_id = second["data"]["sessionId"].as_str().expect("sessionId");
    assert_ne!(second_id, first_id, "new_session mints a new id");

    session.send(json!({"id": "sw", "type": "switch_session", "sessionPath": first_file.clone()}));
    let switched = session.read_response("switch_session");
    assert_eq!(switched["success"], json!(true), "{switched}");
    session.send(json!({"id": "g3", "type": "get_state"}));
    let back = session.read_response("get_state");
    assert_eq!(back["data"]["sessionId"], json!(first_id), "{back}");
    assert_eq!(back["data"]["sessionFile"], json!(first_file), "{back}");
    assert_eq!(session.finish(), 0);
}

#[test]
fn set_auto_retry_changes_the_live_policy_and_is_written_to_settings() {
    // The flag used to be recorded and read back while the retry budget
    // stayed whatever it was at construction, so a client that turned
    // retrying off kept watching the provider retry.
    let agent_dir = isolated_agent_dir("auto-retry");
    let mut session = EnvelopeSession::spawn_in(&agent_dir, "faux/faux-model", &[]);

    session.send(json!({"id": "g0", "type": "get_state"}));
    let before = session.read_response("get_state");
    assert_eq!(
        before["data"]["autoRetryEnabled"],
        json!(true),
        "retrying is on unless settings.json says otherwise: {before}"
    );

    session.send(json!({"id": "s", "type": "set_auto_retry", "enabled": false}));
    assert_eq!(
        session.read_response("set_auto_retry")["success"],
        json!(true)
    );

    session.send(json!({"id": "g1", "type": "get_state"}));
    let after = session.read_response("get_state");
    assert_eq!(after["data"]["autoRetryEnabled"], json!(false), "{after}");
    assert_eq!(session.finish(), 0);

    // Upstream's `setAutoRetryEnabled` writes `retry.enabled` through its
    // settings manager, so the choice has to outlive the process.
    let settings = agent_dir.join("settings.json");
    let raw = std::fs::read_to_string(&settings)
        .unwrap_or_else(|err| panic!("read {}: {err}", settings.display()));
    let parsed: Value = serde_json::from_str(&raw).expect("settings.json is JSON");
    assert_eq!(
        parsed["retry"]["enabled"],
        json!(false),
        "retry.enabled is persisted: {raw}"
    );
}

#[test]
fn abort_retry_says_when_there_was_no_retry_to_cancel() {
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "a", "type": "abort_retry"}));
    let response = session.read_response("abort_retry");
    assert_eq!(response["success"], json!(true), "{response}");
    assert_eq!(
        response["data"],
        json!({ "aborted": false }),
        "with no retry running, `aborted: false` is the only honest answer: {response}"
    );
    assert_eq!(session.finish(), 0);
}

#[test]
fn steer_and_follow_up_are_queued_when_no_turn_is_running() {
    // Upstream `steer` / `followUp` only push onto the agent's queues; they
    // do not check that a turn is running, and answer `{disposition:
    // "queued"}`. The message waits for the next run.
    let mut session = EnvelopeSession::spawn();
    for (id, verb) in [("s", "steer"), ("f", "follow_up")] {
        session.send(json!({"id": id, "type": verb, "message": "hello"}));
        let response = session.read_response(verb);
        assert_eq!(response["success"], json!(true), "{verb}: {response}");
        assert_eq!(
            response["data"],
            json!({ "disposition": "queued" }),
            "{verb}: {response}"
        );
    }
    session.send(json!({"id": "g", "type": "get_state"}));
    let state = session.read_response("get_state");
    assert_eq!(state["data"]["pendingMessageCount"], json!(2), "{state}");
    assert_eq!(session.finish(), 0);
}

#[test]
fn abort_retry_cancels_a_retry_that_is_actually_waiting() {
    // The whole point of the control: the first request fails transiently,
    // the loop sits out a 2 s backoff, and `abort_retry` ends it instead of
    // answering success without having touched anything.
    let server = SlowModelServer::with_first_reply(Duration::from_millis(0), true);
    let agent_dir = isolated_agent_dir("abort-retry");
    let mut session = EnvelopeSession::spawn_in(
        &agent_dir,
        "deepseek/deepseek-chat",
        &[
            ("DEEPSEEK_BASE_URL", server.url.as_str()),
            ("DEEPSEEK_API_KEY", "test-key"),
        ],
    );

    session.send(json!({"id": "p", "type": "prompt", "message": "go"}));
    assert_eq!(session.read_response("prompt")["success"], json!(true));

    // The first request has to land before a retry can be scheduled.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while server.bodies().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the turn never reached the model server"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Poll: the retry is only cancellable while it is waiting, and the
    // backoff window is what makes that observable.
    let mut aborted = None;
    for _ in 0..400 {
        session.send(json!({"id": "a", "type": "abort_retry"}));
        let response = session.read_response("abort_retry");
        if response["data"]["aborted"] == json!(true) {
            aborted = Some(response);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        aborted.is_some(),
        "a transient failure should put the loop into a cancellable backoff"
    );

    session.read_until_settled();
    assert_eq!(session.finish(), 0);
    assert_eq!(
        server.bodies().len(),
        1,
        "the cancelled retry must not have made a second request"
    );
    server.finish();
}

#[test]
fn an_unknown_command_is_reported_in_the_upstream_wording() {
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "z", "type": "no_such_command"}));
    let response = session.read_response("no_such_command");
    assert_eq!(response["success"], json!(false));
    assert_eq!(
        response["error"],
        json!("Unknown command: no_such_command"),
        "{response}"
    );
    assert_eq!(session.finish(), 0);
}

#[test]
fn get_commands_lists_the_slash_commands_a_prompt_can_invoke() {
    // Upstream `get_commands` (`rpc-mode.ts`) is the catalog of slash
    // commands (extension commands, prompt templates, `skill:<name>`), not a
    // list of RPC verbs. A prompt template in the agent directory has to
    // show up as `source: "prompt"`.
    let agent_dir = isolated_agent_dir("get-commands");
    let prompts = agent_dir.join("prompts");
    std::fs::create_dir_all(&prompts).expect("create prompts dir");
    std::fs::write(
        prompts.join("greet.md"),
        "---\ndescription: Say hello\n---\nHello $1\n",
    )
    .expect("write prompt template");
    let mut session = EnvelopeSession::spawn_in(&agent_dir, "faux/faux-model", &[]);
    session.send(json!({"id": "gc", "type": "get_commands"}));
    let response = session.read_response("get_commands");
    assert_eq!(response["success"], json!(true), "{response}");
    let commands = response["data"]["commands"]
        .as_array()
        .unwrap_or_else(|| panic!("no command list: {response}"));
    let greet = commands
        .iter()
        .find(|command| command["name"] == json!("greet"))
        .unwrap_or_else(|| panic!("the prompt template is a command: {response}"));
    assert_eq!(greet["source"], json!("prompt"), "{greet}");
    assert_eq!(greet["description"], json!("Say hello"), "{greet}");
    assert!(greet["sourceInfo"]["path"].is_string(), "{greet}");
    assert_eq!(session.finish(), 0);
}

#[test]
fn fork_without_an_entry_id_is_refused_with_the_payload_field_named() {
    // A malformed request is a client error, not a capability gap: the
    // wording says which field is missing rather than pretending the
    // command does not exist.
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "f", "type": "fork"}));
    let response = session.read_response("fork");
    assert_eq!(response["success"], json!(false), "{response}");
    assert!(
        response["error"]
            .as_str()
            .is_some_and(|message| message.contains("entryId")),
        "the missing field must be named: {response}"
    );
    assert_eq!(session.finish(), 0);
}

#[test]
fn clone_on_an_unsaved_session_refuses_instead_of_faking_success() {
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "c", "type": "clone"}));
    let response = session.read_response("clone");
    assert_eq!(response["success"], json!(false), "{response}");
    assert!(
        response.get("data").is_none(),
        "a refusal must not carry a data payload: {response}"
    );
    assert!(
        response["error"]
            .as_str()
            .is_some_and(|e| e.contains("has not been saved yet")),
        "{response}"
    );
    assert_eq!(session.finish(), 0);
}

#[test]
fn set_session_name_shows_up_in_the_next_get_state() {
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "n", "type": "set_session_name", "name": "audit"}));
    let named = session.read_response("set_session_name");
    assert_eq!(named["success"], json!(true), "{named}");
    assert!(
        named.get("data").is_none(),
        "set_session_name answers with no payload: {named}"
    );

    session.send(json!({"id": "n2", "type": "get_state"}));
    let state = session.read_response("get_state");
    assert_eq!(state["data"]["sessionName"], json!("audit"), "{state}");
    assert_eq!(session.finish(), 0);
}

#[test]
fn an_empty_session_name_is_refused() {
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "n", "type": "set_session_name", "name": "  "}));
    let response = session.read_response("set_session_name");
    assert_eq!(response["success"], json!(false), "{response}");
    assert_eq!(
        response["error"],
        json!("Session name cannot be empty"),
        "{response}"
    );
    assert_eq!(session.finish(), 0);
}

#[test]
fn get_entries_and_get_tree_describe_the_recorded_turn() {
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "p", "type": "prompt", "message": "hello"}));
    let accepted = session.read_response("prompt");
    assert_eq!(accepted["success"], json!(true), "{accepted}");
    for _ in 0..200 {
        let event = session.read_line();
        if event["type"] == json!("agent_settled") {
            break;
        }
    }

    session.send(json!({"id": "e", "type": "get_entries"}));
    let entries = session.read_response("get_entries");
    let list = entries["data"]["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("no entries: {entries}"));
    assert!(!list.is_empty(), "{entries}");
    let leaf = entries["data"]["leafId"]
        .as_str()
        .unwrap_or_else(|| panic!("no leafId: {entries}"))
        .to_string();
    assert_eq!(list.last().unwrap()["id"], json!(leaf), "{entries}");
    // The session's real entries: state entries (`model_change`, ...) are
    // there beside the messages, and `message` entries carry the role in
    // upstream's spelling.
    for entry in list {
        assert!(entry["id"].is_string(), "{entry}");
        if entry["type"] == json!("message") {
            assert!(entry["message"]["role"].is_string(), "{entry}");
        }
    }
    let types: Vec<&str> = list
        .iter()
        .map(|entry| entry["type"].as_str().unwrap_or_default())
        .collect();
    assert!(types.contains(&"model_change"), "{types:?}");
    assert!(types.contains(&"message"), "{types:?}");
    let roles: Vec<&str> = list
        .iter()
        .filter_map(|entry| entry["message"]["role"].as_str())
        .collect();
    assert_eq!(roles.first(), Some(&"user"), "{roles:?}");
    assert_eq!(roles.last(), Some(&"assistant"), "{roles:?}");
    // The id `fork` offers for the prompt is an id of this list.
    session.send(json!({"id": "f", "type": "get_fork_messages"}));
    let forks = session.read_response("get_fork_messages");
    let fork_id = &forks["data"]["messages"][0]["entryId"];
    assert!(list.iter().any(|entry| &entry["id"] == fork_id), "{forks}");
    // The chain is linear here, so every entry but the first names the
    // previous one as its parent.
    for pair in list.windows(2) {
        assert_eq!(pair[1]["parentId"], pair[0]["id"], "{entries}");
    }

    session.send(json!({"id": "e", "type": "get_entries", "since": leaf}));
    let none_new = session.read_response("get_entries");
    assert_eq!(none_new["data"]["entries"], json!([]), "{none_new}");

    session.send(json!({"id": "t", "type": "get_tree"}));
    let tree = session.read_response("get_tree");
    assert_eq!(tree["data"]["leafId"], json!(leaf), "{tree}");
    // A linear history folds into one root with a nested child per entry.
    let mut node = &tree["data"]["tree"][0];
    let mut depth = 1;
    while !node["children"].as_array().unwrap().is_empty() {
        node = &node["children"][0];
        depth += 1;
    }
    assert_eq!(
        depth,
        list.len(),
        "tree depth must match entry count: {tree}"
    );
    assert_eq!(node["entry"]["id"], json!(leaf), "{tree}");
    assert_eq!(session.finish(), 0);
}

#[test]
fn get_entries_reports_an_unknown_anchor_instead_of_an_empty_page() {
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "e", "type": "get_entries", "since": "nope"}));
    let response = session.read_response("get_entries");
    assert_eq!(response["success"], json!(false), "{response}");
    assert_eq!(
        response["error"],
        json!("get_entries: entry not found: nope"),
        "{response}"
    );
    assert_eq!(session.finish(), 0);
}

#[test]
fn new_session_starts_a_fresh_file_and_a_fresh_id() {
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "g", "type": "get_state"}));
    let before = session.read_response("get_state");
    let first_id = before["data"]["sessionId"].as_str().unwrap().to_string();
    let first_file = before["data"]["sessionFile"].as_str().map(str::to_string);

    session.send(json!({"id": "n", "type": "new_session"}));
    let started = session.read_response("new_session");
    assert_eq!(started["success"], json!(true), "{started}");
    assert_eq!(started["data"]["cancelled"], json!(false), "{started}");

    session.send(json!({"id": "g", "type": "get_state"}));
    let after = session.read_response("get_state");
    let second_id = after["data"]["sessionId"].as_str().unwrap().to_string();
    assert_ne!(
        first_id, second_id,
        "new_session must mint a new id: {after}"
    );
    let second_file = after["data"]["sessionFile"].as_str().map(str::to_string);
    assert_ne!(
        first_file, second_file,
        "new_session must open a new file: {after}"
    );
    assert_eq!(after["data"]["messageCount"], json!(0), "{after}");
    assert_eq!(session.finish(), 0);
}

#[test]
fn get_session_stats_counts_a_turn_and_reports_token_totals() {
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "p", "type": "prompt", "message": "hello"}));
    assert_eq!(session.read_response("prompt")["success"], json!(true));
    for _ in 0..200 {
        let event = session.read_line();
        if event["type"] == json!("agent_settled") {
            break;
        }
    }

    session.send(json!({"id": "s", "type": "get_session_stats"}));
    let stats = session.read_response("get_session_stats");
    assert_eq!(stats["success"], json!(true), "{stats}");
    let data = &stats["data"];
    assert_eq!(data["userMessages"], json!(1), "{stats}");
    assert_eq!(data["assistantMessages"], json!(1), "{stats}");
    assert_eq!(data["totalMessages"], json!(2), "{stats}");
    assert!(data["sessionId"].is_string(), "{stats}");
    assert!(
        data["sessionFile"]
            .as_str()
            .is_some_and(|p| p.ends_with(".jsonl")),
        "the default store is JSONL: {stats}"
    );
    let tokens = &data["tokens"];
    for key in ["input", "output", "cacheRead", "cacheWrite", "total"] {
        assert!(tokens[key].is_u64(), "tokens.{key} missing: {stats}");
    }
    assert_eq!(session.finish(), 0);
}

#[test]
fn a_rpc_turn_is_recorded_in_an_upstream_readable_jsonl_file() {
    // Upstream's RPC mode persists every turn, so `get_state` names a file
    // from the first call and the transcript is on disk when the process
    // exits. Node reads it back with upstream's own loader rules, which is
    // the only proof the file is actually upstream-compatible.
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "g", "type": "get_state"}));
    let before = session.read_response("get_state");
    let file = before["data"]["sessionFile"]
        .as_str()
        .unwrap_or_else(|| panic!("no sessionFile at startup: {before}"))
        .to_string();
    assert!(file.ends_with(".jsonl"), "{file}");

    session.send(json!({"id": "p", "type": "prompt", "message": "hello"}));
    assert_eq!(session.read_response("prompt")["success"], json!(true));
    for _ in 0..200 {
        let event = session.read_line();
        if event["type"] == json!("agent_settled") {
            break;
        }
    }
    assert_eq!(session.finish(), 0);

    let path = PathBuf::from(&file);
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{file}: {err}"));
    let lines: Vec<Value> = raw
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("every session line is JSON"))
        .collect();
    assert!(lines.len() >= 3, "expected a header and a turn: {raw}");
    // Header first, then one entry per recorded message.
    assert_eq!(lines[0]["type"], json!("session"), "{raw}");
    assert_eq!(lines[0]["version"], json!(3), "{raw}");
    assert!(lines[0]["id"].is_string(), "{raw}");
    assert!(lines[0]["timestamp"].is_string(), "{raw}");
    assert!(lines[0]["cwd"].is_string(), "{raw}");
    let roles: Vec<&str> = lines[1..]
        .iter()
        .filter_map(|entry| entry["message"]["role"].as_str())
        .collect();
    assert_eq!(roles.first(), Some(&"user"), "{raw}");
    assert!(roles.contains(&"assistant"), "{raw}");
    // Usage is camelCase on the wire (`totalTokens`), matching what the
    // TS build writes.
    if let Some(usage) = lines[1..]
        .iter()
        .filter_map(|entry| entry["message"].get("usage"))
        .next()
    {
        assert!(usage.get("totalTokens").is_some(), "{usage}");
        assert!(usage.get("total").is_none(), "{usage}");
    }

    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/verify-upstream-jsonl.mjs");
    let output = Command::new("node")
        .arg(&script)
        .arg(&path)
        .output()
        .unwrap_or_else(|err| panic!("failed to run node: {err}"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "node could not load the session this RPC run wrote\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let report: Value = serde_json::from_str(stdout.trim()).expect("node prints a JSON report");
    // The script exits non-zero on any rule it could not satisfy, so
    // reaching here already means the loader accepted the file; these
    // assertions pin what it actually saw.
    assert_eq!(report["skippedLines"], json!(0), "{stdout}");
    assert_eq!(
        report["messageRoles"],
        json!(["user", "assistant"]),
        "{stdout}"
    );
}

/// Drive one faux turn to completion and return the entries recorded for it.
fn run_a_turn(session: &mut EnvelopeSession) -> Vec<Value> {
    session.send(json!({"id": "p", "type": "prompt", "message": "hello"}));
    assert_eq!(session.read_response("prompt")["success"], json!(true));
    for _ in 0..200 {
        if session.read_line()["type"] == json!("agent_settled") {
            break;
        }
    }
    session.send(json!({"id": "e", "type": "get_entries"}));
    let response = session.read_response("get_entries");
    assert_eq!(response["success"], json!(true), "{response}");
    response["data"]["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[test]
fn fork_branches_a_session_at_the_selected_user_message() {
    let mut session = EnvelopeSession::spawn();
    let entries = run_a_turn(&mut session);

    // `get_fork_messages` offers exactly the user messages, in order.
    session.send(json!({"id": "fm", "type": "get_fork_messages"}));
    let listed = session.read_response("get_fork_messages");
    let messages = listed["data"]["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(messages.len(), 1, "{listed}");
    assert_eq!(messages[0]["text"], json!("hello"), "{listed}");
    let entry_id = messages[0]["entryId"].as_str().unwrap().to_string();
    assert!(!entry_id.is_empty(), "{listed}");

    // The user entry is in the transcript, and its parent is the header-less
    // root of the branch.
    let user_entry = entries
        .iter()
        .find(|entry| entry["id"] == json!(entry_id))
        .unwrap_or_else(|| panic!("the user entry must be in get_entries: {entries:?}"));
    assert_eq!(user_entry["message"]["role"], json!("user"), "{user_entry}");

    session.send(json!({"id": "f", "type": "fork", "entryId": entry_id}));
    let forked = session.read_response("fork");
    assert_eq!(forked["success"], json!(true), "{forked}");
    assert_eq!(forked["data"]["cancelled"], json!(false), "{forked}");
    assert_eq!(forked["data"]["text"], json!("hello"), "{forked}");
    let new_file = forked["data"]["sessionFile"].as_str().unwrap().to_string();
    assert!(new_file.ends_with(".jsonl"), "{forked}");

    // The new file is a real upstream session holding the pre-selection
    // prefix, and it records where it branched from.
    let raw = std::fs::read_to_string(&new_file).expect("forked file");
    let lines: Vec<Value> = raw
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("JSON line"))
        .collect();
    assert_eq!(lines[0]["type"], json!("session"), "{raw}");
    assert!(
        lines[0]["parentSession"]
            .as_str()
            .is_some_and(|p| p.ends_with(".jsonl")),
        "a fork records its parent session: {raw}"
    );
    assert!(
        lines[1..]
            .iter()
            .all(|entry| entry["id"] != json!(entry_id)),
        "position before leaves the selected message out: {raw}"
    );

    // …and the server is now attached to it.
    session.send(json!({"id": "g", "type": "get_state"}));
    let state = session.read_response("get_state");
    assert_eq!(state["data"]["sessionFile"], json!(new_file), "{state}");
    assert_eq!(session.finish(), 0);
}

#[test]
fn clone_copies_the_session_up_to_and_including_its_leaf() {
    let mut session = EnvelopeSession::spawn();
    let entries = run_a_turn(&mut session);

    session.send(json!({"id": "c", "type": "clone"}));
    let cloned = session.read_response("clone");
    assert_eq!(cloned["success"], json!(true), "{cloned}");
    assert_eq!(cloned["data"]["cancelled"], json!(false), "{cloned}");
    let new_file = cloned["data"]["sessionFile"].as_str().unwrap().to_string();
    assert!(new_file.ends_with(".jsonl"), "{cloned}");

    // A clone keeps every entry, ids included, so an extension holding an
    // id from the source still resolves it in the copy.
    session.send(json!({"id": "e", "type": "get_entries"}));
    let after = session.read_response("get_entries");
    let ids: Vec<&Value> = after["data"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| &entry["id"])
        .collect();
    let source_ids: Vec<&Value> = entries.iter().map(|entry| &entry["id"]).collect();
    assert_eq!(ids, source_ids, "{after}");
    assert_eq!(session.finish(), 0);
}

#[test]
fn events_stream_bare_with_no_notification_wrapper() {
    let mut session = EnvelopeSession::spawn();
    session.send(json!({"id": "p", "type": "prompt", "message": "hello"}));

    // Upstream answers `prompt` on acceptance and reports the result
    // through the event stream (`rpc-types.ts:130`).
    let accepted = session.read_response("prompt");
    assert_eq!(accepted["success"], json!(true), "{accepted}");
    assert_eq!(
        accepted["data"],
        json!({ "disposition": "started" }),
        "upstream answers `prompt` with its disposition: {accepted}"
    );

    let mut settled = false;
    for _ in 0..200 {
        let event = session.read_line();
        assert_ne!(
            event["jsonrpc"],
            json!("2.0"),
            "the envelope dialect must not emit JSON-RPC frames: {event}"
        );
        assert_ne!(
            event["method"],
            json!("event"),
            "upstream events are bare, not `notification`-wrapped: {event}"
        );
        assert!(
            event["type"].is_string(),
            "every event is a bare typed object: {event}"
        );
        if event["type"] == json!("agent_settled") {
            settled = true;
            break;
        }
    }
    assert!(settled, "the turn never settled");
    assert_eq!(session.finish(), 0);
}

#[test]
fn the_json_rpc_dialect_is_unchanged() {
    // Same binary, same flag; only the first line differs. A client that
    // speaks strict JSON-RPC must keep getting `notification` wrappers and
    // numeric error codes.
    let mut child = Command::new(env!("CARGO_BIN_EXE_pi"))
        .args(["--rpc", "--model", "faux/faux-model"])
        .env("PI_CODING_AGENT_DIR", corpus_free_agent_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pi --rpc");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));

    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"get_state"}}"#).expect("write");
    stdin.flush().expect("flush");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("read");
    let response: Value = serde_json::from_str(line.trim()).expect("json");
    assert_eq!(response["jsonrpc"], json!("2.0"));
    assert_eq!(response["id"], json!(1));
    assert_eq!(response["result"]["sessionId"].is_string(), json!(true));

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn mode_rpc_is_the_same_surface_as_the_rpc_flag() {
    // Upstream only has `--mode rpc`; the port must not be reachable
    // through one spelling and not the other.
    let mut child = Command::new(env!("CARGO_BIN_EXE_pi"))
        .args(["--mode", "rpc", "--model", "faux/faux-model"])
        .env("PI_CODING_AGENT_DIR", corpus_free_agent_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pi --mode rpc");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));

    writeln!(stdin, r#"{{"type":"get_state"}}"#).expect("write");
    stdin.flush().expect("flush");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("read");
    let response: Value = serde_json::from_str(line.trim()).expect("json");
    assert_eq!(response["type"], json!("response"), "{response}");
    assert_eq!(response["command"], json!("get_state"));

    drop(stdin);
    let _ = child.wait();
}
