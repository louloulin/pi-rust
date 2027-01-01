//! Port of `src/testing/env-conformance.ts`: the backend-independent `ExecutionEnv` suite.
//!
//! Cases keep their TS names. A failed expectation panics. Not expressible with Rust types and so
//! dropped: reads with a negative or fractional offset/length (`invalid`), `listFiles` with a negative
//! `maxEntries` or fractional `timeoutMs`. Windowed-exec checks are kept as is.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::future::BoxFuture;
use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::context::{background_context, with_cancel, Context};

use crate::env::{
    CreateDirOptions, ExecutionEnv, ExecutionError, FileErrorCode, FileInfo, FileKind,
    ListFilesOptions, OutputStream, RemoveOptions, ShellCommand, ShellExecOptions, ShellExecResult,
    ShellOutputWindow, WatchChange, WatchExclude, WatchTarget,
};

/// The callback a provider invokes exactly once with a fresh environment.
pub type UseEnv = Box<dyn FnOnce(Arc<dyn ExecutionEnv>) -> BoxFuture<'static, ()> + Send>;

/// Calls `use_env` once with an environment whose `cwd` is a fresh, empty, writable directory, then cleans up.
#[async_trait]
pub trait EnvProvider: Send + Sync {
    async fn with_env(&self, use_env: UseEnv);
}

pub struct EnvConformanceOptions {
    pub provider: Arc<dyn EnvProvider>,
    /// Program and flag that run a POSIX shell script from the next argument; default `["sh", "-c"]`.
    pub shell: Vec<String>,
    /// Whether the shell's `ln -s` creates symbolic links; default true.
    pub symlinks: bool,
    /// Whether the environment implements `list_files`, which the suite then checks; default false.
    pub list_files: bool,
}

impl EnvConformanceOptions {
    pub fn new(provider: Arc<dyn EnvProvider>) -> Self {
        EnvConformanceOptions {
            provider,
            shell: vec!["sh".to_owned(), "-c".to_owned()],
            symlinks: true,
            list_files: false,
        }
    }
}

type CaseFn = Box<dyn Fn(Arc<dyn ExecutionEnv>) -> BoxFuture<'static, ()> + Send + Sync>;

pub struct EnvConformanceCase {
    pub name: &'static str,
    /// Cases that wait for an environment's watch latency need longer than a test runner's default timeout.
    pub timeout_ms: Option<u64>,
    run: CaseFn,
}

impl EnvConformanceCase {
    pub fn run(&self, env: Arc<dyn ExecutionEnv>) -> BoxFuture<'static, ()> {
        (self.run)(env)
    }
}

/// Run every case, each against a fresh environment from the provider. Panics, naming the case, on the
/// first failure.
pub async fn run_env_conformance(options: &EnvConformanceOptions) {
    for case in env_conformance_cases(options) {
        let name = case.name;
        let run = case.run;
        let outcome =
            std::panic::AssertUnwindSafe(options.provider.with_env(Box::new(move |env| run(env))))
                .catch_unwind()
                .await;
        if let Err(panic) = outcome {
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
                .unwrap_or_else(|| "non-string panic".to_owned());
            panic!("env conformance case failed: {name}: {message}");
        }
    }
}

type Env = Arc<dyn ExecutionEnv>;

fn ctx() -> &'static Context {
    background_context()
}

fn aborted_context() -> Context {
    let (context, handle) = with_cancel(background_context());
    handle.cancel("aborted");
    context
}

fn ok<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("unexpected error: {error:?}"),
    }
}

fn code<T>(result: &Result<T, crate::env::FileError>) -> Option<FileErrorCode> {
    result.as_ref().err().map(|error| error.code)
}

fn exec_code<T>(result: &Result<T, ExecutionError>) -> Option<crate::env::ExecutionErrorCode> {
    result.as_ref().err().map(|error| error.code)
}

async fn write(env: &Env, path: &str, content: &str) {
    ok(env.write_file(path, content.into(), ctx()).await);
}

async fn mkdir(env: &Env, path: &str) {
    ok(env
        .create_dir(path, CreateDirOptions::default(), ctx())
        .await);
}

async fn read_all(env: &Env, path: &str, max_entries: usize) -> (Vec<Vec<FileInfo>>, bool) {
    let mut reader = ok(env.open_dir_reader(path, ctx()).await);
    let mut pages = Vec::new();
    for _ in 0..1000 {
        let next = ok(reader.next(max_entries, ctx()).await);
        pages.push(next.entries);
        if next.done {
            reader.close(ctx()).await;
            return (pages, true);
        }
    }
    reader.close(ctx()).await;
    (pages, false)
}

/// A listing as `<kind letter> <path>` lines (`f`, `d`, `l`), with its truncation.
async fn listed(env: &Env, path: &str, options: &ListFilesOptions) -> (Vec<String>, bool) {
    let listing = ok(env.list_files(path, options, ctx()).await);
    let entries = listing
        .entries
        .iter()
        .map(|entry| {
            let letter = match entry.kind {
                FileKind::File => "f",
                FileKind::Directory => "d",
                FileKind::Symlink => "l",
            };
            format!("{letter} {}", entry.path)
        })
        .collect();
    (entries, listing.truncated)
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// Whether a change reports `path`: an overflow, or a reported path at or above it.
fn covers(change: &WatchChange, path: &str) -> bool {
    match change {
        WatchChange::Overflow => true,
        WatchChange::Paths(paths) => paths.iter().any(|reported| {
            path == reported
                || path.starts_with(&format!("{reported}/"))
                || path.starts_with(&format!("{reported}\\"))
        }),
        WatchChange::Error(_) => false,
    }
}

struct Watching {
    env: Env,
    changes: Arc<Mutex<Vec<WatchChange>>>,
}

impl Watching {
    async fn absolute(&self, path: &str) -> String {
        ok(self.env.absolute_path(path, ctx()).await)
    }

    /// Wait up to three seconds for a change, after `change` ran, that reports `path`.
    async fn expect_change<F: std::future::Future<Output = ()>>(&self, path: &str, change: F) {
        let target = self.absolute(path).await;
        let from = self.changes.lock().len();
        change.await;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            {
                let changes = self.changes.lock();
                if changes[from..].iter().any(|entry| covers(entry, &target)) {
                    return;
                }
                if Instant::now() > deadline {
                    panic!("No change reported {target}; got {:?}", &changes[from..]);
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

async fn watching<F, Fut>(env: &Env, targets: Vec<WatchTarget>, run: F)
where
    F: FnOnce(Watching) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let changes: Arc<Mutex<Vec<WatchChange>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = changes.clone();
    let watcher = ok(env
        .watch(
            &targets,
            Arc::new(move |change| sink.lock().push(change)),
            ctx(),
        )
        .await);
    run(Watching {
        env: env.clone(),
        changes,
    })
    .await;
    watcher.close(ctx()).await;
}

fn shell_argv(shell: &[String], rest: &[&str]) -> ShellCommand {
    let mut argv = shell.to_vec();
    argv.extend(rest.iter().map(|item| (*item).to_owned()));
    ShellCommand::Argv(argv)
}

struct Collected {
    result: Result<ShellExecResult, ExecutionError>,
    stdout: String,
    stderr: String,
}

async fn exec_collect(env: &Env, command: ShellCommand, cwd: Option<&str>) -> Collected {
    let output: Arc<Mutex<(String, String)>> = Arc::new(Mutex::new((String::new(), String::new())));
    let sink = output.clone();
    let options = ShellExecOptions {
        cwd: cwd.map(str::to_owned),
        on_output: Some(Arc::new(move |text, _context, info| {
            let mut output = sink.lock();
            match info.stream {
                OutputStream::Stdout => output.0.push_str(text),
                OutputStream::Stderr => output.1.push_str(text),
            }
        })),
        ..Default::default()
    };
    let result = env.exec(&command, &options, ctx()).await;
    let (stdout, stderr) = output.lock().clone();
    Collected {
        result,
        stdout,
        stderr,
    }
}

macro_rules! add {
    ($cases:expr, $shell:expr, $name:expr, $timeout:expr, |$env:ident, $sh:ident| $body:block) => {{
        let shell: Arc<Vec<String>> = $shell.clone();
        $cases.push(EnvConformanceCase {
            name: $name,
            timeout_ms: $timeout,
            run: Box::new(move |$env: Env| {
                #[allow(unused_variables)]
                let $sh = shell.clone();
                async move $body.boxed()
            }),
        });
    }};
}

/// Creates the cases for an `ExecutionEnv`; see [`EnvConformanceOptions`].
pub fn env_conformance_cases(options: &EnvConformanceOptions) -> Vec<EnvConformanceCase> {
    let shell = Arc::new(options.shell.clone());
    let symlinks = options.symlinks;
    let list_files = options.list_files;
    // Watch cases wait up to three seconds per step.
    let watch_timeout = Some(30_000);
    let mut cases: Vec<EnvConformanceCase> = Vec::new();

    add!(
        cases,
        shell,
        "binary reader reads byte ranges of the opened file",
        None,
        |env, sh| {
            write(&env, "data.txt", "hello world").await;
            let reader = ok(env.open_binary_reader("data.txt", false, ctx()).await);
            let info = ok(reader.info(ctx()).await);
            assert_eq!(
                (info.name.as_str(), info.kind, info.size),
                ("data.txt", FileKind::File, 11)
            );
            assert_eq!(ok(reader.read(0, 5, ctx()).await), b"hello");
            assert_eq!(ok(reader.read(6, 100, ctx()).await), b"world");
            assert_eq!(ok(reader.read(11, 4, ctx()).await).len(), 0);
            assert_eq!(ok(reader.read(50, 1, ctx()).await).len(), 0);
            assert_eq!(ok(reader.read(3, 0, ctx()).await).len(), 0);
            assert_eq!(
                code(&reader.read(0, 1, &aborted_context()).await),
                Some(FileErrorCode::Aborted)
            );
            reader.close(ctx()).await;
            reader.close(ctx()).await;
            assert_eq!(
                code(&reader.read(0, 1, ctx()).await),
                Some(FileErrorCode::Invalid)
            );
            assert_eq!(
                code(&reader.info(ctx()).await),
                Some(FileErrorCode::Invalid)
            );
        }
    );

    add!(
        cases,
        shell,
        "binary reader scans lines like decoding the whole file",
        None,
        |env, sh| {
            // A byte-order mark, an invalid sequence before a newline, an empty line, a later U+FEFF, and no final newline.
            let bytes: Vec<u8> = vec![
                0xef, 0xbb, 0xbf, 0x61, 0x0a, 0xe2, 0x82, 0x0a, 0x0a, 0xef, 0xbb, 0xbf, 0x62, 0x0a,
                0xc3, 0xa9,
            ];
            ok(env
                .write_file("lines.txt", bytes.clone().into(), ctx())
                .await);
            let decoded = decode_whole(&bytes);
            let lines: Vec<&str> = decoded.split('\n').collect();
            let reader = ok(env.open_binary_reader("lines.txt", false, ctx()).await);
            let ranges: [(u64, Option<u64>); 6] = [
                (0, None),
                (0, Some(1)),
                (1, Some(3)),
                (2, Some(3)),
                (3, None),
                (4, Some(9)),
            ];
            for (start_line, end_line) in ranges {
                let scan = ok(reader.scan_lines(start_line, end_line, ctx()).await);
                let end = end_line.map_or(lines.len(), |end| (end as usize).min(lines.len()));
                let selected = if (start_line as usize) < lines.len() {
                    lines[start_line as usize..end].to_vec()
                } else {
                    Vec::new()
                };
                let joined = selected.join("\n");
                let range = |from: u64, to: u64| {
                    let slice = &bytes[from as usize..to as usize];
                    // `ignoreBOM: from > 0`: only a range starting at 0 drops a leading mark.
                    if from > 0 {
                        String::from_utf8_lossy(slice).into_owned()
                    } else {
                        decode_whole(slice)
                    }
                };
                assert_eq!(scan.newlines as usize, lines.len() - 1);
                assert_eq!(range(scan.start, scan.end), joined);
                assert_eq!(scan.selected_bytes as usize, joined.len());
                assert_eq!(
                    range(scan.start, scan.first_line_end),
                    lines[start_line as usize]
                );
                assert_eq!(
                    scan.first_line_bytes as usize,
                    lines[start_line as usize].len()
                );
            }
            let scan = ok(reader.scan_lines(9, None, ctx()).await);
            assert_eq!(
                (scan.start, scan.end, scan.selected_bytes),
                (bytes.len() as u64, bytes.len() as u64, 0)
            );
            assert_eq!(
                code(&reader.scan_lines(2, Some(2), ctx()).await),
                Some(FileErrorCode::Invalid)
            );
            reader.close(ctx()).await;
        }
    );

    add!(
        cases,
        shell,
        "binary reader keeps reading the file it opened after a rename",
        None,
        |env, sh| {
            write(&env, "a.txt", "one").await;
            let reader = ok(env.open_binary_reader("a.txt", false, ctx()).await);
            ok(env.rename_file("a.txt", "b.txt", ctx()).await);
            write(&env, "a.txt", "two").await;
            assert_eq!(ok(reader.read(0, 10, ctx()).await), b"one");
            reader.close(ctx()).await;
        }
    );

    add!(
        cases,
        shell,
        "binary reader refuses directories, missing files and aborted opens",
        None,
        |env, sh| {
            mkdir(&env, "dir").await;
            write(&env, "file.txt", "x").await;
            assert_eq!(
                code(&env.open_binary_reader("dir", false, ctx()).await),
                Some(FileErrorCode::IsDirectory)
            );
            assert_eq!(
                code(&env.open_binary_reader("missing.txt", false, ctx()).await),
                Some(FileErrorCode::NotFound)
            );
            assert_eq!(
                code(
                    &env.open_binary_reader("file.txt", false, &aborted_context())
                        .await
                ),
                Some(FileErrorCode::Aborted)
            );
        }
    );

    add!(
        cases,
        shell,
        "directory reader pages every entry exactly once",
        None,
        |env, sh| {
            let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
            for name in names {
                write(&env, name, name).await;
            }
            mkdir(&env, "sub").await;
            let (pages, done) = read_all(&env, ".", 2).await;
            assert!(done, "directory reader reached the end");
            for page in &pages {
                assert!(page.len() <= 2, "page within maxEntries");
            }
            let entries: Vec<FileInfo> = pages.into_iter().flatten().collect();
            let mut found: Vec<String> = entries.iter().map(|entry| entry.name.clone()).collect();
            found.sort();
            let mut expected = strings(&names);
            expected.push("sub".to_owned());
            expected.sort();
            assert_eq!(found, expected);
            assert_eq!(
                entries
                    .iter()
                    .find(|entry| entry.name == "sub")
                    .unwrap()
                    .kind,
                FileKind::Directory
            );
            let a = entries.iter().find(|entry| entry.name == "a.txt").unwrap();
            assert_eq!((a.kind, a.size), (FileKind::File, 5));
        }
    );

    add!(
        cases,
        shell,
        "directory reader reports the end and refuses use after close",
        None,
        |env, sh| {
            mkdir(&env, "empty").await;
            let mut reader = ok(env.open_dir_reader("empty", ctx()).await);
            for _ in 0..2 {
                let page = ok(reader.next(10, ctx()).await);
                assert!(page.entries.is_empty() && page.done);
            }
            assert_eq!(
                code(&reader.next(0, ctx()).await),
                Some(FileErrorCode::Invalid)
            );
            assert_eq!(
                code(&reader.next(1, &aborted_context()).await),
                Some(FileErrorCode::Aborted)
            );
            reader.close(ctx()).await;
            reader.close(ctx()).await;
            assert_eq!(
                code(&reader.next(1, ctx()).await),
                Some(FileErrorCode::Invalid)
            );
        }
    );

    add!(
        cases,
        shell,
        "directory reader refuses missing paths and files",
        None,
        |env, sh| {
            write(&env, "file.txt", "x").await;
            assert_eq!(
                code(&env.open_dir_reader("missing", ctx()).await),
                Some(FileErrorCode::NotFound)
            );
            assert_eq!(
                code(&env.open_dir_reader("file.txt", ctx()).await),
                Some(FileErrorCode::NotDirectory)
            );
            assert_eq!(
                code(&env.open_dir_reader(".", &aborted_context()).await),
                Some(FileErrorCode::Aborted)
            );
        }
    );

    add!(
        cases,
        shell,
        "directory reader skips entries removed during enumeration",
        None,
        |env, sh| {
            mkdir(&env, "dir").await;
            for name in ["x", "y", "z"] {
                write(&env, &format!("dir/{name}"), name).await;
            }
            let mut reader = ok(env.open_dir_reader("dir", ctx()).await);
            for name in ["x", "y", "z"] {
                ok(env
                    .remove(&format!("dir/{name}"), RemoveOptions::default(), ctx())
                    .await);
            }
            let mut entries = Vec::new();
            for _ in 0..10 {
                let next = ok(reader.next(10, ctx()).await);
                entries.extend(next.entries);
                if next.done {
                    break;
                }
            }
            assert!(entries.is_empty());
            reader.close(ctx()).await;
        }
    );

    add!(
        cases,
        shell,
        "watch reports a missing file's creation, changes, replacement and removal",
        watch_timeout,
        |env, sh| {
            watching(&env, vec![target("AGENTS.md")], |w| async move {
                let env = w.env.clone();
                w.expect_change("AGENTS.md", async { write(&env, "AGENTS.md", "one").await })
                    .await;
                w.expect_change("AGENTS.md", async {
                    write(&env, "AGENTS.md", "two!").await
                })
                .await;
                // Editors replace a file by renaming a new one over it.
                w.expect_change("AGENTS.md", async {
                    write(&env, "AGENTS.md.tmp", "three").await;
                    ok(env.rename_file("AGENTS.md.tmp", "AGENTS.md", ctx()).await);
                })
                .await;
                w.expect_change("AGENTS.md", async {
                    write(&env, "AGENTS.md", "four").await
                })
                .await;
                w.expect_change("AGENTS.md", async {
                    ok(env
                        .remove("AGENTS.md", RemoveOptions::default(), ctx())
                        .await)
                })
                .await;
            })
            .await;
        }
    );

    add!(
        cases,
        shell,
        "watch reports a missing target whose ancestors are created",
        watch_timeout,
        |env, sh| {
            watching(&env, vec![target("a/b/c/AGENTS.md")], |w| async move {
                let env = w.env.clone();
                w.expect_change("a/b/c/AGENTS.md", async {
                    write(&env, "a/b/c/AGENTS.md", "x").await
                })
                .await;
            })
            .await;
        }
    );

    add!(
        cases,
        shell,
        "watch follows directories created together with their contents",
        watch_timeout,
        |env, sh| {
            mkdir(&env, "skills").await;
            watching(&env, vec![recursive("skills")], |w| async move {
                let env = w.env.clone();
                // Written before any watcher on the new directories can exist.
                w.expect_change("skills/a/b/SKILL.md", async {
                    write(&env, "skills/a/b/SKILL.md", "one").await
                })
                .await;
                w.expect_change("skills/a/b/SKILL.md", async {
                    write(&env, "skills/a/b/SKILL.md", "two!").await
                })
                .await;
                w.expect_change("skills/a/b/c/SKILL.md", async {
                    write(&env, "skills/a/b/c/SKILL.md", "deeper").await
                })
                .await;
            })
            .await;
        }
    );

    add!(
        cases,
        shell,
        "watch keeps watching a path whose parent is renamed and recreated",
        watch_timeout,
        |env, sh| {
            write(&env, "proj/.pi/skills/x.md", "x").await;
            watching(&env, vec![recursive("proj/.pi/skills")], |w| async move {
                let env = w.env.clone();
                w.expect_change("proj/.pi/skills", async {
                    ok(env.rename_file("proj/.pi", "proj/old", ctx()).await)
                })
                .await;
                w.expect_change("proj/.pi/skills/y.md", async {
                    write(&env, "proj/.pi/skills/y.md", "y").await
                })
                .await;
                w.expect_change("proj/.pi/skills/y.md", async {
                    write(&env, "proj/.pi/skills/y.md", "yy").await
                })
                .await;
            })
            .await;
        }
    );

    add!(
        cases,
        shell,
        "watch skips excluded entries and reports a rename out of them",
        watch_timeout,
        |env, sh| {
            mkdir(&env, "skills").await;
            let mut skills = recursive("skills");
            skills.exclude = Some(WatchExclude {
                hidden: true,
                names: strings(&["node_modules"]),
            });
            watching(&env, vec![skills], |w| async move {
                let env = w.env.clone();
                write(&env, "skills/node_modules/dep/SKILL.md", "dep").await;
                write(&env, "skills/.SKILL.md.tmp", "draft").await;
                w.expect_change("skills/SKILL.md", async {
                    ok(env
                        .rename_file("skills/.SKILL.md.tmp", "skills/SKILL.md", ctx())
                        .await)
                })
                .await;
                let hidden = [
                    w.absolute("skills/node_modules").await,
                    w.absolute("skills/.SKILL.md.tmp").await,
                ];
                for change in w.changes.lock().iter() {
                    if let WatchChange::Paths(paths) = change {
                        for path in paths {
                            assert!(
                                !hidden
                                    .iter()
                                    .any(|excluded| path.starts_with(excluded.as_str())),
                                "excluded {path}"
                            );
                        }
                    }
                }
            })
            .await;
        }
    );

    add!(
        cases,
        shell,
        "watch keeps recursive coverage where a non-recursive target overlaps",
        watch_timeout,
        |env, sh| {
            write(&env, "skills/a/one.md", "one").await;
            watching(
                &env,
                vec![target("skills"), recursive("skills")],
                |w| async move {
                    let env = w.env.clone();
                    w.expect_change("skills/a/two.md", async {
                        write(&env, "skills/a/two.md", "two").await
                    })
                    .await;
                },
            )
            .await;
        }
    );

    add!(
        cases,
        shell,
        "watch follows a directory replaced at the same path",
        watch_timeout,
        |env, sh| {
            write(&env, "skills/a/x.md", "x").await;
            watching(&env, vec![recursive("skills")], |w| async move {
                let env = w.env.clone();
                w.expect_change("skills/a", async {
                    ok(env.rename_file("skills/a", "skills-old", ctx()).await);
                    mkdir(&env, "skills/a").await;
                })
                .await;
                w.expect_change("skills/a/y.md", async {
                    write(&env, "skills/a/y.md", "y").await
                })
                .await;
                w.expect_change("skills/a/y.md", async {
                    write(&env, "skills/a/y.md", "yy").await
                })
                .await;
            })
            .await;
        }
    );

    add!(
        cases,
        shell,
        "watch stops reporting once closed",
        watch_timeout,
        |env, sh| {
            let changes: Arc<Mutex<Vec<WatchChange>>> = Arc::new(Mutex::new(Vec::new()));
            let sink = changes.clone();
            let watcher = ok(env
                .watch(
                    &[target("file.txt")],
                    Arc::new(move |change| sink.lock().push(change)),
                    ctx(),
                )
                .await);
            let _ = watcher.mode();
            watcher.close(ctx()).await;
            watcher.close(ctx()).await;
            write(&env, "file.txt", "x").await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(changes.lock().is_empty());
        }
    );

    add!(
        cases,
        shell,
        "argv exec passes arguments to the program without shell parsing",
        None,
        |env, sh| {
            let hostile = "it's $(touch pwned) `touch pwned` *; touch pwned";
            let collected = exec_collect(
                &env,
                shell_argv(
                    &sh,
                    &["printf \"%s|%s\" \"$1\" \"$2\"", "argv0", hostile, "a b"],
                ),
                None,
            )
            .await;
            assert_eq!(ok(collected.result).exit_code, 0);
            assert_eq!(collected.stdout, format!("{hostile}|a b"));
            assert!(!ok(env.exists("pwned", ctx()).await));
        }
    );

    add!(
        cases,
        shell,
        "exec reports the stream of every chunk in both forms",
        None,
        |env, sh| {
            let script = "printf out; printf err >&2; printf more";
            let argv = exec_collect(&env, shell_argv(&sh, &[script]), None).await;
            assert_eq!(ok(argv.result).exit_code, 0);
            assert_eq!(
                (argv.stdout.as_str(), argv.stderr.as_str()),
                ("outmore", "err")
            );
            let string = exec_collect(&env, ShellCommand::Line(script.to_owned()), None).await;
            assert_eq!(ok(string.result).exit_code, 0);
            assert_eq!(
                (string.stdout.as_str(), string.stderr.as_str()),
                ("outmore", "err")
            );
        }
    );

    add!(
        cases,
        shell,
        "argv exec honors cwd and exit codes",
        None,
        |env, sh| {
            mkdir(&env, "sub").await;
            let made = exec_collect(
                &env,
                shell_argv(&sh, &["printf x > made.txt; exit 3"]),
                Some("sub"),
            )
            .await;
            assert_eq!(ok(made.result).exit_code, 3);
            assert_eq!(ok(env.read_text_file("sub/made.txt", ctx()).await), "x");
        }
    );

    add!(
        cases,
        shell,
        "argv exec reports missing programs and empty argv as spawn errors",
        None,
        |env, sh| {
            let missing = env
                .exec(
                    &ShellCommand::Argv(strings(&["pi-durable-conformance-missing-program"])),
                    &ShellExecOptions::default(),
                    ctx(),
                )
                .await;
            assert_eq!(
                exec_code(&missing),
                Some(crate::env::ExecutionErrorCode::SpawnError)
            );
            let empty = env
                .exec(
                    &ShellCommand::Argv(Vec::new()),
                    &ShellExecOptions::default(),
                    ctx(),
                )
                .await;
            assert_eq!(
                exec_code(&empty),
                Some(crate::env::ExecutionErrorCode::SpawnError)
            );
        }
    );

    add!(
        cases,
        shell,
        "windowed exec keeps the exact tail and counts what it skips",
        None,
        |env, sh| {
            let lines = 2000usize;
            let window = ShellOutputWindow {
                max_bytes: 200,
                max_lines: 5,
                min_interval_ms: 0,
                bytes_per_second: 1_000_000_000.0,
            };
            struct State {
                bytes: usize,
                newlines: usize,
                tail: String,
            }
            let state = Arc::new(Mutex::new(State {
                bytes: 0,
                newlines: 0,
                tail: String::new(),
            }));
            let sink = state.clone();
            let options = ShellExecOptions {
                window: Some(window),
                on_output: Some(Arc::new(move |text, _context, info| {
                    let mut state = sink.lock();
                    if let Some(skipped) = info.skipped {
                        state.bytes += skipped.bytes as usize;
                        state.newlines += skipped.newlines as usize;
                        let after_newlines = text.matches('\n').count();
                        assert!(
                            text.len() as u64 > window.max_bytes
                                || after_newlines as u64 > window.max_lines,
                            "a skip is followed by more than the window"
                        );
                        state.tail.clear();
                    }
                    state.bytes += text.len();
                    state.newlines += text.matches('\n').count();
                    state.tail.push_str(text);
                })),
                ..Default::default()
            };
            let script =
                format!("i=0; while [ $i -lt {lines} ]; do echo line-$i; i=$((i+1)); done");
            let result = env
                .exec(&shell_argv(&sh, &[&script]), &options, ctx())
                .await;
            assert_eq!(ok(result).exit_code, 0);
            let expected: Vec<String> = (0..lines).map(|index| format!("line-{index}\n")).collect();
            let state = state.lock();
            assert_eq!(state.bytes, expected.concat().len());
            assert_eq!(state.newlines, lines);
            assert!(
                state.tail.ends_with(&expected[lines - 5..].concat()),
                "the delivered output ends with the tail"
            );
        }
    );

    add!(
        cases,
        shell,
        "argv exec distinguishes timeout from abort",
        None,
        |env, sh| {
            let timed_out = env
                .exec(
                    &shell_argv(&sh, &["sleep 2"]),
                    &ShellExecOptions {
                        timeout_ms: Some(100),
                        ..Default::default()
                    },
                    ctx(),
                )
                .await;
            assert_eq!(
                exec_code(&timed_out),
                Some(crate::env::ExecutionErrorCode::Timeout)
            );
            let (context, handle) = with_cancel(background_context());
            let command = shell_argv(&sh, &["sleep 2"]);
            let options = ShellExecOptions::default();
            let running = env.exec(&command, &options, &context);
            let abort = async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                handle.cancel("abort");
            };
            let (result, ()) = tokio::join!(running, abort);
            assert_eq!(
                exec_code(&result),
                Some(crate::env::ExecutionErrorCode::Aborted)
            );
        }
    );

    if list_files {
        add_list_files_cases(&mut cases, &shell, symlinks);
    }

    if symlinks {
        add!(
            cases,
            shell,
            "binary reader follows symlinks unless noFollow refuses the final one",
            None,
            |env, sh| {
                write(&env, "target.txt", "target").await;
                mkdir(&env, "sub").await;
                write(&env, "sub/inner.txt", "inner").await;
                let linked = exec_collect(
                    &env,
                    shell_argv(&sh, &["ln -s target.txt link.txt && ln -s sub dirlink"]),
                    None,
                )
                .await;
                assert_eq!(ok(linked.result).exit_code, 0);

                let followed = ok(env.open_binary_reader("link.txt", false, ctx()).await);
                assert_eq!(ok(followed.read(0, 10, ctx()).await), b"target");
                followed.close(ctx()).await;

                assert_eq!(
                    code(&env.open_binary_reader("link.txt", true, ctx()).await),
                    Some(FileErrorCode::Invalid)
                );

                // Only the final component is refused; earlier symlinked directories still resolve.
                let inner = ok(env
                    .open_binary_reader("dirlink/inner.txt", true, ctx())
                    .await);
                assert_eq!(ok(inner.read(0, 10, ctx()).await), b"inner");
                inner.close(ctx()).await;
            }
        );

        add!(
            cases,
            shell,
            "watch reports changes to the file a watched symbolic link points to",
            watch_timeout,
            |env, sh| {
                write(&env, "data/real.md", "one").await;
                mkdir(&env, "config").await;
                let linked = exec_collect(
                    &env,
                    shell_argv(&sh, &["ln -s ../data/real.md config/AGENTS.md"]),
                    None,
                )
                .await;
                assert_eq!(ok(linked.result).exit_code, 0);
                watching(&env, vec![target("config/AGENTS.md")], |w| async move {
                    let env = w.env.clone();
                    w.expect_change("config/AGENTS.md", async {
                        write(&env, "data/real.md", "two!").await
                    })
                    .await;
                })
                .await;
            }
        );
    }

    cases
}

fn target(path: &str) -> WatchTarget {
    WatchTarget {
        path: path.to_owned(),
        ..Default::default()
    }
}

fn recursive(path: &str) -> WatchTarget {
    WatchTarget {
        path: path.to_owned(),
        recursive: true,
        exclude: None,
    }
}

fn decode_whole(bytes: &[u8]) -> String {
    let mut decoder = crate::env::StreamDecoder::new();
    let mut text = decoder.decode(bytes);
    text.push_str(&decoder.finish());
    text
}

fn add_list_files_cases(
    cases: &mut Vec<EnvConformanceCase>,
    shell: &Arc<Vec<String>>,
    symlinks: bool,
) {
    async fn write_all(env: &Env, files: &[&str]) {
        for file in files {
            write(env, file, "").await;
        }
    }
    let defaults = ListFilesOptions::default;

    add!(
        cases,
        shell,
        "listFiles lists files and directories depth first in name order",
        None,
        |env, sh| {
            write_all(
                &env,
                &["b.txt", "a/z.txt", "a/b/c.txt", ".hidden/x", "A.txt"],
            )
            .await;
            mkdir(&env, "empty").await;
            assert_eq!(
                listed(&env, ".", &defaults()).await,
                (
                    strings(&[
                        "d .hidden",
                        "f .hidden/x",
                        "f A.txt",
                        "d a",
                        "d a/b",
                        "f a/b/c.txt",
                        "f a/z.txt",
                        "f b.txt",
                        "d empty"
                    ]),
                    false
                )
            );
            let hidden_off = ListFilesOptions {
                hidden: Some(false),
                ..Default::default()
            };
            assert_eq!(
                listed(&env, ".", &hidden_off).await.0,
                strings(&[
                    "f A.txt",
                    "d a",
                    "d a/b",
                    "f a/b/c.txt",
                    "f a/z.txt",
                    "f b.txt",
                    "d empty"
                ])
            );
            let expected = (strings(&["d b", "f b/c.txt", "f z.txt"]), false);
            assert_eq!(listed(&env, "a", &defaults()).await, expected);
            let absolute = ok(env.absolute_path("a", ctx()).await);
            assert_eq!(listed(&env, &absolute, &defaults()).await, expected);
            assert_eq!(
                listed(&env, "empty", &defaults()).await,
                (Vec::new(), false)
            );
        }
    );

    add!(
        cases,
        shell,
        "listFiles skips what git ignores in work trees, .git, and excluded names",
        None,
        |env, sh| {
            write_all(
                &env,
                &[
                    "keep.txt",
                    "out/x.js",
                    "sub/keep.txt",
                    "sub/drop.log",
                    "node_modules/m/i.js",
                ],
            )
            .await;
            write(&env, ".gitignore", "out/\n*.log\n").await;
            write(&env, "sub/.gitignore", "!keep.txt\n").await;
            // Not a work tree yet: `.gitignore` files have no effect.
            assert!(listed(&env, ".", &defaults())
                .await
                .0
                .contains(&"f out/x.js".to_owned()));
            write(&env, ".git/HEAD", "ref: refs/heads/main\n").await;
            write(&env, ".git/info/exclude", "keep.txt\n").await;
            let excluding = ListFilesOptions {
                exclude: strings(&["node_modules"]),
                ..Default::default()
            };
            assert_eq!(
                listed(&env, ".", &excluding).await.0,
                strings(&[
                    "f .gitignore",
                    "d sub",
                    "f sub/.gitignore",
                    "f sub/keep.txt"
                ])
            );
            // A directory inside the work tree applies its parents' rules.
            assert_eq!(
                listed(&env, "sub", &defaults()).await.0,
                strings(&["f .gitignore", "f keep.txt"])
            );
            let all = listed(
                &env,
                ".",
                &ListFilesOptions {
                    gitignore: Some(false),
                    ..Default::default()
                },
            )
            .await
            .0;
            for expected in ["f out/x.js", "f node_modules/m/i.js", "f keep.txt"] {
                assert!(all.contains(&expected.to_owned()), "missing {expected}");
            }
            assert!(!all
                .iter()
                .any(|entry| entry.contains(".git/") || entry == "d .git"));
        }
    );

    add!(
        cases,
        shell,
        "listFiles stops at its bounds and reports truncated",
        None,
        |env, sh| {
            write_all(&env, &["a", "b", "c"]).await;
            let max = |max_entries: usize| ListFilesOptions {
                max_entries: Some(max_entries),
                ..Default::default()
            };
            assert_eq!(
                listed(&env, ".", &max(2)).await,
                (strings(&["f a", "f b"]), true)
            );
            assert_eq!(
                listed(&env, ".", &max(3)).await,
                (strings(&["f a", "f b", "f c"]), false)
            );
            // Each entry counts its path plus two bytes.
            let bytes = ListFilesOptions {
                max_bytes: Some(6),
                ..Default::default()
            };
            assert_eq!(
                listed(&env, ".", &bytes).await,
                (strings(&["f a", "f b"]), true)
            );
            assert_eq!(listed(&env, ".", &max(0)).await, (Vec::new(), true));
        }
    );

    add!(
        cases,
        shell,
        "listFiles fails on missing directories, files, and aborts",
        None,
        |env, sh| {
            write(&env, "file.txt", "").await;
            let options = defaults();
            assert_eq!(
                code(&env.list_files("missing", &options, ctx()).await),
                Some(FileErrorCode::NotFound)
            );
            assert_eq!(
                code(&env.list_files("file.txt", &options, ctx()).await),
                Some(FileErrorCode::NotDirectory)
            );
            assert_eq!(
                code(&env.list_files(".", &options, &aborted_context()).await),
                Some(FileErrorCode::Aborted)
            );
        }
    );

    if symlinks {
        add!(
            cases,
            shell,
            "listFiles lists symbolic links without following them",
            None,
            |env, sh| {
                write(&env, "dir/inner.txt", "").await;
                let linked = exec_collect(
                    &env,
                    shell_argv(
                        &sh,
                        &["ln -s dir link && ln -s missing dangling && ln -s .. dir/loop"],
                    ),
                    None,
                )
                .await;
                assert_eq!(ok(linked.result).exit_code, 0);
                assert_eq!(
                    listed(&env, ".", &defaults()).await.0,
                    strings(&[
                        "l dangling",
                        "d dir",
                        "f dir/inner.txt",
                        "l dir/loop",
                        "l link"
                    ])
                );
                // The listed directory itself may be a link.
                assert_eq!(
                    listed(&env, "link", &defaults()).await.0,
                    strings(&["f inner.txt", "l loop"])
                );
            }
        );
    }
}
