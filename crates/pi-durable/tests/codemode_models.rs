//! Port of `test/codemode-models.test.ts`: `models.*` of code mode scripts.
//!
//! The TypeScript test registers a classifier and an image provider in a pi-ai `MutableModels`; this port's
//! `HarnessModels` has no catalog, classifier or image calls, so the test implements [`CodemodeModels`] (the trait
//! `CodemodeToolOptions::models` takes) over the same two models. Everything else (internal tools, usage accounting,
//! the slot limit, validation messages) is exercised through the real tool and extension.

mod codemode_support;
mod harness_support;
mod support;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use codemode_support::*;
use harness_support::*;
use pi_chord::context::Context;
use pi_durable::codemode::{CodemodeModels, CodemodeToolOptions};
use pi_durable::harness::usage::{usage_doc, UsageState};
use pi_durable::harness::SubmissionDraft;
use pi_durable::Result;
use serde_json::{json, Value};

fn usage() -> Value {
    json!({
        "input": 10, "output": 2, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 12,
        "cost": {"input": 0.001, "output": 0.0002, "cacheRead": 0, "cacheWrite": 0, "total": 0.0012}
    })
}

#[derive(Default)]
struct TestModels {
    classify: AtomicUsize,
    images: AtomicUsize,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    /// Hold classifier calls until four run, then a little longer, so a fifth would show up.
    at_four: AtomicBool,
    gate: Option<Signal>,
}

fn catalog() -> Vec<Value> {
    vec![
        json!({
            "id": "judge", "name": "Judge", "api": "test-classifier", "provider": "test",
            "baseUrl": "https://example.invalid", "input": ["text"], "type": "classifier", "contextWindow": 1000,
            "headers": {"authorization": "secret"}
        }),
        json!({
            "id": "painter", "name": "Painter", "api": "test-images", "provider": "test",
            "baseUrl": "https://example.invalid", "input": ["text"], "type": "image", "output": ["image"]
        }),
    ]
}

#[async_trait]
impl CodemodeModels for TestModels {
    fn models_of_type(&self, kind: &str, provider: Option<&str>) -> Vec<Value> {
        catalog()
            .into_iter()
            .filter(|model| {
                model["type"] == kind
                    && provider.is_none_or(|provider| model["provider"] == provider)
            })
            .collect()
    }

    async fn available_of_type(
        &self,
        kind: &str,
        provider: Option<&str>,
        _context: &Context,
    ) -> Result<Vec<Value>> {
        Ok(self.models_of_type(kind, provider))
    }

    fn model_of_type(&self, kind: &str, provider: &str, id: &str) -> Option<Value> {
        catalog().into_iter().find(|model| {
            model["type"] == kind && model["provider"] == provider && model["id"] == id
        })
    }

    async fn classify(
        &self,
        _model: &Value,
        classifier_context: &Value,
        _context: &Context,
    ) -> Result<Value> {
        self.classify.fetch_add(1, Ordering::SeqCst);
        if classifier_context["state"]["fail"] == true {
            return Ok(
                json!({"answers": {}, "stopReason": "error", "errorMessage": "quota exceeded"}),
            );
        }
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        let gate = self.gate.clone().expect("a gate");
        if self.at_four.load(Ordering::SeqCst) && now == 4 {
            let gate = gate.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                gate.set();
            });
        }
        gate.wait().await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok(json!({"answers": {"good": {"value": true}}, "usage": usage(), "stopReason": "stop"}))
    }

    async fn generate_images(
        &self,
        _model: &Value,
        _images_context: &Value,
        _context: &Context,
    ) -> Result<Value> {
        self.images.fetch_add(1, Ordering::SeqCst);
        Ok(
            json!({"output": [{"type": "image", "data": PNG, "mimeType": "image/png"}], "stopReason": "stop"}),
        )
    }
}

struct ModelsChat {
    setup: Setup,
    models: Arc<TestModels>,
    gate: Signal,
}

/// A chat whose models also have a classifier and an image model of a test provider, and the code mode extension.
fn models_chat(at_four: bool, open_gate: bool) -> ModelsChat {
    let setup = setup();
    let gate = Signal::new();
    if open_gate {
        gate.set();
    }
    let models = Arc::new(TestModels {
        at_four: AtomicBool::new(at_four),
        gate: Some(gate.clone()),
        ..Default::default()
    });
    install_extension(
        &setup,
        CodemodeToolOptions::new(new_sandbox()).with_models(models.clone()),
    );
    ModelsChat {
        setup,
        models,
        gate,
    }
}

struct Ran {
    text: String,
    message: Value,
    usage: Option<UsageState>,
}

async fn run(
    chat: &ModelsChat,
    code: &str,
    env: Option<Arc<dyn pi_durable::env::ExecutionEnv>>,
) -> Ran {
    chat.setup.faux.respond([script(code), done()]);
    let (harness, root) = open_with(storage(), &chat.setup, env).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let message = result_message(&all_entries(&root).await);
    let text: String = message["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| match item["text"].as_str() {
            Some(text) => text.to_owned(),
            None => format!("<{}>", item["type"].as_str().unwrap_or("")),
        })
        .collect();
    let text = strip_header(&text);
    let usage = harness
        .session()
        .snapshot_as::<UsageState>(usage_doc(), root.id, ctx())
        .await
        .unwrap();
    harness.close(ctx()).await.unwrap();
    Ran {
        text,
        message,
        usage,
    }
}

fn call_rows(message: &Value) -> Vec<(String, String)> {
    message["details"]["calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|call| {
            (
                call["name"].as_str().unwrap().to_owned(),
                call["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

const BOOL_CONTEXT: &str = r#"{ state: {}, questions: { good: { type: "bool", instructions: "?", criteria: { true: "y", false: "n" } } } }"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reads_the_model_catalog_without_credentials_in_headers() {
    let chat = models_chat(false, true);
    let ran = run(
        &chat,
        r#"const classifiers = await models.getModelsOfType("classifier", "test");
        const one = await models.getModelOfType("classifier", "test", "judge");
        const available = await models.getAvailableOfType("image");
        return [classifiers.map((m) => m.id), one.id, "headers" in one, available.map((m) => m.id)];"#,
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&ran.text).unwrap(),
        json!([["judge"], "judge", false, ["painter"]]),
        "{}",
        ran.text
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn classifies_through_an_internal_tool_a_nested_call_with_its_usage_hidden_from_tools_and_listings(
) {
    let chat = models_chat(false, true);
    let ran = run(
        &chat,
        r#"const model = await models.getModelOfType("classifier", "test", "judge");
        const result = await models.classify(model, {
            state: { text: "hi" },
            questions: { good: { type: "bool", instructions: "Is it good?", criteria: { true: "yes", false: "no" } } },
        });
        const found = (await searchTools("classify generate images models")).length;
        const described = (await describeTool("pi.codemode.models.classify")) !== undefined;
        return [result.stopReason, result.answers.good.value, Object.keys(tools).some((name) => name.includes("models")), ALL_TOOLS.some((tool) => tool.name.includes("models")), found, described];"#,
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&ran.text).unwrap(),
        json!(["stop", true, false, false, 0, false]),
        "{}",
        ran.text
    );
    assert_eq!(chat.models.classify.load(Ordering::SeqCst), 1);
    assert_eq!(
        call_rows(&ran.message),
        vec![("models.classify".to_owned(), "ok".to_owned())]
    );
    // Counted once, under the internal tool, by the Harness.
    let usage = ran.usage.unwrap();
    let total = usage.tools["pi.codemode.models.classify"]["cost"]["total"]
        .as_f64()
        .unwrap();
    assert!((total - 0.0012).abs() < 1e-9, "{total}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resolves_a_model_call_that_failed_with_its_result_as_the_coding_agent_does() {
    let chat = models_chat(false, true);
    let ran = run(
        &chat,
        r#"const model = await models.getModelOfType("classifier", "test", "judge");
        const result = await models.classify(model, {
            state: { fail: true },
            questions: { good: { type: "bool", instructions: "?", criteria: { true: "y", false: "n" } } },
        });
        return [result.stopReason, result.errorMessage];"#,
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&ran.text).unwrap(),
        json!(["error", "quota exceeded"]),
        "{}",
        ran.text
    );
    // The row still shows the failure.
    assert_eq!(
        call_rows(&ran.message),
        vec![("models.classify".to_owned(), "error".to_owned())]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejects_a_bad_classifier_context_with_the_expected_shape_before_any_request() {
    let chat = models_chat(false, true);
    let ran = run(
        &chat,
        r#"const model = await models.getModelOfType("classifier", "test", "judge");
        try { await models.classify(model, { prompt: "x" }); } catch (error) { return error.message; }"#,
        None,
    )
    .await;
    assert!(
        ran.text.contains("context.state must be an object"),
        "{}",
        ran.text
    );
    assert!(ran.text.contains("Expected context:"));
    assert_eq!(chat.models.classify.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runs_at_most_four_model_calls_at_once() {
    let chat = models_chat(true, false);
    let ran = run(
        &chat,
        &format!(
            r#"const model = await models.getModelOfType("classifier", "test", "judge");
            const context = {BOOL_CONTEXT};
            return (await Promise.all(Array.from({{ length: 8 }}, () => models.classify(model, context)))).length;"#
        ),
        None,
    )
    .await;
    assert_eq!(ran.text, "8");
    assert_eq!(chat.models.classify.load(Ordering::SeqCst), 8);
    assert_eq!(chat.models.max_in_flight.load(Ordering::SeqCst), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn does_not_start_a_model_call_that_waited_for_a_slot_after_the_script_ended() {
    let chat = models_chat(false, false);
    let directory = tempfile::tempdir().unwrap();
    // The result spills to a file after the script ended and before the tool returns. Then the running calls finish
    // and free their slots, which the two waiting calls would take.
    let mut env = HookedEnv::new(directory.path());
    let gate = chat.gate.clone();
    env.before_temp_dir = Some(Arc::new(move || {
        let gate = gate.clone();
        Box::pin(async move {
            gate.set();
            tokio::time::sleep(Duration::from_millis(100)).await;
        })
    }));
    let env: Arc<dyn pi_durable::env::ExecutionEnv> = Arc::new(env);
    let ran = run(
        &chat,
        &format!(
            r#"const model = await models.getModelOfType("classifier", "test", "judge");
            const context = {BOOL_CONTEXT};
            for (let i = 0; i < 6; i++) models.classify(model, context).catch(() => {{}});
            // A journaled call after them: by its result, the first four have been launched.
            await models.getModelsOfType("image");
            return "x".repeat(60000);"#
        ),
        Some(env),
    )
    .await;
    assert!(
        ran.text.contains("[Full output: "),
        "{}",
        &ran.text[..ran.text.len().min(300)]
    );
    assert_eq!(chat.models.classify.load(Ordering::SeqCst), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn notes_generated_images_the_script_did_not_show() {
    let chat = models_chat(false, true);
    let hidden = run(
        &chat,
        r#"const model = await models.getModelOfType("image", "test", "painter");
        const result = await models.generateImages(model, { input: [{ type: "text", text: "a cat" }] });
        return result.output.length;"#,
        None,
    )
    .await;
    assert!(
        hidden.text.contains(
            "Note: models.generateImages() returned 1 image that the script did not show"
        ),
        "{}",
        hidden.text
    );
    let shown = run(
        &models_chat(false, true),
        r#"const model = await models.getModelOfType("image", "test", "painter");
        const result = await models.generateImages(model, { input: [{ type: "text", text: "a cat" }] });
        image(result.output[0]);"#,
        None,
    )
    .await;
    assert!(!shown.text.contains("Note:"), "{}", shown.text);
    assert!(shown.message["content"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["type"] == "image"));
}
