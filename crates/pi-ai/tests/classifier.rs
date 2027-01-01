//! Offline tests for the classifier slice (`ClassifierApi`, the `typesafe`
//! provider, System One / Decisions adapters), against a loopback server.

mod common;

use common::mock_http::{serve, Reply};
use indexmap::IndexMap;
use pi_ai::classifier::{
    calculate_classifier_cost, classify, get_classifier_model, ClassifierAnswer, ClassifierApi,
    ClassifierBoolCriteria, ClassifierBoolQuestion, ClassifierChoiceQuestion, ClassifierContext,
    ClassifierCost, ClassifierCostRates, ClassifierCostTier, ClassifierModel, ClassifierOptions,
    ClassifierPayloadHook, ClassifierQuestion, ClassifierScoreQuestion, ClassifierStopReason,
    KnownClassifierApi, CLASSIFIER_MODELS,
};
use pi_protocol::{ImageContent, Usage};
use serde_json::json;

fn model(api: KnownClassifierApi, provider: &str, base_url: &str, image: bool) -> ClassifierModel {
    let mut model = get_classifier_model("typesafe", "jev-latest")
        .expect("catalogued")
        .clone();
    model.api = ClassifierApi::Known(api);
    model.provider = pi_protocol::ProviderId::new(provider);
    model.base_url = base_url.to_string();
    if image {
        model.input.push(pi_ai::images::ImageModality::Image);
    }
    model.cost = ClassifierCost {
        rates: ClassifierCostRates {
            input: 1_000_000.0,
            ..Default::default()
        },
        tiers: Vec::new(),
    };
    model
}

fn context() -> ClassifierContext {
    let mut questions = IndexMap::new();
    questions.insert(
        "tone".to_string(),
        ClassifierQuestion::Choice(ClassifierChoiceQuestion {
            instructions: "Pick the tone".into(),
            criteria: IndexMap::from([
                ("calm".to_string(), "relaxed".to_string()),
                ("angry".to_string(), String::new()),
            ]),
        }),
    );
    questions.insert(
        "urgency".to_string(),
        ClassifierQuestion::Score(ClassifierScoreQuestion {
            instructions: "Rate urgency".into(),
            criteria: vec!["low".into(), "high".into()],
        }),
    );
    questions.insert(
        "spam".to_string(),
        ClassifierQuestion::Bool(ClassifierBoolQuestion {
            instructions: "Is it spam?".into(),
            criteria: ClassifierBoolCriteria {
                when_true: "junk".into(),
                when_false: "wanted".into(),
            },
        }),
    );
    ClassifierContext {
        state: json!({"subject": "hi"}).as_object().cloned().unwrap(),
        images: Vec::new(),
        questions,
    }
}

fn options(key: &str) -> ClassifierOptions {
    ClassifierOptions {
        api_key: Some(key.to_string()),
        max_retries: Some(0),
        ..Default::default()
    }
}

#[test]
fn catalog_mirrors_the_upstream_typesafe_provider() {
    let jev = get_classifier_model("typesafe", "jev-latest").expect("typesafe/jev-latest");
    assert_eq!(
        jev.api,
        ClassifierApi::Known(KnownClassifierApi::TypesafeSystemOne)
    );
    assert_eq!(jev.base_url, "https://api.typesafe.ai/v1/");
    assert_eq!(jev.context_window, 64000);
    assert!(!jev.accepts_images());
    // Providers that carry classifier rows upstream.
    for provider in [
        "typesafe",
        "openai",
        "openrouter",
        "opencode",
        "cloudflare-workers-ai",
        "vercel-ai-gateway",
    ] {
        assert!(CLASSIFIER_MODELS.contains_key(provider), "{provider}");
    }
    // Tiered pricing and image input survive the generator.
    let luna = get_classifier_model("openai", "gpt-6-luna").expect("luna");
    assert_eq!(
        luna.api,
        ClassifierApi::Known(KnownClassifierApi::OpenAiDecisions)
    );
    assert!(luna.accepts_images());
    assert_eq!(luna.cost.tiers.len(), 1);
    assert_eq!(luna.cost.tiers[0].input_tokens_above, 272000);
    assert_eq!(luna.cost.tiers[0].rates.input, 0.2);
}

#[test]
fn api_ids_round_trip() {
    for api in KnownClassifierApi::ALL {
        assert_eq!(KnownClassifierApi::parse(api.as_str()), Some(api));
        let json = serde_json::to_string(&ClassifierApi::Known(api)).unwrap();
        assert_eq!(json, format!("\"{}\"", api.as_str()));
    }
    assert_eq!(
        serde_json::from_str::<ClassifierApi>("\"my-api\"").unwrap(),
        ClassifierApi::Custom("my-api".into())
    );
}

#[test]
fn highest_matching_tier_prices_the_whole_request() {
    let cost = ClassifierCost {
        rates: ClassifierCostRates {
            input: 1.0,
            ..Default::default()
        },
        tiers: vec![
            ClassifierCostTier {
                input_tokens_above: 100,
                rates: ClassifierCostRates {
                    input: 2.0,
                    ..Default::default()
                },
            },
            ClassifierCostTier {
                input_tokens_above: 1000,
                rates: ClassifierCostRates {
                    input: 3.0,
                    ..Default::default()
                },
            },
        ],
    };
    let mut usage = Usage {
        input: 2000,
        ..Usage::default()
    };
    calculate_classifier_cost(&cost, &mut usage);
    assert!((usage.cost.input - 0.006).abs() < 1e-12);
    let mut small = Usage {
        input: 50,
        ..Usage::default()
    };
    calculate_classifier_cost(&cost, &mut small);
    assert!((small.cost.total - 0.00005).abs() < 1e-12);
}

#[tokio::test]
async fn typesafe_system_one_round_trip() {
    let (base, seen) = serve(vec![Reply::json(
        200,
        json!({
            "answers": {
                "tone": {"type": "choice", "choice": "calm", "probabilities": {"calm": 0.9, "angry": 0.1}, "confidence": 0.8},
                "urgency": {"type": "score", "score": 1.5, "confidence": 0.7},
                "spam": {"type": "noul", "noul": 0.05},
            },
            "usage": {"input_tokens": 12, "output_tokens": 3},
        }),
    )])
    .await;
    let model = model(
        KnownClassifierApi::TypesafeSystemOne,
        "typesafe",
        &format!("{base}/v1/"),
        false,
    );
    let mut opts = options("secret");
    opts.headers.insert("X-Extra".into(), Some("1".into()));
    let result = classify(&model, &context(), &opts).await;

    assert_eq!(
        result.stop_reason,
        ClassifierStopReason::Stop,
        "{:?}",
        result.error_message
    );
    assert_eq!(result.answers.len(), 3);
    assert!(matches!(&result.answers["spam"], ClassifierAnswer::Bool(a) if a.probability == 0.05));
    match &result.answers["tone"] {
        ClassifierAnswer::Choice(answer) => {
            assert_eq!(answer.choice, "calm");
            assert_eq!(answer.probabilities["angry"], 0.1);
        }
        other => panic!("{other:?}"),
    }
    // 12 input tokens at $1 per token (1_000_000 per million).
    let usage = result.usage.expect("usage");
    assert_eq!((usage.input, usage.output, usage.total), (12, 3, 15));
    assert!((usage.cost.input - 12.0).abs() < 1e-9);

    let request = seen.lock().unwrap()[0].clone();
    assert_eq!(request.path, "/v1/systemone");
    assert_eq!(request.headers["authorization"], "Bearer secret");
    assert_eq!(request.headers["x-extra"], "1");
    let body = request.json();
    assert_eq!(body["model"], "jev-latest");
    assert_eq!(body["state"], json!({"subject": "hi"}));
    // Bool questions travel as `noul`; the other types keep their name.
    assert_eq!(body["questions"]["spam"]["type"], "noul");
    assert_eq!(body["questions"]["tone"]["type"], "choice");
    assert_eq!(body["questions"]["tone"]["criteria"]["calm"], "relaxed");
    assert_eq!(
        body["questions"]["urgency"]["criteria"],
        json!(["low", "high"])
    );
    assert_eq!(
        body["questions"]["spam"]["criteria"],
        json!({"true": "junk", "false": "wanted"})
    );
}

#[tokio::test]
async fn missing_answers_fail_after_usage_is_recorded() {
    let (base, _) = serve(vec![Reply::json(
        200,
        json!({"answers": {}, "usage": {"input_tokens": 4}}),
    )])
    .await;
    let model = model(
        KnownClassifierApi::TypesafeSystemOne,
        "typesafe",
        &base,
        false,
    );
    let result = classify(&model, &context(), &options("k")).await;
    assert_eq!(result.stop_reason, ClassifierStopReason::Error);
    assert_eq!(
        result.error_message.as_deref(),
        Some("System One API did not return an answer for tone")
    );
    assert_eq!(result.usage.expect("billed").input, 4);
    assert!(result.answers.is_empty());
}

#[tokio::test]
async fn provider_errors_carry_the_status_and_body() {
    let (base, _) = serve(vec![Reply::json(401, json!({"error": "bad key"}))]).await;
    let model = model(
        KnownClassifierApi::TypesafeSystemOne,
        "typesafe",
        &base,
        false,
    );
    let result = classify(&model, &context(), &options("k")).await;
    assert_eq!(result.stop_reason, ClassifierStopReason::Error);
    let message = result.error_message.expect("message");
    assert!(
        message.starts_with("System One API error (401): "),
        "{message}"
    );
    assert!(message.contains("bad key"), "{message}");
}

#[tokio::test]
async fn a_missing_key_and_an_image_on_a_text_model_are_error_results() {
    let model = model(
        KnownClassifierApi::TypesafeSystemOne,
        "no-such-provider",
        "http://127.0.0.1:9",
        false,
    );
    let no_key = classify(&model, &context(), &ClassifierOptions::default()).await;
    assert_eq!(no_key.stop_reason, ClassifierStopReason::Error);
    assert_eq!(
        no_key.error_message.as_deref(),
        Some("No API key for provider: no-such-provider")
    );

    let mut with_image = context();
    with_image.images.push(ImageContent {
        mime_type: "image/png".into(),
        data: "AAAA".into(),
    });
    let rejected = classify(&model, &with_image, &options("k")).await;
    assert_eq!(
        rejected.error_message.as_deref(),
        Some("Model no-such-provider/jev-latest does not accept image input")
    );
}

fn bool_context() -> ClassifierContext {
    let mut ctx = context();
    ctx.questions.retain(|id, _| id == "spam");
    ctx
}

fn tokenize_reply(ids: &[i64]) -> Reply {
    Reply::json(200, json!({ "tokens": ids }))
}

fn completion_reply(entries: &[(i64, f64)]) -> Reply {
    let top: Vec<_> = entries
        .iter()
        .map(|(id, l)| json!({"id": id, "logprob": l}))
        .collect();
    Reply::json(
        200,
        json!({ "completion_probabilities": [{ "top_logprobs": top }] }),
    )
}

#[tokio::test]
async fn llama_cpp_reads_label_logprobs_without_an_api_key() {
    let (base, seen) = serve(vec![
        tokenize_reply(&[10]),
        tokenize_reply(&[10, 100]),
        tokenize_reply(&[10, 200]),
        Reply::json(200, json!({"prompt": "<sys>...<think>"})),
        completion_reply(&[(100, -0.2231435513), (200, -1.6094379124), (7, -3.0)]),
    ])
    .await;
    let model = model(
        KnownClassifierApi::LlamaCppClassify,
        "llama.cpp",
        &format!("{base}/v1"),
        false,
    );
    let opts = ClassifierOptions {
        max_retries: Some(0),
        ..Default::default()
    };
    let result = classify(&model, &bool_context(), &opts).await;
    assert_eq!(
        result.stop_reason,
        ClassifierStopReason::Stop,
        "{:?}",
        result.error_message
    );
    let ClassifierAnswer::Bool(answer) = &result.answers["spam"] else {
        panic!("bool")
    };
    // softmax(-0.2231, -1.6094) = (0.8, 0.2)
    assert!(
        (answer.probability - 0.8).abs() < 1e-6,
        "{}",
        answer.probability
    );

    let seen = seen.lock().unwrap();
    let paths: Vec<_> = seen.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/tokenize",
            "/tokenize",
            "/tokenize",
            "/apply-template",
            "/completion"
        ]
    );
    assert!(seen
        .iter()
        .all(|r| !r.headers.contains_key("authorization")));
    assert_eq!(seen[1].json()["content"], "\nYes");
    let template = seen[3].json();
    assert_eq!(template["chat_template_kwargs"]["enable_thinking"], false);
    assert_eq!(template["messages"][1]["role"], "user");
    let completion = seen[4].json();
    assert_eq!(completion["prompt"], "<sys>...<think></think>");
    assert_eq!(completion["n_predict"], 1);
    assert_eq!(completion["n_probs"], 256);
}

#[tokio::test]
async fn llama_cpp_deepens_the_readout_when_a_label_is_missing() {
    let (base, seen) = serve(vec![
        tokenize_reply(&[10]),
        tokenize_reply(&[10, 300]),
        tokenize_reply(&[10, 400]),
        Reply::json(200, json!({"prompt": "p"})),
        completion_reply(&[(300, -0.1)]),
        completion_reply(&[(300, -0.6931471806), (400, -0.6931471806)]),
    ])
    .await;
    let model = model(
        KnownClassifierApi::LlamaCppClassify,
        "llama.cpp",
        &base,
        false,
    );
    let opts = ClassifierOptions {
        max_retries: Some(0),
        temperature: Some(1.0),
        ..Default::default()
    };
    let result = classify(&model, &bool_context(), &opts).await;
    assert_eq!(
        result.stop_reason,
        ClassifierStopReason::Stop,
        "{:?}",
        result.error_message
    );
    let ClassifierAnswer::Bool(answer) = &result.answers["spam"] else {
        panic!("bool")
    };
    assert!((answer.probability - 0.5).abs() < 1e-6);
    let seen = seen.lock().unwrap();
    assert_eq!(seen[4].json()["n_probs"], 256);
    assert_eq!(seen[5].json()["n_probs"], 4096);
}

#[tokio::test]
async fn llama_cpp_reports_server_errors_and_unsupported_input() {
    let (base, _) = serve(vec![Reply::json(
        500,
        json!({"error": {"message": "boom"}}),
    )])
    .await;
    let model = model(
        KnownClassifierApi::LlamaCppClassify,
        "llama.cpp",
        &base,
        true,
    );
    let opts = ClassifierOptions {
        max_retries: Some(0),
        ..Default::default()
    };
    let failed = classify(&model, &bool_context(), &opts).await;
    assert_eq!(failed.stop_reason, ClassifierStopReason::Error);
    assert!(failed.answers.is_empty());
    assert!(
        failed
            .error_message
            .as_deref()
            .unwrap()
            .contains("llama.cpp"),
        "{:?}",
        failed.error_message
    );

    let mut with_image = bool_context();
    with_image.images.push(ImageContent {
        mime_type: "image/png".into(),
        data: "AAAA".into(),
    });
    let rejected = classify(&model, &with_image, &opts).await;
    assert_eq!(
        rejected.error_message.as_deref(),
        Some("llama.cpp classification does not support image input")
    );
}

#[tokio::test]
async fn openai_decisions_wire_shape_and_answers() {
    let (base, seen) = serve(vec![Reply::json(
        200,
        json!({
            "answers": [
                {"name": "tone", "type": "choice", "choice": "calm", "probabilities": [{"value": "calm", "probability": 0.7}, {"value": "angry", "probability": 0.3}], "confidence": 0.6},
                {"name": "urgency", "type": "score", "score": 0.5, "confidence": 0.4},
                {"name": "spam", "type": "predicate", "probability": 0.2},
            ],
            "usage": {"input_tokens": 3, "output_tokens": 0},
        }),
    )])
    .await;
    let model = model(
        KnownClassifierApi::OpenAiDecisions,
        "openai",
        &format!("{base}/v1"),
        true,
    );
    let mut ctx = context();
    ctx.images.push(ImageContent {
        mime_type: "image/png".into(),
        data: "AAAA".into(),
    });
    let result = classify(&model, &ctx, &options("sk")).await;
    assert_eq!(
        result.stop_reason,
        ClassifierStopReason::Stop,
        "{:?}",
        result.error_message
    );
    assert!(matches!(&result.answers["spam"], ClassifierAnswer::Bool(a) if a.probability == 0.2));

    let request = seen.lock().unwrap()[0].clone();
    assert_eq!(request.path, "/v1/decisions");
    let body = request.json();
    let input = &body["input"][0];
    assert_eq!(input["role"], "user");
    assert_eq!(input["content"][0]["type"], "input_text");
    assert_eq!(
        input["content"][1]["image_url"],
        "data:image/png;base64,AAAA"
    );
    let questions = body["questions"].as_array().unwrap();
    let names: Vec<_> = questions
        .iter()
        .map(|q| q["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["tone", "urgency", "spam"]);
    assert_eq!(
        questions[0]["choices"],
        json!([{"value": "calm", "description": "relaxed"}, {"value": "angry"}])
    );
    assert_eq!(
        questions[1]["levels"],
        json!([{"label": "low"}, {"label": "high"}])
    );
    assert_eq!(questions[2]["type"], "predicate");
    assert_eq!(
        questions[2]["instructions"],
        "Is it spam?\n\nTrue means: junk\nFalse means: wanted"
    );
}

#[tokio::test]
async fn openai_decisions_gateway_timeout_is_not_retried_and_refusals_fail() {
    let (base, seen) = serve(vec![
        Reply::json(504, json!("<html>timeout</html>")),
        Reply::json(200, json!({"answers": []})),
    ])
    .await;
    let model = model(KnownClassifierApi::OpenAiDecisions, "openai", &base, false);
    let mut opts = options("sk");
    opts.max_retries = Some(3);
    let result = classify(&model, &context(), &opts).await;
    assert_eq!(seen.lock().unwrap().len(), 1, "504 must not be retried");
    assert!(result
        .error_message
        .expect("message")
        .starts_with("OpenAI Decisions error (504): the request timed out at the gateway."));

    let (base, _) = serve(vec![Reply::json(
        200,
        json!({"answers": [{"name": "tone", "type": "refusal"}]}),
    )])
    .await;
    let model = self::model(KnownClassifierApi::OpenAiDecisions, "openai", &base, false);
    let refused = classify(&model, &context(), &options("sk")).await;
    assert_eq!(
        refused.error_message.as_deref(),
        Some("OpenAI Decisions refused to answer tone")
    );
}

#[tokio::test]
async fn cloudflare_envelopes_are_unwrapped_and_the_account_id_expands() {
    let answers = json!({
        "tone": {"type": "choice", "choice": "calm", "probabilities": {"calm": 1.0}, "confidence": 1.0},
        "urgency": {"type": "score", "score": 2.0, "confidence": 0.5},
        "spam": {"type": "noul", "noul": 0.0},
    });
    let (base, seen) = serve(vec![
        Reply::json(200, json!({"success": true, "result": {"state": "Completed", "result": {"answers": answers}}})),
        Reply::json(200, json!({"success": true, "result": {"model": "m", "answers": answers}})),
        Reply::json(200, json!({"success": false, "errors": [{"message": "no quota"}]})),
    ])
    .await;
    let mut model = model(
        KnownClassifierApi::CloudflareWorkersAiSystemOne,
        "cloudflare-workers-ai",
        &format!("{base}/client/v4/accounts/{{ACCT_FOR_TEST}}/ai"),
        false,
    );
    model.id = "typesafe/jev".into();
    let mut opts = options("cf");
    opts.env = Some([("ACCT_FOR_TEST".to_string(), "acct-1".to_string())].into());
    for _ in 0..2 {
        let result = classify(&model, &context(), &opts).await;
        assert_eq!(
            result.stop_reason,
            ClassifierStopReason::Stop,
            "{:?}",
            result.error_message
        );
        assert_eq!(result.answers.len(), 3);
    }
    let failed = classify(&model, &context(), &opts).await;
    assert_eq!(
        failed.error_message.as_deref(),
        Some("Cloudflare Workers AI error: no quota")
    );

    let first = seen.lock().unwrap()[0].clone();
    assert_eq!(first.path, "/client/v4/accounts/acct-1/ai/run");
    let body = first.json();
    assert_eq!(body["model"], "typesafe/jev");
    assert_eq!(body["input"]["questions"]["spam"]["type"], "noul");
}

#[tokio::test]
async fn on_payload_replaces_the_body_and_the_timeout_aborts_the_attempt() {
    let (base, seen) = serve(vec![
        Reply::json(200, json!({"answers": {}})),
        Reply::json(200, json!({"answers": {}})).delayed(2_000),
    ])
    .await;
    let model = model(
        KnownClassifierApi::TypesafeSystemOne,
        "typesafe",
        &base,
        false,
    );
    let mut opts = options("k");
    opts.on_payload = Some(ClassifierPayloadHook::sync(|payload, _| {
        let mut payload = payload.clone();
        payload["model"] = json!("replaced");
        Some(payload)
    }));
    let _ = classify(&model, &ClassifierContext::default(), &opts).await;
    assert_eq!(seen.lock().unwrap()[0].json()["model"], "replaced");

    let mut slow = options("k");
    slow.timeout_ms = Some(100);
    let timed_out = classify(&model, &ClassifierContext::default(), &slow).await;
    assert_eq!(timed_out.stop_reason, ClassifierStopReason::Error);
    assert_eq!(
        timed_out.error_message.as_deref(),
        Some("Request timed out after 100ms")
    );
}
