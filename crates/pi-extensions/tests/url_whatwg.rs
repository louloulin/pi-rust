//! The WHATWG `URL` / `URLSearchParams` differential against real Node.
//!
//! This host used to carry its own JavaScript implementation of the URL
//! Standard — its own scheme table, authority splitter, relative resolver and
//! percent-encoder, about 690 lines in `runtime/util-module.js`. That has
//! moved onto the `url` crate, which is that standard's reference
//! implementation and was already in the dependency graph. The question this
//! file answers is the only one that matters about a swap like that: does the
//! crate actually agree with node, and where it does not, is the gap
//! something the standard sanctions?
//!
//! `fixtures/url_whatwg_probe.mjs` runs verbatim here and under node
//! v24.16.0, which recorded `fixtures/url_whatwg_node.json`. The probe covers
//! the ten getters over 50-odd inputs, the nine setters over every recorded
//! input and value, base resolution, the two statics, and the whole
//! `URLSearchParams` surface including the live `searchParams` coupling.
//!
//! **There is no accepted-divergence list.** Every value has to match. That
//! is deliberate: the three places the `url` crate disagreed with node when
//! this was written are all cases the standard settles, and each one is
//! closed in `url_whatwg.rs` with a test of its own rather than papered over
//! here. A list would have hidden exactly the bugs worth finding.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::{json, Value};

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_url_whatwg/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn as_str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn probe_source() -> String {
    format!(
        r#"{}
export default function (pi) {{
    pi.registerTool({{
        name: "url_whatwg_diff",
        label: "URL differential",
        description: "runs the WHATWG URL / URLSearchParams differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: __pi_url_differential(),
        }}),
    }});
}}
"#,
        include_str!("fixtures/url_whatwg_probe.mjs")
    )
}

async fn probe() -> Value {
    let scratch = Scratch::new("diff");
    let host = JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: scratch.as_str(),
            project_trusted: true,
        },
        ..HostOptions::default()
    })
    .await
    .expect("build the host");

    host.load(
        ExtensionEntry {
            source: PathBuf::from("/tmp/pi_url_whatwg/diff.mjs"),
            id: "url_whatwg_diff".to_string(),
            label: None,
            package_root: None,
        },
        &probe_source(),
    )
    .await
    .expect("load the probe extension");

    let outcome = host
        .execute_tool("url_whatwg_diff", &json!({}).to_string())
        .await
        .expect("execute the probe");
    assert!(!outcome.is_error, "{outcome:?}");
    outcome.details.expect("details")
}

/// Every leaf where `got` differs from `want`, as `(path, want, got)`.
fn collect_differences(
    want: &Value,
    got: &Value,
    path: &str,
    out: &mut Vec<(String, Value, Value)>,
) {
    match (want, got) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                match b.get(key) {
                    Some(other) => collect_differences(value, other, &format!("{path}/{key}"), out),
                    None => out.push((format!("{path}/{key}"), value.clone(), Value::Null)),
                }
            }
            for key in b.keys() {
                if !a.contains_key(key) {
                    out.push((format!("{path}/{key}"), Value::Null, b[key].clone()));
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                out.push((format!("{path}/length"), json!(a.len()), json!(b.len())));
                return;
            }
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                collect_differences(x, y, &format!("{path}/{i}"), out);
            }
        }
        (x, y) if x != y => out.push((path.to_string(), x.clone(), y.clone())),
        _ => {}
    }
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/url_whatwg_node.json"))
        .expect("the recorded Node baseline parses")
}

#[test]
fn the_whatwg_url_class_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let got = rt().block_on(probe());

    let mut differences = Vec::new();
    collect_differences(&expected, &got, "", &mut differences);

    assert!(
        differences.is_empty(),
        "the WHATWG URL class diverges from Node at {} path(s):\n{}",
        differences.len(),
        differences
            .iter()
            .take(40)
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn the_baseline_covers_every_getter_and_every_setter() {
    // A differential against a fixture that recorded nothing would pass for
    // any implementation, including a stub — and one that recorded only the
    // easy half would pass for a port that implements `href` and nothing
    // else. These counts are the guard on the guard.
    let expected = recorded();

    let parse = expected["parse"].as_object().expect("parse is an object");
    assert!(
        parse.len() >= 45,
        "the parse corpus shrank: {}",
        parse.len()
    );

    // Every parse that succeeded has to have recorded all ten getters, or a
    // getter that silently answered `undefined` would compare equal to a
    // getter the probe never called.
    let getters = [
        "href", "origin", "protocol", "username", "password", "host", "hostname", "port",
        "pathname", "search", "hash",
    ];
    for (input, record) in parse {
        if record["ok"] != json!(true) {
            continue;
        }
        let value = &record["value"];
        for getter in getters {
            assert!(
                value.get(getter).is_some(),
                "{input} recorded no `{getter}`"
            );
        }
    }

    // The setter table has to span every setter against every input, with the
    // values that exercise both the accepted and the refused branches.
    let setters = expected["setters"]
        .as_object()
        .expect("setters is an object");
    for field in [
        "protocol", "username", "password", "host", "hostname", "port", "pathname", "search",
        "hash",
    ] {
        let covered = setters
            .keys()
            .filter(|key| key.ends_with(&format!(" {field}")))
            .count();
        assert_eq!(covered, 8, "the `{field}` setter corpus changed");
    }

    // The `URLSearchParams` half has to have recorded the mutation and the
    // live-coupling cases, which are where a list-based implementation and a
    // string-based one diverge.
    assert!(expected["params"]
        .as_object()
        .is_some_and(|p| p.len() >= 15));
    assert!(expected["paramsMutation"]["sorted"].is_string());
    assert!(expected["paramsLive"]["afterAppend"].is_string());
    assert!(expected["paramsEncoding"]["roundTrip"].is_string());

    // The value-taking `delete` / `has` forms have to stay in the corpus.
    // They are the easiest accessor to get half-right, because both halves
    // decide what a match is and neither difference shows up on a list with
    // no duplicates — so the recording leans on lists that have them.
    let value_delete = expected["paramsValueDelete"]
        .as_object()
        .expect("paramsValueDelete is an object");
    assert!(
        value_delete.len() >= 6,
        "the value-delete corpus shrank: {}",
        value_delete.len()
    );
    let every_match = value_delete
        .get("b\u{0}1")
        .expect("the duplicate case is recorded");
    // `b=1&b=2&b=1` loses *both* `b=1`s, which is the half of the rule that
    // a first-match reading gets wrong.
    assert_eq!(
        every_match["after"],
        json!("a=1&b=2"),
        "delete(name, value) must remove every pair matching both halves"
    );
    let all_of_them = value_delete
        .get("b\u{0}undefined")
        .expect("the explicit-undefined case is recorded");
    assert_eq!(
        all_of_them["after"],
        json!("a=1"),
        "an explicit undefined is 'not given', so every match goes"
    );
}

#[test]
fn the_recorded_baseline_still_refuses_what_node_refuses() {
    // The failure branch matters as much as the success branch: a port that
    // answered `""` for an unparseable URL would sail through a comparison
    // that never recorded a throw.
    let expected = recorded();
    let parse = expected["parse"].as_object().expect("parse is an object");
    let refusals: Vec<(&str, &Value)> = parse
        .iter()
        .filter(|(_, record)| record["ok"] == json!(false))
        .map(|(input, record)| (input.as_str(), &record["code"]))
        .collect();

    // Every one of these has to still be recorded as a refusal, and with
    // node's own `ERR_INVALID_URL`, or the success half of the comparison
    // would be the only half being tested.
    for input in [
        "",
        "not a url",
        "a",
        "://x",
        "http://",
        "https://ex ample.com/",
        "http://[::1/",
        "http://example.com:-1/",
        "https://example.com:65536/",
    ] {
        let recorded = refusals
            .iter()
            .find(|(candidate, _)| *candidate == input)
            .unwrap_or_else(|| panic!("{input:?} is no longer recorded as a refusal"));
        assert_eq!(recorded.1, &json!("ERR_INVALID_URL"), "{input}");
    }
    assert!(refusals.len() >= 9, "the refusal corpus shrank");

    // The statics have to record both answers too: a port that made
    // `canParse` always true, or `parse` always a URL, would still match
    // every parse case above.
    assert_eq!(expected["statics"]["parseNull"], json!(null));
    assert_eq!(expected["statics"]["canParse"][0], json!(true));
    assert_eq!(expected["statics"]["canParse"][1], json!(false));
}
