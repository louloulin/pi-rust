//! Adapter that exposes the extension markdown transformer chain as a
//! `pi_tui::markdown::MarkdownTransformer`.
//!
//! Extensions register transformers with `pi.registerMarkdownTransformer`
//! (`types.ts:1355`); the fns live in the shim and the host reaches them
//! through `JsExtensionHost::markdown_transform`. This adapter is the
//! [`MarkdownTransformer`] half of that seam — the same shape
//! [`crate::markdown_transform::GrokMermaidRenderer`] provides for mermaid:
//! `pi-tui` is a leaf crate that stays async-free, so the sync trait call
//! hops to a dedicated worker thread whose `current_thread` runtime drives
//! the host's async lane.
//!
//! The wiring is deliberately **absent, not stubbed**: the adapter is only
//! constructed when at least one extension registered a transformer, so a
//! session without one never pays a thread, a runtime, or a JS round trip
//! (`markdown_transformer_count` is read once, after the extensions have
//! loaded — the same point upstream's runner snapshot would be taken).

use std::sync::Arc;

use pi_extensions::JsExtensionHost;
use pi_tui::markdown::{MarkdownMessageKind, MarkdownTransformer};

/// The extension-registered markdown transformer chain.
///
/// Built by [`ExtensionMarkdownTransformer::load`] when the registration
/// count is non-zero; handed to the message view as
/// `Arc<dyn MarkdownTransformer>` next to the Mermaid renderer.
pub struct ExtensionMarkdownTransformer {
    host: Arc<JsExtensionHost>,
    /// Leaked `current_thread` runtime the async host call runs on. See
    /// `GrokMermaidRenderer` for why a fresh OS thread is not spawned per
    /// call and why `block_on` cannot run on the caller's thread.
    bridge: &'static tokio::runtime::Runtime,
    worker_tx: std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>,
}

impl std::fmt::Debug for ExtensionMarkdownTransformer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionMarkdownTransformer").finish()
    }
}

impl ExtensionMarkdownTransformer {
    /// Build the adapter when extensions registered at least one
    /// transformer; `None` when none did.
    ///
    /// `host` is the live extension host and `handle` the runtime it is
    /// driven from, mirroring [`crate::markdown_transform::GrokMermaidRenderer::load`].
    /// The count read decides construction only: the chain itself may grow
    /// no further (registration happens at extension load, which has
    /// finished by the time the driver wires the view).
    pub async fn load(
        host: Arc<JsExtensionHost>,
        _handle: tokio::runtime::Handle,
    ) -> Option<Arc<Self>> {
        if host.markdown_transformer_count().await == 0 {
            return None;
        }
        let bridge = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => Box::leak(Box::new(rt)),
            // A bridge that cannot be built means transforms cannot run;
            // rendering without them is the contract, so the adapter is
            // simply absent.
            Err(_) => return None,
        };
        let (worker_tx, worker_rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        std::thread::Builder::new()
            .name("pi-markdown-transform".into())
            .spawn(move || {
                while let Ok(closure) = worker_rx.recv() {
                    closure();
                }
            })
            .expect("spawn pi-markdown-transform worker");
        Some(Arc::new(Self {
            host,
            bridge,
            worker_tx,
        }))
    }
}

impl MarkdownTransformer for ExtensionMarkdownTransformer {
    fn transform_markdown(
        &self,
        markdown: &str,
        kind: MarkdownMessageKind,
        is_streaming: bool,
        available_width: usize,
    ) -> String {
        // `MarkdownTransformer` is sync on purpose (pi-tui is a leaf
        // crate); the bridge into the async host lane is the same
        // worker-thread hop the Mermaid renderer uses. Every failure mode
        // — a worker that is already shutting down, a channel that cannot
        // deliver, a host that answers nothing — degrades to the input
        // body, because the caller is painting a frame.
        let host = self.host.clone();
        let bridge: &'static tokio::runtime::Runtime = self.bridge;
        let markdown = markdown.to_string();
        let untransformed = markdown.clone();
        let kind = kind.as_str().to_string();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let send = self.worker_tx.send(Box::new(move || {
            let result = tx_result(
                bridge,
                &host,
                &markdown,
                &kind,
                is_streaming,
                available_width,
            );
            let _ = tx.send(result);
        }));
        if send.is_err() {
            return untransformed;
        }
        rx.recv().unwrap_or(untransformed)
    }
}

/// One bridged transform, run on the worker thread.
fn tx_result(
    bridge: &'static tokio::runtime::Runtime,
    host: &Arc<JsExtensionHost>,
    markdown: &str,
    kind: &str,
    is_streaming: bool,
    available_width: usize,
) -> String {
    bridge.block_on(host.markdown_transform(markdown, kind, is_streaming, available_width))
}
