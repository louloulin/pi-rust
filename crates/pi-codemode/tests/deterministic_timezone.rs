//! The deterministic VM runs in UTC whatever the host's timezone, while `execute()` keeps the
//! host's. A separate test binary, because the timezone is process-wide and glibc reads `TZ` once.

use pi_codemode::{CodemodeRunOptions, CodemodeSandbox, HostOptions, SandboxOptions};
use serde_json::json;
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deterministic_runs_in_utc_and_execute_uses_the_host_timezone() {
    // POSIX TZ syntax needs no zoneinfo database: UTC+5:30, like Asia/Kolkata.
    std::env::set_var("TZ", "IST-5:30");
    let sandbox = CodemodeSandbox::host(SandboxOptions::default(), HostOptions::default()).unwrap();
    let code = "return [new Date(0).getHours(), new Date(0).getTimezoneOffset(), typeof WeakRef, typeof FinalizationRegistry]";
    let run = sandbox
        .start(code, CodemodeRunOptions::new(0.0, 1, Arc::new(|_| {})))
        .unwrap();
    assert_eq!(
        run.result().await.value(),
        Some(&json!([0, 0, "undefined", "undefined"]))
    );
    // execute() is unchanged: the host's timezone and every intrinsic.
    let plain = sandbox.execute(code, Default::default()).await.unwrap();
    assert_eq!(
        plain.value(),
        Some(&json!([5, -330, "function", "function"]))
    );
}
