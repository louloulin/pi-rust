//! A program running in a pseudo-terminal of a pi-env daemon (port of `terminal.ts`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use pi_chord::context::AbortController;
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};

use crate::connection::{Connection, EventCallback, RemoteError, RequestOptions};

/// Input larger than this goes to the daemon in several writes; frames are at most 16 MiB.
const WRITE_CHUNK: usize = 1024 * 1024;

pub type DataCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

pub struct TerminalOptions {
    /// Working directory of the program; it must exist.
    pub cwd: String,
    /// Program and arguments. Default: the user's shell as a login shell.
    pub argv: Option<Vec<String>>,
    /// Added to the daemon's environment, or the whole environment with `inherit_env: Some(false)`.
    pub env: Option<HashMap<String, String>>,
    pub inherit_env: Option<bool>,
    pub cols: u32,
    pub rows: u32,
    /// The terminal's raw output, in order.
    pub on_data: DataCallback,
}

/// The foreground job of a terminal: its process group id, and its leader's name if the system tells.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TerminalForeground {
    pub pid: u64,
    pub name: Option<String>,
}

pub struct RemoteTerminal {
    pub pid: u64,
    connection: Arc<Connection>,
    id: u32,
    session: u64,
    abort: AbortController,
    exited: watch::Receiver<Option<Result<i64, RemoteError>>>,
}

impl RemoteTerminal {
    /// The exit code; the daemon's error, with code `aborted` after `close()`.
    pub async fn exited(&self) -> Result<i64, RemoteError> {
        let mut exited = self.exited.clone();
        let value = exited
            .wait_for(Option::is_some)
            .await
            .map(|value| value.clone())
            .unwrap_or_else(|_| Some(Err(RemoteError::lost("pi-env connection lost"))));
        value.expect("waited for some")
    }

    /// Send input; once the terminal has ended, input is dropped. Calls reach the daemon in call order.
    pub fn write(&self, data: &[u8]) {
        for chunk in data.chunks(WRITE_CHUNK) {
            self.connection.fire(
                "ptyWrite",
                json!({ "target": self.id }),
                chunk,
                self.session,
            );
        }
    }

    /// Change the size; the program receives `SIGWINCH`.
    pub fn resize(&self, cols: u32, rows: u32) {
        self.connection.fire(
            "ptyResize",
            json!({ "target": self.id, "cols": cols, "rows": rows }),
            &[],
            self.session,
        );
    }

    /// Kill the program and everything in its session.
    pub fn close(&self) {
        self.abort.abort("terminal closed");
    }

    /// The job in the terminal's foreground when it is not the program itself. `None` while the program is in front.
    /// Fails once the terminal has ended.
    pub async fn foreground(&self) -> Result<Option<TerminalForeground>, RemoteError> {
        let reply = self
            .connection
            .request(
                "ptyForeground",
                json!({ "target": self.id }),
                RequestOptions {
                    session: Some(self.session),
                    ..Default::default()
                },
            )
            .await?;
        let foreground = &reply.json["foreground"];
        if foreground.is_null() {
            return Ok(None);
        }
        Ok(Some(TerminalForeground {
            pid: foreground["pid"].as_u64().unwrap_or(0),
            name: foreground["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
        }))
    }
}

/// Start a program in a new pseudo-terminal of the daemon behind `connection`.
pub async fn open_terminal(
    connection: &Arc<Connection>,
    options: TerminalOptions,
) -> Result<RemoteTerminal, RemoteError> {
    let abort = AbortController::new();
    let (started_tx, started_rx) = oneshot::channel::<Result<u64, RemoteError>>();
    let started_tx = Arc::new(Mutex::new(Some(started_tx)));
    let request_ids: Arc<Mutex<Option<(u32, u64)>>> = Arc::new(Mutex::new(None));
    let (exited_tx, exited_rx) = watch::channel::<Option<Result<i64, RemoteError>>>(None);

    let mut request = json!({ "cwd": options.cwd, "cols": options.cols, "rows": options.rows });
    if let Some(argv) = &options.argv {
        request["argv"] = json!(argv);
    }
    if let Some(env) = &options.env {
        request["env"] = json!(env);
    }
    if let Some(inherit) = options.inherit_env {
        request["inheritEnv"] = json!(inherit);
    }
    let on_data = options.on_data.clone();
    let on_event: EventCallback = {
        let started_tx = started_tx.clone();
        Arc::new(
            move |json: &Value, payload: &[u8]| match json["kind"].as_str() {
                Some("output") => on_data(payload),
                Some("started") => {
                    if let Some(tx) = started_tx.lock().unwrap().take() {
                        let _ = tx.send(Ok(json["pid"].as_u64().unwrap_or(0)));
                    }
                }
                _ => {}
            },
        )
    };
    let connection_for_task = connection.clone();
    let ids = request_ids.clone();
    let signal = abort.signal();
    tokio::spawn(async move {
        let result = connection_for_task
            .request(
                "pty",
                request,
                RequestOptions {
                    signal: Some(signal),
                    on_event: Some(on_event),
                    on_start: Some(Box::new(move |id, session| {
                        *ids.lock().unwrap() = Some((id, session));
                    })),
                    ..Default::default()
                },
            )
            .await
            .map(|reply| reply.json["exitCode"].as_i64().unwrap_or(-1));
        // Failing before it started rejects the open; afterwards, `exited` carries it.
        if let Err(error) = &result {
            if let Some(tx) = started_tx.lock().unwrap().take() {
                let _ = tx.send(Err(error.clone()));
            }
        }
        let _ = exited_tx.send(Some(result));
    });
    let pid = started_rx
        .await
        .unwrap_or_else(|_| Err(RemoteError::lost("pi-env connection lost")))?;
    let (id, session) = request_ids.lock().unwrap().expect("request started");
    Ok(RemoteTerminal {
        pid,
        connection: connection.clone(),
        id,
        session,
        abort,
        exited: exited_rx,
    })
}
