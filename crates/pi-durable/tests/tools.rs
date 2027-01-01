//! Port of `test/tools.test.ts`: `read`, `write`, `edit`, `bash`, `powershell` and the file mutation queue over
//! `LocalEnv`. The TypeScript tests call `tool.execute` with a fake `api`; these call the tool functions with a
//! `FakeHost`. Not ported: `applyPatch` of the produced patch (no Rust patch applier; the exact patch text is asserted
//! instead), the Windows-only PowerShell run, and the `Object.create` growing-reader mock (replaced by a read hook).

mod tools_support;

use std::os::unix::fs::symlink;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pi_chord::context::{background_context, with_abort_signal, AbortController, Context};
use pi_durable::env::{
    ExecutionEnv, ExecutionError, ExecutionErrorCode, FileContent, FileSystem, LocalEnv,
    LocalEnvOptions, OutputStream, ShellCommand, ShellExecResult, ShellOutputInfo, ShellOutputSkip,
    ShellOutputWindow,
};
use pi_durable::harness::output::OutputSkip;
use pi_durable::harness::tool::OutputWindow;
use pi_durable::harness::ToolExecutionResult;
use pi_durable::tools::bash::{bash, powershell};
use pi_durable::tools::edit::{edit, prepare_edit_arguments};
use pi_durable::tools::edit_diff::Edit;
use pi_durable::tools::image::detect_supported_image_mime_type;
use pi_durable::tools::read::read;
use pi_durable::tools::write::write;
use pi_durable::tools::{
    create_edit_tool, with_file_mutation_queue, BashExecution, BashPrepare, BashToolOptions,
    EditToolDetails, PowerShellToolOptions, ReadToolInput, ReadToolOptions, ToolHost,
};
use pi_durable::truncate::DEFAULT_MAX_LINES;
use pi_durable::Result;
use serde_json::{json, Value};
use tools_support::*;

async fn read_file(env: &dyn ExecutionEnv, path: &str) -> String {
    env.read_text_file(path, ctx()).await.unwrap()
}

async fn write_file(env: &dyn ExecutionEnv, path: &str, text: &str) {
    env.write_file(path, FileContent::Text(text.to_owned()), ctx())
        .await
        .unwrap();
}

async fn run_read(
    host: &FakeHost,
    path: &str,
    offset: Option<f64>,
    limit: Option<f64>,
) -> Result<ToolExecutionResult> {
    let input = ReadToolInput {
        path: path.to_owned(),
        offset,
        limit,
    };
    read(host, &input, &ReadToolOptions::default(), ctx()).await
}

fn edits(pairs: &[(&str, &str)]) -> Vec<Edit> {
    pairs
        .iter()
        .map(|(old, new)| Edit {
            old_text: (*old).to_owned(),
            new_text: (*new).to_owned(),
        })
        .collect()
}

async fn delay(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

// "fail with an ordinary error when no environment is configured"
#[tokio::test]
async fn fails_with_an_ordinary_error_when_no_environment_is_configured() {
    let host = FakeHost::new(None);
    let error = run_read(&host, "x", None, None).await.unwrap_err();
    assert!(error.to_string().contains("No execution environment"));
}

// ─── read ───────────────────────────────────────────────────────────────────────────────────────

// "detects the complete %s signature"
#[test]
fn detects_the_complete_gif_signature() {
    for signature in ["GIF87a", "GIF89a"] {
        assert_eq!(
            detect_supported_image_mime_type(signature.as_bytes()),
            Some("image/gif")
        );
    }
}

// "reads text with offsets and limits and reports continuation as a diagnostic"
#[tokio::test]
async fn reads_text_with_offsets_and_limits() {
    let (_dir, root) = temp_dir();
    let env = local(&root);
    let text: Vec<String> = (1..=100).map(|index| format!("Line {index}")).collect();
    write_file(&env, "test.txt", &text.join("\n")).await;
    let host = FakeHost::of(env);
    let result = run_read(&host, "test.txt", Some(41.0), Some(20.0))
        .await
        .unwrap();
    let output = text_output(&result);
    assert!(!output.contains("Line 40"));
    assert!(output.contains("Line 41"));
    assert!(output.contains("Line 60"));
    assert!(!output.contains("Line 61"));
    assert!(!output.contains("more lines"));
    assert_eq!(
        diagnostic_text(&result),
        "40 more lines in file. Use offset=61 to continue."
    );
}

// "truncates large text by line count"
#[tokio::test]
async fn truncates_large_text_by_line_count() {
    let (_dir, root) = temp_dir();
    let env = local(&root);
    let text: Vec<String> = (1..=2500).map(|index| format!("Line {index}")).collect();
    write_file(&env, "large.txt", &text.join("\n")).await;
    let host = FakeHost::of(env);
    let result = run_read(&host, "large.txt", None, None).await.unwrap();
    assert_eq!(
        diagnostic_text(&result),
        "Showing lines 1-2000 of 2500. Use offset=2001 to continue."
    );
    assert_eq!(
        result.diagnostics.as_ref().unwrap()[0].code.as_deref(),
        Some("truncated")
    );
    let truncation = &result.details.as_ref().unwrap()["truncation"];
    assert_eq!(truncation["truncated"], true);
    assert_eq!(truncation["truncatedBy"], "lines");
    assert_eq!(truncation["totalLines"], 2500);
    assert_eq!(truncation["outputLines"], 2000);
}

// "does not count a trailing newline as an extra line at the truncation limit"
#[tokio::test]
async fn does_not_count_a_trailing_newline_as_an_extra_line() {
    let (_dir, root) = temp_dir();
    let env = local(&root);
    write_file(
        &env,
        "exact.txt",
        &format!("{}\n", vec!["x"; 2000].join("\n")),
    )
    .await;
    let host = FakeHost::of(env);
    let result = run_read(&host, "exact.txt", None, None).await.unwrap();
    assert!(result.details.is_none());
    assert_eq!(result.diagnostics, Some(vec![]));
}

// "shows the start of a line longer than the byte limit"
#[tokio::test]
async fn shows_the_start_of_a_line_longer_than_the_byte_limit() {
    let (_dir, root) = temp_dir();
    let env = local(&root);
    write_file(
        &env,
        "long.txt",
        &format!("{}\nnext\n", "\u{e9}".repeat(40_000)),
    )
    .await;
    let host = FakeHost::of(env);
    let result = run_read(&host, "long.txt", None, None).await.unwrap();
    // Two-byte characters: the cut lands on a character boundary at or below the limit.
    assert_eq!(text_output(&result), "\u{e9}".repeat(25_600));
    assert_eq!(
        diagnostic_text(&result),
        "Line 1 is 78.1KB, exceeds the 50.0KB limit; showing its first 50.0KB. Use bash: sed -n '1p' long.txt | tail -c +51201"
    );
    let truncation = &result.details.as_ref().unwrap()["truncation"];
    assert_eq!(truncation["truncated"], true);
    assert_eq!(truncation["firstLineExceedsLimit"], true);
    assert_eq!(truncation["outputBytes"], 51_200);
    assert_eq!(truncation["outputLines"], 1);
    assert!(truncation.get("content").is_none());
}

// "rejects offsets beyond the file"
#[tokio::test]
async fn rejects_offsets_beyond_the_file() {
    let (_dir, root) = temp_dir();
    let env = local(&root);
    write_file(&env, "short.txt", "one\ntwo\nthree").await;
    let host = FakeHost::of(env);
    let error = run_read(&host, "short.txt", Some(100.0), None)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Offset 100 is beyond end of file (3 lines total)"
    );
}

// "reads a log that grows while it is read"
#[tokio::test]
async fn reads_a_log_that_grows_while_it_is_read() {
    let (_dir, root) = temp_dir();
    let mut env = HookedEnv::new(&root);
    write_file(&env, "app.log", "one\ntwo\n").await;
    let log = format!("{root}/app.log");
    // Every read appends, as a busy writer would; the scanned lines stay as they were.
    env.after_read = Some(Arc::new(move |_, _| {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(b"more\n")
            .unwrap();
    }));
    let host = FakeHost::of(env);
    let result = run_read(&host, "app.log", None, Some(2.0)).await.unwrap();
    assert_eq!(text_output(&result), "one\ntwo");
}

// "returns images by content as one image block"
#[tokio::test]
async fn returns_images_by_content_as_one_image_block() {
    use base64::Engine;
    let (_dir, root) = temp_dir();
    let env = local(&root);
    let data = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGD4DwABBAEAX+XDSwAAAABJRU5ErkJggg==";
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .unwrap();
    env.write_file("image.txt", FileContent::Bytes(bytes), ctx())
        .await
        .unwrap();
    let host = FakeHost::of(env);
    let result = run_read(&host, "image.txt", None, None).await.unwrap();
    assert_eq!(
        result.output,
        Some(vec![
            json!({"type": "image", "data": data, "mimeType": "image/png"})
        ])
    );
    assert_eq!(result.is_error, None);
    assert_eq!(diagnostic_text(&result), "Read image file [image/png].");
}

// ─── write ──────────────────────────────────────────────────────────────────────────────────────

// "writes files and creates parent directories"
#[tokio::test]
async fn writes_files_and_creates_parent_directories() {
    let (_dir, root) = temp_dir();
    let env = local(&root);
    let host = FakeHost::of(env);
    let result = write(&host, "nested/dir/file.txt", "hello", ctx())
        .await
        .unwrap();
    assert_eq!(
        text_output(&result),
        "Successfully wrote to nested/dir/file.txt"
    );
    assert_eq!(
        read_file(host.env().unwrap().as_ref(), "nested/dir/file.txt").await,
        "hello"
    );
}

fn is_text(content: &FileContent, expected: &str) -> bool {
    matches!(content, FileContent::Text(text) if text == expected)
}

/// An environment whose write of `first` blocks until `finish`, and that records whether `second` was written.
struct Blocking {
    first_started: Arc<tokio::sync::Notify>,
    finish_first: Arc<tokio::sync::Notify>,
    second_started: Arc<AtomicBool>,
}

fn blocking_env(
    root: &str,
    first: &'static str,
    second: &'static [&'static str],
) -> (HookedEnv, Blocking) {
    let state = Blocking {
        first_started: Arc::new(tokio::sync::Notify::new()),
        finish_first: Arc::new(tokio::sync::Notify::new()),
        second_started: Arc::new(AtomicBool::new(false)),
    };
    let mut env = HookedEnv::new(root);
    let (started, finish, flag) = (
        state.first_started.clone(),
        state.finish_first.clone(),
        state.second_started.clone(),
    );
    env.before_write = Some(Arc::new(move |_, content| {
        let (started, finish, flag) = (started.clone(), finish.clone(), flag.clone());
        let is_first = is_text(content, first);
        let is_second = second.iter().any(|text| is_text(content, text));
        Box::pin(async move {
            if is_first {
                started.notify_one();
                finish.notified().await;
            } else if is_second {
                flag.store(true, Ordering::SeqCst);
            }
        })
    }));
    (env, state)
}

// "keeps the mutation queue locked until an aborted write settles"
#[tokio::test]
async fn keeps_the_mutation_queue_locked_until_an_aborted_write_settles() {
    let (_dir, root) = temp_dir();
    let (env, state) = blocking_env(&root, "first\n", &["second\n"]);
    let host = Arc::new(FakeHost::of(env));
    let controller = AbortController::new();
    let aborted_context = with_abort_signal(controller.signal(), background_context());
    let first = {
        let host = host.clone();
        tokio::spawn(
            async move { write(host.as_ref(), "file.txt", "first\n", &aborted_context).await },
        )
    };
    state.first_started.notified().await;
    controller.abort("aborted");
    let second = {
        let host = host.clone();
        tokio::spawn(async move { write(host.as_ref(), "file.txt", "second\n", ctx()).await })
    };
    delay(20).await;
    assert!(!state.second_started.load(Ordering::SeqCst));
    state.finish_first.notify_one();
    assert!(first.await.unwrap().is_err());
    second.await.unwrap().unwrap();
    assert_eq!(
        read_file(host.env().unwrap().as_ref(), "file.txt").await,
        "second\n"
    );
}

// ─── edit ───────────────────────────────────────────────────────────────────────────────────────

// "applies disjoint edits and returns both diff formats"
#[tokio::test]
async fn applies_disjoint_edits_and_returns_both_diff_formats() {
    let (_dir, root) = temp_dir();
    let env = local(&root);
    write_file(&env, "edit.txt", "alpha\nbeta\ngamma\ndelta\n").await;
    let host = FakeHost::of(env);
    let result = edit(
        &host,
        "edit.txt",
        &edits(&[("alpha\n", "ALPHA\n"), ("gamma\n", "GAMMA\n")]),
        ctx(),
    )
    .await
    .unwrap();
    let details = EditToolDetails::from_value(result.details.as_ref().unwrap()).unwrap();
    assert_eq!(
        text_output(&result),
        "Successfully replaced 2 block(s) in edit.txt."
    );
    assert!(details.diff.contains("ALPHA"));
    assert!(details.diff.contains("GAMMA"));
    assert_eq!(details.first_changed_line, Some(1));
    // Applying this patch to the original gives the edited file (jsdiff's `applyPatch` in the TypeScript test).
    assert_eq!(
        details.patch,
        "--- edit.txt\n+++ edit.txt\n@@ -1,4 +1,4 @@\n-alpha\n+ALPHA\n beta\n-gamma\n+GAMMA\n delta\n"
    );
    assert_eq!(
        read_file(host.env().unwrap().as_ref(), "edit.txt").await,
        "ALPHA\nbeta\nGAMMA\ndelta\n"
    );
}

// "repairs edits sent as a JSON string, a single object, or top-level oldText/newText without mutating them"
#[test]
fn repairs_edit_arguments_without_mutating_them() {
    let tool = create_edit_tool();
    let prepare = tool.prepare_arguments.unwrap();
    let edit = json!({"oldText": "a", "newText": "b"});
    let as_string = json!({"path": "f", "edits": serde_json::to_string(&json!([edit])).unwrap()});
    let before = as_string.clone();
    assert_eq!(
        prepare(&as_string).unwrap(),
        json!({"path": "f", "edits": [edit]})
    );
    assert_eq!(as_string, before);
    let single = json!({"path": "f", "edits": serde_json::to_string(&edit).unwrap()});
    assert_eq!(
        prepare(&single).unwrap(),
        json!({"path": "f", "edits": [edit]})
    );
    assert_eq!(
        prepare(&json!({"path": "f", "edits": edit})).unwrap(),
        json!({"path": "f", "edits": [edit]})
    );
    assert_eq!(
        prepare(&json!({"path": "f", "edits": [edit], "oldText": "c", "newText": "d"})).unwrap(),
        json!({"path": "f", "edits": [edit, {"oldText": "c", "newText": "d"}]})
    );
    assert_eq!(
        prepare(&json!({"path": "f", "edits": "not json"})).unwrap(),
        json!({"path": "f", "edits": "not json"})
    );
    assert_eq!(
        prepare_edit_arguments(&json!("text")).unwrap(),
        json!("text")
    );
}

// "matches all edits against the original and rejects overlaps"
#[tokio::test]
async fn matches_all_edits_against_the_original_and_rejects_overlaps() {
    let (_dir, root) = temp_dir();
    let env = local(&root);
    write_file(&env, "edit.txt", "one\ntwo\nthree\n").await;
    let host = FakeHost::of(env);
    let error = edit(
        &host,
        "edit.txt",
        &edits(&[
            ("one\ntwo\n", "ONE\nTWO\n"),
            ("two\nthree\n", "TWO\nTHREE\n"),
        ]),
        ctx(),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("overlap"), "{error}");
    assert_eq!(
        read_file(host.env().unwrap().as_ref(), "edit.txt").await,
        "one\ntwo\nthree\n"
    );
}

// "rejects missing and duplicate target text"
#[tokio::test]
async fn rejects_missing_and_duplicate_target_text() {
    let (_dir, root) = temp_dir();
    let env = local(&root);
    write_file(&env, "edit.txt", "foo foo foo").await;
    let host = FakeHost::of(env);
    let missing = edit(&host, "edit.txt", &edits(&[("bar", "baz")]), ctx())
        .await
        .unwrap_err();
    assert!(
        missing
            .to_string()
            .contains("Could not find the exact text"),
        "{missing}"
    );
    let duplicate = edit(&host, "edit.txt", &edits(&[("foo", "bar")]), ctx())
        .await
        .unwrap_err();
    assert!(
        duplicate.to_string().contains("Found 3 occurrences"),
        "{duplicate}"
    );
}

// "keeps the mutation queue locked until an aborted edit write settles"
#[tokio::test]
async fn keeps_the_mutation_queue_locked_until_an_aborted_edit_write_settles() {
    let (_dir, root) = temp_dir();
    let (mut env, state) =
        blocking_env(&root, "ALPHA\nbeta\n", &["ALPHA\nBETA\n", "alpha\nBETA\n"]);
    env.write_in_background = true;
    write_file(&env.inner, "file.txt", "alpha\nbeta\n").await;
    let host = Arc::new(FakeHost::of(env));
    let controller = AbortController::new();
    let aborted_context = with_abort_signal(controller.signal(), background_context());
    let first = {
        let host = host.clone();
        tokio::spawn(async move {
            edit(
                host.as_ref(),
                "file.txt",
                &edits(&[("alpha", "ALPHA")]),
                &aborted_context,
            )
            .await
        })
    };
    state.first_started.notified().await;
    controller.abort("aborted");
    let second = {
        let host = host.clone();
        tokio::spawn(async move {
            edit(
                host.as_ref(),
                "file.txt",
                &edits(&[("beta", "BETA")]),
                ctx(),
            )
            .await
        })
    };
    delay(20).await;
    assert!(!state.second_started.load(Ordering::SeqCst));
    state.finish_first.notify_one();
    let error = first.await.unwrap().unwrap_err();
    assert!(error.to_string().contains("aborted"), "{error}");
    second.await.unwrap().unwrap();
    assert_eq!(
        read_file(host.env().unwrap().as_ref(), "file.txt").await,
        "ALPHA\nBETA\n"
    );
}

// "serializes concurrent edits through canonical and symlink paths"
#[tokio::test]
async fn serializes_concurrent_edits_through_canonical_and_symlink_paths() {
    let (_dir, root) = temp_dir();
    let mut env = HookedEnv::new(&root);
    env.read_text_delay = Some(Duration::from_millis(20));
    write_file(&env, "target.txt", "alpha\nbeta\ngamma\n").await;
    symlink("target.txt", format!("{root}/link.txt")).unwrap();
    let host = FakeHost::of(env);
    let (alpha, beta) = (edits(&[("alpha", "ALPHA")]), edits(&[("beta", "BETA")]));
    let (first, second) = tokio::join!(
        edit(&host, "target.txt", &alpha, ctx()),
        edit(&host, "link.txt", &beta, ctx()),
    );
    first.unwrap();
    second.unwrap();
    assert_eq!(
        read_file(host.env().unwrap().as_ref(), "target.txt").await,
        "ALPHA\nBETA\ngamma\n"
    );
}

// "serializes edits of one file across environment objects of one file system"
#[tokio::test]
async fn serializes_edits_of_one_file_across_environment_objects_of_one_file_system() {
    let (_dir, root) = temp_dir();
    let slow = || {
        let mut env = HookedEnv::new(&root);
        env.read_text_delay = Some(Duration::from_millis(20));
        FakeHost::of(env)
    };
    let (first, second) = (slow(), slow());
    write_file(first.env().unwrap().as_ref(), "file.txt", "alpha\nbeta\n").await;
    let (alpha, beta) = (edits(&[("alpha", "ALPHA")]), edits(&[("beta", "BETA")]));
    let (a, b) = tokio::join!(
        edit(&first, "file.txt", &alpha, ctx()),
        edit(&second, "file.txt", &beta, ctx()),
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(
        read_file(first.env().unwrap().as_ref(), "file.txt").await,
        "ALPHA\nBETA\n"
    );
}

// "serializes a new file created through a symlinked directory with its canonical path"
#[tokio::test]
async fn serializes_a_new_file_created_through_a_symlinked_directory() {
    let (_dir, root) = temp_dir();
    let (env, state) = blocking_env(&root, "first\n", &["second\n"]);
    std::fs::create_dir(format!("{root}/real")).unwrap();
    symlink(format!("{root}/real"), format!("{root}/link")).unwrap();
    let host = Arc::new(FakeHost::of(env));
    let first = {
        let host = host.clone();
        tokio::spawn(async move { write(host.as_ref(), "link/new.txt", "first\n", ctx()).await })
    };
    state.first_started.notified().await;
    let second = {
        let host = host.clone();
        tokio::spawn(async move { write(host.as_ref(), "real/new.txt", "second\n", ctx()).await })
    };
    delay(20).await;
    assert!(!state.second_started.load(Ordering::SeqCst));
    state.finish_first.notify_one();
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    assert_eq!(
        read_file(host.env().unwrap().as_ref(), "real/new.txt").await,
        "second\n"
    );
}

// "keys a missing file whose name contains a backslash like the created file"
#[tokio::test]
async fn keys_a_missing_file_whose_name_contains_a_backslash_like_the_created_file() {
    let (_dir, root) = temp_dir();
    let env: Arc<dyn ExecutionEnv> = Arc::new(local(&root));
    let created = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let first = {
        let (env, created, release) = (env.clone(), created.clone(), release.clone());
        tokio::spawn(async move {
            with_file_mutation_queue(
                env.as_ref(),
                "a\\b.txt",
                || async {
                    env.write_file("a\\b.txt", FileContent::Text("first\n".into()), ctx())
                        .await
                        .unwrap();
                    created.notify_one();
                    release.notified().await;
                    Ok(())
                },
                ctx(),
            )
            .await
        })
    };
    created.notified().await;
    let entered = Arc::new(AtomicBool::new(false));
    let second = {
        let (env, entered) = (env.clone(), entered.clone());
        tokio::spawn(async move {
            with_file_mutation_queue(
                env.as_ref(),
                "a\\b.txt",
                || async {
                    entered.store(true, Ordering::SeqCst);
                    Ok(())
                },
                ctx(),
            )
            .await
        })
    };
    delay(20).await;
    assert!(!entered.load(Ordering::SeqCst));
    release.notify_one();
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    assert!(entered.load(Ordering::SeqCst));
}

// "does not serialize the same path on different file systems"
#[tokio::test]
async fn does_not_serialize_the_same_path_on_different_file_systems() {
    let (_dir, root) = temp_dir();
    let (local_env, state) = blocking_env(&root, "first\n", &["second\n"]);
    let (mut other_env, other_state) = blocking_env(&root, "first\n", &["second\n"]);
    other_env.id = Some("other".into());
    let local_host = Arc::new(FakeHost::of(local_env));
    let other_host = FakeHost::of(other_env);
    let blocked = {
        let host = local_host.clone();
        tokio::spawn(async move { write(host.as_ref(), "file.txt", "first\n", ctx()).await })
    };
    state.first_started.notified().await;
    write(&other_host, "file.txt", "second\n", ctx())
        .await
        .unwrap();
    assert!(other_state.second_started.load(Ordering::SeqCst));
    state.finish_first.notify_one();
    blocked.await.unwrap().unwrap();
}

// "edits regular files through symlinks"
#[tokio::test]
async fn edits_regular_files_through_symlinks() {
    let (_dir, root) = temp_dir();
    let env = local(&root);
    write_file(&env, "target.txt", "before\n").await;
    symlink("target.txt", format!("{root}/link.txt")).unwrap();
    let host = FakeHost::of(env);
    edit(&host, "link.txt", &edits(&[("before", "after")]), ctx())
        .await
        .unwrap();
    assert_eq!(
        read_file(host.env().unwrap().as_ref(), "target.txt").await,
        "after\n"
    );
}

// "preserves BOM and CRLF line endings"
#[tokio::test]
async fn preserves_bom_and_crlf_line_endings() {
    let (_dir, root) = temp_dir();
    let env = local(&root);
    write_file(&env, "edit.txt", "\u{feff}one\r\ntwo\r\n").await;
    let host = FakeHost::of(env);
    edit(&host, "edit.txt", &edits(&[("two", "TWO")]), ctx())
        .await
        .unwrap();
    assert_eq!(
        read_file(host.env().unwrap().as_ref(), "edit.txt").await,
        "\u{feff}one\r\nTWO\r\n"
    );
}

// ─── powershell ─────────────────────────────────────────────────────────────────────────────────

/// An environment where only the listed programs exist; it records each command and prints `output`.
fn programs_env(
    root: &str,
    installed: &'static [&'static str],
    output: &'static str,
    exit_code: i32,
) -> (HookedEnv, Arc<Mutex<Vec<ShellCommand>>>) {
    let commands = Arc::new(Mutex::new(Vec::new()));
    let recorded = commands.clone();
    let mut env = HookedEnv::new(root);
    env.exec = Some(Arc::new(move |command, options, context| {
        let recorded = recorded.clone();
        Box::pin(async move {
            recorded.lock().push(command.clone());
            let program = match &command {
                ShellCommand::Argv(argv) if installed.contains(&argv[0].as_str()) => {
                    argv[0].clone()
                }
                ShellCommand::Argv(argv) => {
                    return Err(ExecutionError::new(
                        ExecutionErrorCode::SpawnError,
                        format!("spawn {} ENOENT", argv[0]),
                    ))
                }
                ShellCommand::Line(_) => {
                    return Err(ExecutionError::new(
                        ExecutionErrorCode::SpawnError,
                        "spawn undefined ENOENT",
                    ))
                }
            };
            let _ = program;
            if let Some(on_output) = &options.on_output {
                on_output(
                    output,
                    &context,
                    &ShellOutputInfo {
                        stream: OutputStream::Stdout,
                        skipped: None,
                    },
                );
            }
            Ok(ShellExecResult {
                exit_code,
                spill_path: None,
            })
        }) as BoxFuture<'static, _>
    }));
    (env, commands)
}

// "runs the command with pwsh as one argument, forcing UTF-8 output"
#[tokio::test]
async fn runs_the_command_with_pwsh_as_one_argument() {
    let (_dir, root) = temp_dir();
    let (env, commands) = programs_env(&root, &["pwsh"], "h\u{e9}llo\n", 0);
    let host = FakeHost::of(env);
    powershell(
        &host,
        "Write-Output 'h\u{e9}llo'",
        None,
        &PowerShellToolOptions::default(),
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(host.streamed(), "h\u{e9}llo\n");
    let expected: Vec<String> = ["pwsh", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command"]
        .iter()
        .map(|arg| (*arg).to_owned())
        .chain(["try { [Console]::OutputEncoding=[System.Text.Encoding]::UTF8 } catch {}\nWrite-Output 'h\u{e9}llo'".to_owned()])
        .collect();
    assert_eq!(*commands.lock(), vec![ShellCommand::Argv(expected)]);
}

// "falls back to Windows PowerShell and reports the last start failure"
#[tokio::test]
async fn falls_back_to_windows_powershell_and_reports_the_last_start_failure() {
    let (_dir, root) = temp_dir();
    let (env, commands) = programs_env(&root, &["powershell"], "ok", 0);
    let host = FakeHost::of(env);
    let options = PowerShellToolOptions {
        command_prefix: Some("$x = 1".into()),
        ..Default::default()
    };
    powershell(&host, "$x", None, &options, ctx())
        .await
        .unwrap();
    assert_eq!(host.streamed(), "ok");
    let programs: Vec<String> = commands
        .lock()
        .iter()
        .map(|command| match command {
            ShellCommand::Argv(argv) => argv[0].clone(),
            ShellCommand::Line(line) => line.clone(),
        })
        .collect();
    assert_eq!(programs, ["pwsh", "powershell"]);
    let ShellCommand::Argv(second) = &commands.lock()[1] else {
        panic!("argv")
    };
    assert!(second.last().unwrap().ends_with("\n$x = 1\n$x"));

    let (none, _) = programs_env(&root, &[], "", 0);
    let failed = powershell(
        &FakeHost::of(none),
        "1",
        None,
        &PowerShellToolOptions::default(),
        ctx(),
    )
    .await
    .unwrap_err();
    assert_eq!(failed.to_string(), "spawn powershell ENOENT");
}

// "answers a nonzero exit with an error result carrying the exit code"
#[tokio::test]
async fn answers_a_nonzero_powershell_exit_with_an_error_result() {
    let (_dir, root) = temp_dir();
    let (env, _) = programs_env(&root, &["pwsh"], "partial", 3);
    let host = FakeHost::of(env);
    let result = powershell(
        &host,
        "exit 3",
        None,
        &PowerShellToolOptions::default(),
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(result.is_error, Some(true));
    assert_eq!(
        result.structured_output,
        Some(json!({"output": "partial", "truncated": false, "exitCode": 3}))
    );
    let diagnostic = &result.diagnostics.as_ref().unwrap()[0];
    assert_eq!(
        (diagnostic.severity.as_str(), diagnostic.code.as_deref()),
        ("error", Some("exit_code"))
    );
    assert_eq!(diagnostic.message, "Command exited with code 3");
    assert_eq!(host.streamed(), "partial");
}

// ─── bash ───────────────────────────────────────────────────────────────────────────────────────

// "passes the retained window to the environment and forwards what it skipped"
#[tokio::test]
async fn passes_the_retained_window_to_the_environment_and_forwards_what_it_skipped() {
    let (_dir, root) = temp_dir();
    let received: Arc<Mutex<Option<ShellOutputWindow>>> = Arc::new(Mutex::new(None));
    let seen = received.clone();
    let mut env = HookedEnv::new(&root);
    env.exec = Some(Arc::new(move |_, options, context| {
        let seen = seen.clone();
        Box::pin(async move {
            *seen.lock() = options.window;
            let skipped = ShellOutputSkip {
                bytes: 6,
                newlines: 2,
                ends_with_newline: true,
            };
            options.on_output.as_ref().unwrap()(
                "tail\n",
                &context,
                &ShellOutputInfo {
                    stream: OutputStream::Stdout,
                    skipped: Some(skipped),
                },
            );
            Ok(ShellExecResult {
                exit_code: 0,
                spill_path: None,
            })
        }) as BoxFuture<'static, _>
    }));
    let mut host = FakeHost::of(env);
    host.window = Some(OutputWindow {
        max_bytes: 4,
        max_lines: 1,
        min_interval_ms: 100,
        bytes_per_second: 1024,
    });
    bash(&host, "anything", None, &BashToolOptions::default(), ctx())
        .await
        .unwrap();
    assert_eq!(
        *received.lock(),
        Some(ShellOutputWindow {
            max_bytes: 4,
            max_lines: 1,
            min_interval_ms: 100,
            bytes_per_second: 1024.0
        })
    );
    assert_eq!(
        *host.output.lock(),
        vec![(
            "tail\n".to_owned(),
            Some(OutputSkip {
                bytes: 6,
                newlines: 2,
                ends_with_newline: true
            })
        )]
    );
}

// "streams combined stdout and stderr, returns no output of its own, and repeats it with the exit code"
#[tokio::test]
async fn streams_combined_output_and_repeats_it_with_the_exit_code() {
    let (_dir, root) = temp_dir();
    let host = FakeHost::of(local(&root));
    let result = bash(
        &host,
        "printf out; printf err >&2",
        None,
        &BashToolOptions::default(),
        ctx(),
    )
    .await
    .unwrap();
    let streamed = host.streamed();
    assert!(streamed.contains("out"));
    assert!(streamed.contains("err"));
    assert!(result.output.is_none());
    assert_eq!(
        result.structured_output,
        Some(json!({"output": streamed, "truncated": false, "exitCode": 0}))
    );
}

// "answers a nonzero exit with an error result, and throws on a timeout, after streaming the output"
#[tokio::test]
async fn answers_a_nonzero_exit_with_an_error_result_and_fails_on_a_timeout() {
    let (_dir, root) = temp_dir();
    let host = FakeHost::of(local(&root));
    let options = BashToolOptions::default();
    let failed = bash(&host, "printf failed; exit 7", None, &options, ctx())
        .await
        .unwrap();
    assert_eq!(failed.is_error, Some(true));
    assert_eq!(
        failed.structured_output,
        Some(json!({"output": "failed", "truncated": false, "exitCode": 7}))
    );
    let diagnostic = &failed.diagnostics.as_ref().unwrap()[0];
    assert_eq!(
        (diagnostic.code.as_deref(), diagnostic.message.as_str()),
        (Some("exit_code"), "Command exited with code 7")
    );
    assert_eq!(host.streamed(), "failed");
    let slow = bash(&host, "sleep 2", Some(0.01), &options, ctx())
        .await
        .unwrap_err();
    assert_eq!(slow.to_string(), "Command timed out after 0.01 seconds");
}

// "reports the spill of a command that times out"
#[tokio::test]
async fn reports_the_spill_of_a_command_that_times_out() {
    let (_dir, root) = temp_dir();
    let lines = DEFAULT_MAX_LINES + 1;
    let mut env = HookedEnv::new(&root);
    let spiller = Arc::new(local(&root));
    env.exec = Some(Arc::new(move |_, options, context| {
        let spiller = spiller.clone();
        Box::pin(async move {
            let output: String = (1..=lines).map(|index| format!("line-{index}\n")).collect();
            let spill_path = spiller
                .create_temp_file(
                    &pi_durable::env::TempFileOptions {
                        prefix: Some("timeout-".into()),
                        suffix: Some(".log".into()),
                    },
                    &context,
                )
                .await
                .unwrap();
            spiller
                .write_file(&spill_path, FileContent::Text(output.clone()), &context)
                .await
                .unwrap();
            options.on_output.as_ref().unwrap()(
                &output,
                &context,
                &ShellOutputInfo {
                    stream: OutputStream::Stdout,
                    skipped: None,
                },
            );
            let mut error = ExecutionError::new(
                ExecutionErrorCode::Timeout,
                format!("timeout:{}", options.timeout_ms.unwrap() as f64 / 1000.0),
            );
            error.spill_path = Some(spill_path);
            Err(error)
        }) as BoxFuture<'static, _>
    }));
    let host = FakeHost::of(env);
    let failed = bash(
        &host,
        "emit-output-then-time-out",
        Some(0.05),
        &BashToolOptions::default(),
        ctx(),
    )
    .await
    .unwrap_err();
    assert_eq!(failed.to_string(), "Command timed out after 0.05 seconds");
    let reported = host.reported();
    let path = reported[0]
        .message
        .strip_prefix("Full output: ")
        .expect("spill diagnostic")
        .to_owned();
    let full = std::fs::read_to_string(&path).unwrap();
    assert!(full.contains("line-1\nline-2"));
    assert!(full.contains(&format!("line-{DEFAULT_MAX_LINES}\nline-{lines}")));
    let _ = std::fs::remove_file(path);
}

fn prepare(
    f: impl for<'a> Fn(
            &'a mut BashExecution,
            &'a dyn ToolHost,
            &'a Context,
        ) -> BoxFuture<'a, Result<()>>
        + Send
        + Sync
        + 'static,
) -> BashPrepare {
    Arc::new(f)
}

// "prepares command, cwd, and an explicit environment with the call's api"
#[tokio::test]
async fn prepares_command_cwd_and_an_explicit_environment_with_the_calls_host() {
    let (_dir, root) = temp_dir();
    let mut options = LocalEnvOptions::new(root.clone());
    options
        .shell_env
        .insert("PI_BASH_PREPARE_INHERITED".into(), "inherited".into());
    let env = Arc::new(LocalEnv::new(options));
    env.create_dir("workspace", Default::default(), ctx())
        .await
        .unwrap();
    let workspace = format!("{root}/workspace");
    let controller = AbortController::new();
    let call_context = with_abort_signal(controller.signal(), background_context());
    let received: Arc<Mutex<Option<(bool, bool)>>> = Arc::new(Mutex::new(None));
    let seen = received.clone();
    let target = workspace.clone();
    let tool_options = BashToolOptions {
        command_prefix: Some("prefix=ready".into()),
        prepare: Some(prepare(move |execution, host, context| {
            let seen = seen.clone();
            let target = target.clone();
            Box::pin(async move {
                *seen.lock() = Some((host.env().is_some(), context.abort_signal().is_some()));
                execution.cwd = target;
                execution.env =
                    [("PI_BASH_PREPARE_EXPLICIT".to_owned(), "explicit".to_owned())].into();
                execution.inherit_env = false;
                execution.command.push_str(
                    "\n: > prepared-cwd\nprintf '%s:%s:%s' \"$prefix\" \"${PI_BASH_PREPARE_INHERITED-}\" \"$PI_BASH_PREPARE_EXPLICIT\"",
                );
                execution.command.push_str("\nprintf ':%s' \"$PWD\"");
                Ok(())
            })
        })),
    };
    let host = FakeHost::new(Some(env.clone()));
    bash(&host, ":", None, &tool_options, &call_context)
        .await
        .unwrap();
    assert_eq!(*received.lock(), Some((true, true)));
    let pwd = env.canonical_path(&workspace, ctx()).await.unwrap();
    assert_eq!(host.streamed(), format!("ready::explicit:{pwd}"));
    assert!(env
        .exists(&format!("{workspace}/prepared-cwd"), ctx())
        .await
        .unwrap());
}

// "supports command prefixes"
#[tokio::test]
async fn supports_command_prefixes() {
    let (_dir, root) = temp_dir();
    let host = FakeHost::of(local(&root));
    let options = BashToolOptions {
        command_prefix: Some("value=hello".into()),
        ..Default::default()
    };
    bash(&host, "printf $value", None, &options, ctx())
        .await
        .unwrap();
    assert_eq!(host.streamed(), "hello");
}

// "streams every byte and spills complete output beyond the default limits"
#[tokio::test]
async fn streams_every_byte_and_spills_complete_output_beyond_the_default_limits() {
    let (_dir, root) = temp_dir();
    let host = FakeHost::of(local(&root));
    bash(
        &host,
        "i=1; while [ $i -le 3000 ]; do echo line-$i; i=$((i + 1)); done",
        None,
        &BashToolOptions::default(),
        ctx(),
    )
    .await
    .unwrap();
    let expected: String = (1..=3000).map(|index| format!("line-{index}\n")).collect();
    assert_eq!(host.streamed(), expected);
    let path = host.reported()[0]
        .message
        .strip_prefix("Full output: ")
        .expect("spill diagnostic")
        .to_owned();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
    let _ = std::fs::remove_file(path);
}

// "does not spill output within the limits"
#[tokio::test]
async fn does_not_spill_output_within_the_limits() {
    let (_dir, root) = temp_dir();
    let host = FakeHost::of(local(&root));
    bash(
        &host,
        "printf small",
        None,
        &BashToolOptions::default(),
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(host.reported(), vec![]);
}

// Not in the TypeScript tests: invalid timeouts are refused before anything runs.
#[tokio::test]
async fn refuses_invalid_timeouts() {
    let (_dir, root) = temp_dir();
    let host = FakeHost::of(local(&root));
    for timeout in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let error = bash(
            &host,
            ":",
            Some(timeout),
            &BashToolOptions::default(),
            ctx(),
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Invalid timeout: must be a finite number of seconds"
        );
    }
    let error = bash(
        &host,
        ":",
        Some(3_000_000.0),
        &BashToolOptions::default(),
        ctx(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Invalid timeout: maximum is 2147483.647 seconds"
    );
    let _ = Value::Null;
}
