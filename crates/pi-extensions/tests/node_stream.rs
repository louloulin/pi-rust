//! `node:stream` and `node:stream/promises` through the host.
//!
//! These are the first tests to drive the stream classes end to end. Before
//! them the module had no host-level coverage at all, and that is exactly how
//! `Readable.pipe` kept a reference to an undeclared `onpipe`: the fragment
//! was only ever checked for its *shape* (declared exports vs published keys)
//! and never for its behaviour, so a `ReferenceError` waiting on the first
//! `pipe()` call looked identical to working code.
//!
//! What is asserted is the behaviour the npm consumers need, not the fragment's
//! internals: `hono/dist/adapter/aws-lambda/handler.js` and
//! `pi-lens/dist/clients/gzip-stage-write.js` import `pipeline` from
//! `node:stream/promises`, and
//! `pi-subagents/src/runs/shared/external-cli-runner.js` imports `finished`.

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
            "pi_node_stream/{}-{name}-{unique}",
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

/// The probe is a source whose `_read` pushes everything at once, rather than
/// `Readable.from`: a synchronous source makes the assertion about `pipeline`
/// rather than about the host's async-iteration support, which is a separate
/// question and would fail here for an unrelated reason.
const PROBE: &str = r#"
import defaultExport, {
    Readable,
    Writable,
    PassThrough,
    Transform,
    pipeline as callbackPipeline,
    finished as callbackFinished,
} from "node:stream";
import {
    pipeline,
    finished,
} from "node:stream/promises";
import { pipeline as aliasPipeline } from "stream/promises";

class Source extends Readable {
    constructor(items) {
        super({ objectMode: true });
        this._items = items.slice();
    }
    _read() {
        while (this._items.length > 0) this.push(this._items.shift());
        this.push(null);
    }
}

class Upper extends Transform {
    _transform(chunk, encoding, callback) {
        callback(null, chunk.toString().toUpperCase());
    }
}

class Boom extends Transform {
    _transform(chunk, encoding, callback) {
        callback(new Error("boom"));
    }
}

async function __pi_stream_probe() {
    const out = {};

    // The subpath is the same code as the base module, not a copy: the two
    // `pipeline`s and the two `finished`s are the same function objects, and
    // the bare alias resolves to them too.
    out.sharedPipeline = pipeline === callbackPipeline;
    out.sharedFinished = finished === callbackFinished;
    out.aliasPipeline = aliasPipeline === pipeline;
    out.types = [typeof pipeline, typeof finished];
    out.defaultPipeline = typeof defaultExport.pipeline === "function";

    // Readable -> PassThrough -> sink, all from constructor options and the
    // base classes.
    const collected = [];
    const sink = new Writable({
        write(chunk, encoding, callback) {
            collected.push(chunk.toString());
            callback(null);
        },
    });
    await pipeline(new Source(["alpha", "beta", "gamma"]), new PassThrough(), sink);
    out.collected = collected;

    // A Transform subclass in the middle, which is the shape
    // `gzip-stage-write.js` uses.
    const upper = [];
    const upperSink = new Writable({
        write(chunk, encoding, callback) {
            upper.push(chunk.toString());
            callback(null);
        },
    });
    await pipeline(new Source(["node", "stream"]), new Upper(), upperSink);
    out.upper = upper;

    // `finished` settles on a writable that ends on its own.
    const done = new Writable({ write(c, e, cb) { cb(null); } });
    done.end();
    await finished(done);
    out.finishedSettled = true;

    // `finished` settles on a readable that ends.
    const ended = new Source(["only"]);
    const seen = [];
    ended.on("data", (chunk) => seen.push(chunk.toString()));
    await finished(ended);
    out.finishedReadable = seen;

    // A failing middle stream rejects, and the chain is torn down rather than
    // left with a source pushing into a dead transform.
    const source = new Source(["x", "y", "z"]);
    let destroyed = false;
    const boundDestroy = source.destroy.bind(source);
    source.destroy = function (...args) {
        destroyed = true;
        return boundDestroy(...args);
    };
    const dead = new Writable({ write(c, e, cb) { cb(null); } });
    try {
        await pipeline(source, new Boom(), dead);
        out.failure = "resolved";
    } catch (error) {
        out.failure = error && error.message;
    }
    out.sourceDestroyed = destroyed;

    // A pipeline needs at least two streams.
    try {
        await pipeline(new Source(["a"]));
        out.tooShort = "resolved";
    } catch (error) {
        out.tooShort = error && error.message;
    }

    return out;
}
"#;

fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "stream_probe",
        label: "node:stream probe",
        description: "runs the node:stream bridge probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: await __pi_stream_probe(),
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
            source: PathBuf::from(format!("/tmp/pi_node_stream/{name}.mjs")),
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

#[test]
fn node_stream_promises_through_the_host() {
    let runtime = rt();
    let details = runtime.block_on(probe("stream_probe", &probe_source(PROBE)));

    assert_eq!(details["sharedPipeline"], json!(true), "{details}");
    assert_eq!(details["sharedFinished"], json!(true), "{details}");
    assert_eq!(details["aliasPipeline"], json!(true), "{details}");
    assert_eq!(
        details["types"],
        json!(["function", "function"]),
        "{details}"
    );
    assert_eq!(details["defaultPipeline"], json!(true), "{details}");

    assert_eq!(
        details["collected"],
        json!(["alpha", "beta", "gamma"]),
        "{details}"
    );
    assert_eq!(details["upper"], json!(["NODE", "STREAM"]), "{details}");

    assert_eq!(details["finishedSettled"], json!(true), "{details}");
    assert_eq!(details["finishedReadable"], json!(["only"]), "{details}");

    assert_eq!(details["failure"], json!("boom"), "{details}");
    assert_eq!(details["sourceDestroyed"], json!(true), "{details}");
    assert_eq!(
        details["tooShort"],
        json!("stream.pipeline requires at least two streams"),
        "{details}"
    );
}
