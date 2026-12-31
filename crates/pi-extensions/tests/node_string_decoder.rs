//! `node:string_decoder` differential against real Node.
//!
//! The one corpus consumer — `@quintinshaw/pi-dynamic-workflows`, reading a
//! JSONL session file 4 KiB at a time — depends on the decoder holding back
//! the bytes of a character that a read split in half. Getting that wrong is
//! not a crash: it is a `U+FFFD` in the middle of a line the extension then
//! parses, so the only way to know the port is right is to compare it with
//! the implementation it is standing in for.
//!
//! `fixtures/sd_probe.mjs` is run verbatim in both places and the two
//! results are compared path by path. Unlike the `Intl` differential there
//! is **no accepted-divergence list**: every value in the fixture was
//! recorded from Node v24.16.0 and this host is expected to reproduce all of
//! it. A divergence here is a bug, not a documented limitation, so it fails
//! with both values rather than being absorbed into a list.
//!
//! The fixture is a real measurement, not a specification. The lead-byte
//! table in it (`0xC0`–`0xF7` hold, with no second-byte range check) is what
//! Node does, and it is deliberately *not* what a strict UTF-8 validator
//! would do.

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
            "pi_string_decoder/{}-{name}-{unique}",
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

fn entry_at(id: &str, path: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(path),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

async fn host_with_cwd(cwd: &str) -> JsExtensionHost {
    JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        ..HostOptions::default()
    })
    .await
    .expect("host")
}

/// Load the probe as an extension, run its differential, return the result.
async fn probe(name: &str, source: &str) -> Value {
    let scratch = Scratch::new(name);
    let host = host_with_cwd(&scratch.as_str()).await;
    host.load(
        entry_at(name, &format!("/tmp/pi_string_decoder/{name}.mjs")),
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool(name, &json!({ "dir": scratch.as_str() }).to_string())
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "{outcome:?}");
    outcome.details.expect("details")
}

/// Every leaf where `got` differs from `want`, as `(path, want, got)`.
///
/// Keys are sorted so a mismatch reports the same paths on every run, and
/// both the JSON path and the index are in the path string so a failure in
/// the 128-entry lead table names the byte that disagreed.
fn collect_differences(
    want: &Value,
    got: &Value,
    path: &str,
    out: &mut Vec<(String, Value, Value)>,
) {
    match (want, got) {
        (Value::Object(a), Value::Object(b)) => {
            let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                match (a.get(key), b.get(key)) {
                    (Some(x), Some(y)) => collect_differences(x, y, &child, out),
                    (x, y) => out.push((
                        child,
                        x.cloned().unwrap_or(Value::Null),
                        y.cloned().unwrap_or(Value::Null),
                    )),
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

/// The single place this host is allowed to answer differently from Node, and
/// why.
///
/// `lastChar` on a `base64` / `base64url` decoder is a four-byte window inside
/// Node's C++ string-decoder buffer, and its contents depend on how the same
/// bytes were split across `write` calls — not only on the bytes. Measured on
/// Node v24.16.0, writing the six bytes `1..=6` as one call leaves the window
/// `0,0,0,0` while writing them as `4` then `2` leaves it `4,5,6,0`; the
/// documented surface (`write`, `end`, `lastNeed`, `lastTotal`, the text) is
/// identical in both.
///
/// The property is not in Node's documentation either — the accessor sits
/// under an "Everything below this line is undocumented legacy stuff" heading
/// in `lib/string_decoder.js` — and no meaning has been found for the artifact
/// beyond "whatever the C++ buffer happened to be left holding". This host
/// reports the pending group instead, which is what Node reports for a single
/// write of any length.
///
/// The predicate is narrow on purpose: it accepts the `lastChar` element of a
/// `group_encodings` row for a *group* encoding, and only when the row's
/// chunk size actually split the bytes. A wrong `lastChar` for a
/// single-write row, or any divergence in the text, the counts, or the other
/// encodings, is still a failure.
fn is_accepted_divergence(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("group_encodings.") else {
        return false;
    };
    let Some((encoding, tail)) = rest.split_once('.') else {
        return false;
    };
    if encoding != "base64" && encoding != "base64url" {
        return false;
    }
    // The row key is `<length>/<chunk size>`, and the row is
    // `[text, lastNeed, lastTotal, lastChar, end()]`, so the path under test
    // is `…/<length>/<size>/3` for a length mismatch and `…/<length>/<size>/3/<i>`
    // for one of the four window bytes.
    let parts: Vec<&str> = tail.split('/').collect();
    let (length, size, element) = match parts.as_slice() {
        [length, size, element, ..] => (*length, *size, *element),
        _ => return false,
    };
    if parts.len() > 4 {
        return false;
    }
    element == "3" && length.parse::<usize>().ok() != size.parse::<usize>().ok()
}

#[test]
fn string_decoder_matches_node_on_every_recorded_case() {
    let expected: Value = serde_json::from_str(include_str!("fixtures/sd_node.json"))
        .expect("the recorded Node baseline parses");

    let probe_body = include_str!("fixtures/sd_probe.mjs");
    let source = format!(
        r#"
        {probe_body}

        export default function (pi) {{
            pi.registerTool({{
                name: "sd_diff",
                label: "string_decoder differential",
                description: "runs the node:string_decoder differential probe",
                parameters: {{ type: "object", properties: {{}} }},
                execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
                    content: [{{ type: "text", text: "ok" }}],
                    details: __pi_sd_differential(),
                }}),
            }});
        }}
        "#
    );

    let got = rt().block_on(probe("sd_diff", &source));
    let mut all = Vec::new();
    collect_differences(&expected, &got, "", &mut all);
    // The accepted divergence is a standing, documented difference, not a
    // growing list: if it stops being one, that is a failure too, because the
    // reason it is documented no longer holds.
    let (accepted, differences): (Vec<_>, Vec<_>) = all
        .into_iter()
        .partition(|(path, _, _)| is_accepted_divergence(path));
    assert!(
        !accepted.is_empty(),
        "the base64 `lastChar` divergence this test documents no longer occurs; \
         re-measure Node and either narrow the predicate or drop it"
    );
    assert!(
        differences.is_empty(),
        "node:string_decoder diverges from Node at {} path(s):\n{}",
        differences.len(),
        differences
            .iter()
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn the_baseline_is_not_trivially_empty() {
    // A differential against a fixture that recorded nothing would pass for
    // any implementation, including a stub. These are the counts the probe
    // is supposed to produce, so a fixture that silently stops covering
    // something is a test failure rather than a vacuous pass.
    let expected: Value = serde_json::from_str(include_str!("fixtures/sd_node.json"))
        .expect("the recorded Node baseline parses");
    let object = expected.as_object().expect("the baseline is an object");

    // Every one of the 128 lead bytes, each recording what was written and
    // how many bytes are still needed.
    assert_eq!(
        object["lead_table"].as_object().map(|o| o.len()),
        Some(128),
        "the hold table must cover 0x80..0xFF"
    );
    // 7 samples x 8 chunk sizes.
    let roundtrips = object
        .keys()
        .filter(|k| k.starts_with("roundtrip/"))
        .count();
    assert_eq!(roundtrips, 56, "roundtrip cases: {roundtrips}");
    // And the cases that actually exercise a split character.
    assert!(
        !object["truncation"]
            .as_array()
            .expect("truncation")
            .is_empty(),
        "truncation cases must be recorded"
    );
    assert!(
        !object["completed_invalid"]
            .as_array()
            .expect("completed_invalid")
            .is_empty(),
        "invalid-sequence cases must be recorded"
    );

    // The group renderings: 3 encodings x 10 lengths x 5 chunk sizes. These
    // are the rows that caught base64 being a *streaming* renderer rather
    // than a per-write one, so their absence has to be a failure.
    let groups = object["group_encodings"]
        .as_object()
        .expect("group_encodings is an object");
    assert_eq!(groups.len(), 3, "base64 / base64url / hex");
    for (encoding, rows) in groups {
        assert_eq!(
            rows.as_object().map(|o| o.len()),
            Some(50),
            "{encoding} rows: 10 lengths x 5 chunk sizes"
        );
    }

    // The sticky-window, string-passthrough, `end()` argument and `text()`
    // cases. Each is a behaviour the shim got wrong, so each has to stay in
    // the fixture or the fix stops being checked.
    for section in [
        "last_char_sticky",
        "utf16le_window",
        "string_passthrough",
        "end_arguments",
        "text_method",
    ] {
        assert!(
            !object[section].as_array().expect(section).is_empty(),
            "`{section}` cases must be recorded"
        );
    }
}

#[test]
fn a_completed_invalid_sequence_decodes_identically_however_it_was_chunked() {
    // The invariant the corpus depends on, stated directly rather than only
    // through the recorded values: chunk boundaries must not be able to
    // change the decoded text. If holding back the wrong number of bytes,
    // or flushing at the wrong time, this is what breaks.
    let probe_body = include_str!("fixtures/sd_probe.mjs");
    let source = format!(
        r#"
        {probe_body}

        export default function (pi) {{
            pi.registerTool({{
                name: "sd_stable",
                label: "chunk-invariance",
                description: "chunk boundaries must not change the text",
                parameters: {{ type: "object", properties: {{}} }},
                execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => {{
                    const enc = new TextEncoder();
                    const text = "aé→🌍👨‍👩‍👧日\\u0301x\\n".repeat(200);
                    const raw = enc.encode(text);
                    const mismatches = [];
                    for (let size = 1; size <= 64; size++) {{
                        const d = new StringDecoder("utf8");
                        let acc = "";
                        for (let i = 0; i < raw.length; i += size) {{
                            acc += d.write(raw.subarray(i, i + size));
                        }}
                        acc += d.end();
                        if (acc !== text) mismatches.push(size);
                    }}
                    return {{
                        content: [{{ type: "text", text: "ok" }}],
                        details: {{ mismatches: mismatches, expected: text.length }},
                    }};
                }},
            }});
        }}
        "#
    );

    // The text is long enough that a decoder holding no bytes back at all
    // would still *look* right on the ASCII prefix: it needs an astral
    // character (4 bytes) and a combining mark to fail.
    let details = rt().block_on(probe("sd_stable", &source));
    let mismatches = details["mismatches"]
        .as_array()
        .expect("mismatches is an array");
    assert!(
        mismatches.is_empty(),
        "these chunk sizes produced different text than a single write would: {mismatches:?}"
    );
}
