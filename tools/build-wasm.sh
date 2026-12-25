#!/usr/bin/env bash
# Build hopsense-model for the browser: wasm/dist/hopsense_model.wasm, the
# file wasm/tests/vectors.mjs proves against the spec's vectors and the web
# check loads. Paths are from the probe's root, the directory above this one.
set -euo pipefail
cd "$(dirname "$0")/.."
# A small RAM disk at /tmp fills with a release build's temporary files, so
# they go to the user's cache unless TMPDIR says otherwise; CI sets its own.
export TMPDIR=${TMPDIR:-$HOME/.cache/hopsense-pgtmp}
mkdir -p "$TMPDIR"
cargo build --manifest-path wasm/Cargo.toml --target wasm32-unknown-unknown --release
target=${CARGO_TARGET_DIR:-wasm/target}
mkdir -p wasm/dist
cp "$target/wasm32-unknown-unknown/release/hopsense_wasm.wasm" wasm/dist/hopsense_model.wasm
ls -l wasm/dist/hopsense_model.wasm
