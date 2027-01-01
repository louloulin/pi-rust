//! Port of `test/differential.test.ts`: `RemoteExecutionEnv` (local daemon) against `LocalEnv` on random
//! file operation sequences, on devices, FIFOs and directories, and through the `read` and `bash` tools of
//! pi-durable.

mod support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use pi_chord::context::Context;
use pi_durable::env::{
    CreateDirOptions, ExecutionEnv, FileContent, FileError, FileInfo, FileSystem, LocalEnv,
    LocalEnvOptions, RemoveOptions, ShellCommand, ShellExecOptions,
};
use pi_durable::harness::output::OutputSkip;
use pi_durable::harness::tool::OutputWindow;
use pi_durable::harness::{ToolDiagnostic, ToolExecutionResult};
use pi_durable::tools::bash::bash;
use pi_durable::tools::read::read;
use pi_durable::tools::{
    BashToolOptions, DEFAULT_IMAGE_LIMITS, ImageModel, OutputSink, ReadToolInput, ReadToolOptions,
    ToolHost,
};
use serde_json::{Value, json};
use support::{context, fixture};

fn random(seed: u32) -> impl FnMut() -> f64 {
    let mut state = seed;
    move || {
        state = state.wrapping_add(0x6d2b79f5);
        let mut t = state;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        f64::from(t ^ (t >> 14)) / 4294967296.0
    }
}

const NAMES: [&str; 8] = [
    "a.txt",
    "b",
    "dir",
    "dir/c.txt",
    "dir/sub",
    "dir/sub/d.bin",
    "missing",
    "a.txt/x",
];

fn contents() -> Vec<FileContent> {
    vec![
        FileContent::Text(String::new()),
        FileContent::Text("hello\n".into()),
        FileContent::Text("\u{feff}bom\r\nline".into()),
        FileContent::Bytes(vec![0xe2, 0x82, 0x0a, 0xff, 0xef, 0xbb, 0xbf]),
        FileContent::Text("x".repeat(70_000)),
        // Crosses write chunks, read chunks and multi-byte characters split between them.
        FileContent::Text("\u{e9}".repeat(300_001)),
    ]
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn failure(error: &FileError) -> Value {
    json!({ "ok": false, "code": error.code.as_str() })
}

fn done(result: Result<(), FileError>) -> Value {
    match result {
        Ok(()) => json!({ "ok": true }),
        Err(error) => failure(&error),
    }
}

fn info(root: &str, info: &FileInfo) -> Value {
    json!({ "name": info.name, "path": info.path.replace(root, "<root>"), "kind": format!("{:?}", info.kind), "size": info.size })
}

fn wrap<T>(result: Result<T, FileError>, ok: impl FnOnce(T) -> Value) -> Value {
    match result {
        Ok(value) => json!({ "ok": true, "value": ok(value) }),
        Err(error) => failure(&error),
    }
}

#[derive(Debug)]
enum Op {
    Write(&'static str, usize),
    Append(&'static str, usize),
    ReadText(&'static str),
    ReadBinary(&'static str),
    ReadLines(&'static str, usize),
    FileInfo(&'static str),
    Exists(&'static str),
    ListDir(&'static str),
    CreateDir(&'static str, bool),
    Remove(&'static str, bool, bool),
    Rename(&'static str, &'static str),
    Truncate(&'static str, u64),
    Flush(&'static str),
    Canonical(&'static str),
    Reader(&'static str, bool, u64, usize),
}

fn random_op(next: &mut impl FnMut() -> f64) -> Op {
    let name = |next: &mut dyn FnMut() -> f64| NAMES[(next() * NAMES.len() as f64) as usize];
    let content = |next: &mut dyn FnMut() -> f64| (next() * 6.0) as usize;
    let flag = |next: &mut dyn FnMut() -> f64| next() < 0.5;
    let small = |next: &mut dyn FnMut() -> f64, limit: f64| (next() * limit) as u64;
    match (next() * 15.0) as usize {
        0 => Op::Write(name(next), content(next)),
        1 => Op::Append(name(next), content(next)),
        2 => Op::ReadText(name(next)),
        3 => Op::ReadBinary(name(next)),
        4 => Op::ReadLines(name(next), small(next, 4.0) as usize),
        5 => Op::FileInfo(name(next)),
        6 => Op::Exists(name(next)),
        7 => Op::ListDir(name(next)),
        8 => Op::CreateDir(name(next), flag(next)),
        9 => Op::Remove(name(next), flag(next), flag(next)),
        10 => Op::Rename(name(next), name(next)),
        11 => Op::Truncate(name(next), small(next, 10.0)),
        12 => Op::Flush(name(next)),
        13 => Op::Canonical(name(next)),
        _ => Op::Reader(
            name(next),
            flag(next),
            small(next, 8.0),
            small(next, 8.0) as usize,
        ),
    }
}

async fn run(env: &dyn ExecutionEnv, root: &str, op: &Op) -> Value {
    let ctx = context();
    let all = contents();
    match op {
        Op::Write(n, c) => done(env.write_file(n, all[*c].clone(), ctx).await),
        Op::Append(n, c) => done(env.append_file(n, all[*c].clone(), ctx).await),
        Op::ReadText(n) => wrap(env.read_text_file(n, ctx).await, Value::from),
        Op::ReadBinary(n) => wrap(env.read_binary_file(n, ctx).await, |bytes| {
            Value::from(hex(&bytes))
        }),
        Op::ReadLines(n, m) => wrap(env.read_text_lines(n, Some(*m), ctx).await, Value::from),
        Op::FileInfo(n) => wrap(env.file_info(n, ctx).await, |i| info(root, &i)),
        Op::Exists(n) => wrap(env.exists(n, ctx).await, Value::from),
        Op::ListDir(n) => wrap(env.list_dir(n, ctx).await, |mut entries| {
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            Value::Array(entries.iter().map(|i| info(root, i)).collect())
        }),
        Op::CreateDir(n, r) => done(
            env.create_dir(n, CreateDirOptions { recursive: *r }, ctx)
                .await,
        ),
        Op::Remove(n, r, f) => done(
            env.remove(
                n,
                RemoveOptions {
                    recursive: *r,
                    force: *f,
                },
                ctx,
            )
            .await,
        ),
        Op::Rename(a, b) => done(env.rename_file(a, b, ctx).await),
        Op::Truncate(n, size) => done(env.truncate_file(n, *size, ctx).await),
        Op::Flush(n) => done(env.flush_file(n, ctx).await),
        Op::Canonical(n) => wrap(env.canonical_path(n, ctx).await, |path| {
            Value::from(path.replace(root, "<root>"))
        }),
        Op::Reader(n, no_follow, offset, length) => {
            match env.open_binary_reader(n, *no_follow, ctx).await {
                Err(error) => failure(&error),
                Ok(reader) => {
                    let read = wrap(reader.read(*offset, *length, ctx).await, |bytes| {
                        Value::from(hex(&bytes))
                    });
                    let scan = wrap(reader.scan_lines(0, None, ctx).await, |s| {
                        json!([
                            s.newlines,
                            s.start,
                            s.end,
                            s.first_line_end,
                            s.last_line_start,
                            s.selected_bytes,
                            s.first_line_bytes
                        ])
                    });
                    reader.close(ctx).await;
                    json!([read, scan])
                }
            }
        }
    }
}

fn local_pair() -> (tempfile::TempDir, String, LocalEnv) {
    let dir = tempfile::Builder::new()
        .prefix("pi-env-local-")
        .tempdir()
        .unwrap();
    let root = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let env = LocalEnv::new(LocalEnvOptions::new(root.clone()));
    (dir, root, env)
}

// "gives the same results for random file operation sequences"
#[tokio::test(flavor = "multi_thread")]
async fn same_results_for_random_file_operation_sequences() {
    for seed in 1..=60u32 {
        let mut next = random(seed);
        let (_local_dir, local_root, local) = local_pair();
        let remote = fixture();
        let remote_root = std::fs::canonicalize(remote.dir.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        for step in 0..25 {
            let op = random_op(&mut next);
            let expected = run(&local, &local_root, &op).await;
            let actual = run(&remote.env, &remote_root, &op).await;
            assert_eq!(actual, expected, "seed {seed} step {step} {op:?}");
        }
        remote.connection.close();
    }
}

async fn special_results(env: &dyn ExecutionEnv, root: &str) -> Value {
    let ctx = context();
    let fifo = format!("{root}/fifo");
    let made = env
        .exec(
            &ShellCommand::Argv(vec!["mkfifo".into(), fifo.clone()]),
            &ShellExecOptions::default(),
            ctx,
        )
        .await
        .unwrap();
    assert_eq!(made.exit_code, 0, "mkfifo failed");
    env.create_dir("dir", CreateDirOptions::default(), ctx)
        .await
        .unwrap();
    // A writer for each blocking open of the FIFO.
    let write = |text: &str| {
        std::process::Command::new("sh")
            .args(["-c", "printf '%s' \"$1\" > \"$2\"", "sh", text, &fifo])
            .spawn()
            .unwrap()
    };
    let mut writer = write("fifo text\n");
    let fifo_text = env.read_text_file("fifo", ctx).await;
    writer.wait().unwrap();
    let mut writer = write("fifo bytes");
    let fifo_bytes = env.read_binary_file("fifo", ctx).await;
    writer.wait().unwrap();
    let mut writer = write("x");
    let fifo_lines = env.read_text_lines("fifo", None, ctx).await;
    writer.wait().unwrap();
    let (dir_opened, dir_line) = match env.open_text_line_reader("dir", ctx).await {
        Ok(mut reader) => {
            let line = reader.read_line(ctx).await;
            reader.close(ctx).await;
            (
                true,
                wrap(line, |line| json!(line.map(|l| (l.text, l.terminated)))),
            )
        }
        Err(_) => (false, Value::Null),
    };
    json!({
        "nullText": wrap(env.read_text_file("/dev/null", ctx).await, Value::from),
        "nullBytes": wrap(env.read_binary_file("/dev/null", ctx).await, |b| Value::from(hex(&b))),
        "nullLines": wrap(env.read_text_lines("/dev/null", None, ctx).await, Value::from),
        "fifoText": wrap(fifo_text, Value::from),
        "fifoBytes": wrap(fifo_bytes, |b| Value::from(hex(&b))),
        "fifoLines": wrap(fifo_lines, Value::from),
        "dirReaderOpened": dir_opened,
        "dirLine": dir_line,
        "dirText": wrap(env.read_text_file("dir", ctx).await, Value::from),
        "dirBytes": wrap(env.read_binary_file("dir", ctx).await, |b| Value::from(hex(&b))),
    })
}

// "reads devices, FIFOs and directories like Node"
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn reads_devices_fifos_and_directories_like_local() {
    let (_dir, local_root, local) = local_pair();
    let remote = fixture();
    let remote_root = std::fs::canonicalize(remote.dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let expected = special_results(&local, &local_root).await;
    let actual = special_results(&remote.env, &remote_root).await;
    assert_eq!(actual, expected);
    remote.connection.close();
}

#[cfg(target_os = "linux")]
async fn non_utf8_results(env: &dyn ExecutionEnv, root: String) -> Value {
    let ctx = context();
    let mut pages = Vec::new();
    if let Ok(mut reader) = env.open_dir_reader(".", ctx).await {
        loop {
            let page = reader.next(2, ctx).await;
            let finished = page.as_ref().map_or(true, |page| page.done);
            pages.push(wrap(page, |page| {
                let mut names: Vec<String> = page
                    .entries
                    .iter()
                    .map(|entry| info(&root, entry).to_string())
                    .collect();
                names.sort();
                json!({ "n": names.len(), "done": page.done })
            }));
            if finished {
                break;
            }
        }
        reader.close(ctx).await;
    }
    let list = wrap(env.list_dir(".", ctx).await, |mut entries| {
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Value::Array(entries.iter().map(|i| info(&root, i)).collect())
    });
    json!({ "list": list, "pages": pages })
}

// "lists names that are not UTF-8 like Node"
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn lists_names_that_are_not_utf8_like_local() {
    use std::os::unix::ffi::OsStrExt;
    let (_dir, local_root, local) = local_pair();
    let remote = fixture();
    let remote_root = std::fs::canonicalize(remote.dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    for root in [&local_root, &remote_root] {
        let names: [&[u8]; 5] = [
            &[0x62],
            &[0x61, 0xff],
            &[0xc3, 0xa9],
            &[0x61, 0xfe, 0x7a],
            &[0x7a],
        ];
        for name in names {
            let path = std::path::Path::new(root).join(std::ffi::OsStr::from_bytes(name));
            std::fs::write(path, "x").unwrap();
        }
    }
    let expected = non_utf8_results(&local, local_root.clone()).await;
    let actual = non_utf8_results(&remote.env, remote_root.clone()).await;
    assert_eq!(actual, expected);
    remote.connection.close();
}

/// The execution API of a tool call in the TypeScript test: the environment and what the tool streams.
struct ToolCall {
    env: Arc<dyn ExecutionEnv>,
    output: Arc<Mutex<String>>,
}

#[async_trait]
impl ToolHost for ToolCall {
    fn env(&self) -> Option<Arc<dyn ExecutionEnv>> {
        Some(self.env.clone())
    }

    fn output_sink(&self) -> OutputSink {
        let output = self.output.clone();
        Arc::new(move |text: &str, _: Option<OutputSkip>| {
            output.lock().unwrap().push_str(text);
            Ok(())
        })
    }

    fn retained_output(&self) -> pi_durable::Result<(String, bool)> {
        Ok((self.output.lock().unwrap().clone(), false))
    }

    fn diagnostic(&self, _: ToolDiagnostic) -> pi_durable::Result<()> {
        Ok(())
    }

    fn output_window(&self) -> Option<OutputWindow> {
        None
    }

    async fn image_model(&self, _: &Context) -> pi_durable::Result<ImageModel> {
        Ok(ImageModel {
            vision: true,
            limits: DEFAULT_IMAGE_LIMITS,
        })
    }
}

enum Tool {
    Read(ReadToolInput),
    Bash(&'static str),
}

/// A tool result, or the message of its error, with what it streamed, and the environment's root replaced.
async fn tool_outcome(env: Arc<dyn ExecutionEnv>, root: &str, tool: &Tool) -> Value {
    let call = ToolCall {
        env,
        output: Arc::new(Mutex::new(String::new())),
    };
    let ctx = context();
    let outcome: Result<ToolExecutionResult, String> = match tool {
        Tool::Read(input) => read(&call, input, &ReadToolOptions::default(), ctx)
            .await
            .map_err(|error| error.to_string()),
        Tool::Bash(command) => bash(&call, command, None, &BashToolOptions::default(), ctx)
            .await
            .map_err(|error| error.to_string()),
    };
    let value = match outcome {
        Ok(result) => json!({
            "result": {
                "output": result.output,
                "structuredOutput": result.structured_output,
                "isError": result.is_error,
                "details": result.details,
                "diagnostics": result.diagnostics,
            }
        }),
        Err(message) => json!({ "error": message }),
    };
    let streamed = call.output.lock().unwrap().clone();
    let mut value = value;
    value["output"] = Value::from(streamed);
    serde_json::from_str(&value.to_string().replace(root, "<root>")).unwrap()
}

// "gives the same read and bash tool results"
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn gives_the_same_read_and_bash_tool_results() {
    let (_dir, local_root, local) = local_pair();
    let remote = fixture();
    let remote_root = std::fs::canonicalize(remote.dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let files: [(&str, FileContent); 5] = [
        ("text.txt", FileContent::Text("one\ntwo\n\nthree".into())),
        ("big.txt", FileContent::Text("line\n".repeat(3000))),
        (
            "long.txt",
            FileContent::Text(format!("{}\nend", "\u{e9}".repeat(40_000))),
        ),
        ("bom.txt", FileContent::Text("\u{feff}hello".into())),
        (
            "bad.txt",
            FileContent::Bytes(vec![0x61, 0xe2, 0x82, 0x0a, 0x62]),
        ),
    ];
    for (path, content) in &files {
        local
            .write_file(path, content.clone(), context())
            .await
            .unwrap();
        remote
            .env
            .write_file(path, content.clone(), context())
            .await
            .unwrap();
    }
    let local: Arc<dyn ExecutionEnv> = Arc::new(local);
    let connection = remote.connection.clone();
    let remote: Arc<dyn ExecutionEnv> = Arc::new(remote.env);
    let read_of = |path: &str, offset: Option<f64>, limit: Option<f64>| {
        Tool::Read(ReadToolInput {
            path: path.to_owned(),
            offset,
            limit,
        })
    };
    let cases = [
        read_of("text.txt", None, None),
        read_of("text.txt", Some(2.0), Some(1.0)),
        read_of("big.txt", None, None),
        read_of("long.txt", None, None),
        read_of("bom.txt", None, None),
        read_of("bad.txt", None, None),
        read_of("missing.txt", None, None),
        Tool::Bash("cat text.txt; echo err >&2; exit 0"),
        Tool::Bash("exit 3"),
        Tool::Bash("printf 'a\\nb'; ls"),
    ];
    for (index, tool) in cases.iter().enumerate() {
        let expected = tool_outcome(local.clone(), &local_root, tool).await;
        let actual = tool_outcome(remote.clone(), &remote_root, tool).await;
        assert_eq!(actual, expected, "case {index}");
    }
    connection.close();
}
