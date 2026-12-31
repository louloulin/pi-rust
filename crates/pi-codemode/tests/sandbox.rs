//! Port of `packages/codemode/test/sandbox.test.ts`: every behavior test runs against each place a
//! VM can run (own thread, calling thread, remote). The remote backend serves executions in
//! process and round-trips every message through JSON. The in-thread backends get a small interrupt
//! budget so runaway scripts end quickly.

mod common;

use common::*;
use pi_codemode::{
    AbortSignal, CodemodeCallStatus, CodemodeErrorKind, CodemodeOutputItem, CodemodeSandbox,
    CodemodeTool, Deadline, ExecuteOptions, SandboxOptions, MAX_OUTPUT_CHARS, MAX_OUTPUT_ITEMS,
};
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

// Base64 of the leading bytes of each format. image() only inspects the signature.
const PNG: &str = "iVBORw0KGgo=";
const JPEG: &str = "/9j/4A==";
const GIF: &str = "R0lGODlh";
const WEBP: &str = "UklGRgAAAABXRUJQ";

fn text_item(text: &str) -> CodemodeOutputItem {
    CodemodeOutputItem::Text {
        text: text.to_string(),
        console: false,
    }
}

fn console_item(text: &str) -> CodemodeOutputItem {
    CodemodeOutputItem::Text {
        text: text.to_string(),
        console: true,
    }
}

fn image_item(data: &str, mime: &str) -> CodemodeOutputItem {
    CodemodeOutputItem::Image {
        data: data.to_string(),
        mime_type: mime.to_string(),
    }
}

fn error_of(result: &pi_codemode::CodemodeResult) -> &pi_codemode::CodemodeError {
    result
        .error()
        .unwrap_or_else(|| panic!("expected a failure, got {result:?}"))
}

// ---------------------------------------------------------------- script execution

async fn returns_value_after_json_round_trip(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(&sandbox, "return { a: 1, b: [true, 'x'] }").await;
    assert_eq!(ok_value(&result), json!({"a": 1, "b": [true, "x"]}));
    assert!(result.output.is_empty());
    assert!(result.calls.is_empty());
    assert_eq!(
        ok_value(&run(&sandbox, "return 'plain'").await),
        json!("plain")
    );
    let empty = run(&sandbox, "").await;
    assert!(empty.is_ok());
    assert_eq!(empty.value(), None);
}

async fn supports_top_level_await(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(
        &sandbox,
        "const x = await Promise.resolve(41); return x + 1",
    )
    .await;
    assert_eq!(ok_value(&result), json!(42));
}

async fn collects_output_in_order(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let code = format!(
        r#"
        console.log("hello", 1, {{ a: 1 }});
        text({{ json: true }});
        text(undefined);
        text(7);
        image("data:image/png;base64,{PNG}");
        image({{ image_url: "data:image/jpeg;base64,{JPEG}" }});
        image({{ type: "image", data: "{GIF}", mimeType: "image/gif" }});
        image("data:image/png;base64,{WEBP}");
        image({{ type: "image", data: "{PNG}" }});
        console.error(new Error("bad"));
        return null;
    "#
    );
    let result = run(&sandbox, &code).await;
    assert!(result.is_ok(), "{result:?}");
    let (last, init) = result.output.split_last().expect("output");
    assert_eq!(
        init,
        [
            console_item(r#"hello 1 {"a":1}"#),
            text_item(r#"{"json":true}"#),
            text_item("undefined"),
            text_item("7"),
            image_item(PNG, "image/png"),
            image_item(JPEG, "image/jpeg"),
            image_item(GIF, "image/gif"),
            // The MIME type comes from the data, not from the declared type.
            image_item(WEBP, "image/webp"),
            image_item(PNG, "image/png"),
        ]
    );
    match last {
        CodemodeOutputItem::Text { text, console } => {
            assert!(text.starts_with("Error: bad"), "{text}");
            assert!(console);
        }
        other => panic!("unexpected {other:?}"),
    }
}

async fn rejects_invalid_text_and_image_arguments(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(
        &sandbox,
        r#"
        const errors = [];
        const circular = {};
        circular.self = circular;
        for (const run of [
            () => text(circular),
            () => image(""),
            () => image("https://example.com/a.png"),
            () => image("data:image/png,raw"),
            () => image({ type: "text", text: "x" }),
            () => image({ type: "image", data: "" }),
            () => image(42),
            () => image("data:image/png;base64,AAAA!"),
            () => image("data:image/png;base64,AAAAA"),
            () => image("data:image/png;base64,AA=A"),
            () => image("data:image/png;base64,"),
            () => image("data:image/png;base64,AAAA\n[Output truncated]"),
            () => image({ type: "image", data: "AAAA!", mimeType: "image/png" }),
            () => image("data:image/png;base64,AAAA"),
            () => image("data:image/png;base64,QUJD"),
            () => image("data:image/jpeg;base64,/9j/9w=="),
        ]) {
            try { run(); errors.push("no error"); } catch (error) { errors.push(error.name + ": " + error.message); }
        }
        return errors;
    "#,
    )
    .await;
    assert!(result.output.is_empty());
    let errors: Vec<String> = serde_json::from_value(ok_value(&result)).expect("strings");
    assert!(errors[0].starts_with("TypeError: "), "{}", errors[0]);
    assert!(errors[0].contains("circular"), "{}", errors[0]);
    let expects = r#"TypeError: image expects a non-empty image URL string, an object with image_url, or an image block { type: "image", data, mimeType }"#;
    let invalid_base64 =
        "TypeError: invalid image output. The image data is not valid base64 (truncated or corrupted?)";
    let mut expected = vec![
        expects,
        "TypeError: remote image URLs are not supported in tool outputs. Pass a base64 data URI instead",
        "TypeError: invalid image output. Pass a base64 data URI instead",
        r#"TypeError: image only accepts image blocks, got "text""#,
        "TypeError: image expected image block data",
        expects,
    ];
    expected.extend([invalid_base64; 6]);
    expected.extend(
        ["TypeError: invalid image output. The image data is not a PNG, JPEG, GIF, or WebP image";
            3],
    );
    assert_eq!(errors[1..], expected[..]);
}

// https://github.com/earendil-works/pi/issues/10215
async fn accepts_wrapped_and_large_base64_image_data(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let large = format!("iVBORw0KGgoA{}", "QUJD".repeat(256 * 1024));
    let code = format!(
        r#"
        image("data:image/png;base64,iVBORw0K\r\nGgo=\n");
        image("data:image/png;base64,{large}");
    "#
    );
    let result = run(&sandbox, &code).await;
    assert!(result.is_ok(), "{:?}", result.error());
    assert_eq!(
        result.output,
        vec![
            image_item(PNG, "image/png"),
            image_item(&large, "image/png")
        ]
    );
}

async fn exit_ends_the_script_successfully(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![echo()]);
    let result = run(
        &sandbox,
        r#"
        text("before");
        store("k", 1);
        await tools.echo(1);
        try { exit(); } catch {}
        text("after");
        return "unreachable";
    "#,
    )
    .await;
    assert!(result.is_ok(), "{:?}", result.error());
    assert_eq!(result.value(), None);
    assert_eq!(result.output, vec![text_item("before")]);
    let writes = result.store_writes().expect("writes");
    assert_eq!(writes.set.get("k"), Some(&json!(1)));
    assert!(writes.delete.is_empty());
}

async fn keeps_output_produced_before_a_failure(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(&sandbox, "text(\"partial\");\nthrow new Error(\"boom\")").await;
    assert!(!result.is_ok());
    assert_eq!(result.output, vec![text_item("partial")]);
}

async fn reports_syntax_errors_with_line_number(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(&sandbox, "const a = 1;\nconst b = ;\nreturn a").await;
    let error = error_of(&result);
    assert_eq!(error.kind, CodemodeErrorKind::Script);
    assert_eq!(error.name.as_deref(), Some("SyntaxError"));
    assert!(
        error
            .stack
            .as_deref()
            .unwrap_or("")
            .contains("codemode.js:2"),
        "{error:?}"
    );
}

async fn reports_thrown_errors_with_line_number(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(&sandbox, "const a = 1;\nthrow new TypeError('boom ' + a)").await;
    let error = error_of(&result);
    assert_eq!(error.kind, CodemodeErrorKind::Script);
    assert_eq!(error.name.as_deref(), Some("TypeError"));
    assert_eq!(error.message, "boom 1");
    assert!(
        error
            .stack
            .as_deref()
            .unwrap_or("")
            .contains("codemode.js:2"),
        "{error:?}"
    );
}

async fn formats_stacks_like_v8_without_prelude_frames(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(
        &sandbox,
        "console.log(new Error('inner'));\nthrow new RangeError('outer')",
    )
    .await;
    let stack = error_of(&result).stack.clone().expect("stack");
    assert!(stack.starts_with("RangeError: outer\n    at "), "{stack}");
    assert!(stack.contains("codemode.js:2"), "{stack}");
    assert!(!stack.contains("codemode-prelude.js"));
    match &result.output[0] {
        CodemodeOutputItem::Text { text, .. } => {
            assert!(text.starts_with("Error: inner\n    at "), "{text}");
            assert!(text.contains("codemode.js:1"), "{text}");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(!serde_json::to_string(&result.output)
        .unwrap()
        .contains("codemode-prelude.js"));
}

async fn reports_non_error_throws(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(&sandbox, "throw { code: 7 }").await;
    let error = error_of(&result);
    assert_eq!(error.kind, CodemodeErrorKind::Script);
    assert_eq!(error.message, r#"{"code":7}"#);
}

async fn reports_non_serializable_return_value(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(&sandbox, "return 10n").await;
    let error = error_of(&result);
    assert_eq!(error.kind, CodemodeErrorKind::Script);
    assert_eq!(error.name.as_deref(), Some("TypeError"));
}

backend_tests!(
    returns_value_after_json_round_trip,
    supports_top_level_await,
    collects_output_in_order,
    rejects_invalid_text_and_image_arguments,
    accepts_wrapped_and_large_base64_image_data,
    exit_ends_the_script_successfully,
    keeps_output_produced_before_a_failure,
    reports_syntax_errors_with_line_number,
    reports_thrown_errors_with_line_number,
    formats_stacks_like_v8_without_prelude_frames,
    reports_non_error_throws,
    reports_non_serializable_return_value,
);

// ---------------------------------------------------------------- tools

async fn exposes_tools_and_records_calls(backend: Backend) {
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let recorder = seen.clone();
    let sandbox = create_sandbox(
        backend,
        vec![CodemodeTool::sync("add", move |args| {
            let args = args.expect("args");
            recorder.lock().unwrap().push(args.clone());
            Ok(Some(
                json!({"sum": args["a"].as_i64().unwrap() + args["b"].as_i64().unwrap()}),
            ))
        })],
    );
    let result = run(
        &sandbox,
        r#"
        const first = await tools.add({ a: 1, b: 2 });
        const second = await tools.add({ a: first.sum, b: 10 });
        return second.sum;
    "#,
    )
    .await;
    assert_eq!(ok_value(&result), json!(13));
    assert_eq!(
        *seen.lock().unwrap(),
        vec![json!({"a": 1, "b": 2}), json!({"a": 3, "b": 10})]
    );
    let calls: Vec<_> = result
        .calls
        .iter()
        .map(|c| (c.name.as_str(), c.status))
        .collect();
    assert_eq!(
        calls,
        vec![
            ("add", CodemodeCallStatus::Ok),
            ("add", CodemodeCallStatus::Ok)
        ]
    );
    assert!(result.calls.iter().all(|call| call.duration_ms >= 0.0));
}

async fn runs_concurrent_calls_and_lists_tool_names(backend: Backend) {
    let delay = CodemodeTool::new("delay", |args, _| async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        Ok(args)
    });
    let sandbox = create_sandbox(backend, vec![echo(), delay]);
    let result = run(
        &sandbox,
        r#"
        const [a, b, c] = await Promise.all([tools.delay(1), tools.delay(2), tools.echo(3)]);
        return { values: [a, b, c], names: Object.keys(tools) };
    "#,
    )
    .await;
    assert_eq!(
        ok_value(&result),
        json!({"values": [1, 2, 3], "names": ["echo", "delay"]})
    );
}

async fn exposes_normalized_identifiers_and_all_tools(backend: Backend) {
    let sandbox = create_sandbox(
        backend,
        vec![
            CodemodeTool::sync("my-tool", |_| Ok(Some(json!("dash")))).with_description("Dashes"),
            CodemodeTool::sync("my_tool", |_| Ok(Some(json!("underscore"))))
                .with_description("Shadowed"),
            CodemodeTool::sync("mcp__docs__search", |_| Ok(Some(json!("mcp")))),
        ],
    );
    let result = run(
        &sandbox,
        r#"
        try { ALL_TOOLS.push({}); } catch {}
        return {
            all: ALL_TOOLS,
            calls: [await tools.my_tool(), await tools["my-tool"](), await tools.mcp__docs__search()],
        };
    "#,
    )
    .await;
    assert_eq!(
        ok_value(&result),
        json!({
            "all": [
                {"name": "my_tool", "description": "Dashes"},
                {"name": "mcp__docs__search", "description": ""},
            ],
            "calls": ["dash", "dash", "mcp"],
        })
    );
}

async fn passes_undefined_arguments_and_results_through(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![CodemodeTool::sync("noop", Ok)]);
    let result = run(
        &sandbox,
        "return [await tools.noop(), await tools.noop(null)]",
    )
    .await;
    assert_eq!(ok_value(&result), json!([null, null]));
}

async fn turns_tool_errors_into_catchable_errors(backend: Backend) {
    let sandbox = create_sandbox(
        backend,
        vec![CodemodeTool::sync("fail", |_| {
            Err("tool exploded".to_string())
        })],
    );
    let result = run(
        &sandbox,
        r#"
        try {
            await tools.fail();
            return "no error";
        } catch (error) {
            return { isError: error instanceof Error, message: error.message };
        }
    "#,
    )
    .await;
    assert_eq!(
        ok_value(&result),
        json!({"isError": true, "message": "tool exploded"})
    );
    assert_eq!(result.calls[0].name, "fail");
    assert_eq!(result.calls[0].status, CodemodeCallStatus::Error);
}

async fn turns_tool_panics_into_errors(backend: Backend) {
    let sandbox = create_sandbox(
        backend,
        vec![CodemodeTool::new(
            "boom",
            |_, _| async move { panic!("kaboom") },
        )],
    );
    let result = run(
        &sandbox,
        "try { await tools.boom(); } catch (error) { return error.message; }",
    )
    .await;
    let message = ok_value(&result);
    assert!(
        message.as_str().unwrap().starts_with("Tool failed:"),
        "{message}"
    );
    assert_eq!(result.calls[0].status, CodemodeCallStatus::Error);
}

async fn rejects_calls_to_unknown_tools(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(&sandbox, "return await tools.missing()").await;
    let error = error_of(&result);
    assert_eq!(error.kind, CodemodeErrorKind::Script);
    assert_eq!(error.name.as_deref(), Some("TypeError"));
}

async fn aborts_unawaited_calls_when_the_script_returns(backend: Backend) {
    let aborted = Arc::new(AtomicBool::new(false));
    let flag = aborted.clone();
    let sandbox = create_sandbox(
        backend,
        vec![CodemodeTool::new("slow", move |_, context| {
            let flag = flag.clone();
            async move {
                context.signal.cancelled().await;
                flag.store(true, Ordering::SeqCst);
                Err("aborted".to_string())
            }
        })],
    );
    let result = run(&sandbox, "tools.slow(); return 'early'").await;
    assert_eq!(ok_value(&result), json!("early"));
    assert_eq!(result.calls[0].name, "slow");
    assert_eq!(result.calls[0].status, CodemodeCallStatus::Cancelled);
    // The tool observes the cancellation shortly after the result is decided.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !aborted.load(Ordering::SeqCst) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(aborted.load(Ordering::SeqCst));
}

async fn names_close_matches_for_missing_tools(backend: Backend) {
    let sandbox = create_sandbox(
        backend,
        vec![
            echo(),
            CodemodeTool::sync("web-search", |_| Ok(Some(json!("")))),
        ],
    );
    async fn attempt(sandbox: &CodemodeSandbox, expression: &str) -> Value {
        let result = run(sandbox, &format!("return {expression};")).await;
        match &result.outcome {
            Ok(ok) => ok.value.clone().unwrap_or(Value::Null),
            Err(error) => json!(error.message),
        }
    }
    assert_eq!(
        attempt(&sandbox, "tools.Echo").await,
        json!("tools.Echo does not exist. Did you mean tools.echo? ALL_TOOLS lists every tool; searchTools(query) finds tools by topic. Check for a member with \"Echo\" in tools.")
    );
    assert!(attempt(&sandbox, "tools.websearch")
        .await
        .as_str()
        .unwrap()
        .contains("Did you mean tools.web_search?"));
    assert!(attempt(&sandbox, "tools.nothing")
        .await
        .as_str()
        .unwrap()
        .contains("Available: echo, web_search."));
    assert_eq!(
        attempt(
            &sandbox,
            "['echo' in tools, 'nothing' in tools, String(tools.toString), JSON.stringify(tools)]"
        )
        .await,
        json!([true, false, "undefined", "{}"])
    );
}

async fn supports_register_and_unregister_between_executions(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    sandbox.register_tool(echo()).unwrap();
    let duplicate = sandbox.register_tool(echo()).unwrap_err();
    assert!(duplicate.to_string().contains("already registered"));
    let names: Vec<String> = sandbox.tools().into_iter().map(|t| t.name).collect();
    assert_eq!(names, vec!["echo"]);
    assert_eq!(
        ok_value(&run(&sandbox, "return await tools.echo('a')").await),
        json!("a")
    );
    assert!(sandbox.unregister_tool("echo"));
    assert_eq!(
        ok_value(&run(&sandbox, "return 'echo' in tools").await),
        json!(false)
    );
}

backend_tests!(
    exposes_tools_and_records_calls,
    runs_concurrent_calls_and_lists_tool_names,
    exposes_normalized_identifiers_and_all_tools,
    passes_undefined_arguments_and_results_through,
    turns_tool_errors_into_catchable_errors,
    turns_tool_panics_into_errors,
    rejects_calls_to_unknown_tools,
    aborts_unawaited_calls_when_the_script_returns,
    names_close_matches_for_missing_tools,
    supports_register_and_unregister_between_executions,
);

// ---------------------------------------------------------------- store and load

fn store_of(entries: Value) -> Map<String, Value> {
    entries.as_object().cloned().unwrap_or_default()
}

async fn store_reads_the_snapshot_and_reports_writes(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = sandbox
        .execute(
            r#"
            const seen = load("counter");
            store("counter", seen + 1);
            store("list", [1, { a: null }]);
            store("old", undefined);
            return [seen, load("counter"), load("missing"), load("old")];
        "#,
            ExecuteOptions {
                store: store_of(json!({"counter": 41, "old": "x"})),
                ..ExecuteOptions::default()
            },
        )
        .await
        .unwrap();
    // undefined array elements become null in the JSON round trip of the return value.
    assert_eq!(ok_value(&result), json!([41, 42, null, null]));
    let writes = result.store_writes().unwrap();
    assert_eq!(writes.set.get("counter"), Some(&json!(42)));
    assert_eq!(writes.set.get("list"), Some(&json!([1, {"a": null}])));
    assert_eq!(writes.delete, vec!["old"]);
}

async fn store_returns_copies(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = sandbox
        .execute(
            r#"const value = load("obj"); value.a = 2; const kept = { b: 1 }; store("kept", kept); kept.b = 2;
            return [load("obj").a, load("kept").b];"#,
            ExecuteOptions {
                store: store_of(json!({"obj": {"a": 1}})),
                ..ExecuteOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(ok_value(&result), json!([1, 1]));
    assert_eq!(
        result.store_writes().unwrap().set.get("kept"),
        Some(&json!({"b": 1}))
    );
}

async fn store_rejects_invalid_keys_values_and_oversized_writes(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(
        &sandbox,
        r#"
        const attempt = (fn) => { try { fn(); return "ok"; } catch (error) { return error.name; } };
        return [
            attempt(() => store(1, "x")),
            attempt(() => load({})),
            attempt(() => store("fn", () => 1)),
            attempt(() => store("big", "x".repeat(300 * 1024))),
            attempt(() => { for (let i = 0; i < 8; i++) store("k" + i, "x".repeat(200 * 1024)); }),
        ];
    "#,
    )
    .await;
    assert_eq!(
        ok_value(&result),
        json!([
            "TypeError",
            "TypeError",
            "TypeError",
            "RangeError",
            "RangeError"
        ])
    );
}

async fn store_explains_oversized_writes(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(&sandbox, r#"store("img", "x".repeat(300 * 1024));"#).await;
    let error = error_of(&result);
    assert!(
        error
            .message
            .contains(r#"store("img") value has 307202 characters of JSON"#),
        "{}",
        error.message
    );
    assert!(error.message.contains("Show images with image()"));
}

fn noop_global(name: &str) -> CodemodeTool {
    CodemodeTool::sync(name, |_| Ok(None))
}

fn expect_invalid(backend: Backend, globals: Vec<CodemodeTool>, needle: &str) {
    // Construction only; no runtime is needed because nothing starts.
    let options = SandboxOptions {
        globals,
        ..SandboxOptions::default()
    };
    let error = match backend {
        Backend::Inline => CodemodeSandbox::inline(options, Default::default()).err(),
        _ => CodemodeSandbox::host(options, Default::default()).err(),
    }
    .unwrap_or_else(|| panic!("expected an error containing {needle:?}"));
    assert!(
        error.to_string().contains(needle),
        "{error} should contain {needle}"
    );
}

async fn store_and_load_names_are_reserved(backend: Backend) {
    expect_invalid(backend, vec![noop_global("store")], "Invalid global");
    expect_invalid(backend, vec![noop_global("load")], "Invalid global");
}

backend_tests!(
    store_reads_the_snapshot_and_reports_writes,
    store_returns_copies,
    store_rejects_invalid_keys_values_and_oversized_writes,
    store_explains_oversized_writes,
    store_and_load_names_are_reserved,
);

// ---------------------------------------------------------------- globals

async fn exposes_globals_as_top_level_functions(backend: Backend) {
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let recorder = seen.clone();
    let sandbox = new_sandbox(
        backend,
        SandboxOptions {
            tools: vec![echo()],
            globals: vec![CodemodeTool::sync("attach", move |args| {
                recorder.lock().unwrap().push(args.unwrap_or(Value::Null));
                Ok(None)
            })],
            timeout: Some(Duration::from_secs(10)),
            ..SandboxOptions::default()
        },
    );
    let result = run(
        &sandbox,
        r#"
        await attach({ ref: 1 });
        attach("not awaited");
        return [typeof attach, typeof globalThis.attach, await tools.echo(2)];
    "#,
    )
    .await;
    assert_eq!(ok_value(&result), json!(["function", "function", 2]));
    let names: Vec<_> = result.calls.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["echo"]);
    // Messages are handled in order, so an unawaited global still runs before the script settles.
    assert_eq!(
        *seen.lock().unwrap(),
        vec![json!({"ref": 1}), json!("not awaited")]
    );
}

async fn groups_namespaced_globals_and_spreads_arguments(backend: Backend) {
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let recorder = seen.clone();
    let sandbox = new_sandbox(
        backend,
        SandboxOptions {
            globals: vec![
                CodemodeTool::sync("models.list", move |args| {
                    recorder.lock().unwrap().push(args.unwrap_or(Value::Null));
                    Ok(None)
                })
                .with_spread(true),
                CodemodeTool::sync("models.first", Ok),
            ],
            timeout: Some(Duration::from_secs(10)),
            ..SandboxOptions::default()
        },
    );
    let result = run(
        &sandbox,
        r#"
        await models.list("classifier", undefined, 3);
        await models.list();
        try { models.extra = 1; } catch {}
        return [Object.keys(models), await models.first("a", "ignored"), "extra" in models];
    "#,
    )
    .await;
    assert_eq!(ok_value(&result), json!([["list", "first"], "a", false]));
    // undefined array elements become null in the JSON round trip.
    assert_eq!(
        *seen.lock().unwrap(),
        vec![json!(["classifier", null, 3]), json!([])]
    );
}

async fn names_the_members_of_a_namespace(backend: Backend) {
    let sandbox = new_sandbox(
        backend,
        SandboxOptions {
            globals: vec![
                noop_global("models.classify"),
                noop_global("models.generateImages"),
            ],
            timeout: Some(Duration::from_secs(10)),
            ..SandboxOptions::default()
        },
    );
    let result = run(&sandbox, "await models.generateImage();").await;
    assert_eq!(
        error_of(&result).message,
        "models.generateImage does not exist. Did you mean models.generateImages? Check for a member with \"generateImage\" in models."
    );
}

async fn rejects_invalid_and_reserved_global_names(backend: Backend) {
    for name in ["a.b.c", "a.", ".a", "tools.x", "store.x", "a.not-valid"] {
        expect_invalid(backend, vec![noop_global(name)], "Invalid global");
    }
    expect_invalid(
        backend,
        vec![noop_global("models"), noop_global("models.list")],
        "conflicts with the namespace",
    );
    expect_invalid(backend, vec![noop_global("not-valid")], "Invalid global");
    expect_invalid(backend, vec![noop_global("tools")], "Invalid global");
    expect_invalid(backend, vec![noop_global("console")], "Invalid global");
    expect_invalid(
        backend,
        vec![noop_global("a"), noop_global("a")],
        "already registered",
    );
}

backend_tests!(
    exposes_globals_as_top_level_functions,
    groups_namespaced_globals_and_spreads_arguments,
    names_the_members_of_a_namespace,
    rejects_invalid_and_reserved_global_names,
);

// ---------------------------------------------------------------- limits and lifetime

async fn terminates_a_synchronous_infinite_loop_on_timeout(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let started = Instant::now();
    let result = sandbox
        .execute(
            "while (true) {}",
            ExecuteOptions {
                timeout: Deadline::After(Duration::from_millis(200)),
                ..ExecuteOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(error_of(&result).kind, CodemodeErrorKind::Timeout);
    assert!(started.elapsed() < Duration::from_secs(5));
}

async fn runs_without_a_deadline_when_timeout_is_infinite(backend: Backend) {
    let sandbox = create_sandbox(
        backend,
        vec![CodemodeTool::new("wait", |_, _| async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok(Some(json!("late")))
        })],
    );
    let result = sandbox
        .execute(
            "return await tools.wait()",
            ExecuteOptions {
                timeout: Deadline::Infinite,
                ..ExecuteOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(ok_value(&result), json!("late"));
}

async fn fails_a_script_that_waits_on_a_promise_nothing_can_settle(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![echo()]);
    let infinite = || ExecuteOptions {
        timeout: Deadline::Infinite,
        ..ExecuteOptions::default()
    };
    let result = sandbox
        .execute(
            "await tools.echo(1); await new Promise(() => {}); return 'never'",
            infinite(),
        )
        .await
        .unwrap();
    let error = error_of(&result);
    assert_eq!(error.kind, CodemodeErrorKind::Script);
    assert!(
        error.message.contains("can never settle"),
        "{}",
        error.message
    );
    // Returning while a call is still pending is not a stall.
    let returned = sandbox
        .execute("tools.echo(2); return 'early'", infinite())
        .await
        .unwrap();
    assert_eq!(ok_value(&returned), json!("early"));
}

async fn terminates_a_microtask_spinning_loop_on_timeout(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = sandbox
        .execute(
            "while (true) await null",
            ExecuteOptions {
                timeout: Deadline::After(Duration::from_millis(200)),
                ..ExecuteOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(error_of(&result).kind, CodemodeErrorKind::Timeout);
}

async fn aborts_via_signal_and_cancels_in_flight_calls(backend: Backend) {
    // Signals each call, so the test waits for the VM instead of a fixed delay.
    let called = Arc::new(Notify::new());
    let tool_signal: Arc<Mutex<Option<tokio_util::sync::CancellationToken>>> = Arc::default();
    let (called_tool, signal_slot) = (called.clone(), tool_signal.clone());
    let sandbox = create_sandbox(
        backend,
        vec![CodemodeTool::new("hang", move |_, context| {
            *signal_slot.lock().unwrap() = Some(context.signal.clone());
            called_tool.notify_one();
            std::future::pending()
        })],
    );
    let sandbox = Arc::new(sandbox);

    let closing = {
        let sandbox = sandbox.clone();
        tokio::spawn(async move {
            sandbox
                .execute("await tools.hang(); return 'never'", Default::default())
                .await
        })
    };
    called.notified().await;
    let controller = AbortSignal::new();
    controller.abort_with_reason("user cancelled");
    assert!(!tool_signal.lock().unwrap().as_ref().unwrap().is_cancelled());
    let result = sandbox
        .execute(
            "await tools.hang()",
            ExecuteOptions {
                signal: Some(controller),
                ..ExecuteOptions::default()
            },
        )
        .await
        .unwrap();
    let error = error_of(&result);
    assert_eq!(error.kind, CodemodeErrorKind::Aborted);
    assert_eq!(error.message, "user cancelled");

    let second = AbortSignal::new();
    let pending = {
        let sandbox = sandbox.clone();
        let second = second.clone();
        tokio::spawn(async move {
            sandbox
                .execute(
                    "await tools.hang(); return 'never'",
                    ExecuteOptions {
                        signal: Some(second),
                        ..ExecuteOptions::default()
                    },
                )
                .await
        })
    };
    called.notified().await;
    second.abort();
    let aborted = pending.await.unwrap().unwrap();
    assert_eq!(error_of(&aborted).kind, CodemodeErrorKind::Aborted);
    assert_eq!(aborted.calls[0].name, "hang");
    assert_eq!(aborted.calls[0].status, CodemodeCallStatus::Cancelled);
    assert!(tool_signal.lock().unwrap().as_ref().unwrap().is_cancelled());

    sandbox.close().await;
    let closed = closing.await.unwrap().unwrap();
    let error = error_of(&closed);
    assert_eq!(error.kind, CodemodeErrorKind::Aborted);
    assert_eq!(error.message, "Sandbox closed");
}

// #10283: the host keeps all output, so a script that prints in a loop must not grow it without bound.
async fn fails_a_script_whose_output_passes_the_limits(backend: Backend) {
    // Validating 16 MB of image data in the prelude uses many interrupt polls.
    let sandbox = new_sandbox_with_budget(
        backend,
        SandboxOptions {
            timeout: Some(Duration::from_secs(60)),
            ..SandboxOptions::default()
        },
        500_000,
    );
    for print in [
        "text(s)",
        "console.log(s)",
        r#"image("data:image/png;base64," + p)"#,
    ] {
        let code = format!(
            r#"
            const s = "x".repeat(1 << 20);
            const p = "iVBORw0KGgoA" + "A".repeat(1 << 20);
            for (;;) {{ try {{ {print}; }} catch {{}} }}
        "#
        );
        let result = run(&sandbox, &code).await;
        let error = error_of(&result);
        assert_eq!(error.kind, CodemodeErrorKind::Script, "{print}");
        assert_eq!(error.name.as_deref(), Some("RangeError"), "{print}");
        assert!(
            error.message.contains("script output exceeded"),
            "{}",
            error.message
        );
        let chars: usize = result
            .output
            .iter()
            .map(|item| match item {
                CodemodeOutputItem::Text { text, .. } => text.len(),
                CodemodeOutputItem::Image { data, .. } => data.len(),
            })
            .sum();
        assert!(chars <= MAX_OUTPUT_CHARS, "{chars}");
        assert!(chars > MAX_OUTPUT_CHARS - (2 << 20), "{chars}");
    }

    let empty = run(&sandbox, r#"for (;;) text("");"#).await;
    assert_eq!(error_of(&empty).name.as_deref(), Some("RangeError"));
    assert_eq!(empty.output.len(), MAX_OUTPUT_ITEMS);
}

async fn rejects_execute_after_close(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    sandbox.close().await;
    let error = sandbox
        .execute("return 1", Default::default())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("closed"));
}

async fn runs_executions_in_parallel_without_sharing_state(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let (a, b, c) = tokio::join!(
        sandbox.execute(
            "globalThis.shared = 'a'; await null; return globalThis.shared",
            Default::default()
        ),
        sandbox.execute(
            "globalThis.shared = 'b'; await null; return globalThis.shared",
            Default::default()
        ),
        sandbox.execute("return typeof globalThis.shared", Default::default()),
    );
    let values: Vec<Value> = [a, b, c]
        .iter()
        .map(|r| ok_value(r.as_ref().unwrap()))
        .collect();
    assert_eq!(values, vec![json!("a"), json!("b"), json!("undefined")]);
}

async fn turns_deep_recursion_into_a_catchable_range_error(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(
        &sandbox,
        r#"
        let depth = 0;
        function dive() { depth++; dive(); }
        try { dive(); } catch (error) { return [error.name, depth > 500]; }
    "#,
    )
    .await;
    assert_eq!(ok_value(&result), json!(["RangeError", true]));
}

async fn memory_limit_fails_inside_the_script(backend: Backend) {
    let sandbox = new_sandbox(
        backend,
        SandboxOptions {
            memory_limit_bytes: Some(16 * 1024 * 1024),
            timeout: Some(Duration::from_secs(20)),
            ..SandboxOptions::default()
        },
    );
    let result = run(
        &sandbox,
        "const parts = []; for (;;) parts.push('x'.repeat(1 << 20) + parts.length);",
    )
    .await;
    let error = error_of(&result);
    assert_eq!(error.kind, CodemodeErrorKind::Script);
    assert!(error.message.contains("out of memory"), "{error:?}");
}

backend_tests!(
    terminates_a_synchronous_infinite_loop_on_timeout,
    runs_without_a_deadline_when_timeout_is_infinite,
    fails_a_script_that_waits_on_a_promise_nothing_can_settle,
    terminates_a_microtask_spinning_loop_on_timeout,
    aborts_via_signal_and_cancels_in_flight_calls,
    fails_a_script_whose_output_passes_the_limits,
    rejects_execute_after_close,
    runs_executions_in_parallel_without_sharing_state,
    turns_deep_recursion_into_a_catchable_range_error,
    memory_limit_fails_inside_the_script,
);

// ---------------------------------------------------------------- escape hatches

async fn has_no_host_globals(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(
        &sandbox,
        r#"
        return [
            typeof process, typeof require, typeof module, typeof setTimeout, typeof fetch,
            typeof WebAssembly, typeof std, typeof os, typeof globalThis.constructor,
        ]
    "#,
    )
    .await;
    assert_eq!(
        ok_value(&result),
        json!([
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "function"
        ])
    );
}

async fn keeps_eval_and_function_inside_the_vm(backend: Backend) {
    // Code generation is allowed: it can only produce more code in the same VM.
    let sandbox = create_sandbox(backend, vec![echo()]);
    let result = run(
        &sandbox,
        r#"
        return [
            eval("typeof process"),
            new Function("return typeof process")(),
            tools.echo.constructor("return typeof require")(),
            (async () => {}).constructor("return typeof setTimeout")() instanceof Promise,
        ];
    "#,
    )
    .await;
    assert_eq!(
        ok_value(&result),
        json!(["undefined", "undefined", "undefined", true])
    );
}

async fn rejects_dynamic_import(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(
        &sandbox,
        r#"try { await import("node:fs"); return "imported"; } catch (error) { return error.constructor.name; }"#,
    )
    .await;
    assert_ne!(ok_value(&result), json!("imported"));
}

// #10444: the prelude shares the built-ins with the script, so patching them could corrupt what
// the prelude sends to the host.
async fn ignores_patches_to_built_ins(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![echo()]);
    let result = run(
        &sandbox,
        r#"
        Array.prototype.toJSON = () => null;
        Object.prototype.toJSON = () => 5;
        Promise.prototype.then = () => {};
        Map.prototype.get = () => undefined;
        globalThis.JSON = { stringify: () => "x", parse: () => "x" };
        store("k", [1]);
        return [await tools.echo([2]), JSON.stringify({ a: 1 })];
    "#,
    )
    .await;
    assert_eq!(ok_value(&result), json!([[2], "{\"a\":1}"]));
    assert_eq!(
        result.store_writes().unwrap().set.get("k"),
        Some(&json!([1]))
    );
}

async fn freezes_intrinsics_reachable_only_from_instances(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(
        &sandbox,
        r#"
        return [
            Object.getPrototypeOf(function* () {}).prototype,
            Object.getPrototypeOf(async function () {}),
            Object.getPrototypeOf(Int8Array).prototype,
            Object.getPrototypeOf([][Symbol.iterator]()),
            Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())),
            Object.getPrototypeOf(new Map()[Symbol.iterator]()),
            Object.getPrototypeOf(/a/[Symbol.matchAll]("")),
        ].every((object) => Object.isFrozen(object));
    "#,
    )
    .await;
    assert_eq!(ok_value(&result), json!(true));
}

async fn lets_instances_override_properties_of_frozen_prototypes(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(
        &sandbox,
        r#"
        const object = {};
        object.toString = () => "custom";
        function Legacy() {}
        Legacy.prototype = Object.create(Error.prototype);
        Legacy.prototype.constructor = Legacy;
        const bare = new Error();
        bare.message = "set later";
        class MyError extends Error {
            constructor(message) {
                super(message);
                this.name = "MyError";
            }
        }
        let patched = "silent";
        try { Error.prototype.name = "Patched"; } catch (error) { patched = error.constructor.name; }
        return [String(object), new Legacy().constructor === Legacy, bare.message, new MyError("x").name, Error.prototype.name, patched];
    "#,
    )
    .await;
    assert_eq!(
        ok_value(&result),
        json!(["custom", true, "set later", "MyError", "Error", "TypeError"])
    );
}

async fn reports_errors_whose_message_is_not_a_string(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(
        &sandbox,
        "const error = new Error('x'); error.message = 42; throw error;",
    )
    .await;
    let error = error_of(&result);
    assert_eq!(error.kind, CodemodeErrorKind::Script);
    assert_eq!(error.name.as_deref(), Some("Error"));
    assert_eq!(error.message, "42");
}

async fn keeps_tools_and_console_frozen(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![echo()]);
    let result = run(
        &sandbox,
        r#"
        try { tools.echo = () => 'nope'; } catch {}
        try { tools.extra = () => 'nope'; } catch {}
        try { globalThis.tools = null; } catch {}
        return ["extra" in tools, await tools.echo('still')];
    "#,
    )
    .await;
    assert_eq!(ok_value(&result), json!([false, "still"]));
}

// Not in the TypeScript suite: strings with lone surrogates cross the bridge as U+FFFD.
async fn lone_surrogates_do_not_break_the_bridge(backend: Backend) {
    let sandbox = create_sandbox(backend, vec![]);
    let result = run(
        &sandbox,
        r#"text("a\ud800b"); console.log("\udc00"); return "ok""#,
    )
    .await;
    assert_eq!(ok_value(&result), json!("ok"));
    assert_eq!(
        result.output,
        vec![text_item("a\u{fffd}b"), console_item("\u{fffd}")]
    );
}

backend_tests!(
    has_no_host_globals,
    keeps_eval_and_function_inside_the_vm,
    rejects_dynamic_import,
    ignores_patches_to_built_ins,
    freezes_intrinsics_reachable_only_from_instances,
    lets_instances_override_properties_of_frozen_prototypes,
    reports_errors_whose_message_is_not_a_string,
    keeps_tools_and_console_frozen,
    lone_surrogates_do_not_break_the_bridge,
);
