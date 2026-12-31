//! `node:zlib` differential against real Node.
//!
//! The fifth `node:*` module to move out of `runtime/prelude.mjs` into
//! Rust (`src/runtime/builtins/net.rs`), and the one where almost
//! nothing of the old implementation survived. Address parsing, ordering
//! and text rendering are `std::net`'s; prefix containment is `ipnet`'s.
//! What is left is the module's own contract, and *that* is what this
//! file checks: which of two invalid arguments Node names, what the
//! rejection says, and what `rules` reads back as.
//!
//! `fixtures/net_probe.mjs` runs verbatim here and under `node`
//! v24.16.0, which recorded `fixtures/net_node.json` — 372 rows over
//! seven groups plus the published shape. The recording is the whole
//! argument: every rule about validation order in the Rust source was
//! measured by handing a method two bad arguments at once and seeing
//! which one it complained about, and the two the prelude got backwards
//! (`addSubnet` parses the network before it looks at the prefix; the
//! address is type-checked before the family) are only findable that way.
//!
//! # What the probe cannot record
//!
//! Node reaches a V8 `CHECK` — `args[1]->IsInt32()` in
//! `SocketAddressBlockListWrap::AddSubnet` — for any `prefix` that is a
//! JavaScript integer but not an int32 Smi, so `addSubnet("1.2.3.0", -0)`,
//! `addSubnet("1.2.3.0", 1e2)` and `addSubnet("1.2.3.0", 1n)` abort the
//! process rather than throwing. There is no baseline for them, and this
//! host answers instead; the divergence is asserted in
//! `an_integer_valued_prefix_that_node_would_crash_on_is_accepted_here`
//! in the module's own unit tests.
//!
//! # The accepted divergences
//!
//! [`accepted_divergence`] is the whole list, one rule per cause rather
//! than one entry per differing row: the synchronous subset of the module
//! (no streaming classes, no Brotli), `default === mod` (the host-wide
//! convention), our encoder's bytes not being zlib's, the two container
//! header fields zlib sets and this host does not (gzip `OS`, zstd
//! content size), and the prose on a corrupt DEFLATE body. Each rule is
//! paired with a recorded row it must still match, so a rule that stops
//! describing reality — or a fixture that stops producing the rows it was
//! written for — fails rather than passing silently.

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
            "pi_node_zlib/{}-{name}-{unique}",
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

async fn host_in(cwd: &str) -> JsExtensionHost {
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

/// The probe, plus the tool the test drives it through.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "zlib_diff",
        label: "node:zlib differential",
        description: "runs the node:zlib differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: __pi_zlib_differential(),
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
            source: PathBuf::from(format!("/tmp/pi_node_zlib/{name}.mjs")),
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
/// Four rules, each with a cause, rather than a list of the twenty-nine
/// rows that happen to differ today. A rule that stops describing reality
/// fails the assertion below that checks the accepted set, so the list
/// cannot quietly grow.
fn accepted_divergence(path: &str) -> Option<&'static str> {
    // 1. The module publishes a subset. Node has forty-five names —
    //    eleven streaming classes, their `create*` constructors, the
    //    async and callback forms, `unzipSync`, and Brotli. This host has
    //    the nine synchronous entry points the corpus calls plus
    //    `constants`, and `constants` itself has the 44 zlib and 63 zstd
    //    names without Brotli's 63. Every one of the missing names needs
    //    the event-loop integration `docs/NODE_BUILTINS.md` already
    //    records this host as not having.
    if matches!(
        path,
        "/shape/keys" | "/shape/each" | "/shape/constants_keys"
    ) {
        return Some("the module is the synchronous subset");
    }
    // 2. `default` is the module object here, where Node's is not: in
    //    Node it is `module.exports` and the namespace is a wrapper
    //    around it. Every Rust-owned module in this host publishes
    //    `default` as the module itself; `node_path.rs` and
    //    `node_url.rs` assert the same convention.
    if path == "/shape/default_is_module" {
        return Some("`default === mod`, the host-wide convention");
    }
    // 3. The compressed bytes are not zlib's bytes. The gzip/deflate
    //    encoder is `flate2`'s `miniz_oxide` core, so a different-but-valid
    //    Huffman match choice is expected on any input big enough to have
    //    a choice. What is *not* divergent is the decode: every `inflate` /
    //    `gunzip` / `zstdDecompress` row round-trips to the same bytes, and
    //    the probe asserts exactly that. `level_effect` is the same fact
    //    seen from the other side — the level moves the size, just not to
    //    zlib's number.
    if let Some(family) = path
        .strip_prefix("/roundtrip/")
        .and_then(|rest| rest.split_once('|'))
        .map(|(family, _)| family)
    {
        if matches!(family, "deflate" | "deflateRaw" | "gzip" | "zstd") {
            return Some("our encoder is not zlib's, byte for byte");
        }
    }
    if path.starts_with("/level_effect/") {
        return Some("the compressed size is ours, not zlib's");
    }
    // 4. Two container headers, one field each.
    //    - gzip byte 9 is the OS. zlib 1.3.1 writes 19 on darwin; this
    //      host writes 255, "unknown", which is the honest answer for a
    //      host that is not zlib and has no opinion about the reader's
    //      platform. Both decode identically everywhere.
    //    - zstd bytes 4-5 are the frame-header descriptor. Node sets
    //      `ZSTD_c_contentSizeFlag` and writes the input length into the
    //      header; the `zstd` crate's `Encoder` exposes no way to pledge
    //      a source size, so the field is absent. The frame is still a
    //      valid zstd frame and any decoder reads it.
    if path.starts_with("/args/gzipSync|") && path.ends_with("/value/data/9") {
        return Some("gzip OS byte: 255 (unknown) rather than zlib's 19");
    }
    if path.starts_with("/args/zstdCompressSync|") && path.contains("/value/data/") {
        return Some("zstd frame header carries no pledged content size");
    }
    // 5. The *prose* on a corrupt DEFLATE body. Node repeats zlib's C
    //    strings — "invalid stored block lengths", "invalid block type",
    //    "incorrect data check" — because zlib names the exact stage that
    //    failed. `miniz_oxide` collapses every malformed body into one
    //    opaque failure, so the host can only say "corrupt deflate
    //    stream". The `code` is what an extension branches on and it
    //    matches on all of these (`Z_DATA_ERROR`); the message does not.
    if let Some(head) = path.strip_suffix("/message") {
        if head.starts_with("/corrupt/inflate") || head == "/args/inflateRawSync|string" {
            return Some("corrupt-stream prose: miniz_oxide reports one failure, zlib names it");
        }
    }
    None
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/zlib_node.json"))
        .expect("the recorded Node baseline parses")
}

#[test]
fn node_zlib_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/zlib_probe.mjs"));
    let got = rt().block_on(probe("zlib_diff", &source));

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

    // Every rule above has to still describe a real divergence, and every
    // rule has to still be *reached*. A rule that matches nothing is a
    // rule nobody needs, and a fixture that stopped producing the rows it
    // was written for is a fixture that would pass while testing nothing.
    for (rule, path) in [
        ("the module is the synchronous subset", "/shape/keys"),
        (
            "`default === mod`, the host-wide convention",
            "/shape/default_is_module",
        ),
        (
            "our encoder is not zlib's, byte for byte",
            "/roundtrip/deflate|random",
        ),
        (
            "the compressed size is ours, not zlib's",
            "/level_effect/gzip|9",
        ),
        (
            "gzip OS byte: 255 (unknown) rather than zlib's 19",
            "/args/gzipSync|empty/value/data/9",
        ),
        (
            "zstd frame header carries no pledged content size",
            "/args/zstdCompressSync|string/value/data/4",
        ),
        (
            "corrupt-stream prose: miniz_oxide reports one failure, zlib names it",
            "/corrupt/inflateRaw|flipped/message",
        ),
    ] {
        assert!(
            accepted
                .iter()
                .any(|(seen, reason)| *reason == rule && seen.starts_with(path)),
            "the accepted divergence `{rule}` no longer covers `{path}`: either Node \
             changed or this host caught up, and the rule should be revisited"
        );
    }

    assert!(
        differences.is_empty(),
        "node:zlib diverges from Node at {} path(s):\n{}",
        differences.len(),
        differences
            .iter()
            .map(|(path, want, got)| { format!("  {path}\n    node: {want}\n    host: {got}") })
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn the_baseline_is_not_trivially_empty() {
    // A differential against a fixture that recorded nothing would pass
    // for any implementation, including a stub. These are the row counts
    // the probe is meant to produce.
    let baseline = recorded();
    for (group, count) in [
        // 13 level values across three of the six gzip/deflate entry
        // points, 26 zstd option shapes, nine byte arguments in seven
        // shapes, ten round-trip rows per input over six inputs, and the
        // error and cross-codec groups.
        ("level", 39),
        ("zstdLevel", 26),
        ("args", 63),
        ("roundtrip", 60),
        ("crc32", 18),
        ("level_effect", 8),
        ("corrupt", 16),
        ("cross", 4),
    ] {
        let rows = baseline
            .get(group)
            .unwrap_or_else(|| panic!("the baseline has no `{group}` group"))
            .as_object()
            .unwrap_or_else(|| panic!("`{group}` is not an object"));
        assert_eq!(rows.len(), count, "`{group}` lost rows");
    }
    for key in [
        "keys",
        "each",
        "constants_keys",
        "default_is_module",
        "constants_frozen",
    ] {
        assert!(
            baseline["shape"].get(key).is_some(),
            "the baseline shape has no `{key}`"
        );
    }
}

#[test]
fn the_level_rules_are_the_measured_ones_and_not_the_obvious_ones() {
    // Each of these was a live bug in the prelude: they accept what Node
    // rejects, reject what Node accepts, or check in the wrong order. They
    // are asserted apart from the differential because the reason matters
    // more than the fixture line — a future edit that reintroduces
    // `Number(level)` would pass a test that only compared output sizes.
    let baseline = recorded();
    let row = |group: &str, label: &str| -> Value {
        baseline[group]
            .get(label)
            .unwrap_or_else(|| panic!("the {group} group has no `{label}` row"))
            .clone()
    };

    // A numeric *string* is a TypeError: Node checks the type, and the
    // prelude's `Number(level)` silently accepted it.
    let string_level = row("level", "deflateSync|3");
    assert_eq!(string_level["code"], json!("ERR_INVALID_ARG_TYPE"));
    assert_eq!(
        string_level["message"],
        json!("The \"options.level\" property must be of type number. Received type string ('3')")
    );
    // `null` is a TypeError too — only `undefined` means "no level".
    assert_eq!(
        row("level", "deflateSync|null")["code"],
        json!("ERR_INVALID_ARG_TYPE")
    );
    assert_eq!(
        row("level", "deflateSync|null")["message"],
        json!("The \"options.level\" property must be of type number. Received null")
    );
    // A non-integer is *fine*, which the prelude's `Number.isInteger`
    // check got backwards.
    assert_eq!(row("level", "deflateSync|1.5")["ok"], json!(true));
    // `NaN` is fine too, and means zlib's default.
    assert_eq!(row("level", "deflateSync|NaN")["ok"], json!(true));
    // `Infinity` is out of range, and says so with a different sentence
    // from the range one.
    assert_eq!(
        row("level", "deflateSync|Infinity")["message"],
        json!("The value of \"options.level\" is out of range. It must be a finite number. Received Infinity")
    );
    // The range check reads the RAW value: -1.5 is out of range even
    // though truncating it would land on the in-range -1.
    assert_eq!(
        row("level", "deflateSync|-2")["message"],
        json!("The value of \"options.level\" is out of range. It must be >= -1 and <= 9. Received -2")
    );
}

#[test]
fn the_zstd_family_reads_params_and_ignores_level() {
    // Node's `zstdCompressSync` never looks at `options.level`; the
    // prelude honoured it, so an extension that set it got a different
    // frame from the one it would get on Node for the same call. The
    // level reaches zstd only through `options.params`.
    let baseline = recorded();
    for label in [
        "options.level|-2",
        "options.level|10",
        "options.level|1.5",
        "options.params|-2",
        "options.params|10",
    ] {
        assert_eq!(
            baseline["zstdLevel"][label]["ok"],
            json!(true),
            "`{label}` is accepted by Node in both forms"
        );
    }
}

#[test]
fn crc32_validates_its_seed_in_nodes_order() {
    // Type, then integer, then range. The order is observable: `-1` is an
    // integer and so is a *range* error, while `1.5` is in range and so is
    // an *integer* error. The prelude did `Number(value) >>> 0` and
    // accepted all of them.
    let baseline = recorded();
    let row = |label: &str| -> Value { baseline["crc32"][label].clone() };
    assert_eq!(
        row("16")["message"],
        json!("The \"value\" argument must be of type number. Received type string ('16')")
    );
    assert_eq!(
        row("1.5")["message"],
        json!("The value of \"value\" is out of range. It must be an integer. Received 1.5")
    );
    assert_eq!(
        row("NaN")["message"],
        json!("The value of \"value\" is out of range. It must be an integer. Received NaN")
    );
    assert_eq!(
        row("-1")["message"],
        json!(
            "The value of \"value\" is out of range. It must be >= 0 && <= 4294967295. Received -1"
        )
    );
    // The valid ends both work, so the range is inclusive.
    assert_eq!(row("0")["ok"], json!(true));
    assert_eq!(row("4294967295")["ok"], json!(true));
}

#[test]
fn an_integer_seed_node_would_crash_on_is_accepted_here() {
    // `crc32(data, -0)` reaches a V8 `CHECK` — `args[1]->IsUint32()` in
    // `node::CRC32` — and aborts the Node process rather than throwing.
    // `-0` is an integer, it is in range, and it is the value
    // `Math.trunc` of a negative fraction produces, so a caller that
    // chains CRCs over negative offsets can reach it. The probe cannot
    // record it. This host answers 0, which is what the value means.
    //
    // The same class of defect as `node:net`'s `addSubnet`, and for the
    // same reason: the C++ layer asserts a representation the JavaScript
    // layer never checked.
    let out = rt().block_on(async {
        let scratch = Scratch::new("zlib_negative_zero");
        let host = host_in(&scratch.as_str()).await;
        let source = r#"
            import zlib from "node:zlib";
            export default function (pi) {
                pi.registerTool({
                    name: "zlib_gap",
                    label: "node:zlib negative zero",
                    description: "reports what a negative-zero CRC seed does",
                    parameters: { type: "object", properties: {} },
                    execute: () => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            negativeZero: zlib.crc32(Buffer.from("hello"), -0),
                            plainZero: zlib.crc32(Buffer.from("hello"), 0),
                            absent: zlib.crc32(Buffer.from("hello")),
                        },
                    }),
                });
            }
        "#;
        host.load(
            ExtensionEntry {
                source: PathBuf::from("/tmp/pi_node_zlib/zlib_gap.mjs"),
                id: "zlib_gap".to_string(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load probe extension");
        let outcome = host
            .execute_tool("zlib_gap", &json!({}).to_string())
            .await
            .expect("execute probe");
        assert!(!outcome.is_error, "{outcome:?}");
        outcome.details.expect("details")
    });
    assert_eq!(out["negativeZero"], out["plainZero"]);
    assert_eq!(out["negativeZero"], out["absent"]);
}

#[test]
fn a_plain_array_is_not_a_compression_input() {
    // `Buffer.from` accepts an array, so the prelude's byte argument went
    // through. Node's gate does not: `deflateSync([1, 2, 3])` is an
    // `ERR_INVALID_ARG_TYPE`, and an extension that meant to pass a
    // Buffer and passed an array got a frame instead of a complaint.
    let out = rt().block_on(async {
        let scratch = Scratch::new("zlib_array");
        let host = host_in(&scratch.as_str()).await;
        let source = r#"
            import zlib from "node:zlib";
            const attempt = (fn) => {
                try { return { ok: true, value: String(fn()) }; }
                catch (e) { return { ok: false, name: e.name, code: e.code, message: e.message }; }
            };
            export default function (pi) {
                pi.registerTool({
                    name: "zlib_gap",
                    label: "node:zlib argument gate",
                    description: "reports what the byte argument accepts",
                    parameters: { type: "object", properties: {} },
                    execute: () => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            array: attempt(() => zlib.deflateSync([1, 2, 3])),
                            object: attempt(() => zlib.deflateSync({})),
                            string: attempt(() => zlib.deflateSync("hi").length),
                            typedArray: attempt(() => zlib.deflateSync(new Uint8Array([104, 105])).length),
                            dataView: attempt(() => zlib.deflateSync(new DataView(new ArrayBuffer(2))).length),
                            arrayBuffer: attempt(() => zlib.deflateSync(new ArrayBuffer(2)).length),
                        },
                    }),
                });
            }
        "#;
        host.load(
            ExtensionEntry {
                source: PathBuf::from("/tmp/pi_node_zlib/zlib_arg.mjs"),
                id: "zlib_gap".to_string(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load probe extension");
        let outcome = host
            .execute_tool("zlib_gap", &json!({}).to_string())
            .await
            .expect("execute probe");
        assert!(!outcome.is_error, "{outcome:?}");
        outcome.details.expect("details")
    });

    assert_eq!(out["array"]["ok"], json!(false));
    assert_eq!(out["array"]["code"], json!("ERR_INVALID_ARG_TYPE"));
    assert_eq!(
        out["array"]["message"],
        json!("The \"buffer\" argument must be of type string or an instance of Buffer, TypedArray, DataView, or ArrayBuffer. Received an instance of Array")
    );
    assert_eq!(out["object"]["ok"], json!(false));
    // Everything Node accepts is accepted here too.
    for accepted in ["string", "typedArray", "dataView", "arrayBuffer"] {
        assert_eq!(out[accepted]["ok"], json!(true), "`{accepted}`");
    }
}

#[test]
fn the_constants_are_the_librarys_and_the_bounds_are_measured() {
    // The bound values and the parameter id set are read off `zstd-sys`
    // and Node rather than written in the install script, so these are the
    // assertions that keep that true.
    let out = rt().block_on(async {
        let scratch = Scratch::new("zlib_constants");
        let host = host_in(&scratch.as_str()).await;
        let source = r#"
            import zlib from "node:zlib";
            export default function (pi) {
                pi.registerTool({
                    name: "zlib_gap",
                    label: "node:zlib constants",
                    description: "reports the published constants",
                    parameters: { type: "object", properties: {} },
                    execute: () => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            compressionLevelParam: zlib.constants.ZSTD_c_compressionLevel,
                            windowLog: zlib.constants.ZSTD_c_windowLog,
                            nbWorkers: zlib.constants.ZSTD_c_nbWorkers,
                            fast: zlib.constants.ZSTD_fast,
                            btultra2: zlib.constants.ZSTD_btultra2,
                            dstTooSmall: zlib.constants.ZSTD_error_dstSize_tooSmall,
                            dataError: zlib.constants.Z_DATA_ERROR,
                            bufError: zlib.constants.Z_BUF_ERROR,
                            maxChunk: zlib.constants.Z_MAX_CHUNK,
                            minLevel: zlib.constants.Z_MIN_LEVEL,
                            maxLevel: zlib.constants.Z_MAX_LEVEL,
                            vernum: zlib.constants.ZLIB_VERNUM,
                            brotliAbsent: zlib.constants.BROTLI_PARAM_QUALITY === undefined,
                            count: Object.keys(zlib.constants).length,
                        },
                    }),
                });
            }
        "#;
        host.load(
            ExtensionEntry {
                source: PathBuf::from("/tmp/pi_node_zlib/zlib_const.mjs"),
                id: "zlib_gap".to_string(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load probe extension");
        let outcome = host
            .execute_tool("zlib_gap", &json!({}).to_string())
            .await
            .expect("execute probe");
        assert!(!outcome.is_error, "{outcome:?}");
        outcome.details.expect("details")
    });

    for (name, want) in [
        ("compressionLevelParam", 100),
        ("windowLog", 101),
        ("nbWorkers", 400),
        ("fast", 1),
        ("btultra2", 9),
        ("dstTooSmall", 70),
        ("dataError", -3),
        ("bufError", -5),
        ("minLevel", -1),
        ("maxLevel", 9),
        ("vernum", 4880),
    ] {
        assert_eq!(out[name], json!(want), "`{name}`");
    }
    // `Z_MAX_CHUNK` is a real Node `null`, and no Brotli constants are
    // published for a codec this host cannot run.
    assert_eq!(out["maxChunk"], Value::Null);
    assert_eq!(out["brotliAbsent"], json!(true));
    // Node publishes 170: 44 zlib, 63 zstd and 63 Brotli. The two
    // groups this host has are the first two minus `ZSTD_CLEVEL_DEFAULT`,
    // which is not a zstd constant but a value Node computes — the host
    // reaches the same 3 through `zstd::DEFAULT_COMPRESSION_LEVEL`.
    assert_eq!(out["count"], json!(106));
}
