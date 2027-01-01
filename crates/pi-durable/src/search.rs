//! BM25 tool search for code mode's `searchTools()` and the `tool_search` tool. Port of `search.ts`, a copy of the
//! coding agent's tool search ranking: durable keeps its own copy of what it needs from the coding agent.

use std::collections::{HashMap, HashSet};

/// A named text to rank.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchDocument {
    /// Returned for a match.
    pub name: String,
    /// Searched text.
    pub text: String,
}

const STOP_WORDS: [&str; 21] = [
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "in", "is", "it", "of", "on",
    "or", "that", "the", "this", "to", "with",
];

/// Naive singular form, so `issues` matches `issue` and `searches` matches `search`.
fn stem(term: &str) -> String {
    let length = term.chars().count();
    if length > 4 && term.ends_with("ies") {
        return format!("{}y", &term[..term.len() - 3]);
    }
    if length > 4
        && ["ches", "shes", "sses", "xes", "zes"]
            .iter()
            .any(|suffix| term.ends_with(suffix))
    {
        return term[..term.len() - 2].to_owned();
    }
    if length > 3 && term.ends_with('s') && !term.ends_with("ss") {
        return term[..term.len() - 1].to_owned();
    }
    term.to_owned()
}

/// Inserts the spaces `/([a-z0-9])([A-Z])/g` and `/([A-Z]+)([A-Z][a-z])/g` would: before an uppercase letter that
/// follows a lowercase letter or digit, and before the last uppercase letter of a run that a lowercase letter follows.
fn split_camel_case(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut first = String::with_capacity(text.len() + 8);
    for (index, &current) in chars.iter().enumerate() {
        if index > 0 && current.is_ascii_uppercase() {
            let previous = chars[index - 1];
            if previous.is_ascii_lowercase() || previous.is_ascii_digit() {
                first.push(' ');
            }
        }
        first.push(current);
    }
    let chars: Vec<char> = first.chars().collect();
    let mut second = String::with_capacity(first.len() + 8);
    let mut index = 0;
    while index < chars.len() {
        if chars[index].is_ascii_uppercase() {
            let mut end = index;
            while end < chars.len() && chars[end].is_ascii_uppercase() {
                end += 1;
            }
            let split = end - index >= 2 && end < chars.len() && chars[end].is_ascii_lowercase();
            for (offset, &letter) in chars[index..end].iter().enumerate() {
                if split && index + offset == end - 1 {
                    second.push(' ');
                }
                second.push(letter);
            }
            index = end;
        } else {
            second.push(chars[index]);
            index += 1;
        }
    }
    second
}

/// Lowercase terms, split at camelCase boundaries and non-alphanumerics, without stop words.
pub fn tokenize(text: &str) -> Vec<String> {
    split_camel_case(text)
        .to_lowercase()
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|term| !term.is_empty() && !STOP_WORDS.contains(term))
        .map(stem)
        .collect()
}

/// Okapi BM25 (k1 1.2, b 0.75): the names of the best matches, best first; ties keep document order.
pub fn rank_documents(query: &str, documents: &[SearchDocument], limit: usize) -> Vec<String> {
    let k1 = 1.2_f64;
    let b = 0.75_f64;
    let mut seen = HashSet::new();
    let query_terms: Vec<String> = tokenize(query)
        .into_iter()
        .filter(|term| seen.insert(term.clone()))
        .collect();
    if query_terms.is_empty() || documents.is_empty() || limit == 0 {
        return Vec::new();
    }
    let term_counts: Vec<HashMap<String, usize>> = documents
        .iter()
        .map(|document| {
            let mut counts = HashMap::new();
            for term in tokenize(&document.text) {
                *counts.entry(term).or_insert(0) += 1;
            }
            counts
        })
        .collect();
    let lengths: Vec<f64> = term_counts
        .iter()
        .map(|counts| counts.values().sum::<usize>() as f64)
        .collect();
    let average = lengths.iter().sum::<f64>() / documents.len() as f64;
    let average_length = if average == 0.0 { 1.0 } else { average };
    let idf: HashMap<&String, f64> = query_terms
        .iter()
        .map(|term| {
            let frequency = term_counts
                .iter()
                .filter(|counts| counts.contains_key(term))
                .count() as f64;
            (
                term,
                (1.0 + (documents.len() as f64 - frequency + 0.5) / (frequency + 0.5)).ln(),
            )
        })
        .collect();
    let mut matches: Vec<(&str, f64)> = Vec::new();
    for (index, document) in documents.iter().enumerate() {
        let mut score = 0.0;
        for term in &query_terms {
            let count = match term_counts[index].get(term) {
                Some(&count) if count > 0 => count as f64,
                _ => continue,
            };
            let norm = k1 * (1.0 - b + (b * lengths[index]) / average_length);
            score +=
                idf.get(term).copied().unwrap_or(0.0) * ((count * (k1 + 1.0)) / (count + norm));
        }
        if score > 0.0 {
            matches.push((&document.name, score));
        }
    }
    matches.sort_by(|left, right| {
        right
            .1
            .partial_cmp(&left.1)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    matches
        .into_iter()
        .take(limit)
        .map(|(name, _)| name.to_owned())
        .collect()
}
