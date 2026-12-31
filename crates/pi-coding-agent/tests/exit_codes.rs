//! End-to-end proof of the flattened process exit codes.
//!
//! The unit tests inside [`pi_coding_agent::exit_codes`] and the error
//! types assert the *mapping* through `flatten_with`, because the real
//! `PI_LEGACY_SYSEXITS` read is cached per process and a test that mutates
//! the environment would race it. These tests close the loop by spawning
//! the real binary twice and comparing the two exit statuses.
//!
//! The failing invocation is an `@file` reference that does not exist:
//! `expand_prompt` rejects it before any provider credential is resolved,
//! so no network, API key or endpoint is involved.

#![cfg(not(target_arch = "wasm32"))]

use std::process::{Command, Output};

/// `pi --print "@<missing file>"`: rejected by `expand_prompt`, which maps
/// the error through `FileError::exit_code`.
fn run_missing_file_expansion(legacy: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pi"));
    command
        .args(["--print", "@/definitely/not/here/file.txt please"])
        .env_remove("PI_LEGACY_SYSEXITS");
    if legacy {
        command.env("PI_LEGACY_SYSEXITS", "1");
    }
    command.output().expect("spawn pi")
}

#[test]
fn a_bad_argument_exits_one_by_default() {
    let output = run_missing_file_expansion(false);
    assert_eq!(
        output.status.code(),
        Some(1),
        "upstream pi exits 1 for every ordinary failure; stderr was: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn pi_legacy_sysexits_restores_the_old_code() {
    let output = run_missing_file_expansion(true);
    assert_eq!(
        output.status.code(),
        Some(64),
        "PI_LEGACY_SYSEXITS=1 must reproduce the pre-flattening EX_USAGE; \
         stderr was: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn an_invalid_mode_exits_one() {
    let output = Command::new(env!("CARGO_BIN_EXE_pi"))
        .args(["--mode", "nonsense", "--print", "hi"])
        .env_remove("PI_LEGACY_SYSEXITS")
        .output()
        .expect("spawn pi");
    assert_eq!(output.status.code(), Some(1));
}
