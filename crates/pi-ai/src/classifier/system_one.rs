//! System One classifier transports — port of
//! `packages/ai/src/api/system-one-shared.ts`, `typesafe-system-one.ts` and
//! `cloudflare-workers-ai-system-one.ts`.
//!
//! TypeSafe's System One protocol answers every question with probabilities.
//! Public `bool` questions travel as the wire-level type `noul`. Services that
//! serve System One models differ only in URL, request envelope and response
//! envelope, which [`SystemOneTransport`] captures.

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use super::shared::{
    error_message, parse_classifier_usage, post_classifier_request, required_number,
};
use super::types::{
    ClassifierAnswer, ClassifierBoolAnswer, ClassifierChoiceAnswer, ClassifierContext,
    ClassifierModel, ClassifierOptions, ClassifierQuestion, ClassifierResult,
    ClassifierScoreAnswer, ClassifierStopReason, KnownClassifierApi, ProviderClassifier,
};

/// Differences between services that serve System One models.
pub(crate) struct SystemOneTransport {
    /// Protocol this transport implements.
    pub api: KnownClassifierApi,
    /// Service name used in error messages.
    pub label: &'static str,
    /// Absolute request URL.
    pub url: fn(&ClassifierModel) -> String,
    /// Wraps the System One request in the service's request envelope.
    pub payload: fn(&ClassifierModel, Value) -> Value,
    /// Extracts the System One output (`{ answers, usage }`) from the
    /// service's response envelope.
    pub output: fn(&Value) -> Result<&Map<String, Value>, String>,
}

/// `{base}/{segment}` with exactly one slash, like `new URL(segment, base + "/")`.
pub(crate) fn join_url(base_url: &str, segment: &str) -> String {
    format!("{}/{segment}", base_url.trim_end_matches('/'))
}

fn probabilities(
    label: &str,
    value: Option<&Value>,
    id: &str,
) -> Result<std::collections::BTreeMap<String, f64>, String> {
    let Some(object) = value.and_then(Value::as_object) else {
        return Err(format!("{label} returned invalid probabilities for {id}"));
    };
    object
        .iter()
        .map(|(key, probability)| {
            required_number(
                label,
                Some(probability),
                &format!("probability for {id}.{key}"),
            )
            .map(|probability| (key.clone(), probability))
        })
        .collect()
}

fn parse_answers(
    label: &str,
    value: Option<&Value>,
    context: &ClassifierContext,
) -> Result<IndexMap<String, ClassifierAnswer>, String> {
    let Some(value) = value.and_then(Value::as_object) else {
        return Err(format!("{label} returned an unexpected response"));
    };
    let mut answers = IndexMap::new();
    for (id, question) in &context.questions {
        let Some(answer) = value.get(id).and_then(Value::as_object) else {
            return Err(format!("{label} did not return an answer for {id}"));
        };
        let kind = answer.get("type").and_then(Value::as_str);
        let parsed = match question {
            ClassifierQuestion::Choice(_) => {
                let choice = answer.get("choice").and_then(Value::as_str);
                let (Some("choice"), Some(choice)) = (kind, choice) else {
                    return Err(format!("{label} did not return a choice answer for {id}"));
                };
                ClassifierAnswer::Choice(ClassifierChoiceAnswer {
                    choice: choice.to_string(),
                    probabilities: probabilities(label, answer.get("probabilities"), id)?,
                    confidence: required_number(
                        label,
                        answer.get("confidence"),
                        &format!("confidence for {id}"),
                    )?,
                })
            }
            ClassifierQuestion::Score(_) => {
                if kind != Some("score") {
                    return Err(format!("{label} did not return a score answer for {id}"));
                }
                ClassifierAnswer::Score(ClassifierScoreAnswer {
                    score: required_number(label, answer.get("score"), &format!("score for {id}"))?,
                    confidence: required_number(
                        label,
                        answer.get("confidence"),
                        &format!("confidence for {id}"),
                    )?,
                })
            }
            ClassifierQuestion::Bool(_) => {
                if kind != Some("noul") {
                    return Err(format!("{label} did not return a bool answer for {id}"));
                }
                ClassifierAnswer::Bool(ClassifierBoolAnswer {
                    probability: required_number(
                        label,
                        answer.get("noul"),
                        &format!("probability for {id}"),
                    )?,
                })
            }
        };
        answers.insert(id.clone(), parsed);
    }
    Ok(answers)
}

/// The System One request body: `{ state, questions }`, with `bool`
/// questions mapped to the wire type `noul`. Question order is preserved.
fn wire_request(context: &ClassifierContext) -> Result<Value, String> {
    let mut questions = IndexMap::new();
    for (id, question) in &context.questions {
        let mut wire = serde_json::to_value(question).map_err(|error| error.to_string())?;
        if matches!(question, ClassifierQuestion::Bool(_)) {
            wire["type"] = json!("noul");
        }
        questions.insert(id.clone(), wire);
    }
    Ok(json!({
        "state": context.state,
        "questions": questions,
    }))
}

/// Runs one System One classification over `transport`.
pub(crate) async fn classify_system_one(
    transport: &SystemOneTransport,
    model: &ClassifierModel,
    context: &ClassifierContext,
    options: &ClassifierOptions,
) -> ClassifierResult {
    let mut output = ClassifierResult::new(model);
    let outcome: Result<(), String> = async {
        if model.api.as_str() != transport.api.as_str() {
            return Err(format!("Unsupported classifier API: {}", model.api));
        }
        if !context.images.is_empty() {
            return Err(format!("{} does not support image input", transport.label));
        }
        let body = wire_request(context)?;
        let url = (transport.url)(model);
        let response =
            post_classifier_request(&url, model, (transport.payload)(model, body), options, &[])
                .await
                .map_err(|error| error_message(transport.label, &error))?;
        let result = (transport.output)(&response)?;
        // Set before parsing answers: a request with malformed answers was
        // still billed.
        output.usage = parse_classifier_usage(result.get("usage"), model);
        output.answers = parse_answers(transport.label, result.get("answers"), context)?;
        Ok(())
    }
    .await;
    if let Err(message) = outcome {
        output.stop_reason = if options.signal.as_ref().is_some_and(|s| s.is_cancelled()) {
            ClassifierStopReason::Aborted
        } else {
            ClassifierStopReason::Error
        };
        output.error_message = Some(message);
    }
    output
}

fn typesafe_url(model: &ClassifierModel) -> String {
    join_url(&model.base_url, "systemone")
}

fn typesafe_payload(model: &ClassifierModel, request: Value) -> Value {
    let mut payload = Map::new();
    payload.insert("model".into(), json!(model.id));
    if let Value::Object(request) = request {
        payload.extend(request);
    }
    Value::Object(payload)
}

fn typesafe_output(body: &Value) -> Result<&Map<String, Value>, String> {
    body.as_object()
        .ok_or_else(|| "System One API returned an unexpected response".to_string())
}

/// TypeSafe's native System One protocol. OpenRouter serves the same protocol,
/// so both providers use this API with different base URLs.
pub(crate) const TYPESAFE_TRANSPORT: SystemOneTransport = SystemOneTransport {
    api: KnownClassifierApi::TypesafeSystemOne,
    label: "System One API",
    url: typesafe_url,
    payload: typesafe_payload,
    output: typesafe_output,
};

const CLOUDFLARE_LABEL: &str = "Cloudflare Workers AI";

fn cloudflare_url(model: &ClassifierModel) -> String {
    join_url(&model.base_url, "run")
}

fn cloudflare_payload(model: &ClassifierModel, request: Value) -> Value {
    json!({ "model": model.id, "input": request })
}

fn cloudflare_error_message(errors: Option<&Value>) -> String {
    let messages: Vec<&str> = errors
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|error| error.get("message").and_then(Value::as_str))
        .collect();
    if messages.is_empty() {
        format!("{CLOUDFLARE_LABEL} request failed")
    } else {
        format!("{CLOUDFLARE_LABEL} error: {}", messages.join("; "))
    }
}

/// Workers AI wraps the model output in Cloudflare's API envelope. Third-party
/// models such as `typesafe/jev` add a run record
/// (`{ success, result: { state: "Completed", result: { answers, usage } } }`);
/// Cloudflare-hosted models such as `@cf/cloudflare/clef` return the output
/// directly (`{ success, result: { model, answers, usage } }`).
fn cloudflare_output(body: &Value) -> Result<&Map<String, Value>, String> {
    let unexpected = || format!("{CLOUDFLARE_LABEL} returned an unexpected response");
    let body = body.as_object().ok_or_else(unexpected)?;
    if body.get("success") == Some(&Value::Bool(false)) {
        return Err(cloudflare_error_message(body.get("errors")));
    }
    let result = body
        .get("result")
        .and_then(Value::as_object)
        .ok_or_else(unexpected)?;
    if result.contains_key("answers") {
        return Ok(result);
    }
    if result.get("state").and_then(Value::as_str) != Some("Completed") {
        let state = match result.get("state") {
            Some(Value::String(state)) => state.clone(),
            Some(other) => other.to_string(),
            None => "undefined".to_string(),
        };
        return Err(format!(
            "{CLOUDFLARE_LABEL} run did not complete (state: {state})"
        ));
    }
    result
        .get("result")
        .and_then(Value::as_object)
        .ok_or_else(unexpected)
}

/// System One models on the Workers AI REST endpoint
/// (`POST /accounts/{account}/ai/run`).
pub(crate) const CLOUDFLARE_TRANSPORT: SystemOneTransport = SystemOneTransport {
    api: KnownClassifierApi::CloudflareWorkersAiSystemOne,
    label: CLOUDFLARE_LABEL,
    url: cloudflare_url,
    payload: cloudflare_payload,
    output: cloudflare_output,
};

/// The `typesafe-system-one` adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct TypesafeSystemOneClassifier;

#[async_trait]
impl ProviderClassifier for TypesafeSystemOneClassifier {
    async fn classify(
        &self,
        model: &ClassifierModel,
        context: &ClassifierContext,
        options: &ClassifierOptions,
    ) -> ClassifierResult {
        classify_system_one(&TYPESAFE_TRANSPORT, model, context, options).await
    }
}

/// The `cloudflare-workers-ai-system-one` adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct CloudflareWorkersAiSystemOneClassifier;

#[async_trait]
impl ProviderClassifier for CloudflareWorkersAiSystemOneClassifier {
    async fn classify(
        &self,
        model: &ClassifierModel,
        context: &ClassifierContext,
        options: &ClassifierOptions,
    ) -> ClassifierResult {
        classify_system_one(&CLOUDFLARE_TRANSPORT, model, context, options).await
    }
}
