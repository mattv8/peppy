//! Boa guest for the plugin runtime, ABI v1 (see decisions.md, W0-SEC S2).
//!
//! Skeleton: every export and import is named as specified, but the bodies are stubs
//! that W2-P-RT replaces. `peppy_alloc` leaks its buffer until then.

#[link(wasm_import_module = "peppy")]
unsafe extern "C" {
    fn host_call(req_ptr: u32, req_len: u32, out_ptr: u32, out_cap: u32) -> i32;
    fn host_last_len() -> u32;
}

/// Allocates `len` bytes in guest memory and returns the pointer for the host to write into.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_alloc(len: u32) -> u32 {
    let mut buffer: Vec<u8> = Vec::with_capacity(len as usize);
    let pointer = buffer.as_mut_ptr() as u32;
    std::mem::forget(buffer);
    pointer
}

/// Resets the per-call arena. Stub.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_reset() {}

/// Loads a plugin's `main.js` from guest memory. Stub: always reports success.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_init(_ptr: u32, _len: u32) -> i32 {
    0
}

/// Runs one render or action entry point. Stub: always reports success with no result.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_call(_ptr: u32, _len: u32) -> i32 {
    keep_host_imports_linked();
    0
}

/// Pointer to the last result buffer. Stub.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_result_ptr() -> u32 {
    0
}

/// Length of the last result buffer. Stub.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_result_len() -> u32 {
    0
}

/// Keeps the host import references in the module; the import set is validated by build.rs.
fn keep_host_imports_linked() {
    let call = host_call as unsafe extern "C" fn(u32, u32, u32, u32) -> i32;
    let last = host_last_len as unsafe extern "C" fn() -> u32;
    std::hint::black_box((call, last));
}

/// Links the Boa engine so the dependency is real; the engine is not yet driven.
pub fn engine_context() -> boa_engine::Context {
    boa_engine::Context::default()
}
