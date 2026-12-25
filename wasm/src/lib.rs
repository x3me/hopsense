//! hopsense-model compiled to WebAssembly: one JSON entry point.
//!
//! The page writes a function name and a JSON input into memory it got from
//! `alloc`, calls `call`, reads the JSON answer at the pointer and length
//! `call` returns, and frees all three buffers with `dealloc`. No binding
//! generator: the ABI is these three functions (`design/web-check.md`).
//! Every answer is JSON; bad UTF-8, bad JSON, an unknown name or an input the
//! function cannot read answers `{"error": "<what>"}`. The release profile
//! aborts on panic, so a panic inside the model is a trap, never an unwind
//! across the boundary.
//!
//! Pointers are `u32`, which is what they are on wasm32 and only there, so
//! the exports exist only on that target.
#![cfg(target_arch = "wasm32")]

use serde_json::{Value, json};

/// A buffer of `len` bytes for the caller to fill and free with `dealloc`.
/// Every buffer is a boxed slice, so `len` alone says how to free it.
#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: u32) -> u32 {
    Box::into_raw(vec![0u8; len as usize].into_boxed_slice()).cast::<u8>() as u32
}

/// Frees a buffer from `alloc`, or an answer from `call`.
///
/// # Safety
/// `ptr` and `len` are what `alloc` returned and was given, or what a `call`
/// answer packed, and that buffer is freed once. A zero `len` frees nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dealloc(ptr: u32, len: u32) {
    if len == 0 {
        // A zero-length box owns no allocation.
        return;
    }
    let slice = std::ptr::slice_from_raw_parts_mut(ptr as *mut u8, len as usize);
    // SAFETY: by the contract above, `slice` is a `Box<[u8]>` of exactly this
    // length that `alloc` or `call` released with `Box::into_raw` and nothing
    // has freed since.
    drop(unsafe { Box::from_raw(slice) });
}

/// Answers the function named by the UTF-8 at `name_ptr` on the JSON input
/// at `in_ptr`. Returns `(out_ptr << 32) | out_len`, a UTF-8 JSON buffer the
/// caller reads and then frees with `dealloc(out_ptr, out_len)`.
///
/// # Safety
/// The `name_len` bytes at `name_ptr`, and the `in_len` bytes at `in_ptr`,
/// each lie within one live allocation (a buffer from `alloc` is one), are
/// initialized, and are not written or freed until the call returns. A zero
/// length reads nothing. The bytes need not be UTF-8 or JSON.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn call(name_ptr: u32, name_len: u32, in_ptr: u32, in_len: u32) -> u64 {
    // SAFETY: the caller's contract above, passed on.
    let (name, input) = unsafe { (bytes(name_ptr, name_len), bytes(in_ptr, in_len)) };
    let answer = match (
        std::str::from_utf8(name),
        serde_json::from_slice::<Value>(input),
    ) {
        (Ok(name), Ok(input)) => hopsense_model::json::call(name, &input),
        (Err(e), _) => json!({ "error": format!("name: {e}") }),
        (_, Err(e)) => json!({ "error": format!("input: {e}") }),
    };
    let out = serde_json::to_vec(&answer)
        .unwrap_or_else(|_| br#"{"error":"answer: not encodable"}"#.to_vec())
        .into_boxed_slice();
    let len = out.len() as u64;
    let ptr = Box::into_raw(out).cast::<u8>() as u32;
    (u64::from(ptr) << 32) | len
}

/// The `len` bytes at `ptr`.
///
/// # Safety
/// `len` is zero, or those bytes lie within one live allocation, are
/// initialized, and are neither written nor freed for `'a`: what
/// `std::slice::from_raw_parts` asks of a slice of `u8`, which has no
/// alignment to keep.
unsafe fn bytes<'a>(ptr: u32, len: u32) -> &'a [u8] {
    if len == 0 {
        // No read, so no claim on `ptr`, which may then be anything.
        return &[];
    }
    // SAFETY: by the contract above; `ptr` is non-null because an
    // allocation of at least one byte starts there.
    unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) }
}
