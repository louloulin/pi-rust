#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;

use pi_chord::context::{AbortController, Context, background_context, with_abort_signal};
use pi_env::{Connection, RemoteExecutionEnv, RemoteExecutionEnvOptions, RemoteWatchOptions};
use tempfile::TempDir;

/// The daemon binary cargo built for this crate.
pub const DAEMON: &str = env!("CARGO_BIN_EXE_pi-env-daemon");

pub fn context() -> &'static Context {
    background_context()
}

pub fn aborted_context() -> (Context, AbortController) {
    let controller = AbortController::new();
    (
        with_abort_signal(controller.signal(), background_context()),
        controller,
    )
}

pub struct Fixture {
    pub env: RemoteExecutionEnv,
    pub connection: Arc<Connection>,
    pub dir: TempDir,
}

impl Fixture {
    pub fn cwd(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }
}

pub fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let connection = Connection::from_program(DAEMON);
    // The OS reports physical paths (e.g. /private/var on macOS) from the
    // daemon side; canonicalize the fixture cwd once so differential tests
    // compare like with like.
    let cwd = std::fs::canonicalize(dir.path()).unwrap_or_else(|_| dir.path().to_path_buf());
    let env = RemoteExecutionEnv::new(RemoteExecutionEnvOptions {
        connection: connection.clone(),
        id: "pi-env:test".to_owned(),
        cwd: cwd.to_string_lossy().into_owned(),
        shell_path: None,
        shell_env: Default::default(),
        watch: RemoteWatchOptions {
            poll_interval_ms: Some(100),
            ..Default::default()
        },
    });
    Fixture {
        env,
        connection,
        dir,
    }
}

/// `examples/old_daemon` next to the test executable's `deps` directory.
pub fn old_daemon() -> String {
    let exe = std::env::current_exe().unwrap();
    let examples = exe
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("examples")
        .join("old_daemon");
    assert!(examples.exists(), "missing {}", examples.display());
    examples.to_string_lossy().into_owned()
}
