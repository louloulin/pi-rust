//! Port of `test/conformance.test.ts`: the shared `ExecutionEnv` suite against `RemoteExecutionEnv`
//! talking to a local daemon over stdio pipes (no ssh).

mod support;

use std::sync::Arc;

use async_trait::async_trait;
use pi_durable::testing::{EnvConformanceOptions, EnvProvider, UseEnv, run_env_conformance};
use support::fixture;

struct RemoteProvider;

#[async_trait]
impl EnvProvider for RemoteProvider {
    async fn with_env(&self, use_env: UseEnv) {
        let Fixture {
            env,
            connection,
            dir,
        } = fixture();
        use_env(Arc::new(env)).await;
        connection.close();
        drop(dir);
    }
}

use support::Fixture;

#[tokio::test(flavor = "multi_thread")]
async fn remote_env_conforms() {
    let mut options = EnvConformanceOptions::new(Arc::new(RemoteProvider));
    options.list_files = true;
    run_env_conformance(&options).await;
}
