//! Adapter that drives the `grok-mermaid` JS library through the
//! `JsExtensionHost::invoke_pure` lane and exposes the result as a
//! `pi_tui::markdown::MermaidRenderer`.
//!
//! `grok-mermaid@0.2.3` ships a pure-function library: a single export
//! `render(src: string) -> MermaidArt | null`. The fixture at
//! `crates/pi-extensions/examples/grok-mermaid/src/index.ts` is loaded
//! once via [`JsExtensionHost::load_pure`]; every fence then goes
//! through [`Self::render_mermaid`] which calls `render` and decodes
//! the JSON shape into the same `pi_tui::markdown::MermaidArt` pi-tui
//! already deserialises.
//!
//! The wiring is deliberately **non-fatal**: a missing fixture, a
//! transpilation failure, or a runtime panic inside grok-mermaid all
//! degrade to a single-line stub. The render pipeline falls back to the
//! original fence body when the renderer returns `None`, so a broken
//! diagram never breaks the message.

use std::fmt;
use std::sync::Arc;

use pi_extensions::JsExtensionHost;
use pi_tui::markdown::{MermaidArt, MermaidRenderer};
use pi_tui::theme::Theme;
use serde::Serialize;

/// Stable id under which `grok-mermaid` is registered with the JS host.
///
/// Kept short because it appears in every `invoke_pure` call as the
/// module selector.
pub const GROK_MERMAID_ID: &str = "grok-mermaid";

/// Embedded grok-mermaid bundle (single-file ESM produced by
/// `build.sh`).
///
/// The library ships as 11 separate `.ts` files whose relative
/// `./labels.ts` / `./layout.ts` / ... imports cannot be resolved by
/// the JS extension host (only virtual modules like `node:url` are;
/// see `runtime/prelude.mjs::__pi_import`). The `build.sh` script
/// in the same directory runs esbuild to flatten the source graph
/// into one ESM module; the result is checked in here so the loader
/// stays offline and reproducible. Regenerate after editing any
/// `src/*.ts` file.
pub const GROK_MERMAID_SOURCE: &str =
    include_str!("../../../pi-extensions/examples/grok-mermaid/bundled.esm.js");

/// The diagnostic label passed as `path` to `load_pure`. Used in error
/// messages emitted by the shim's stack-trace machinery.
pub const GROK_MERMAID_PATH: &str = "<grok-mermaid>";

/// JSON shape we serialise when invoking `render`.
///
/// `grok-mermaid.render` takes a single positional `string`
/// argument (the mermaid source), so this is just a newtype around
/// `&str`. Defined as a struct (rather than `serde_json::Value`)
/// so the JSON value we hand to `invoke_pure` is always a string,
/// not an object — `invoke_pure` passes the parsed JSON straight
/// through to the JS function, and a wrong shape surfaces deep
/// inside grok-mermaid as `pure export threw: not a function`.
///
/// Keeping the newtype lets us swap to an args-object shape later
/// (e.g. `render(src, opts)`) by editing one site instead of every
/// caller.
#[derive(Debug, Serialize)]
#[serde(transparent)]
struct RenderArgs<'a> {
    /// Source string from the ```mermaid fence body.
    src: &'a str,
}

impl<'a> From<&'a str> for RenderArgs<'a> {
    fn from(src: &'a str) -> Self {
        Self { src }
    }
}

/// Errors that can prevent the renderer from ever producing art.
///
/// All of these are recoverable at the call site: a failed load
/// leaves the renderer in the [`GrokMermaidRenderer::stub`] state and
/// surfaces a single-line warning to the reader, instead of crashing
/// the message body. We keep the variant list small because every
/// variant reduces to "fall back to fence code".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MermaidRendererError {
    /// `host.load_pure("grok-mermaid", ...)` failed — the fixture did
    /// not parse, the JS engine refused, or the call timed out.
    Load(String),
    /// `host.invoke_pure("grok-mermaid", "render", ...)` failed — the
    /// library threw, returned malformed JSON, or timed out.
    Invoke(String),
    /// The library returned JSON we cannot deserialise into
    /// [`MermaidArt`]. Schema drift: bump the grok-mermaid fixture.
    Decode(String),
}

impl fmt::Display for MermaidRendererError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(msg) => write!(f, "grok-mermaid load failed: {msg}"),
            Self::Invoke(msg) => write!(f, "grok-mermaid invoke failed: {msg}"),
            Self::Decode(msg) => write!(f, "grok-mermaid decode failed: {msg}"),
        }
    }
}

impl std::error::Error for MermaidRendererError {}

/// The stub shape returned when the JS host is unavailable.
///
/// Matches `pi_tui::markdown::MermaidArt` so callers can deserialise it
/// transparently. The single-line warning format mirrors
/// `packages/coding-agent/src/modes/interactive/components/mermaid.ts`'s
/// `sourceBox` fallback (a one-row `mermaid: <kind>` header) so the
/// user sees roughly the same shape whether they hit a syntax error
/// upstream or a load failure here.
fn stub_art(message: impl Into<String>) -> MermaidArt {
    let message = message.into();
    MermaidArt {
        plain: vec![format!("mermaid (unavailable): {message}")],
        styled: vec![vec![pi_tui::markdown::MermaidSpan::border(format!(
            "mermaid (unavailable): {message}"
        ))]],
        width: 1,
        warnings: vec![message],
    }
}

/// Adapter that drives `grok-mermaid.render(src)` through
/// [`JsExtensionHost::invoke_pure`].
///
/// Construct via [`Self::load`], which both registers the JS module
/// with the host **and** caches the renderer for repeated calls. A
/// failed load returns [`Self::stub`] — the message body still renders
/// (every call falls back to a one-line warning) but no diagrams will
/// draw.
#[derive(Clone)]
pub struct GrokMermaidRenderer {
    host: Arc<JsExtensionHost>,
    /// Dedicated background runtime used to bridge sync
    /// `render_mermaid` calls into the async `invoke_pure` lane.
    ///
    /// We cannot reuse the host's tokio runtime for this because the
    /// caller is often *inside* it (markdown rendering happens on
    /// the host's worker thread), and `Handle::block_on` re-entering
    /// its own runtime panics with `Cannot start a runtime from
    /// within a runtime`. A separate `current_thread` runtime solves
    /// the nesting without spawning a thread per call.
    ///
    /// Stored as `&'static Runtime` via `Box::leak` rather than
    /// `Arc<Runtime>` because `Runtime::drop` runs the reactor
    /// shutdown on the dropping thread, and that thread is often a
    /// tokio worker thread — where tokio refuses to drop a runtime
    /// (`Cannot drop a runtime in a context where blocking is not
    /// allowed`). Leaking sidesteps the issue: the bridge runtime
    /// lives for the program's lifetime, which matches how often
    /// `ExtensionRuntime` outlives any single render anyway.
    bridge: &'static tokio::runtime::Runtime,
    /// Channel to the dedicated worker thread that drives
    /// `bridge.block_on` for every render.
    ///
    /// `block_on` must be called on a thread that is *not* already
    /// driving another runtime, so we keep one persistent worker
    /// thread per renderer and pump render closures through it. The
    /// thread exits when the renderer is dropped (sender side of
    /// `mpsc::Receiver` goes away).
    worker_tx: std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>,
    /// `true` when load succeeded and `render` can be called.
    /// Set to `false` by [`Self::stub`] so a missing fixture does not
    /// panic every render.
    ready: bool,
}

impl GrokMermaidRenderer {
    /// Register the fixture with `host` and return a ready renderer.
    ///
    /// `handle` is the tokio runtime the host lives on. The renderer
    /// holds onto it so [`Self::render_mermaid`] can call the async
    /// `invoke_pure` lane synchronously — `MermaidRenderer` is a sync
    /// trait so pi-tui stays a leaf crate that does not have to learn
    /// async.
    ///
    /// On any failure (transpilation error, JS panic, timeout) this
    /// returns a stub renderer that emits a one-line warning per fence;
    /// it never panics or propagates the error to the message body.
    pub async fn load(host: Arc<JsExtensionHost>, _handle: tokio::runtime::Handle) -> Arc<Self> {
        let bridge = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => Box::leak(Box::new(rt)),
            Err(err) => {
                eprintln!(
                    "{}",
                    MermaidRendererError::Load(format!("failed to build bridge runtime: {err}"))
                );
                return Arc::new(Self::stub_raw(host));
            }
        };
        let (worker_tx, worker_rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        std::thread::Builder::new()
            .name("pi-grok-mermaid".into())
            .spawn(move || {
                while let Ok(closure) = worker_rx.recv() {
                    closure();
                }
            })
            .expect("spawn pi-grok-mermaid worker");
        match host
            .load_pure(GROK_MERMAID_ID, GROK_MERMAID_SOURCE, GROK_MERMAID_PATH)
            .await
        {
            Ok(_exports) => Arc::new(Self {
                host,
                bridge,
                worker_tx,
                ready: true,
            }),
            Err(err) => {
                // Non-fatal: the message body keeps rendering. The
                // stub returns the same shape every time, so the
                // reader at least sees a hint that mermaid is disabled.
                eprintln!("{}", MermaidRendererError::Load(err.to_string()));
                Arc::new(Self {
                    host,
                    bridge,
                    worker_tx,
                    ready: false,
                })
            }
        }
    }

    /// Construct a stub renderer that always returns the "unavailable"
    /// sentinel. Used when the host has not been initialised yet (e.g.
    /// tests without a real JS engine).
    pub fn stub(host: Arc<JsExtensionHost>, handle: tokio::runtime::Handle) -> Arc<Self> {
        let _ = handle;
        Arc::new(Self::stub_raw(host))
    }

    fn stub_raw(host: Arc<JsExtensionHost>) -> Self {
        // A stub renderer never calls into the host, so its bridge
        // runtime is never driven. Build it lazily so a `stub()`
        // call from a non-runtime context still succeeds. We leak
        // the runtime for the same reason the ready path does —
        // dropping a tokio runtime from inside a tokio worker
        // thread panics.
        let bridge_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|_| {
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("tokio builder")
            });
        let bridge = Box::leak(Box::new(bridge_runtime));
        let (worker_tx, worker_rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        // The stub renderer never sends, but we still spawn the
        // worker so the `Sender` shape matches the ready variant —
        // simplifies callers that conditionally drop the renderer.
        let _ = std::thread::Builder::new()
            .name("pi-grok-mermaid-stub".into())
            .spawn(move || while worker_rx.recv().is_ok() {});
        Self {
            host,
            bridge,
            worker_tx,
            ready: false,
        }
    }

    /// One-line stub used when the renderer is in the failed state.
    fn fallback_stub(&self) -> Option<MermaidArt> {
        Some(stub_art("grok-mermaid failed to load"))
    }

    /// Whether the JS module loaded successfully. `false` means every
    /// render falls back to the "unavailable" stub.
    pub fn is_ready(&self) -> bool {
        self.ready
    }
}

impl std::fmt::Debug for GrokMermaidRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrokMermaidRenderer")
            .field("ready", &self.ready)
            .finish()
    }
}

impl MermaidRenderer for GrokMermaidRenderer {
    fn render_mermaid(
        &self,
        source: &str,
        _available_width: usize,
        _theme: &Theme,
    ) -> Option<MermaidArt> {
        if !self.ready {
            return self.fallback_stub();
        }
        let host = self.host.clone();
        let bridge = self.bridge;
        let source = source.to_string();
        // `MermaidRenderer` is sync on purpose (pi-tui is a leaf
        // crate and stays async-free). The bridge into the async
        // `invoke_pure` lane is a dedicated `current_thread` runtime
        // we built at load time — but `block_on` cannot be called on
        // a thread that is *already* driving another runtime (the
        // caller's `current_thread` test runtime, or any of the
        // host's worker threads). Spawning a fresh OS thread for
        // each render is too costly for hot paths, so we cache one
        // worker thread per renderer and send the future over an
        // mpsc channel. The worker thread outlives the renderer
        // until the `Sender` is dropped at renderer-drop time.
        let (tx, rx) = std::sync::mpsc::channel::<Result<MermaidArt, MermaidRendererError>>();
        let send_result = self.worker_tx.send(Box::new(move || {
            let result = bridge.block_on(async move {
                let value = host
                    .invoke_pure::<serde_json::Value>(
                        GROK_MERMAID_ID,
                        "render",
                        serde_json::to_value(RenderArgs::from(&*source))
                            .unwrap_or(serde_json::Value::Null),
                    )
                    .await
                    .map_err(|err| MermaidRendererError::Invoke(err.to_string()))?;
                serde_json::from_value::<MermaidArt>(value)
                    .map_err(|err| MermaidRendererError::Decode(err.to_string()))
            });
            let _ = tx.send(result);
        }));
        if send_result.is_err() {
            // Worker thread is gone — renderer was dropped between
            // the ready check and the send. Fall back to the stub
            // shape so the message body still gets a uniform layout.
            return self.fallback_stub();
        }
        match rx.recv().ok()? {
            Ok(art) => Some(art),
            Err(err) => {
                eprintln!("{err}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_art_matches_shape_contract() {
        let art = stub_art("load failed");
        assert_eq!(art.plain.len(), 1);
        assert_eq!(art.width, 1);
        assert_eq!(art.warnings, vec!["load failed"]);
    }

    #[test]
    fn error_messages_name_the_stage() {
        let err = MermaidRendererError::Load("timeout".into());
        assert!(format!("{err}").contains("load failed"));
        let err = MermaidRendererError::Invoke("panic".into());
        assert!(format!("{err}").contains("invoke failed"));
        let err = MermaidRendererError::Decode("schema".into());
        assert!(format!("{err}").contains("decode failed"));
    }
}
