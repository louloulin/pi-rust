//! Thinking level → per-provider reasoning parameters.
//!
//! One place for upstream's reasoning rules so every adapter maps a
//! [`ThinkingLevel`] the same way:
//!
//! * the shared budget arithmetic of `api/simple-options.ts`
//!   (`thinkingBudgetForLevel`, `adjustMaxTokensForThinking`, ...);
//! * the per-API translations of each `streamSimple` / `buildParams`
//!   (`anthropic-messages.ts`, `openai-completions.ts`, `openai-responses.ts`,
//!   `google-generative-ai.ts` + `google-shared.ts`,
//!   `bedrock-converse-stream.ts`, `mistral-conversations.ts`).
//!
//! Adapters own their wire structs; the functions here return the JSON
//! fragments (or small structs) the adapter splices in.

use pi_protocol::{Context, Model, ThinkingLevel};
use serde_json::{json, Map, Value};

use crate::model_meta::ModelMeta;
use crate::types::{SimpleStreamOptions, ThinkingBudgets};

/// Process-wide `thinkingBudgets` default, recorded once at startup from
/// settings. Per-request `SimpleStreamOptions::thinking_budgets` wins.
static SETTINGS_THINKING_BUDGETS: std::sync::RwLock<Option<ThinkingBudgets>> =
    std::sync::RwLock::new(None);

/// Record the settings-level `thinkingBudgets` default.
pub fn set_default_thinking_budgets(budgets: Option<ThinkingBudgets>) {
    if let Ok(mut slot) = SETTINGS_THINKING_BUDGETS.write() {
        *slot = budgets;
    }
}

fn effective_thinking_budgets(options: &SimpleStreamOptions) -> Option<ThinkingBudgets> {
    options
        .thinking_budgets
        .or_else(|| SETTINGS_THINKING_BUDGETS.read().ok().and_then(|slot| *slot))
}

/// Tokens always left for the answer when a thinking budget shares the
/// response ceiling (upstream `MIN_ANSWER_TOKENS`).
pub const MIN_ANSWER_TOKENS: u32 = 1024;

/// Safety margin kept free of the context window (upstream
/// `CONTEXT_SAFETY_TOKENS`).
const CONTEXT_SAFETY_TOKENS: u32 = 4096;

/// Upstream `DEFAULT_THINKING_BUDGETS`.
pub const DEFAULT_THINKING_BUDGETS: ThinkingBudgets = ThinkingBudgets {
    minimal: Some(1024),
    low: Some(2048),
    medium: Some(8192),
    high: Some(16384),
};

/// The reasoning level the caller asked for, `None` when it is unset or
/// `off` (upstream passes `reasoning: undefined` for `off`).
pub fn requested_level(options: &SimpleStreamOptions) -> Option<ThinkingLevel> {
    options.reasoning.filter(|level| level.is_reasoning())
}

/// Upstream `clampThinkingLevel(model, options.reasoning)` with `off`
/// folded to `None` — the effort the completions / responses / Google /
/// Mistral adapters send.
pub fn clamped_level(meta: &ModelMeta, options: &SimpleStreamOptions) -> Option<ThinkingLevel> {
    let level = requested_level(options)?;
    Some(meta.clamp_thinking_level(level)).filter(|level| level.is_reasoning())
}

/// Upstream `clampReasoning`: `xhigh` / `max` budget like `high`.
pub fn clamp_reasoning(level: ThinkingLevel) -> ThinkingLevel {
    match level {
        ThinkingLevel::Xhigh | ThinkingLevel::Max => ThinkingLevel::High,
        other => other,
    }
}

/// Upstream `thinkingBudgetForLevel`.
pub fn thinking_budget_for_level(level: ThinkingLevel, custom: Option<&ThinkingBudgets>) -> u32 {
    let pick = |budgets: &ThinkingBudgets| match clamp_reasoning(level) {
        ThinkingLevel::Minimal => budgets.minimal,
        ThinkingLevel::Low => budgets.low,
        ThinkingLevel::Medium => budgets.medium,
        _ => budgets.high,
    };
    custom
        .and_then(pick)
        .or_else(|| pick(&DEFAULT_THINKING_BUDGETS))
        .unwrap_or(0)
}

/// Upstream `clampThinkingBudgetToAnswerRoom`.
pub fn clamp_thinking_budget_to_answer_room(budget: u32, ceiling: u32) -> u32 {
    budget.min(ceiling.saturating_sub(MIN_ANSWER_TOKENS))
}

/// Upstream `adjustMaxTokensForThinking`: returns `(max_tokens, budget)`.
pub fn adjust_max_tokens_for_thinking(
    base_max_tokens: Option<u32>,
    model_max_tokens: u32,
    level: ThinkingLevel,
    custom: Option<&ThinkingBudgets>,
) -> (u32, u32) {
    let mut budget = thinking_budget_for_level(level, custom);
    let max_tokens = match base_max_tokens {
        None => model_max_tokens,
        Some(base) => base.saturating_add(budget).min(model_max_tokens),
    };
    if max_tokens <= budget {
        budget = clamp_thinking_budget_to_answer_room(budget, max_tokens);
    }
    (max_tokens, budget)
}

/// Upstream `clampMaxTokensToContext`.
pub fn clamp_max_tokens_to_context(model: &Model, ctx: &Context, max_tokens: u32) -> u32 {
    if model.context_window == 0 {
        return max_tokens.max(1);
    }
    let used = crate::utils::estimate::estimate_context_usage(ctx, None).tokens;
    let available = model
        .context_window
        .saturating_sub(used)
        .saturating_sub(CONTEXT_SAFETY_TOKENS);
    max_tokens.min(available.max(1))
}

/// The base `maxTokens` upstream's `buildBaseOptions` computes: the caller's
/// cap or the model's, clamped to the room left in the context window.
pub fn base_max_tokens(model: &Model, ctx: &Context, options: &SimpleStreamOptions) -> Option<u32> {
    let cap = options
        .max_tokens
        .or_else(|| (model.max_output_tokens > 0).then_some(model.max_output_tokens))?;
    Some(clamp_max_tokens_to_context(model, ctx, cap))
}

// ---------------------------------------------------------------------------
// Anthropic Messages
// ---------------------------------------------------------------------------

/// Reasoning-dependent fields of an Anthropic Messages request.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnthropicReasoning {
    /// `thinking` request field.
    pub thinking: Option<Value>,
    /// `output_config` request field (adaptive effort).
    pub output_config: Option<Value>,
    /// `max_tokens` to send.
    pub max_tokens: u32,
    /// Whether temperature may be sent.
    pub allow_temperature: bool,
    /// Beta features the request needs (`anthropic-beta`).
    pub betas: Vec<&'static str>,
}

/// Upstream `mapThinkingLevelToEffort` (Anthropic adaptive thinking).
fn anthropic_effort(meta: &ModelMeta, level: ThinkingLevel) -> String {
    if let Some(mapped) = meta.thinking_level_map.mapped(level) {
        return mapped.to_string();
    }
    match level {
        ThinkingLevel::Minimal | ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        _ => "high",
    }
    .to_string()
}

/// Upstream `streamSimple` + the reasoning half of `buildParams` for
/// `anthropic-messages`.
///
/// Gap: the mid-conversation effort protocol (`compat.supportsMidConvoEffort`,
/// effort marker system messages + `block_binding`) is not ported; such
/// models get the plain adaptive request (`thinking.type: "adaptive"` +
/// `output_config.effort`), which the API accepts.
pub fn anthropic_reasoning(
    model: &Model,
    ctx: &Context,
    meta: &ModelMeta,
    options: &SimpleStreamOptions,
    default_max_tokens: u32,
) -> AnthropicReasoning {
    let level = requested_level(options);
    let reasoning = meta.supports_reasoning(level);
    let model_max = if model.max_output_tokens > 0 {
        model.max_output_tokens
    } else {
        default_max_tokens
    };
    let base_max = base_max_tokens(model, ctx, options).unwrap_or(model_max);
    let force_adaptive = meta.compat_bool("forceAdaptiveThinking") == Some(true)
        || meta.compat_bool("supportsMidConvoEffort") == Some(true);
    let supports_temperature = meta.compat_bool("supportsTemperature").unwrap_or(true);
    let mut out = AnthropicReasoning {
        max_tokens: base_max,
        allow_temperature: supports_temperature
            && meta.compat_bool("supportsMidConvoEffort") != Some(true),
        ..AnthropicReasoning::default()
    };
    match level {
        None => {
            // `thinkingDisabled`: an explicit off for reasoning models whose
            // map does not forbid it.
            if reasoning && !meta.thinking_level_map.is_null(ThinkingLevel::Off) {
                out.thinking = Some(json!({"type": "disabled"}));
            }
        }
        Some(_) if !reasoning => {}
        Some(level) => {
            out.allow_temperature = false;
            if force_adaptive {
                out.thinking = Some(json!({"type": "adaptive", "display": "summarized"}));
                out.output_config = Some(json!({"effort": anthropic_effort(meta, level)}));
            } else {
                let (adjusted_max, budget) = adjust_max_tokens_for_thinking(
                    Some(base_max),
                    model_max,
                    level,
                    effective_thinking_budgets(options).as_ref(),
                );
                let max_tokens = clamp_max_tokens_to_context(model, ctx, adjusted_max);
                let budget = budget.min(max_tokens.saturating_sub(MIN_ANSWER_TOKENS));
                out.max_tokens = max_tokens;
                out.thinking = Some(json!({
                    "type": "enabled",
                    "budget_tokens": if budget == 0 { 1024 } else { budget },
                    "display": "summarized",
                }));
                out.betas.push("interleaved-thinking-2025-05-14");
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// OpenAI Chat Completions
// ---------------------------------------------------------------------------

/// Upstream `OpenAICompletionsCompat.thinkingFormat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingFormat {
    /// `reasoning_effort`.
    OpenAi,
    /// `reasoning: { effort }`.
    OpenRouter,
    /// `thinking: { type }` + `reasoning_effort`.
    DeepSeek,
    /// `reasoning: { enabled }` + `reasoning_effort`.
    Together,
    /// `chat_template_args` + `reasoning_effort`.
    Baseten,
    /// `thinking: { type, clear_thinking }` + `reasoning_effort`.
    Zai,
    /// Top-level `enable_thinking`.
    Qwen,
    /// `chat_template_kwargs` from compat.
    ChatTemplate,
    /// `chat_template_kwargs: { enable_thinking, preserve_thinking }`.
    QwenChatTemplate,
    /// Top-level string `thinking`.
    StringThinking,
    /// `reasoning: { effort }` only when mapped.
    AntLing,
}

impl ThinkingFormat {
    /// Parse upstream's spelling.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "openai" => Self::OpenAi,
            "openrouter" => Self::OpenRouter,
            "deepseek" => Self::DeepSeek,
            "together" => Self::Together,
            "baseten" => Self::Baseten,
            "zai" => Self::Zai,
            "qwen" => Self::Qwen,
            "chat-template" => Self::ChatTemplate,
            "qwen-chat-template" => Self::QwenChatTemplate,
            "string-thinking" => Self::StringThinking,
            "ant-ling" => Self::AntLing,
            _ => return None,
        })
    }
}

/// The compat inputs the completions reasoning rules read.
#[derive(Debug, Clone)]
pub struct CompletionsReasoningCompat<'a> {
    /// Resolved `thinkingFormat`.
    pub thinking_format: ThinkingFormat,
    /// Resolved `supportsReasoningEffort`.
    pub supports_reasoning_effort: bool,
    /// Resolved `thinkingTokenBudgetField` (or the vLLM alias).
    pub thinking_token_budget_field: Option<&'a str>,
    /// `compat.chatTemplateKwargs`.
    pub chat_template_kwargs: Option<&'a Map<String, Value>>,
    /// `compat.chatTemplateArgs`.
    pub chat_template_args: Option<&'a Map<String, Value>>,
}

/// Apply upstream's completions reasoning rules (`buildParams`,
/// `openai-completions.ts`) to the request object `params`.
///
/// `effort` is the clamped level ([`clamped_level`]); `ceiling` is the
/// `max_tokens` / `max_completion_tokens` sent (or the model cap).
pub fn apply_completions_reasoning(
    params: &mut Map<String, Value>,
    meta: &ModelMeta,
    compat: &CompletionsReasoningCompat<'_>,
    effort: Option<ThinkingLevel>,
    ceiling: u32,
    budgets: Option<&ThinkingBudgets>,
) {
    let reasoning = meta.supports_reasoning(effort);
    let map = &meta.thinking_level_map;
    // `map[level] ?? level`: a string mapping, else the level itself (a
    // `null` mapping also falls back, matching JS `??`).
    let mapped_or_level =
        |level: ThinkingLevel| map.mapped(level).unwrap_or(level.as_str()).to_string();
    let budget = effort
        .filter(|_| reasoning)
        .map(|level| {
            clamp_thinking_budget_to_answer_room(thinking_budget_for_level(level, budgets), ceiling)
        })
        .filter(|budget| *budget > 0);

    if reasoning {
        match compat.thinking_format {
            ThinkingFormat::Zai => {
                params.insert(
                    "thinking".into(),
                    if effort.is_some() {
                        json!({"type": "enabled", "clear_thinking": false})
                    } else {
                        json!({"type": "disabled"})
                    },
                );
                if let Some(level) = effort.filter(|_| compat.supports_reasoning_effort) {
                    // `mapped === undefined ? level : mapped`, string only.
                    let effort = match map.entry(level) {
                        None => Some(level.as_str()),
                        Some(value) => value,
                    };
                    if let Some(effort) = effort {
                        params.insert("reasoning_effort".into(), json!(effort));
                    }
                }
            }
            ThinkingFormat::Qwen => {
                params.insert("enable_thinking".into(), json!(effort.is_some()));
                if let Some(level) = effort.filter(|_| compat.supports_reasoning_effort) {
                    params.insert("reasoning_effort".into(), json!(mapped_or_level(level)));
                }
            }
            ThinkingFormat::QwenChatTemplate => {
                params.insert(
                    "chat_template_kwargs".into(),
                    json!({"enable_thinking": effort.is_some(), "preserve_thinking": true}),
                );
            }
            ThinkingFormat::ChatTemplate => {
                if let Some(values) =
                    chat_template_values(meta, effort, compat.chat_template_kwargs, budget)
                {
                    params.insert("chat_template_kwargs".into(), Value::Object(values));
                }
            }
            ThinkingFormat::Baseten => {
                if let Some(values) =
                    chat_template_values(meta, effort, compat.chat_template_args, budget)
                {
                    params.insert("chat_template_args".into(), Value::Object(values));
                }
                if compat.supports_reasoning_effort {
                    let entry = match effort {
                        Some(level) => map.entry(level),
                        None => map.entry(ThinkingLevel::Off),
                    };
                    let value = match entry {
                        None => effort.map(ThinkingLevel::as_str),
                        Some(value) => value,
                    };
                    if let Some(value) = value {
                        params.insert("reasoning_effort".into(), json!(value));
                    }
                }
            }
            ThinkingFormat::DeepSeek => {
                if effort.is_some() {
                    params.insert("thinking".into(), json!({"type": "enabled"}));
                } else if !map.is_null(ThinkingLevel::Off) {
                    params.insert("thinking".into(), json!({"type": "disabled"}));
                }
                if let Some(level) = effort.filter(|_| compat.supports_reasoning_effort) {
                    params.insert("reasoning_effort".into(), json!(mapped_or_level(level)));
                }
            }
            ThinkingFormat::OpenRouter => {
                if let Some(level) = effort {
                    params.insert(
                        "reasoning".into(),
                        json!({"effort": mapped_or_level(level)}),
                    );
                } else if !map.is_null(ThinkingLevel::Off) {
                    let off = map.mapped(ThinkingLevel::Off).unwrap_or("none");
                    params.insert("reasoning".into(), json!({"effort": off}));
                }
            }
            ThinkingFormat::AntLing => {
                if let Some(mapped) = effort.and_then(|level| map.mapped(level)) {
                    params.insert("reasoning".into(), json!({"effort": mapped}));
                }
            }
            ThinkingFormat::Together => {
                params.insert("reasoning".into(), json!({"enabled": effort.is_some()}));
                if let Some(level) = effort.filter(|_| compat.supports_reasoning_effort) {
                    params.insert("reasoning_effort".into(), json!(mapped_or_level(level)));
                }
            }
            ThinkingFormat::StringThinking => {
                if let Some(level) = effort {
                    params.insert("thinking".into(), json!(mapped_or_level(level)));
                } else if !map.is_null(ThinkingLevel::Off) {
                    let off = map.mapped(ThinkingLevel::Off).unwrap_or("none");
                    params.insert("thinking".into(), json!(off));
                }
            }
            ThinkingFormat::OpenAi => {
                if compat.supports_reasoning_effort {
                    match effort {
                        Some(level) => {
                            params.insert("reasoning_effort".into(), json!(mapped_or_level(level)));
                        }
                        None => {
                            if let Some(off) = map.mapped(ThinkingLevel::Off) {
                                params.insert("reasoning_effort".into(), json!(off));
                            }
                        }
                    }
                }
            }
        }
    }

    if let (Some(field), Some(budget)) = (compat.thinking_token_budget_field, budget) {
        params.insert(field.to_string(), json!(budget));
    }
}

/// Upstream `buildChatTemplateValues` / `resolveChatTemplateKwargValue`.
fn chat_template_values(
    meta: &ModelMeta,
    effort: Option<ThinkingLevel>,
    values: Option<&Map<String, Value>>,
    budget: Option<u32>,
) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for (key, value) in values? {
        let Some(object) = value.as_object() else {
            out.insert(key.clone(), value.clone());
            continue;
        };
        let omit_when_off = object.get("omitWhenOff").and_then(Value::as_bool) == Some(true);
        if effort.is_none() && omit_when_off {
            continue;
        }
        let resolved = match object.get("$var").and_then(Value::as_str) {
            Some("thinking.enabled") => Some(json!(effort.is_some())),
            Some("thinking.budget") => budget.map(|budget| json!(budget)),
            _ => {
                let entry = match effort {
                    Some(level) => meta.thinking_level_map.entry(level),
                    None => meta.thinking_level_map.entry(ThinkingLevel::Off),
                };
                match entry {
                    None => effort.map(|level| json!(level.as_str())),
                    Some(Some(mapped)) => Some(json!(mapped)),
                    Some(None) => None,
                }
            }
        };
        if let Some(resolved) = resolved {
            out.insert(key.clone(), resolved);
        }
    }
    (!out.is_empty()).then_some(out)
}

// ---------------------------------------------------------------------------
// OpenAI Responses
// ---------------------------------------------------------------------------

/// Reasoning-dependent fields of a Responses request.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResponsesReasoning {
    /// `reasoning` request field.
    pub reasoning: Option<Value>,
    /// `include` request field.
    pub include: Option<Vec<&'static str>>,
}

/// Upstream `buildParams` reasoning block (`openai-responses.ts`).
pub fn responses_reasoning(
    meta: &ModelMeta,
    provider: &str,
    effort: Option<ThinkingLevel>,
) -> ResponsesReasoning {
    let mut out = ResponsesReasoning::default();
    if !meta.supports_reasoning(effort) {
        return out;
    }
    let map = &meta.thinking_level_map;
    if let Some(level) = effort {
        let effort = map.mapped(level).unwrap_or(level.as_str());
        out.reasoning = Some(json!({"effort": effort, "summary": "auto"}));
        out.include = Some(vec!["reasoning.encrypted_content"]);
    } else if provider != "github-copilot" && !map.is_null(ThinkingLevel::Off) {
        let off = map.mapped(ThinkingLevel::Off).unwrap_or("none");
        out.reasoning = Some(json!({"effort": off}));
    }
    if provider == "xai" {
        out.include = Some(vec!["reasoning.encrypted_content"]);
    }
    out
}

// ---------------------------------------------------------------------------
// Google Generative AI
// ---------------------------------------------------------------------------

/// Upstream `usesGoogleThinkingLevel`: Gemini 3+ / Gemma 4 take the discrete
/// `thinkingLevel` control instead of a token budget.
pub fn uses_google_thinking_level(model_id: &str) -> bool {
    let id = model_id.to_ascii_lowercase();
    let after = |prefix: &str| -> Option<&str> { id.find(prefix).map(|i| &id[i + prefix.len()..]) };
    // gemini-3(.N)-(pro|flash)
    let gemini3 = id.match_indices("gemini-3").any(|(i, _)| {
        let rest = &id[i + "gemini-3".len()..];
        let rest = match rest.strip_prefix('.') {
            Some(minor) => minor.trim_start_matches(|c: char| c.is_ascii_digit()),
            None => rest,
        };
        rest.starts_with("-pro") || rest.starts_with("-flash")
    });
    // gemini-[4-9]... or gemini-[1-9][0-9]...
    let gemini4 = id.match_indices("gemini-").any(|(i, _)| {
        let rest = &id[i + "gemini-".len()..];
        let mut chars = rest.chars();
        match (chars.next(), chars.next()) {
            (Some(first @ '4'..='9'), _) => first.is_ascii_digit(),
            (Some('1'..='9'), Some(second)) => second.is_ascii_digit(),
            _ => false,
        }
    });
    let gemma4 = after("gemma-4").is_some() || after("gemma4").is_some();
    gemini3 || gemini4 || id == "gemini-flash-latest" || id == "gemini-flash-lite-latest" || gemma4
}

/// Upstream `resolveGoogleThinkingLevel`: a level (after the model's map)
/// as one of Google's four standard levels.
fn google_level(meta: &ModelMeta, level: ThinkingLevel) -> &'static str {
    let resolved = meta
        .thinking_level_map
        .mapped(level)
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| level.as_str().to_string());
    match resolved.as_str() {
        "minimal" => "MINIMAL",
        "low" => "LOW",
        "medium" => "MEDIUM",
        // Upstream throws for an unmappable level; the clamp above only
        // produces off..high for Google rows, so `high` is the safe answer.
        _ => "HIGH",
    }
}

/// Upstream `getGoogleBudget`.
fn google_budget(model_id: &str, level: &str, custom: Option<&ThinkingBudgets>) -> i64 {
    let custom_value = custom.and_then(|budgets| match level {
        "MINIMAL" => budgets.minimal,
        "LOW" => budgets.low,
        "MEDIUM" => budgets.medium,
        _ => budgets.high,
    });
    if let Some(value) = custom_value {
        return i64::from(value);
    }
    let table: [i64; 4] = if model_id.contains("2.5-pro") {
        [128, 2048, 8192, 32768]
    } else if model_id.contains("2.5-flash-lite") {
        [512, 2048, 8192, 24576]
    } else if model_id.contains("2.5-flash") {
        [128, 2048, 8192, 24576]
    } else {
        return -1;
    };
    match level {
        "MINIMAL" => table[0],
        "LOW" => table[1],
        "MEDIUM" => table[2],
        _ => table[3],
    }
}

/// Upstream `getDisabledGoogleThinkingConfig`.
fn google_disabled_config(meta: &ModelMeta, model_id: &str) -> Value {
    if !uses_google_thinking_level(model_id) {
        return json!({"thinkingBudget": 0});
    }
    let fallback = meta.clamp_thinking_level(ThinkingLevel::Off);
    if fallback == ThinkingLevel::Off {
        return json!({"thinkingBudget": 0});
    }
    json!({"thinkingLevel": google_level(meta, fallback)})
}

/// Upstream Google `thinkingConfig` (`streamSimple` + `buildParams`).
pub fn google_thinking_config(
    meta: &ModelMeta,
    model_id: &str,
    options: &SimpleStreamOptions,
) -> Option<Value> {
    let effort = clamped_level(meta, options);
    if !meta.supports_reasoning(effort) {
        return None;
    }
    let Some(level) = effort else {
        return Some(google_disabled_config(meta, model_id));
    };
    let google = google_level(meta, level);
    if uses_google_thinking_level(model_id) {
        Some(json!({"includeThoughts": true, "thinkingLevel": google}))
    } else {
        Some(json!({
            "includeThoughts": true,
            "thinkingBudget": google_budget(model_id, google, effective_thinking_budgets(options).as_ref()),
        }))
    }
}

// ---------------------------------------------------------------------------
// Bedrock Converse
// ---------------------------------------------------------------------------

/// Lower-cased match candidates (upstream `getModelMatchCandidates`).
fn bedrock_candidates(model_id: &str) -> [String; 2] {
    let lower = model_id.to_ascii_lowercase();
    let dashed = lower
        .split(|c: char| c.is_whitespace() || c == '_' || c == '.' || c == ':')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    [lower, dashed]
}

fn bedrock_any(model_id: &str, needles: &[&str]) -> bool {
    bedrock_candidates(model_id)
        .iter()
        .any(|candidate| needles.iter().any(|needle| candidate.contains(needle)))
}

/// Upstream `isAnthropicClaudeModel` (id only; the Rust model has no name).
pub fn bedrock_is_claude(model_id: &str) -> bool {
    let id = model_id.to_ascii_lowercase();
    id.contains("anthropic.claude") || id.contains("anthropic/claude")
}

fn bedrock_supports_adaptive(model_id: &str) -> bool {
    bedrock_any(
        model_id,
        &[
            "opus-4-6",
            "opus-4-7",
            "opus-4-8",
            "opus-5",
            "sonnet-4-6",
            "sonnet-5",
            "haiku-5",
            "fable-5",
        ],
    )
}

fn bedrock_native_xhigh(model_id: &str) -> bool {
    bedrock_any(
        model_id,
        &[
            "opus-4-7", "opus-4-8", "opus-5", "sonnet-5", "haiku-5", "fable-5",
        ],
    )
}

/// Upstream `supportsPromptCaching` (Bedrock): Claude 3.5 Haiku, 3.7
/// Sonnet, 4.x and 5; `AWS_BEDROCK_FORCE_CACHE=1` for opaque profile ARNs.
pub fn bedrock_supports_prompt_caching(model_id: &str) -> bool {
    if !bedrock_any(model_id, &["claude"]) {
        return std::env::var("AWS_BEDROCK_FORCE_CACHE").as_deref() == Ok("1");
    }
    bedrock_any(
        model_id,
        &[
            "fable-5",
            "opus-5",
            "sonnet-5",
            "haiku-5",
            "-4-",
            "claude-3-7-sonnet",
            "claude-3-5-haiku",
        ],
    )
}

/// Reasoning-dependent fields of a Bedrock Converse request.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BedrockReasoning {
    /// `additionalModelRequestFields`.
    pub additional_fields: Option<Value>,
    /// Adjusted `inferenceConfig.maxTokens`, when the budget path changed it.
    pub max_tokens: Option<u32>,
}

/// Upstream Bedrock `streamSimple` + `buildAdditionalModelRequestFields`.
/// GovCloud detection (which drops `display` / `block_binding`) is not
/// ported; `block_binding` is omitted for every target.
pub fn bedrock_reasoning(
    model: &Model,
    ctx: &Context,
    meta: &ModelMeta,
    options: &SimpleStreamOptions,
) -> BedrockReasoning {
    let mut out = BedrockReasoning::default();
    let Some(level) = requested_level(options) else {
        return out;
    };
    if !meta.supports_reasoning(Some(level)) {
        return out;
    }
    let id = model.id.as_str();
    if bedrock_is_claude(id) {
        if bedrock_supports_adaptive(id) {
            let effort = if level == ThinkingLevel::Xhigh && bedrock_native_xhigh(id) {
                "xhigh".to_string()
            } else {
                anthropic_effort(meta, level)
            };
            out.additional_fields = Some(json!({
                "thinking": {"type": "adaptive", "display": "summarized"},
                "output_config": {"effort": effort},
            }));
        } else {
            let base = base_max_tokens(model, ctx, options);
            let model_max = model.max_output_tokens.max(1);
            let (adjusted_max, budget) = adjust_max_tokens_for_thinking(
                base,
                model_max,
                level,
                effective_thinking_budgets(options).as_ref(),
            );
            let max_tokens = clamp_max_tokens_to_context(model, ctx, adjusted_max);
            let budget = budget.min(max_tokens.saturating_sub(MIN_ANSWER_TOKENS));
            out.max_tokens = Some(max_tokens);
            out.additional_fields = Some(json!({
                "thinking": {"type": "enabled", "budget_tokens": budget, "display": "summarized"},
                "anthropic_beta": ["interleaved-thinking-2025-05-14"],
            }));
        }
        return out;
    }
    if bedrock_any(id, &["gpt-oss"]) {
        let effort = match level {
            ThinkingLevel::Medium => "medium",
            ThinkingLevel::High | ThinkingLevel::Xhigh | ThinkingLevel::Max => "high",
            _ => "low",
        };
        out.additional_fields = Some(json!({"reasoning_effort": effort}));
    } else if bedrock_any(id, &["gpt-"]) {
        let effort = meta
            .thinking_level_map
            .mapped(level)
            .map(str::to_string)
            .unwrap_or_else(|| {
                match level {
                    ThinkingLevel::Minimal | ThinkingLevel::Low | ThinkingLevel::Off => "low",
                    ThinkingLevel::Medium => "medium",
                    ThinkingLevel::High => "high",
                    ThinkingLevel::Xhigh => "xhigh",
                    ThinkingLevel::Max => "max",
                }
                .to_string()
            });
        out.additional_fields = Some(json!({"reasoning": {"effort": effort}}));
    }
    out
}

// ---------------------------------------------------------------------------
// Mistral
// ---------------------------------------------------------------------------

/// Reasoning-dependent fields of a Mistral chat request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MistralReasoning {
    /// `prompt_mode`.
    pub prompt_mode: Option<&'static str>,
    /// `reasoning_effort`.
    pub reasoning_effort: Option<String>,
}

/// Upstream Mistral `streamSimple`: models with a thinking-level map take
/// `reasoning_effort`, other reasoning models `prompt_mode: "reasoning"`.
pub fn mistral_reasoning(meta: &ModelMeta, options: &SimpleStreamOptions) -> MistralReasoning {
    let effort = clamped_level(meta, options);
    let reasoning = meta.supports_reasoning(effort);
    let map = &meta.thinking_level_map;
    let has_map = reasoning && !map.is_empty();
    let reasoning_effort = if has_map {
        match effort {
            Some(level) => Some(map.mapped(level).unwrap_or("high").to_string()),
            None => map.mapped(ThinkingLevel::Off).map(str::to_string),
        }
    } else {
        None
    };
    MistralReasoning {
        prompt_mode: (reasoning && !has_map && effort.is_some()).then_some("reasoning"),
        reasoning_effort,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgets_follow_upstream_defaults() {
        assert_eq!(thinking_budget_for_level(ThinkingLevel::Max, None), 16384);
        assert_eq!(
            adjust_max_tokens_for_thinking(None, 4000, ThinkingLevel::High, None),
            (4000, 2976)
        );
    }

    #[test]
    fn google_thinking_level_detection() {
        assert!(uses_google_thinking_level("gemini-3-pro-preview"));
        assert!(uses_google_thinking_level("gemini-3.1-flash"));
        assert!(uses_google_thinking_level("gemini-4-argon"));
        assert!(!uses_google_thinking_level("gemini-2.5-pro"));
        assert!(uses_google_thinking_level("gemma-4-27b"));
    }
}
