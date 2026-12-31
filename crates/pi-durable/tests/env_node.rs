//! Port of `test/env-node.test.ts` and `test/env-node-spill.test.ts` (unix; Node-specific mocks and
//! Windows-only cases are listed in docs/ENV_PORT.md).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use pi_chord::context::{background_context, with_cancel, Context};
use pi_durable::env::{
    CreateDirOptions, ExecutionEnv, ExecutionErrorCode, FileErrorCode, FileKind, FileSystem,
    LocalEnv, LocalEnvOptions, RemoveOptions, Shell, ShellCommand, ShellExecOptions,
    ShellExecResult, ShellSpillOptions, TempFileOptions,
};
use tempfile::TempDir;

fn ctx() -> &'static Context {
    background_context()
}

fn aborted_context() -> Context {
    let (context, handle) = with_cancel(background_context());
    handle.cancel("aborted");
    context
}

fn setup() -> (TempDir, String, LocalEnv) {
    let dir = tempfile::Builder::new()
        .prefix("pi-durable-env-")
        .tempdir()
        .unwrap();
    // Canonical, so `$PWD` and expected paths agree on symlinked temp roots.
    let root = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let env = LocalEnv::new(LocalEnvOptions::new(root.clone()));
    (dir, root, env)
}

fn join(root: &str, rest: &str) -> String {
    format!("{root}/{rest}")
}

fn dirs() -> CreateDirOptions {
    CreateDirOptions::default()
}

async fn collect(
    env: &LocalEnv,
    command: &str,
    options: ShellExecOptions,
) -> (
    Result<ShellExecResult, pi_durable::env::ExecutionError>,
    String,
) {
    let output = Arc::new(Mutex::new(String::new()));
    let sink = output.clone();
    let options = ShellExecOptions {
        on_output: Some(Arc::new(move |text, _, _| sink.lock().push_str(text))),
        ..options
    };
    let result = env
        .exec(&ShellCommand::from(command), &options, ctx())
        .await;
    let text = output.lock().clone();
    (result, text)
}

// ─── filesystem ──────────────────────────────────────────────────────────────────────────────────

// "reads, writes, lists, and removes files and directories"
#[tokio::test]
async fn reads_writes_lists_and_removes() {
    let (_dir, root, env) = setup();
    assert_eq!(
        env.absolute_path("nested/child", ctx()).await.unwrap(),
        join(&root, "nested/child")
    );
    let parts = vec![root.clone(), "nested".to_owned(), "child".to_owned()];
    assert_eq!(
        env.join_path(&parts, ctx()).await.unwrap(),
        join(&root, "nested/child")
    );
    env.create_dir("nested/child", dirs(), ctx()).await.unwrap();
    env.write_file("nested/child/file.txt", "hel".into(), ctx())
        .await
        .unwrap();
    env.append_file("nested/child/file.txt", "lo".into(), ctx())
        .await
        .unwrap();
    assert_eq!(
        env.read_text_file("nested/child/file.txt", ctx())
            .await
            .unwrap(),
        "hello"
    );
    assert_eq!(
        env.read_text_lines("nested/child/file.txt", Some(1), ctx())
            .await
            .unwrap(),
        vec!["hello"]
    );
    assert_eq!(
        env.read_binary_file("nested/child/file.txt", ctx())
            .await
            .unwrap(),
        b"hello"
    );
    let entries = env.list_dir("nested/child", ctx()).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        (
            entries[0].name.as_str(),
            entries[0].path.as_str(),
            entries[0].kind,
            entries[0].size
        ),
        (
            "file.txt",
            join(&root, "nested/child/file.txt").as_str(),
            FileKind::File,
            5
        )
    );
    assert!(env.exists("nested/child/file.txt", ctx()).await.unwrap());
    env.remove("nested/child/file.txt", RemoveOptions::default(), ctx())
        .await
        .unwrap();
    assert!(!env.exists("nested/child/file.txt", ctx()).await.unwrap());
}

// "expands home-relative paths and file URLs"
#[tokio::test]
async fn expands_home_relative_paths_and_file_urls() {
    let (_dir, root, env) = setup();
    let home = std::env::var("HOME").unwrap();
    assert_eq!(
        env.absolute_path("~/pi-node-env-test", ctx())
            .await
            .unwrap(),
        format!("{}/pi-node-env-test", home.trim_end_matches('/'))
    );
    assert_eq!(
        env.absolute_path("~", ctx()).await.unwrap(),
        home.trim_end_matches('/')
    );
    let url = format!("file://{}/file%20with%20spaces.txt", root);
    assert_eq!(
        env.absolute_path(&url, ctx()).await.unwrap(),
        join(&root, "file with spaces.txt")
    );
}

// "returns fileInfo for files, directories, and symlinks without following symlinks" and
// "lists symlinks as symlinks"
#[cfg(unix)]
#[tokio::test]
async fn file_info_and_listing_do_not_follow_symlinks() {
    let (_dir, root, env) = setup();
    env.create_dir("dir", dirs(), ctx()).await.unwrap();
    env.write_file("dir/file.txt", "hello".into(), ctx())
        .await
        .unwrap();
    std::os::unix::fs::symlink(join(&root, "dir/file.txt"), join(&root, "file-link")).unwrap();
    std::os::unix::fs::symlink(join(&root, "dir"), join(&root, "dir-link")).unwrap();
    let dir_info = env.file_info("dir", ctx()).await.unwrap();
    assert_eq!(
        (dir_info.name.as_str(), dir_info.kind),
        ("dir", FileKind::Directory)
    );
    let file_info = env.file_info("dir/file.txt", ctx()).await.unwrap();
    assert_eq!((file_info.kind, file_info.size), (FileKind::File, 5));
    assert_eq!(
        env.file_info("file-link", ctx()).await.unwrap().kind,
        FileKind::Symlink
    );
    assert_eq!(
        env.file_info("dir-link", ctx()).await.unwrap().kind,
        FileKind::Symlink
    );
    assert_eq!(
        env.canonical_path("file-link", ctx()).await.unwrap(),
        std::fs::canonicalize(join(&root, "dir/file.txt"))
            .unwrap()
            .to_string_lossy()
    );
    let mut entries: Vec<(String, FileKind)> = env
        .list_dir(".", ctx())
        .await
        .unwrap()
        .into_iter()
        .map(|entry| (entry.name, entry.kind))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        entries,
        vec![
            ("dir".to_owned(), FileKind::Directory),
            ("dir-link".to_owned(), FileKind::Symlink),
            ("file-link".to_owned(), FileKind::Symlink)
        ]
    );
}

// "stops reading text lines at the requested limit"
#[tokio::test]
async fn stops_reading_text_lines_at_the_limit() {
    let (_dir, _root, env) = setup();
    env.write_file("file.txt", "one\ntwo\nthree".into(), ctx())
        .await
        .unwrap();
    assert_eq!(
        env.read_text_lines("file.txt", Some(1), ctx())
            .await
            .unwrap(),
        vec!["one"]
    );
    assert_eq!(
        env.read_text_lines("file.txt", None, ctx()).await.unwrap(),
        vec!["one", "two", "three"]
    );
    assert!(env
        .read_text_lines("file.txt", Some(0), ctx())
        .await
        .unwrap()
        .is_empty());
}

// "returns FileError for missing paths and keeps exists false for missing paths", "... listing non-directories"
#[tokio::test]
async fn file_errors() {
    let (_dir, root, env) = setup();
    let error = env.file_info("missing.txt", ctx()).await.unwrap_err();
    assert_eq!(error.code, FileErrorCode::NotFound);
    assert_eq!(
        error.path.as_deref(),
        Some(join(&root, "missing.txt").as_str())
    );
    assert!(!env.exists("missing.txt", ctx()).await.unwrap());
    env.write_file("file.txt", "hello".into(), ctx())
        .await
        .unwrap();
    assert_eq!(
        env.list_dir("file.txt", ctx()).await.unwrap_err().code,
        FileErrorCode::NotDirectory
    );
}

// "appends to new files and creates parent directories"
#[tokio::test]
async fn appends_to_new_files() {
    let (_dir, _root, env) = setup();
    env.append_file("new/nested/file.txt", "a".into(), ctx())
        .await
        .unwrap();
    env.append_file("new/nested/file.txt", "b".into(), ctx())
        .await
        .unwrap();
    assert_eq!(
        env.read_text_file("new/nested/file.txt", ctx())
            .await
            .unwrap(),
        "ab"
    );
}

// "atomically renames a file and replaces the destination", "reports the source path when rename fails ..."
#[tokio::test]
async fn renames() {
    let (_dir, root, env) = setup();
    env.write_file("source.txt", "new".into(), ctx())
        .await
        .unwrap();
    env.write_file("destination.txt", "old".into(), ctx())
        .await
        .unwrap();
    env.rename_file("source.txt", "destination.txt", ctx())
        .await
        .unwrap();
    assert!(!env.exists("source.txt", ctx()).await.unwrap());
    assert_eq!(
        env.read_text_file("destination.txt", ctx()).await.unwrap(),
        "new"
    );

    env.write_file("keep.txt", "unchanged".into(), ctx())
        .await
        .unwrap();
    let error = env
        .rename_file("missing-source.txt", "keep.txt", ctx())
        .await
        .unwrap_err();
    assert_eq!(error.code, FileErrorCode::NotFound);
    assert_eq!(
        error.path.as_deref(),
        Some(join(&root, "missing-source.txt").as_str())
    );
    assert_eq!(
        env.read_text_file("keep.txt", ctx()).await.unwrap(),
        "unchanged"
    );
}

// "creates temporary directories and files"
#[tokio::test]
async fn creates_temporary_directories_and_files() {
    let (_dir, _root, env) = setup();
    let temp_dir = env
        .create_temp_dir(Some("node-env-test-"), ctx())
        .await
        .unwrap();
    assert!(std::path::Path::new(&temp_dir).is_dir());
    assert!(temp_dir.contains("node-env-test-"));
    let temp_file = env
        .create_temp_file(
            &TempFileOptions {
                prefix: Some("prefix-".into()),
                suffix: Some(".txt".into()),
            },
            ctx(),
        )
        .await
        .unwrap();
    assert!(temp_file.ends_with(".txt"));
    assert_eq!(env.read_text_file(&temp_file, ctx()).await.unwrap(), "");
    std::fs::remove_dir_all(&temp_dir).unwrap();
    std::fs::remove_dir_all(std::path::Path::new(&temp_file).parent().unwrap()).unwrap();
}

// "honors createDir recursive false and remove recursive/force options"
#[tokio::test]
async fn create_dir_and_remove_options() {
    let (_dir, _root, env) = setup();
    let error = env
        .create_dir(
            "missing/child",
            CreateDirOptions { recursive: false },
            ctx(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, FileErrorCode::NotFound);
    env.write_file("dir/child/file.txt", "hello".into(), ctx())
        .await
        .unwrap();
    assert!(env
        .remove(
            "dir",
            RemoveOptions {
                recursive: false,
                force: false
            },
            ctx()
        )
        .await
        .is_err());
    env.remove(
        "dir",
        RemoveOptions {
            recursive: true,
            force: false,
        },
        ctx(),
    )
    .await
    .unwrap();
    assert!(!env.exists("dir", ctx()).await.unwrap());
    assert!(env
        .remove(
            "missing",
            RemoveOptions {
                recursive: false,
                force: false
            },
            ctx()
        )
        .await
        .is_err());
    env.remove(
        "missing",
        RemoveOptions {
            recursive: false,
            force: true,
        },
        ctx(),
    )
    .await
    .unwrap();
}

// "returns aborted results without side effects for pre-aborted file operations"
#[tokio::test]
async fn pre_aborted_file_operations_have_no_side_effects() {
    let (_dir, _root, env) = setup();
    env.write_file("file.txt", "hello".into(), ctx())
        .await
        .unwrap();
    let context = aborted_context();
    let codes = vec![
        env.read_text_file("file.txt", &context).await.err(),
        env.read_text_lines("file.txt", None, &context).await.err(),
        env.read_binary_file("file.txt", &context).await.err(),
        env.open_text_line_reader("file.txt", &context).await.err(),
        env.write_file("other.txt", "hello".into(), &context)
            .await
            .err(),
        env.append_file("file.txt", " world".into(), &context)
            .await
            .err(),
        env.truncate_file("file.txt", 1, &context).await.err(),
        env.flush_file("file.txt", &context).await.err(),
        env.rename_file("file.txt", "renamed.txt", &context)
            .await
            .err(),
        env.file_info("file.txt", &context).await.err(),
        env.list_dir(".", &context).await.err(),
        env.canonical_path("file.txt", &context).await.err(),
        env.exists("file.txt", &context).await.err(),
        env.create_dir("dir", dirs(), &context).await.err(),
        env.remove("file.txt", RemoveOptions::default(), &context)
            .await
            .err(),
        env.create_temp_dir(None, &context).await.err(),
        env.create_temp_file(&TempFileOptions::default(), &context)
            .await
            .err(),
    ];
    for error in codes {
        assert_eq!(error.map(|error| error.code), Some(FileErrorCode::Aborted));
    }
    assert_eq!(
        env.read_text_file("file.txt", ctx()).await.unwrap(),
        "hello"
    );
    let names: Vec<String> = env
        .list_dir(".", ctx())
        .await
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(names, vec!["file.txt"]);
}

// "truncates and extends files to exact byte sizes"
#[tokio::test]
async fn truncates_and_extends_files() {
    let (_dir, _root, env) = setup();
    env.write_file(
        "file.bin",
        vec![0x61u8, 0xc3, 0xa9, 0x0a, 0x62, 0x0a].into(),
        ctx(),
    )
    .await
    .unwrap();
    env.truncate_file("file.bin", 2, ctx()).await.unwrap();
    assert_eq!(
        env.read_binary_file("file.bin", ctx()).await.unwrap(),
        vec![0x61, 0xc3]
    );
    env.truncate_file("file.bin", 4, ctx()).await.unwrap();
    assert_eq!(
        env.read_binary_file("file.bin", ctx()).await.unwrap(),
        vec![0x61, 0xc3, 0, 0]
    );
    env.truncate_file("file.bin", 0, ctx()).await.unwrap();
    assert_eq!(env.file_info("file.bin", ctx()).await.unwrap().size, 0);
}

// "rejects invalid truncation sizes and never creates missing files" (invalid sizes cannot be expressed in u64)
#[tokio::test]
async fn truncate_never_creates_missing_files() {
    let (_dir, root, env) = setup();
    let error = env
        .truncate_file("missing.txt", 0, ctx())
        .await
        .unwrap_err();
    assert_eq!(error.code, FileErrorCode::NotFound);
    assert_eq!(
        error.path.as_deref(),
        Some(join(&root, "missing.txt").as_str())
    );
    assert!(!env.exists("missing.txt", ctx()).await.unwrap());
}

// "flushes existing files without changing content and reports missing paths"
#[tokio::test]
async fn flushes_files() {
    let (_dir, root, env) = setup();
    env.write_file("file.txt", "durable".into(), ctx())
        .await
        .unwrap();
    env.flush_file("file.txt", ctx()).await.unwrap();
    assert_eq!(
        env.read_text_file("file.txt", ctx()).await.unwrap(),
        "durable"
    );
    let error = env.flush_file("missing.txt", ctx()).await.unwrap_err();
    assert_eq!(
        (error.code, error.path),
        (FileErrorCode::NotFound, Some(join(&root, "missing.txt")))
    );
    assert!(!env.exists("missing.txt", ctx()).await.unwrap());
    env.create_dir("dir", dirs(), ctx()).await.unwrap();
    assert_eq!(
        env.flush_file("dir", ctx()).await.unwrap_err().code,
        FileErrorCode::IsDirectory
    );
}

// "cleanup is best-effort"
#[tokio::test]
async fn cleanup_is_best_effort() {
    let (_dir, _root, env) = setup();
    FileSystem::cleanup(&env, ctx()).await;
    Shell::cleanup(&env, ctx()).await;
}

// ─── text line reader ────────────────────────────────────────────────────────────────────────────

// "reports whether each line was newline-terminated and preserves carriage returns"
#[tokio::test]
async fn line_reader_reports_termination() {
    let (_dir, _root, env) = setup();
    env.write_file("lines.txt", "one\r\n\ntwo\npartial".into(), ctx())
        .await
        .unwrap();
    let mut reader = env.open_text_line_reader("lines.txt", ctx()).await.unwrap();
    let mut lines = Vec::new();
    while let Some(line) = reader.read_line(ctx()).await.unwrap() {
        lines.push((line.text, line.terminated));
    }
    assert_eq!(
        lines,
        vec![
            ("one\r".to_owned(), true),
            (String::new(), true),
            ("two".to_owned(), true),
            ("partial".to_owned(), false)
        ]
    );
    assert!(reader.read_line(ctx()).await.unwrap().is_none());
    reader.close(ctx()).await;
}

// "returns no lines for an empty file and one terminated empty line for a lone newline"
#[tokio::test]
async fn line_reader_edge_files() {
    let (_dir, _root, env) = setup();
    env.write_file("empty.txt", "".into(), ctx()).await.unwrap();
    env.write_file("newline.txt", "\n".into(), ctx())
        .await
        .unwrap();
    let mut empty = env.open_text_line_reader("empty.txt", ctx()).await.unwrap();
    assert!(empty.read_line(ctx()).await.unwrap().is_none());
    empty.close(ctx()).await;
    let mut newline = env
        .open_text_line_reader("newline.txt", ctx())
        .await
        .unwrap();
    let line = newline.read_line(ctx()).await.unwrap().unwrap();
    assert_eq!((line.text.as_str(), line.terminated), ("", true));
    assert!(newline.read_line(ctx()).await.unwrap().is_none());
}

// "decodes multi-byte characters split across read chunks and lines longer than one chunk"
#[tokio::test]
async fn line_reader_decodes_across_chunks() {
    let (_dir, _root, env) = setup();
    let first = format!("{}\u{1F600}tail", "a".repeat(64 * 1024 - 2));
    let second = "\u{e9}".repeat(100_000);
    env.write_file("large.txt", format!("{first}\n{second}").into(), ctx())
        .await
        .unwrap();
    let mut reader = env.open_text_line_reader("large.txt", ctx()).await.unwrap();
    let line = reader.read_line(ctx()).await.unwrap().unwrap();
    assert!(line.text == first && line.terminated);
    let line = reader.read_line(ctx()).await.unwrap().unwrap();
    assert!(line.text == second && !line.terminated);
    assert!(reader.read_line(ctx()).await.unwrap().is_none());
}

// "rejects reads after close and closes idempotently", "reports missing files when opening a reader"
#[tokio::test]
async fn line_reader_close_and_missing() {
    let (_dir, root, env) = setup();
    env.write_file("lines.txt", "one\n".into(), ctx())
        .await
        .unwrap();
    let mut reader = env.open_text_line_reader("lines.txt", ctx()).await.unwrap();
    reader.close(ctx()).await;
    reader.close(ctx()).await;
    let error = reader.read_line(ctx()).await.unwrap_err();
    assert_eq!(
        (error.code, error.path),
        (FileErrorCode::Invalid, Some(join(&root, "lines.txt")))
    );
    let error = env
        .open_text_line_reader("missing.txt", ctx())
        .await
        .err()
        .unwrap();
    assert_eq!(
        (error.code, error.path),
        (FileErrorCode::NotFound, Some(join(&root, "missing.txt")))
    );
}

// An aborted read does not consume bytes (the TS test holds a read open with a mock; here the context is
// aborted before the call, which exercises the same retry contract).
#[tokio::test]
async fn aborted_line_read_does_not_consume_bytes() {
    let (_dir, _root, env) = setup();
    env.write_file("lines.txt", "one\ntwo\n".into(), ctx())
        .await
        .unwrap();
    let mut reader = env.open_text_line_reader("lines.txt", ctx()).await.unwrap();
    assert_eq!(
        reader.read_line(&aborted_context()).await.unwrap_err().code,
        FileErrorCode::Aborted
    );
    assert_eq!(reader.read_line(ctx()).await.unwrap().unwrap().text, "one");
    assert_eq!(reader.read_line(ctx()).await.unwrap().unwrap().text, "two");
    assert!(reader.read_line(ctx()).await.unwrap().is_none());
}

// ─── shell ───────────────────────────────────────────────────────────────────────────────────────

// "executes commands in cwd with env overrides"
#[tokio::test]
async fn executes_in_cwd_with_env_overrides() {
    let (_dir, root, env) = setup();
    let options = ShellExecOptions {
        env: HashMap::from([("NODE_ENV_TEST".to_owned(), "ok".to_owned())]),
        ..Default::default()
    };
    let (result, output) = collect(
        &env,
        "printf '%s' \"$NODE_ENV_TEST\" > cwd-marker.txt; printf '%s:%s' \"$PWD\" \"$NODE_ENV_TEST\"",
        options,
    )
    .await;
    assert_eq!(result.unwrap().exit_code, 0);
    assert_eq!(
        std::fs::read_to_string(join(&root, "cwd-marker.txt")).unwrap(),
        "ok"
    );
    assert_eq!(output, format!("{root}:ok"));
}

// "applies string shell environment overrides when %s"
#[tokio::test]
async fn shell_environment_overrides() {
    let cases: [(&str, Option<&str>, &str); 3] = [
        (
            "a missing override preserves the base value",
            None,
            "x:/stale/parent.jsonl",
        ),
        ("an empty override shadows the base value", Some(""), "x:"),
        (
            "a string override replaces the base value",
            Some("/sessions/current.jsonl"),
            "x:/sessions/current.jsonl",
        ),
    ];
    for (description, override_value, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let env = LocalEnv::new(LocalEnvOptions {
            cwd: dir.path().to_string_lossy().into_owned(),
            shell_env: HashMap::from([
                (
                    "PI_SESSION_FILE".to_owned(),
                    "/stale/parent.jsonl".to_owned(),
                ),
                ("PI_CODING_AGENT".to_owned(), "true".to_owned()),
                (
                    "PI_NODE_ENV_PRESERVED_TEST".to_owned(),
                    "preserved".to_owned(),
                ),
            ]),
            ..Default::default()
        });
        let mut options = ShellExecOptions::default();
        if let Some(value) = override_value {
            options
                .env
                .insert("PI_SESSION_FILE".to_owned(), value.to_owned());
        }
        let (result, output) = collect(
            &env,
            "printf '%s:%s|%s|%s' \"${PI_SESSION_FILE+x}\" \"${PI_SESSION_FILE-}\" \"$PI_CODING_AGENT\" \"$PI_NODE_ENV_PRESERVED_TEST\"",
            options,
        )
        .await;
        result.unwrap();
        assert_eq!(
            output,
            format!("{expected}|true|preserved"),
            "{description}"
        );
    }
}

// "can replace rather than inherit the default shell environment"
#[tokio::test]
async fn can_replace_rather_than_inherit_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    // HOME is inherited from the test process; it must not reach the command.
    let env = LocalEnv::new(LocalEnvOptions {
        cwd: dir.path().to_string_lossy().into_owned(),
        shell_env: HashMap::from([(
            "PI_NODE_ENV_CONFIGURED_TEST".to_owned(),
            "configured".to_owned(),
        )]),
        ..Default::default()
    });
    let options = ShellExecOptions {
        inherit_env: Some(false),
        env: HashMap::from([(
            "PI_NODE_ENV_EXPLICIT_TEST".to_owned(),
            "explicit".to_owned(),
        )]),
        ..Default::default()
    };
    let (result, output) = collect(
        &env,
        "printf '%s:%s:%s' \"${HOME-}\" \"${PI_NODE_ENV_CONFIGURED_TEST-}\" \"${PI_NODE_ENV_EXPLICIT_TEST-}\"",
        options,
    )
    .await;
    result.unwrap();
    assert_eq!(output, "::explicit");
}

// "cleanup terminates active shell processes"
#[tokio::test(flavor = "multi_thread")]
async fn cleanup_terminates_active_shell_processes() {
    let dir = tempfile::tempdir().unwrap();
    let env = Arc::new(LocalEnv::new(LocalEnvOptions::new(
        dir.path().to_string_lossy().into_owned(),
    )));
    let running = {
        let env = env.clone();
        tokio::spawn(async move {
            env.exec(
                &ShellCommand::from("touch started; sleep 60"),
                &ShellExecOptions::default(),
                background_context(),
            )
            .await
        })
    };
    for _ in 0..1000 {
        if env.exists("started", ctx()).await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Shell::cleanup(env.as_ref(), ctx()).await;
    let result = tokio::time::timeout(Duration::from_secs(3), running)
        .await
        .unwrap()
        .unwrap();
    assert!(result.is_ok());
}

// "streams combined stdout and stderr"
#[tokio::test]
async fn streams_combined_output() {
    let (_dir, _root, env) = setup();
    let (result, output) = collect(
        &env,
        "printf out; printf err >&2",
        ShellExecOptions::default(),
    )
    .await;
    assert_eq!(
        result.unwrap(),
        ShellExecResult {
            exit_code: 0,
            spill_path: None
        }
    );
    assert!(output.contains("out") && output.contains("err"));
}

// "decodes UTF-8 split across raw process chunks"
#[tokio::test]
async fn decodes_utf8_split_across_process_chunks() {
    let (_dir, _root, env) = setup();
    let (_, output) = collect(
        &env,
        "printf '\\360\\237'; sleep 0.1; printf '\\230\\200'",
        ShellExecOptions::default(),
    )
    .await;
    assert_eq!(output, "\u{1F600}");
}

// "reports a missing working directory before spawning"
#[tokio::test]
async fn reports_a_missing_working_directory() {
    let (_dir, root, _env) = setup();
    let env = LocalEnv::new(LocalEnvOptions::new(join(&root, "missing")));
    let error = env
        .exec(
            &ShellCommand::from("printf ok"),
            &ShellExecOptions::default(),
            ctx(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ExecutionErrorCode::SpawnError);
    assert!(error.message.contains("Working directory does not exist"));
}

// "returns non-zero command exit codes as successful execution results"; issue 8992 signal-killed mapping
#[tokio::test]
async fn exit_codes() {
    let (_dir, _root, env) = setup();
    let result = env
        .exec(
            &ShellCommand::from("exit 7"),
            &ShellExecOptions::default(),
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        result,
        ShellExecResult {
            exit_code: 7,
            spill_path: None
        }
    );
    // Regression test for https://github.com/earendil-works/pi/issues/8992
    let killed = env
        .exec(
            &ShellCommand::from("kill -9 $$"),
            &ShellExecOptions::default(),
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(killed.exit_code, 128 + 9);
}

// "returns timeout errors for commands exceeding the timeout", "rejects invalid timeouts before spawning"
#[tokio::test]
async fn timeouts() {
    let (_dir, _root, env) = setup();
    let options = ShellExecOptions {
        timeout_ms: Some(10),
        ..Default::default()
    };
    let error = env
        .exec(&ShellCommand::from("sleep 5"), &options, ctx())
        .await
        .unwrap_err();
    assert_eq!(error.code, ExecutionErrorCode::Timeout);
    for timeout_ms in [0u64, 2_147_484_000] {
        let options = ShellExecOptions {
            timeout_ms: Some(timeout_ms),
            ..Default::default()
        };
        let error = env
            .exec(&ShellCommand::from("touch spawned"), &options, ctx())
            .await
            .unwrap_err();
        assert_eq!(error.code, ExecutionErrorCode::Timeout);
        assert!(error.message.contains("Invalid timeout"));
    }
    assert!(!env.exists("spawned", ctx()).await.unwrap());
}

// "returns callback errors from exec stream handlers"
#[tokio::test]
async fn callback_errors() {
    let (_dir, _root, env) = setup();
    let options = ShellExecOptions {
        on_output: Some(Arc::new(|_, _, _| panic!("callback failed"))),
        ..Default::default()
    };
    let error = env
        .exec(&ShellCommand::from("printf out"), &options, ctx())
        .await
        .unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (ExecutionErrorCode::CallbackError, "callback failed")
    );
}

// "returns shell unavailable and spawn errors"
#[cfg(unix)]
#[tokio::test]
async fn shell_unavailable_and_spawn_errors() {
    let (_dir, root, _env) = setup();
    let missing = LocalEnv::new(LocalEnvOptions {
        shell_path: Some(join(&root, "missing-shell")),
        ..LocalEnvOptions::new(root.clone())
    });
    let error = missing
        .exec(
            &ShellCommand::from("printf ok"),
            &ShellExecOptions::default(),
            ctx(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ExecutionErrorCode::ShellUnavailable);

    let shell_path = join(&root, "not-executable-shell");
    std::fs::write(&shell_path, "not executable").unwrap();
    let broken = LocalEnv::new(LocalEnvOptions {
        shell_path: Some(shell_path),
        ..LocalEnvOptions::new(root.clone())
    });
    let error = broken
        .exec(
            &ShellCommand::from("printf ok"),
            &ShellExecOptions::default(),
            ctx(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ExecutionErrorCode::SpawnError);
}

// "returns an aborted result for pre-aborted and aborted commands"
#[tokio::test]
async fn aborted_commands() {
    let (_dir, _root, env) = setup();
    let error = env
        .exec(
            &ShellCommand::from("touch spawned"),
            &ShellExecOptions::default(),
            &aborted_context(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ExecutionErrorCode::Aborted);
    assert!(!env.exists("spawned", ctx()).await.unwrap());

    let (context, handle) = with_cancel(background_context());
    let command = ShellCommand::from("sleep 5");
    let options = ShellExecOptions::default();
    let running = env.exec(&command, &options, &context);
    let abort = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        handle.cancel("abort");
    };
    let (result, ()) = tokio::join!(running, abort);
    assert_eq!(result.unwrap_err().code, ExecutionErrorCode::Aborted);
}

// ─── spill ───────────────────────────────────────────────────────────────────────────────────────

fn spill(after_bytes: u64, after_lines: u64) -> Option<ShellSpillOptions> {
    Some(ShellSpillOptions {
        after_bytes,
        after_lines,
    })
}

fn forget_spill(path: &str) {
    let _ = std::fs::remove_dir_all(std::path::Path::new(path).parent().unwrap());
}

// "does not create a spill before output crosses its thresholds"
#[tokio::test]
async fn no_spill_below_thresholds() {
    let (_dir, _root, env) = setup();
    let options = ShellExecOptions {
        spill: spill(100, 10),
        ..Default::default()
    };
    let result = env
        .exec(&ShellCommand::from("printf short"), &options, ctx())
        .await
        .unwrap();
    assert!(result.spill_path.is_none());
}

// "preserves exact raw bytes in the spill while streaming decoded text"
#[tokio::test]
async fn spill_preserves_raw_bytes() {
    let (_dir, _root, env) = setup();
    let options = ShellExecOptions {
        spill: spill(1, 10),
        ..Default::default()
    };
    let (result, _) = collect(&env, "printf 'f\\200\\000o'", options).await;
    let path = result.unwrap().spill_path.unwrap();
    assert_eq!(
        env.read_binary_file(&path, ctx()).await.unwrap(),
        vec![0x66, 0x80, 0x00, 0x6f]
    );
    forget_spill(&path);
}

// "reports the spill of a command that times out"
#[tokio::test]
async fn timed_out_command_reports_its_spill() {
    let (_dir, _root, env) = setup();
    let options = ShellExecOptions {
        timeout_ms: Some(300),
        spill: spill(10, 10),
        ..Default::default()
    };
    let error = env
        .exec(
            &ShellCommand::from("printf 12345678901234567890; sleep 5"),
            &options,
            ctx(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ExecutionErrorCode::Timeout);
    let path = error.spill_path.unwrap();
    assert_eq!(
        env.read_text_file(&path, ctx()).await.unwrap(),
        "12345678901234567890"
    );
    forget_spill(&path);
}

// "fails rather than silently losing a requested spill" (TS overrides createTempFile; here the temp base is unusable)
#[tokio::test]
async fn failing_spill_is_an_error() {
    let (_dir, root, _env) = setup();
    let env = LocalEnv::new(LocalEnvOptions {
        temp_dir: Some(join(&root, "missing").into()),
        ..LocalEnvOptions::new(root.clone())
    });
    let options = ShellExecOptions {
        spill: spill(10, 10),
        ..Default::default()
    };
    let error = env
        .exec(
            &ShellCommand::from("printf 12345678901234567890"),
            &options,
            ctx(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ExecutionErrorCode::Unknown);
    assert!(error
        .message
        .contains("Failed to preserve complete shell output"));
}

// "preserves complete large output in the spill"
#[tokio::test]
async fn spill_preserves_large_output() {
    let (_dir, _root, env) = setup();
    let options = ShellExecOptions {
        spill: spill(10, 10),
        ..Default::default()
    };
    let result = env
        .exec(
            &ShellCommand::from("head -c 500000 /dev/zero | tr '\\0' x"),
            &options,
            ctx(),
        )
        .await
        .unwrap();
    let path = result.spill_path.unwrap();
    assert_eq!(
        env.read_text_file(&path, ctx()).await.unwrap().len(),
        500_000
    );
    forget_spill(&path);
}

// "streams every line and spills them all once output crosses its line threshold"
#[tokio::test]
async fn spill_on_line_threshold() {
    let (_dir, _root, env) = setup();
    let options = ShellExecOptions {
        spill: spill(1024 * 1024, 100),
        ..Default::default()
    };
    let (result, output) = collect(
        &env,
        "i=1; while [ $i -le 15000 ]; do echo line-$i; i=$((i+1)); done",
        options,
    )
    .await;
    let path = result.unwrap().spill_path.unwrap();
    let expected: String = (1..=15000).map(|index| format!("line-{index}\n")).collect();
    assert!(output == expected);
    let spilled = env.read_text_lines(&path, None, ctx()).await.unwrap();
    assert_eq!(spilled.len(), 15000);
    assert_eq!(spilled.last().unwrap(), "line-15000");
    forget_spill(&path);
}

// "keeps inherited stdio open past the exit grace period while a spill write is pending" (TS slows the spill
// stream with a mock; here a descendant that writes within the grace window must still be read and spilled)
#[tokio::test]
async fn descendant_output_inside_the_grace_window_is_spilled() {
    let (_dir, _root, env) = setup();
    let options = ShellExecOptions {
        spill: spill(10, 10),
        ..Default::default()
    };
    let command = "printf '%020d' 0 | tr 0 a; (sleep 0.03; printf '%01000d' 0 | tr 0 b) &";
    let (result, output) = collect(&env, command, options).await;
    let path = result.unwrap().spill_path.unwrap();
    assert_eq!(output.len(), 1020);
    assert_eq!(
        env.read_text_file(&path, ctx()).await.unwrap(),
        format!("{}{}", "a".repeat(20), "b".repeat(1000))
    );
    forget_spill(&path);
}

fn _assert_env_object_safe(_: &dyn ExecutionEnv) {}
