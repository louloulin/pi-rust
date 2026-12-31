//! Wire shapes of the remote protocol, asserted against JSON written the way the TypeScript
//! package (`packages/codemode/src/runtime/{protocol,remote}.ts`) produces and accepts it.

use futures::future::BoxFuture;
use pi_codemode::runtime::protocol::{HostToVm, VmStartData, VmToHost};
use pi_codemode::{
    serve_codemode_remote, RemoteExchange, RemoteMessage, RemoteReply, RemoteRequest, ServeOptions,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

fn start_data(memory: Option<usize>) -> VmStartData {
    VmStartData {
        code: "return 1".into(),
        tools: vec![],
        globals: vec![],
        memory_limit_bytes: memory,
        store: Default::default(),
        deterministic: None,
    }
}

#[test]
fn reply_serializes_like_typescript() {
    let result = HostToVm {
        id: 1,
        ok: true,
        payload: Some("5".into()),
        seq: None,
        now: None,
        properties: None,
    };
    assert_eq!(
        serde_json::to_value(RemoteReply::Result(result)).unwrap(),
        json!({"type": "result", "id": 1, "ok": true, "payload": "5"})
    );
    assert_eq!(
        serde_json::to_value(RemoteReply::Stop).unwrap(),
        json!({"type": "stop"})
    );
    assert_eq!(
        serde_json::to_value(RemoteReply::None).unwrap(),
        Value::Null
    );
}

#[test]
fn reply_reads_typescript_json() {
    let reply: RemoteReply = serde_json::from_value(json!({"type": "stop"})).unwrap();
    assert_eq!(reply, RemoteReply::Stop);
    let reply: RemoteReply = serde_json::from_value(Value::Null).unwrap();
    assert_eq!(reply, RemoteReply::None);
    let reply: RemoteReply = serde_json::from_value(
        json!({"type": "result", "id": 2, "ok": false, "payload": "boom", "seq": 3, "now": 1.5, "properties": "{\"code\":1}"}),
    )
    .unwrap();
    assert_eq!(
        reply,
        RemoteReply::Result(HostToVm {
            id: 2,
            ok: false,
            payload: Some("boom".into()),
            seq: Some(3),
            now: Some(1.5),
            properties: Some("{\"code\":1}".into()),
        })
    );
    // `payload: undefined` is omitted by JSON.stringify.
    let reply: RemoteReply =
        serde_json::from_value(json!({"type": "result", "id": 2, "ok": true})).unwrap();
    assert!(matches!(
        reply,
        RemoteReply::Result(HostToVm { payload: None, .. })
    ));
    // Old Rust forms and untyped results are rejected, like `isHostToWorkerMessage`.
    assert!(serde_json::from_value::<RemoteReply>(json!("stop")).is_err());
    assert!(serde_json::from_value::<RemoteReply>(json!({"id": 1, "ok": true})).is_err());
}

#[test]
fn optional_fields_are_omitted_not_null() {
    let request = RemoteRequest {
        data: start_data(None),
        interrupt_budget: None,
    };
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({"data": {"code": "return 1", "tools": [], "globals": [], "store": {}}})
    );
    let with = RemoteRequest {
        data: start_data(Some(1024)),
        interrupt_budget: Some(7),
    };
    let v = serde_json::to_value(&with).unwrap();
    assert_eq!(v["data"]["memoryLimitBytes"], json!(1024));
    assert_eq!(v["interruptBudget"], json!(7));
    // TS `undefined` memoryLimitBytes: key absent.
    let read: RemoteRequest = serde_json::from_value(
        json!({"data": {"code": "x", "tools": [{"name":"a","jsName":"a","description":"d"}], "globals": [{"name":"g","spread":true}], "store": {"k":"1"}, "deterministic": {"startedAt": 1000, "seed": 7}}}),
    )
    .unwrap();
    assert_eq!(read.data.memory_limit_bytes, None);
    assert_eq!(read.data.deterministic.unwrap().seed, 7);
}

#[test]
fn vm_messages_match_typescript() {
    let call = VmToHost::Call {
        id: 1,
        target: pi_codemode::CallTarget::Tool,
        name: "echo".into(),
        args: None,
    };
    assert_eq!(
        serde_json::to_value(&call).unwrap(),
        json!({"type": "call", "id": 1, "target": "tool", "name": "echo"})
    );
    let done_ok = VmToHost::Done {
        ok: true,
        value: None,
        writes: Some("[]".into()),
        error: None,
        during: None,
    };
    assert_eq!(
        serde_json::to_value(&done_ok).unwrap(),
        json!({"type": "done", "ok": true, "writes": "[]"})
    );
    let done_err = VmToHost::Done {
        ok: false,
        value: None,
        writes: None,
        error: Some("{\"message\":\"x\"}".into()),
        during: Some(pi_codemode::CodemodeDuring { seq: 0, issued: 1 }),
    };
    assert_eq!(
        serde_json::to_value(&done_err).unwrap(),
        json!({"type": "done", "ok": false, "error": "{\"message\":\"x\"}", "during": {"seq": 0, "issued": 1}})
    );
    // TS call with args, and a failure frame.
    let read: VmToHost = serde_json::from_value(
        json!({"type": "call", "id": 2, "target": "global", "name": "f", "args": "[1]"}),
    )
    .unwrap();
    assert!(matches!(read, VmToHost::Call { args: Some(_), .. }));
    let failure: RemoteMessage = serde_json::from_value(
        json!({"type": "failure", "error": {"kind": "sandbox", "message": "m"}}),
    )
    .unwrap();
    assert!(matches!(failure, RemoteMessage::Failure { .. }));
    assert_eq!(
        serde_json::to_value(RemoteMessage::failure(pi_codemode::CodemodeError::new(
            pi_codemode::CodemodeErrorKind::Sandbox,
            "m"
        )))
        .unwrap(),
        json!({"type": "failure", "error": {"kind": "sandbox", "message": "m"}})
    );
}

/// Drives `serve_codemode_remote` with nothing but JSON: the request and replies are written as
/// the TypeScript client would send them, and every exchange is captured as JSON.
#[tokio::test]
async fn serve_conversation_in_typescript_json() {
    let request: RemoteRequest = serde_json::from_value(json!({
        "data": {
            "code": "const r = await tools.echo({n: 5}); text('hi'); return r;",
            "tools": [{"name": "echo", "jsName": "echo", "description": "echo"}],
            "globals": [],
            "store": {}
        }
    }))
    .unwrap();
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let log = seen.clone();
    let exchange: RemoteExchange = Arc::new(move |messages| {
        let wire = serde_json::to_value(&messages).unwrap();
        log.lock().unwrap().push(wire.clone());
        Box::pin(async move {
            let last = wire.as_array().unwrap().last().unwrap().clone();
            let reply = if last["type"] == "call" {
                json!({"type": "result", "id": last["id"], "ok": true, "payload": "{\"echoed\":5}"})
            } else {
                Value::Null
            };
            // Cross the wire as TS would: through JSON text.
            let text = serde_json::to_string(&reply).unwrap();
            Ok(serde_json::from_str::<RemoteReply>(&text).unwrap())
        }) as BoxFuture<'static, Result<RemoteReply, String>>
    });
    serve_codemode_remote(request, exchange, ServeOptions::default()).await;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![
            json!([{"type": "call", "id": 1, "target": "tool", "name": "echo", "args": "{\"n\":5}"}]),
            json!([
                {"type": "output", "item": {"type": "text", "text": "hi"}},
                {"type": "done", "ok": true, "value": "{\"echoed\":5}", "writes": "[]"}
            ]),
        ]
    );
}

/// The same conversation over a byte pipe, one JSON object per line, as a stdio transport would carry it. The
/// "client" side is hand-written TypeScript-shaped JSON text, parsed and printed by nothing but `serde_json::Value`.
#[tokio::test]
async fn serve_over_a_line_pipe_with_hand_written_client_lines() {
    use tokio::io::{duplex, AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (server_end, client_end) = duplex(1 << 16);
    let (server_read, server_write) = tokio::io::split(server_end);
    let server = tokio::spawn(async move {
        let mut lines = BufReader::new(server_read).lines();
        let request: RemoteRequest =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let lines = Arc::new(tokio::sync::Mutex::new(lines));
        let writer = Arc::new(tokio::sync::Mutex::new(server_write));
        let exchange: RemoteExchange = Arc::new(move |messages| {
            let (lines, writer) = (lines.clone(), writer.clone());
            Box::pin(async move {
                let frame = serde_json::to_string(&messages).unwrap();
                writer
                    .lock()
                    .await
                    .write_all(format!("{frame}\n").as_bytes())
                    .await
                    .map_err(|e| e.to_string())?;
                if !messages
                    .iter()
                    .any(|m| matches!(m, RemoteMessage::Vm(VmToHost::Call { .. })))
                {
                    return Ok(RemoteReply::None);
                }
                let line = lines
                    .lock()
                    .await
                    .next_line()
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or("closed")?;
                serde_json::from_str::<RemoteReply>(&line).map_err(|e| e.to_string())
            }) as BoxFuture<'static, Result<RemoteReply, String>>
        });
        serve_codemode_remote(request, exchange, ServeOptions::default()).await;
    });

    let (client_read, mut client_write) = tokio::io::split(client_end);
    let mut client_lines = BufReader::new(client_read).lines();
    // What `JSON.stringify` of the TypeScript request produces: `memoryLimitBytes: undefined` is absent.
    client_write
        .write_all(
            b"{\"data\":{\"code\":\"const v = await tools.add({a: 2, b: 3}); return v * 2;\",\"tools\":[{\"name\":\"add\",\"jsName\":\"add\",\"description\":\"adds\"}],\"globals\":[],\"store\":{}}}\n",
        )
        .await
        .unwrap();
    let call: Value =
        serde_json::from_str(&client_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(
        call,
        json!([{"type": "call", "id": 1, "target": "tool", "name": "add", "args": "{\"a\":2,\"b\":3}"}])
    );
    client_write
        .write_all(b"{\"type\":\"result\",\"id\":1,\"ok\":true,\"payload\":\"5\"}\n")
        .await
        .unwrap();
    let done: Value =
        serde_json::from_str(&client_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(
        done,
        json!([{"type": "done", "ok": true, "value": "10", "writes": "[]"}])
    );
    server.await.unwrap();
}
