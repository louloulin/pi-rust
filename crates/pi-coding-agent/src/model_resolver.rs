//! `--provider` / `--model` resolution — port of upstream `resolveCliModel`
//! and `resolveModelReference` (`core/model-resolver.ts`).
//!
//! Supports `provider/id`, a bare id, a `:<thinking>` suffix (only when the
//! full text matches nothing, since ids such as `qwen/qwen3-coder:exacto`
//! contain colons) and fuzzy substring matching over id and label. A pattern
//! that matches nothing but names a known provider becomes a custom model id
//! cloned from that provider's default model.

use pi_agent_core::ThinkingLevel;
use pi_ai::models::Models;
use pi_protocol::Model;

use crate::model_select::DEFAULT_MODEL_PER_PROVIDER;

/// A resolved `--model`.
#[derive(Debug, Clone)]
pub struct CliModel {
    /// The model to run.
    pub model: Model,
    /// Thinking level parsed from a `:<level>` suffix.
    pub thinking: Option<ThinkingLevel>,
    /// Non-fatal note for stderr (custom model id fallback).
    pub warning: Option<String>,
}

enum Reference {
    Resolved(Model),
    Ambiguous {
        candidates: Vec<Model>,
        usable_count: usize,
    },
    NotFound,
}

fn split_thinking_suffix(text: &str) -> Option<(&str, ThinkingLevel)> {
    let (base, suffix) = text.rsplit_once(':')?;
    crate::thinking::parse_thinking_level(suffix).map(|level| (base, level))
}

fn split_provider_prefix<'a>(text: &'a str, pool: &[Model]) -> Option<(String, &'a str)> {
    let (prefix, rest) = text.split_once('/')?;
    let prefix = prefix.trim().to_lowercase();
    let rest = rest.trim();
    if prefix.is_empty() || rest.is_empty() {
        return None;
    }
    pool.iter()
        .find(|model| model.provider.0.to_lowercase() == prefix)
        .map(|model| (model.provider.0.clone(), rest))
}

fn fuzzy_matches(text: &str, pool: &[Model]) -> Vec<Model> {
    let lower = text.to_lowercase();
    pool.iter()
        .filter(|model| {
            model.id.to_lowercase().contains(&lower)
                || model
                    .label
                    .as_deref()
                    .is_some_and(|label| label.to_lowercase().contains(&lower))
        })
        .cloned()
        .collect()
}

/// Upstream `isAlias`: `-latest` or no trailing `-YYYYMMDD`.
fn is_alias(id: &str) -> bool {
    if id.ends_with("-latest") {
        return true;
    }
    let bytes = id.as_bytes();
    let dated = bytes.len() >= 9
        && bytes[bytes.len() - 9] == b'-'
        && bytes[bytes.len() - 8..].iter().all(u8::is_ascii_digit);
    !dated
}

/// Prefer aliases over dated ids, then the highest id.
fn best_fuzzy_match(matches: &[Model]) -> Option<Model> {
    let aliases: Vec<&Model> = matches.iter().filter(|m| is_alias(&m.id)).collect();
    let pool: Vec<&Model> = if aliases.is_empty() {
        matches.iter().collect()
    } else {
        aliases
    };
    pool.into_iter().max_by(|a, b| a.id.cmp(&b.id)).cloned()
}

fn distinct_providers(models: &[Model]) -> usize {
    let mut providers: Vec<&str> = models.iter().map(|m| m.provider.0.as_str()).collect();
    providers.sort_unstable();
    providers.dedup();
    providers.len()
}

fn select_reference(
    text: &str,
    pool: &[Model],
    fuzzy: bool,
    usable: &dyn Fn(&str) -> bool,
) -> Option<Reference> {
    let lower = text.to_lowercase();
    let raw: Vec<Model> = pool
        .iter()
        .filter(|m| m.id.to_lowercase() == lower)
        .cloned()
        .collect();
    let named = split_provider_prefix(text, pool).and_then(|(provider, rest)| {
        let provider_models: Vec<Model> = pool
            .iter()
            .filter(|m| m.provider.0 == provider)
            .cloned()
            .collect();
        let rest_lower = rest.to_lowercase();
        provider_models
            .iter()
            .find(|m| m.id.to_lowercase() == rest_lower)
            .cloned()
            .or_else(|| raw.iter().find(|m| m.provider.0 == provider).cloned())
            .or_else(|| {
                fuzzy
                    .then(|| best_fuzzy_match(&fuzzy_matches(rest, &provider_models)))
                    .flatten()
            })
    });
    let others: Vec<Model> = raw
        .into_iter()
        .filter(|m| Some(m) != named.as_ref())
        .collect();
    let mut candidates = Vec::new();
    candidates.extend(named.clone());
    candidates.extend(others.iter().cloned());
    if candidates.is_empty() {
        return None;
    }
    if distinct_providers(&candidates) == 1 {
        return Some(Reference::Resolved(candidates.remove(0)));
    }
    if let Some(named) = named.as_ref().filter(|m| usable(&m.provider.0)) {
        return Some(Reference::Resolved(named.clone()));
    }
    let usable_others: Vec<&Model> = others.iter().filter(|m| usable(&m.provider.0)).collect();
    if usable_others.len() == 1 {
        return Some(Reference::Resolved(usable_others[0].clone()));
    }
    if usable_others.is_empty() {
        if let Some(named) = named {
            return Some(Reference::Resolved(named));
        }
    }
    Some(Reference::Ambiguous {
        usable_count: usable_others.len(),
        candidates,
    })
}

fn select_fuzzy(matches: Vec<Model>, usable: &dyn Fn(&str) -> bool) -> Option<Reference> {
    if matches.is_empty() {
        return None;
    }
    let usable_matches: Vec<Model> = if distinct_providers(&matches) > 1 {
        matches
            .iter()
            .filter(|m| usable(&m.provider.0))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let pool = if usable_matches.is_empty() {
        &matches
    } else {
        &usable_matches
    };
    let best = best_fuzzy_match(pool)?;
    let tied: Vec<Model> = pool.iter().filter(|m| m.id == best.id).cloned().collect();
    if distinct_providers(&tied) == 1 {
        return Some(Reference::Resolved(best));
    }
    Some(Reference::Ambiguous {
        usable_count: if usable_matches.is_empty() {
            0
        } else {
            tied.len()
        },
        candidates: tied,
    })
}

/// How a trailing `:<suffix>` is treated (upstream `thinkingSuffix`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SuffixMode {
    /// The suffix stays part of the id.
    None,
    /// A valid thinking level is split off; anything else stays in the id.
    Strict,
    /// Like `Strict`, but an invalid suffix is dropped with a warning.
    Lenient,
}

/// Upstream `resolveText`: exact reference, then fuzzy, then a `:<suffix>`.
fn resolve_reference(
    text: &str,
    pool: &[Model],
    usable: &dyn Fn(&str) -> bool,
    fuzzy: bool,
    mode: SuffixMode,
) -> (Reference, Option<ThinkingLevel>, Option<String>) {
    if let Some(reference) = select_reference(text, pool, fuzzy, usable) {
        return (reference, None, None);
    }
    if fuzzy {
        if let Some(reference) = select_fuzzy(fuzzy_matches(text, pool), usable) {
            return (reference, None, None);
        }
    }
    if mode == SuffixMode::None {
        return (Reference::NotFound, None, None);
    }
    if let Some((base, level)) = split_thinking_suffix(text) {
        let (inner, _, warning) = resolve_reference(base, pool, usable, fuzzy, mode);
        if matches!(inner, Reference::NotFound) {
            return (inner, None, None);
        }
        let level = if warning.is_some() { None } else { Some(level) };
        return (inner, level, warning);
    }
    if mode == SuffixMode::Strict {
        return (Reference::NotFound, None, None);
    }
    let Some((base, suffix)) = text.rsplit_once(':') else {
        return (Reference::NotFound, None, None);
    };
    let (inner, _, _) = resolve_reference(base, pool, usable, fuzzy, mode);
    if matches!(inner, Reference::NotFound) {
        return (inner, None, None);
    }
    (
        inner,
        None,
        Some(format!(
            "Invalid thinking level \"{suffix}\" in pattern \"{text}\". Using default instead."
        )),
    )
}

fn resolve_text(
    text: &str,
    pool: &[Model],
    usable: &dyn Fn(&str) -> bool,
) -> (Reference, Option<ThinkingLevel>) {
    let (reference, thinking, _) = resolve_reference(text, pool, usable, true, SuffixMode::Strict);
    (reference, thinking)
}

/// Clone the provider's default (or first) model under a new id
/// (upstream `buildFallbackModel`).
fn fallback_model(provider_models: &[Model], id: &str) -> Option<Model> {
    let first = provider_models.first()?;
    let default_id = DEFAULT_MODEL_PER_PROVIDER
        .iter()
        .find(|(provider, _)| *provider == first.provider.0)
        .map(|(_, id)| *id);
    let base = default_id
        .and_then(|id| provider_models.iter().find(|m| m.id == id))
        .unwrap_or(first);
    let mut model = base.clone();
    model.id = id.to_string();
    model.label = Some(id.to_string());
    Some(model)
}

/// Resolve `--model` (optionally narrowed by `--provider`).
///
/// `usable(provider)` breaks ties between providers serving the same id
/// (credential configured). `explicit_thinking` is whether `--thinking` was
/// given: then a `:<level>` suffix stays part of a custom model id.
pub fn resolve_cli_model(
    models: &Models,
    provider: Option<&str>,
    pattern: &str,
    explicit_thinking: bool,
    usable: &dyn Fn(&str) -> bool,
) -> Result<CliModel, String> {
    let mut all: Vec<Model> = models.iter().map(|(_, m)| m.clone()).collect();
    // `Models` is a map; sort so equal inputs give equal answers.
    all.sort_by(|a, b| (&a.provider.0, &a.id).cmp(&(&b.provider.0, &b.id)));
    if all.is_empty() {
        return Err(
            "No models available. Check your installation or add models to models.json."
                .to_string(),
        );
    }
    let constraint = match provider.map(str::trim).filter(|p| !p.is_empty()) {
        Some(name) => {
            let lower = name.to_lowercase();
            let found = all
                .iter()
                .find(|m| m.provider.0.to_lowercase() == lower)
                .map(|m| m.provider.0.clone());
            Some(found.ok_or_else(|| {
                format!(
                    "unknown provider `{name}`; use --list-models to see the available providers"
                )
            })?)
        }
        None => None,
    };
    let text = pattern.trim();
    let pool: Vec<Model> = match constraint.as_deref() {
        Some(provider) => all
            .iter()
            .filter(|m| m.provider.0 == provider)
            .cloned()
            .collect(),
        None => all.clone(),
    };

    let (reference, thinking) = resolve_text(text, &pool, usable);
    match reference {
        Reference::Resolved(model) => {
            return Ok(CliModel {
                model,
                thinking,
                warning: None,
            })
        }
        Reference::Ambiguous {
            mut candidates,
            usable_count,
        } => {
            candidates.sort_by(|a, b| (&a.provider.0, &a.id).cmp(&(&b.provider.0, &b.id)));
            let matches = candidates
                .iter()
                .map(|m| format!("{}/{}", m.provider.0, m.id))
                .collect::<Vec<_>>()
                .join(", ");
            let hint = if usable_count == 0 {
                "No matching provider is authenticated."
            } else {
                "More than one matching provider is authenticated."
            };
            return Err(format!(
                "Model \"{pattern}\" is ambiguous across providers: {matches}. {hint} Use --provider or provider/model."
            ));
        }
        Reference::NotFound => {}
    }

    // Not found: a known provider (explicit or as `provider/` prefix) gets a
    // custom model id.
    let split = split_provider_prefix(text, &pool);
    let anchor_provider = match constraint {
        Some(provider) => Some(provider),
        None => split.as_ref().map(|(provider, _)| provider.clone()),
    };
    let Some(anchor_provider) = anchor_provider else {
        return Err(format!(
            "model `{pattern}` not found; use --list-models to see the available models"
        ));
    };
    let provider_models: Vec<Model> = pool
        .iter()
        .filter(|m| m.provider.0 == anchor_provider)
        .cloned()
        .collect();
    let model_text = split.map(|(_, rest)| rest).unwrap_or(text);
    let (model_id, thinking) = match split_thinking_suffix(model_text) {
        Some((base, level)) if !explicit_thinking => (base, Some(level)),
        _ => (model_text, None),
    };
    let model = fallback_model(&provider_models, model_id).ok_or_else(|| {
        format!("model `{pattern}` not found; use --list-models to see the available models")
    })?;
    Ok(CliModel {
        warning: Some(format!(
            "Model \"{model_id}\" not found for provider \"{anchor_provider}\". Using custom model id."
        )),
        model,
        thinking,
    })
}

/// One `--models` / `enabledModels` entry (upstream `ScopedModel`).
#[derive(Debug, Clone, PartialEq)]
pub struct ScopedModel {
    /// The model in scope.
    pub model: Model,
    /// Thinking level from a `:<level>` suffix, when the pattern had one.
    pub thinking: Option<ThinkingLevel>,
}

fn distinct_provider_list(models: &[Model]) -> String {
    let mut providers: Vec<&str> = models.iter().map(|m| m.provider.0.as_str()).collect();
    providers.sort_unstable();
    providers.dedup();
    providers.join(", ")
}

/// Resolve scope patterns (`--models a,b`, `enabledModels`) against the
/// models that have credentials — upstream `resolveModelScopeFromModels`.
///
/// Globs (`*`, `?`, `[`) match `provider/id` or the bare id,
/// case-insensitively, with an optional `:<thinking>` suffix; anything else
/// resolves like `--model` (exact, then fuzzy) with a lenient thinking
/// suffix. Every model in `models` is usable, so a pattern several providers
/// serve adds all of them with a warning. Returns the scope plus the warnings
/// to print.
pub fn resolve_model_scope(
    patterns: &[String],
    models: &[Model],
) -> (Vec<ScopedModel>, Vec<String>) {
    let mut pool: Vec<Model> = models.to_vec();
    pool.sort_by(|a, b| (&a.provider.0, &a.id).cmp(&(&b.provider.0, &b.id)));
    let mut scoped: Vec<ScopedModel> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let add = |scoped: &mut Vec<ScopedModel>, model: Model, thinking: Option<ThinkingLevel>| {
        if !scoped
            .iter()
            .any(|entry| entry.model.provider == model.provider && entry.model.id == model.id)
        {
            scoped.push(ScopedModel { model, thinking });
        }
    };
    let all = |_: &str| true;
    for pattern in patterns {
        if pattern.contains(['*', '?', '[']) {
            let (glob_text, thinking) = match split_thinking_suffix(pattern) {
                Some((base, level)) => (base, Some(level)),
                None => (pattern.as_str(), None),
            };
            let (exact, _, _) = resolve_reference(glob_text, &pool, &all, false, SuffixMode::None);
            let matches: Vec<Model> = match exact {
                Reference::Resolved(model) => vec![model],
                Reference::Ambiguous { candidates, .. } => {
                    warnings.push(format!(
                        "Pattern \"{pattern}\" matches several providers: {}. Use provider/id to choose one.",
                        distinct_provider_list(&candidates)
                    ));
                    candidates
                }
                Reference::NotFound => {
                    match globset::GlobBuilder::new(glob_text)
                        .case_insensitive(true)
                        .literal_separator(true)
                        .build()
                    {
                        Ok(glob) => {
                            let matcher = glob.compile_matcher();
                            pool.iter()
                                .filter(|m| {
                                    matcher.is_match(format!("{}/{}", m.provider.0, m.id))
                                        || matcher.is_match(&m.id)
                                })
                                .cloned()
                                .collect()
                        }
                        Err(_) => Vec::new(),
                    }
                }
            };
            if matches.is_empty() {
                warnings.push(format!("No models match pattern \"{pattern}\""));
            }
            for model in matches {
                add(&mut scoped, model, thinking);
            }
            continue;
        }

        let (reference, thinking, warning) =
            resolve_reference(pattern.trim(), &pool, &all, true, SuffixMode::Lenient);
        if let Some(warning) = warning {
            warnings.push(warning);
        }
        match reference {
            Reference::NotFound => warnings.push(format!("No models match pattern \"{pattern}\"")),
            Reference::Resolved(model) => add(&mut scoped, model, thinking),
            Reference::Ambiguous { candidates, .. } => {
                warnings.push(format!(
                    "Pattern \"{pattern}\" matches several providers: {}. Use provider/id to choose one.",
                    distinct_provider_list(&candidates)
                ));
                for model in candidates {
                    add(&mut scoped, model, thinking);
                }
            }
        }
    }
    (scoped, warnings)
}

/// Split a `--models` value the way upstream `parseArgs` does: commas,
/// trimmed, empty entries dropped.
pub fn split_model_patterns(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|pattern| !pattern.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_protocol::{Api, ProviderId};

    fn catalog(entries: &[(&str, &str)]) -> Models {
        let mut models = Models::new();
        let mut providers: Vec<&str> = entries.iter().map(|(p, _)| *p).collect();
        providers.dedup();
        for provider in providers {
            let list = entries
                .iter()
                .filter(|(p, _)| *p == provider)
                .map(|(p, id)| Model {
                    provider: ProviderId::new(*p),
                    id: id.to_string(),
                    api: Api::Faux,
                    label: None,
                    context_window: 1000,
                    max_output_tokens: 100,
                })
                .collect();
            models.set_provider(ProviderId::new(provider), list);
        }
        models
    }

    #[test]
    fn exact_prefixed_fuzzy_and_thinking_suffix() {
        let models = catalog(&[
            ("anthropic", "claude-sonnet-4-5"),
            ("anthropic", "claude-sonnet-4-5-20250929"),
            ("openai", "gpt-5.5"),
        ]);
        let all = |_: &str| true;
        let resolved = resolve_cli_model(&models, None, "openai/gpt-5.5", false, &all).unwrap();
        assert_eq!(resolved.model.id, "gpt-5.5");
        let resolved = resolve_cli_model(&models, None, "sonnet", false, &all).unwrap();
        assert_eq!(resolved.model.id, "claude-sonnet-4-5");
        let resolved = resolve_cli_model(&models, None, "gpt-5.5:high", false, &all).unwrap();
        assert_eq!(resolved.model.id, "gpt-5.5");
        assert_eq!(resolved.thinking, Some(ThinkingLevel::High));
    }

    #[test]
    fn unknown_id_under_known_provider_is_a_custom_model() {
        let models = catalog(&[("openai", "gpt-5.5")]);
        let resolved =
            resolve_cli_model(&models, None, "openai/brand-new:low", false, &|_| true).unwrap();
        assert_eq!(resolved.model.id, "brand-new");
        assert_eq!(resolved.thinking, Some(ThinkingLevel::Low));
        assert!(resolved.warning.is_some());
        assert!(resolve_cli_model(&models, None, "nothing-like-it", false, &|_| true).is_err());
    }

    #[test]
    fn model_scope_supports_globs_fuzzy_and_thinking() {
        let models = catalog(&[
            ("anthropic", "claude-haiku-4-5"),
            ("anthropic", "claude-sonnet-4-5"),
            ("openai", "gpt-5.5"),
        ]);
        let pool: Vec<Model> = models.iter().map(|(_, m)| m.clone()).collect();
        let (scoped, warnings) = resolve_model_scope(
            &split_model_patterns("anthropic/*:high, gpt-5.5:bogus, nothing"),
            &pool,
        );
        let ids: Vec<&str> = scoped.iter().map(|s| s.model.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["claude-haiku-4-5", "claude-sonnet-4-5", "gpt-5.5"]
        );
        assert_eq!(scoped[0].thinking, Some(ThinkingLevel::High));
        assert_eq!(scoped[2].thinking, None);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
    }
}
