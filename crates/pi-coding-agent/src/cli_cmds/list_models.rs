//! `pi --list-models [search]` — port of upstream `cli/list-models.ts`.
//!
//! Lists only the models whose provider is ready to authenticate (upstream
//! `modelRuntime.getAvailable()`), fuzzy-filtered by `search`, sorted by
//! provider then id, in upstream's aligned table:
//!
//! ```text
//! provider   model          context  max-out  thinking  images
//! anthropic  claude-opus-4  200K     32K      yes       yes
//! ```

use pi_ai::models::Models;
use pi_protocol::Model;

/// Upstream `formatTokenCount`: `200000` → `200K`, `1000000` → `1M`.
pub fn format_token_count(count: u64) -> String {
    let scaled = |value: f64, unit: &str| {
        if value.fract() == 0.0 {
            format!("{value}{unit}")
        } else {
            format!("{value:.1}{unit}")
        }
    };
    if count >= 1_000_000 {
        scaled(count as f64 / 1_000_000.0, "M")
    } else if count >= 1_000 {
        scaled(count as f64 / 1_000.0, "K")
    } else {
        count.to_string()
    }
}

/// Print the table. `available` decides which models have credentials.
pub fn list_models(
    models: &Models,
    search: Option<&str>,
    available: &dyn Fn(&Model) -> bool,
    no_models_message: &str,
) {
    let mut entries: Vec<Model> = models
        .iter()
        .map(|(_, model)| model.clone())
        .filter(|model| available(model))
        .collect();
    if entries.is_empty() {
        println!("{no_models_message}");
        return;
    }
    if let Some(query) = search.map(str::trim).filter(|query| !query.is_empty()) {
        let ranked = pi_tui::fuzzy_rank(&entries, query, |model| {
            format!("{} {}", model.provider.0, model.id)
        });
        entries = ranked
            .into_iter()
            .map(|index| entries[index].clone())
            .collect();
        if entries.is_empty() {
            println!("No models matching \"{query}\"");
            return;
        }
    }
    entries.sort_by(|a, b| (&a.provider.0, &a.id).cmp(&(&b.provider.0, &b.id)));

    let rows: Vec<[String; 6]> = entries
        .iter()
        .map(|model| {
            let meta = pi_ai::model_meta(model);
            let yes_no = |flag: bool| if flag { "yes" } else { "no" }.to_string();
            [
                model.provider.0.clone(),
                model.id.clone(),
                format_token_count(u64::from(model.context_window)),
                format_token_count(u64::from(model.max_output_tokens)),
                yes_no(crate::thinking::model_supports_thinking(model)),
                yes_no(meta.input_image.unwrap_or(false)),
            ]
        })
        .collect();
    let headers = [
        "provider", "model", "context", "max-out", "thinking", "images",
    ];
    let mut widths = headers.map(str::len);
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row.iter()) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let line = |cells: &[String]| {
        cells
            .iter()
            .zip(widths.iter())
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect::<Vec<_>>()
            .join("  ")
    };
    println!("{}", line(&headers.map(str::to_string)));
    for row in &rows {
        println!("{}", line(row));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_counts_match_upstream() {
        assert_eq!(format_token_count(200_000), "200K");
        assert_eq!(format_token_count(1_000_000), "1M");
        assert_eq!(format_token_count(1_048_576), "1.0M");
        assert_eq!(format_token_count(32_768), "32.8K");
        assert_eq!(format_token_count(512), "512");
    }
}
