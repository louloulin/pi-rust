//! A launcher that posts canned messages, standing in for a VM that sends payloads the real prelude
//! never produces (port of the "broken bridge" tests that use `fixtures/raw-worker.ts`), plus
//! serde round trips of the wire protocol.

use futures::future::BoxFuture;
use pi_codemode::runtime::execution::{VmChannel, VmEvents, VmLauncher};
use pi_codemode::runtime::protocol::{HostToVm, VmStartData, VmToHost};
use pi_codemode::{CodemodeErrorKind, CodemodeSandbox, SandboxOptions};
use serde_json::json;
use std::sync::Arc;

struct Canned(Vec<VmToHost>);

struct NullChannel;

impl VmChannel for NullChannel {
    fn post(&self, _: HostToVm) {}
    fn stop(&self) -> BoxFuture<'static, ()> {
        Box::pin(std::future::ready(()))
    }
}

impl VmLauncher for Canned {
    fn launch(
        &self,
        _: VmStartData,
        events: VmEvents,
    ) -> BoxFuture<'static, Result<Box<dyn VmChannel>, String>> {
        let messages = self.0.clone();
        Box::pin(async move {
            for message in messages {
                events.message(message);
            }
            Ok(Box::new(NullChannel) as Box<dyn VmChannel>)
        })
    }
}

fn sandbox(messages: Vec<VmToHost>) -> CodemodeSandbox {
    CodemodeSandbox::with_launcher(SandboxOptions::default(), Arc::new(Canned(messages))).unwrap()
}

fn done_ok(value: Option<&str>, writes: &str) -> VmToHost {
    VmToHost::Done {
        ok: true,
        value: value.map(str::to_string),
        writes: Some(writes.to_string()),
        error: None,
        during: None,
    }
}

fn done_err(error: &str) -> VmToHost {
    VmToHost::Done {
        ok: false,
        value: None,
        writes: None,
        error: Some(error.to_string()),
        during: None,
    }
}

#[tokio::test]
async fn accepts_well_formed_messages() {
    let result = sandbox(vec![
        VmToHost::Output {
            item: pi_codemode::CodemodeOutputItem::Text {
                text: "x".into(),
                console: false,
            },
        },
        done_ok(Some("42"), "[]"),
    ])
    .execute("", Default::default())
    .await
    .unwrap();
    assert_eq!(result.value(), Some(&json!(42)));
    assert_eq!(result.output.len(), 1);
}

// #10444: a malformed payload from the VM must fail the run as a sandbox error instead of
// failing inside the host's handler and never settling.
#[tokio::test]
async fn reports_a_broken_bridge_as_a_sandbox_error() {
    let cases = [
        (done_ok(Some("1"), "null"), "store writes are not an array"),
        (
            done_ok(Some("1"), "[1]"),
            "store writes contain a malformed entry",
        ),
        (
            done_ok(Some("1"), r#"[["k", "{"]]"#),
            "store value for \"k\" is not valid JSON",
        ),
        (done_ok(Some("{"), "[]"), "return value is not valid JSON"),
        (done_err("5"), "script error is not an object"),
        (done_err("{}"), "script error is malformed"),
    ];
    for (message, reason) in cases {
        let result = sandbox(vec![message.clone()])
            .execute("", Default::default())
            .await
            .unwrap();
        let error = result
            .error()
            .unwrap_or_else(|| panic!("{message:?} should fail"));
        assert_eq!(error.kind, CodemodeErrorKind::Sandbox);
        assert!(
            error
                .message
                .contains(&format!("Sandbox bridge broken: {reason}")),
            "{}",
            error.message
        );
    }
}

#[tokio::test]
async fn reports_a_crash_and_a_duplicate_call_id() {
    let crash = sandbox(vec![VmToHost::Crash {
        message: "wasm trap".into(),
    }])
    .execute("", Default::default())
    .await
    .unwrap();
    let error = crash.error().unwrap();
    assert_eq!(error.kind, CodemodeErrorKind::Sandbox);
    assert_eq!(error.message, "wasm trap");

    let call = |id| VmToHost::Call {
        id,
        target: pi_codemode::CallTarget::Tool,
        name: "missing".into(),
        args: None,
    };
    let duplicate = sandbox(vec![call(1), call(1)])
        .execute("", Default::default())
        .await
        .unwrap();
    let error = duplicate.error().unwrap();
    assert_eq!(error.kind, CodemodeErrorKind::Sandbox);
    assert!(
        error.message.contains("duplicate call id 1"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn a_launcher_failure_is_a_sandbox_error() {
    struct Failing;
    impl VmLauncher for Failing {
        fn launch(
            &self,
            _: VmStartData,
            _: VmEvents,
        ) -> BoxFuture<'static, Result<Box<dyn VmChannel>, String>> {
            Box::pin(std::future::ready(Err(
                "Failed to load QuickJS: no engine".to_string()
            )))
        }
    }
    let sandbox =
        CodemodeSandbox::with_launcher(SandboxOptions::default(), Arc::new(Failing)).unwrap();
    let result = sandbox
        .execute("return 1", Default::default())
        .await
        .unwrap();
    let error = result.error().unwrap();
    assert_eq!(error.kind, CodemodeErrorKind::Sandbox);
    assert_eq!(error.message, "Failed to load QuickJS: no engine");
}

#[test]
fn protocol_messages_round_trip_through_json() {
    let messages = vec![
        VmToHost::Call {
            id: 3,
            target: pi_codemode::CallTarget::Global,
            name: "search".into(),
            args: Some("[1]".into()),
        },
        VmToHost::Output {
            item: pi_codemode::CodemodeOutputItem::Image {
                data: "AAAA".into(),
                mime_type: "image/png".into(),
            },
        },
        done_ok(None, "[]"),
        done_err("{\"message\":\"x\"}"),
        VmToHost::Crash {
            message: "x".into(),
        },
        VmToHost::Started {
            fingerprint: "f".into(),
        },
        VmToHost::Idle { seq: 1, issued: 2 },
    ];
    for message in messages {
        let value = serde_json::to_value(&message).unwrap();
        assert!(value.get("type").is_some(), "{value}");
        let back: VmToHost = serde_json::from_value(value).unwrap();
        assert_eq!(back, message);
    }
    let value = serde_json::to_value(VmToHost::Output {
        item: pi_codemode::CodemodeOutputItem::Text {
            text: "t".into(),
            console: true,
        },
    })
    .unwrap();
    assert_eq!(
        value,
        json!({"type": "output", "item": {"type": "text", "text": "t", "console": true}})
    );
}
