#!/usr/bin/env bash
# Run from this spike. Every subprocess has an empty temporary HOME/environment.
set -euo pipefail
cd "$(dirname "$0")/.."
run() { bash scripts/isolated.sh "$@"; }
run cargo fmt --all -- --check
run cargo clippy --all-targets --locked -- -D warnings
run cargo test --locked
run cargo clippy --all-targets --locked --no-default-features --features fancy,merman -- -D warnings
run cargo test --locked --no-default-features --features fancy,merman
# Source fallback still works with diagrams disabled.
run cargo test --locked --no-default-features --features onig
run cargo test --locked --no-default-features --features fancy
