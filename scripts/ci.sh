#!/usr/bin/env bash
# CI entry point for the Pi Rust port.
# Usage:  ./scripts/ci.sh
#
# Exits non-zero on any failure. Stage 0 has no tests yet so this is a
# best-effort check that the workspace resolves.

set -euo pipefail

cd "$(dirname "$0")/.."

# LUM-1308: resolve a *working* toolchain before deciding anything. On a machine
# whose `cargo` is a rustup shim without a default toolchain, this script used to
# report `fmt --check` / `clippy` failures that had nothing to do with the code
# (and a different toolchain gives a different answer for `needless_lifetimes`).
# toolchain.sh never touches the network. Set PI_RUST_TOOLCHAIN / PI_RUST_BIN to
# override, or SKIP_TOOLCHAIN_HINT=1 to keep whatever is on PATH (e.g. inside
# rustup's own CI image).
if [ "${SKIP_TOOLCHAIN_HINT:-0}" != "1" ]; then
  # shellcheck source=scripts/toolchain.sh
  . "$(dirname "$0")/toolchain.sh"
fi

if ! command -v cargo >/dev/null 2>&1; then
  echo "cargo not on PATH; skipping (install rustup first)" >&2
  exit 0
fi

echo "==> toolchain: $(rustc --version) / $(cargo --version)"

echo "==> cargo fmt --check"
cargo fmt --all -- --check

echo "==> cargo clippy"
cargo clippy --workspace --all-targets --locked -- -D warnings

# `--no-fail-fast` so one run reports every failing target. Without it Cargo
# stops at the first failure, and with ~100 integration test binaries in the
# workspace that turns a single bad commit into a day of one-target-at-a-time
# reruns. Everything that already linked stays linked either way.
echo "==> cargo test"
cargo test --workspace --locked --no-fail-fast

# The extension-API coverage gate. Unlike the ecosystem gate below, its
# denominator is the upstream TypeScript in this checkout, so it fails
# (rather than skips) on a runner that has it and is skipped on one that
# does not. It exists because the hand-written percentages in
# `docs/PLAN_PI_EXT_RUST_NATIVE.md` drifted five commits out of date, and
# `UPSTREAM_EVENT_NAMES` kept a port-only event filed under "upstream" for a
# month with nothing to catch it. Both were found by reading.
echo "==> extension API coverage"
status=0
python3 scripts/extension_api_coverage.py --check || status=$?
if [ "$status" -eq 2 ]; then
  echo "==> extension API coverage: skipped (no upstream checkout)"
elif [ "$status" -ne 0 ]; then
  exit "$status"
fi

# The ecosystem coverage gate (§5.27.7 item 1). It is the only gate whose
# denominator lives outside the repository — the installed npm corpus — so
# it is skipped rather than failed when that corpus is not present, which is
# the normal case on a CI runner. `SKIP_ECOSYSTEM_COVERAGE=1` forces the skip
# on a machine that does have the corpus but is mid-change.
if [ "${SKIP_ECOSYSTEM_COVERAGE:-0}" = "1" ]; then
  echo "==> ecosystem coverage: skipped (SKIP_ECOSYSTEM_COVERAGE=1)"
else
  # Not `if ! cmd` — that loses the status code, because `!` inverts it and
  # the `then` branch would read 0 for a real failure.
  status=0
  python3 scripts/extension_ecosystem_coverage.py --check || status=$?
  if [ "$status" -eq 2 ]; then
    echo "==> ecosystem coverage: skipped (no corpus at ~/.pi/agent/npm/node_modules)"
  elif [ "$status" -ne 0 ]; then
    exit "$status"
  fi
fi
