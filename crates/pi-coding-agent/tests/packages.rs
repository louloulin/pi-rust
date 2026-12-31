//! Integration tests for the Stage 11 `pi packages` ecosystem.
//!
//! The tests never touch the network: remote sources go through a mock
//! [`PackageFetcher`], and the CLI is exercised against a temporary
//! `PI_CODING_AGENT_DIR` (upstream's `pi install|remove|list` keep their
//! state in `<agentDir>/settings.json`; there is no `--dir` or `PI_HOME`).
//! The `version` / `list-models` / `install` / `remove` / `list` commands are
//! spawned as real processes so a regression back into interactive mode shows
//! up as a timeout.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pi_coding_agent::packages::{installer, InstallError, PackageFetcher, PackageSpec, Registry};
use tempfile::TempDir;

/// Hard ceiling for a spawned `pi` command. Reaching it means the binary
/// fell back into interactive mode.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

struct RunResult {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    elapsed: Duration,
}

fn pi_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pi"))
}

/// Spawn `pi <args>` with a null stdin and a bounded wall-clock budget.
fn run_pi(args: &[&str], cwd: &Path, home: &Path, pi_home: Option<&Path>) -> RunResult {
    let mut cmd = Command::new(pi_bin());
    cmd.args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match pi_home {
        Some(root) => {
            cmd.env("PI_HOME", root);
        }
        None => {
            cmd.env_remove("PI_HOME");
        }
    }
    spawn_and_capture(cmd, args)
}

/// Write a minimal `pi-package` fixture with one extension.
fn write_fixture(dir: &Path, name: &str) -> PathBuf {
    let package = dir.join(name);
    fs::create_dir_all(package.join("extensions")).expect("fixture extensions dir");
    fs::write(
        package.join("package.json"),
        format!(r#"{{"name":"{name}","keywords":["pi-package"]}}"#),
    )
    .expect("fixture package.json");
    fs::write(package.join("extensions/hello.js"), "export default {};\n")
        .expect("fixture extension");
    package
}

fn temp() -> TempDir {
    TempDir::with_prefix(format!("pi-packages-{}-", std::process::id())).expect("tempdir")
}

// ---------------------------------------------------------------------------
// CLI: install / list / registry / loader discovery
// ---------------------------------------------------------------------------

/// Packages recorded in `<agent_dir>/settings.json`.
fn settings_packages(agent_dir: &Path) -> Vec<serde_json::Value> {
    let raw = fs::read_to_string(agent_dir.join("settings.json")).expect("settings.json");
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("settings parse");
    parsed["packages"].as_array().cloned().unwrap_or_default()
}

#[test]
fn install_file_package_is_listed_and_discoverable() {
    let temp = temp();
    let agent_dir = temp.path().join("agent");
    let cwd = temp.path();
    let package = write_fixture(cwd, "hello-pkg");

    let install = run_pi_with_agent_dir(&["install", "./hello-pkg"], cwd, cwd, None, &agent_dir);
    assert_eq!(
        install.status.code(),
        Some(0),
        "install failed: stdout={:?} stderr={:?}",
        install.stdout,
        install.stderr
    );
    assert!(
        install.stdout.contains("Installed ./hello-pkg"),
        "{}",
        install.stdout
    );

    // Upstream records a local path in `settings.packages`, relative to the settings file.
    let packages = settings_packages(&agent_dir);
    assert_eq!(packages.len(), 1, "{packages:?}");
    let recorded = packages[0].as_str().expect("string source");
    assert_eq!(
        fs::canonicalize(agent_dir.join(recorded)).expect("recorded path resolves"),
        fs::canonicalize(&package).expect("fixture path"),
        "recorded {recorded:?}"
    );

    // `pi list` shows the source and the resolved package directory.
    let list = run_pi_with_agent_dir(&["list"], cwd, cwd, None, &agent_dir);
    assert_eq!(list.status.code(), Some(0), "stderr={:?}", list.stderr);
    assert!(list.stdout.contains("User packages:"), "{}", list.stdout);
    assert!(
        list.stdout.contains("hello-pkg"),
        "list output: {}",
        list.stdout
    );
    assert!(
        list.stdout.contains(package.to_str().unwrap()),
        "resolved path missing: {}",
        list.stdout
    );

    // Idempotent re-install does not append a second entry.
    let reinstall = run_pi_with_agent_dir(&["install", "./hello-pkg"], cwd, cwd, None, &agent_dir);
    assert_eq!(
        reinstall.status.code(),
        Some(0),
        "stderr={:?}",
        reinstall.stderr
    );
    assert_eq!(
        settings_packages(&agent_dir).len(),
        1,
        "re-install appended a duplicate"
    );
}

#[test]
fn remove_deletes_package_and_empties_registry() {
    let temp = temp();
    let agent_dir = temp.path().join("agent");
    let cwd = temp.path();
    write_fixture(cwd, "hello-pkg");

    let install = run_pi_with_agent_dir(&["install", "./hello-pkg"], cwd, cwd, None, &agent_dir);
    assert_eq!(
        install.status.code(),
        Some(0),
        "stderr={:?}",
        install.stderr
    );
    assert_eq!(settings_packages(&agent_dir).len(), 1);

    let remove = run_pi_with_agent_dir(&["remove", "./hello-pkg"], cwd, cwd, None, &agent_dir);
    assert_eq!(remove.status.code(), Some(0), "stderr={:?}", remove.stderr);
    assert!(remove.stdout.contains("Removed"), "{}", remove.stdout);
    assert!(
        settings_packages(&agent_dir).is_empty(),
        "settings.packages not emptied"
    );
    // A local path package is only unregistered; its files stay where they are.
    assert!(cwd.join("hello-pkg/package.json").is_file());

    let list = run_pi_with_agent_dir(&["list"], cwd, cwd, None, &agent_dir);
    assert_eq!(list.status.code(), Some(0), "stderr={:?}", list.stderr);
    assert!(
        list.stdout.contains("No packages installed."),
        "list not empty: {}",
        list.stdout
    );

    // Removing a missing package is a non-zero, non-hanging error.
    let missing = run_pi_with_agent_dir(&["remove", "npm:nope"], cwd, cwd, None, &agent_dir);
    assert_eq!(missing.status.code(), Some(1));
    let output = format!("{}{}", missing.stdout, missing.stderr);
    assert!(
        output.contains("No matching package found for npm:nope"),
        "{output}"
    );
}

#[test]
fn list_reports_packages_declared_in_settings() {
    let temp = temp();
    let home = temp.path();
    let cwd = temp.path();
    let agent_dir = home.join(".pi/agent");

    // The TypeScript binary's install layout: `settings.packages[]` plus a
    // package under `<agentDir>/npm/node_modules`. The registry this build's
    // `pi install` writes is deliberately absent — on a machine migrated from
    // pi TS it does not exist, and `pi list` used to report nothing at all
    // while the launcher went on to load the package.
    fs::create_dir_all(&agent_dir).expect("agent dir");
    fs::write(
        agent_dir.join("settings.json"),
        r#"{"packages":["npm:hello-npm",{"source":"npm:off-pkg","autoload":false}]}"#,
    )
    .expect("settings.json");
    let package = agent_dir.join("npm/node_modules/hello-npm");
    fs::create_dir_all(package.join("extensions")).expect("package dir");
    fs::write(
        package.join("package.json"),
        r#"{"name":"hello-npm","pi":{"extensions":["extensions/hello.js"]}}"#,
    )
    .expect("package.json");
    fs::write(package.join("extensions/hello.js"), "export default {};\n").expect("extension");
    // `off-pkg` has to exist on disk for its reason to be the one under
    // test: an absent package reports "not installed", which is a different
    // and less interesting outcome than "installed, and turned off".
    let off = agent_dir.join("npm/node_modules/off-pkg");
    fs::create_dir_all(off.join("extensions")).expect("off-pkg dir");
    fs::write(
        off.join("package.json"),
        r#"{"name":"off-pkg","pi":{"extensions":["extensions/hello.js"]}}"#,
    )
    .expect("off-pkg package.json");
    fs::write(off.join("extensions/hello.js"), "export default {};\n").expect("off-pkg extension");

    let list = run_pi_with_agent_dir(&["list"], cwd, home, None, &agent_dir);
    assert_eq!(list.status.code(), Some(0), "stderr={:?}", list.stderr);
    assert!(
        list.stdout.contains("hello-npm"),
        "an installed settings package was not listed: {}",
        list.stdout
    );
    assert!(
        list.stdout.contains("npm:hello-npm"),
        "the source spec is missing from the listing: {}",
        list.stdout
    );
    // Upstream marks an object-form entry (one that can carry filters) as filtered.
    assert!(
        list.stdout.contains("npm:off-pkg (filtered)"),
        "an object-form package is listed without its marker: {}",
        list.stdout
    );
}

/// [`run_pi`] with an explicit agent directory, for the cases where the
/// settings file rather than `PI_HOME` is the input under test.
fn run_pi_with_agent_dir(
    args: &[&str],
    cwd: &Path,
    home: &Path,
    pi_home: Option<&Path>,
    agent_dir: &Path,
) -> RunResult {
    let mut cmd = Command::new(pi_bin());
    cmd.args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .env("PI_CODING_AGENT_DIR", agent_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match pi_home {
        Some(root) => {
            cmd.env("PI_HOME", root);
        }
        None => {
            cmd.env_remove("PI_HOME");
        }
    }
    spawn_and_capture(cmd, args)
}

/// Run `pi <args>`, draining both pipes on their own threads. A child that
/// writes more than the pipe buffer blocks on the write, and a parent that
/// polls `try_wait()` without reading deadlocks until the timeout — which is
/// exactly what the harness is meant to detect, so the failure it reports
/// would be the wrong one.
fn spawn_and_capture(mut cmd: Command, args: &[&str]) -> RunResult {
    let mut child = cmd.spawn().expect("failed to spawn pi");
    let stdout_pipe = child.stdout.take().expect("piped stdout");
    let stderr_pipe = child.stderr.take().expect("piped stderr");
    let stdout_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut stdout_pipe = stdout_pipe;
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let stderr_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut stderr_pipe = stderr_pipe;
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });

    let start = Instant::now();
    loop {
        match child.try_wait().expect("try_wait") {
            Some(_) => break,
            None => {
                if start.elapsed() > COMMAND_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!(
                        "`pi {}` hung for {:?} (interactive regression)",
                        args.join(" "),
                        COMMAND_TIMEOUT
                    );
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
    let status = child.wait().expect("wait");
    let stdout =
        String::from_utf8_lossy(&stdout_reader.join().expect("stdout reader")).into_owned();
    let stderr =
        String::from_utf8_lossy(&stderr_reader.join().expect("stderr reader")).into_owned();
    RunResult {
        status,
        stdout,
        stderr,
        elapsed: start.elapsed(),
    }
}

#[test]
fn agent_dir_env_overrides_the_root() {
    let temp = temp();
    let agent_dir = temp.path().join("custom-agent");
    let cwd = temp.path();
    write_fixture(cwd, "hello-pkg");

    // `PI_HOME` is not an upstream variable: it must not move the state.
    let ignored_home = temp.path().join("pi-home");
    let install = run_pi_with_agent_dir(
        &["install", "./hello-pkg"],
        cwd,
        cwd,
        Some(&ignored_home),
        &agent_dir,
    );
    assert_eq!(
        install.status.code(),
        Some(0),
        "stderr={:?}",
        install.stderr
    );
    assert!(
        agent_dir.join("settings.json").is_file(),
        "PI_CODING_AGENT_DIR root not used"
    );
    assert!(!ignored_home.exists(), "PI_HOME must not be used");

    let list = run_pi_with_agent_dir(&["list"], cwd, cwd, None, &agent_dir);
    assert_eq!(list.status.code(), Some(0), "stderr={:?}", list.stderr);
    assert!(list.stdout.contains("hello-pkg"), "{}", list.stdout);
}

#[test]
fn invalid_spec_exits_one_and_names_the_spec() {
    let temp = temp();
    let agent_dir = temp.path().join("agent");
    // Upstream has no spec validation beyond the source kind: anything that is
    // not `npm:`, `git:`/URL or an existing local path fails as a missing
    // path, naming the source, and exits 1.
    for spec in [
        "some-bare-name",
        "npm:",
        "not-a-spec",
        "ftp://example.com/pkg",
        "./does-not-exist",
    ] {
        let result = run_pi_with_agent_dir(
            &["install", spec],
            temp.path(),
            temp.path(),
            None,
            &agent_dir,
        );
        assert_eq!(
            result.status.code(),
            Some(1),
            "spec {spec:?} should exit 1, got {:?} (stderr={:?})",
            result.status.code(),
            result.stderr
        );
        let output = format!("{}{}", result.stdout, result.stderr);
        assert!(output.contains(spec), "spec {spec:?} not named: {output}");
        assert!(!result.stderr.is_empty(), "spec {spec:?} produced no error");
    }
    assert!(
        !agent_dir.join("settings.json").exists() || settings_packages(&agent_dir).is_empty(),
        "a failed install must not be recorded"
    );
}

// ---------------------------------------------------------------------------
// Regression: these commands used to fall through to interactive mode
// ---------------------------------------------------------------------------

#[test]
fn version_list_and_models_do_not_enter_interactive_mode() {
    let temp = temp();
    let cwd = temp.path();

    let version = run_pi(&["version"], cwd, temp.path(), None);
    assert_eq!(
        version.status.code(),
        Some(0),
        "stderr={:?}",
        version.stderr
    );
    assert!(version.stdout.contains("pi "), "{}", version.stdout);
    assert!(version.stdout.contains("faux"), "{}", version.stdout);
    assert!(version.elapsed < COMMAND_TIMEOUT);

    let models = run_pi(&["list-models"], cwd, temp.path(), None);
    assert_eq!(models.status.code(), Some(0), "stderr={:?}", models.stderr);
    assert!(
        !models.stdout.trim().is_empty(),
        "list-models printed nothing"
    );

    let models_json = run_pi(&["list-models", "--output", "json"], cwd, temp.path(), None);
    assert_eq!(
        models_json.status.code(),
        Some(0),
        "stderr={:?}",
        models_json.stderr
    );
    let parsed: serde_json::Value =
        serde_json::from_str(models_json.stdout.trim()).expect("json output");
    assert!(parsed["models"].as_array().is_some_and(|m| !m.is_empty()));

    // Offline: `update-models` otherwise fetches the pi.dev catalogs.
    std::env::set_var("PI_OFFLINE", "1");
    let update = run_pi(&["update-models"], cwd, temp.path(), None);
    assert_eq!(update.status.code(), Some(0), "stderr={:?}", update.stderr);
    assert!(
        update.stdout.contains("Model catalogs refreshed"),
        "{}",
        update.stdout
    );
}

// ---------------------------------------------------------------------------
// Remote source path — exercised with an in-memory fetcher (no network)
// ---------------------------------------------------------------------------

struct MockFetcher;

impl PackageFetcher for MockFetcher {
    fn fetch(&self, spec: &PackageSpec, dest: &Path) -> Result<PathBuf, InstallError> {
        match spec {
            PackageSpec::Npm { name, .. } => {
                fs::create_dir_all(dest.join("extensions")).expect("mock extensions");
                fs::write(
                    dest.join("package.json"),
                    format!(r#"{{"name":"{name}","keywords":["pi-package"]}}"#),
                )
                .expect("mock package.json");
                fs::write(dest.join("extensions/mock.js"), "export default {};\n")
                    .expect("mock extension");
                Ok(dest.to_path_buf())
            }
            other => Err(InstallError::Fetch(format!(
                "mock fetcher does not handle {other:?}"
            ))),
        }
    }
}

#[test]
fn npm_install_uses_fetcher_and_stays_idempotent() {
    let temp = temp();
    let root = temp.path().join("pi-root");
    let cwd = temp.path();

    let first =
        installer::install(&root, cwd, "npm:@foo/bar@1.0.0", &MockFetcher).expect("install");
    assert_eq!(first.name, "@foo/bar");
    assert!(Path::new(&first.resolved)
        .join("extensions/mock.js")
        .is_file());
    assert_eq!(first.extensions.len(), 1);

    installer::install(&root, cwd, "npm:@foo/bar@1.0.0", &MockFetcher).expect("reinstall");
    let registry = Registry::load(&root).expect("registry");
    assert_eq!(registry.packages().len(), 1, "duplicate npm entry");

    let removed = installer::remove(&root, "npm:@foo/bar@1.0.0").expect("remove");
    assert!(removed);
    assert!(!root.join("packages/@foo-bar").exists());
    assert!(Registry::load(&root).expect("registry").is_empty());
}

#[test]
fn spec_parsing_covers_all_source_kinds() {
    assert!(matches!(
        PackageSpec::parse("npm:pkg"),
        Ok(PackageSpec::Npm { .. })
    ));
    assert!(matches!(
        PackageSpec::parse("git:host/user/repo@v1"),
        Ok(PackageSpec::Git { .. })
    ));
    assert!(matches!(
        PackageSpec::parse("https://host/user/repo"),
        Ok(PackageSpec::Https { .. })
    ));
    assert!(matches!(
        PackageSpec::parse("/tmp/pkg"),
        Ok(PackageSpec::File { .. })
    ));
    assert!(PackageSpec::parse("").is_err());
}
