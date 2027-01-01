//! Remote execution environments for Pi Durable (port of `packages/env`): an agent's tools run on another machine,
//! usually over SSH, while the Durable worker, its storage and credentials stay local.
//!
//! - the `pi-env-daemon` binary (this crate, `src/bin/pi-env-daemon`) runs on the remote machine and speaks the framed
//!   protocol of `docs/protocol.md` on stdin and stdout;
//! - [`RemoteExecutionEnv`] is a `pi_durable::env::ExecutionEnv` that talks to the daemon through a [`Connection`];
//! - [`ssh`] detects the remote system, deploys the daemon (named by its SHA-256) and starts it with the system `ssh`;
//! - [`terminal`] opens pseudo-terminals on the daemon.

#![forbid(unsafe_code)]

pub mod connection;
pub mod errors;
pub mod list_files;
pub mod paths;
pub mod remote_env;
pub mod ssh;
pub mod terminal;
pub mod watch;

pub use connection::{
    CommandFuture, Connection, ConnectionOptions, DaemonCommand, EventCallback, Json, RemoteError,
    RemoteInfo, Reply, RequestOptions, is_connection_lost, node_platform,
};
pub use list_files::list_files_over;
pub use remote_env::{RemoteExecutionEnv, RemoteExecutionEnvOptions, remote_path};
pub use ssh::{
    LazySsh, RemotePlatform, SshConnectOptions, SshFailure, SshTarget, accept_host_key,
    connect_ssh, deploy_daemon, detect_platform, forget_host_key, local_daemon, packaged_daemon,
    scan_host_key, ssh_arguments, ssh_connection,
};
pub use terminal::{RemoteTerminal, TerminalForeground, TerminalOptions, open_terminal};
pub use watch::{RemoteWatchOptions, RemoteWatcher};
