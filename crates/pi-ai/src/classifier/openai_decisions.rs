//! OpenAI's Decisions API — port of `packages/ai/src/api/openai-decisions.ts`.
//!
//! `POST /v1/decisions` with `{ model, input, questions }`.
//! <https://developers.openai.com/api/docs/guides/decisions>
//!
//! The state is sent as JSON text. With images, the input becomes one user
//! message with the state as `input_text` followed by `input_image` data URLs.
//! Questions map to Decisions types: `choice` to `choice`, `score` to `score`
//! and `bool` to `predicate`. Predicates have no criteria field, so the
//! meanings of true and false are appended to the instructions.
//!
//! Only OpenAI API keys work: Sign in with ChatGPT tokens are rejected on this
//! route.

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use super::shared::{
    error_message, parse_classifier_usage, post_classifier_request, required_number,
};
use super::system_one::join_url;
use super::types::{
    ClassifierAnswer, ClassifierBoolAnswer, ClassifierBoolQuestion, ClassifierChoiceAnswer,
    ClassifierContext, ClassifierModel, ClassifierOptions, ClassifierQuestion, ClassifierResult,
    ClassifierScoreAnswer, ClassifierStopReason, KnownClassifierApi, ProviderClassifier,
};
use crate::types::StreamError;

const LABEL: &str = "OpenAI Decisions";

/// The endpoint accepts at most this many image parts per request.
const MAX_IMAGES: usize = 128;

/// Cloudflare in front of api.openai.com answers 504 with an HTML page when a
/// request runs longer than about five seconds. Large inputs, currently above
/// roughly 600K tokens, hit this limit, and retrying the same input runs into
/// it again, so 504 is not retried.
const NO_RETRY_STATUSES: [u16; 1] = [504];

fn predicate_instructions(question: &ClassifierBoolQuestion) -> String {
    let meanings: Vec<String> = [
        (!question.criteria.when_true.is_empty())
            .then(|| format!("True means: {}", question.criteria.when_true)),
        (!question.criteria.when_false.is_empty())
            .then(|| format!("False means: {}", question.criteria.when_false)),
    ]
    .into_iter()
    .flatten()
    .collect();
    if meanings.is_empty() {
        question.instructions.clone()
    } else {
        format!("{}\n\n{}", question.instructions, meanings.join("\n"))
    }
}

fn wire_question(name: &str, question: &ClassifierQuestion) -> Value {
    match question {
        ClassifierQuestion::Choice(choice) => json!({
            "type": "choice",
            "name": name,
            "instructions": choice.instructions,
            "choices": choice.criteria.iter().map(|(value, description)| {
                if description.is_empty() {
                    json!({ "value": value })
                } else {
                    json!({ "value": value, "description": description })
                }
            }).collect::<Vec<_>>(),
        }),
        ClassifierQuestion::Score(score) => json!({
            "type": "score",
            "name": name,
            "instructions": score.instructions,
            "levels": score.criteria.iter().map(|label| json!({ "label": label })).collect::<Vec<_>>(),
        }),
        ClassifierQuestion::Bool(boolean) => json!({
            "type": "predicate",
            "name": name,
            "instructions": predicate_instructions(boolean),
        }),
    }
}

fn wire_input(context: &ClassifierContext) -> Result<Value, String> {
    let state = serde_json::to_string(&context.state).map_err(|error| error.to_string())?;
    let images = &context.images;
    if images.is_empty() {
        return Ok(Value::String(state));
    }
    if images.len() > MAX_IMAGES {
        return Err(format!(
            "{LABEL} accepts at most {MAX_IMAGES} images, got {}",
            images.len()
        ));
    }
    let mut content = vec![json!({ "type": "input_text", "text": state })];
    content.extend(images.iter().map(|image| {
        json!({
            "type": "input_image",
            "image_url": format!("data:{};base64,{}", image.mime_type, image.data),
        })
    }));
    Ok(json!([{ "role": "user", "content": content }]))
}

fn choice_probabilities(
    value: Option<&Value>,
    id: &str,
) -> Result<std::collections::BTreeMap<String, f64>, String> {
    let invalid = || format!("{LABEL} returned invalid probabilities for {id}");
    let entries = value.and_then(Value::as_array).ok_or_else(invalid)?;
    entries
        .iter()
        .map(|entry| {
            let value = entry
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            required_number(
                LABEL,
                entry.get("probability"),
                &format!("probability for {id}.{value}"),
            )
            .map(|probability| (value.to_string(), probability))
        })
        .collect()
}

fn parse_answer(
    id: &str,
    question: &ClassifierQuestion,
    answer: &Map<String, Value>,
) -> Result<ClassifierAnswer, String> {
    let kind = answer.get("type").and_then(Value::as_str);
    if kind == Some("refusal") {
        return Err(format!("{LABEL} refused to answer {id}"));
    }
    match question {
        ClassifierQuestion::Choice(_) => {
            let choice = answer.get("choice").and_then(Value::as_str);
            let (Some("choice"), Some(choice)) = (kind, choice) else {
                return Err(format!("{LABEL} did not return a choice answer for {id}"));
            };
            Ok(ClassifierAnswer::Choice(ClassifierChoiceAnswer {
                choice: choice.to_string(),
                probabilities: choice_probabilities(answer.get("probabilities"), id)?,
                confidence: required_number(
                    LABEL,
                    answer.get("confidence"),
                    &format!("confidence for {id}"),
                )?,
            }))
        }
        ClassifierQuestion::Score(_) => {
            if kind != Some("score") {
                return Err(format!("{LABEL} did not return a score answer for {id}"));
            }
            Ok(ClassifierAnswer::Score(ClassifierScoreAnswer {
                score: required_number(LABEL, answer.get("score"), &format!("score for {id}"))?,
                confidence: required_number(
                    LABEL,
                    answer.get("confidence"),
                    &format!("confidence for {id}"),
                )?,
            }))
        }
        ClassifierQuestion::Bool(_) => {
            if kind != Some("predicate") {
                return Err(format!(
                    "{LABEL} did not return a predicate answer for {id}"
                ));
            }
            Ok(ClassifierAnswer::Bool(ClassifierBoolAnswer {
                probability: required_number(
                    LABEL,
                    answer.get("probability"),
                    &format!("probability for {id}"),
                )?,
            }))
        }
    }
}

fn parse_answers(
    value: Option<&Value>,
    context: &ClassifierContext,
) -> Result<IndexMap<String, ClassifierAnswer>, String> {
    let Some(list) = value.and_then(Value::as_array) else {
        return Err(format!("{LABEL} returned an unexpected response"));
    };
    let mut by_name: std::collections::HashMap<&str, &Map<String, Value>> = Default::default();
    for answer in list {
        if let Some(object) = answer.as_object() {
            if let Some(name) = object.get("name").and_then(Value::as_str) {
                by_name.insert(name, object);
            }
        }
    }
    let mut answers = IndexMap::new();
    for (id, question) in &context.questions {
        let Some(answer) = by_name.get(id.as_str()) else {
            return Err(format!("{LABEL} did not return an answer for {id}"));
        };
        answers.insert(id.clone(), parse_answer(id, question, answer)?);
    }
    Ok(answers)
}

fn failure_text(error: &StreamError) -> String {
    if matches!(error, StreamError::Provider { status: 504, .. }) {
        return format!(
            "{LABEL} error (504): the request timed out at the gateway. Very large inputs (above roughly 600K tokens) currently exceed its time limit."
        );
    }
    error_message(LABEL, error)
}

/// The `openai-decisions` adapter: classification through OpenAI's Decisions
/// API.
#[derive(Debug, Default, Clone, Copy)]
pub struct OpenAiDecisionsClassifier;

#[async_trait]
impl ProviderClassifier for OpenAiDecisionsClassifier {
    async fn classify(
        &self,
        model: &ClassifierModel,
        context: &ClassifierContext,
        options: &ClassifierOptions,
    ) -> ClassifierResult {
        let mut output = ClassifierResult::new(model);
        let outcome: Result<(), String> = async {
            if model.api.as_str() != KnownClassifierApi::OpenAiDecisions.as_str() {
                return Err(format!("Unsupported classifier API: {}", model.api));
            }
            let body = json!({
                "model": model.id,
                "input": wire_input(context)?,
                "questions": context
                    .questions
                    .iter()
                    .map(|(id, question)| wire_question(id, question))
                    .collect::<Vec<_>>(),
            });
            let response = post_classifier_request(
                &join_url(&model.base_url, "decisions"),
                model,
                body,
                options,
                &NO_RETRY_STATUSES,
            )
            .await
            .map_err(|error| failure_text(&error))?;
            let Some(response) = response.as_object() else {
                return Err(format!("{LABEL} returned an unexpected response"));
            };
            // Set before parsing answers: a request with malformed or refused
            // answers was still billed.
            output.usage = parse_classifier_usage(response.get("usage"), model);
            output.answers = parse_answers(response.get("answers"), context)?;
            Ok(())
        }
        .await;
        if let Err(message) = outcome {
            output.answers.clear();
            output.stop_reason = if options.signal.as_ref().is_some_and(|s| s.is_cancelled()) {
                ClassifierStopReason::Aborted
            } else {
                ClassifierStopReason::Error
            };
            output.error_message = Some(message);
        }
        output
    }
}
