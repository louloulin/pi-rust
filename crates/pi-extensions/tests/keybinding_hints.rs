//! `keyText` / `keyHint` / `rawKeyHint` — the keybinding half of the
//! `@earendil-works/pi-coding-agent` SDK surface.
//!
//! Upstream these are a ~40-line pure formatter
//! (`packages/coding-agent/src/modes/interactive/components/keybinding-hints.ts`)
//! with exactly one host dependency: `getKeybindings().getKeys(name)`. The
//! formatter is reproduced in the shim; the lookup goes through the
//! synchronous `host_keybinding_keys` import, which `pi-extensions` fills
//! from the injected [`KeybindingResolver`]. The real adapter over
//! `pi-tui`'s process-wide table lives in `pi-coding-agent`
//! (`extensions::wiring::ProcessKeybindings`).
//!
//! Every test here drives a real `load()` of a real `.mjs` fixture and reads
//! back the entry the extension appended with the value it got. Asserting the
//! Rust-side `keys_for()` would only prove the trait works; the whole point of
//! the bridge is what the *extension* receives.
//!
//! The load-bearing property is the distinction between "this keybinding has
//! nothing bound to it" (empty string — upstream's own answer, and
//! `pi-subagents/src/tui/render.js:52-56` branches on it) and "this host has
//! no keybinding surface at all" (a throw). Both polarities are pinned, so an
//! over-strict implementation that always throws cannot pass, and a permissive
//! one that always returns `""` cannot either.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use pi_extensions::{
    ExtensionEntry, HostOptions, JsExtensionHost, KeybindingResolver, ToolContext,
};

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Runtime::new().expect("build tokio runtime")
}

fn scratch_dir() -> PathBuf {
    let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "pi_keybinding_hints/{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir.canonicalize().expect("canonicalize scratch dir")
}

fn entry_for(path: &Path) -> ExtensionEntry {
    ExtensionEntry {
        source: path.to_path_buf(),
        id: path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("ext")
            .to_string(),
        label: None,
        package_root: None,
    }
}

/// A stand-in for the process-wide `KeybindingsManager`.
///
/// Not a fixed table: the answers are the ones upstream's default bindings
/// produce, including a keybinding with several chords where one is a prefix
/// of another (pi's expand menu: `ctrl+x`, then `ctrl+x shift+e`) and the
/// explicitly-unbound case.
#[derive(Default)]
struct TableKeys {
    table: BTreeMap<String, Vec<String>>,
}

impl TableKeys {
    fn with(entries: &[(&str, &[&str])]) -> Self {
        let mut table = BTreeMap::new();
        for (name, keys) in entries {
            table.insert(
                (*name).to_string(),
                keys.iter().map(|k| (*k).to_string()).collect(),
            );
        }
        Self { table }
    }
}

impl KeybindingResolver for TableKeys {
    fn keys_for(&self, keybinding: &str) -> Vec<String> {
        // A keybinding the table has never heard of is the unbound case, not
        // an error: that is what `KeybindingsManager::get_keys` does.
        self.table.get(keybinding).cloned().unwrap_or_default()
    }
}

/// Load `source` as an extension, with `resolver` injected unless it is
/// `None` — which is the shape a bare `JsExtensionHost` has, and the shape
/// `pi-extensions` ships when nothing installed a keybinding surface.
async fn load(
    dir: &Path,
    source: &str,
    resolver: Option<Arc<dyn KeybindingResolver>>,
) -> Result<JsExtensionHost, String> {
    let mut options = HostOptions::default().with_tool_context(ToolContext {
        mode: "print".to_string(),
        has_ui: false,
        cwd: dir.to_string_lossy().to_string(),
        project_trusted: true,
    });
    if let Some(resolver) = resolver {
        options = options.with_keybinding_resolver(resolver);
    }
    let host = JsExtensionHost::with_options(options)
        .await
        .map_err(|err| err.to_string())?;
    let index = dir.join("index.mjs");
    std::fs::write(&index, source).expect("write index");
    host.load(entry_for(&index), source)
        .await
        .map_err(|err| err.to_string())?;
    Ok(host)
}

/// The values the fixture appended, as a list. One entry per `pi.appendEntry`
/// with `customType: "key"`, in order.
fn appended(host: &JsExtensionHost) -> Vec<serde_json::Value> {
    host.log()
        .entries
        .iter()
        .filter(|e| e.custom_type == "key")
        .map(|e| e.data.clone())
        .collect()
}

/// The value recorded under `label`, panicking when it is missing.
fn value(host: &JsExtensionHost, label: &str) -> serde_json::Value {
    appended(host)
        .into_iter()
        .find(|e| e.get("label").and_then(|l| l.as_str()) == Some(label))
        .unwrap_or_else(|| panic!("no entry recorded under {label:?}"))
        .get("value")
        .cloned()
        .unwrap_or(serde_json::Value::Null)
}

/// The default table most tests share: one bound keybinding, one with a
/// multi-chord prefix, one explicitly unbound, and the ones the table has
/// never heard of arrive as the same empty answer.
fn default_table() -> Arc<dyn KeybindingResolver> {
    Arc::new(TableKeys::with(&[
        ("app.tools.expand", &["ctrl+x", "ctrl+x shift+e"]),
        ("app.session.interrupt", &["ctrl+c", "escape"]),
        ("app.unbound.on.purpose", &[]),
    ]))
}

/// Appends one entry per SDK call, so a test can assert on the values the
/// extension actually received rather than on a return value.
///
/// `pi.appendEntry` takes `(customType, data)` positionally — a single object
/// argument is rejected by the shim with "customType must be a non-empty
/// string", which is why every fixture here goes through this one helper.
fn probe(imports: &str, body: &str) -> String {
    format!(
        r#"
        import {{ {imports} }} from "@earendil-works/pi-coding-agent";
        export default function (pi) {{
          const out = [];
          const record = (label, value) => {{ out.push([label, value]); }};
        {body}
          for (const [label, value] of out) {{
            pi.appendEntry("key", {{ label, value }});
          }}
        }}
        "#
    )
}

// ---------------------------------------------------------------------------
// The bound case: the formatter's answer reaches the extension
// ---------------------------------------------------------------------------

#[test]
fn key_text_renders_the_chords_the_host_resolved() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load(
            &dir,
            &probe(
                "keyText",
                r#"
                  record("expand", keyText("app.tools.expand"));
                  record("interrupt", keyText("app.session.interrupt"));
                "#,
            ),
            Some(default_table()),
        )
        .await
        .expect("load");

        assert_eq!(
            appended(&host),
            vec![
                serde_json::json!({"label": "expand", "value": "ctrl+x/ctrl+x shift+e"}),
                serde_json::json!({"label": "interrupt", "value": "ctrl+c/escape"}),
            ],
            "keyText must join multiple keys with `/` and return the lower-case \
             chord list the host resolved — no lookup table of its own. The expand \
             key is the case that matters: `ctrl+x` is a prefix of `ctrl+x shift+e`, \
             so a formatter that treated a prefix as a parent would collapse them"
        );
    });
}

#[test]
fn a_key_hint_and_a_raw_key_hint_are_the_chord_then_the_description() {
    rt().block_on(async {
        let dir = scratch_dir();
        // `process.platform` rides along because `alt` is the one part the
        // formatter rewrites conditionally: macOS calls it `option`, and
        // `pi-subagents` renders these hints into a TUI where the two spellings
        // are not interchangeable. Deriving the expectation from what the same
        // host reports is what keeps this a test of the formatter rather than a
        // test of the machine it happens to run on.
        let host = load(
            &dir,
            &probe(
                "keyHint, rawKeyHint",
                r#"
                  record("platform", typeof process === "undefined" ? "none" : process.platform);
                  record("hint", keyHint("app.tools.expand", "Expand tools"));
                  record("raw", rawKeyHint("alt+enter", "Send"));
                "#,
            ),
            Some(default_table()),
        )
        .await
        .expect("load");

        let platform = value(&host, "platform")
            .as_str()
            .expect("platform is a string")
            .to_string();
        let alt_part = if platform == "darwin" {
            "option"
        } else {
            "alt"
        };

        assert_eq!(
            value(&host, "hint"),
            serde_json::json!("ctrl+x/ctrl+x shift+e Expand tools"),
            "keyHint resolves its first argument through the host and appends the \
             description after a single space"
        );
        assert_eq!(
            value(&host, "raw"),
            serde_json::json!(format!("{alt_part}+enter Send")),
            "rawKeyHint formats the chord it was handed without asking the host, and \
             `alt` renders as `option` on darwin (platform was {platform:?})"
        );
    });
}

// ---------------------------------------------------------------------------
// The unbound case: empty is upstream's answer, and it must stay empty
// ---------------------------------------------------------------------------

#[test]
fn a_keybinding_with_nothing_bound_to_it_renders_as_the_empty_string() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load(
            &dir,
            &probe(
                "keyText",
                r#"
                  // Both shapes of "unbound": explicitly listed with no keys,
                  // and never heard of at all. Upstream answers "" for both.
                  record("empty", keyText("app.unbound.on.purpose"));
                  record("unknown", keyText("app.nobody.has.heard.of.this"));
                "#,
            ),
            Some(default_table()),
        )
        .await
        .expect("load");

        assert_eq!(
            appended(&host),
            vec![
                serde_json::json!({"label": "empty", "value": ""}),
                serde_json::json!({"label": "unknown", "value": ""}),
            ],
            "an unbound keybinding is the empty string, not a throw — \
             `pi-subagents/src/tui/render.js` branches on exactly this and \
             renders `Configure the expand key` in the empty case"
        );
    });
}

#[test]
fn a_raw_key_hint_of_an_unbound_chord_still_renders_its_description() {
    rt().block_on(async {
        let dir = scratch_dir();
        // Deliberately no resolver: `rawKeyHint` never consults the host, so
        // it must work where `keyText` cannot. If this ever needs a keybinding
        // surface, the two hints have been wired to different things.
        let host = load(
            &dir,
            &probe(
                "rawKeyHint",
                r#"
                  record("raw", rawKeyHint("", "Not bound"));
                "#,
            ),
            None,
        )
        .await
        .expect("load");

        assert_eq!(
            value(&host, "raw"),
            serde_json::json!(" Not bound"),
            "rawKeyHint formats a literal chord, so it needs no host — and the \
             leading space from the empty chord is what makes the composed \
             string's shape observable"
        );
    });
}

// ---------------------------------------------------------------------------
// The absent surface: a named throw, not a silent empty chord
// ---------------------------------------------------------------------------

#[test]
fn the_thrown_error_names_its_own_failure_mode_to_the_extension_catching_it() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The `code` is observable exactly here and nowhere else: the shim's
        // `__pi_settle` serialises a rejection down to `error: e.message`, so
        // an *unhandled* throw reaches the host as prose. An extension that
        // wants to branch on "no keybinding surface" has to catch it, and this
        // is that consumer — so this is where the code has to be pinned.
        let host = load(
            &dir,
            &probe(
                "keyText",
                r#"
                  let caught = null;
                  try {
                    keyText("app.tools.expand");
                  } catch (error) {
                    caught = {
                      code: String((error && error.code) || "no code"),
                      specifier: String((error && error.specifier) || "no specifier"),
                      exportName: String((error && error.exportName) || "no exportName"),
                      message: String((error && error.message) || "no message"),
                    };
                  }
                  record("caught", caught);
                  record("reachedEnd", true);
                "#,
            ),
            None,
        )
        .await
        .expect("load: the throw is caught, so the module still loads");

        let caught = value(&host, "caught");
        assert_eq!(
            caught.get("code").and_then(|c| c.as_str()),
            Some("ERR_PI_SDK_NO_KEYBINDING_SURFACE"),
            "the export IS implemented and the host is the thing that is missing a \
             table, so a code that says `UNIMPLEMENTED` would send the reader to \
             the wrong doc section; got: {caught}"
        );
        assert_eq!(
            caught.get("specifier").and_then(|c| c.as_str()),
            Some("@earendil-works/pi-coding-agent"),
            "the gap table is keyed by specifier, so a gap error that omits it \
             cannot be looked up; got: {caught}"
        );
        assert_eq!(
            caught.get("exportName").and_then(|c| c.as_str()),
            Some("keyText"),
            "got: {caught}"
        );
        assert_eq!(
            value(&host, "reachedEnd"),
            serde_json::json!(true),
            "catching must be enough: an extension that handles the missing surface \
             has to keep running, so the throw must not tear down the module"
        );
    });
}

#[test]
fn an_unhandled_missing_surface_fails_the_load_with_a_message_that_says_which_one() {
    rt().block_on(async {
        let dir = scratch_dir();
        // A bare `JsExtensionHost` is exactly this: `HostOptions::default()`
        // has no `keybinding_resolver`, and nothing filled it in.
        //
        // The assertion is on the message, not on the code, because that is the
        // only part that survives the trip: `__pi_settle` forwards `e.message`
        // and drops `e.code`, so a code assertion here would be asserting
        // something the transport cannot carry.
        let error = match load(
            &dir,
            &probe(
                "keyText",
                r#"
                  record("expand", keyText("app.tools.expand"));
                "#,
            ),
            None,
        )
        .await
        {
            Ok(_) => panic!(
                "expected the load to fail: without a keybinding surface \
                             an empty chord would be indistinguishable from an unbound key"
            ),
            Err(error) => error,
        };

        assert!(
            error.contains("keyText(\"app.tools.expand\")"),
            "the message must name the export and the keybinding that could not be \
             resolved, got: {error}"
        );
        assert!(
            error.contains("keybinding surface"),
            "the message must say what the host is missing, got: {error}"
        );
        assert!(
            !error.contains("ERR_PI_SDK_UNIMPLEMENTED"),
            "the export IS implemented — the host has no table. Reporting the \
             unimplemented code would send the reader to the wrong doc section, \
             got: {error}"
        );
    });
}

#[test]
fn a_key_hint_surfaces_the_same_failure_rather_than_a_half_rendered_string() {
    rt().block_on(async {
        let dir = scratch_dir();
        // `keyHint` composes `keyText`, so this is the path where a resolver
        // missing halfway through would otherwise produce a description with
        // no chord in front of it — a hint that looks bound and is not.
        let error = match load(
            &dir,
            &probe(
                "keyHint",
                r#"
                  record("hint", keyHint("app.tools.expand", "Expand tools"));
                "#,
            ),
            None,
        )
        .await
        {
            Ok(_) => panic!("expected the load to fail"),
            Err(error) => error,
        };

        assert!(
            error.contains("keyText(\"app.tools.expand\")"),
            "keyHint must propagate the failure instead of emitting a description \
             with no chord, got: {error}"
        );
    });
}

// ---------------------------------------------------------------------------
// The Rust half, through the same bridge
// ---------------------------------------------------------------------------

#[test]
fn the_resolver_the_host_publishes_is_the_one_the_extension_was_helped_by() {
    rt().block_on(async {
        let dir = scratch_dir();
        let table = Arc::new(TableKeys::with(&[("app.tools.expand", &["ctrl+x"])]));
        let host = load(
            &dir,
            &probe(
                "keyText",
                r#"
                  record("expand", keyText("app.tools.expand"));
                "#,
            ),
            Some(table.clone() as Arc<dyn KeybindingResolver>),
        )
        .await
        .expect("load");

        // The two halves have to be the same table: an extension rendering
        // `ctrl+x` while the host reports nothing is a bridge that is wired
        // twice rather than once.
        assert_eq!(
            appended(&host),
            vec![serde_json::json!({"label": "expand", "value": "ctrl+x"})],
        );
        assert!(
            host.has_keybinding_resolver(),
            "the host must report the resolver it installed"
        );
        assert_eq!(
            host.keys_for("app.tools.expand"),
            Some(vec!["ctrl+x".to_string()]),
            "the published table must be the one the extension was answered from"
        );
        assert_eq!(
            host.keys_for("app.nobody.has.heard.of.this"),
            Some(Vec::new()),
            "an unknown keybinding is an empty answer from a present table, not None"
        );
    });
}

#[test]
fn a_host_with_no_keybinding_surface_reports_that_rather_than_answering_empty() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load(&dir, &probe("keyText", ""), None)
            .await
            .expect("a factory with no keyText call still loads");

        assert!(
            !host.has_keybinding_resolver(),
            "this host installed no keybinding surface"
        );
        assert_eq!(
            host.keys_for("app.tools.expand"),
            None,
            "`None` here is what the shim turns into the named throw; an empty \
             vec at this layer would be indistinguishable from an unbound key \
             and the two would collapse into one"
        );
    });
}
