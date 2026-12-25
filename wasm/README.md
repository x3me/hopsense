# hopsense-wasm

The scoring model (`../model`, `hopsense-model`) compiled to WebAssembly
behind one JSON entry point, so a web page scores with the same code the
agent runs. Its own workspace, like the panel: it builds for
`wasm32-unknown-unknown` only.

## The ABI

Three exports and the module's `memory`; pointers and lengths are `u32`.

- `alloc(len) -> ptr`: a buffer of `len` bytes to write into.
- `call(name_ptr, name_len, in_ptr, in_len) -> u64`: `name` is a function's
  name in UTF-8, `in` its input as UTF-8 JSON. The result packs
  `(out_ptr << 32) | out_len`, a UTF-8 JSON answer.
- `dealloc(ptr, len)`: frees a buffer from `alloc` or an answer from `call`,
  once. A zero length frees nothing.

Names and inputs are the golden vectors' own (`../spec/vectors/*.json`, and
the web check's `../spec/check-vectors/*.json`): a case's `function` and
`input` go in, and its `expected` comes out. The
answer is `{"error": "<what>"}` for bad UTF-8, bad JSON, a name the module
does not know, or a missing or mistyped key; a key the function reads must be
present, with `null` where the function takes none. Two names describe the
module: `call("functions", {})` lists every function it answers, and
`call("spec.version", {})` the behaviour spec they implement. A panic inside
the model is a trap (the release profile aborts), never an unwind across the
boundary.

A view over `memory.buffer` must be made after every `alloc` and `call`,
since either can grow the memory and detach an older view. JavaScript sees
`alloc`'s result as a signed `i32` (`>>> 0` makes it unsigned) and `call`'s
as a signed `BigInt` (`BigInt.asUintN(64, …)` before shifting).

## Build and test

From `probe/`, the directory above this one, as every path below is
written:

```
rustup target add wasm32-unknown-unknown   # once
cargo build --manifest-path wasm/Cargo.toml --target wasm32-unknown-unknown --release
node wasm/tests/vectors.mjs wasm/target/wasm32-unknown-unknown/release/hopsense_wasm.wasm
```

`tests/vectors.mjs` runs every vector file whose function the module lists
and compares as `core/tests/vectors.rs` does; it also checks the ABI (zero
lengths, bad UTF-8 and bad JSON answer errors, `dealloc` frees). Without an
argument it loads `wasm/dist/hopsense_model.wasm`, the name a page loads.
