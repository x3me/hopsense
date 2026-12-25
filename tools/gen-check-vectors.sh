#!/bin/bash
# Regenerate the web check's golden vectors, spec/check-vectors/*.json.
#
# There is no reference implementation for the check's single-session rules
# (design/web-check.md), so the Rust model is the generator, as for
# the per-app verdicts: model/tests/check_vectors.rs writes what the
# model computes, one file per function, and verifies it in CI. The browser
# runs the same model compiled to WebAssembly, and wasm/tests/vectors.mjs
# holds that build to every case.
#
# Run this after changing spec/check.json, verdict.json's `check`
# block, apps.json, or the model, diff the result, and write down why any
# expected value moved: it is what the check tells a visitor.
set -euo pipefail
# From the probe's root, the directory above this one.
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
# Never the small RAM disk at /tmp on the laptop; CI sets its own.
export TMPDIR=${TMPDIR:-$HOME/.cache/hopsense-pgtmp}
mkdir -p "$TMPDIR"

echo "== check-vectors/ (the Rust model writes what it computes)"
HOPSENSE_WRITE_CHECK_VECTORS=1 cargo test -q -p hopsense-model --test check_vectors >/dev/null

echo "== verify, read-only"
cargo test -q -p hopsense-model --test check_vectors >/dev/null && echo "  model: ok"
tools/build-wasm.sh >/dev/null && node wasm/tests/vectors.mjs >/dev/null && echo "  wasm:  ok"

git status --short spec/check-vectors
