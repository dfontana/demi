#!/usr/bin/env bash
# Network-free validation, empty HOME/environment; only toolchain/cache access is retained.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$root/target"
sandbox=$(mktemp -d "$root/target/isolated.XXXXXXXX")
trap 'rm -rf "$sandbox"' EXIT
mkdir -p "$sandbox/home" "$sandbox/tmp"
env -i PATH="$PATH" HOME="$sandbox/home" TMPDIR="$sandbox/tmp" \
  CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" \
  CARGO_NET_OFFLINE=true TERM=xterm-256color LC_ALL=C.UTF-8 \
  "$@"
