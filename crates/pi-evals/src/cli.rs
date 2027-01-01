//! Documentation-comparison CLI (port of `packages/evals/src/cli.ts`).
//!
//! Flags are unchanged: `--provider`, `--model`, `--runs-per-variant`,
//! `-t` / `--testNamePattern` (applied during discovery) and any
//! `*.docs.eval.ts` file path. `PI_PROVIDER`, `PI_MODEL` and
//! `PI_EVAL_RUNS_PER_VARIANT` supply defaults.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::docker::{
    build_images, create_dir_all_private, discover_cases, require_eval_auth_file, run_task,
    BuiltImages, DockerContext, ProcessRunner,
};
use crate::plan::{
    create_task_plan, parse_discovered_cases, DiscoveredEvalCase, EvalTask, RunnerError,
    DOCUMENTATION_VARIANTS,
};
use crate::report::{
    errored_observation, format_eval_comparison_report, read_task_observation,
    summarize_eval_observations, EvalComparisonReport, EvalObservation,
};

/// Suffix that marks a documentation-lift eval file.
pub const DOCS_EVAL_SUFFIX: &str = ".docs.eval.ts";

/// Path prefix of this crate inside the container image.
pub const CONTAINER_PACKAGE_PREFIX: &str = "/repo/pi-rust/crates/pi-evals/";

/// Parsed command line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EvalCliOptions {
    /// Provider id.
    pub provider: Option<String>,
    /// Model id.
    pub model: Option<String>,
    /// Repetitions per arm.
    pub runs_per_variant: u32,
    /// Explicit eval files.
    pub requested_files: Vec<String>,
    /// Arguments forwarded to discovery (name filters).
    pub discovery_args: Vec<String>,
}

fn fail<T>(message: impl Into<String>) -> Result<T, RunnerError> {
    Err(RunnerError::new(message))
}

/// Parse CLI arguments; `environment` looks up variables.
pub fn parse_eval_cli(
    args: &[String],
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<EvalCliOptions, RunnerError> {
    let mut provider: Option<String> = None;
    let mut model: Option<String> = None;
    let mut runs_text: Option<String> = None;
    let mut cli_selected_model = false;
    let mut requested_files = Vec::new();
    let mut discovery_args = Vec::new();

    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        if argument.ends_with(DOCS_EVAL_SUFFIX) {
            requested_files.push(argument.clone());
            index += 1;
            continue;
        }
        if argument == "-t" || argument == "--testNamePattern" {
            match args.get(index + 1).filter(|value| !value.is_empty()) {
                Some(value) => discovery_args.extend([argument.clone(), value.clone()]),
                None => return fail(format!("Missing value for {argument}.")),
            }
            index += 2;
            continue;
        }
        if argument.starts_with("--testNamePattern=") {
            if argument.len() == "--testNamePattern=".len() {
                return fail("Missing value for --testNamePattern.");
            }
            discovery_args.push(argument.clone());
            index += 1;
            continue;
        }

        let equals = argument.find('=');
        let name = equals.map_or(argument.as_str(), |position| &argument[..position]);
        if matches!(name, "--provider" | "--model" | "--runs-per-variant") {
            let value = match equals {
                Some(position) => Some(argument[position + 1..].to_string()),
                None => args.get(index + 1).cloned(),
            };
            let Some(value) = value
                .filter(|value| !value.is_empty() && !(equals.is_none() && value.starts_with('-')))
            else {
                return fail(format!("Missing value for {name}."));
            };
            match name {
                "--provider" => provider = Some(value),
                "--model" => model = Some(value),
                _ => runs_text = Some(value),
            }
            if name != "--runs-per-variant" {
                cli_selected_model = true;
            }
            index += if equals.is_none() { 2 } else { 1 };
            continue;
        }
        return fail(format!("Unsupported eval argument: {argument}"));
    }

    let trimmed = |value: Option<String>| {
        value
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    provider = trimmed(provider);
    model = trimmed(model);
    if cli_selected_model {
        if provider.is_none() || model.is_none() {
            return fail("CLI model selection requires both --provider and --model.");
        }
    } else {
        provider = trimmed(environment("PI_PROVIDER"));
        model = trimmed(environment("PI_MODEL"));
        if provider.is_some() != model.is_some() {
            return fail("Set both PI_PROVIDER and PI_MODEL, or neither.");
        }
    }

    let configured_runs = trimmed(runs_text.or_else(|| environment("PI_EVAL_RUNS_PER_VARIANT")));
    let runs_per_variant = match configured_runs {
        None => 1,
        Some(text) => match text.parse::<u32>() {
            Ok(runs) if runs >= 1 => runs,
            _ => return fail("Runs per variant must be a positive integer."),
        },
    };
    Ok(EvalCliOptions {
        provider,
        model,
        runs_per_variant,
        requested_files,
        discovery_args,
    })
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push("..");
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Package-relative, forward-slash path of an eval file.
pub fn container_path(package_root: &Path, path: &str) -> Result<String, RunnerError> {
    let absolute = lexical_normalize(&package_root.join(path));
    let Ok(relative) = absolute.strip_prefix(package_root) else {
        return fail(format!(
            "Eval file must be inside {}: {path}",
            package_root.display()
        ));
    };
    Ok(relative.to_string_lossy().replace('\\', "/"))
}

/// Convert a discovered in-container path to a package-relative one.
pub fn normalize_discovered_file(path: &str) -> Result<String, RunnerError> {
    match path.strip_prefix(CONTAINER_PACKAGE_PREFIX) {
        Some(rest) => Ok(rest.to_string()),
        None => fail(format!(
            "Discovered eval path is outside the container package: {path}"
        )),
    }
}

/// Require both arms to have discovered the same `(name, file)` cohort.
pub fn compare_discovery(
    left: &[DiscoveredEvalCase],
    right: &[DiscoveredEvalCase],
) -> Result<(), RunnerError> {
    let identities = |cases: &[DiscoveredEvalCase]| -> Result<Vec<String>, RunnerError> {
        let mut identities = cases
            .iter()
            .map(|case| {
                Ok(
                    serde_json::json!([case.full_name, normalize_discovered_file(&case.file)?])
                        .to_string(),
                )
            })
            .collect::<Result<Vec<_>, RunnerError>>()?;
        identities.sort();
        Ok(identities)
    };
    if identities(left)? != identities(right)? {
        return fail("Documentation variants discovered different eval cases.");
    }
    Ok(())
}

/// Find `evals/**/*.docs.eval.ts` under the package root.
pub fn glob_docs_eval_files(package_root: &Path) -> Vec<String> {
    WalkDir::new(package_root.join("evals"))
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_file()
                && entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(DOCS_EVAL_SUFFIX)
        })
        .filter_map(|entry| {
            entry
                .path()
                .strip_prefix(package_root)
                .ok()
                .map(|path| path.to_string_lossy().replace('\\', "/"))
        })
        .collect()
}

/// A fresh artifact directory name: `<iso timestamp with ':' -> '-'>_<uuid>`.
pub fn artifact_run_id() -> String {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    format!("{}_{}", now.replace(':', "-"), uuid::Uuid::new_v4())
}

/// Inputs of [`run_docs_comparison`] that come from the machine, not the CLI.
#[derive(Debug, Clone)]
pub struct DocsRunConfig {
    /// Crate directory.
    pub package_root: PathBuf,
    /// Repository root (docker build context).
    pub repository_root: PathBuf,
    /// `PI_CODING_AGENT_DIR`, when set.
    pub agent_dir: Option<PathBuf>,
    /// Home directory.
    pub home: Option<PathBuf>,
    /// Artifact owner uid and gid.
    pub artifact_owner: Option<(u32, u32)>,
    /// Artifact directory name under `.eval/`.
    pub run_id: String,
}

/// Result of a comparison run.
#[derive(Debug, Clone)]
pub struct DocsRunOutcome {
    /// Machine-readable report.
    pub report: EvalComparisonReport,
    /// Text report.
    pub report_text: String,
    /// Where artifacts were written.
    pub artifact_directory: PathBuf,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProtocolCase<'a> {
    eval_set: &'a str,
    case_id: &'a str,
    file: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Protocol<'a> {
    schema_version: u32,
    model: &'a str,
    runs_per_variant: u32,
    images: &'a BuiltImages,
    files: &'a [String],
    cases: Vec<ProtocolCase<'a>>,
    tasks: &'a [EvalTask],
}

fn io_error(path: &Path, error: std::io::Error) -> RunnerError {
    RunnerError::new(format!("{}: {error}", path.display()))
}

fn write_file(path: &Path, contents: &str) -> Result<(), RunnerError> {
    fs::write(path, contents).map_err(|error| io_error(path, error))
}

/// Run the whole paired comparison: build, discover, plan, run, report.
pub fn run_docs_comparison(
    runner: &dyn ProcessRunner,
    cli: &EvalCliOptions,
    config: &DocsRunConfig,
) -> Result<DocsRunOutcome, RunnerError> {
    let (Some(provider), Some(model)) = (&cli.provider, &cli.model) else {
        return fail("Set PI_PROVIDER and PI_MODEL, or pass --provider and --model.");
    };
    let model_identity = format!("{provider}/{model}");
    let package_root = &config.package_root;
    let requested = if cli.requested_files.is_empty() {
        glob_docs_eval_files(package_root)
    } else {
        cli.requested_files.clone()
    };
    let mut files = requested
        .iter()
        .map(|file| container_path(package_root, file))
        .collect::<Result<Vec<_>, _>>()?;
    files.sort();
    if files.is_empty() {
        return fail("No documentation eval files were selected.");
    }
    for file in &files {
        if !file.ends_with(DOCS_EVAL_SUFFIX) {
            return fail(format!(
                "Documentation runner cannot execute non-doc eval: {file}"
            ));
        }
    }

    let artifact_directory = package_root.join(".eval").join(&config.run_id);
    let auth_path = require_eval_auth_file(
        provider,
        config.agent_dir.as_deref(),
        config.home.as_deref(),
    )?;
    create_dir_all_private(&artifact_directory)?;
    let images = build_images(runner, package_root, &config.repository_root)?;
    if images.with_docs.id == images.without_docs.id {
        return fail("Documentation variants resolved to the same image.");
    }
    let docker = DockerContext {
        images: images.clone(),
        artifact_directory: artifact_directory.clone(),
        auth_path,
        provider: provider.clone(),
        model: model.clone(),
        runs_per_variant: cli.runs_per_variant,
        package_root: package_root.clone(),
        repository_root: config.repository_root.clone(),
        artifact_owner: config.artifact_owner,
    };

    let mut discoveries = Vec::new();
    for variant in DOCUMENTATION_VARIANTS {
        let path = discover_cases(runner, &docker, variant, &files, &cli.discovery_args)?;
        let text = fs::read_to_string(&path).map_err(|error| io_error(&path, error))?;
        let value = serde_json::from_str(&text)
            .map_err(|error| RunnerError::new(format!("{}: {error}", path.display())))?;
        discoveries.push(parse_discovered_cases(&value)?);
    }
    compare_discovery(&discoveries[0], &discoveries[1])?;
    let cases = discoveries[0]
        .iter()
        .map(|case| {
            Ok(DiscoveredEvalCase {
                file: normalize_discovered_file(&case.file)?,
                ..case.clone()
            })
        })
        .collect::<Result<Vec<_>, RunnerError>>()?;
    if cases.is_empty() {
        return fail("No documentation eval cases matched the selection.");
    }
    let tasks = create_task_plan(&cases, &model_identity, cli.runs_per_variant)?;

    let protocol = Protocol {
        schema_version: 1,
        model: &model_identity,
        runs_per_variant: cli.runs_per_variant,
        images: &images,
        files: &files,
        cases: cases
            .iter()
            .map(|case| ProtocolCase {
                eval_set: &case.eval_set,
                case_id: &case.case_id,
                file: &case.file,
            })
            .collect(),
        tasks: &tasks,
    };
    let protocol_text =
        serde_json::to_string(&protocol).map_err(|e| RunnerError::new(e.to_string()))?;
    let protocol_digest = hex::encode(Sha256::digest(protocol_text.as_bytes()));
    let mut protocol_value =
        serde_json::to_value(&protocol).map_err(|e| RunnerError::new(e.to_string()))?;
    protocol_value["protocolDigest"] = serde_json::Value::String(protocol_digest.clone());
    write_file(
        &artifact_directory.join("protocol.json"),
        &format!("{}\n", pretty(&protocol_value)),
    )?;
    write_file(
        &artifact_directory.join("expected-runs.json"),
        &format!("{}\n", pretty(&tasks)),
    )?;

    let mut observations: Vec<EvalObservation> = Vec::new();
    for (index, task) in tasks.iter().enumerate() {
        println!(
            "\n[{}/{}] {} > {} | {} | {} | run {}",
            index + 1,
            tasks.len(),
            task.eval_set,
            task.case_id,
            task.variant.as_str(),
            task.model,
            task.run_number
        );
        let observation = match run_task(runner, &docker, task)? {
            Some(report_path) => read_task_observation(task, &report_path, &artifact_directory)?,
            None => errored_observation(task),
        };
        observations.push(observation);
        let lines: Vec<String> = observations
            .iter()
            .map(|item| serde_json::to_string(item).map_err(|e| RunnerError::new(e.to_string())))
            .collect::<Result<_, _>>()?;
        write_file(
            &artifact_directory.join("observations.jsonl"),
            &format!("{}\n", lines.join("\n")),
        )?;
    }

    let report =
        summarize_eval_observations(&protocol_digest, &tasks_identities(&tasks), &observations);
    let report_text = format_eval_comparison_report(&report);
    write_file(
        &artifact_directory.join("report.json"),
        &format!("{}\n", pretty(&report)),
    )?;
    write_file(
        &artifact_directory.join("report.txt"),
        &format!("{report_text}\n"),
    )?;
    println!("\n{report_text}");
    println!("\nArtifacts: {}", artifact_directory.display());
    Ok(DocsRunOutcome {
        report,
        report_text,
        artifact_directory,
    })
}

fn tasks_identities(tasks: &[EvalTask]) -> Vec<crate::report::ExpectedEvalRun> {
    tasks.iter().map(Into::into).collect()
}

fn pretty<T: Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::tests::{ok, MockRunner};
    use serde_json::json;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn parses_model_runs_files_and_filters() {
        let cli = parse_eval_cli(
            &args(&[
                "--provider",
                "openai",
                "--model=gpt",
                "evals/a.docs.eval.ts",
                "-t",
                "adds",
                "--testNamePattern=x",
                "--runs-per-variant",
                "5",
            ]),
            &no_env,
        )
        .unwrap();
        assert_eq!(cli.provider.as_deref(), Some("openai"));
        assert_eq!(cli.model.as_deref(), Some("gpt"));
        assert_eq!(cli.runs_per_variant, 5);
        assert_eq!(cli.requested_files, vec!["evals/a.docs.eval.ts"]);
        assert_eq!(
            cli.discovery_args,
            vec!["-t", "adds", "--testNamePattern=x"]
        );
    }

    #[test]
    fn falls_back_to_the_environment() {
        let env = |name: &str| match name {
            "PI_PROVIDER" => Some(" p ".to_string()),
            "PI_MODEL" => Some("m".to_string()),
            "PI_EVAL_RUNS_PER_VARIANT" => Some("3".to_string()),
            _ => None,
        };
        let cli = parse_eval_cli(&[], &env).unwrap();
        assert_eq!(
            (
                cli.provider.as_deref(),
                cli.model.as_deref(),
                cli.runs_per_variant
            ),
            (Some("p"), Some("m"), 3)
        );
        let cli = parse_eval_cli(&[], &no_env).unwrap();
        assert_eq!(
            (cli.provider, cli.model, cli.runs_per_variant),
            (None, None, 1)
        );
    }

    #[test]
    fn rejects_invalid_arguments() {
        let message = |list: &[&str], env: &dyn Fn(&str) -> Option<String>| {
            parse_eval_cli(&args(list), env).unwrap_err().0
        };
        assert_eq!(
            message(&["--provider"], &no_env),
            "Missing value for --provider."
        );
        assert_eq!(
            message(&["--model", "--provider"], &no_env),
            "Missing value for --model."
        );
        assert_eq!(message(&["-t"], &no_env), "Missing value for -t.");
        assert_eq!(
            message(&["--testNamePattern="], &no_env),
            "Missing value for --testNamePattern."
        );
        assert_eq!(
            message(&["--provider", "p"], &no_env),
            "CLI model selection requires both --provider and --model."
        );
        assert_eq!(
            message(&["--bogus"], &no_env),
            "Unsupported eval argument: --bogus"
        );
        assert_eq!(
            message(&["--runs-per-variant", "0"], &no_env),
            "Runs per variant must be a positive integer."
        );
        assert_eq!(
            message(&["--runs-per-variant=x"], &no_env),
            "Runs per variant must be a positive integer."
        );
        let only_provider = |name: &str| (name == "PI_PROVIDER").then(|| "p".to_string());
        assert_eq!(
            message(&[], &only_provider),
            "Set both PI_PROVIDER and PI_MODEL, or neither."
        );
    }

    #[test]
    fn contains_eval_files_inside_the_package() {
        let root = Path::new("/pkg");
        assert_eq!(
            container_path(root, "evals/../evals/a.docs.eval.ts").unwrap(),
            "evals/a.docs.eval.ts"
        );
        assert!(container_path(root, "../other/a.docs.eval.ts")
            .unwrap_err()
            .0
            .contains("must be inside"));
        assert_eq!(
            normalize_discovered_file("/repo/pi-rust/crates/pi-evals/evals/a.docs.eval.ts")
                .unwrap(),
            "evals/a.docs.eval.ts"
        );
        assert!(normalize_discovered_file("/elsewhere/a.ts").is_err());
    }

    fn case(file: &str) -> DiscoveredEvalCase {
        DiscoveredEvalCase {
            file: file.into(),
            full_name: "A > b".into(),
            eval_set: "A".into(),
            case_id: "b".into(),
        }
    }

    #[test]
    fn variants_must_discover_the_same_cohort() {
        let one = format!("{CONTAINER_PACKAGE_PREFIX}evals/a.docs.eval.ts");
        let two = format!("{CONTAINER_PACKAGE_PREFIX}evals/b.docs.eval.ts");
        assert!(compare_discovery(&[case(&one)], &[case(&one)]).is_ok());
        assert!(compare_discovery(&[case(&one)], &[case(&two)]).is_err());
        assert!(compare_discovery(&[case(&one)], &[]).is_err());
    }

    fn mounted_source(args: &[String]) -> PathBuf {
        let mount = args
            .iter()
            .find(|arg| arg.ends_with("target=/artifacts"))
            .unwrap();
        let source = mount
            .split("source=")
            .nth(1)
            .unwrap()
            .split(",target")
            .next()
            .unwrap();
        PathBuf::from(source)
    }

    fn vitest_report(model: &str, score: f64) -> String {
        json!({
            "testResults": [{ "assertionResults": [{
                "fullName": "Set case",
                "status": "passed",
                "meta": {
                    "eval": { "avgScore": score },
                    "harness": { "run": {
                        "usage": { "provider": "fixture", "model": model, "totalTokens": 10 },
                        "timings": { "totalMs": 5 },
                        "errors": [],
                    }},
                },
            }]}],
        })
        .to_string()
    }

    fn config(root: &Path) -> DocsRunConfig {
        DocsRunConfig {
            package_root: root.to_path_buf(),
            repository_root: root.to_path_buf(),
            agent_dir: Some(root.join("agent")),
            home: None,
            artifact_owner: None,
            run_id: "run-1".into(),
        }
    }

    fn setup() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("evals")).unwrap();
        fs::create_dir_all(root.path().join("agent")).unwrap();
        fs::write(root.path().join("evals/a.docs.eval.ts"), "").unwrap();
        fs::write(root.path().join("evals/helper.eval.ts"), "").unwrap();
        fs::write(root.path().join("agent/auth.json"), r#"{"fixture":{}}"#).unwrap();
        root
    }

    fn fixture_cli() -> EvalCliOptions {
        EvalCliOptions {
            provider: Some("fixture".into()),
            model: Some("model".into()),
            runs_per_variant: 1,
            ..EvalCliOptions::default()
        }
    }

    /// Mock docker: distinct image ids, discovery and task output written into
    /// the mounted artifact directory.
    fn docker_mock(task_model: &'static str, score_without: f64) -> MockRunner {
        MockRunner::new(move |_, args, capture| {
            if capture {
                return ok(&format!("sha256:{}\n", args.last().unwrap()));
            }
            if args[0] == "build" {
                return ok("");
            }
            let directory = mounted_source(args);
            if args.contains(&"--discover".to_string()) {
                let file = format!("{CONTAINER_PACKAGE_PREFIX}evals/a.docs.eval.ts");
                fs::write(
                    directory.join("discovered-tests.json"),
                    json!([{ "name": "Set > case", "file": file }]).to_string(),
                )
                .unwrap();
            } else {
                let without = args.iter().any(|arg| arg.contains("-without-docs:"));
                let score = if without { score_without } else { 1.0 };
                fs::write(
                    directory.join("vitest.json"),
                    vitest_report(task_model, score),
                )
                .unwrap();
            }
            ok("")
        })
    }

    #[test]
    fn globs_only_docs_eval_files() {
        let root = setup();
        assert_eq!(
            glob_docs_eval_files(root.path()),
            vec!["evals/a.docs.eval.ts"]
        );
    }

    #[test]
    fn runs_the_whole_comparison_against_a_mocked_docker() {
        let root = setup();
        let runner = docker_mock("model", 0.0);
        let outcome = run_docs_comparison(&runner, &fixture_cli(), &config(root.path())).unwrap();
        let directory = root.path().join(".eval/run-1");
        assert_eq!(outcome.artifact_directory, directory);
        let comparison = &outcome.report.comparisons[0];
        assert_eq!(
            (comparison.eval_set.as_str(), comparison.eligible_pairs),
            ("Set", 1)
        );
        assert_eq!(comparison.lift, Some(1.0));
        assert!(outcome.report.blocked_pairs.is_empty());
        for file in [
            "protocol.json",
            "expected-runs.json",
            "observations.jsonl",
            "report.json",
            "report.txt",
        ] {
            assert!(directory.join(file).is_file(), "missing {file}");
        }
        let protocol: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(directory.join("protocol.json")).unwrap())
                .unwrap();
        assert_eq!(protocol["model"], "fixture/model");
        assert_eq!(protocol["files"], json!(["evals/a.docs.eval.ts"]));
        assert_eq!(protocol["protocolDigest"].as_str().unwrap().len(), 64);
        assert_eq!(protocol["tasks"].as_array().unwrap().len(), 2);
        let observations = fs::read_to_string(directory.join("observations.jsonl")).unwrap();
        assert_eq!(observations.lines().count(), 2);
        // 2 builds + 2 inspects + 2 discoveries + 2 tasks.
        assert_eq!(runner.calls.borrow().len(), 8);
    }

    #[test]
    fn a_missing_arm_report_blocks_the_pair() {
        let root = setup();
        let runner = MockRunner::new(|_, args, capture| {
            if capture {
                return ok(&format!("sha256:{}\n", args.last().unwrap()));
            }
            if args[0] != "build" && args.contains(&"--discover".to_string()) {
                fs::write(
                    mounted_source(args).join("discovered-tests.json"),
                    json!([{ "name": "Set > case", "file": format!("{CONTAINER_PACKAGE_PREFIX}evals/a.docs.eval.ts") }])
                        .to_string(),
                )
                .unwrap();
            }
            ok("")
        });
        let outcome = run_docs_comparison(&runner, &fixture_cli(), &config(root.path())).unwrap();
        assert_eq!(outcome.report.blocked_pairs.len(), 1);
        assert_eq!(
            outcome.report.blocked_pairs[0].reasons,
            vec!["without_docs: errored", "with_docs: errored"]
        );
        assert!(outcome
            .report_text
            .contains("withheld because pairs are blocked"));
    }

    #[test]
    fn rejects_bad_selections_before_touching_docker() {
        let root = setup();
        let runner = MockRunner::new(|_, _, _| ok(""));
        let mut cli = fixture_cli();
        cli.requested_files = vec!["evals/helper.eval.ts".into()];
        let error = run_docs_comparison(&runner, &cli, &config(root.path())).unwrap_err();
        assert!(error.0.contains("cannot execute non-doc eval"));
        let error = run_docs_comparison(&runner, &EvalCliOptions::default(), &config(root.path()))
            .unwrap_err();
        assert!(error.0.contains("Set PI_PROVIDER and PI_MODEL"));
        let empty = tempfile::tempdir().unwrap();
        let error =
            run_docs_comparison(&runner, &fixture_cli(), &config(empty.path())).unwrap_err();
        assert_eq!(error.0, "No documentation eval files were selected.");
        assert!(runner.calls.borrow().is_empty());
    }

    #[test]
    fn identical_images_are_rejected() {
        let root = setup();
        let runner =
            MockRunner::new(|_, _, capture| ok(if capture { "sha256:same\n" } else { "" }));
        let error = run_docs_comparison(&runner, &fixture_cli(), &config(root.path())).unwrap_err();
        assert_eq!(
            error.0,
            "Documentation variants resolved to the same image."
        );
    }

    #[test]
    fn run_id_has_the_timestamp_and_uuid_shape() {
        let id = artifact_run_id();
        assert!(!id.contains(':'));
        assert!(id.contains('Z'));
        assert_eq!(id.split('_').count(), 2);
    }
}
