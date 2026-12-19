#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

echo "==> Format check"
cargo fmt --all --check

echo "==> Clippy (-D warnings)"
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}" cargo clippy --all-targets -- -D warnings

echo "==> Tests (single-threaded)"
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}" cargo test -- --test-threads=1

echo "==> Local CI passed"
