//! Port of `test/terminal.test.ts` (POSIX only).
#![cfg(unix)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pi_env::{Connection, RequestOptions, TerminalOptions, open_terminal};
use serde_json::json;
use support::DAEMON;

struct Collector {
    data: Arc<Mutex<Vec<u8>>>,
}

impl Collector {
    fn new() -> Self {
        Collector {
            data: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn on_data(&self) -> pi_env::terminal::DataCallback {
        let data = self.data.clone();
        Arc::new(move |bytes| data.lock().unwrap().extend_from_slice(bytes))
    }

    fn bytes(&self) -> Vec<u8> {
        self.data.lock().unwrap().clone()
    }

    async fn wait_for(&self, text: &str) {
        for _ in 0..1000 {
            if String::from_utf8_lossy(&self.bytes()).contains(text) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!(
            "timed out waiting for {text:?} in {:?}",
            String::from_utf8_lossy(&self.bytes())
        );
    }
}

fn setup() -> (Arc<Connection>, tempfile::TempDir) {
    (
        Connection::from_program(DAEMON),
        tempfile::tempdir().unwrap(),
    )
}

fn options(
    cwd: &std::path::Path,
    argv: &[&str],
    on_data: pi_env::terminal::DataCallback,
) -> TerminalOptions {
    TerminalOptions {
        cwd: cwd.to_string_lossy().into_owned(),
        argv: Some(argv.iter().map(|part| (*part).to_owned()).collect()),
        env: Some(
            [
                ("PS1".to_owned(), "$ ".to_owned()),
                ("TERM".to_owned(), "xterm-256color".to_owned()),
            ]
            .into(),
        ),
        inherit_env: None,
        cols: 80,
        rows: 24,
        on_data,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_a_program_in_a_terminal_with_input_resizing_and_its_exit_code() {
    let (connection, dir) = setup();
    let output = Collector::new();
    let terminal = open_terminal(
        &connection,
        options(dir.path(), &["/bin/sh"], output.on_data()),
    )
    .await
    .unwrap();
    assert!(terminal.pid > 0);
    terminal.write(b"test -t 0 && echo IS-A-TTY; stty size; echo $TERM\n");
    output.wait_for("IS-A-TTY").await;
    output.wait_for("24 80").await;
    output.wait_for("xterm-256color").await;
    terminal.resize(100, 30);
    terminal.write(b"stty size\n");
    output.wait_for("30 100").await;
    terminal.write(b"exit 3\n");
    assert_eq!(terminal.exited().await.unwrap(), 3);
    connection.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_the_job_in_the_foreground_not_the_shell_at_its_prompt() {
    let (connection, dir) = setup();
    let output = Collector::new();
    // Interactive, for job control: the shell puts each job in front of the terminal.
    let terminal = open_terminal(
        &connection,
        options(dir.path(), &["/bin/sh", "-i"], output.on_data()),
    )
    .await
    .unwrap();
    terminal.write(b"echo READY\n");
    output.wait_for("READY").await;
    assert_eq!(terminal.foreground().await.unwrap(), None);
    terminal.write(b"sleep 100\n");
    let named = cfg!(any(target_os = "linux", target_os = "macos"));
    let mut foreground = terminal.foreground().await.unwrap();
    for _ in 0..100 {
        let ready = foreground
            .as_ref()
            .is_some_and(|f| !named || f.name.as_deref() == Some("sleep"));
        if ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        foreground = terminal.foreground().await.unwrap();
    }
    let foreground = foreground.expect("a foreground job");
    assert!(foreground.pid > 0 && foreground.pid != terminal.pid);
    if named {
        assert_eq!(foreground.name.as_deref(), Some("sleep"));
    }
    terminal.close();
    assert_eq!(terminal.exited().await.unwrap_err().code, "aborted");
    assert_eq!(terminal.foreground().await.unwrap_err().code, "EBADF");
    connection.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn delivers_raw_bytes_not_decoded_text() {
    let (connection, dir) = setup();
    let output = Collector::new();
    let terminal = open_terminal(
        &connection,
        options(
            dir.path(),
            &["sh", "-c", "printf 'a\\377b'"],
            output.on_data(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(terminal.exited().await.unwrap(), 0);
    assert_eq!(output.bytes(), vec![0x61, 0xff, 0x62]);
    connection.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn keeps_input_in_order() {
    let (connection, dir) = setup();
    let terminal = open_terminal(
        &connection,
        options(
            dir.path(),
            &["sh", "-c", "head -c 40000 > input.txt"],
            Arc::new(|_| {}),
        ),
    )
    .await
    .unwrap();
    let mut text = String::new();
    for index in 0..4000 {
        let piece = format!("{index:09}\n");
        text.push_str(&piece);
        terminal.write(piece.as_bytes());
    }
    assert_eq!(terminal.exited().await.unwrap(), 0);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("input.txt")).unwrap(),
        text
    );
    connection.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn kills_the_program_on_close() {
    let (connection, dir) = setup();
    let terminal = open_terminal(
        &connection,
        options(dir.path(), &["sleep", "100"], Arc::new(|_| {})),
    )
    .await
    .unwrap();
    terminal.close();
    assert_eq!(terminal.exited().await.unwrap_err().code, "aborted");
    connection.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn fails_to_open_in_a_missing_directory() {
    let (connection, dir) = setup();
    let mut opts = options(&dir.path().join("missing"), &[], Arc::new(|_| {}));
    opts.argv = None;
    assert!(open_terminal(&connection, opts).await.is_err());
    connection.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_writes_to_a_terminal_that_does_not_exist() {
    let (connection, _dir) = setup();
    let error = connection
        .request(
            "ptyWrite",
            json!({ "target": 999 }),
            RequestOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "EBADF");
    connection.close();
}
