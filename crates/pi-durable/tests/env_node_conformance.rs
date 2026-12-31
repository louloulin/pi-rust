//! Port of `test/env-node-conformance.test.ts` (unix paths).

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_chord::context::background_context;
use pi_durable::env::{
    CreateDirOptions, FileErrorCode, FileSystem, LocalEnv, LocalEnvOptions, RemoveOptions,
    WatchChange, WatchMode, WatchOptions, WatchTarget,
};
use pi_durable::testing::{run_env_conformance, EnvConformanceOptions, EnvProvider, UseEnv};

struct LocalProvider {
    watch: WatchOptions,
}

#[async_trait]
impl EnvProvider for LocalProvider {
    async fn with_env(&self, use_env: UseEnv) {
        let dir = tempfile::Builder::new()
            .prefix("pi-durable-env-conformance-")
            .tempdir()
            .unwrap();
        let env = LocalEnv::new(LocalEnvOptions {
            cwd: dir.path().to_string_lossy().into_owned(),
            watch: self.watch,
            ..Default::default()
        });
        use_env(Arc::new(env)).await;
    }
}

// registerEnvConformance(..., "NodeExecutionEnv conformance", ...)
#[tokio::test(flavor = "multi_thread")]
async fn local_env_conforms() {
    let options = EnvConformanceOptions::new(Arc::new(LocalProvider {
        watch: WatchOptions::default(),
    }));
    run_env_conformance(&options).await;
}

// "NodeExecutionEnv conformance with polling watches"
#[tokio::test(flavor = "multi_thread")]
async fn local_env_conforms_with_polling_watches() {
    let watch = WatchOptions {
        mode: Some(WatchMode::Polling),
        poll_interval_ms: Some(100),
        max_directories: None,
    };
    let options = EnvConformanceOptions::new(Arc::new(LocalProvider { watch }));
    run_env_conformance(&options).await;
}

// "refuses a tree over the directory budget and stops with an error when one grows past it"
#[tokio::test(flavor = "multi_thread")]
async fn watch_limits() {
    let context = background_context();
    let dir = tempfile::tempdir().unwrap();
    let env = LocalEnv::new(LocalEnvOptions {
        cwd: dir.path().to_string_lossy().into_owned(),
        watch: WatchOptions {
            max_directories: Some(3),
            ..Default::default()
        },
        ..Default::default()
    });
    let default_dir = CreateDirOptions::default();
    env.create_dir("tree/a/b", default_dir, context)
        .await
        .unwrap();
    env.create_dir("tree/c", default_dir, context)
        .await
        .unwrap();
    let tree = WatchTarget {
        path: "tree".into(),
        recursive: true,
        exclude: None,
    };
    let refused = env
        .watch(std::slice::from_ref(&tree), Arc::new(|_| {}), context)
        .await;
    assert_eq!(
        refused.err().map(|error| error.code),
        Some(FileErrorCode::Invalid)
    );

    env.remove(
        "tree/c",
        RemoveOptions {
            recursive: true,
            force: false,
        },
        context,
    )
    .await
    .unwrap();
    let changes: Arc<Mutex<Vec<WatchChange>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = changes.clone();
    let watcher = env
        .watch(
            &[tree],
            Arc::new(move |change| sink.lock().push(change)),
            context,
        )
        .await
        .unwrap();
    env.create_dir("tree/d", default_dir, context)
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !changes
        .lock()
        .iter()
        .any(|change| matches!(change, WatchChange::Error(_)))
        && Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    match changes.lock().last() {
        Some(WatchChange::Error(error)) => assert_eq!(error.code, FileErrorCode::Invalid),
        other => panic!("expected an error change, got {other:?}"),
    }
    watcher.close(context).await;
}

// "reads ranges spanning several internal chunks exactly"
#[tokio::test]
async fn reads_ranges_spanning_several_internal_chunks_exactly() {
    let context = background_context();
    let dir = tempfile::tempdir().unwrap();
    let bytes: Vec<u8> = (0..(5 * 1024 * 1024 / 2))
        .map(|index: usize| ((index * 31) % 251) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &bytes).unwrap();
    let env = LocalEnv::new(LocalEnvOptions::new(
        dir.path().to_string_lossy().into_owned(),
    ));
    let reader = env
        .open_binary_reader("big.bin", false, context)
        .await
        .unwrap();
    let all = reader.read(0, bytes.len() + 10, context).await.unwrap();
    assert_eq!(all.len(), bytes.len());
    assert!(all == bytes);
    let middle = reader.read(1024 * 1024 - 3, 7, context).await.unwrap();
    assert_eq!(middle, bytes[1024 * 1024 - 3..1024 * 1024 + 4]);
    reader.close(context).await;
}

// "refuses a FIFO without waiting for a writer"
#[cfg(unix)]
#[tokio::test]
async fn refuses_a_fifo_without_waiting_for_a_writer() {
    let context = background_context();
    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(dir.path().join("pipe"))
        .status()
        .unwrap();
    assert!(status.success());
    let env = LocalEnv::new(LocalEnvOptions::new(
        dir.path().to_string_lossy().into_owned(),
    ));
    let result = env.open_binary_reader("pipe", false, context).await;
    assert_eq!(
        result.err().map(|error| error.code),
        Some(FileErrorCode::Invalid)
    );
}
