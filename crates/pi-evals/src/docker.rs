//! Docker runner (port of `packages/evals/src/docker.ts`).
//!
//! Everything goes through the `docker` CLI via a [`ProcessRunner`], so tests
//! inject a mock and never execute Docker.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::plan::{DocumentationVariant, EvalTask, RunnerError};

/// Exit status plus captured stdout (empty unless capture was requested).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutput {
    /// Exit code; `1` when the process was killed by a signal.
    pub status: i32,
    /// Captured standard output.
    pub stdout: String,
}

/// Runs an external command. The real implementation spawns a process.
pub trait ProcessRunner {
    /// Run `command args...` in `cwd`. With `capture`, stdout is returned and
    /// stderr is inherited; otherwise all streams are inherited.
    fn run(
        &self,
        command: &str,
        args: &[String],
        cwd: &Path,
        capture: bool,
    ) -> Result<ProcessOutput, RunnerError>;
}

/// [`ProcessRunner`] backed by `std::process::Command`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemProcessRunner;

impl ProcessRunner for SystemProcessRunner {
    fn run(
        &self,
        command: &str,
        args: &[String],
        cwd: &Path,
        capture: bool,
    ) -> Result<ProcessOutput, RunnerError> {
        let mut process = Command::new(command);
        process.args(args).current_dir(cwd);
        if capture {
            process
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit());
        }
        let output = if capture {
            let output = process
                .output()
                .map_err(|error| RunnerError::new(format!("Cannot run {command}: {error}")))?;
            ProcessOutput {
                status: output.status.code().unwrap_or(1),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            }
        } else {
            let status = process
                .status()
                .map_err(|error| RunnerError::new(format!("Cannot run {command}: {error}")))?;
            ProcessOutput {
                status: status.code().unwrap_or(1),
                stdout: String::new(),
            }
        };
        Ok(output)
    }
}

/// A built image: tag plus content-addressed id.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BuiltImage {
    /// Image tag.
    pub name: String,
    /// Image id from `docker image inspect`.
    pub id: String,
}

/// The image of each documentation arm.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BuiltImages {
    /// Control image.
    pub without_docs: BuiltImage,
    /// Treatment image.
    pub with_docs: BuiltImage,
}

impl BuiltImages {
    /// Image for `variant`.
    pub fn get(&self, variant: DocumentationVariant) -> &BuiltImage {
        match variant {
            DocumentationVariant::WithoutDocs => &self.without_docs,
            DocumentationVariant::WithDocs => &self.with_docs,
        }
    }
}

/// Everything needed to start an arm container.
#[derive(Debug, Clone)]
pub struct DockerContext {
    /// Built images.
    pub images: BuiltImages,
    /// Run artifact directory.
    pub artifact_directory: PathBuf,
    /// Host `auth.json` mounted read-only.
    pub auth_path: PathBuf,
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub model: String,
    /// Repetitions per arm.
    pub runs_per_variant: u32,
    /// Crate directory (cwd of docker invocations, holds `docker/Dockerfile`).
    pub package_root: PathBuf,
    /// Repository root used as the build context.
    pub repository_root: PathBuf,
    /// Uid and gid that should own artifacts (unix only).
    pub artifact_owner: Option<(u32, u32)>,
}

/// Uid and gid of the current process, read from `/proc/self`.
#[cfg(unix)]
pub fn current_owner() -> Option<(u32, u32)> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata("/proc/self")
        .ok()
        .map(|meta| (meta.uid(), meta.gid()))
}

/// Uid and gid of the current process (unavailable off unix).
#[cfg(not(unix))]
pub fn current_owner() -> Option<(u32, u32)> {
    None
}

/// Create a directory (and parents) readable only by the owner.
pub fn create_dir_all_private(path: &Path) -> Result<(), RunnerError> {
    fs::create_dir_all(path)
        .map_err(|error| RunnerError::new(format!("Cannot create {}: {error}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn require_success(
    runner: &dyn ProcessRunner,
    cwd: &Path,
    command: &str,
    args: &[String],
) -> Result<(), RunnerError> {
    let output = runner.run(command, args, cwd, false)?;
    if output.status != 0 {
        return Err(RunnerError::new(format!(
            "{command} exited with status {}.",
            output.status
        )));
    }
    Ok(())
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

/// Build both images and record their ids.
pub fn build_images(
    runner: &dyn ProcessRunner,
    package_root: &Path,
    repository_root: &Path,
) -> Result<BuiltImages, RunnerError> {
    let digest = hex::encode(Sha256::digest(repository_root.to_string_lossy().as_bytes()));
    let prefix = format!("pi-evals-{}", &digest[..12]);
    let mut images = BuiltImages {
        without_docs: BuiltImage {
            name: format!("{prefix}-without-docs:local"),
            id: String::new(),
        },
        with_docs: BuiltImage {
            name: format!("{prefix}-with-docs:local"),
            id: String::new(),
        },
    };
    for variant in [
        DocumentationVariant::WithoutDocs,
        DocumentationVariant::WithDocs,
    ] {
        let name = images.get(variant).name.clone();
        let mut args = strings(&[
            "build",
            "--target",
            variant.as_str(),
            "--tag",
            &name,
            "--file",
        ]);
        args.push(
            package_root
                .join("docker")
                .join("Dockerfile")
                .to_string_lossy()
                .into_owned(),
        );
        args.push(repository_root.to_string_lossy().into_owned());
        require_success(runner, package_root, "docker", &args)?;
        let inspect = strings(&["image", "inspect", "--format", "{{.Id}}", &name]);
        let inspected = runner.run("docker", &inspect, package_root, true)?;
        let id = inspected.stdout.trim().to_string();
        if inspected.status != 0 || id.is_empty() {
            return Err(RunnerError::new(format!("Cannot inspect {name}.")));
        }
        match variant {
            DocumentationVariant::WithoutDocs => images.without_docs.id = id,
            DocumentationVariant::WithDocs => images.with_docs.id = id,
        }
    }
    Ok(images)
}

/// Resolve and validate `auth.json` for `provider`.
///
/// `agent_dir` is `PI_CODING_AGENT_DIR` when set; otherwise `home/.pi/agent`.
pub fn require_eval_auth_file(
    provider: &str,
    agent_dir: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf, RunnerError> {
    let directory = match (agent_dir, home) {
        (Some(directory), _) => directory.to_path_buf(),
        (None, Some(home)) => home.join(".pi").join("agent"),
        (None, None) => return Err(RunnerError::new("Cannot resolve the Pi agent directory.")),
    };
    let path = directory.join("auth.json");
    if !path.is_file() {
        return Err(RunnerError::new(format!(
            "Eval authentication file does not exist: {}",
            path.display()
        )));
    }
    let invalid = || {
        RunnerError::new(format!(
            "Eval authentication file is invalid: {}",
            path.display()
        ))
    };
    let credentials: Value =
        serde_json::from_str(&fs::read_to_string(&path).map_err(|_| invalid())?)
            .map_err(|_| invalid())?;
    if !credentials
        .as_object()
        .is_some_and(|object| object.contains_key(provider))
    {
        return Err(RunnerError::new(format!(
            "Eval authentication file has no credential for provider {provider}."
        )));
    }
    Ok(path)
}

fn environment(name: &str, value: &str) -> [String; 2] {
    ["--env".to_string(), format!("{name}={value}")]
}

fn docker_args(
    context: &DockerContext,
    variant: DocumentationVariant,
    output_directory: &Path,
    entrypoint_args: &[String],
) -> Result<Vec<String>, RunnerError> {
    create_dir_all_private(output_directory)?;
    let mut args = strings(&[
        "run",
        "--rm",
        "--read-only",
        "--tmpfs",
        "/tmp:rw,exec,mode=1777",
        "--tmpfs",
        "/repo/node_modules/.vite-temp:rw,exec,mode=1777",
        "--mount",
    ]);
    args.push(format!(
        "type=bind,source={},target=/artifacts",
        output_directory.display()
    ));
    args.extend(environment("PI_EVAL_ARTIFACT_DIR", "/artifacts"));
    args.extend(environment(
        "PI_EVAL_RUNS_PER_VARIANT",
        &context.runs_per_variant.to_string(),
    ));
    args.extend(environment("PI_EVAL_SANDBOX_UID", "65532"));
    args.extend(environment("PI_EVAL_SANDBOX_GID", "65532"));
    args.extend(environment("PI_PROVIDER", &context.provider));
    args.extend(environment("PI_MODEL", &context.model));
    if let Some((uid, gid)) = context.artifact_owner {
        args.extend(environment("PI_EVAL_ARTIFACT_UID", &uid.to_string()));
        args.extend(environment("PI_EVAL_ARTIFACT_GID", &gid.to_string()));
    }
    args.push("--mount".to_string());
    args.push(format!(
        "type=bind,source={},target=/run/pi-eval-secrets/auth.json,readonly",
        context.auth_path.display()
    ));
    args.push(context.images.get(variant).name.clone());
    args.extend_from_slice(entrypoint_args);
    Ok(args)
}

/// Run discovery in one arm and return the path of `discovered-tests.json`.
pub fn discover_cases(
    runner: &dyn ProcessRunner,
    context: &DockerContext,
    variant: DocumentationVariant,
    files: &[String],
    vitest_args: &[String],
) -> Result<PathBuf, RunnerError> {
    let output_directory = context
        .artifact_directory
        .join("discovery")
        .join(variant.as_str());
    let mut entrypoint = strings(&["--discover", "--project", "docs"]);
    entrypoint.extend_from_slice(files);
    entrypoint.extend_from_slice(vitest_args);
    let args = docker_args(context, variant, &output_directory, &entrypoint)?;
    let output = runner.run("docker", &args, &context.package_root, false)?;
    if output.status != 0 {
        return Err(RunnerError::new(format!(
            "{} eval discovery failed.",
            variant.as_str()
        )));
    }
    Ok(output_directory.join("discovered-tests.json"))
}

/// Directory name of a task: sha256 of its identity.
pub fn task_directory_name(task: &EvalTask) -> String {
    let identity = serde_json::json!([
        task.eval_set,
        task.case_id,
        task.variant.as_str(),
        task.model,
        task.run_number
    ])
    .to_string();
    hex::encode(Sha256::digest(identity.as_bytes()))
}

/// Escape regex metacharacters (`/[.*+?^${}()|[\]\\]/g`).
pub fn escape_regex(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if ".*+?^${}()|[]\\".contains(character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// Run one task in a fresh container. Returns the Vitest JSON path when the
/// container wrote one; a non-zero exit is tolerated (the arm is recorded).
pub fn run_task(
    runner: &dyn ProcessRunner,
    context: &DockerContext,
    task: &EvalTask,
) -> Result<Option<PathBuf>, RunnerError> {
    let output_directory = context
        .artifact_directory
        .join("tasks")
        .join(task_directory_name(task));
    let exact_name = format!(
        "^{}$",
        escape_regex(&format!("{} {}", task.eval_set, task.case_id))
    );
    let entrypoint = vec![
        "--project".to_string(),
        "docs".to_string(),
        task.file.clone(),
        "--testNamePattern".to_string(),
        exact_name,
    ];
    let args = docker_args(context, task.variant, &output_directory, &entrypoint)?;
    runner.run("docker", &args, &context.package_root, false)?;
    let report = output_directory.join("vitest.json");
    Ok(report.exists().then_some(report))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Records every call and answers from a closure.
    pub(crate) struct MockRunner {
        pub calls: RefCell<Vec<(String, Vec<String>, bool)>>,
        pub handler: Box<dyn Fn(&str, &[String], bool) -> ProcessOutput>,
    }

    impl MockRunner {
        pub fn new(handler: impl Fn(&str, &[String], bool) -> ProcessOutput + 'static) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                handler: Box::new(handler),
            }
        }
    }

    impl ProcessRunner for MockRunner {
        fn run(
            &self,
            command: &str,
            args: &[String],
            _cwd: &Path,
            capture: bool,
        ) -> Result<ProcessOutput, RunnerError> {
            self.calls
                .borrow_mut()
                .push((command.to_string(), args.to_vec(), capture));
            Ok((self.handler)(command, args, capture))
        }
    }

    pub(crate) fn ok(stdout: &str) -> ProcessOutput {
        ProcessOutput {
            status: 0,
            stdout: stdout.to_string(),
        }
    }

    fn images() -> BuiltImages {
        BuiltImages {
            without_docs: BuiltImage {
                name: "img-without".into(),
                id: "sha256:a".into(),
            },
            with_docs: BuiltImage {
                name: "img-with".into(),
                id: "sha256:b".into(),
            },
        }
    }

    fn context(directory: &Path) -> DockerContext {
        DockerContext {
            images: images(),
            artifact_directory: directory.join("artifacts"),
            auth_path: directory.join("auth.json"),
            provider: "fixture".into(),
            model: "model".into(),
            runs_per_variant: 3,
            package_root: directory.to_path_buf(),
            repository_root: directory.to_path_buf(),
            artifact_owner: Some((1000, 1001)),
        }
    }

    fn task(variant: DocumentationVariant) -> EvalTask {
        EvalTask {
            file: "evals/a.docs.eval.ts".into(),
            full_name: "Set.x > case (1)".into(),
            eval_set: "Set.x".into(),
            case_id: "case (1)".into(),
            variant,
            model: "fixture/model".into(),
            run_number: 2,
        }
    }

    #[test]
    fn builds_both_targets_and_inspects_their_ids() {
        let runner = MockRunner::new(|_, args, capture| {
            if capture {
                ok(&format!("sha256:{}\n", args.last().unwrap()))
            } else {
                ok("")
            }
        });
        let images = build_images(&runner, Path::new("/pkg"), Path::new("/repo")).unwrap();
        assert!(images.without_docs.name.ends_with("-without-docs:local"));
        assert!(images.with_docs.name.ends_with("-with-docs:local"));
        assert_eq!(
            images.with_docs.id,
            format!("sha256:{}", images.with_docs.name)
        );
        assert_ne!(images.with_docs.id, images.without_docs.id);
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0].1[..3], ["build", "--target", "without_docs"]);
        assert!(calls[0].1.contains(&"/pkg/docker/Dockerfile".to_string()));
        assert_eq!(calls[0].1.last().unwrap(), "/repo");
        assert_eq!(calls[2].1[..3], ["build", "--target", "with_docs"]);
    }

    #[test]
    fn fails_when_build_or_inspect_fails() {
        let failing = MockRunner::new(|_, _, _| ProcessOutput {
            status: 3,
            stdout: String::new(),
        });
        let error = build_images(&failing, Path::new("/pkg"), Path::new("/repo")).unwrap_err();
        assert_eq!(error.0, "docker exited with status 3.");
        let blank = MockRunner::new(|_, _, _| ok(""));
        let error = build_images(&blank, Path::new("/pkg"), Path::new("/repo")).unwrap_err();
        assert!(error.0.starts_with("Cannot inspect "));
    }

    #[test]
    fn discovery_runs_the_docs_project_with_hardened_flags() {
        let directory = tempfile::tempdir().unwrap();
        let context = context(directory.path());
        let runner = MockRunner::new(|_, _, _| ok(""));
        let files = vec!["evals/a.docs.eval.ts".to_string()];
        let filter = vec!["-t".to_string(), "x".to_string()];
        let path = discover_cases(
            &runner,
            &context,
            DocumentationVariant::WithDocs,
            &files,
            &filter,
        )
        .unwrap();
        assert_eq!(
            path,
            directory
                .path()
                .join("artifacts/discovery/with_docs/discovered-tests.json")
        );
        let calls = runner.calls.borrow();
        let args = &calls[0].1;
        assert_eq!(calls[0].0, "docker");
        assert_eq!(args[..3], ["run", "--rm", "--read-only"]);
        for expected in [
            "PI_EVAL_RUNS_PER_VARIANT=3",
            "PI_EVAL_SANDBOX_UID=65532",
            "PI_PROVIDER=fixture",
            "PI_MODEL=model",
            "PI_EVAL_ARTIFACT_UID=1000",
            "PI_EVAL_ARTIFACT_GID=1001",
            "PI_EVAL_ARTIFACT_DIR=/artifacts",
        ] {
            assert!(args.contains(&expected.to_string()), "missing {expected}");
        }
        assert!(args
            .iter()
            .any(|arg| arg.ends_with("target=/run/pi-eval-secrets/auth.json,readonly")));
        let image = args.iter().position(|arg| arg == "img-with").unwrap();
        assert_eq!(
            args[image + 1..],
            [
                "--discover",
                "--project",
                "docs",
                "evals/a.docs.eval.ts",
                "-t",
                "x"
            ]
        );
        assert!(context
            .artifact_directory
            .join("discovery/with_docs")
            .is_dir());
    }

    #[test]
    fn discovery_failure_names_the_variant() {
        let directory = tempfile::tempdir().unwrap();
        let runner = MockRunner::new(|_, _, _| ProcessOutput {
            status: 1,
            stdout: String::new(),
        });
        let error = discover_cases(
            &runner,
            &context(directory.path()),
            DocumentationVariant::WithoutDocs,
            &[],
            &[],
        )
        .unwrap_err();
        assert_eq!(error.0, "without_docs eval discovery failed.");
    }

    #[test]
    fn run_task_uses_an_exact_escaped_name_pattern_and_reports_the_json() {
        let directory = tempfile::tempdir().unwrap();
        let context = context(directory.path());
        let task = task(DocumentationVariant::WithoutDocs);
        let expected_dir = context
            .artifact_directory
            .join("tasks")
            .join(task_directory_name(&task));
        let writer_dir = expected_dir.clone();
        let runner = MockRunner::new(move |_, _, _| {
            fs::write(writer_dir.join("vitest.json"), "{}").unwrap();
            ProcessOutput {
                status: 1,
                stdout: String::new(),
            }
        });
        let report = run_task(&runner, &context, &task).unwrap();
        assert_eq!(report, Some(expected_dir.join("vitest.json")));
        let calls = runner.calls.borrow();
        let args = &calls[0].1;
        let image = args.iter().position(|arg| arg == "img-without").unwrap();
        assert_eq!(
            args[image + 1..],
            [
                "--project",
                "docs",
                "evals/a.docs.eval.ts",
                "--testNamePattern",
                "^Set\\.x case \\(1\\)$"
            ]
        );
    }

    #[test]
    fn run_task_without_a_report_returns_none() {
        let directory = tempfile::tempdir().unwrap();
        let runner = MockRunner::new(|_, _, _| ok(""));
        let report = run_task(
            &runner,
            &context(directory.path()),
            &task(DocumentationVariant::WithDocs),
        )
        .unwrap();
        assert_eq!(report, None);
    }

    #[test]
    fn task_directory_is_a_stable_sha256_of_the_identity() {
        let name = task_directory_name(&task(DocumentationVariant::WithDocs));
        assert_eq!(name.len(), 64);
        assert_eq!(
            name,
            task_directory_name(&task(DocumentationVariant::WithDocs))
        );
        assert_ne!(
            name,
            task_directory_name(&task(DocumentationVariant::WithoutDocs))
        );
    }

    #[test]
    fn auth_file_must_exist_parse_and_hold_the_provider() {
        let directory = tempfile::tempdir().unwrap();
        let agent = directory.path();
        let error = require_eval_auth_file("openai", Some(agent), None).unwrap_err();
        assert!(error
            .0
            .starts_with("Eval authentication file does not exist"));
        fs::write(agent.join("auth.json"), "not json").unwrap();
        let error = require_eval_auth_file("openai", Some(agent), None).unwrap_err();
        assert!(error.0.starts_with("Eval authentication file is invalid"));
        fs::write(agent.join("auth.json"), r#"{"anthropic":{}}"#).unwrap();
        let error = require_eval_auth_file("openai", Some(agent), None).unwrap_err();
        assert_eq!(
            error.0,
            "Eval authentication file has no credential for provider openai."
        );
        fs::write(agent.join("auth.json"), r#"{"openai":{"type":"api_key"}}"#).unwrap();
        assert_eq!(
            require_eval_auth_file("openai", Some(agent), None).unwrap(),
            agent.join("auth.json")
        );
        // Falls back to <home>/.pi/agent.
        fs::create_dir_all(agent.join(".pi/agent")).unwrap();
        fs::write(agent.join(".pi/agent/auth.json"), r#"{"openai":{}}"#).unwrap();
        assert!(require_eval_auth_file("openai", None, Some(agent)).is_ok());
        assert!(require_eval_auth_file("openai", None, None).is_err());
    }

    #[test]
    fn escapes_regex_metacharacters() {
        assert_eq!(
            escape_regex("a.b*c+d?e^f$g{h}i(j)k|l[m]n\\o"),
            "a\\.b\\*c\\+d\\?e\\^f\\$g\\{h\\}i\\(j\\)k\\|l\\[m\\]n\\\\o"
        );
    }
}
