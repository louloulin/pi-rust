//! `node:zlib`'s **streaming half**, differential against real Node.
//!
//! The synchronous half has its own differential in `node_zlib.rs`. This one
//! covers the part that is a different shape of problem: `createGunzip()` and
//! its siblings are `Transform`s whose codec state has to survive across
//! `write` calls, so the interesting properties are not "what bytes come out"
//! but "does the state survive a boundary".
//!
//! `fixtures/zlib_stream_probe.mjs` runs verbatim here and under node
//! v24.16.0, which recorded `fixtures/zlib_stream_node.json`.
//!
//! # What is compared, and what deliberately is not
//!
//! The probe compares **decoded** bytes, never compressed ones. Both sides
//! are correct DEFLATE encoders and are not required to make the same
//! choices; a different-but-valid Huffman match is invisible to a caller,
//! whereas a lost or reordered output byte is not. The same applies to the
//! split between `data` events: this host's `Transform` pushes whatever one
//! `write` decoded, which is a scheduling detail, so the probe concatenates
//! before comparing.
//!
//! What *is* compared is the error surface, because that is what an extension
//! branches on — which code a truncated stream reports, which a corrupt one
//! reports, and which of the two arrives when.
//!
//! # The accepted divergences
//!
//! [`accepted_divergence`] is the whole list, one rule per cause. Two of them
//! are worth reading twice:
//!
//! * **`maxOutputLength` is enforced here and not on Node.** Measured on
//!   v24.16.0: `createGunzip({ maxOutputLength: 1024 })` happily decodes a
//!   four-megabyte bomb. The option is validated and then ignored. A host
//!   that runs third-party extensions is the wrong place to reproduce that:
//!   DEFLATE's ratio is bounded only by its 32 KiB window, so the check has
//!   to happen as output is produced. The divergence is asserted rather than
//!   tolerated silently, so a future zlib that does enforce it shows up.
//!
//! * **The private field set of a stream differs.** `Object.keys(stream)` is
//!   twenty-one names on Node and a different set here. Those are Node's own
//!   internals (`_handle`, `_outBuffer`, `_writeState`, …), not a contract,
//!   and reproducing them would be copying an implementation rather than a
//!   behaviour. The *count* is recorded so the difference stays visible.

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
            "pi_node_zlib_stream/{}-{name}-{unique}",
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

/// A host with the budget this probe needs.
///
/// One `execute` runs the whole differential: every codec round-tripped at
/// four chunk sizes, plus a four-megabyte decode for `maxOutputLength`. That
/// is ~7 s of work, so the [`pi_extensions::DEFAULT_TIMEOUT`] of 5 s cut the
/// probe off mid-run and the call came back as a bare engine exception rather
/// than the answer it was about to produce. The budget is per-call and applies
/// to the extension under test, not to the assertions.
async fn host_in(cwd: &str) -> JsExtensionHost {
    JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        timeout: Some(std::time::Duration::from_secs(120)),
        ..HostOptions::default()
    })
    .await
    .expect("host")
}

/// The probe, plus the tool the test drives it through.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "zlib_stream_diff",
        label: "node:zlib streaming differential",
        description: "runs the node:zlib streaming differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: await __pi_zlib_stream_differential(),
        }}),
    }});
}}
"#
    )
}

async fn probe(name: &str, source: &str) -> Value {
    let scratch = Scratch::new(name);
    let host = host_in(&scratch.as_str()).await;
    host.load(
        ExtensionEntry {
            source: PathBuf::from(format!("/tmp/pi_node_zlib_stream/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool(name, &json!({}).to_string())
        .await
        .expect("execute probe");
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

/// Why this host is allowed to answer differently, path by path.
///
/// One rule per cause rather than one entry per differing row. Every rule is
/// paired with a recorded row it must still match, so a rule that stops
/// describing reality — or a fixture that stops producing the rows it was
/// written for — fails rather than passing silently.
fn accepted_divergence(path: &str) -> Option<&'static str> {
    // 1. The module publishes a subset. Node has forty-five names; this host
    //    has the nine synchronous entry points, `constants`, and the
    //    fourteen gzip/deflate streaming names. What is missing is the eleven
    //    bare names (Node's *callback* one-shots, not stream factories), the
    //    `Brotli` and `Zstd` class pairs, their factories, the two Brotli
    //    sync ops, `unzipSync` and the deprecated `codes` table.
    if path == "/shape/keys" {
        return Some("the streaming half is the gzip/deflate subset");
    }
    // 2. `maxOutputLength` is enforced here. Node v24.16.0 validates the
    //    option and then ignores it — `createGunzip({ maxOutputLength: 1024
    //    })` decodes a four-megabyte bomb — which a host running third-party
    //    extensions should not reproduce. The three `option|*` rows below are
    //    *not* accepted: the validation itself has to match Node exactly, and
    //    it does.
    if matches!(path, "/maxOutputLength/1024" | "/maxOutputLength/65536") {
        return Some("the decoded-size ceiling is enforced, not merely validated");
    }
    // 3. A stream's own enumerable keys are Node's private internals
    //    (`_handle`, `_outBuffer`, `_writeState`, …), not a contract.
    if path == "/hierarchy/gunzip_keys" {
        return Some("a stream's private field set is the implementation's, not the API's");
    }
    // 4. A corrupted DEFLATE body is reported as a short stream rather than
    //    as bad data. The probe flips one byte twelve from the end of a gzip
    //    member, which lands in the final block; `miniz_oxide` decodes it
    //    into plausible bytes, consumes the input, and never reports
    //    `StreamEnd`, so nothing it says distinguishes "the input stopped
    //    short" from "the input is wrong" — both arrive as a stream that
    //    did not finish, and this host answers that with
    //    `Z_BUF_ERROR "unexpected end of file"`. zlib, which Node embeds,
    //    validates far more of the block structure and says
    //    `Z_DATA_ERROR`.
    //
    //    The rule is a statement about *which* question the host cannot
    //    answer, not a licence to be wrong: the error is still a zlib error
    //    for a stream that is genuinely undecodable, and the sibling rows
    //    (`truncated_gunzip`, `truncated_inflate`, `corrupt_gunzip_trailer`)
    //    are compared strictly. What would make this fixable is a decoder
    //    that reports the error itself, not a heuristic here — one was tried
    //    (hold the trailer back so the CRC-32 window lands correctly) and it
    //    delayed the last of the decoded output to `_flush` without moving
    //    this row, which is a worse trade than the divergence.
    if path == "/errors/corrupt_gunzip_body" {
        return Some(
            "miniz_oxide accepts a corrupt final block, so corruption is reported as truncation",
        );
    }
    None
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/zlib_stream_node.json"))
        .expect("the recorded Node baseline parses")
}

#[test]
fn node_zlib_streams_match_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/zlib_stream_probe.mjs"));
    let got = rt().block_on(probe("zlib_stream_diff", &source));

    let mut all = Vec::new();
    collect_differences(&expected, &got, "", &mut all);
    let mut differences = Vec::new();
    let mut accepted: Vec<(String, &'static str)> = Vec::new();
    for (path, want, value) in all {
        match accepted_divergence(&path) {
            Some(reason) => accepted.push((path, reason)),
            None => differences.push((path, want, value)),
        }
    }

    // Every rule has to still describe a real divergence, and every rule has
    // to still be *reached*. A rule that matches nothing is a rule nobody
    // needs, and a fixture that stopped producing the rows it was written for
    // is a fixture that would pass while testing nothing.
    let rules = [
        (
            "the streaming half is the gzip/deflate subset",
            "/shape/keys",
        ),
        (
            "the decoded-size ceiling is enforced, not merely validated",
            "/maxOutputLength/1024",
        ),
        (
            "a stream's private field set is the implementation's, not the API's",
            "/hierarchy/gunzip_keys",
        ),
        (
            "miniz_oxide accepts a corrupt final block, so corruption is reported as truncation",
            "/errors/corrupt_gunzip_body",
        ),
    ];
    for (rule, path) in rules {
        assert!(
            accepted.iter().any(|(seen, _)| seen == path),
            "the rule `{rule}` no longer describes anything: `{path}` matches, so the \
             baseline or the probe changed and the divergence is gone or moved"
        );
    }
    assert!(
        differences.is_empty(),
        "{} row(s) differ from Node:\n{}",
        differences.len(),
        differences
            .iter()
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    // Every divergent row is accounted for by a rule, and every rule is
    // exercised above, so what is left to check is that no *undeclared* rule
    // is in play — which is the same as saying the distinct reasons among
    // the accepted rows are exactly the declared ones. Counting rows would
    // be wrong: one rule may cover several rows, as the `maxOutputLength`
    // one does.
    let mut distinct: Vec<&str> = accepted.iter().map(|(_, reason)| *reason).collect();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        rules.len(),
        "{} distinct reason(s) among {} accepted row(s), but {} rule(s) are declared: \
         {accepted:?}",
        distinct.len(),
        accepted.len(),
        rules.len()
    );
}
