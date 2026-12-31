#!/usr/bin/env bash
# Runs the pi-rust test suite with the pinned toolchain (1.95.0).
#
# RUSTC=... alone is not enough: cargo's doc-tests go through rustdoc,
# which resolves the compiler from PATH and ignores RUSTC — the resulting
# E0514 ("compiled by an incompatible version of rustc") is exactly what
# this wrapper exists to prevent. Put the pinned toolchain's bin dir first.
set -euo pipefail

TOOLCHAIN_BIN="$(dirname "$(rustup which rustc --toolchain 1.95.0)")"
export PATH="${TOOLCHAIN_BIN}:${PATH}"

cd "$(dirname "$0")/.."
exec cargo test -p pi-ai -p pi-coding-agent "$@"
