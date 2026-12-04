//! Boa guest for the plugin runtime, ABI v1 (see decisions.md, W0-SEC S2).
//!
//! The Rust side is a thin shim: it owns the per-call arena, moves JSON text between the host
//! and the JavaScript runtime in `prelude.js`, and forwards `host_call` requests. Every byte the
//! host reads is bounds-checked on the host side; this module trusts only the host's pointers.

use std::cell::{Cell, RefCell};

use boa_engine::{Context, JsObject, JsString, JsValue, NativeFunction, Source};

/// Hard ceiling for any buffer the host may ask the arena for, or any request or response the
/// guest accepts. It is the largest inbound channel in contracts-plugins.md §8 (`host_call`
/// response, 1.5 MiB); each channel's own smaller cap is enforced by the host.
const MAX_BUFFER_BYTES: u32 = 1536 * 1024;
/// Total bytes the arena may hold between two resets.
const MAX_ARENA_BYTES: usize = 4 * 1024 * 1024;
/// First response buffer for `host_call`; a larger answer is fetched with `host_last_len`.
const INITIAL_RESPONSE_BYTES: usize = 16 * 1024;
/// JavaScript call depth that throws `RangeError` long before the wasm stack runs out.
const RECURSION_LIMIT: usize = 400;
const PRELUDE: &str = include_str!("prelude.js");

#[link(wasm_import_module = "peppy")]
unsafe extern "C" {
    fn host_call(req_ptr: u32, req_len: u32, out_ptr: u32, out_cap: u32) -> i32;
    fn host_last_len() -> u32;
}

/// Per-call arena: buffers handed to the host, freed by `peppy_reset`.
#[derive(Default)]
struct Arena {
    buffers: Vec<Vec<u8>>,
    bytes: usize,
}

struct Runtime {
    api: JsObject,
    context: Context,
}

thread_local! {
    static ARENA: RefCell<Arena> = RefCell::new(Arena::default());
    static RESULT: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
    static RUNTIME: RefCell<Option<Runtime>> = const { RefCell::new(None) };
}

/// Stores `bytes` in the arena and returns their guest address, or `None` past the arena cap.
fn arena_store(bytes: Vec<u8>) -> Option<u32> {
    ARENA.with(|arena| {
        let mut arena = arena.borrow_mut();
        if arena.bytes.saturating_add(bytes.len()) > MAX_ARENA_BYTES {
            return None;
        }
        let mut buffer = bytes;
        let pointer = buffer.as_mut_ptr() as usize as u32;
        arena.bytes += buffer.len();
        arena.buffers.push(buffer);
        Some(pointer)
    })
}

/// Boa's `Atomics.wait` reaches `thread::sleep`, and wasi-libc's sleep functions reach WASI
/// `poll_oneoff`. The ABI allows no poll import (S2), so the sleep entry points are defined here
/// and always fail with `ENOSYS` (52). The prelude removes `Atomics` before plugin code runs.
#[unsafe(no_mangle)]
pub extern "C" fn nanosleep(_request: u32, _remainder: u32) -> i32 {
    52
}

/// See [`nanosleep`].
#[unsafe(no_mangle)]
pub extern "C" fn clock_nanosleep(_clock: i32, _flags: i32, _request: u32, _remainder: u32) -> i32 {
    52
}

/// The guest is single-threaded, so yielding has nothing to run; defined here so that wasi-libc
/// does not import `sched_yield` (not on the S2 allowlist).
#[unsafe(no_mangle)]
pub extern "C" fn sched_yield() -> i32 {
    0
}

/// Allocates `len` zeroed bytes in guest memory for the host to write into.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_alloc(len: u32) -> u32 {
    if len > MAX_BUFFER_BYTES {
        return 0;
    }
    arena_store(vec![0; len as usize]).unwrap_or(0)
}

/// Resets the per-call arena and the result slot.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_reset() {
    ARENA.with(|arena| *arena.borrow_mut() = Arena::default());
    RESULT.with(|result| result.set((0, 0)));
}

/// Evaluates `main.js` and reports the registered handlers as JSON. Status 0 means a result is
/// available; any other status is a protocol failure.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_init(ptr: u32, len: u32) -> i32 {
    run_entry("init", ptr, len)
}

/// Runs one render, action or run entry point. Status 0 means a result is available.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_call(ptr: u32, len: u32) -> i32 {
    run_entry("call", ptr, len)
}

/// Address of the last result buffer, or 0 when none.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_result_ptr() -> u32 {
    RESULT.with(|result| result.get().0)
}

/// Length of the last result buffer, or 0 when none.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_result_len() -> u32 {
    RESULT.with(|result| result.get().1)
}

/// Shared body of `peppy_init` and `peppy_call`: takes the JSON input, calls the JS entry point
/// and stores its JSON text as the result.
fn run_entry(entry: &str, ptr: u32, len: u32) -> i32 {
    if len > MAX_BUFFER_BYTES {
        return 1;
    }
    // SAFETY: the host wrote `len` bytes at `ptr` into a buffer returned by `peppy_alloc`
    // during this call; the host bounds-checks both before invoking this export.
    let input = unsafe { std::slice::from_raw_parts(ptr as usize as *const u8, len as usize) };
    let Ok(text) = std::str::from_utf8(input) else {
        return 1;
    };
    let Some(output) = with_runtime(entry, text) else {
        return 1;
    };
    let length = output.len() as u32;
    match arena_store(output.into_bytes()) {
        Some(pointer) => {
            RESULT.with(|result| result.set((pointer, length)));
            0
        }
        None => 1,
    }
}

/// Runs `entry` (`init` or `call`) in the JavaScript runtime, creating it on `init`.
fn with_runtime(entry: &str, text: &str) -> Option<String> {
    RUNTIME.with(|cell| {
        let mut slot = cell.borrow_mut();
        if entry == "init" {
            *slot = Some(create_runtime()?);
        }
        let runtime = slot.as_mut()?;
        let method = runtime
            .api
            .get(JsString::from(entry), &mut runtime.context)
            .ok()?;
        let method = method.as_callable()?;
        let argument = JsValue::from(JsString::from(text));
        // An error that escapes the JavaScript wrapper (for example Boa's runtime recursion limit,
        // which JavaScript cannot catch) is reported as a handler error, not a protocol failure.
        match method.call(&JsValue::undefined(), &[argument], &mut runtime.context) {
            Ok(result) => Some(result.as_string()?.to_std_string_escaped()),
            Err(error) => Some(handler_failure(&error.to_string())),
        }
    })
}

/// The `{ok:false}` envelope for an error raised outside the JavaScript wrapper.
fn handler_failure(message: &str) -> String {
    let message: String = message.chars().take(500).collect();
    serde_json::json!({ "ok": false, "error": { "code": "handler_threw", "message": message } })
        .to_string()
}

/// Builds the JavaScript runtime: evaluates the prelude and hands it the native host function.
fn create_runtime() -> Option<Runtime> {
    let mut context = Context::default();
    context
        .runtime_limits_mut()
        .set_recursion_limit(RECURSION_LIMIT);
    let factory = context.eval(Source::from_bytes(PRELUDE)).ok()?;
    let factory = factory.as_callable()?;
    let host = NativeFunction::from_fn_ptr(native_host_call).to_js_function(context.realm());
    let api = factory
        .call(&JsValue::undefined(), &[host.into()], &mut context)
        .ok()?
        .as_object()?;
    Some(Runtime { api, context })
}

/// The JavaScript-visible `host_call`: takes the request JSON text and returns the response JSON
/// text. Protocol failures become `unavailable` responses so the runtime never throws here.
fn native_host_call(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> boa_engine::JsResult<JsValue> {
    let request = args
        .first()
        .cloned()
        .unwrap_or_default()
        .to_string(context)?
        .to_std_string_escaped();
    let response = host_call_text(request.as_bytes());
    Ok(JsValue::from(JsString::from(response.as_str())))
}

/// Calls the host with `request` and returns the response text, retrying once with the
/// size the host reports when the first buffer is too small.
fn host_call_text(request: &[u8]) -> String {
    let Ok(request_length) = u32::try_from(request.len()) else {
        return unavailable();
    };
    if request_length > MAX_BUFFER_BYTES {
        return unavailable();
    }
    let request_pointer = request.as_ptr() as usize as u32;
    let mut capacity = INITIAL_RESPONSE_BYTES;
    for _ in 0..2 {
        let mut response = vec![0u8; capacity];
        let capacity_u32 = capacity as u32;
        let pointer = response.as_mut_ptr() as usize as u32;
        // SAFETY: `request` and `response` are live allocations of the stated lengths for the
        // duration of the call; the host copies from and writes into them through checked access.
        let written = unsafe { host_call(request_pointer, request_length, pointer, capacity_u32) };
        if written >= 0 {
            response.truncate(written as usize);
            return String::from_utf8(response).unwrap_or_else(|_| unavailable());
        }
        if written != -1 {
            return unavailable();
        }
        // SAFETY: plain import with no pointer arguments.
        let needed = unsafe { host_last_len() };
        if needed <= capacity_u32 || needed > MAX_BUFFER_BYTES {
            return unavailable();
        }
        capacity = needed as usize;
    }
    unavailable()
}

fn unavailable() -> String {
    r#"{"ok":false,"error":{"code":"unavailable","message":"host call failed"}}"#.to_owned()
}
