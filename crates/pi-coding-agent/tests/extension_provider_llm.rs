//! End-to-end proof of the `llm` provider registration path (P0-3).
//!
//! `@llmgates_api/pi-llmgates-provider` never names an `api` family. It hands
//! `pi.registerProvider` a native `Provider` object that carries its own
//! `stream` / `streamSimple` and an empty `getModels()` at boot, then
//! re-registers the same object when its catalog refresh lands
//! (`dist/compat/index.js`, `registerCurrent`). Before the fix that sequence
//! produced two independent failures on every start:
//!
//! 1. `pi.registerProvider: provider id collision: llm` — the refresh arrived
//!    while an event dispatch was armed, so the identity slot held every
//!    subscriber of the event joined by `+`, which never equals the single
//!    owner stored at registration time.
//! 2. `extension-registered provider has no api and does not override a
//!    built-in provider; skipping provider=llm` — the api-name resolver only
//!    read [`BUILTIN_PROVIDERS`], and `llm` arrives through `models-store.json`
//!    instead, so an api-less handler-owned provider looked unanswerable.
//!
//! The unit tests next to each fix (`pi-extensions/src/host.rs`,
//! `tests/register_provider.rs`) drive the pieces directly. This file drives
//! the real seam: `wiring::load` evaluating an extension file, then
//! `apply_registered_providers` turning what it registered into a routable
//! provider — which is exactly the sequence `main.rs` runs at startup.

#![cfg(test)]

use std::path::PathBuf;

use pi_ai::models::Models;
use pi_coding_agent::extensions::js_loader::ExtensionSource;
use pi_coding_agent::extensions::wiring::{self, ExtensionLoadOptions};
use pi_coding_agent::provider::ProviderRouter;

/// A scratch directory that cleans itself up.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("pi-llm-provider-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        Self(dir)
    }

    fn write(&self, name: &str, source: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, source).expect("write extension");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

/// Load one extension the way `main.rs` does, with no UI (print mode).
fn load(rt: &tokio::runtime::Runtime, file: PathBuf) -> wiring::ExtensionLoadOutcome {
    let mut options = ExtensionLoadOptions::for_mode(
        None,
        file.parent().expect("extension dir").to_path_buf(),
        "print",
        false,
    );
    options.explicit = vec![ExtensionSource::loose(file)];
    wiring::load(rt, &options)
}

/// The shape `@llmgates_api/pi-llmgates-provider` registers at boot: a native
/// `Provider` object with no `api`, an empty catalog, its own `streamSimple`,
/// registered once and then re-registered by the refresh path.
const LLMGATES_SHAPE: &str = r#"
export default function (pi) {
  const provider = {
    id: "llm",
    name: "LLMGates",
    baseUrl: "https://gateway.example.com/v1",
    getModels: () => [],
    stream: async function* () {},
    streamSimple: async function* () {},
  };
  pi.registerProvider(provider);
  // The catalog refresh re-registers the same object (see `registerCurrent`).
  pi.registerProvider(provider);
}
"#;

#[test]
fn an_api_less_handler_owned_provider_re_registers_and_becomes_routable() {
    let scratch = Scratch::new("llm");
    let file = scratch.write("llm.js", LLMGATES_SHAPE);

    let rt = runtime();
    let outcome = load(&rt, file);

    assert!(
        outcome.errors.is_empty(),
        "the extension must load: {:?}",
        outcome.errors
    );

    // Half 1: the host kept one registration, and the re-registration updated
    // it rather than colliding. On the pre-fix host the second call returned an
    // error, which the extension logs as `Failed to re-register llm`.
    let providers = outcome.runtime.providers();
    let configs = providers.configs();
    assert_eq!(
        configs.len(),
        1,
        "one provider id, one registration: {configs:?}"
    );
    let llm = &configs[0];
    assert_eq!(llm.name, "llm");
    assert!(
        llm.native && llm.has_stream_simple,
        "the native object carries its own streamSimple"
    );
    assert_eq!(llm.api, None, "the real plugin names no api family");

    // Half 2: with an *empty* catalog — the boot case, before any model is
    // fetched — the api-less handler-owned provider is applied rather than
    // skipped. Pre-fix this returned an empty vec and logged the skip warning.
    let mut router = ProviderRouter::from_env_with(|_| None);
    let mut models = Models::new();
    let applied = wiring::apply_registered_providers(&mut router, &mut models, providers);

    assert_eq!(
        applied,
        vec!["llm".to_string()],
        "an api-less streamSimple provider must be routable, not skipped"
    );
    assert!(
        router.has_provider("llm"),
        "the router must hold the extension-streamed provider"
    );
}

/// The guard the fix keeps: a registration that names no family and brings no
/// handler has nothing to route through and is still skipped.
#[test]
fn a_handler_less_api_less_provider_is_still_skipped() {
    let scratch = Scratch::new("bare");
    let file = scratch.write(
        "bare.js",
        r#"
export default function (pi) {
  pi.registerProvider("bare-gateway", { baseUrl: "https://bare.example.com/v1" });
}
"#,
    );

    let rt = runtime();
    let outcome = load(&rt, file);
    assert!(
        outcome.errors.is_empty(),
        "the extension must load: {:?}",
        outcome.errors
    );

    let mut router = ProviderRouter::from_env_with(|_| None);
    let mut models = Models::new();
    let applied =
        wiring::apply_registered_providers(&mut router, &mut models, outcome.runtime.providers());

    assert!(
        applied.is_empty(),
        "a baseUrl-only registration for an unknown id has no api and no handler"
    );
    assert!(!router.has_provider("bare-gateway"));
}
