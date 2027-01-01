//! Backend-independent test suites. Port of `src/testing/**` (storage conformance only; the
//! `ExecutionEnv` conformance suite belongs with the environment layer).
//!
//! A backend runs the shared suite by implementing [`StorageProvider`] and calling
//! [`run_storage_conformance`]:
//!
//! ```ignore
//! struct MemoryProvider;
//! #[async_trait::async_trait]
//! impl StorageProvider for MemoryProvider {
//!     async fn with_storage(&self, use_storage: UseStorage) {
//!         use_storage(Arc::new(MemoryStorage::new())).await;
//!     }
//! }
//! #[tokio::test]
//! async fn memory_conforms() { run_storage_conformance(&MemoryProvider).await; }
//! ```

use std::sync::Arc;

use async_trait::async_trait;
use futures::future::BoxFuture;
use futures::FutureExt;

use crate::types::Storage;

pub mod env_conformance;
pub mod storage_conformance;

pub use env_conformance::{
    env_conformance_cases, run_env_conformance, EnvConformanceCase, EnvConformanceOptions,
    EnvProvider, UseEnv,
};
pub use storage_conformance::storage_conformance_cases;

/// The callback a provider invokes exactly once with a fresh storage.
pub type UseStorage = Box<dyn FnOnce(Arc<dyn Storage>) -> BoxFuture<'static, ()> + Send>;

/// Creates a fresh storage per case, hands it to the case, then cleans up (`StorageConformanceProvider`).
#[async_trait]
pub trait StorageProvider: Send + Sync {
    /// Must call and await `use_storage` exactly once.
    async fn with_storage(&self, use_storage: UseStorage);
}

/// One case of the shared suite. A failed expectation panics.
pub struct StorageConformanceCase {
    /// Case name (the TypeScript test name).
    pub name: &'static str,
    /// Runs the case against a fresh storage.
    pub run: fn(Arc<dyn Storage>) -> BoxFuture<'static, ()>,
}

/// Run every conformance case, each against a fresh storage from `provider`. Panics, naming the case, on
/// the first failure.
pub async fn run_storage_conformance(provider: &dyn StorageProvider) {
    for case in storage_conformance_cases() {
        let name = case.name;
        let run = case.run;
        let outcome = std::panic::AssertUnwindSafe(
            provider.with_storage(Box::new(move |storage| run(storage))),
        )
        .catch_unwind()
        .await;
        if let Err(panic) = outcome {
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
                .unwrap_or_else(|| "non-string panic".to_owned());
            panic!("storage conformance case failed: {name}: {message}");
        }
    }
}
