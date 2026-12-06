#!/usr/bin/env bash
# Builds every WebAssembly hook component crate: the examples (examples/hooks/*/) and the
# runtime's test fixtures (crates/adapters/hooks-wasmtime/tests/fixtures/*/), found by glob so
# a new crate needs no workflow edit. Each crate is built for wasm32-wasip2 in release mode and
# its component is copied to the output directory as <crate directory name>.wasm, checked with
# `wasm-tools validate` when wasm-tools is installed.
#
#   scripts/build_hooks.sh [output directory]
#
# The output directory defaults to $RUSTDRIVE_HOOK_FIXTURES, else build/hooks. With no crate
# found the script succeeds and builds nothing.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
out="${1:-${RUSTDRIVE_HOOK_FIXTURES:-$root/build/hooks}}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"

shopt -s nullglob
manifests=(
  "$root"/examples/hooks/*/Cargo.toml
  "$root"/crates/adapters/hooks-wasmtime/tests/fixtures/*/Cargo.toml
)

if [ ${#manifests[@]} -eq 0 ]; then
  echo "no hook component crates found; nothing to build"
  exit 0
fi

for manifest in "${manifests[@]}"; do
  dir="$(dirname "$manifest")"
  name="$(basename "$dir")"
  echo "building $name"
  # Each crate keeps its own target directory, so the workspace's is never touched.
  cargo build --locked --release --target wasm32-wasip2 --manifest-path "$manifest" \
    --target-dir "$dir/target"
  built=("$dir"/target/wasm32-wasip2/release/*.wasm)
  if [ ${#built[@]} -ne 1 ]; then
    echo "::error::$name: expected one .wasm, found ${#built[@]}" >&2
    exit 1
  fi
  cp "${built[0]}" "$out/$name.wasm"
  if command -v wasm-tools >/dev/null 2>&1; then
    wasm-tools validate --features component-model "$out/$name.wasm"
  fi
done
echo "built ${#manifests[@]} component(s) into $out"
