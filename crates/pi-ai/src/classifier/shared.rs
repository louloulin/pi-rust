//! Shared HTTP plumbing for classifier APIs — port of
//! `packages/ai/src/api/classifier-shared.ts`.

use std::collections::BTreeMap;
use std::time::Duration;

use pi_protocol::Usage;
use serde_json::Value;

use super::types::{ClassifierCost, ClassifierModel, ClassifierOptions, ClassifierResponseInfo};
use crate::retry::{
    retry_hint_from_headers, retry_provider_request, ProviderRetryPolicy,
    DEFAULT_MAX_PROVIDER_RETRY_DELAY_MS,
};
use crate::types::{ProviderRetryHint, StreamError};
use crate::utils::error_body::{
    format_provider_error, normalize_provider_error, truncate_provider_error_body,
};

/// Retry budget when the caller sets none (upstream `maxRetries ?? 2`).
const DEFAULT_MAX_RETRIES: u32 = 2;

/// A JSON object field as a finite number, else the upstream error
/// `<label> returned an invalid <field>`.
pub(crate) fn required_number(
    label: &str,
    value: Option<&Value>,
    field: &str,
) -> Result<f64, String> {
    match value.and_then(Value::as_f64) {
        Some(number) if number.is_finite() => Ok(number),
        _ => Err(format!("{label} returned an invalid {field}")),
    }
}

/// Merge header layers case-insensitively: later layers win, a `None` value
/// removes an earlier header (upstream `providerHeadersToRecord`).
fn merged_headers(layers: &[Vec<(String, Option<String>)>]) -> Vec<(String, String)> {
    let mut merged: Vec<(String, String, String)> = Vec::new();
    for layer in layers {
        for (name, value) in layer {
            let lower = name.to_ascii_lowercase();
            merged.retain(|(key, _, _)| *key != lower);
            if let Some(value) = value {
                merged.push((lower, name.clone(), value.clone()));
            }
        }
    }
    merged
        .into_iter()
        .map(|(_, name, value)| (name, value))
        .collect()
}

fn request_headers(
    model: &ClassifierModel,
    api_key: Option<&str>,
    options: &ClassifierOptions,
) -> Vec<(String, String)> {
    let mut base = vec![(
        "content-type".to_string(),
        Some("application/json".to_string()),
    )];
    if let Some(api_key) = api_key {
        base.insert(
            0,
            (
                "authorization".to_string(),
                Some(format!("Bearer {api_key}")),
            ),
        );
    }
    let model_headers = model
        .headers
        .iter()
        .map(|(name, value)| (name.clone(), Some(value.clone())))
        .collect();
    let option_headers = options
        .headers
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    merged_headers(&[base, model_headers, option_headers])
}

/// Posts one JSON classifier request with bearer auth, `on_payload` /
/// `on_response` hooks, a fresh timeout per attempt and provider retries.
/// Returns the parsed response body.
///
/// `no_retry_statuses` lists HTTP statuses that fail at once although they are
/// normally retried.
pub(crate) async fn post_classifier_request(
    url: &str,
    model: &ClassifierModel,
    body: Value,
    options: &ClassifierOptions,
    no_retry_statuses: &[u16],
) -> Result<Value, StreamError> {
    if options.api_key.as_deref().is_none_or(str::is_empty) {
        return Err(StreamError::Malformed(format!(
            "No API key for provider: {}",
            model.provider
        )));
    }
    post_classifier_json(url, model, body, options, no_retry_statuses, true).await
}

/// Like [`post_classifier_request`] but the API key is optional (a local
/// server) and `observe` controls whether the `on_payload` / `on_response`
/// hooks run for this request.
pub(crate) async fn post_classifier_json(
    url: &str,
    model: &ClassifierModel,
    body: Value,
    options: &ClassifierOptions,
    no_retry_statuses: &[u16],
    observe: bool,
) -> Result<Value, StreamError> {
    let api_key = options.api_key.as_deref().filter(|key| !key.is_empty());
    let payload = match &options.on_payload {
        Some(hook) if observe => hook.apply(body, model).await,
        _ => body,
    };
    let client = options
        .http_client
        .clone()
        .unwrap_or_else(crate::http::client);
    let headers = request_headers(model, api_key, options);
    let policy = ProviderRetryPolicy::with_max_retry_delay_ms(
        options.max_retries.unwrap_or(DEFAULT_MAX_RETRIES),
        options
            .max_retry_delay_ms
            .unwrap_or(DEFAULT_MAX_PROVIDER_RETRY_DELAY_MS),
    );

    let (status, response_headers, json) =
        retry_provider_request(&policy, options.signal.as_ref(), || {
            attempt(&client, url, &headers, &payload, options, no_retry_statuses)
        })
        .await?;

    if let Some(hook) = options.on_response.as_ref().filter(|_| observe) {
        hook.call(
            ClassifierResponseInfo {
                status,
                headers: response_headers,
            },
            model,
        )
        .await;
    }
    Ok(json)
}

type Attempt = (u16, BTreeMap<String, String>, Value);

/// One request attempt: send, read the body, parse it. The timeout covers all
/// of it and the abort signal cancels it.
async fn attempt(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    payload: &Value,
    options: &ClassifierOptions,
    no_retry_statuses: &[u16],
) -> Result<Attempt, StreamError> {
    let mut request = client.post(url).json(payload);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let exchange = async {
        let response = request.send().await?;
        let status = response.status();
        let hint = retry_hint_from_headers(response.headers());
        let response_headers: BTreeMap<String, String> = response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|value| (name.as_str().to_string(), value.to_string()))
            })
            .collect();
        let text = response.text().await?;
        if !status.is_success() {
            let hint = if no_retry_statuses.contains(&status.as_u16()) {
                ProviderRetryHint {
                    should_retry: Some(false),
                    ..hint
                }
            } else {
                hint
            };
            return Err(StreamError::provider_with_hint(
                status.as_u16(),
                truncate_provider_error_body(&text),
                hint,
            ));
        }
        let json = serde_json::from_str::<Value>(&text)
            .map_err(|error| StreamError::Malformed(format!("invalid JSON response: {error}")))?;
        Ok((status.as_u16(), response_headers, json))
    };
    let timed = async {
        match options.timeout_ms.filter(|ms| *ms > 0) {
            Some(ms) => tokio::time::timeout(Duration::from_millis(ms), exchange)
                .await
                .unwrap_or(Err(StreamError::Timeout(ms))),
            None => exchange.await,
        }
    };
    match &options.signal {
        Some(signal) => tokio::select! {
            result = timed => result,
            () = signal.cancelled() => Err(StreamError::Aborted),
        },
        None => timed.await,
    }
}

/// The user-facing text for a failed request: upstream
/// `formatProviderError(normalizeProviderError(error), "<label> error")`.
pub(crate) fn error_message(label: &str, error: &StreamError) -> String {
    match error {
        StreamError::Provider { status, body, .. } => {
            let message = format!("{label} returned {status}");
            let normalized = normalize_provider_error(Some(*status), &message, body);
            format_provider_error(&normalized, Some(&format!("{label} error")))
        }
        StreamError::Malformed(message) => message.clone(),
        other => other.to_string(),
    }
}

fn token_count(value: Option<&Value>) -> u32 {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite() && *number > 0.0)
        .map_or(0, |number| number.min(f64::from(u32::MAX)) as u32)
}

/// Upstream `calculateCost` for classifier prices: the highest tier whose
/// threshold the request input exceeds prices the whole request.
pub fn calculate_classifier_cost(cost: &ClassifierCost, usage: &mut Usage) {
    let input_tokens =
        u64::from(usage.input) + u64::from(usage.cache_read) + u64::from(usage.cache_write);
    let mut rates = cost.rates;
    let mut matched: Option<u64> = None;
    for tier in &cost.tiers {
        if input_tokens > tier.input_tokens_above
            && matched.is_none_or(|threshold| tier.input_tokens_above > threshold)
        {
            rates = tier.rates;
            matched = Some(tier.input_tokens_above);
        }
    }
    let long_write = f64::from(usage.cache_write_1h.unwrap_or(0));
    let short_write = f64::from(usage.cache_write) - long_write;
    usage.cost.input = rates.input / 1e6 * f64::from(usage.input);
    usage.cost.output = rates.output / 1e6 * f64::from(usage.output);
    usage.cost.cache_read = rates.cache_read / 1e6 * f64::from(usage.cache_read);
    usage.cost.cache_write =
        (rates.cache_write * short_write + rates.input * 2.0 * long_write) / 1e6;
    usage.cost.total =
        usage.cost.input + usage.cost.output + usage.cost.cache_read + usage.cost.cache_write;
}

/// Usage from a `{ input_tokens, output_tokens }` object, priced from the
/// model catalog like chat usage. A missing or malformed usage object leaves
/// the result without usage instead of failing it.
pub(crate) fn parse_classifier_usage(
    value: Option<&Value>,
    model: &ClassifierModel,
) -> Option<Usage> {
    let object = value?.as_object()?;
    if !object.contains_key("input_tokens") && !object.contains_key("output_tokens") {
        return None;
    }
    let input = token_count(object.get("input_tokens"));
    let output = token_count(object.get("output_tokens"));
    let mut usage = Usage {
        input,
        output,
        total: input.saturating_add(output),
        ..Usage::default()
    };
    calculate_classifier_cost(&model.cost, &mut usage);
    Some(usage)
}
