//! SSH bootstrap (port of `ssh.ts`): detect the remote system, deploy the daemon (named by its SHA-256 and verified
//! before every start) and start it over the system `ssh`.
//!
//! Deviation: TS ships daemons for every remote system in `bin/pi-env-<platform>-<arch>/`; here
//! [`packaged_daemon`] looks in `$PI_ENV_DAEMON_DIR` (or `bin/` next to the running executable) for that layout, and
//! [`local_daemon`] is the `pi-env-daemon` binary built next to the running executable.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::Engine;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::connection::{Connection, ConnectionOptions, DaemonCommand, LogCallback};

/// A remote system the package ships a daemon for.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RemotePlatform {
    /// `linux`, `android`, `darwin` or `windows`.
    pub platform: String,
    /// `x64` or `arm64`.
    pub arch: String,
    /// The remote home directory, in the remote system's own spelling.
    pub home: String,
    /// Windows: the shell `sshd` runs commands with (`cmd` or `powershell`).
    pub shell: Option<String>,
    /// Problems worth telling the owner about, such as Termux without `termux-exec`.
    pub warnings: Vec<String>,
}

/// How to reach a machine with the system `ssh`.
#[derive(Clone, Debug, Default)]
pub struct SshTarget {
    /// Host name or `~/.ssh/config` alias.
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    /// Host keys this application trusts; `accept_host_key` adds to it.
    pub known_hosts_file: String,
    /// The name keys are stored under, e.g. `pi-env-<env name>`.
    pub host_key_alias: String,
    /// The `ssh` program; default `ssh`.
    pub ssh: Option<String>,
    /// An `ssh` configuration file instead of `~/.ssh/config` (`-F`).
    pub config_file: Option<String>,
}

/// Why an SSH operation failed.
#[derive(Clone, Debug)]
pub enum SshFailure {
    /// The remote host's key is not in `known_hosts_file`; `scan_host_key` shows it so the owner can accept it.
    HostKeyUnknown(String),
    /// The remote host's key differs from the trusted one; never accepted automatically.
    HostKeyChanged(String),
    /// An `ssh` invocation that failed for another reason, with its exit code and diagnostics.
    Ssh {
        message: String,
        exit_code: Option<i32>,
        stderr: String,
    },
    /// Anything else (invalid input, unsupported system, missing daemon binary).
    Other(String),
}

impl fmt::Display for SshFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SshFailure::HostKeyUnknown(message)
            | SshFailure::HostKeyChanged(message)
            | SshFailure::Other(message) => f.write_str(message),
            SshFailure::Ssh { message, .. } => f.write_str(message),
        }
    }
}

impl std::error::Error for SshFailure {}

fn other(message: impl Into<String>) -> SshFailure {
    SshFailure::Other(message.into())
}

/// No leading `-` (it would be read as an `ssh` option) and no whitespace or control characters.
fn check_field(name: &str, value: &str) -> Result<(), SshFailure> {
    if value.is_empty()
        || value.starts_with('-')
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(other(format!("Invalid {name}: {value:?}")));
    }
    Ok(())
}

/// A path for an `ssh` option that expands `%` tokens: quoted, with `%` literal.
fn config_path(name: &str, path: &str) -> Result<String, SshFailure> {
    if path.is_empty() || path.chars().any(|c| c == '"' || c.is_control()) {
        return Err(other(format!("Invalid {name}: {path:?}")));
    }
    Ok(format!("\"{}\"", path.replace('%', "%%")))
}

/// Arguments for `ssh` up to the host: no prompts, no forwarding of any kind, no shared connections, no commands from
/// the configuration, no locale forwarding, and host keys checked strictly against the application's own file under
/// a fixed alias.
pub fn ssh_arguments(
    target: &SshTarget,
    strict_host_keys: bool,
    known_hosts_file: Option<&str>,
) -> Result<Vec<String>, SshFailure> {
    check_field("host", &target.host)?;
    check_field("host key alias", &target.host_key_alias)?;
    if let Some(user) = &target.user {
        check_field("user", user)?;
    }
    if target.port == Some(0) {
        return Err(other("Invalid port: 0"));
    }
    let known_hosts = known_hosts_file.unwrap_or(&target.known_hosts_file);
    let mut args: Vec<String> = Vec::new();
    let option = |args: &mut Vec<String>, setting: String| {
        args.push("-o".to_owned());
        args.push(setting);
    };
    if let Some(config) = &target.config_file {
        args.push("-F".to_owned());
        args.push(config.clone());
    }
    for flag in ["-T", "-a", "-x"] {
        args.push(flag.to_owned());
    }
    for setting in [
        "BatchMode=yes",
        "ClearAllForwardings=yes",
        "ForwardAgent=no",
        "ForwardX11=no",
        "ControlMaster=no",
        "ControlPath=none",
        "RemoteCommand=none",
        "PermitLocalCommand=no",
        "SendEnv=-*",
        "ServerAliveInterval=15",
    ] {
        option(&mut args, setting.to_owned());
    }
    option(
        &mut args,
        format!(
            "StrictHostKeyChecking={}",
            if strict_host_keys {
                "yes"
            } else {
                "accept-new"
            }
        ),
    );
    option(
        &mut args,
        format!(
            "UserKnownHostsFile={}",
            config_path("known hosts file", known_hosts)?
        ),
    );
    option(&mut args, "GlobalKnownHostsFile=none".to_owned());
    option(&mut args, "HashKnownHosts=no".to_owned());
    option(&mut args, format!("HostKeyAlias={}", target.host_key_alias));
    if let Some(user) = &target.user {
        args.push("-l".to_owned());
        args.push(user.clone());
    }
    if let Some(port) = target.port {
        args.push("-p".to_owned());
        args.push(port.to_string());
    }
    if let Some(identity) = &target.identity_file {
        option(
            &mut args,
            format!("IdentityFile={}", config_path("identity file", identity)?),
        );
        option(&mut args, "IdentitiesOnly=yes".to_owned());
    }
    args.push("--".to_owned());
    args.push(target.host.clone());
    Ok(args)
}

/// How long a detection, check or upload over `ssh` may take before it is abandoned.
const SSH_TIMEOUT: Duration = Duration::from_secs(60);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(300);

/// Run one remote command over `ssh`, optionally feeding stdin; resolves with stdout, fails otherwise.
async fn run_ssh(
    target: &SshTarget,
    command: &str,
    stdin: Option<Vec<u8>>,
    args: Option<Vec<String>>,
    timeout: Option<Duration>,
) -> Result<String, SshFailure> {
    let args = match args {
        Some(args) => args,
        None => ssh_arguments(target, true, None)?,
    };
    let timeout = timeout.unwrap_or(SSH_TIMEOUT);
    let mut child = Command::new(target.ssh.as_deref().unwrap_or("ssh"))
        .args(&args)
        .arg(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| SshFailure::Ssh {
            message: error.to_string(),
            exit_code: None,
            stderr: String::new(),
        })?;
    let mut child_stdin = child.stdin.take().expect("piped stdin");
    let mut child_stdout = child.stdout.take().expect("piped stdout");
    let mut child_stderr = child.stderr.take().expect("piped stderr");
    let input = stdin.unwrap_or_default();
    let feed = async move {
        let _ = child_stdin.write_all(&input).await;
        let _ = child_stdin.shutdown().await;
    };
    let read_out = async move {
        let mut out = Vec::new();
        let _ = child_stdout.read_to_end(&mut out).await;
        out
    };
    let read_err = async move {
        let mut out = Vec::new();
        let _ = child_stderr.read_to_end(&mut out).await;
        out
    };
    let run = async {
        let (_, stdout, stderr) = tokio::join!(feed, read_out, read_err);
        let status = child.wait().await;
        (status, stdout, stderr)
    };
    let (status, stdout, stderr) = match tokio::time::timeout(timeout, run).await {
        Ok(result) => result,
        Err(_) => {
            return Err(SshFailure::Ssh {
                message: format!(
                    "ssh {} did not finish within {} s",
                    target.host,
                    timeout.as_secs()
                ),
                exit_code: None,
                stderr: String::new(),
            });
        }
    };
    let output = String::from_utf8_lossy(&stdout).into_owned();
    let diagnostics = String::from_utf8_lossy(&stderr).into_owned();
    let code = status.map_err(|error| other(error.to_string()))?.code();
    if code == Some(0) {
        return Ok(output);
    }
    if diagnostics.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        return Err(SshFailure::HostKeyChanged(format!(
            "The host key of {} changed; remove the old key to continue",
            target.host
        )));
    }
    if diagnostics.contains("Host key verification failed")
        || (diagnostics.contains("No ") && diagnostics.contains(" host key is known"))
    {
        return Err(SshFailure::HostKeyUnknown(format!(
            "The host key of {} is not trusted yet",
            target.host
        )));
    }
    Err(SshFailure::Ssh {
        message: format!(
            "ssh {} failed with exit code {}: {}",
            target.host,
            code.map(|code| code.to_string())
                .unwrap_or_else(|| "none".to_owned()),
            diagnostics.trim()
        ),
        exit_code: code,
        stderr: diagnostics,
    })
}

/// Connect once with `accept-new` against a temporary known-hosts file to capture the key the host presents, through
/// the same route as real connections. Returns its known-hosts lines and fingerprints. Showing a fingerprint is not
/// authentication: compare it with one obtained out of band before accepting it.
pub async fn scan_host_key(target: &SshTarget) -> Result<(Vec<String>, Vec<String>), SshFailure> {
    let directory =
        std::env::temp_dir().join(format!("pi-env-hostkey-{}", uuid::Uuid::new_v4().simple()));
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|e| other(e.to_string()))?;
    let result = async {
        let scanned = directory.join("known_hosts");
        let scanned_text = scanned.to_string_lossy().into_owned();
        // Authentication may fail without the key; the key is recorded before authentication.
        match run_ssh(
            target,
            "exit 0",
            None,
            Some(ssh_arguments(target, false, Some(&scanned_text))?),
            None,
        )
        .await
        {
            Ok(_) | Err(SshFailure::Ssh { .. }) | Err(SshFailure::HostKeyUnknown(_)) => {}
            Err(error) => return Err(error),
        }
        let lines: Vec<String> = match tokio::fs::read_to_string(&scanned).await {
            Ok(text) => text
                .split('\n')
                .filter(|line| !line.trim().is_empty())
                .map(str::to_owned)
                .collect(),
            Err(_) => Vec::new(),
        };
        if lines.is_empty() {
            return Err(other(format!("No host key received from {}", target.host)));
        }
        let output = Command::new("ssh-keygen")
            .arg("-lf")
            .arg(&scanned)
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|e| other(e.to_string()))?;
        let fingerprints = String::from_utf8_lossy(&output.stdout)
            .split('\n')
            .filter(|line| !line.trim().is_empty())
            .map(str::to_owned)
            .collect();
        Ok((lines, fingerprints))
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&directory).await;
    result
}

/// A known-hosts line for `alias`: `alias type key [comment]`, no markers, patterns or hashed names.
fn parse_host_key_line(alias: &str, line: &str) -> Result<(String, String), SshFailure> {
    let mut fields = line.split_whitespace();
    let (host, key_type, key) = (fields.next(), fields.next(), fields.next());
    let valid_type = |text: &str| {
        let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        (text.starts_with("ssh-") && text.chars().all(allowed))
            || (text.starts_with("ecdsa-sha2-") && text.chars().all(allowed))
            || (text.starts_with("sk-") && text.chars().all(|c| allowed(c) || c == '@' || c == '.'))
    };
    let valid_key = |text: &str| {
        let body = text.trim_end_matches('=');
        text.len() - body.len() <= 2
            && !body.is_empty()
            && body
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/')
    };
    match (host, key_type, key) {
        (Some(host), Some(key_type), Some(key))
            if host == alias && valid_type(key_type) && valid_key(key) =>
        {
            Ok((key_type.to_owned(), key.to_owned()))
        }
        _ => Err(other(format!("Not a host key line for {alias}: {line:?}"))),
    }
}

/// Known-hosts files being changed, so changes to one file happen one at a time.
fn known_hosts_lock(file: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
        .entry(file.to_owned())
        .or_default()
        .clone()
}

/// Rewrite the known-hosts file one change at a time, atomically.
async fn change_known_hosts(
    file: &str,
    change: impl FnOnce(Vec<String>) -> Result<Vec<String>, SshFailure>,
) -> Result<(), SshFailure> {
    let lock = known_hosts_lock(file);
    let _guard = lock.lock().await;
    let path = Path::new(file);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| other(e.to_string()))?;
    }
    let existing: Vec<String> = match tokio::fs::read_to_string(path).await {
        Ok(text) => text
            .split('\n')
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect(),
        Err(_) => Vec::new(),
    };
    let lines = change(existing)?;
    let temporary = format!(
        "{file}.{}.tmp",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    );
    let content = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    tokio::fs::write(&temporary, content)
        .await
        .map_err(|e| other(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ =
            tokio::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600)).await;
    }
    if let Err(error) = tokio::fs::rename(&temporary, path).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(other(error.to_string()));
    }
    Ok(())
}

/// Trust host-key lines from `scan_host_key` by adding them to the target's known-hosts file. Only plain lines for
/// the target's alias are accepted. A key that differs from a trusted key of the same type is refused with
/// `HostKeyChanged`; `forget_host_key` must remove the old keys first.
pub async fn accept_host_key(target: &SshTarget, lines: &[String]) -> Result<(), SshFailure> {
    let alias = target.host_key_alias.clone();
    let mut accepted = Vec::new();
    for line in lines {
        let (key_type, key) = parse_host_key_line(&alias, line)?;
        accepted.push((line.trim().to_owned(), key_type, key));
    }
    let host = target.host.clone();
    change_known_hosts(&target.known_hosts_file, move |existing| {
        let mut trusted: HashMap<String, String> = HashMap::new();
        for line in &existing {
            let mut fields = line.split_whitespace();
            if let (Some(line_host), Some(key_type), Some(key)) =
                (fields.next(), fields.next(), fields.next())
            {
                if line_host == alias {
                    trusted.insert(key_type.to_owned(), key.to_owned());
                }
            }
        }
        let mut added = Vec::new();
        for (line, key_type, key) in accepted {
            match trusted.get(&key_type) {
                Some(known) if *known == key => continue,
                Some(_) => {
                    return Err(SshFailure::HostKeyChanged(format!(
                        "The {key_type} host key of {host} changed; forget the old key first"
                    )));
                }
                None => {}
            }
            trusted.insert(key_type, key);
            added.push(line);
        }
        let mut all = existing;
        all.extend(added);
        Ok(all)
    })
    .await
}

/// Stop trusting every key stored for the target's alias.
pub async fn forget_host_key(target: &SshTarget) -> Result<(), SshFailure> {
    let alias = target.host_key_alias.clone();
    change_known_hosts(&target.known_hosts_file, move |existing| {
        Ok(existing
            .into_iter()
            .filter(|line| line.split_whitespace().next() != Some(alias.as_str()))
            .collect())
    })
    .await
}

/// POSIX detection, run by the remote login shell; a Windows host answers through PowerShell instead.
const POSIX_PROBE: &str = "sh -c 'echo PI-ENV-PROBE; uname -s; uname -m; uname -o 2>/dev/null || echo -; printf \"%s\\n\" \"$HOME\" \"${TMPDIR:--}\" \"${LD_PRELOAD:--}\"'";

fn powershell(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!(
        "powershell -NoProfile -NonInteractive -EncodedCommand {}",
        base64::engine::general_purpose::STANDARD.encode(utf16)
    )
}

fn windows_probe() -> String {
    powershell(
        "'PI-ENV-PROBE'; 'Windows'; [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString(); '-'; $HOME; '-'; '-'",
    )
}

fn normalize_arch(machine: &str) -> Result<&'static str, SshFailure> {
    match machine.to_lowercase().as_str() {
        "x86_64" | "amd64" | "x64" => Ok("x64"),
        "aarch64" | "arm64" => Ok("arm64"),
        _ => Err(other(format!("Unsupported remote architecture: {machine}"))),
    }
}

struct Probe {
    system: String,
    machine: String,
    os: String,
    home: String,
    tmpdir: String,
    preload: String,
}

fn parse_probe(target: &SshTarget, output: &str) -> Result<Probe, SshFailure> {
    // Login shells may print a banner first.
    let lines: Vec<&str> = output
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    let Some(start) = lines.iter().position(|line| *line == "PI-ENV-PROBE") else {
        return Err(other(format!(
            "Unexpected answer from {}: {}",
            target.host,
            output.trim()
        )));
    };
    let field = |index: usize, default: &str| {
        lines
            .get(start + 1 + index)
            .copied()
            .unwrap_or(default)
            .to_owned()
    };
    Ok(Probe {
        system: field(0, ""),
        machine: field(1, ""),
        os: field(2, ""),
        home: field(3, ""),
        tmpdir: field(4, "-"),
        preload: field(5, "-"),
    })
}

/// Termux works only with its own `TMPDIR` and with `termux-exec`, which makes `#!/usr/bin/env` shebangs work.
fn termux_warnings(probe: &Probe) -> Vec<String> {
    let mut warnings = Vec::new();
    if probe.tmpdir == "-" {
        warnings
            .push("TMPDIR is not set; Termux's sshd normally sets it to $PREFIX/tmp.".to_owned());
    }
    if !probe.preload.contains("termux-exec") {
        warnings.push("termux-exec is not loaded (LD_PRELOAD); scripts with #!/usr/bin/env shebangs will fail.".to_owned());
    }
    warnings.push("Android may suspend Termux; run termux-wake-lock on the device to keep the connection alive.".to_owned());
    warnings
}

/// Which system the target runs: `uname` through the login shell, or PowerShell on Windows.
pub async fn detect_platform(target: &SshTarget) -> Result<RemotePlatform, SshFailure> {
    let first = run_ssh(target, POSIX_PROBE, None, None, None).await;
    let mut probe = match first.and_then(|output| parse_probe(target, &output)) {
        Ok(probe) => probe,
        // cmd.exe or PowerShell as the remote shell: no `sh`, or one that gets the probe's quotes wrong.
        Err(error @ (SshFailure::HostKeyUnknown(_) | SshFailure::HostKeyChanged(_))) => {
            return Err(error);
        }
        Err(_) => parse_probe(
            target,
            &run_ssh(target, &windows_probe(), None, None, None).await?,
        )?,
    };
    // Git Bash as Windows' default SSH shell: ask PowerShell for Windows' own architecture and home spelling.
    if ["MINGW", "MSYS", "CYGWIN"]
        .iter()
        .any(|prefix| probe.system.starts_with(prefix))
    {
        probe = parse_probe(
            target,
            &run_ssh(target, &windows_probe(), None, None, None).await?,
        )?;
    }
    let arch = normalize_arch(&probe.machine)?.to_owned();
    let home = probe.home.clone();
    match probe.system.as_str() {
        "Windows" => {
            // cmd.exe expands %OS%; PowerShell prints it as is.
            let shell = if run_ssh(target, "echo %OS%", None, None, None)
                .await?
                .contains("Windows_NT")
            {
                "cmd"
            } else {
                "powershell"
            };
            Ok(RemotePlatform {
                platform: "windows".to_owned(),
                arch,
                home,
                shell: Some(shell.to_owned()),
                warnings: Vec::new(),
            })
        }
        "Darwin" => Ok(RemotePlatform {
            platform: "darwin".to_owned(),
            arch,
            home,
            shell: None,
            warnings: Vec::new(),
        }),
        "Linux" => {
            let android = probe.os == "Android";
            Ok(RemotePlatform {
                platform: if android { "android" } else { "linux" }.to_owned(),
                arch,
                home,
                shell: None,
                warnings: if android {
                    termux_warnings(&probe)
                } else {
                    Vec::new()
                },
            })
        }
        other_system => Err(other(format!("Unsupported remote system: {other_system}"))),
    }
}

fn executable_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

/// The daemon binary this package ships for a remote system: `<dir>/pi-env-<platform>-<arch>/pi-env[.exe]`, with
/// `<dir>` from `PI_ENV_DAEMON_DIR`, else `bin/` next to the running executable.
pub fn packaged_daemon(platform: &str, arch: &str) -> PathBuf {
    let root = std::env::var_os("PI_ENV_DAEMON_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| executable_dir().join("bin"));
    root.join(format!("pi-env-{platform}-{arch}"))
        .join(if platform == "windows" {
            "pi-env.exe"
        } else {
            "pi-env"
        })
}

/// The `pi-env-daemon` binary built for this machine, found next to the running executable (or its parent when the
/// executable is a test in `deps/`), e.g. for terminals of local sessions.
pub fn local_daemon() -> Result<PathBuf, SshFailure> {
    let name = if cfg!(windows) {
        "pi-env-daemon.exe"
    } else {
        "pi-env-daemon"
    };
    let dir = executable_dir();
    for candidate in [dir.join(name), dir.join("..").join(name)] {
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(other(format!("No pi-env daemon next to {}", dir.display())))
}

fn quote_posix(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn quote_powershell(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Where a daemon with this content lives on the remote machine: named by its SHA-256, so versions never collide.
fn daemon_path(remote: &RemotePlatform, sha256: &str) -> String {
    let name = format!("pi-env-{}", &sha256[..32]);
    if remote.platform == "windows" {
        format!("{}\\.pi\\mobile\\tools\\{name}.exe", remote.home)
    } else {
        format!("{}/.pi/mobile/tools/{name}", remote.home)
    }
}

const POSIX_HASH: &str = "hash() { if command -v sha256sum >/dev/null 2>&1; then sha256sum \"$1\" | cut -d' ' -f1; elif command -v shasum >/dev/null 2>&1; then shasum -a 256 \"$1\" | cut -d' ' -f1; elif command -v openssl >/dev/null 2>&1; then openssl dgst -sha256 \"$1\" | sed 's/.*= //'; else echo none; fi; }";

/// Whether the remote file has this content: `present`, `missing`, or (POSIX without a hash tool) `nohash`.
async fn check_daemon(
    target: &SshTarget,
    remote: &RemotePlatform,
    file: &str,
    sha256: &str,
) -> Result<String, SshFailure> {
    if remote.platform == "windows" {
        let check = powershell(&format!(
            "$f = {}; if ((Test-Path -LiteralPath $f) -and ((Get-FileHash -Algorithm SHA256 -LiteralPath $f).Hash.ToLower() -eq '{sha256}')) {{ 'present' }} else {{ 'missing' }}",
            quote_powershell(file)
        ));
        let output = run_ssh(target, &check, None, None, None).await?;
        return Ok(if output.trim().ends_with("present") {
            "present"
        } else {
            "missing"
        }
        .to_owned());
    }
    let check = format!(
        "{POSIX_HASH}; f={}; if [ -f \"$f\" ] && [ \"$(hash \"$f\")\" = {sha256} ]; then echo present; elif [ \"$(hash /dev/null)\" = none ]; then echo nohash; else echo missing; fi",
        quote_posix(file)
    );
    let output = run_ssh(
        target,
        &format!("sh -c {}", quote_posix(&check)),
        None,
        None,
        None,
    )
    .await?;
    Ok(output.trim().lines().last().unwrap_or("missing").to_owned())
}

/// Make sure the daemon is on the remote machine, verified by its SHA-256 before it ever runs, and remove daemons of
/// other contents. The upload goes to a new temporary file and is renamed into place only once its hash matches.
/// Returns the remote path of the binary.
pub async fn deploy_daemon(
    target: &SshTarget,
    remote: &RemotePlatform,
    binary: &Path,
) -> Result<String, SshFailure> {
    let bytes = tokio::fs::read(binary).await.map_err(|_| {
        other(format!(
            "No pi-env daemon for {}-{} at {}",
            remote.platform,
            remote.arch,
            binary.display()
        ))
    })?;
    let sha256 = hex::encode(Sha256::digest(&bytes));
    let file = daemon_path(remote, &sha256);
    match check_daemon(target, remote, &file, &sha256).await?.as_str() {
        "present" => return Ok(file),
        "nohash" => {
            return Err(other(format!(
                "{} has no sha256sum, shasum or openssl to verify pi-env",
                target.host
            )));
        }
        _ => {}
    }
    if remote.platform == "windows" {
        let upload = powershell(
            &[
                "$ErrorActionPreference = 'Stop'".to_owned(),
                format!("$f = {}", quote_powershell(&file)),
                "$d = Split-Path -Parent $f".to_owned(),
                "New-Item -ItemType Directory -Force -Path $d | Out-Null".to_owned(),
                "$t = Join-Path $d ('.pi-env-' + [guid]::NewGuid().ToString() + '.tmp')".to_owned(),
                // PowerShell reads redirected stdin itself, as text lines for `$input`, so the binary comes as base64
                // lines up to an end marker: Windows' sshd may never pass on the end of stdin.
                "$text = New-Object System.Text.StringBuilder".to_owned(),
                "foreach ($line in $input) { if ($line -eq 'PI-ENV-END') { break }; [void]$text.Append($line) }".to_owned(),
                "$bytes = [Convert]::FromBase64String($text.ToString())".to_owned(),
                "$out = [IO.File]::Open($t, 'CreateNew', 'Write', 'None'); $out.Write($bytes, 0, $bytes.Length); $out.Close()".to_owned(),
                format!("if ((Get-FileHash -Algorithm SHA256 -LiteralPath $t).Hash.ToLower() -ne '{sha256}') {{ Remove-Item -LiteralPath $t; throw 'pi-env upload is corrupt' }}"),
                "for ($i = 0; ; $i++) { try { Move-Item -Force -LiteralPath $t -Destination $f; break } catch { if ($i -ge 20) { throw }; Start-Sleep -Milliseconds 250 } }".to_owned(),
                "Get-ChildItem -LiteralPath $d -Filter 'pi-env-*.exe' | Where-Object { $_.FullName -ne $f } | ForEach-Object { Remove-Item -LiteralPath $_.FullName -ErrorAction SilentlyContinue }".to_owned(),
                "'deployed'".to_owned(),
            ]
            .join("; "),
        );
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let mut input = String::with_capacity(encoded.len() + encoded.len() / 76 + 16);
        for chunk in encoded.as_bytes().chunks(76) {
            input.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
            input.push('\n');
        }
        input.push_str("PI-ENV-END\n");
        run_ssh(
            target,
            &upload,
            Some(input.into_bytes()),
            None,
            Some(UPLOAD_TIMEOUT),
        )
        .await?;
        return Ok(file);
    }
    let upload = [
        "set -e".to_owned(),
        POSIX_HASH.to_owned(),
        format!("f={}", quote_posix(&file)),
        "d=$(dirname \"$f\")".to_owned(),
        "mkdir -p \"$d\"".to_owned(),
        "chmod 700 \"$d\"".to_owned(),
        "t=$(mktemp \"$d/.pi-env.XXXXXX\")".to_owned(),
        "cat > \"$t\"".to_owned(),
        format!("if [ \"$(hash \"$t\")\" != {sha256} ]; then rm -f \"$t\"; echo \"pi-env upload is corrupt\" >&2; exit 1; fi"),
        "chmod 700 \"$t\"".to_owned(),
        "mv -f \"$t\" \"$f\"".to_owned(),
        "for old in \"$d\"/pi-env-*; do [ \"$old\" = \"$f\" ] || rm -f \"$old\"; done".to_owned(),
        "echo deployed".to_owned(),
    ]
    .join("\n");
    run_ssh(
        target,
        &format!("sh -c {}", quote_posix(&upload)),
        Some(bytes),
        None,
        Some(UPLOAD_TIMEOUT),
    )
    .await?;
    Ok(file)
}

/// Options for `ssh_connection` and `connect_ssh`: the target, plus the binary to deploy.
#[derive(Clone, Default)]
pub struct SshConnectOptions {
    pub target: SshTarget,
    /// The daemon to deploy; default: the one `packaged_daemon` finds for the remote system.
    pub binary: Option<PathBuf>,
    /// POSIX: start the daemon through the user's login shell (`$SHELL -l`). Off by default.
    pub login_shell: bool,
    pub on_log: Option<LogCallback>,
}

/// The remote command that starts the daemon at `file`, before the `serve` arguments.
fn launch_command(remote: &RemotePlatform, file: &str, login_shell: bool) -> String {
    if remote.platform == "windows" {
        // PowerShell runs a quoted path only with the call operator; cmd.exe keeps one pair of quotes around a program.
        if remote.shell.as_deref() == Some("powershell") {
            return format!("& {}", quote_powershell(file));
        }
        return if file.contains(' ') {
            format!("\"{file}\"")
        } else {
            file.to_owned()
        };
    }
    // `$0` is the daemon, `"$@"` its arguments; `$SHELL` is the login shell's own name for itself.
    if login_shell {
        return format!(
            "exec \"$SHELL\" -lc 'exec \"$0\" \"$@\"' {}",
            quote_posix(file)
        );
    }
    quote_posix(file)
}

/// What an SSH connection learned about its remote system, and the daemon it verified last.
#[derive(Default)]
struct SshState {
    remote: Option<RemotePlatform>,
    verified: Option<String>,
}

fn ssh_connection_for(
    options: SshConnectOptions,
    state: Arc<tokio::sync::Mutex<SshState>>,
) -> Arc<Connection> {
    let on_log = options.on_log.clone();
    let options = Arc::new(options);
    let command = DaemonCommand::Dynamic(Arc::new(move || {
        let options = options.clone();
        let state = state.clone();
        Box::pin(async move {
            let mut state = state.lock().await;
            if state.remote.is_none() {
                let remote = detect_platform(&options.target)
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(on_log) = &options.on_log {
                    for warning in &remote.warnings {
                        on_log(&format!("{warning}\n"));
                    }
                }
                state.remote = Some(remote);
            }
            let remote = state.remote.clone().expect("detected");
            // A deployment that just verified the binary counts for the first start.
            let file = match state.verified.take() {
                Some(file) => file,
                None => {
                    let binary = options
                        .binary
                        .clone()
                        .unwrap_or_else(|| packaged_daemon(&remote.platform, &remote.arch));
                    deploy_daemon(&options.target, &remote, &binary)
                        .await
                        .map_err(|e| e.to_string())?
                }
            };
            let mut command = vec![
                options
                    .target
                    .ssh
                    .clone()
                    .unwrap_or_else(|| "ssh".to_owned()),
            ];
            command.extend(ssh_arguments(&options.target, true, None).map_err(|e| e.to_string())?);
            command.push(launch_command(&remote, &file, options.login_shell));
            Ok(command)
        })
    }));
    Connection::new(ConnectionOptions { command, on_log })
}

/// A lazily started SSH connection: see [`ssh_connection`].
pub struct LazySsh {
    pub connection: Arc<Connection>,
    state: Arc<tokio::sync::Mutex<SshState>>,
}

impl LazySsh {
    /// The detected remote system, once known.
    pub async fn remote(&self) -> Option<RemotePlatform> {
        self.state.lock().await.remote.clone()
    }
}

/// A `Connection` to the target that does nothing until its first request. Each start detects the remote system (the
/// first time), verifies the daemon and deploys it if it is missing or changed, then starts it over `ssh`. A failure
/// fails the requests waiting for that start with code `spawn_error` and the `ssh` diagnostics as message; the next
/// request tries again.
pub fn ssh_connection(options: SshConnectOptions) -> LazySsh {
    let state = Arc::new(tokio::sync::Mutex::new(SshState::default()));
    LazySsh {
        connection: ssh_connection_for(options, state.clone()),
        state,
    }
}

/// Detect the remote system and deploy the daemon now, then return a `Connection` that starts it over `ssh`.
/// Failures fail here: host keys must already be trusted (`scan_host_key`, `accept_host_key`), otherwise this fails
/// with `HostKeyUnknown`.
pub async fn connect_ssh(
    options: SshConnectOptions,
) -> Result<(Arc<Connection>, RemotePlatform), SshFailure> {
    let remote = detect_platform(&options.target).await?;
    let binary = options
        .binary
        .clone()
        .unwrap_or_else(|| packaged_daemon(&remote.platform, &remote.arch));
    let verified = deploy_daemon(&options.target, &remote, &binary).await?;
    if let Some(on_log) = &options.on_log {
        for warning in &remote.warnings {
            on_log(&format!("{warning}\n"));
        }
    }
    let state = Arc::new(tokio::sync::Mutex::new(SshState {
        remote: Some(remote.clone()),
        verified: Some(verified),
    }));
    Ok((ssh_connection_for(options, state), remote))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(dir: &Path) -> SshTarget {
        SshTarget {
            host: "gpu-box".to_owned(),
            known_hosts_file: dir.join("known_hosts").to_string_lossy().into_owned(),
            host_key_alias: "pi-env-test".to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn arguments_are_locked_down_and_validated() {
        let args = ssh_arguments(
            &SshTarget {
                port: Some(2222),
                user: Some("me".into()),
                ..target(Path::new("/k"))
            },
            true,
            None,
        )
        .unwrap();
        let text = args.join(" ");
        assert!(text.contains("BatchMode=yes") && text.contains("ClearAllForwardings=yes"));
        assert!(text.contains("StrictHostKeyChecking=yes"));
        assert!(text.contains("UserKnownHostsFile=\"/k/known_hosts\""));
        assert!(text.contains("-l me") && text.contains("-p 2222"));
        assert_eq!(&args[args.len() - 2..], ["--", "gpu-box"]);
        let lenient = ssh_arguments(&target(Path::new("/k")), false, Some("/tmp/x%y"))
            .unwrap()
            .join(" ");
        assert!(lenient.contains("StrictHostKeyChecking=accept-new"));
        assert!(lenient.contains("UserKnownHostsFile=\"/tmp/x%%y\""));
        for bad in ["-oProxyCommand=x", "a b", "", "a\nb"] {
            assert!(
                ssh_arguments(
                    &SshTarget {
                        host: bad.into(),
                        ..target(Path::new("/k"))
                    },
                    true,
                    None
                )
                .is_err()
            );
        }
        assert!(
            ssh_arguments(
                &SshTarget {
                    port: Some(0),
                    ..target(Path::new("/k"))
                },
                true,
                None
            )
            .is_err()
        );
    }

    // Port of "accepts only host keys for the alias and never replaces a trusted key silently".
    #[tokio::test]
    async fn accepts_only_host_keys_for_the_alias_and_never_replaces_a_trusted_key_silently() {
        let dir = tempfile::tempdir().unwrap();
        let scoped = target(dir.path());
        let first =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFirstFirstFirstFirstFirstFirstFirstFirst1";
        let second = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAISecondSecondSecondSecondSecondSecondSe2";
        assert!(
            accept_host_key(&scoped, &[format!("other-alias {first}")])
                .await
                .is_err()
        );
        assert!(
            accept_host_key(&scoped, &[format!("@cert-authority pi-env-test {first}")])
                .await
                .is_err()
        );
        let line = format!("pi-env-test {first}");
        let (a, b) = tokio::join!(
            accept_host_key(&scoped, std::slice::from_ref(&line)),
            accept_host_key(&scoped, std::slice::from_ref(&line))
        );
        a.unwrap();
        b.unwrap();
        let read = || std::fs::read_to_string(&scoped.known_hosts_file).unwrap();
        assert_eq!(read(), format!("pi-env-test {first}\n"));
        let changed = accept_host_key(&scoped, &[format!("pi-env-test {second}")]).await;
        assert!(matches!(changed, Err(SshFailure::HostKeyChanged(_))));
        forget_host_key(&scoped).await.unwrap();
        accept_host_key(&scoped, &[format!("pi-env-test {second}")])
            .await
            .unwrap();
        assert_eq!(read(), format!("pi-env-test {second}\n"));
    }

    #[test]
    fn launch_commands_quote_for_the_remote_shell() {
        let linux = RemotePlatform {
            platform: "linux".into(),
            arch: "x64".into(),
            home: "/home/a b".into(),
            shell: None,
            warnings: vec![],
        };
        assert_eq!(launch_command(&linux, "/h/it's", false), "'/h/it'\\''s'");
        assert!(launch_command(&linux, "/h/pi-env", true).starts_with("exec \"$SHELL\" -lc"));
        let windows = RemotePlatform {
            platform: "windows".into(),
            shell: Some("powershell".into()),
            ..linux
        };
        assert_eq!(
            launch_command(&windows, "C:\\a b\\pi-env.exe", false),
            "& 'C:\\a b\\pi-env.exe'"
        );
    }

    #[test]
    fn deployed_daemons_are_named_by_content() {
        let remote = RemotePlatform {
            platform: "linux".into(),
            arch: "x64".into(),
            home: "/home/me".into(),
            shell: None,
            warnings: vec![],
        };
        let sha = "0123456789abcdef".repeat(4);
        assert_eq!(
            daemon_path(&remote, &sha),
            "/home/me/.pi/mobile/tools/pi-env-0123456789abcdef0123456789abcdef"
        );
    }

    #[test]
    fn probe_output_may_follow_a_banner() {
        let output =
            "Welcome\r\nPI-ENV-PROBE\r\nLinux\r\naarch64\r\nAndroid\r\n/data/home\r\n-\r\n-\r\n";
        let probe = parse_probe(&SshTarget::default(), output).unwrap();
        assert_eq!(
            (
                probe.system.as_str(),
                probe.machine.as_str(),
                probe.os.as_str()
            ),
            ("Linux", "aarch64", "Android")
        );
        assert_eq!(termux_warnings(&probe).len(), 3);
        assert_eq!(normalize_arch("AMD64").unwrap(), "x64");
        assert!(normalize_arch("riscv64").is_err());
    }
}
