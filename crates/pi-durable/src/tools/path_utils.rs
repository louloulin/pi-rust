//! Path resolution of the tools. Port of `tools/path-utils.ts`.

use pi_chord::context::Context;
use unicode_normalization::UnicodeNormalization;

use super::env::throw;
use crate::env::ExecutionEnv;
use crate::error::Result;

const NARROW_NO_BREAK_SPACE: char = '\u{202F}';

fn is_unicode_space(c: char) -> bool {
    matches!(
        c,
        '\u{00A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

fn normalize_tool_path(path: &str) -> String {
    let normalized: String = path
        .chars()
        .map(|c| if is_unicode_space(c) { ' ' } else { c })
        .collect();
    match normalized.strip_prefix('@') {
        Some(rest) => rest.to_owned(),
        None => normalized,
    }
}

/// The absolute path of a tool's `path` argument: Unicode spaces become spaces and a leading `@` is dropped.
pub async fn resolve_tool_path(
    env: &dyn ExecutionEnv,
    path: &str,
    context: &Context,
) -> Result<String> {
    env.absolute_path(&normalize_tool_path(path), context)
        .await
        .map_err(throw)
}

/// `/ (AM|PM)\./gi` replaced by a narrow no-break space, the group, and a dot (macOS screenshot names).
fn narrow_meridiem(path: &str) -> String {
    let chars: Vec<char> = path.chars().collect();
    let mut out = String::with_capacity(path.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == ' '
            && index + 3 < chars.len()
            && matches!(chars[index + 1], 'a' | 'A' | 'p' | 'P')
            && matches!(chars[index + 2], 'm' | 'M')
            && chars[index + 3] == '.'
        {
            out.push(NARROW_NO_BREAK_SPACE);
            out.push(chars[index + 1]);
            out.push(chars[index + 2]);
            out.push('.');
            index += 4;
        } else {
            out.push(chars[index]);
            index += 1;
        }
    }
    out
}

/// `resolve_tool_path`, then the first existing variant of it: macOS screenshot names (narrow no-break space before
/// AM/PM), decomposed Unicode, and a curly apostrophe. The resolved path when none exists.
pub async fn resolve_read_tool_path(
    env: &dyn ExecutionEnv,
    path: &str,
    context: &Context,
) -> Result<String> {
    let resolved = resolve_tool_path(env, path, context).await?;
    let nfd: String = resolved.nfd().collect();
    let variants = [
        resolved.clone(),
        narrow_meridiem(&resolved),
        nfd.clone(),
        resolved.replace('\'', "\u{2019}"),
        nfd.replace('\'', "\u{2019}"),
    ];
    let mut tried: Vec<&String> = Vec::new();
    for variant in &variants {
        if tried.contains(&variant) {
            continue;
        }
        tried.push(variant);
        if env.exists(variant, context).await.map_err(throw)? {
            return Ok(variant.clone());
        }
    }
    Ok(resolved)
}
