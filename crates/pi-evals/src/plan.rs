//! Documentation-comparison task planning (port of `packages/evals/src/plan.ts`).
//!
//! A discovered case is named `"<eval set> > <case>"`. The planner expands
//! every case into one isolated task per `(variant, run number)`, alternating
//! the variant order on every run so neither arm is systematically first.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Error raised for invalid runner input (the TS `TypeError` / `Error`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RunnerError(pub String);

impl RunnerError {
    /// Build an error from any displayable message.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// The two documentation arms. `without_docs` is the control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DocumentationVariant {
    /// Documentation removed from the image and the system prompt.
    #[serde(rename = "without_docs")]
    WithoutDocs,
    /// Unchanged documentation and prompt.
    #[serde(rename = "with_docs")]
    WithDocs,
}

/// Both variants, control first.
pub const DOCUMENTATION_VARIANTS: [DocumentationVariant; 2] = [
    DocumentationVariant::WithoutDocs,
    DocumentationVariant::WithDocs,
];

impl DocumentationVariant {
    /// Wire name (`without_docs` / `with_docs`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WithoutDocs => "without_docs",
            Self::WithDocs => "with_docs",
        }
    }
}

/// A case found by `--discover`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredEvalCase {
    /// Eval file the case lives in.
    pub file: String,
    /// `"<eval set> > <case>"`.
    pub full_name: String,
    /// Eval set (suite) name.
    pub eval_set: String,
    /// Case name inside the set.
    pub case_id: String,
}

/// One isolated run: a case, an arm, a model, and a repetition number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalTask {
    /// Eval file.
    pub file: String,
    /// `"<eval set> > <case>"`.
    pub full_name: String,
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

/// Parse the `discovered-tests.json` array (`[{ "name", "file" }, ...]`).
pub fn parse_discovered_cases(value: &Value) -> Result<Vec<DiscoveredEvalCase>, RunnerError> {
    let items = value
        .as_array()
        .ok_or_else(|| RunnerError::new("Discovered eval cases must be an array."))?;
    let mut identities = HashSet::new();
    let mut cases = Vec::with_capacity(items.len());
    for item in items {
        let (Some(name), Some(file)) = (
            item.get("name").and_then(Value::as_str),
            item.get("file").and_then(Value::as_str),
        ) else {
            return Err(RunnerError::new("Discovered eval case is invalid."));
        };
        let mut parts = name.split(" > ");
        let eval_set = parts.next().unwrap_or("");
        let case_id = parts.next().unwrap_or("");
        if eval_set.trim().is_empty() || case_id.trim().is_empty() || parts.next().is_some() {
            return Err(RunnerError::new(format!(
                "Documentation eval must use \"<eval set> > <case>\": {name}"
            )));
        }
        if !identities.insert((eval_set.to_string(), case_id.to_string())) {
            return Err(RunnerError::new(format!(
                "Duplicate eval case identity: {name}"
            )));
        }
        cases.push(DiscoveredEvalCase {
            file: file.to_string(),
            full_name: name.to_string(),
            eval_set: eval_set.to_string(),
            case_id: case_id.to_string(),
        });
    }
    Ok(cases)
}

/// Expand cases into tasks. Odd runs go `without_docs` then `with_docs`; even
/// runs reverse the order to reduce order bias.
pub fn create_task_plan(
    cases: &[DiscoveredEvalCase],
    model: &str,
    runs_per_variant: u32,
) -> Result<Vec<EvalTask>, RunnerError> {
    if !model.contains('/') || model.starts_with('/') || model.ends_with('/') {
        return Err(RunnerError::new(
            "Model identity must contain a provider and model.",
        ));
    }
    if runs_per_variant < 1 {
        return Err(RunnerError::new(
            "Runs per variant must be a positive integer.",
        ));
    }
    let mut tasks = Vec::new();
    for case in cases {
        for run_number in 1..=runs_per_variant {
            let variants = if run_number % 2 == 1 {
                DOCUMENTATION_VARIANTS
            } else {
                [
                    DocumentationVariant::WithDocs,
                    DocumentationVariant::WithoutDocs,
                ]
            };
            for variant in variants {
                tasks.push(EvalTask {
                    file: case.file.clone(),
                    full_name: case.full_name.clone(),
                    eval_set: case.eval_set.clone(),
                    case_id: case.case_id.clone(),
                    variant,
                    model: model.to_string(),
                    run_number,
                });
            }
        }
    }
    Ok(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn discovered() -> Value {
        json!([{ "name": "Add model > adds the model", "file": "evals/models.docs.eval.ts" }])
    }

    #[test]
    fn derives_stable_case_identity_from_ordinary_names() {
        let cases = parse_discovered_cases(&discovered()).unwrap();
        assert_eq!(
            cases,
            vec![DiscoveredEvalCase {
                full_name: "Add model > adds the model".into(),
                eval_set: "Add model".into(),
                case_id: "adds the model".into(),
                file: "evals/models.docs.eval.ts".into(),
            }]
        );
    }

    #[test]
    fn rejects_ambiguous_and_duplicate_identities() {
        let error =
            parse_discovered_cases(&json!([{ "name": "adds the model", "file": "model.ts" }]))
                .unwrap_err();
        assert!(error.0.contains("<eval set> > <case>"));
        let twice = json!([
            { "name": "Add model > adds the model", "file": "a" },
            { "name": "Add model > adds the model", "file": "b" },
        ]);
        let error = parse_discovered_cases(&twice).unwrap_err();
        assert!(error.0.contains("Duplicate eval case identity"));
        assert!(parse_discovered_cases(&json!({})).is_err());
        assert!(parse_discovered_cases(&json!([{ "name": 1 }])).is_err());
    }

    #[test]
    fn creates_one_isolated_task_per_case_variant_model_and_repetition() {
        let cases = parse_discovered_cases(&discovered()).unwrap();
        let tasks = create_task_plan(&cases, "fixture/model", 2).unwrap();
        assert_eq!(tasks.len(), 4);
        let order: Vec<(&str, u32)> = tasks
            .iter()
            .map(|task| (task.variant.as_str(), task.run_number))
            .collect();
        assert_eq!(
            order,
            vec![
                ("without_docs", 1),
                ("with_docs", 1),
                ("with_docs", 2),
                ("without_docs", 2)
            ]
        );
    }

    #[test]
    fn rejects_invalid_model_identities_and_repetitions() {
        let cases = parse_discovered_cases(&discovered()).unwrap();
        assert!(create_task_plan(&cases, "model", 1)
            .unwrap_err()
            .0
            .contains("provider and model"));
        assert!(create_task_plan(&cases, "/model", 1).is_err());
        assert!(create_task_plan(&cases, "fixture/model", 0)
            .unwrap_err()
            .0
            .contains("positive integer"));
    }
}
