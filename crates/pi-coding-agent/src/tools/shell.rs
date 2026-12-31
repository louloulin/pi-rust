//! Shell resolution and process execution shared by `bash`, `powershell`
//! and the user `!cmd` runner.
//!
//! Port of `utils/shell.ts` + `createLocalShellOperations`
//! (`core/tools/bash.ts`) + `waitForChildProcess` (`utils/child-process.ts`):
//!
//! * [`get_shell_config`]: settings `shellPath` → `/bin/bash` → `bash` on
//!   `PATH` → `sh` (Windows: Git Bash locations → `bash.exe` on `PATH`).
//! * [`shell_env`]: the process environment with `<agentDir>/bin` prepended
//!   to `PATH`, optionally with the session's `PI_*` variables.
//! * [`run_shell`]: spawn the shell in its own process group with stdout and
//!   stderr on **one** pipe (so their relative order is kept), stream the
//!   bytes to a sink, and on abort / timeout `SIGKILL` the whole group.
//!   After the shell exits, reading continues until the pipe falls idle for
//!   [`EXIT_STDIO_GRACE`], so a detached descendant that inherited the pipe
//!   cannot hang the call, while output still being written is not lost.

#![cfg(not(target_arch = "wasm32"))]

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::context::{SessionEnvironment, SESSION_ENVIRONMENT_KEYS};
use super::AbortLike;

/// How long to keep reading after the shell exited once no more output
/// arrives (upstream `EXIT_STDIO_GRACE_MS`).
pub const EXIT_STDIO_GRACE: Duration = Duration::from_millis(100);

/// Poll interval for abort / timeout / exit checks.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How to invoke a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellConfig {
    /// Shell executable.
    pub shell: PathBuf,
    /// Arguments placed before the command (`-c`).
    pub args: Vec<String>,
    /// Write the command to stdin instead of passing it as the last argument
    /// (the legacy WSL `bash.exe` needs `-s` + stdin).
    pub command_via_stdin: bool,
}

impl ShellConfig {
    fn bash(shell: PathBuf) -> Self {
        if is_legacy_wsl_bash_path(&shell) {
            Self {
                shell,
                args: vec!["-s".to_string()],
                command_via_stdin: true,
            }
        } else {
            Self {
                shell,
                args: vec!["-c".to_string()],
                command_via_stdin: false,
            }
        }
    }
}

fn is_legacy_wsl_bash_path(path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('/', "\\").to_lowercase();
    let Some(rest) = normalized.get(1..) else {
        return false;
    };
    normalized
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase())
        && (rest == ":\\windows\\system32\\bash.exe" || rest == ":\\windows\\sysnative\\bash.exe")
}

/// Resolve the shell (upstream `getShellConfig`).
pub fn get_shell_config(custom_shell_path: Option<&Path>) -> Result<ShellConfig, String> {
    if let Some(custom) = custom_shell_path {
        if custom.exists() {
            return Ok(ShellConfig::bash(custom.to_path_buf()));
        }
        return Err(format!("Custom shell path not found: {}", custom.display()));
    }

    #[cfg(windows)]
    {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(dir) = std::env::var_os("ProgramFiles") {
            candidates.push(PathBuf::from(dir).join("Git").join("bin").join("bash.exe"));
        }
        if let Some(dir) = std::env::var_os("ProgramFiles(x86)") {
            candidates.push(PathBuf::from(dir).join("Git").join("bin").join("bash.exe"));
        }
        if let Some(found) = candidates.iter().find(|path| path.exists()) {
            return Ok(ShellConfig::bash(found.clone()));
        }
        if let Some(found) = find_executable_on_path("bash.exe") {
            return Ok(ShellConfig::bash(found));
        }
        let searched = candidates
            .iter()
            .map(|path| format!("  {}", path.display()))
            .collect::<Vec<_>>()
            .join("\n");
        Err(format!(
            "No bash shell found. Options:\n  1. Install Git for Windows: https://git-scm.com/download/win\n  2. Add your bash to PATH (Cygwin, MSYS2, etc.)\n  3. Set shellPath in settings.json\n\nSearched Git Bash in:\n{searched}"
        ))
    }

    #[cfg(not(windows))]
    {
        let system_bash = Path::new("/bin/bash");
        if system_bash.exists() {
            return Ok(ShellConfig::bash(system_bash.to_path_buf()));
        }
        if let Some(found) = find_executable_on_path("bash") {
            return Ok(ShellConfig::bash(found));
        }
        Ok(ShellConfig {
            shell: PathBuf::from("sh"),
            args: vec!["-c".to_string()],
            command_via_stdin: false,
        })
    }
}

/// Resolve PowerShell, preferring PowerShell 7 (upstream
/// `getPowerShellConfig`).
#[cfg(windows)]
pub fn get_powershell_config() -> Result<ShellConfig, String> {
    let shell = find_executable_on_path("pwsh.exe")
        .or_else(|| find_executable_on_path("powershell.exe"))
        .ok_or_else(|| {
            "No PowerShell executable found. Install PowerShell or add powershell.exe/pwsh.exe to PATH."
                .to_string()
        })?;
    Ok(ShellConfig {
        shell,
        args: [
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
        ]
        .iter()
        .map(|arg| arg.to_string())
        .collect(),
        command_via_stdin: false,
    })
}

/// First `PATH` entry containing an existing `executable`.
fn find_executable_on_path(executable: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(executable))
        .find(|candidate| candidate.is_file())
}

/// `<agentDir>/bin`, where pi keeps managed binaries (upstream `getBinDir`).
pub fn bin_dir() -> PathBuf {
    crate::paths::agent_dir_or_default().join("bin")
}

/// Which `PI_*` session variables a shell sees.
#[derive(Debug, Clone, Copy)]
pub enum SessionVariables<'a> {
    /// Leave the inherited environment alone (user `!cmd`, upstream
    /// `getShellEnv()`).
    Inherit,
    /// Strip inherited `PI_*` session variables and export these instead,
    /// when known (the `bash` tool, upstream `resolveSpawnContext`).
    Session(Option<&'a SessionEnvironment>),
}

/// The environment a shell command runs with (upstream `getShellEnv`):
/// the process environment with `<agentDir>/bin` prepended to `PATH` unless
/// it is already there.
pub fn shell_env(session: SessionVariables<'_>) -> Vec<(OsString, OsString)> {
    let bin = bin_dir();
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let path_key = env
        .iter()
        .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case("path"))
        .map(|(key, _)| key.clone())
        .unwrap_or_else(|| OsString::from("PATH"));
    let current = env
        .iter()
        .find(|(key, _)| *key == path_key)
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    let has_bin = std::env::split_paths(&current).any(|entry| entry == bin);
    if !has_bin {
        let entries = std::iter::once(bin)
            .chain(std::env::split_paths(&current).filter(|entry| !entry.as_os_str().is_empty()));
        if let Ok(joined) = std::env::join_paths(entries) {
            env.retain(|(key, _)| *key != path_key);
            env.push((path_key, joined));
        }
    }
    if let SessionVariables::Session(session) = session {
        env.retain(|(key, _)| !SESSION_ENVIRONMENT_KEYS.iter().any(|k| key == k));
        if let Some(session) = session {
            env.extend(
                session
                    .variables()
                    .into_iter()
                    .map(|(key, value)| (OsString::from(key), OsString::from(value))),
            );
        }
    }
    env
}

/// Remove control characters (except tab, newline, carriage return) and the
/// U+FFF9..U+FFFB interlinear annotation characters (upstream
/// `sanitizeBinaryOutput`).
pub fn sanitize_binary_output(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            !matches!(c, '\u{00}'..='\u{08}' | '\u{0B}' | '\u{0C}' | '\u{0E}'..='\u{1F}' | '\u{FFF9}'..='\u{FFFB}')
        })
        .collect()
}

/// `SIGKILL` the process group led by `pid`, falling back to the process
/// itself (upstream `killProcessTree`). On Windows, `taskkill /F /T`.
pub fn kill_process_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{killpg, Signal};
        use nix::unistd::Pid;
        let Ok(pid) = i32::try_from(child.id()) else {
            let _ = child.kill();
            return;
        };
        if killpg(Pid::from_raw(pid), Signal::SIGKILL).is_err() {
            let _ = child.kill();
        }
    }
    #[cfg(windows)]
    {
        let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let taskkill = PathBuf::from(system_root)
            .join("System32")
            .join("taskkill.exe");
        let killed = Command::new(taskkill)
            .args(["/F", "/T", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !killed {
            let _ = child.kill();
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = child.kill();
    }
}

/// One shell invocation.
#[derive(Debug, Clone)]
pub struct ShellSpawn<'a> {
    /// Resolved shell.
    pub config: &'a ShellConfig,
    /// Command text (already prefixed with `shellCommandPrefix`).
    pub command: &'a str,
    /// Working directory.
    pub cwd: &'a Path,
    /// Complete environment for the child.
    pub env: Vec<(OsString, OsString)>,
    /// Name used in the missing-cwd error (`bash`, `PowerShell`).
    pub shell_name: &'a str,
}

/// How a shell run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellExit {
    /// Exited on its own. Signal terminations are reported as `128 + n`.
    Code(i32),
    /// The abort handle fired; the process group was killed.
    Aborted,
    /// The timeout elapsed; the process group was killed.
    TimedOut,
}

/// Run a shell command to completion, streaming merged stdout/stderr bytes
/// into `on_data`. Blocking: call it from `spawn_blocking`.
pub fn run_shell(
    spawn: ShellSpawn<'_>,
    abort: &AbortLike,
    timeout: Option<Duration>,
    on_data: &mut dyn FnMut(&[u8]),
) -> Result<ShellExit, String> {
    if abort.is_cancelled() {
        return Ok(ShellExit::Aborted);
    }
    if !spawn.cwd.exists() {
        return Err(format!(
            "Working directory does not exist: {}\nCannot execute {} commands.",
            spawn.cwd.display(),
            spawn.shell_name
        ));
    }

    let mut command = Command::new(&spawn.config.shell);
    command.args(&spawn.config.args);
    if !spawn.config.command_via_stdin {
        command.arg(spawn.command);
    }
    command
        .current_dir(spawn.cwd)
        .env_clear()
        .envs(spawn.env.iter().map(|(k, v)| (k, v)))
        .stdin(if spawn.config.command_via_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let readers = attach_output(&mut command, tx)?;
    let mut child = command
        .spawn()
        .map_err(|error| format!("Failed to spawn {}: {error}", spawn.config.shell.display()))?;
    // The command still owns the parent's copies of the pipe write ends;
    // dropping it closes them so EOF arrives once the child (and every
    // descendant holding the pipe) is gone.
    drop(command);
    readers.start(&mut child);

    if spawn.config.command_via_stdin {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(spawn.command.as_bytes());
        }
    }

    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    let mut pipe_open = true;
    let outcome = loop {
        if abort.is_cancelled() {
            kill_process_tree(&mut child);
            let _ = child.wait();
            break ShellExit::Aborted;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            kill_process_tree(&mut child);
            let _ = child.wait();
            break ShellExit::TimedOut;
        }
        if pipe_open {
            match rx.recv_timeout(POLL_INTERVAL) {
                Ok(chunk) => on_data(&chunk),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => pipe_open = false,
            }
        } else {
            std::thread::sleep(POLL_INTERVAL);
        }
        match child.try_wait() {
            Ok(Some(status)) => break ShellExit::Code(exit_code(status)),
            Ok(None) => {}
            Err(error) => return Err(format!("Failed to wait for shell: {error}")),
        }
    };

    // Keep reading until the pipe closes or falls idle, so output written
    // just before the exit (or by a descendant) is not cut off.
    // The idle timer re-arms on every chunk; an abort during the drain stops
    // it immediately.
    if pipe_open {
        while let Ok(chunk) = rx.recv_timeout(EXIT_STDIO_GRACE) {
            on_data(&chunk);
            if outcome != ShellExit::Aborted && abort.is_cancelled() {
                break;
            }
        }
    }
    Ok(outcome)
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    1
}

/// Reader threads for the child's output, started once the child exists.
struct OutputReaders {
    #[cfg(unix)]
    read_end: Option<std::fs::File>,
    tx: mpsc::Sender<Vec<u8>>,
}

impl OutputReaders {
    #[cfg_attr(not(unix), allow(unused_mut))]
    fn start(mut self, child: &mut Child) {
        #[cfg(unix)]
        if let Some(file) = self.read_end.take() {
            spawn_reader(file, self.tx.clone());
        }
        if let Some(stdout) = child.stdout.take() {
            spawn_reader(stdout, self.tx.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_reader(stderr, self.tx.clone());
        }
        // Dropping the last sender held here lets the channel disconnect as
        // soon as every reader hit EOF.
        drop(self.tx);
    }
}

/// Wire stdout + stderr. On Unix both go to the write end of one pipe, so
/// the bytes keep the order the child wrote them in; elsewhere two pipes
/// feed one channel.
fn attach_output(
    command: &mut Command,
    tx: mpsc::Sender<Vec<u8>>,
) -> Result<OutputReaders, String> {
    #[cfg(unix)]
    {
        let (read_end, write_end) =
            cloexec_pipe().map_err(|error| format!("Failed to create output pipe: {error}"))?;
        let write_clone = write_end
            .try_clone()
            .map_err(|error| format!("Failed to create output pipe: {error}"))?;
        command
            .stdout(Stdio::from(write_end))
            .stderr(Stdio::from(write_clone));
        Ok(OutputReaders {
            read_end: Some(std::fs::File::from(read_end)),
            tx,
        })
    }
    #[cfg(not(unix))]
    {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        Ok(OutputReaders { tx })
    }
}

#[cfg(unix)]
fn cloexec_pipe() -> std::io::Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
    {
        rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).map_err(std::io::Error::from)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "freebsd")))]
    {
        let (read_end, write_end) = rustix::pipe::pipe().map_err(std::io::Error::from)?;
        rustix::io::fcntl_setfd(&read_end, rustix::io::FdFlags::CLOEXEC)
            .map_err(std::io::Error::from)?;
        rustix::io::fcntl_setfd(&write_end, rustix::io::FdFlags::CLOEXEC)
            .map_err(std::io::Error::from)?;
        Ok((read_end, write_end))
    }
}

/// Read `pipe` to EOF on a dedicated thread. The thread ends at EOF, on a
/// read error, or once the receiver is gone; a descendant that keeps the
/// pipe open only parks this one idle thread.
fn spawn_reader(mut pipe: impl Read + Send + 'static, tx: mpsc::Sender<Vec<u8>>) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_drops_control_characters_but_keeps_whitespace() {
        assert_eq!(
            sanitize_binary_output("a\u{0}b\tc\nd\re\u{FFFA}"),
            "ab\tc\nd\re"
        );
    }

    #[test]
    fn shell_env_prepends_the_bin_dir_once() {
        let env = shell_env(SessionVariables::Inherit);
        let path = env
            .iter()
            .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case("path"))
            .map(|(_, value)| value.clone())
            .expect("PATH");
        let first = std::env::split_paths(&path).next().expect("entry");
        assert_eq!(first, bin_dir());
    }

    #[test]
    fn session_variables_replace_inherited_ones() {
        let session = SessionEnvironment {
            session_id: "abc".into(),
            ..Default::default()
        };
        let env = shell_env(SessionVariables::Session(Some(&session)));
        let ids: Vec<_> = env
            .iter()
            .filter(|(key, _)| key == "PI_SESSION_ID")
            .collect();
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].1, "abc");
    }
}
