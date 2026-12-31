//! Observations, paired comparison, and the text report (port of
//! `packages/evals/src/report.ts`).
//!
//! The TS runner reads native Vitest JSON through `@vitest-evals/core/node`.
//! There is no Rust equivalent of that package, so [`read_task_observation`]
//! reads the same Vitest JSON shape directly: one assertion whose `meta` holds
//! `eval.avgScore` and `harness.run.{usage,timings,artifacts,errors}`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::plan::{DocumentationVariant, EvalTask, RunnerError};

/// Artifact key under which a harness run stores the native session JSONL.
pub const PI_SESSION_SNAPSHOT_ARTIFACT: &str = "piSessionJsonl";

const CONTROL: DocumentationVariant = DocumentationVariant::WithoutDocs;
const TREATMENT: DocumentationVariant = DocumentationVariant::WithDocs;

/// Serialize an integral float as an integer so JSON matches JavaScript.
fn js_number(value: f64) -> serde_json::Number {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        serde_json::Number::from(value as i64)
    } else {
        serde_json::Number::from_f64(value).unwrap_or_else(|| serde_json::Number::from(0))
    }
}

fn ser_opt_f64<S: Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => js_number(*value).serialize(serializer),
        None => serializer.serialize_none(),
    }
}

/// Identity of one planned run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalRunIdentity {
    /// Eval set name.
    pub eval_set: String,
    /// Case name.
    pub case_id: String,
    /// Documentation arm.
    pub variant: DocumentationVariant,
    /// `provider/model`.
    pub model: String,
    /// 1-based repetition.
    pub run_number: u32,
}

/// Expected runs have the same shape as observations' identity.
pub type ExpectedEvalRun = EvalRunIdentity;

impl From<&EvalTask> for EvalRunIdentity {
    fn from(task: &EvalTask) -> Self {
        Self {
            eval_set: task.eval_set.clone(),
            case_id: task.case_id.clone(),
            variant: task.variant,
            model: task.model.clone(),
            run_number: task.run_number,
        }
    }
}

/// Optional operational metrics. Missing stays missing (never zero).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalMetrics {
    /// Input tokens.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_opt_f64"
    )]
    pub input_tokens: Option<f64>,
    /// Output tokens.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_opt_f64"
    )]
    pub output_tokens: Option<f64>,
    /// Cache read tokens.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_opt_f64"
    )]
    pub cache_read_tokens: Option<f64>,
    /// Cache write tokens.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_opt_f64"
    )]
    pub cache_write_tokens: Option<f64>,
    /// Total tokens.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_opt_f64"
    )]
    pub total_tokens: Option<f64>,
    /// Tool calls.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_opt_f64"
    )]
    pub tool_calls: Option<f64>,
    /// Wall-clock milliseconds.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_opt_f64"
    )]
    pub total_ms: Option<f64>,
    /// Estimated cost in USD.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_opt_f64"
    )]
    pub estimated_cost_usd: Option<f64>,
}

/// What happened to one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// Completed with a score.
    Scored,
    /// Completed without a score.
    Unscored,
    /// Skipped by the runner.
    Skipped,
    /// Still pending.
    Pending,
    /// Failed or unreadable.
    Errored,
}

impl Outcome {
    /// Wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scored => "scored",
            Self::Unscored => "unscored",
            Self::Skipped => "skipped",
            Self::Pending => "pending",
            Self::Errored => "errored",
        }
    }
}

/// One normalized run result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalObservation {
    /// Run identity.
    #[serde(flatten)]
    pub identity: EvalRunIdentity,
    /// Outcome.
    pub outcome: Outcome,
    /// Score in `[0, 1]`; present only when `outcome` is `scored`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_opt_f64"
    )]
    pub score: Option<f64>,
    /// Metrics.
    #[serde(flatten)]
    pub metrics: EvalMetrics,
}

impl EvalObservation {
    fn bare(identity: EvalRunIdentity, outcome: Outcome) -> Self {
        Self {
            identity,
            outcome,
            score: None,
            metrics: EvalMetrics::default(),
        }
    }
}

/// Paired mean summary for one metric.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedMetricSummary {
    /// Pairs where both arms have the metric.
    pub eligible_pairs: usize,
    /// Control mean.
    #[serde(serialize_with = "ser_opt_f64")]
    pub control_mean: Option<f64>,
    /// Treatment mean.
    #[serde(serialize_with = "ser_opt_f64")]
    pub treatment_mean: Option<f64>,
    /// Treatment minus control.
    #[serde(serialize_with = "ser_opt_f64")]
    pub mean_delta: Option<f64>,
}

/// Diagnostic flag on a comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ComparisonFlag {
    /// Equal pass rates.
    #[serde(rename = "no-lift")]
    NoLift,
    /// Treatment worse than control.
    #[serde(rename = "negative-delta")]
    NegativeDelta,
    /// Control passes everything.
    #[serde(rename = "control-saturated")]
    ControlSaturated,
    /// Treatment passes everything.
    #[serde(rename = "treatment-saturated")]
    TreatmentSaturated,
    /// A case/arm produced both pass and fail.
    #[serde(rename = "flaky")]
    Flaky,
}

impl ComparisonFlag {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoLift => "no-lift",
            Self::NegativeDelta => "negative-delta",
            Self::ControlSaturated => "control-saturated",
            Self::TreatmentSaturated => "treatment-saturated",
            Self::Flaky => "flaky",
        }
    }
}

/// Per-eval-set comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalSetComparison {
    /// Eval set.
    pub eval_set: String,
    /// All pairs planned.
    pub total_pairs: usize,
    /// Pairs with two scored arms.
    pub eligible_pairs: usize,
    /// Pairs that could not be compared.
    pub blocked_pairs: usize,
    /// Control pass rate (withheld when any pair is blocked).
    #[serde(serialize_with = "ser_opt_f64")]
    pub control_pass_rate: Option<f64>,
    /// Treatment pass rate.
    #[serde(serialize_with = "ser_opt_f64")]
    pub treatment_pass_rate: Option<f64>,
    /// Treatment minus control pass rate.
    #[serde(serialize_with = "ser_opt_f64")]
    pub lift: Option<f64>,
    /// Flags.
    pub flags: Vec<ComparisonFlag>,
    /// Token delta.
    pub total_tokens: PairedMetricSummary,
    /// Tool-call delta.
    pub tool_calls: PairedMetricSummary,
    /// Latency delta.
    pub total_ms: PairedMetricSummary,
    /// Cost delta.
    pub estimated_cost_usd: PairedMetricSummary,
}

/// A pair withheld from comparison, with reasons.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedPair {
    /// Eval set.
    pub eval_set: String,
    /// Case.
    pub case_id: String,
    /// Model.
    pub model: String,
    /// Run number.
    pub run_number: u32,
    /// Why it is blocked.
    pub reasons: Vec<String>,
}

/// Sum of one metric over the runs that reported it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationalMetricTotal {
    /// Runs that reported the metric.
    pub available_runs: usize,
    /// Sum, or `None` when no run reported it.
    #[serde(serialize_with = "ser_opt_f64")]
    pub total: Option<f64>,
}

/// Operational totals for one arm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VariantTotals {
    /// Arm.
    pub variant: DocumentationVariant,
    /// Observed runs.
    pub runs: usize,
    /// Input tokens.
    pub input_tokens: OperationalMetricTotal,
    /// Output tokens.
    pub output_tokens: OperationalMetricTotal,
    /// Cache read tokens.
    pub cache_read_tokens: OperationalMetricTotal,
    /// Cache write tokens.
    pub cache_write_tokens: OperationalMetricTotal,
    /// Total tokens.
    pub total_tokens: OperationalMetricTotal,
    /// Tool calls.
    pub tool_calls: OperationalMetricTotal,
    /// Milliseconds.
    pub total_ms: OperationalMetricTotal,
    /// Cost.
    pub estimated_cost_usd: OperationalMetricTotal,
}

/// The `report.json` document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalComparisonReport {
    /// Always 3.
    pub schema_version: u32,
    /// Digest of the protocol file.
    pub protocol_digest: String,
    /// Control arm.
    pub control: DocumentationVariant,
    /// Treatment arm.
    pub treatment: DocumentationVariant,
    /// Per-set comparisons.
    pub comparisons: Vec<EvalSetComparison>,
    /// Blocked pairs.
    pub blocked_pairs: Vec<BlockedPair>,
    /// Totals per arm (control first).
    pub operational_totals: Vec<VariantTotals>,
}

/// Map a Vitest status to a non-score outcome.
pub fn classify_case_status(status: &str) -> Option<Outcome> {
    match status {
        "failed" => Some(Outcome::Errored),
        "skipped" | "todo" | "disabled" => Some(Outcome::Skipped),
        "pending" => Some(Outcome::Pending),
        _ => None,
    }
}

/// Observation for a task whose arm produced no report.
pub fn errored_observation(task: &EvalTask) -> EvalObservation {
    EvalObservation::bare(task.into(), Outcome::Errored)
}

fn task_hash(task: &EvalTask) -> String {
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

fn persist_session(
    run: &Value,
    task: &EvalTask,
    artifact_directory: &Path,
) -> Result<(), RunnerError> {
    let Some(session) = run
        .pointer(&format!("/artifacts/{PI_SESSION_SNAPSHOT_ARTIFACT}"))
        .and_then(Value::as_str)
    else {
        return Ok(());
    };
    let directory = artifact_directory
        .join(task.variant.as_str())
        .join("sessions")
        .join(task_hash(task));
    let io = |error: std::io::Error| RunnerError::new(format!("Cannot persist session: {error}"));
    fs::create_dir_all(&directory).map_err(io)?;
    fs::write(directory.join("session.jsonl"), session).map_err(io)
}

/// `Ok(None)` for a missing value, `Err` for a present invalid one.
fn optional_metric(value: Option<&Value>) -> Result<Option<f64>, ()> {
    match value {
        None => Ok(None),
        Some(value) => match value.as_f64() {
            Some(number) if number.is_finite() && number >= 0.0 => Ok(Some(number)),
            _ => Err(()),
        },
    }
}

fn read_metrics(run: &Value) -> Result<EvalMetrics, ()> {
    let usage = run.get("usage");
    let field = |name: &str| usage.and_then(|usage| usage.get(name));
    let meta = |name: &str| usage.and_then(|usage| usage.pointer(&format!("/metadata/{name}")));
    Ok(EvalMetrics {
        input_tokens: optional_metric(field("inputTokens"))?,
        output_tokens: optional_metric(field("outputTokens"))?,
        cache_read_tokens: optional_metric(meta("cacheReadTokens"))?,
        cache_write_tokens: optional_metric(meta("cacheWriteTokens"))?,
        total_tokens: optional_metric(field("totalTokens"))?,
        tool_calls: optional_metric(field("toolCalls"))?,
        total_ms: optional_metric(run.pointer("/timings/totalMs"))?,
        estimated_cost_usd: optional_metric(meta("estimatedCostUsd"))?,
    })
}

/// Read one task's native Vitest JSON report into an observation.
///
/// Anything malformed, ambiguous, or mismatched becomes `errored`; only a
/// failure to persist the session artifact is an `Err`.
pub fn read_task_observation(
    task: &EvalTask,
    report_path: &Path,
    artifact_directory: &Path,
) -> Result<EvalObservation, RunnerError> {
    let identity: EvalRunIdentity = task.into();
    let errored = || Ok(EvalObservation::bare(identity.clone(), Outcome::Errored));
    let Some(report) = fs::read_to_string(report_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return errored();
    };
    let Some(results) = report.get("testResults").and_then(Value::as_array) else {
        return errored();
    };
    let assertions: Vec<&Value> = results
        .iter()
        .flat_map(|result| {
            result
                .get("assertionResults")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .collect();
    if assertions.len() != 1 {
        return errored();
    }
    let assertion = assertions[0];
    let reported_full_name = format!("{} {}", task.eval_set, task.case_id);
    if assertion.get("fullName").and_then(Value::as_str) != Some(reported_full_name.as_str()) {
        return errored();
    }
    let Some(status) = assertion.get("status").and_then(Value::as_str) else {
        return errored();
    };
    let status_outcome = classify_case_status(status);
    if let Some(outcome @ (Outcome::Skipped | Outcome::Pending)) = status_outcome {
        return Ok(EvalObservation::bare(identity, outcome));
    }
    let Some(run) = assertion
        .pointer("/meta/harness/run")
        .filter(|run| run.is_object())
    else {
        return errored();
    };
    persist_session(run, task, artifact_directory)?;
    let provider = run.pointer("/usage/provider").and_then(Value::as_str);
    let model = run.pointer("/usage/model").and_then(Value::as_str);
    let actual_model = match (provider, model) {
        (Some(provider), Some(model)) if !provider.is_empty() && !model.is_empty() => {
            Some(format!("{provider}/{model}"))
        }
        _ => None,
    };
    if actual_model.as_deref() != Some(task.model.as_str()) {
        return errored();
    }
    let Ok(metrics) = read_metrics(run) else {
        return errored();
    };
    let has_errors = run
        .get("errors")
        .and_then(Value::as_array)
        .is_some_and(|errors| !errors.is_empty());
    let with_metrics = |outcome, score| {
        Ok(EvalObservation {
            identity: identity.clone(),
            outcome,
            score,
            metrics: metrics.clone(),
        })
    };
    if status_outcome == Some(Outcome::Errored) || has_errors {
        return with_metrics(Outcome::Errored, None);
    }
    match assertion.pointer("/meta/eval/avgScore") {
        None | Some(Value::Null) => with_metrics(Outcome::Unscored, None),
        Some(value) => match value.as_f64() {
            Some(score) if score.is_finite() && (0.0..=1.0).contains(&score) => {
                with_metrics(Outcome::Scored, Some(score))
            }
            _ => with_metrics(Outcome::Errored, None),
        },
    }
}

struct Pair<'a> {
    control: &'a EvalObservation,
    treatment: &'a EvalObservation,
}

impl Pair<'_> {
    fn control_score(&self) -> f64 {
        self.control.score.unwrap_or(0.0)
    }
    fn treatment_score(&self) -> f64 {
        self.treatment.score.unwrap_or(0.0)
    }
}

struct PairGroup<'a> {
    eval_set: String,
    case_id: String,
    model: String,
    run_number: u32,
    expected: BTreeMap<DocumentationVariant, usize>,
    observations: BTreeMap<DocumentationVariant, Vec<&'a EvalObservation>>,
}

fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

/// `Number((a - b).toPrecision(15))`.
fn difference(treatment: f64, control: f64) -> f64 {
    format!("{:.14e}", treatment - control)
        .parse()
        .unwrap_or(treatment - control)
}

fn group_pairs<'a>(
    expected_runs: &[ExpectedEvalRun],
    observations: &'a [EvalObservation],
) -> Vec<PairGroup<'a>> {
    type Key = (String, String, String, u32);
    let mut groups: BTreeMap<Key, PairGroup<'a>> = BTreeMap::new();
    fn group<'g, 'a>(
        groups: &'g mut BTreeMap<Key, PairGroup<'a>>,
        identity: &EvalRunIdentity,
    ) -> &'g mut PairGroup<'a> {
        groups
            .entry((
                identity.eval_set.clone(),
                identity.case_id.clone(),
                identity.model.clone(),
                identity.run_number,
            ))
            .or_insert_with(|| PairGroup {
                eval_set: identity.eval_set.clone(),
                case_id: identity.case_id.clone(),
                model: identity.model.clone(),
                run_number: identity.run_number,
                expected: BTreeMap::new(),
                observations: BTreeMap::new(),
            })
    }
    for expected in expected_runs {
        *group(&mut groups, expected)
            .expected
            .entry(expected.variant)
            .or_insert(0) += 1;
    }
    for observation in observations {
        group(&mut groups, &observation.identity)
            .observations
            .entry(observation.identity.variant)
            .or_default()
            .push(observation);
    }
    // BTreeMap key order is (evalSet, caseId, model, runNumber), the TS sort.
    groups.into_values().collect()
}

fn resolve_pair<'a>(group: &PairGroup<'a>) -> Result<Pair<'a>, BlockedPair> {
    let mut reasons = Vec::new();
    for variant in [CONTROL, TREATMENT] {
        let expected = group.expected.get(&variant).copied().unwrap_or(0);
        let observed = group
            .observations
            .get(&variant)
            .map_or(&[][..], Vec::as_slice);
        let name = variant.as_str();
        if expected != 1 {
            reasons.push(format!("{name}: design expected 1 run, found {expected}"));
        }
        if observed.len() != expected {
            reasons.push(format!(
                "{name}: expected {expected} observation{}, found {}",
                if expected == 1 { "" } else { "s" },
                observed.len()
            ));
        }
        if expected == 1 && observed.len() == 1 && observed[0].outcome != Outcome::Scored {
            reasons.push(format!("{name}: {}", observed[0].outcome.as_str()));
        }
    }
    if !reasons.is_empty() {
        return Err(BlockedPair {
            eval_set: group.eval_set.clone(),
            case_id: group.case_id.clone(),
            model: group.model.clone(),
            run_number: group.run_number,
            reasons,
        });
    }
    Ok(Pair {
        control: group.observations[&CONTROL][0],
        treatment: group.observations[&TREATMENT][0],
    })
}

fn summarize_metric(
    pairs: &[Pair<'_>],
    select: impl Fn(&EvalObservation) -> Option<f64>,
) -> PairedMetricSummary {
    let mut control = Vec::new();
    let mut treatment = Vec::new();
    for pair in pairs {
        if let (Some(c), Some(t)) = (select(pair.control), select(pair.treatment)) {
            control.push(c);
            treatment.push(t);
        }
    }
    let control_mean = mean(&control);
    let treatment_mean = mean(&treatment);
    PairedMetricSummary {
        eligible_pairs: control.len(),
        control_mean,
        treatment_mean,
        mean_delta: control_mean
            .zip(treatment_mean)
            .map(|(control, treatment)| difference(treatment, control)),
    }
}

fn operational_total(
    runs: &[&EvalObservation],
    select: impl Fn(&EvalObservation) -> Option<f64>,
) -> OperationalMetricTotal {
    let values: Vec<f64> = runs.iter().filter_map(|run| select(run)).collect();
    OperationalMetricTotal {
        available_runs: values.len(),
        total: (!values.is_empty()).then(|| values.iter().sum()),
    }
}

fn variant_totals(
    observations: &[EvalObservation],
    variant: DocumentationVariant,
) -> VariantTotals {
    let runs: Vec<&EvalObservation> = observations
        .iter()
        .filter(|observation| observation.identity.variant == variant)
        .collect();
    VariantTotals {
        variant,
        runs: runs.len(),
        input_tokens: operational_total(&runs, |o| o.metrics.input_tokens),
        output_tokens: operational_total(&runs, |o| o.metrics.output_tokens),
        cache_read_tokens: operational_total(&runs, |o| o.metrics.cache_read_tokens),
        cache_write_tokens: operational_total(&runs, |o| o.metrics.cache_write_tokens),
        total_tokens: operational_total(&runs, |o| o.metrics.total_tokens),
        tool_calls: operational_total(&runs, |o| o.metrics.tool_calls),
        total_ms: operational_total(&runs, |o| o.metrics.total_ms),
        estimated_cost_usd: operational_total(&runs, |o| o.metrics.estimated_cost_usd),
    }
}

fn comparison_flags(
    pairs: &[Pair<'_>],
    control_pass_rate: Option<f64>,
    treatment_pass_rate: Option<f64>,
) -> Vec<ComparisonFlag> {
    let mut flags = Vec::new();
    if let (Some(control), Some(treatment)) = (control_pass_rate, treatment_pass_rate) {
        if control == treatment {
            flags.push(ComparisonFlag::NoLift);
        }
        if treatment < control {
            flags.push(ComparisonFlag::NegativeDelta);
        }
        if control == 1.0 {
            flags.push(ComparisonFlag::ControlSaturated);
        }
        if treatment == 1.0 {
            flags.push(ComparisonFlag::TreatmentSaturated);
        }
    }
    let mut outcomes: BTreeMap<(String, DocumentationVariant), BTreeSet<bool>> = BTreeMap::new();
    for pair in pairs {
        for (observation, score) in [
            (pair.control, pair.control_score()),
            (pair.treatment, pair.treatment_score()),
        ] {
            outcomes
                .entry((
                    observation.identity.case_id.clone(),
                    observation.identity.variant,
                ))
                .or_default()
                .insert(score >= 1.0);
        }
    }
    if outcomes.values().any(|values| values.len() > 1) {
        flags.push(ComparisonFlag::Flaky);
    }
    flags
}

/// Pair arms by exact identity and compute lift and efficiency deltas.
pub fn summarize_eval_observations(
    protocol_digest: &str,
    expected_runs: &[ExpectedEvalRun],
    observations: &[EvalObservation],
) -> EvalComparisonReport {
    let groups = group_pairs(expected_runs, observations);
    let mut blocked_pairs = Vec::new();
    let mut pairs_by_set: BTreeMap<String, Vec<Pair<'_>>> = BTreeMap::new();
    let mut totals_by_set: BTreeMap<String, usize> = BTreeMap::new();
    for group in &groups {
        *totals_by_set.entry(group.eval_set.clone()).or_insert(0) += 1;
        match resolve_pair(group) {
            Ok(pair) => pairs_by_set
                .entry(group.eval_set.clone())
                .or_default()
                .push(pair),
            Err(blocked) => blocked_pairs.push(blocked),
        }
    }
    let comparisons = totals_by_set
        .into_iter()
        .map(|(eval_set, total_pairs)| {
            let pairs = pairs_by_set.remove(&eval_set).unwrap_or_default();
            let blocked = total_pairs - pairs.len();
            let publish_headline = blocked == 0 && !pairs.is_empty();
            let rate = |pass: &dyn Fn(&Pair<'_>) -> bool| {
                publish_headline.then(|| {
                    pairs.iter().filter(|pair| pass(pair)).count() as f64 / pairs.len() as f64
                })
            };
            let control_pass_rate = rate(&|pair| pair.control_score() >= 1.0);
            let treatment_pass_rate = rate(&|pair| pair.treatment_score() >= 1.0);
            EvalSetComparison {
                eval_set,
                total_pairs,
                eligible_pairs: pairs.len(),
                blocked_pairs: blocked,
                control_pass_rate,
                treatment_pass_rate,
                lift: control_pass_rate
                    .zip(treatment_pass_rate)
                    .map(|(control, treatment)| difference(treatment, control)),
                flags: comparison_flags(&pairs, control_pass_rate, treatment_pass_rate),
                total_tokens: summarize_metric(&pairs, |o| o.metrics.total_tokens),
                tool_calls: summarize_metric(&pairs, |o| o.metrics.tool_calls),
                total_ms: summarize_metric(&pairs, |o| o.metrics.total_ms),
                estimated_cost_usd: summarize_metric(&pairs, |o| o.metrics.estimated_cost_usd),
            }
        })
        .collect();
    EvalComparisonReport {
        schema_version: 3,
        protocol_digest: protocol_digest.to_string(),
        control: CONTROL,
        treatment: TREATMENT,
        comparisons,
        blocked_pairs,
        operational_totals: vec![
            variant_totals(observations, CONTROL),
            variant_totals(observations, TREATMENT),
        ],
    }
}

fn percentage(value: Option<f64>) -> String {
    value.map_or_else(
        || "unavailable".into(),
        |value| format!("{:.1}%", value * 100.0),
    )
}

fn signed(value: f64, digits: usize) -> String {
    format!("{}{value:.digits$}", if value >= 0.0 { "+" } else { "" })
}

fn paired_metric(label: &str, metric: &PairedMetricSummary, unit: &str) -> String {
    match (metric.mean_delta, metric.control_mean, metric.treatment_mean) {
        (Some(delta), Some(control), Some(treatment)) => format!(
            "    {label:>10}  {}{unit} (with {treatment:.1}{unit}, without {control:.1}{unit}, {} pairs)",
            signed(delta, 1),
            metric.eligible_pairs
        ),
        _ => format!("    {label:>10}  unavailable"),
    }
}

fn js_integral_or_decimal(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn operational_metric(
    metric: &OperationalMetricTotal,
    runs: usize,
    format: impl Fn(f64) -> String,
) -> String {
    match metric.total {
        None => format!("unavailable (0/{runs} measured)"),
        Some(total) => {
            let coverage = if metric.available_runs == runs {
                String::new()
            } else {
                format!(" ({}/{runs} measured)", metric.available_runs)
            };
            format!("{}{coverage}", format(total))
        }
    }
}

/// Render the human-readable comparison. Empty when there are no comparisons.
pub fn format_eval_comparison_report(report: &EvalComparisonReport) -> String {
    if report.comparisons.is_empty() {
        return String::new();
    }
    let mut lines = vec!["\x1b[1mDocumentation Eval Comparisons\x1b[22m".to_string()];
    for comparison in &report.comparisons {
        lines.push(format!("  {}", comparison.eval_set));
        lines.push(format!(
            "         Pairs  {}/{} eligible",
            comparison.eligible_pairs, comparison.total_pairs
        ));
        match comparison.lift {
            None => lines.push(
                if comparison.blocked_pairs > 0 {
                    "     Pass rate  withheld because pairs are blocked"
                } else {
                    "     Pass rate  unavailable"
                }
                .to_string(),
            ),
            Some(lift) => lines.push(format!(
                "     Pass rate  {} pp (with {}, without {})",
                signed(lift * 100.0, 1),
                percentage(comparison.treatment_pass_rate),
                percentage(comparison.control_pass_rate)
            )),
        }
        if !comparison.flags.is_empty() {
            let flags: Vec<&str> = comparison.flags.iter().map(|flag| flag.as_str()).collect();
            lines.push(format!("         Flags  {}", flags.join(", ")));
        }
        lines.push(paired_metric("Tokens", &comparison.total_tokens, ""));
        lines.push(paired_metric("Tools", &comparison.tool_calls, ""));
        lines.push(paired_metric("Latency", &comparison.total_ms, "ms"));
        let cost = &comparison.estimated_cost_usd;
        match (cost.mean_delta, cost.control_mean, cost.treatment_mean) {
            (Some(delta), Some(control), Some(treatment)) => lines.push(format!(
                "     Est. cost  {}${:.4} (with ${treatment:.4}, without ${control:.4}, {} pairs)",
                if delta >= 0.0 { "+" } else { "-" },
                delta.abs(),
                cost.eligible_pairs
            )),
            _ => lines.push("     Est. cost  unavailable".to_string()),
        }
    }
    lines.push("  Operational totals".to_string());
    for totals in &report.operational_totals {
        let tokens = operational_metric(&totals.total_tokens, totals.runs, |total| {
            format!("{} tokens", js_integral_or_decimal(total))
        });
        let tools = operational_metric(&totals.tool_calls, totals.runs, |total| {
            format!("{} tools", js_integral_or_decimal(total))
        });
        let latency = operational_metric(&totals.total_ms, totals.runs, |total| {
            format!("{:.2}s", total / 1000.0)
        });
        let cost = operational_metric(&totals.estimated_cost_usd, totals.runs, |total| {
            format!("${total:.4} cost")
        });
        lines.push(format!(
            "    {}: {} runs, {tokens}, {tools}, {latency}, {cost}",
            totals.variant.as_str(),
            totals.runs
        ));
    }
    if !report.blocked_pairs.is_empty() {
        lines.push("  Blocked pairs".to_string());
        for blocked in &report.blocked_pairs {
            lines.push(format!(
                "    {}/{}/{}/run-{}: {}",
                blocked.eval_set,
                blocked.case_id,
                blocked.model,
                blocked.run_number,
                blocked.reasons.join("; ")
            ));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SESSION: &str = "{\"type\":\"session\"}\n";

    fn task() -> EvalTask {
        EvalTask {
            file: "evals/example.docs.eval.ts".into(),
            full_name: "Example workflow > handles the case".into(),
            eval_set: "Example workflow".into(),
            case_id: "handles the case".into(),
            variant: DocumentationVariant::WithoutDocs,
            model: "fixture/model".into(),
            run_number: 1,
        }
    }

    fn strip_ansi(text: &str) -> String {
        text.replace("\x1b[1m", "").replace("\x1b[22m", "")
    }

    fn write_report(status: &str, meta: Value) -> (tempfile::TempDir, std::path::PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vitest.json");
        let task = task();
        let report = json!({
            "numTotalTests": 1,
            "testResults": [{
                "name": "/repo/evals/example.docs.eval.ts",
                "status": "passed",
                "assertionResults": [{
                    "ancestorTitles": [task.eval_set],
                    "fullName": format!("{} {}", task.eval_set, task.case_id),
                    "status": status,
                    "title": task.case_id,
                    "failureMessages": [],
                    "meta": meta,
                }],
            }],
        });
        fs::write(&path, report.to_string()).unwrap();
        (directory, path)
    }

    struct Meta {
        avg_score: Value,
        model: &'static str,
        errors: Vec<Value>,
        artifacts: Value,
    }

    impl Default for Meta {
        fn default() -> Self {
            Self {
                avg_score: json!(0.5),
                model: "model",
                errors: vec![],
                artifacts: json!({ "runId": "run-1", PI_SESSION_SNAPSHOT_ARTIFACT: SESSION }),
            }
        }
    }

    fn scored_meta(meta: Meta) -> Value {
        json!({
            "eval": { "avgScore": meta.avg_score, "scores": [], "thresholdFailed": false },
            "harness": { "name": "without_docs", "run": {
                "output": { "ok": true },
                "usage": {
                    "provider": "fixture", "model": meta.model,
                    "inputTokens": 10, "outputTokens": 5, "totalTokens": 15, "toolCalls": 1,
                    "metadata": { "cacheReadTokens": 2, "cacheWriteTokens": 3, "estimatedCostUsd": 0.01 },
                },
                "timings": { "totalMs": 1234 },
                "artifacts": meta.artifacts,
                "errors": meta.errors,
            }},
        })
    }

    fn observe(status: &str, meta: Value) -> (tempfile::TempDir, EvalObservation) {
        let (directory, path) = write_report(status, meta);
        let observation = read_task_observation(&task(), &path, directory.path()).unwrap();
        (directory, observation)
    }

    fn session_files(directory: &Path) -> Vec<String> {
        let sessions = directory.join("without_docs").join("sessions");
        fs::read_dir(sessions)
            .unwrap()
            .map(|entry| fs::read_to_string(entry.unwrap().path().join("session.jsonl")).unwrap())
            .collect()
    }

    fn full_metrics() -> EvalMetrics {
        EvalMetrics {
            input_tokens: Some(10.0),
            output_tokens: Some(5.0),
            cache_read_tokens: Some(2.0),
            cache_write_tokens: Some(3.0),
            total_tokens: Some(15.0),
            tool_calls: Some(1.0),
            total_ms: Some(1234.0),
            estimated_cost_usd: Some(0.01),
        }
    }

    #[test]
    fn classifies_case_statuses() {
        for status in ["skipped", "todo", "disabled"] {
            assert_eq!(classify_case_status(status), Some(Outcome::Skipped));
        }
        assert_eq!(classify_case_status("failed"), Some(Outcome::Errored));
        assert_eq!(classify_case_status("pending"), Some(Outcome::Pending));
        assert_eq!(classify_case_status("passed"), None);
    }

    #[test]
    fn preserves_skipped_and_pending_without_a_harness_run() {
        assert_eq!(observe("skipped", json!({})).1.outcome, Outcome::Skipped);
        assert_eq!(observe("pending", json!({})).1.outcome, Outcome::Pending);
    }

    #[test]
    fn preserves_metrics_from_a_failed_eval_with_a_partial_run() {
        let meta = scored_meta(Meta {
            errors: vec![json!({ "message": "Prompt verification failed" })],
            ..Meta::default()
        });
        let (directory, observation) = observe("failed", meta);
        assert_eq!(observation.outcome, Outcome::Errored);
        assert_eq!(observation.score, None);
        assert_eq!(observation.metrics, full_metrics());
        assert_eq!(session_files(directory.path()), vec![SESSION.to_string()]);
    }

    #[test]
    fn errors_when_a_passed_eval_has_no_harness_run() {
        assert_eq!(observe("passed", json!({})).1.outcome, Outcome::Errored);
    }

    #[test]
    fn reads_a_scored_run_and_persists_the_session() {
        let (directory, observation) = observe("passed", scored_meta(Meta::default()));
        assert_eq!(observation.outcome, Outcome::Scored);
        assert_eq!(observation.score, Some(0.5));
        assert_eq!(observation.metrics, full_metrics());
        assert_eq!(observation.identity, EvalRunIdentity::from(&task()));
        assert_eq!(session_files(directory.path()), vec![SESSION.to_string()]);
        let serialized = serde_json::to_value(&observation).unwrap();
        assert_eq!(serialized["runNumber"], 1);
        assert_eq!(serialized["variant"], "without_docs");
        assert_eq!(serialized["totalTokens"], 15);
        assert_eq!(serialized["estimatedCostUsd"], 0.01);
    }

    #[test]
    fn treats_a_zero_score_as_scored_data() {
        let meta = scored_meta(Meta {
            avg_score: json!(0),
            ..Meta::default()
        });
        let (_, observation) = observe("passed", meta);
        assert_eq!(
            (observation.outcome, observation.score),
            (Outcome::Scored, Some(0.0))
        );
    }

    #[test]
    fn records_unscored_when_the_eval_has_no_score() {
        let meta = scored_meta(Meta {
            avg_score: Value::Null,
            ..Meta::default()
        });
        assert_eq!(observe("passed", meta).1.outcome, Outcome::Unscored);
    }

    #[test]
    fn errors_on_model_mismatch_run_errors_and_invalid_scores() {
        let wrong_model = scored_meta(Meta {
            model: "other",
            ..Meta::default()
        });
        assert_eq!(observe("passed", wrong_model).1.outcome, Outcome::Errored);
        let boom = scored_meta(Meta {
            errors: vec![json!({ "message": "boom" })],
            ..Meta::default()
        });
        assert_eq!(observe("passed", boom).1.outcome, Outcome::Errored);
        let out_of_range = scored_meta(Meta {
            avg_score: json!(1.5),
            ..Meta::default()
        });
        assert_eq!(observe("passed", out_of_range).1.outcome, Outcome::Errored);
    }

    #[test]
    fn still_scores_when_the_session_artifact_is_missing() {
        let meta = scored_meta(Meta {
            artifacts: json!({ "runId": "run-1" }),
            ..Meta::default()
        });
        let (directory, observation) = observe("passed", meta);
        assert_eq!(
            (observation.outcome, observation.score),
            (Outcome::Scored, Some(0.5))
        );
        assert!(!directory.path().join("without_docs").exists());
    }

    #[test]
    fn errors_on_a_missing_or_malformed_report() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("none.json");
        let observation = read_task_observation(&task(), &missing, directory.path()).unwrap();
        assert_eq!(observation.outcome, Outcome::Errored);
        let bad = directory.path().join("bad.json");
        fs::write(&bad, "{").unwrap();
        let observation = read_task_observation(&task(), &bad, directory.path()).unwrap();
        assert_eq!(observation.outcome, Outcome::Errored);
    }

    // --- comparison (port of test/comparison.test.ts) ---

    fn identity(variant: DocumentationVariant, run_number: u32) -> EvalRunIdentity {
        EvalRunIdentity {
            eval_set: "tool access".into(),
            case_id: "create".into(),
            variant,
            model: "fixture/model".into(),
            run_number,
        }
    }

    fn scored(
        variant: DocumentationVariant,
        run_number: u32,
        score: f64,
        edit: impl FnOnce(&mut EvalMetrics),
    ) -> EvalObservation {
        let mut metrics = EvalMetrics {
            total_tokens: Some(100.0),
            tool_calls: Some(2.0),
            total_ms: Some(1000.0),
            estimated_cost_usd: Some(0.01),
            ..EvalMetrics::default()
        };
        edit(&mut metrics);
        EvalObservation {
            identity: identity(variant, run_number),
            outcome: Outcome::Scored,
            score: Some(score),
            metrics,
        }
    }

    fn errored(
        variant: DocumentationVariant,
        run_number: u32,
        tokens: Option<f64>,
    ) -> EvalObservation {
        EvalObservation {
            identity: identity(variant, run_number),
            outcome: Outcome::Errored,
            score: None,
            metrics: EvalMetrics {
                total_tokens: tokens,
                ..EvalMetrics::default()
            },
        }
    }

    fn expected_for(run_numbers: &[u32]) -> Vec<ExpectedEvalRun> {
        run_numbers
            .iter()
            .flat_map(|&run| {
                [
                    DocumentationVariant::WithoutDocs,
                    DocumentationVariant::WithDocs,
                ]
                .map(|variant| identity(variant, run))
            })
            .collect()
    }

    use DocumentationVariant::{WithDocs, WithoutDocs};

    #[test]
    fn computes_paired_lift_and_efficiency_deltas() {
        let observations = vec![
            scored(WithoutDocs, 1, 0.0, |m| {
                m.total_tokens = Some(100.0);
                m.tool_calls = Some(3.0);
                m.total_ms = Some(1000.0);
            }),
            scored(WithDocs, 1, 1.0, |m| {
                m.total_tokens = Some(120.0);
                m.tool_calls = Some(2.0);
                m.total_ms = Some(800.0);
            }),
            scored(WithoutDocs, 2, 1.0, |m| m.total_tokens = Some(200.0)),
            scored(WithDocs, 2, 1.0, |m| m.total_tokens = Some(180.0)),
        ];
        let report = summarize_eval_observations("digest", &expected_for(&[1, 2]), &observations);
        assert_eq!(report.comparisons.len(), 1);
        let comparison = &report.comparisons[0];
        assert_eq!(comparison.eval_set, "tool access");
        assert_eq!(
            (
                comparison.total_pairs,
                comparison.eligible_pairs,
                comparison.blocked_pairs
            ),
            (2, 2, 0)
        );
        assert_eq!(comparison.control_pass_rate, Some(0.5));
        assert_eq!(comparison.treatment_pass_rate, Some(1.0));
        assert_eq!(comparison.lift, Some(0.5));
        assert_eq!(
            comparison.total_tokens,
            PairedMetricSummary {
                eligible_pairs: 2,
                control_mean: Some(150.0),
                treatment_mean: Some(150.0),
                mean_delta: Some(0.0)
            }
        );
        assert_eq!(
            comparison.tool_calls,
            PairedMetricSummary {
                eligible_pairs: 2,
                control_mean: Some(2.5),
                treatment_mean: Some(2.0),
                mean_delta: Some(-0.5)
            }
        );
        assert_eq!(
            comparison.flags,
            vec![ComparisonFlag::TreatmentSaturated, ComparisonFlag::Flaky]
        );
    }

    #[test]
    fn fails_closed_for_incomplete_and_errored_pairs_while_retaining_totals() {
        let observations = vec![
            scored(WithoutDocs, 1, 0.0, |_| {}),
            errored(WithDocs, 1, Some(120.0)),
            scored(WithoutDocs, 2, 1.0, |m| m.total_tokens = Some(200.0)),
        ];
        let report = summarize_eval_observations("digest", &expected_for(&[1, 2]), &observations);
        let comparison = &report.comparisons[0];
        assert_eq!(
            (
                comparison.total_pairs,
                comparison.eligible_pairs,
                comparison.blocked_pairs,
                comparison.lift
            ),
            (2, 0, 2, None)
        );
        assert_eq!(report.blocked_pairs.len(), 2);
        assert_eq!(report.blocked_pairs[0].run_number, 1);
        assert_eq!(report.blocked_pairs[0].reasons, vec!["with_docs: errored"]);
        assert_eq!(report.blocked_pairs[1].run_number, 2);
        assert_eq!(
            report.blocked_pairs[1].reasons,
            vec!["with_docs: expected 1 observation, found 0"]
        );
        assert_eq!(
            report.operational_totals[0].total_tokens,
            OperationalMetricTotal {
                available_runs: 2,
                total: Some(300.0)
            }
        );
    }

    #[test]
    fn blocks_duplicates_and_keeps_missing_metrics_distinct_from_zero() {
        let without_tokens = scored(WithoutDocs, 1, 1.0, |m| m.total_tokens = None);
        let observations = vec![
            without_tokens.clone(),
            without_tokens,
            scored(WithDocs, 1, 1.0, |m| m.total_tokens = Some(0.0)),
        ];
        let report = summarize_eval_observations("digest", &expected_for(&[1]), &observations);
        assert_eq!(
            report.blocked_pairs[0].reasons,
            vec!["without_docs: expected 1 observation, found 2"]
        );
        assert_eq!(
            report.operational_totals[0].total_tokens,
            OperationalMetricTotal {
                available_runs: 0,
                total: None
            }
        );
        assert_eq!(
            report.operational_totals[1].total_tokens,
            OperationalMetricTotal {
                available_runs: 1,
                total: Some(0.0)
            }
        );
    }

    #[test]
    fn formats_blocked_comparisons_and_operational_totals() {
        let observations = vec![
            scored(WithoutDocs, 1, 1.0, |_| {}),
            scored(WithDocs, 1, 1.0, |_| {}),
        ];
        let report = summarize_eval_observations("digest", &expected_for(&[1, 2]), &observations);
        let formatted = strip_ansi(&format_eval_comparison_report(&report));
        assert!(formatted.contains("Documentation Eval Comparisons"));
        assert!(formatted.contains("Pass rate  withheld because pairs are blocked"));
        assert!(formatted.contains("without_docs: 1 runs"));
        assert!(formatted.contains("Blocked pairs"));
    }

    #[test]
    fn formats_a_headline_pass_rate_and_deltas() {
        let observations = vec![
            scored(WithoutDocs, 1, 0.0, |_| {}),
            scored(WithDocs, 1, 1.0, |m| m.total_tokens = Some(120.0)),
        ];
        let report = summarize_eval_observations("digest", &expected_for(&[1]), &observations);
        let formatted = strip_ansi(&format_eval_comparison_report(&report));
        assert!(
            formatted.contains("Pass rate  +100.0 pp (with 100.0%, without 0.0%)"),
            "{formatted}"
        );
        assert!(
            formatted.contains("Tokens  +20.0 (with 120.0, without 100.0, 1 pairs)"),
            "{formatted}"
        );
        assert!(formatted.contains("Est. cost  +$0.0000"), "{formatted}");
        assert!(
            formatted.contains("with_docs: 1 runs, 120 tokens"),
            "{formatted}"
        );
    }

    #[test]
    fn report_json_matches_the_ts_schema() {
        let report = summarize_eval_observations("digest", &expected_for(&[1]), &[]);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["schemaVersion"], 3);
        assert_eq!(json["control"], "without_docs");
        assert_eq!(json["treatment"], "with_docs");
        assert_eq!(
            json["operationalTotals"][0]["totalTokens"],
            json!({ "availableRuns": 0, "total": null })
        );
        assert!(
            format_eval_comparison_report(&summarize_eval_observations("d", &[], &[])).is_empty()
        );
    }
}
