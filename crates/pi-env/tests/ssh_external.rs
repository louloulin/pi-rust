//! Port of `test/ssh-external.test.ts`: the env conformance suite over a real SSH server, configured by
//! `PI_ENV_SSH_HOST` plus optional `PI_ENV_SSH_USER`, `PI_ENV_SSH_PORT`, `PI_ENV_SSH_KEY` and `PI_ENV_SSH_PROGRAM`.
//! Without `PI_ENV_SSH_HOST` the tests return immediately. The daemon deployed is the one cargo built for this crate.

mod support;

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use pi_durable::env::{FileSystem, RemoveOptions};
use pi_durable::testing::{EnvConformanceOptions, EnvProvider, UseEnv, run_env_conformance};
use pi_env::{
    Connection, RemoteExecutionEnv, RemoteExecutionEnvOptions, RemotePlatform, RemoteWatchOptions,
    SshConnectOptions, SshTarget, accept_host_key, connect_ssh, deploy_daemon, detect_platform,
    node_platform, scan_host_key,
};
use support::{DAEMON, context};

struct Connected {
    connection: Arc<Connection>,
    remote: RemotePlatform,
    _root: tempfile::TempDir,
}

fn target(root: &std::path::Path) -> Option<SshTarget> {
    let host = std::env::var("PI_ENV_SSH_HOST").ok()?;
    Some(SshTarget {
        host,
        user: std::env::var("PI_ENV_SSH_USER").ok(),
        port: std::env::var("PI_ENV_SSH_PORT")
            .ok()
            .map(|port| port.parse().expect("PI_ENV_SSH_PORT")),
        identity_file: std::env::var("PI_ENV_SSH_KEY").ok(),
        ssh: std::env::var("PI_ENV_SSH_PROGRAM").ok(),
        known_hosts_file: root.join("known_hosts").to_string_lossy().into_owned(),
        host_key_alias: "pi-env-external".to_owned(),
        config_file: None,
    })
}

/// Each test connects on its own: a `#[tokio::test]` has its own runtime, and the connection's tasks live on the
/// runtime that created it, so a connection shared between tests would die with the first test.
async fn connect() -> Option<Connected> {
    let root = tempfile::tempdir().unwrap();
    let target = target(root.path())?;
    let log = |text: &str| eprintln!("[ssh-external] {text}");
    log("scanning the host key");
    let (lines, _fingerprints) = scan_host_key(&target).await.expect("scan_host_key");
    accept_host_key(&target, &lines)
        .await
        .expect("accept_host_key");
    log("detecting the platform");
    let remote = detect_platform(&target).await.expect("detect_platform");
    log(&format!("detected {remote:?}; deploying"));
    let file = deploy_daemon(&target, &remote, &PathBuf::from(DAEMON))
        .await
        .expect("deploy_daemon");
    log(&format!("deployed {file}; connecting"));
    let (connection, remote) = connect_ssh(SshConnectOptions {
        target,
        binary: Some(PathBuf::from(DAEMON)),
        login_shell: false,
        on_log: Some(Arc::new(|text: &str| {
            eprintln!("[ssh-external] daemon: {}", text.trim())
        })),
    })
    .await
    .expect("connect_ssh");
    log(&format!(
        "hello {:?}",
        connection.info().await.expect("hello")
    ));
    Some(Connected {
        connection,
        remote,
        _root: root,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn reaches_the_remote_system_through_its_default_shell() {
    let Some(connected) = connect().await else {
        return;
    };
    let info = connected.connection.info().await.unwrap();
    let (platform, _arch) = node_platform(&info.os, &info.arch);
    let expected = if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    assert_eq!(platform, expected);
    assert_eq!(
        connected.remote.platform,
        if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "macos") {
            "darwin"
        } else {
            "linux"
        }
    );
}

/// The deployed daemon is named by its hash and verified; deploying twice does not upload again.
#[tokio::test(flavor = "multi_thread")]
async fn redeploying_the_same_daemon_is_a_no_op() {
    let Some(connected) = connect().await else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let Some(target) = target(root.path()) else {
        return;
    };
    let (lines, _) = scan_host_key(&target).await.unwrap();
    accept_host_key(&target, &lines).await.unwrap();
    let first = deploy_daemon(&target, &connected.remote, &PathBuf::from(DAEMON))
        .await
        .unwrap();
    let second = deploy_daemon(&target, &connected.remote, &PathBuf::from(DAEMON))
        .await
        .unwrap();
    assert_eq!(first, second);
}

/// A host whose key is not trusted is refused; nothing is accepted automatically.
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_host_key_is_refused() {
    let Some(_) = connect().await else { return };
    let root = tempfile::tempdir().unwrap();
    let Some(target) = target(root.path()) else {
        return;
    };
    let result = detect_platform(&target).await;
    assert!(
        result.is_err(),
        "detect_platform must fail without a trusted host key"
    );
}

struct SshProvider;

#[async_trait]
impl EnvProvider for SshProvider {
    async fn with_env(&self, use_env: UseEnv) {
        let Some(connected) = connect().await else {
            return;
        };
        let info = connected.connection.info().await.unwrap();
        let options = |cwd: String| RemoteExecutionEnvOptions {
            connection: connected.connection.clone(),
            id: "pi-env:external".to_owned(),
            cwd,
            shell_path: None,
            shell_env: Default::default(),
            watch: RemoteWatchOptions {
                poll_interval_ms: Some(100),
                ..Default::default()
            },
        };
        let home = RemoteExecutionEnv::new(options(info.home.clone()));
        let cwd = home
            .create_temp_dir(Some("pi-env-conformance-"), context())
            .await
            .unwrap();
        use_env(Arc::new(RemoteExecutionEnv::new(options(cwd.clone())))).await;
        home.remove(
            &cwd,
            RemoveOptions {
                recursive: true,
                force: true,
            },
            context(),
        )
        .await
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_env_over_ssh_conforms() {
    if connect().await.is_none() {
        return;
    }
    let mut options = EnvConformanceOptions::new(Arc::new(SshProvider));
    options.list_files = true;
    run_env_conformance(&options).await;
}
