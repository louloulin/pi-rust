//! Port of `test/remote.test.ts` plus basic file-system behaviour (the `pi-durable` env conformance suite runs in
//! `tests/conformance.rs` when available). The daemon runs as a child process over pipes; no network.

mod support;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pi_durable::env::{
    CreateDirOptions, ExecutionErrorCode, FileContent, FileErrorCode, FileKind, FileSystem,
    ListFilesOptions, RemoveOptions, Shell, ShellCommand, ShellExecOptions, ShellOutputWindow,
    TempFileOptions,
};
use pi_env::{
    Connection, ConnectionOptions, DaemonCommand, RemoteExecutionEnv, RemoteExecutionEnvOptions,
    RequestOptions, node_platform,
};
use serde_json::json;
use support::{DAEMON, aborted_context, context, fixture, old_daemon};

fn argv(parts: &[&str]) -> ShellCommand {
    ShellCommand::Argv(parts.iter().map(|part| (*part).to_owned()).collect())
}

// A window of output a caller keeps: only about that much is transferred, with exact counts.
#[tokio::test(flavor = "multi_thread")]
async fn transfers_only_about_a_window_of_output_a_caller_keeps_with_exact_counts() {
    let f = fixture();
    let total: u64 = 5_000_000;
    let delivered = Arc::new(AtomicU64::new(0));
    let skipped = Arc::new(AtomicU64::new(0));
    let tail = Arc::new(Mutex::new(String::new()));
    let options = ShellExecOptions {
        window: Some(ShellOutputWindow {
            max_bytes: 1000,
            max_lines: 20,
            min_interval_ms: 20,
            bytes_per_second: 1_000_000.0,
        }),
        on_output: Some({
            let (delivered, skipped, tail) = (delivered.clone(), skipped.clone(), tail.clone());
            Arc::new(move |text, _context, info| {
                delivered.fetch_add(text.len() as u64, Ordering::SeqCst);
                let mut tail = tail.lock().unwrap();
                if let Some(skip) = info.skipped {
                    skipped.fetch_add(skip.bytes, Ordering::SeqCst);
                    tail.clear();
                }
                tail.push_str(text);
            })
        }),
        ..Default::default()
    };
    let result = f
        .env
        .exec(
            &argv(&[
                "sh",
                "-c",
                &format!("yes 0123456789abcdef | head -c {total}"),
            ]),
            &options,
            context(),
        )
        .await
        .unwrap();
    assert_eq!(result.exit_code, 0);
    let (delivered, skipped) = (
        delivered.load(Ordering::SeqCst),
        skipped.load(Ordering::SeqCst),
    );
    assert_eq!(delivered + skipped, total);
    assert!(skipped > 0);
    assert!(delivered < total / 10);
    // After the last skip comes everything to the end, more than the window.
    let full: String =
        "0123456789abcdef\n".repeat((total as usize).div_ceil(17))[..total as usize].to_owned();
    let tail = tail.lock().unwrap();
    assert!(full.ends_with(tail.as_str()));
    assert!(tail.len() > 1000 || tail.matches('\n').count() > 20);
}

#[tokio::test(flavor = "multi_thread")]
async fn aborts_commands_cancelled_right_after_they_are_sent() {
    let f = fixture();
    let started = Instant::now();
    for attempt in 0..20u64 {
        let (ctx, controller) = aborted_context();
        let command = argv(&["sleep", "5"]);
        let defaults = ShellExecOptions::default();
        let running = f.env.exec(&command, &defaults, &ctx);
        let result = if attempt % 2 == 0 {
            controller.abort("test");
            running.await
        } else {
            let wait = Duration::from_millis(attempt % 5);
            let abort = async {
                tokio::time::sleep(wait).await;
                controller.abort("test");
            };
            tokio::join!(running, abort).0
        };
        assert_eq!(result.unwrap_err().code, ExecutionErrorCode::Aborted);
    }
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_the_remote_system_in_nodes_names() {
    let f = fixture();
    let info = f.connection.info().await.unwrap();
    let (platform, arch) = node_platform(&info.os, &info.arch);
    assert_eq!(
        platform,
        if cfg!(target_os = "macos") {
            "darwin"
        } else if cfg!(windows) {
            "win32"
        } else {
            "linux"
        }
    );
    assert_eq!(
        arch,
        if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "x64"
        }
    );
    assert_eq!(
        node_platform("windows", "aarch64"),
        ("win32".to_owned(), "arm64".to_owned())
    );
    assert_eq!(
        node_platform("macos", "x86_64"),
        ("darwin".to_owned(), "x64".to_owned())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn hello_reports_the_package_version() {
    let f = fixture();
    assert_eq!(f.connection.info().await.unwrap().version, "1.3.0");
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_list_files_as_not_supported_by_daemons_released_before_it() {
    let f = fixture();
    assert!(
        f.connection
            .info()
            .await
            .unwrap()
            .features
            .clone()
            .unwrap()
            .contains(&"listFiles".to_owned())
    );
    let connection = Connection::from_program(old_daemon());
    let old = RemoteExecutionEnv::new(RemoteExecutionEnvOptions {
        connection: connection.clone(),
        id: "pi-env:old".to_owned(),
        cwd: "/".to_owned(),
        shell_path: None,
        shell_env: Default::default(),
        watch: Default::default(),
    });
    let listed = old
        .list_files(".", &ListFilesOptions::default(), context())
        .await;
    assert_eq!(listed.unwrap_err().code, FileErrorCode::NotSupported);
    connection.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn cancels_a_listing_in_the_daemon() {
    let f = fixture();
    for dir in 0..100 {
        let path = f.cwd().join(format!("d{dir}"));
        std::fs::create_dir(&path).unwrap();
        for file in 0..100 {
            std::fs::write(path.join(format!("f{file}")), "").unwrap();
        }
    }
    // The cancel follows the request at once, bypassing the client's own abort check, so the daemon stops the walk.
    let controller = pi_chord::context::AbortController::new();
    controller.abort("test");
    let cancelled = f
        .connection
        .request(
            "listFiles",
            json!({ "path": f.cwd().to_string_lossy() }),
            RequestOptions {
                signal: Some(controller.signal()),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(cancelled.unwrap_err().code, "aborted");
    let listed = f
        .env
        .list_files(".", &ListFilesOptions::default(), context())
        .await
        .unwrap();
    assert_eq!((listed.entries.len(), listed.truncated), (10_100, false));
    let bounded = f
        .env
        .list_files(
            ".",
            &ListFilesOptions {
                max_entries: Some(5000),
                ..Default::default()
            },
            context(),
        )
        .await
        .unwrap();
    assert_eq!((bounded.entries.len(), bounded.truncated), (5000, true));
}

#[tokio::test(flavor = "multi_thread")]
async fn times_out_a_command_that_produces_no_output() {
    let f = fixture();
    let started = Instant::now();
    let result = f
        .env
        .exec(
            &argv(&["sleep", "5"]),
            &ShellExecOptions {
                timeout_ms: Some(300),
                ..Default::default()
            },
            context(),
        )
        .await;
    assert_eq!(result.unwrap_err().code, ExecutionErrorCode::Timeout);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test(flavor = "multi_thread")]
async fn fails_requests_on_handles_of_a_lost_connection_instead_of_reaching_the_new_daemon() {
    let f = fixture();
    f.env
        .write_file("a.txt", "AAA".into(), context())
        .await
        .unwrap();
    f.env
        .write_file("b.txt", "BBB".into(), context())
        .await
        .unwrap();
    let a = f
        .env
        .open_binary_reader("a.txt", false, context())
        .await
        .unwrap();
    let pid = f.connection.info().await.unwrap().pid;
    std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The new daemon numbers its handles from 1 again.
    let b = f
        .env
        .open_binary_reader("b.txt", false, context())
        .await
        .unwrap();
    assert_ne!(f.connection.info().await.unwrap().pid, pid);
    let stale = a.read(0, 3, context()).await;
    assert_eq!(stale.unwrap_err().code, FileErrorCode::Unknown);
    assert_eq!(b.read(0, 3, context()).await.unwrap(), b"BBB");
    a.close(context()).await;
    b.close(context()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn computes_the_command_at_each_start_and_retries_a_start_that_failed() {
    let dir = tempfile::tempdir().unwrap();
    let starts = Arc::new(AtomicU64::new(0));
    let counter = starts.clone();
    let connection = Connection::new(ConnectionOptions {
        command: DaemonCommand::Dynamic(Arc::new(move || {
            let counter = counter.clone();
            Box::pin(async move {
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err("ssh gpu-box failed: Network is unreachable".to_owned());
                }
                Ok(vec![DAEMON.to_owned()])
            })
        })),
        on_log: None,
    });
    let env = RemoteExecutionEnv::new(RemoteExecutionEnvOptions {
        connection: connection.clone(),
        id: "pi-env:test".to_owned(),
        cwd: dir.path().to_string_lossy().into_owned(),
        shell_path: None,
        shell_env: Default::default(),
        watch: Default::default(),
    });
    let offline = env
        .read_text_file("missing.txt", context())
        .await
        .unwrap_err();
    assert_eq!(
        (offline.code, offline.message.as_str()),
        (
            FileErrorCode::Unknown,
            "ssh gpu-box failed: Network is unreachable"
        )
    );
    let command = env
        .exec(
            &argv(&["sh", "-c", "exit 0"]),
            &ShellExecOptions::default(),
            context(),
        )
        .await
        .unwrap();
    assert_eq!(command.exit_code, 0);
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    connection.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_and_reads_files_larger_than_one_transfer_chunk_in_order() {
    let f = fixture();
    let content: Vec<u8> = (0..3_500_017u64)
        .map(|index| ((index * 7919) % 251) as u8)
        .collect();
    f.env
        .write_file("big.bin", FileContent::Bytes(content.clone()), context())
        .await
        .unwrap();
    f.env
        .append_file("big.bin", FileContent::Bytes(content.clone()), context())
        .await
        .unwrap();
    let read = f.env.read_binary_file("big.bin", context()).await.unwrap();
    assert_eq!(read.len(), content.len() * 2);
    assert!(read[..content.len()] == content[..]);
    assert!(read[content.len()..] == content[..]);
    let reader = f
        .env
        .open_binary_reader("big.bin", false, context())
        .await
        .unwrap();
    let range = reader.read(1_000_003, 2_000_000, context()).await.unwrap();
    reader.close(context()).await;
    assert!(range[..] == read[1_000_003..3_000_003]);
}

#[tokio::test(flavor = "multi_thread")]
async fn basic_file_operations_follow_node_semantics() {
    let f = fixture();
    let ctx = context();
    let env = &f.env;
    // Missing parents are created by writes; text round trips with its byte-order mark kept.
    env.write_file("a/b/c.txt", "\u{feff}line1\nline2".into(), ctx)
        .await
        .unwrap();
    assert_eq!(
        env.read_text_file("a/b/c.txt", ctx).await.unwrap(),
        "\u{feff}line1\nline2"
    );
    assert_eq!(
        env.read_text_lines("a/b/c.txt", None, ctx).await.unwrap(),
        vec!["line1", "line2"]
    );
    assert_eq!(
        env.read_text_lines("a/b/c.txt", Some(1), ctx)
            .await
            .unwrap(),
        vec!["line1"]
    );
    env.append_file("a/b/c.txt", "!\n".into(), ctx)
        .await
        .unwrap();
    assert_eq!(
        env.read_text_lines("a/b/c.txt", None, ctx).await.unwrap(),
        vec!["line1", "line2!"]
    );
    // Errors map to FileError codes.
    assert_eq!(
        env.read_text_file("missing", ctx).await.unwrap_err().code,
        FileErrorCode::NotFound
    );
    assert_eq!(
        env.read_text_file("a", ctx).await.unwrap_err().code,
        FileErrorCode::IsDirectory
    );
    assert_eq!(
        env.list_dir("a/b/c.txt", ctx).await.unwrap_err().code,
        FileErrorCode::NotDirectory
    );
    assert!(!env.exists("missing", ctx).await.unwrap());
    assert!(env.exists("a/b", ctx).await.unwrap());
    // Info, listing in byte order, rename, truncate, remove.
    env.write_file("z.txt", "z".into(), ctx).await.unwrap();
    env.write_file("B.txt", "bb".into(), ctx).await.unwrap();
    let names: Vec<String> = env
        .list_dir(".", ctx)
        .await
        .unwrap()
        .into_iter()
        .map(|info| info.name)
        .collect();
    assert_eq!(names, vec!["B.txt", "a", "z.txt"]);
    let info = env.file_info("B.txt", ctx).await.unwrap();
    assert_eq!(
        (info.kind, info.size, info.name.as_str()),
        (FileKind::File, 2, "B.txt")
    );
    env.rename_file("B.txt", "C.txt", ctx).await.unwrap();
    env.truncate_file("C.txt", 1, ctx).await.unwrap();
    assert_eq!(env.read_text_file("C.txt", ctx).await.unwrap(), "b");
    env.flush_file("C.txt", ctx).await.unwrap();
    assert_eq!(
        env.remove("a", RemoveOptions::default(), ctx)
            .await
            .unwrap_err()
            .code,
        FileErrorCode::Unknown
    );
    env.remove(
        "a",
        RemoveOptions {
            recursive: true,
            force: false,
        },
        ctx,
    )
    .await
    .unwrap();
    env.remove(
        "a",
        RemoveOptions {
            recursive: true,
            force: true,
        },
        ctx,
    )
    .await
    .unwrap();
    assert_eq!(
        env.remove("a", RemoveOptions::default(), ctx)
            .await
            .unwrap_err()
            .code,
        FileErrorCode::NotFound
    );
    env.create_dir("x/y", CreateDirOptions { recursive: true }, ctx)
        .await
        .unwrap();
    // Directory reader pages.
    for name in ["x/1", "x/2", "x/3"] {
        env.write_file(name, "".into(), ctx).await.unwrap();
    }
    let mut reader = env.open_dir_reader("x", ctx).await.unwrap();
    let mut seen = 0;
    loop {
        let page = reader.next(2, ctx).await.unwrap();
        seen += page.entries.len();
        if page.done {
            break;
        }
    }
    reader.close(ctx).await;
    assert_eq!(seen, 4);
    // Temp files and paths.
    let temp = env
        .create_temp_file(
            &TempFileOptions {
                prefix: Some("p-".into()),
                suffix: Some(".s".into()),
            },
            ctx,
        )
        .await
        .unwrap();
    assert!(temp.contains("/p-") && temp.ends_with(".s"));
    assert!(env.exists(&temp, ctx).await.unwrap());
    assert_eq!(
        env.join_path(&["a".into(), "../b".into()], ctx)
            .await
            .unwrap(),
        "b"
    );
    let home = env.absolute_path("~", ctx).await.unwrap();
    assert!(home.starts_with('/'));
    assert_eq!(
        env.absolute_path("file:///tmp/x%20y", ctx).await.unwrap(),
        "/tmp/x y"
    );
    let canonical = env.canonical_path(".", ctx).await.unwrap();
    assert_eq!(
        std::fs::canonicalize(f.cwd()).unwrap().to_string_lossy(),
        canonical
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn scan_lines_and_exec_output_and_exit_codes() {
    let f = fixture();
    let ctx = context();
    f.env
        .write_file("t.txt", "one\ntwo\nthree\n".into(), ctx)
        .await
        .unwrap();
    let reader = f.env.open_binary_reader("t.txt", false, ctx).await.unwrap();
    let scan = reader.scan_lines(1, Some(2), ctx).await.unwrap();
    assert_eq!(
        (scan.newlines, scan.start, scan.end, scan.selected_bytes),
        (3, 4, 7, 3)
    );
    assert_eq!(reader.info(ctx).await.unwrap().size, 14);
    reader.close(ctx).await;
    assert_eq!(
        reader.read(0, 1, ctx).await.unwrap_err().code,
        FileErrorCode::Invalid
    );

    let out = Arc::new(Mutex::new(String::new()));
    let sink = out.clone();
    let options = ShellExecOptions {
        on_output: Some(Arc::new(move |text, _, _| {
            sink.lock().unwrap().push_str(text)
        })),
        env: [("PI_ENV_TEST".to_owned(), "yes".to_owned())].into(),
        ..Default::default()
    };
    let result = f
        .env
        .exec(&"echo $PI_ENV_TEST; pwd; exit 3".into(), &options, ctx)
        .await
        .unwrap();
    assert_eq!(result.exit_code, 3);
    let text = out.lock().unwrap().clone();
    assert!(text.starts_with("yes\n"), "{text}");
    let cwd = std::fs::canonicalize(f.cwd()).unwrap();
    assert!(text.contains(&*cwd.to_string_lossy()) || text.contains(&*f.cwd().to_string_lossy()));
    // A panicking output callback is a callback_error.
    let options = ShellExecOptions {
        on_output: Some(Arc::new(|_, _, _| panic!("boom"))),
        ..Default::default()
    };
    let failed = f
        .env
        .exec(&"echo hi; sleep 1".into(), &options, ctx)
        .await
        .unwrap_err();
    assert_eq!(
        (failed.code, failed.message.as_str()),
        (ExecutionErrorCode::CallbackError, "boom")
    );
    // Invalid timeouts and a missing working directory.
    let invalid = ShellExecOptions {
        timeout_ms: Some(0),
        ..Default::default()
    };
    assert_eq!(
        f.env
            .exec(&"true".into(), &invalid, ctx)
            .await
            .unwrap_err()
            .code,
        ExecutionErrorCode::Timeout
    );
    let missing = ShellExecOptions {
        cwd: Some("nowhere".into()),
        ..Default::default()
    };
    assert_eq!(
        f.env
            .exec(&"true".into(), &missing, ctx)
            .await
            .unwrap_err()
            .code,
        ExecutionErrorCode::SpawnError
    );
}

// The daemon runs the watcher next to the files; a change reaches the callback and `close` stops it.
#[tokio::test(flavor = "multi_thread")]
async fn watches_files_through_the_daemon() {
    use pi_durable::env::{WatchChange, WatchTarget};
    let f = fixture();
    let seen: Arc<Mutex<Vec<WatchChange>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let target = WatchTarget {
        path: ".".to_owned(),
        recursive: true,
        exclude: None,
    };
    let watcher = f
        .env
        .watch(
            &[target],
            Arc::new(move |change| sink.lock().unwrap().push(change)),
            context(),
        )
        .await
        .unwrap();
    f.env
        .write_file("watched.txt", "x".into(), context())
        .await
        .unwrap();
    let mut found = false;
    for _ in 0..100 {
        found = seen.lock().unwrap().iter().any(|change| match change {
            WatchChange::Paths(paths) => paths.iter().any(|path| {
                path.ends_with("watched.txt") || path.ends_with(f.cwd().to_str().unwrap())
            }),
            _ => false,
        });
        if found {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    watcher.close(context()).await;
    assert!(found, "{:?}", seen.lock().unwrap());
    let count = seen.lock().unwrap().len();
    f.env
        .write_file("after-close.txt", "x".into(), context())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(seen.lock().unwrap().len(), count);
}
