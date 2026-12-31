//! `package.json` `exports` / `imports` resolution, following Node's
//! `PACKAGE_EXPORTS_RESOLVE` / `PACKAGE_IMPORTS_RESOLVE` algorithms.
//!
//! Two properties Node guarantees and a plain `serde_json::Value` cannot:
//!
//! * **Declaration order.** A condition map is walked in the order the
//!   manifest wrote it and the first active condition wins.
//!   `serde_json::Map` is a `BTreeMap` (alphabetical) in this workspace, so
//!   the manifest is parsed into [`OrderedJson`], which keeps object entries
//!   in a `Vec`.
//! * **Three outcomes for a target.** A target resolves to a path, to
//!   `null` (the subpath is explicitly blocked), or to nothing (try the
//!   next candidate). [`Resolution`] keeps `null` and "nothing" apart, so
//!   `"./internal/*": null` stops resolution instead of falling through to a
//!   broader `"./*"` pattern.

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt;

/// JSON whose object entries keep the order they were written in.
#[derive(Debug, Clone, PartialEq)]
pub enum OrderedJson {
    /// `null`.
    Null,
    /// `true` / `false`.
    Bool(bool),
    /// Any number (the value is never needed).
    Number,
    /// A string.
    String(String),
    /// An array.
    Array(Vec<OrderedJson>),
    /// An object, entries in declaration order.
    Object(Vec<(String, OrderedJson)>),
}

impl OrderedJson {
    /// Parse JSON text, preserving object key order.
    pub fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    /// First entry named `key`, when `self` is an object.
    pub fn get(&self, key: &str) -> Option<&OrderedJson> {
        match self {
            OrderedJson::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The string value, when `self` is a string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            OrderedJson::String(s) => Some(s),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for OrderedJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedVisitor;

        impl<'de> Visitor<'de> for OrderedVisitor {
            type Value = OrderedJson;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_unit<E>(self) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Null)
            }

            fn visit_none<E>(self) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Null)
            }

            fn visit_bool<E>(self, v: bool) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Bool(v))
            }

            fn visit_i64<E>(self, _: i64) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Number)
            }

            fn visit_u64<E>(self, _: u64) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Number)
            }

            fn visit_f64<E>(self, _: f64) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Number)
            }

            fn visit_str<E>(self, v: &str) -> Result<OrderedJson, E> {
                Ok(OrderedJson::String(v.to_string()))
            }

            fn visit_string<E>(self, v: String) -> Result<OrderedJson, E> {
                Ok(OrderedJson::String(v))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<OrderedJson, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(OrderedJson::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OrderedJson, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry::<String, OrderedJson>()? {
                    entries.push(entry);
                }
                Ok(OrderedJson::Object(entries))
            }
        }

        deserializer.deserialize_any(OrderedVisitor)
    }
}

/// Outcome of resolving a subpath or target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// A target path, as written in the manifest (pattern already expanded).
    Target(String),
    /// Explicitly mapped to `null`: the subpath is not available.
    Blocked,
    /// Nothing matched; the caller may try a fallback.
    NotFound,
}

impl Resolution {
    /// The target path, or `None` for [`Resolution::Blocked`] / [`Resolution::NotFound`].
    pub fn target(self) -> Option<String> {
        match self {
            Resolution::Target(target) => Some(target),
            _ => None,
        }
    }
}

/// Conditions this host satisfies, in addition to `default`.
///
/// The pipeline evaluates ESM natively and normalizes CommonJS, so `import`
/// is the preferred branch; `types` is never active (a `.d.ts` is not a
/// runtime module).
const ACTIVE_CONDITIONS: &[&str] = &["import", "module-sync", "module", "node"];

/// Tried only when [`ACTIVE_CONDITIONS`] find nothing: a package that ships
/// only a `require` branch still loads, which Node's ESM resolver would
/// refuse but the CommonJS-normalizing pipeline can evaluate.
const FALLBACK_CONDITIONS: &[&str] = &["import", "module-sync", "module", "node", "require"];

/// Resolve `subpath` (`"."` or `"./sub/path"`) against an `exports` value.
pub fn resolve_exports(exports: &OrderedJson, subpath: &str) -> Resolution {
    let first = resolve_exports_with(exports, subpath, ACTIVE_CONDITIONS);
    if first == Resolution::NotFound {
        return resolve_exports_with(exports, subpath, FALLBACK_CONDITIONS);
    }
    first
}

fn resolve_exports_with(exports: &OrderedJson, subpath: &str, active: &[&str]) -> Resolution {
    match exports {
        OrderedJson::Object(entries) => {
            // A subpath map has `.`-prefixed keys; a condition map does not.
            if entries.iter().any(|(key, _)| key.starts_with('.')) {
                resolve_map(entries, subpath, active, false)
            } else if subpath == "." {
                resolve_target(exports, None, active, false)
            } else {
                Resolution::NotFound
            }
        }
        // String / array shorthand: root only.
        _ if subpath == "." => resolve_target(exports, None, active, false),
        _ => Resolution::NotFound,
    }
}

/// Resolve a `#internal` specifier against an `imports` value.
///
/// Targets may be package-relative (`./x.js`) or bare package specifiers.
pub fn resolve_imports(imports: &OrderedJson, specifier: &str) -> Resolution {
    let OrderedJson::Object(entries) = imports else {
        return Resolution::NotFound;
    };
    if specifier == "#" || specifier.starts_with("#/") {
        return Resolution::NotFound;
    }
    let first = resolve_map(entries, specifier, ACTIVE_CONDITIONS, true);
    if first == Resolution::NotFound {
        return resolve_map(entries, specifier, FALLBACK_CONDITIONS, true);
    }
    first
}

/// Exact key first, then the best `*` pattern: longest literal prefix, then
/// longest key (Node's `PATTERN_KEY_COMPARE`).
fn resolve_map(
    entries: &[(String, OrderedJson)],
    key: &str,
    active: &[&str],
    allow_bare: bool,
) -> Resolution {
    if !key.contains('*') {
        if let Some((_, value)) = entries.iter().find(|(k, _)| k == key) {
            return resolve_target(value, None, active, allow_bare);
        }
    }
    let mut best: Option<(&str, &OrderedJson, usize, usize)> = None;
    for (candidate, value) in entries {
        if candidate.matches('*').count() != 1 {
            continue;
        }
        let Some(star) = candidate.find('*') else {
            continue;
        };
        let prefix = &candidate[..star];
        let suffix = &candidate[star + 1..];
        if key.len() < candidate.len() || !key.starts_with(prefix) || !key.ends_with(suffix) {
            continue;
        }
        let better = match best {
            None => true,
            Some((_, _, best_prefix, best_len)) => {
                prefix.len() > best_prefix
                    || (prefix.len() == best_prefix && candidate.len() > best_len)
            }
        };
        if better {
            let matched = &key[prefix.len()..key.len() - suffix.len()];
            best = Some((matched, value, prefix.len(), candidate.len()));
        }
    }
    match best {
        Some((matched, value, _, _)) => resolve_target(value, Some(matched), active, allow_bare),
        None => Resolution::NotFound,
    }
}

/// Node's `PACKAGE_TARGET_RESOLVE`.
fn resolve_target(
    target: &OrderedJson,
    pattern_match: Option<&str>,
    active: &[&str],
    allow_bare: bool,
) -> Resolution {
    match target {
        OrderedJson::String(text) => {
            let expanded = match pattern_match {
                Some(matched) => text.replace('*', matched),
                None => text.clone(),
            };
            if is_valid_target(&expanded, allow_bare) {
                Resolution::Target(expanded)
            } else {
                Resolution::NotFound
            }
        }
        OrderedJson::Null => Resolution::Blocked,
        OrderedJson::Array(items) => {
            if items.is_empty() {
                return Resolution::Blocked;
            }
            let mut blocked = false;
            for item in items {
                match resolve_target(item, pattern_match, active, allow_bare) {
                    Resolution::Target(found) => return Resolution::Target(found),
                    Resolution::Blocked => blocked = true,
                    Resolution::NotFound => {}
                }
            }
            if blocked {
                Resolution::Blocked
            } else {
                Resolution::NotFound
            }
        }
        OrderedJson::Object(entries) => {
            for (condition, value) in entries {
                if condition == "default" || active.contains(&condition.as_str()) {
                    match resolve_target(value, pattern_match, active, allow_bare) {
                        Resolution::NotFound => continue,
                        decided => return decided,
                    }
                }
            }
            Resolution::NotFound
        }
        _ => Resolution::NotFound,
    }
}

/// A target must stay inside the package: `./`-relative with no `..`,
/// `.` or `node_modules` segments. `imports` targets may also be bare
/// package specifiers.
fn is_valid_target(target: &str, allow_bare: bool) -> bool {
    let rest = match target.strip_prefix("./") {
        Some(rest) => rest,
        None if allow_bare && !target.starts_with('/') && !target.starts_with("../") => {
            return !target.is_empty();
        }
        None => return false,
    };
    !rest
        .split(['/', '\\'])
        .any(|segment| matches!(segment, ".." | "." | "node_modules"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exports(json: &str, subpath: &str) -> Resolution {
        resolve_exports(&OrderedJson::parse(json).expect("valid json"), subpath)
    }

    #[test]
    fn conditions_follow_declaration_order() {
        // `default` before `import`: Node takes `default`.
        assert_eq!(
            exports(r#"{".": {"default": "./d.js", "import": "./i.mjs"}}"#, "."),
            Resolution::Target("./d.js".into())
        );
        assert_eq!(
            exports(r#"{".": {"import": "./i.mjs", "default": "./d.js"}}"#, "."),
            Resolution::Target("./i.mjs".into())
        );
        // `node` declared before `import`.
        assert_eq!(
            exports(r#"{"node": "./n.js", "import": "./i.mjs"}"#, "."),
            Resolution::Target("./n.js".into())
        );
    }

    #[test]
    fn types_is_never_active_and_nesting_works() {
        assert_eq!(
            exports(
                r#"{".": {"import": {"types": "./x.d.mts", "default": "./x.mjs"}, "require": {"default": "./x.cjs"}}}"#,
                "."
            ),
            Resolution::Target("./x.mjs".into())
        );
    }

    #[test]
    fn a_require_only_package_still_resolves() {
        assert_eq!(
            exports(r#"{".": {"require": "./x.cjs"}}"#, "."),
            Resolution::Target("./x.cjs".into())
        );
    }

    #[test]
    fn wildcard_targets_may_be_condition_objects_or_null() {
        let map = r#"{
            "./features/*": {"import": "./esm/*.mjs", "default": "./cjs/*.js"},
            "./internal/*": null,
            "./*": "./dist/*.js"
        }"#;
        assert_eq!(
            exports(map, "./features/a/b"),
            Resolution::Target("./esm/a/b.mjs".into())
        );
        // The most specific pattern is `null`, so the broad `./*` must not win.
        assert_eq!(exports(map, "./internal/secret"), Resolution::Blocked);
        assert_eq!(
            exports(map, "./other"),
            Resolution::Target("./dist/other.js".into())
        );
    }

    #[test]
    fn exact_keys_beat_patterns_and_longest_prefix_wins() {
        let map = r#"{"./*": "./a/*.js", "./sub/*": "./b/*.js", "./sub/x": "./exact.js"}"#;
        assert_eq!(
            exports(map, "./sub/x"),
            Resolution::Target("./exact.js".into())
        );
        assert_eq!(
            exports(map, "./sub/y"),
            Resolution::Target("./b/y.js".into())
        );
        assert_eq!(exports(map, "./z"), Resolution::Target("./a/z.js".into()));
    }

    #[test]
    fn invalid_targets_are_skipped() {
        assert_eq!(
            exports(r#"{".": ["../escape.js", "./ok.js"]}"#, "."),
            Resolution::Target("./ok.js".into())
        );
        assert_eq!(exports(r#"{".": "bare-pkg"}"#, "."), Resolution::NotFound);
    }

    #[test]
    fn imports_resolve_internal_and_bare_targets() {
        let imports = OrderedJson::parse(
            r##"{
                "#dep": {"node": "dep-node", "default": "./shim.js"},
                "#utils/*": "./src/utils/*.js",
                "#blocked": null
            }"##,
        )
        .expect("json");
        assert_eq!(
            resolve_imports(&imports, "#dep"),
            Resolution::Target("dep-node".into())
        );
        assert_eq!(
            resolve_imports(&imports, "#utils/a"),
            Resolution::Target("./src/utils/a.js".into())
        );
        assert_eq!(resolve_imports(&imports, "#blocked"), Resolution::Blocked);
        assert_eq!(resolve_imports(&imports, "#missing"), Resolution::NotFound);
        assert_eq!(resolve_imports(&imports, "#/x"), Resolution::NotFound);
    }
}
