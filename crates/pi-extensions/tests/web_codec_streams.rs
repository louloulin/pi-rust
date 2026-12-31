//! The Web Streams codec classes — `CompressionStream` /
//! `DecompressionStream` (W4) and `TextEncoderStream` / `TextDecoderStream`.
//!
//! They share one harness because they share one contract: each is a
//! `TransformStream` subclass over a codec that already exists
//! (`node:zlib`'s handles, `TextEncoder` / `TextDecoder`), and each is
//! only correct if it streams rather than buffers.
//!
//! Upstream extensions compress a request body before it leaves the
//! process (`pipeThrough(new CompressionStream("gzip"))` is the shape both
//! the Hono SSE adapter and the MCP transport reach for), so the classes
//! have to be *streams*: a version that buffered the whole body and
//! compressed once at `close()` would pass a round-trip test and still hang
//! a reader that wants the first bytes early.
//!
//! These tests drive the real host (`JsExtensionHost::load` +
//! `execute_tool`), so the fragment, the four `host_zlib_stream_*` imports
//! and the Rust codec registry are all covered end to end. The round trip
//! alone would only prove self-consistency, so the compressed bytes are
//! cross-checked against `node:zlib`'s `gzipSync` — the container has to be
//! the one another process can read, not merely the one this host can.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// A unique scratch directory, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_codec_streams/{}-{name}-{unique}",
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

/// Run one probe extension in a scratch cwd and return its `details`.
fn probe(name: &str, source: &str) -> serde_json::Value {
    rt().block_on(async {
        let scratch = Scratch::new(name);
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
        .expect("host");
        host.load(
            entry_at(name, &format!("/tmp/pi_codec_streams/{name}.mjs")),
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
    })
}

/// The JS half every probe shares: a byte collector, a hex encoder, and the
/// `pipe` helper that writes the chunks and reads the output *concurrently*
/// — sequentially awaiting a write with nobody reading parks on the
/// readable's backpressure, which is the property that makes this a stream
/// and not a buffer.
const PRELUDE: &str = r#"
    async function collect(readable) {
        const reader = readable.getReader();
        const parts = [];
        for (;;) {
            const { value, done } = await reader.read();
            if (done) break;
            parts.push(value);
        }
        let length = 0;
        for (const part of parts) length += part.length;
        const out = new Uint8Array(length);
        let offset = 0;
        for (const part of parts) {
            out.set(part, offset);
            offset += part.length;
        }
        return out;
    }

    function hex(bytes) {
        let out = "";
        for (const byte of bytes) out += byte.toString(16).padStart(2, "0");
        return out;
    }

    /// The `{content, details}` envelope a tool has to return.
    function ok(details) {
        return { content: [{ type: "text", text: "ok" }], details };
    }

    /** The same, for a stream of strings — `collect` coerces, which is
     *  right for bytes and wrong for text. */
    async function pipeText(stream, chunks) {
        const writing = (async () => {
            const writer = stream.writable.getWriter();
            for (const chunk of chunks) await writer.write(chunk);
            await writer.close();
        })();
        const reading = (async () => {
            const reader = stream.readable.getReader();
            const parts = [];
            for (;;) {
                const { value, done } = await reader.read();
                if (done) break;
                parts.push(value);
            }
            return parts;
        })();
        const [parts] = await Promise.all([reading, writing]);
        return parts;
    }

    async function pipe(stream, chunks) {
        const writing = (async () => {
            const writer = stream.writable.getWriter();
            for (const chunk of chunks) await writer.write(chunk);
            await writer.close();
        })();
        const reading = collect(stream.readable);
        const [bytes] = await Promise.all([reading, writing]);
        return bytes;
    }
"#;

/// The compressed bytes must be the container `node:zlib` writes: another
/// process has to be able to read what this host produced.
#[test]
fn a_gzip_stream_writes_the_container_zlib_writes() {
    let details = probe(
        "gzip_container",
        &format!(
            r#"
            {PRELUDE}

            export default function (pi) {{
                pi.registerTool({{
                    name: "gzip_container",
                    label: "gzip container",
                    description: "compresses through the stream and compares with gzipSync",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const body = new TextEncoder().encode("pi ".repeat(400));
                        const streamed = await pipe(
                            new CompressionStream("gzip"),
                            [body.slice(0, 700), body.slice(700)],
                        );
                        const zlib = await import("node:zlib");
                        const oneshot = zlib.gzipSync(body);
                        // The container header is comparable byte for byte;
                        // the compressed payload is not, and must not be
                        // asserted equal: DEFLATE block boundaries follow the
                        // writes, so a two-chunk stream legitimately encodes
                        // differently from one `gzipSync` call over the same
                        // bytes. Node's own CompressionStream diverges from
                        // its gzipSync the same way.
                        let headerMismatch = -1;
                        for (let i = 0; i < 10; i++) {{
                            if (streamed[i] !== oneshot[i]) {{ headerMismatch = i; break; }}
                        }}
                        // What *is* a cross-check: the one-shot decoder
                        // (`gunzipSync`, a different code path from the
                        // streaming one that wrote it) has to read it back.
                        const back = new Uint8Array(zlib.gunzipSync(streamed));
                        let roundTrip = back.length === body.length;
                        for (let i = 0; roundTrip && i < back.length; i++) {{
                            if (back[i] !== body[i]) roundTrip = false;
                        }}
                        return ok({{
                            headerMismatch,
                            roundTrip,
                            streamedLength: streamed.length,
                            oneshotLength: oneshot.length,
                            streamedHex: hex(streamed.slice(0, 4)),
                            oneshotHex: hex(oneshot.slice(0, 4)),
                            instanceofTransform: new CompressionStream("gzip") instanceof TransformStream,
                            tag: Object.prototype.toString.call(new CompressionStream("gzip")),
                            ctorName: new CompressionStream("gzip").constructor.name,
                        }});
                    }},
                }});
            }}
            "#
        ),
    );

    // The gzip header's magic number, which is what makes it a gzip member
    // rather than a bare DEFLATE body.
    // The gzip member header: magic `1f 8b`, CM = 8 (DEFLATE), FLG = 0.
    assert_eq!(details["streamedHex"], json!("1f8b0800"));
    assert_eq!(
        details["headerMismatch"],
        json!(-1),
        "the 10-byte gzip header matches `gzipSync`'s: {details}"
    );
    assert_eq!(
        details["roundTrip"],
        json!(true),
        "`gunzipSync` has to read what the stream wrote: {details}"
    );
    assert_eq!(details["instanceofTransform"], json!(true), "{details}");
    assert_eq!(
        details["tag"],
        json!("[object CompressionStream]"),
        "{details}"
    );
    assert_eq!(details["ctorName"], json!("CompressionStream"), "{details}");
}

/// Both directions, all three formats, through a real chunked write.
#[test]
fn every_format_round_trips_through_the_stream_pair() {
    let details = probe(
        "codec_round_trip",
        &format!(
            r#"
            {PRELUDE}

            export default function (pi) {{
                pi.registerTool({{
                    name: "codec_round_trip",
                    label: "codec round trip",
                    description: "round-trips each format",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const body = new TextEncoder().encode("hello pi ".repeat(200));
                        const out = {{}};
                        for (const format of ["gzip", "deflate", "deflate-raw"]) {{
                            const packed = await pipe(
                                new CompressionStream(format),
                                [body.slice(0, 500), body.slice(500, 900), body.slice(900)],
                            );
                            const back = await pipe(
                                new DecompressionStream(format),
                                [packed.slice(0, 13), packed.slice(13)],
                            );
                            let same = back.length === body.length;
                            for (let i = 0; same && i < back.length; i++) {{
                                if (back[i] !== body[i]) same = false;
                            }}
                            out[format] = {{ same, compressed: packed.length }};
                        }}
                        return ok(out);
                    }},
                }});
            }}
            "#
        ),
    );

    for format in ["gzip", "deflate", "deflate-raw"] {
        assert_eq!(details[format]["same"], json!(true), "{format}: {details}");
        // Compression that produced nothing (or more than the input) would
        // mean the codec never ran.
        let compressed = details[format]["compressed"].as_u64().unwrap_or(0);
        assert!(
            compressed > 0 && compressed < 1800,
            "{format} compressed to {compressed} bytes: {details}"
        );
    }
}

/// The `format` argument's two gates: the documented default, and the
/// `ERR_INVALID_ARG_VALUE` node raises before any codec is opened.
#[test]
fn the_format_argument_defaults_to_deflate_and_rejects_anything_else() {
    let details = probe(
        "codec_format_gate",
        &format!(
            r#"
            {PRELUDE}

            function caught(fn) {{
                try {{
                    fn();
                    return "no-throw";
                }} catch (error) {{
                    return {{ name: error.name, code: error.code }};
                }}
            }}

            export default function (pi) {{
                pi.registerTool({{
                    name: "codec_format_gate",
                    label: "format gate",
                    description: "checks the format argument",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        // An omitted argument is documented as "deflate":
                        // the zlib wrapper's own first byte is 0x78.
                        const packed = await pipe(
                            new CompressionStream(),
                            [new TextEncoder().encode("defaulted")],
                        );
                        const raw = await pipe(
                            new CompressionStream("deflate-raw"),
                            [new TextEncoder().encode("defaulted")],
                        );
                        return ok({{
                            defaultedHeader: hex(packed.slice(0, 1)),
                            rawHeader: hex(raw.slice(0, 1)),
                            deflateHeader: hex(
                                (await pipe(new CompressionStream("deflate"),
                                    [new TextEncoder().encode("defaulted")])).slice(0, 1),
                            ),
                            badFormat: caught(() => new CompressionStream("br")),
                            nullFormat: caught(() => new CompressionStream(null)),
                            badDecompress: caught(() => new DecompressionStream(7)),
                        }});
                    }},
                }});
            }}
            "#
        ),
    );

    assert_eq!(details["defaultedHeader"], json!("78"), "{details}");
    assert_eq!(
        details["defaultedHeader"], details["deflateHeader"],
        "an omitted format is `deflate`: {details}"
    );
    assert_ne!(
        details["rawHeader"],
        json!("78"),
        "`deflate-raw` has no zlib wrapper: {details}"
    );
    for key in ["badFormat", "nullFormat", "badDecompress"] {
        assert_eq!(details[key]["name"], json!("TypeError"), "{key}: {details}");
        assert_eq!(
            details[key]["code"],
            json!("ERR_INVALID_ARG_VALUE"),
            "{key}: {details}"
        );
    }
}

/// A chunk arrives before the writer closes, which is the difference
/// between a stream and a buffer.
#[test]
fn output_arrives_before_the_writable_closes() {
    let details = probe(
        "codec_streaming",
        &format!(
            r#"
            {PRELUDE}

            export default function (pi) {{
                pi.registerTool({{
                    name: "codec_streaming",
                    label: "codec streaming",
                    description: "reads a chunk before closing the writer",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const stream = new CompressionStream("gzip");
                        const reader = stream.readable.getReader();
                        const writer = stream.writable.getWriter();
                        // Enough bytes that the codec emits without a flush:
                        // a gzip member's header and first block leave the
                        // encoder as soon as the input is worth a block.
                        const chunk = new TextEncoder().encode("x".repeat(8192));
                        const firstRead = reader.read();
                        await writer.write(chunk);
                        const beforeClose = await Promise.race([
                            firstRead.then((r) => (r.done ? "done" : "chunk")),
                            new Promise((resolve) => setTimeout(() => resolve("timeout"), 500)),
                        ]);
                        await writer.close();
                        const rest = await collectPending(reader);
                        return ok({{ beforeClose, restLength: rest }});
                    }},
                }});

                async function collectPending(reader) {{
                    let total = 0;
                    for (;;) {{
                        const {{ value, done }} = await reader.read();
                        if (done) break;
                        total += value.length;
                    }}
                    return total;
                }}
            }}
            "#
        ),
    );

    assert_eq!(
        details["beforeClose"],
        json!("chunk"),
        "a stream must emit while the body is still being written: {details}"
    );
    assert!(
        details["restLength"].as_u64().unwrap_or(0) > 0,
        "the trailer still has to arrive after close: {details}"
    );
}

/// The failures node reports: a `BufferSource`-only writable, and a
/// truncated member that only the trailer can detect.
#[test]
fn a_bad_chunk_and_a_truncated_body_fail_the_way_node_fails_them() {
    let details = probe(
        "codec_failures",
        &format!(
            r#"
            {PRELUDE}

            export default function (pi) {{
                pi.registerTool({{
                    name: "codec_failures",
                    label: "codec failures",
                    description: "checks the two failure paths",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const stringWrite = await (async () => {{
                            const stream = new CompressionStream("gzip");
                            const writer = stream.writable.getWriter();
                            try {{
                                await writer.write("a string is not BufferSource");
                                return "no-throw";
                            }} catch (error) {{
                                return {{ name: error.name, code: error.code }};
                            }}
                        }})();

                        const body = new TextEncoder().encode("payload ".repeat(64));
                        const packed = await pipe(new CompressionStream("gzip"), [body]);
                        // Drop the trailer: the member ends mid-stream, which
                        // is a code an extension branches on.
                        const truncated = packed.slice(0, packed.length - 6);
                        let decodeError = "no-throw";
                        try {{
                            await pipe(new DecompressionStream("gzip"), [truncated]);
                        }} catch (error) {{
                            decodeError = {{ name: error.name, code: error.code }};
                        }}
                        return ok({{ stringWrite, decodeError }});
                    }},
                }});
            }}
            "#
        ),
    );

    assert_eq!(
        details["stringWrite"]["name"],
        json!("TypeError"),
        "{details}"
    );
    assert_eq!(
        details["stringWrite"]["code"],
        json!("ERR_INVALID_ARG_TYPE"),
        "{details}"
    );
    let code = details["decodeError"]["code"]
        .as_str()
        .unwrap_or("no-throw");
    assert!(
        code.starts_with('Z'),
        "a truncated gzip member must carry a zlib code, got {code}: {details}"
    );
}

/// A character split across two written chunks has to survive: this is the
/// property that separates a real `TextDecoderStream` from a per-chunk
/// `new TextDecoder().decode(bytes)`.
#[test]
fn a_multibyte_character_split_across_chunks_is_reassembled() {
    let details = probe(
        "text_stream_split",
        &format!(
            r#"
            {PRELUDE}

            export default function (pi) {{
                pi.registerTool({{
                    name: "text_stream_split",
                    label: "text stream split",
                    description: "splits an encoded body mid-character",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const text = "héllo 🌍 wörld — fin";
                        const bytes = await pipe(new TextEncoderStream(), [text]);
                        // Every possible split point, so a decoder that only
                        // copes with character-aligned chunks is caught.
                        const results = [];
                        for (let cut = 1; cut < bytes.length; cut++) {{
                            const back = await pipeText(new TextDecoderStream(), [
                                bytes.slice(0, cut),
                                bytes.slice(cut),
                            ]);
                            const joined = back.join("");
                            if (joined !== text) {{
                                results.push({{ cut, joined }});
                            }}
                        }}
                        // One chunk at a time: a three-way split of a
                        // four-byte character.
                        const perByte = [];
                        for (let i = 0; i < bytes.length; i++) perByte.push(bytes.slice(i, i + 1));
                        const streamed = (await pipeText(new TextDecoderStream(), perByte)).join("");
                        return ok({{
                            failures: results.slice(0, 3),
                            failureCount: results.length,
                            byteLength: bytes.length,
                            perByteEquals: streamed === text,
                            perByteLength: streamed.length,
                        }});
                    }},
                }});
            }}
            "#
        ),
    );

    assert_eq!(
        details["failureCount"],
        json!(0),
        "no split point may break the decode: {details}"
    );
    assert_eq!(details["perByteEquals"], json!(true), "{details}");
}

/// The shape node reports: the prototype chain, the tag, and the three
/// getters that mirror the options back.
#[test]
fn the_text_streams_report_the_shape_node_reports() {
    let details = probe(
        "text_stream_shape",
        &format!(
            r#"
            {PRELUDE}

            export default function (pi) {{
                pi.registerTool({{
                    name: "text_stream_shape",
                    label: "text stream shape",
                    description: "checks the class shape",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const encoder = new TextEncoderStream();
                        const decoder = new TextDecoderStream();
                        const latin = new TextDecoderStream("windows-1252");
                        const fatal = new TextDecoderStream("utf-8", {{ fatal: true, ignoreBOM: true }});
                        return ok({{
                            encoderIsTransform: encoder instanceof TransformStream,
                            decoderIsTransform: decoder instanceof TransformStream,
                            encoderTag: Object.prototype.toString.call(encoder),
                            decoderTag: Object.prototype.toString.call(decoder),
                            encoderEncoding: encoder.encoding,
                            decoderEncoding: decoder.encoding,
                            // A normalized label, not the string passed in.
                            utf8Alias: new TextDecoderStream("utf8").encoding,
                            latinEncoding: latin.encoding,
                            defaultFatal: decoder.fatal,
                            fatalFlag: fatal.fatal,
                            bomFlag: fatal.ignoreBOM,
                            encoderName: encoder.constructor.name,
                            decoderName: decoder.constructor.name,
                        }});
                    }},
                }});
            }}
            "#
        ),
    );

    assert_eq!(details["encoderIsTransform"], json!(true), "{details}");
    assert_eq!(details["decoderIsTransform"], json!(true), "{details}");
    assert_eq!(
        details["encoderTag"],
        json!("[object TextEncoderStream]"),
        "{details}"
    );
    assert_eq!(
        details["decoderTag"],
        json!("[object TextDecoderStream]"),
        "{details}"
    );
    assert_eq!(details["encoderEncoding"], json!("utf-8"), "{details}");
    assert_eq!(details["decoderEncoding"], json!("utf-8"), "{details}");
    assert_eq!(details["utf8Alias"], json!("utf-8"), "{details}");
    assert_eq!(details["latinEncoding"], json!("windows-1252"), "{details}");
    assert_eq!(details["defaultFatal"], json!(false), "{details}");
    assert_eq!(details["fatalFlag"], json!(true), "{details}");
    assert_eq!(details["bomFlag"], json!(true), "{details}");
    assert_eq!(
        details["encoderName"],
        json!("TextEncoderStream"),
        "{details}"
    );
    assert_eq!(
        details["decoderName"],
        json!("TextDecoderStream"),
        "{details}"
    );
}

/// The two gates: the decoder's writable takes `BufferSource` only, and
/// `fatal` turns malformed input into an error instead of U+FFFD.
#[test]
fn the_decoder_stream_rejects_a_string_and_honours_fatal() {
    let details = probe(
        "text_stream_gates",
        &format!(
            r#"
            {PRELUDE}

            export default function (pi) {{
                pi.registerTool({{
                    name: "text_stream_gates",
                    label: "text stream gates",
                    description: "checks the writable type and fatal",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const stringWrite = await (async () => {{
                            const stream = new TextDecoderStream();
                            const writer = stream.writable.getWriter();
                            try {{
                                await writer.write("not bytes");
                                return "no-throw";
                            }} catch (error) {{
                                return {{ name: error.name, code: error.code }};
                            }}
                        }})();

                        // A lone continuation byte is malformed UTF-8.
                        const malformed = new Uint8Array([0x68, 0x69, 0x80, 0x21]);
                        let fatalError = "no-throw";
                        try {{
                            await pipeText(new TextDecoderStream("utf-8", {{ fatal: true }}), [malformed]);
                        }} catch (error) {{
                            fatalError = {{ name: error.name }};
                        }}
                        const lenient = (await pipeText(new TextDecoderStream(), [malformed])).join("");
                        return ok({{
                            stringWrite,
                            fatalError,
                            lenient,
                            // The replacement character, which is what a
                            // non-fatal decoder substitutes.
                            lenientLength: lenient.length,
                        }});
                    }},
                }});
            }}
            "#
        ),
    );

    assert_eq!(
        details["stringWrite"]["name"],
        json!("TypeError"),
        "{details}"
    );
    assert_eq!(
        details["stringWrite"]["code"],
        json!("ERR_INVALID_ARG_TYPE"),
        "{details}"
    );
    assert_eq!(
        details["fatalError"]["name"],
        json!("TypeError"),
        "a fatal decoder raises the encoding error node raises: {details}"
    );
    assert_eq!(details["lenient"], json!("hi\u{fffd}!"), "{details}");
}
