//! The composer's `/` autocomplete table, with argument completers.
//!
//! Upstream `createBaseAutocompleteProvider` (`interactive-mode.ts:735-808`)
//! builds one list: the built-in commands (with argument completions for
//! `/model`, `/thinking` and `/login`), then the prompt templates, then the
//! extension commands (built-in names win), then — when `enableSkillCommands`
//! is on — one `skill:<name>` row per loaded skill.

use std::sync::Arc;

use pi_tui::autocomplete::{AutocompleteItem, SlashCommand};

use crate::prompt_templates::PromptTemplate;
use crate::skills::Skill;

/// One model offered to `/model <ref>` completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub id: String,
    /// Display name, when the catalog has one.
    pub name: Option<String>,
}

/// One provider offered to `/login <provider>` completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginChoice {
    /// Provider id (what `/login` takes).
    pub id: String,
    /// Display name.
    pub name: String,
}

/// Everything the table is built from.
#[derive(Debug, Clone, Default)]
pub struct CompletionSources {
    /// Models `/model` completes (scoped models when a scope is set).
    pub models: Vec<ModelChoice>,
    /// Levels `/thinking` completes, in display order.
    pub thinking_levels: Vec<String>,
    /// Providers `/login` completes.
    pub login_providers: Vec<LoginChoice>,
    /// Loaded prompt templates.
    pub prompt_templates: Vec<PromptTemplate>,
    /// Loaded skills; empty when `enableSkillCommands` is off.
    pub skills: Vec<Skill>,
    /// Offer `/llama` (a llama.cpp server is configured).
    pub llama: bool,
}

/// Rank `items` against `prefix` with the shared fuzzy matcher (upstream
/// `createFuzzyAutocompleteItems`). `None` when nothing matches.
fn fuzzy_items<T>(
    items: &[T],
    prefix: &str,
    text: impl Fn(&T) -> String,
    item: impl Fn(&T) -> AutocompleteItem,
) -> Option<Vec<AutocompleteItem>> {
    let ranked: Vec<AutocompleteItem> = pi_tui::fuzzy_filter(items, prefix.trim(), text)
        .into_iter()
        .map(item)
        .collect();
    (!ranked.is_empty()).then_some(ranked)
}

fn model_completions(models: Vec<ModelChoice>) -> pi_tui::autocomplete::ArgumentCompletions {
    Arc::new(move |prefix: &str| {
        fuzzy_items(
            &models,
            prefix,
            |m| {
                format!(
                    "{}/{} {}",
                    m.provider,
                    m.id,
                    m.name.as_deref().unwrap_or_default()
                )
            },
            |m| {
                AutocompleteItem::new(format!("{}/{}", m.provider, m.id), m.id.clone())
                    .with_description(m.provider.clone())
            },
        )
    })
}

fn thinking_completions(levels: Vec<String>) -> pi_tui::autocomplete::ArgumentCompletions {
    Arc::new(move |prefix: &str| {
        fuzzy_items(
            &levels,
            prefix,
            |level| level.clone(),
            |level| AutocompleteItem::new(level.clone(), level.clone()),
        )
    })
}

fn login_completions(providers: Vec<LoginChoice>) -> pi_tui::autocomplete::ArgumentCompletions {
    Arc::new(move |prefix: &str| {
        fuzzy_items(
            &providers,
            prefix,
            |p| format!("{} {}", p.id, p.name),
            |p| AutocompleteItem::new(p.id.clone(), p.id.clone()).with_description(p.name.clone()),
        )
    })
}

/// Build the full table. `extension` rows whose name a built-in already
/// uses are dropped (upstream skips them in autocomplete).
pub fn composer_commands(
    sources: &CompletionSources,
    extension: Vec<SlashCommand>,
) -> Vec<SlashCommand> {
    let mut commands: Vec<SlashCommand> = super::slash::autocomplete_commands()
        .into_iter()
        .map(|command| match command.name.as_str() {
            "model" if !sources.models.is_empty() => {
                command.with_argument_completions(model_completions(sources.models.clone()))
            }
            "thinking" if !sources.thinking_levels.is_empty() => command
                .with_argument_completions(thinking_completions(sources.thinking_levels.clone())),
            "login" if !sources.login_providers.is_empty() => command
                .with_argument_completions(login_completions(sources.login_providers.clone())),
            _ => command,
        })
        .collect();
    let builtin: std::collections::HashSet<String> = commands
        .iter()
        .map(|command| command.name.clone())
        .collect();
    if sources.llama {
        commands.push(
            SlashCommand::new(crate::llama::COMMAND_NAME)
                .with_description(crate::llama::COMMAND_DESCRIPTION),
        );
    }
    for template in &sources.prompt_templates {
        let mut command = SlashCommand::new(template.name.clone());
        if !template.description.is_empty() {
            command = command.with_description(template.description.clone());
        }
        if let Some(hint) = template.argument_hint.as_deref() {
            command = command.with_argument_hint(hint);
        }
        commands.push(command);
    }
    commands.extend(
        extension
            .into_iter()
            .filter(|command| !builtin.contains(&command.name)),
    );
    commands.extend(super::skill::skill_autocomplete_commands(&sources.skills));
    commands
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attaches_argument_completers_and_appends_resources() {
        let sources = CompletionSources {
            models: vec![ModelChoice {
                provider: "openai".into(),
                id: "gpt-5".into(),
                name: None,
            }],
            thinking_levels: vec!["off".into(), "high".into()],
            login_providers: vec![LoginChoice {
                id: "anthropic".into(),
                name: "Anthropic".into(),
            }],
            ..Default::default()
        };
        let commands = composer_commands(
            &sources,
            vec![SlashCommand::new("model"), SlashCommand::new("ext")],
        );
        let model = commands.iter().find(|c| c.name == "model").expect("model");
        let items =
            (model.argument_completions.as_ref().expect("completer"))("gpt").expect("items");
        assert_eq!(items[0].value, "openai/gpt-5");
        let thinking = commands
            .iter()
            .find(|c| c.name == "thinking")
            .expect("thinking");
        let items =
            (thinking.argument_completions.as_ref().expect("completer"))("hi").expect("items");
        assert_eq!(items[0].value, "high");
        assert_eq!(commands.iter().filter(|c| c.name == "model").count(), 1);
        assert!(commands.iter().any(|c| c.name == "ext"));
        assert!(!commands.iter().any(|c| c.name == "llama"));
    }

    #[test]
    fn llama_is_offered_only_when_a_server_is_configured() {
        let off = composer_commands(&CompletionSources::default(), vec![]);
        assert!(!off.iter().any(|c| c.name == "llama"));
        let sources = CompletionSources {
            llama: true,
            ..Default::default()
        };
        let on = composer_commands(&sources, vec![]);
        let llama = on.iter().find(|c| c.name == "llama").expect("llama row");
        assert_eq!(
            llama.description.as_deref(),
            Some("Manage llama.cpp router models")
        );
    }
}
