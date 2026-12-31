//! `models.*` for code mode scripts: the model catalog, and classifier and image model calls. Port of
//! `codemode/models.ts`.
//!
//! The catalog functions are host globals, journaled like any global. `models.classify()` and
//! `models.generateImages()` are paid effects, so each runs as an internal tool (callable by tools only, a reserved
//! name, hidden from scripts' tool listings): a nested durable call with its own task, live row, abort, usage
//! accounting, and replay policy. The code mode tool turns a script's call of the global into a call of that tool.
//!
//! Deviation: the TypeScript harness hands the extension a pi-ai `Models` with catalog, classifier and image calls.
//! [`crate::harness::HarnessModels`] has none of them, so the host passes a [`CodemodeModels`] to
//! [`super::CodemodeToolOptions`]; without one, `models.*` does not exist.

use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use pi_chord::context::Context;
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::harness::{Caller, ToolExecutionResult, ToolRegistration};

/// Reserved names of code mode's internal tools; they are never listed to scripts or the model.
pub const CODEMODE_INTERNAL_PREFIX: &str = "pi.codemode.";
/// Internal tool behind `models.classify()`.
pub const CLASSIFY_TOOL: &str = "pi.codemode.models.classify";
/// Internal tool behind `models.generateImages()`.
pub const GENERATE_IMAGES_TOOL: &str = "pi.codemode.models.generateImages";

/// The global a script calls, with the internal tool behind it.
pub const MODEL_CALLS: [(&str, &str); 2] = [
    ("models.classify", CLASSIFY_TOOL),
    ("models.generateImages", GENERATE_IMAGES_TOOL),
];

/// The internal tool behind a model call global.
pub fn model_call_tool(global: &str) -> Option<&'static str> {
    MODEL_CALLS
        .iter()
        .find(|(name, _)| *name == global)
        .map(|(_, tool)| *tool)
}

/// The catalog functions, host globals of the `models` namespace.
pub const CATALOG_GLOBALS: [&str; 3] = [
    "models.getModelsOfType",
    "models.getAvailableOfType",
    "models.getModelOfType",
];

/// `models.classify()` and `models.generateImages()` calls one script may have in flight; the rest wait.
pub const MAX_CONCURRENT_MODEL_CALLS: usize = 4;

const MODEL_TYPES: [&str; 3] = ["chat", "image", "classifier"];

/// What `models.*` needs of the model layer. Models are JSON objects with at least `provider` and `id`; scripts see
/// them without `headers`, which can carry credentials.
#[async_trait]
pub trait CodemodeModels: Send + Sync {
    /// Models of `kind` (`chat`, `image`, `classifier`), optionally of one provider.
    fn models_of_type(&self, kind: &str, provider: Option<&str>) -> Vec<Value>;

    /// The models of `kind` that have configured auth.
    async fn available_of_type(
        &self,
        kind: &str,
        provider: Option<&str>,
        context: &Context,
    ) -> Result<Vec<Value>>;

    /// One model.
    fn model_of_type(&self, kind: &str, provider: &str, id: &str) -> Option<Value>;

    /// Run a classifier model; the whole result (`stopReason`, `answers`, `errorMessage`, `usage`, ...). Provider
    /// failures are results with another `stopReason`, not errors.
    async fn classify(
        &self,
        model: &Value,
        classifier_context: &Value,
        context: &Context,
    ) -> Result<Value>;

    /// Run an image model; the whole result (`stopReason`, `output`, `errorMessage`, `usage`, ...).
    async fn generate_images(
        &self,
        model: &Value,
        images_context: &Value,
        context: &Context,
    ) -> Result<Value>;
}

/// Shared handle to a model layer for code mode.
pub type SharedCodemodeModels = Arc<dyn CodemodeModels>;

/// The `models` part of the tool description.
pub static MODELS_DESCRIPTION: LazyLock<String> = LazyLock::new(|| {
    [
        "`models` (all functions return promises):".to_owned(),
        "- `models.getModelsOfType(type, provider?)`, `models.getAvailableOfType(type, provider?)` (configured auth only), `models.getModelOfType(type, provider, id)`: the catalog; `type` is \"chat\", \"image\", or \"classifier\".".to_owned(),
        "- `models.classify(model, { state: { ... }, images?: [{ type: \"image\", data, mimeType }], questions: { <id>: { type: \"choice\", instructions, criteria: { <label>: <meaning> } } | { type: \"score\", instructions, criteria: [<lowest level>, ..., <highest level>] } | { type: \"bool\", instructions, criteria: { true: <meaning>, false: <meaning> } } } })` resolves to `{ answers: { <id>: ... }, stopReason, errorMessage?, usage? }`.".to_owned(),
        "- `models.generateImages(model, { input: [{ type: \"text\", text: <prompt> }, ...optional { type: \"image\", data, mimeType }] })` resolves to `{ output: [image blocks], stopReason, errorMessage?, usage? }`; show each image with `image(block)`.".to_owned(),
        format!("At most {MAX_CONCURRENT_MODEL_CALLS} classify/generateImages calls run at once; more wait."),
    ]
    .join("\n")
});

fn is_record(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Object(_)))
}

fn record(value: Option<&Value>) -> Option<&serde_json::Map<String, Value>> {
    value.and_then(Value::as_object)
}

/// A script value in an error message: `undefined`, `a string`, `an array`, or its keys (`{ prompt }`).
fn describe_value(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::Null) => "null".to_owned(),
        Some(Value::Array(items)) => (if items.is_empty() {
            "an empty array"
        } else {
            "an array"
        })
        .to_owned(),
        Some(Value::Object(object)) => {
            if object.is_empty() {
                return "{}".to_owned();
            }
            let keys: Vec<&str> = object.keys().take(6).map(String::as_str).collect();
            format!(
                "{{ {}{} }}",
                keys.join(", "),
                if object.len() > 6 { ", ..." } else { "" }
            )
        }
        Some(Value::String(_)) => "a string".to_owned(),
        Some(Value::Number(_)) => "a number".to_owned(),
        Some(Value::Bool(_)) => "a boolean".to_owned(),
    }
}

/// `an image`, `a classifier`.
fn with_article(word: &str) -> String {
    let article = if word.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    format!("{article} {word}")
}

fn to_model_type(value: Option<&Value>) -> Result<&'static str> {
    if let Some(Value::String(text)) = value {
        if let Some(kind) = MODEL_TYPES.iter().find(|kind| **kind == text) {
            return Ok(kind);
        }
    }
    let shown = value.map_or_else(|| "undefined".to_owned(), |value| value.to_string());
    Err(Error::msg(format!(
        "Unknown model type {shown}. Use \"chat\", \"image\", or \"classifier\"."
    )))
}

fn to_provider(value: Option<&Value>) -> Result<Option<&str>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(provider)) => Ok(Some(provider)),
        Some(_) => Err(Error::msg("provider must be a string")),
    }
}

/// Catalog entry for scripts. `headers` is dropped because configured headers can carry credentials.
fn to_model_info(model: Value) -> Value {
    let mut info = model;
    if let Value::Object(object) = &mut info {
        object.remove("headers");
    }
    info
}

/// The catalog functions: what a script's call of `name` with `args` (the argument list) resolves to.
pub async fn catalog_call(
    name: &str,
    args: Option<&Value>,
    models: &dyn CodemodeModels,
    context: &Context,
) -> Result<Option<Value>> {
    let list: &[Value] = match args {
        Some(Value::Array(items)) => items,
        _ => &[],
    };
    let (kind, provider, id) = (list.first(), list.get(1), list.get(2));
    if name == "models.getModelsOfType" {
        let found = models.models_of_type(to_model_type(kind)?, to_provider(provider)?);
        return Ok(Some(Value::Array(
            found.into_iter().map(to_model_info).collect(),
        )));
    }
    if name == "models.getAvailableOfType" {
        let found = models
            .available_of_type(to_model_type(kind)?, to_provider(provider)?, context)
            .await?;
        return Ok(Some(Value::Array(
            found.into_iter().map(to_model_info).collect(),
        )));
    }
    let (Some(Value::String(provider)), Some(Value::String(id))) = (provider, id) else {
        let shown: Vec<String> = list
            .iter()
            .map(|value| describe_value(Some(value)))
            .collect();
        return Err(Error::msg(format!(
            "models.getModelOfType(type, provider, id) expects three strings, got ({}). The provider and the id are separate arguments, for example models.getModelOfType(\"classifier\", \"typesafe\", \"jev-latest\").",
            shown.join(", ")
        )));
    };
    let model = models.model_of_type(to_model_type(kind)?, provider, id);
    Ok(model.map(to_model_info))
}

const CLASSIFIER_CONTEXT_SHAPE: &str = "{ state: { ... }, images?: [{ type: \"image\", data: <base64>, mimeType }], questions: { <id>: { type: \"choice\", instructions, criteria: { <label>: <meaning> } } | { type: \"score\", instructions, criteria: [<lowest level>, ..., <highest level>] } | { type: \"bool\", instructions, criteria: { true: <meaning>, false: <meaning> } } } }";

fn is_strings(values: &[&Value]) -> bool {
    !values.is_empty() && values.iter().all(|value| value.is_string())
}

/// Check a script's classifier context, so mistakes fail with the expected shape instead of a provider error.
fn check_classifier_context(context: Option<&Value>) -> Result<()> {
    let fail = |problem: String| {
        Error::msg(format!(
            "models.classify() {problem}. Expected context: {CLASSIFIER_CONTEXT_SHAPE}."
        ))
    };
    let Some(object) = record(context) else {
        return Err(fail(format!(
            "expects a context object as its second argument, got {}",
            describe_value(context)
        )));
    };
    if !is_record(object.get("state")) {
        return Err(fail(format!(
            "context.state must be an object, got {}",
            describe_value(object.get("state"))
        )));
    }
    if let Some(images) = object.get("images") {
        let Value::Array(images) = images else {
            return Err(fail(format!(
                "context.images must be an array, got {}",
                describe_value(Some(images))
            )));
        };
        for (index, image) in images.iter().enumerate() {
            let valid = record(Some(image)).is_some_and(|image| {
                image.get("type").and_then(Value::as_str) == Some("image")
                    && image.get("data").is_some_and(Value::is_string)
                    && image.get("mimeType").is_some_and(Value::is_string)
            });
            if !valid {
                return Err(fail(format!(
                    "context.images[{index}] must be an image block, got {}",
                    describe_value(Some(image))
                )));
            }
        }
    }
    let questions = object.get("questions");
    let Some(questions) = record(questions).filter(|questions| !questions.is_empty()) else {
        return Err(fail(format!(
            "context.questions must map question IDs to questions, got {}",
            describe_value(questions)
        )));
    };
    for (id, question) in questions {
        let at = format!("context.questions.{id}");
        let Some(question_object) = record(Some(question)) else {
            return Err(fail(format!(
                "{at} must be a question object, got {}",
                describe_value(Some(question))
            )));
        };
        if !question_object
            .get("instructions")
            .is_some_and(Value::is_string)
        {
            return Err(fail(format!("{at}.instructions must be a string")));
        }
        let criteria = question_object.get("criteria");
        match question_object.get("type").and_then(Value::as_str) {
            Some("choice") => {
                let valid = record(criteria)
                    .is_some_and(|criteria| is_strings(&criteria.values().collect::<Vec<_>>()));
                if !valid {
                    return Err(fail(format!(
                        "{at} is a \"choice\" question, so criteria must map each label to its meaning"
                    )));
                }
            }
            Some("score") => {
                let valid = matches!(criteria, Some(Value::Array(levels)) if is_strings(&levels.iter().collect::<Vec<_>>()));
                if !valid {
                    return Err(fail(format!(
                        "{at} is a \"score\" question, so criteria must list the levels as strings, lowest first"
                    )));
                }
            }
            Some("bool") => {
                let valid = record(criteria).is_some_and(|criteria| {
                    criteria.get("true").is_some_and(Value::is_string)
                        && criteria.get("false").is_some_and(Value::is_string)
                });
                if !valid {
                    return Err(fail(format!(
                        "{at} is a \"bool\" question, so criteria must be {{ true: string, false: string }}"
                    )));
                }
            }
            _ => {
                let shown = question_object
                    .get("type")
                    .map_or_else(|| "undefined".to_owned(), |value| value.to_string());
                return Err(fail(format!(
                    "{at}.type must be \"choice\", \"score\", or \"bool\", got {shown}"
                )));
            }
        }
    }
    Ok(())
}

/// Check a script's image context, so mistakes such as `{ prompt }` fail with the expected shape.
fn check_images_context(context: Option<&Value>) -> Result<()> {
    let fail = |problem: String| {
        Error::msg(format!(
            "models.generateImages() {problem}. Expected context: {{ input: [{{ type: \"text\", text: <prompt> }}, ...optional {{ type: \"image\", data: <base64>, mimeType }} references] }}."
        ))
    };
    let Some(object) = record(context) else {
        return Err(fail(format!(
            "expects a context object as its second argument, got {}",
            describe_value(context)
        )));
    };
    let input = object.get("input");
    let Some(blocks) = input
        .and_then(Value::as_array)
        .filter(|blocks| !blocks.is_empty())
    else {
        return Err(fail(format!(
            "context.input must be a non-empty array of blocks, got {}",
            describe_value(input)
        )));
    };
    for (index, block) in blocks.iter().enumerate() {
        let valid = record(Some(block)).is_some_and(|block| {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => block.get("text").is_some_and(Value::is_string),
                Some("image") => {
                    block.get("data").is_some_and(Value::is_string)
                        && block.get("mimeType").is_some_and(Value::is_string)
                }
                _ => false,
            }
        });
        if !valid {
            return Err(fail(format!(
                "context.input[{index}] must be a text or image block, got {}",
                describe_value(Some(block))
            )));
        }
    }
    Ok(())
}

/// Resolve the script's model by provider and id only, so a script-supplied base URL or headers never receive the
/// credentials, with errors that say what to do.
fn resolve_model(
    name: &str,
    kind: &str,
    model: Option<&Value>,
    models: &dyn CodemodeModels,
) -> Result<Value> {
    let list_hint =
        format!("List the {kind} models you can use with models.getAvailableOfType(\"{kind}\").");
    let ids = record(model)
        .and_then(|model| Some((model.get("provider")?.as_str()?, model.get("id")?.as_str()?)));
    let Some((provider, id)) = ids else {
        let undefined_hint = if matches!(model, None | Some(Value::Null)) {
            " models.getModelOfType() returns undefined for an unknown provider or id."
        } else {
            ""
        };
        return Err(Error::msg(format!(
            "{name}() expects {} model as its first argument, got {}.{undefined_hint} {list_hint}",
            with_article(kind),
            describe_value(model)
        )));
    };
    if let Some(resolved) = models.model_of_type(kind, provider, id) {
        return Ok(resolved);
    }
    let actual = MODEL_TYPES
        .iter()
        .find(|other| **other != kind && models.model_of_type(other, provider, id).is_some());
    Err(Error::msg(match actual {
        Some(actual) => format!(
            "\"{provider}/{id}\" is {} model, not {} model. {list_hint}",
            with_article(actual),
            with_article(kind)
        ),
        None => format!("Unknown {kind} model \"{provider}/{id}\". {list_hint}"),
    }))
}

/// The result of a model call as the tool returns it: the whole result for the script, usage counted by the Harness.
fn model_result(label: &str, result: Value) -> ToolExecutionResult {
    let stop_reason = result
        .get("stopReason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let ok = stop_reason == "stop";
    let message = result
        .get("errorMessage")
        .and_then(Value::as_str)
        .unwrap_or("");
    let text = if ok {
        format!("{label} done")
    } else {
        format!("{label} {stop_reason}: {message}")
    };
    ToolExecutionResult {
        output: Some(vec![json!({"type": "text", "text": text})]),
        is_error: (!ok).then_some(true),
        usage: result
            .get("usage")
            .filter(|usage| !usage.is_null())
            .cloned(),
        structured_output: Some(result),
        ..Default::default()
    }
}

fn model_call_parameters() -> Value {
    json!({"type": "object", "properties": {"model": {}, "context": {}}, "required": ["model", "context"]})
}

fn label_of(model: &Value) -> String {
    let field = |name: &str| {
        model
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    format!("{}/{}", field("provider"), field("id"))
}

/// The internal tools behind `models.classify()` and `models.generateImages()`.
pub fn create_model_tools(models: SharedCodemodeModels) -> Vec<ToolRegistration> {
    let classify_models = models.clone();
    let mut classify = ToolRegistration::new(
        CLASSIFY_TOOL,
        "models.classify() of code mode scripts.",
        model_call_parameters(),
        move |args, _api, context| {
            let models = classify_models.clone();
            async move {
                let model = resolve_model(
                    "models.classify",
                    "classifier",
                    args.get("model"),
                    models.as_ref(),
                )?;
                check_classifier_context(args.get("context"))?;
                let context_value = args.get("context").cloned().unwrap_or(Value::Null);
                let result = models.classify(&model, &context_value, &context).await?;
                Ok(model_result(
                    &format!("classify {}", label_of(&model)),
                    result,
                ))
            }
        },
    );
    classify.structured_output_schema = Some(json!({}));
    classify.callers = Some(vec![Caller::Tools]);
    let mut generate = ToolRegistration::new(
        GENERATE_IMAGES_TOOL,
        "models.generateImages() of code mode scripts.",
        model_call_parameters(),
        move |args, _api, context| {
            let models = models.clone();
            async move {
                let model = resolve_model(
                    "models.generateImages",
                    "image",
                    args.get("model"),
                    models.as_ref(),
                )?;
                check_images_context(args.get("context"))?;
                let context_value = args.get("context").cloned().unwrap_or(Value::Null);
                let result = models
                    .generate_images(&model, &context_value, &context)
                    .await?;
                Ok(model_result(
                    &format!("generateImages {}", label_of(&model)),
                    result,
                ))
            }
        },
    );
    generate.structured_output_schema = Some(json!({}));
    generate.callers = Some(vec![Caller::Tools]);
    vec![classify, generate]
}
