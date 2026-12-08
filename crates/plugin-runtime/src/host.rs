//! Host side of the guest ABI v1: the `peppy` imports, the allowlisted WASI stubs, and the
//! per-plugin store state. Every guest pointer and length is checked before use (S2).

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use peppy_plugin_api::{CallContext, HostDispatcher, HostError, HostErrorCode};
use rand::TryRng;
use serde::Deserialize;
use serde_json::{Value, json};
use wasmi::{Caller, Engine, Linker, Memory, ResourceLimiter, errors::LimiterError};

use crate::{
    executor::{HostJob, executor, unavailable},
    guest::{HOST_REQUEST_BYTES, HOST_RESPONSE_BYTES, MEMORY_LIMIT_BYTES, TABLE_LIMIT_ELEMENTS},
};

/// `errno` values returned to the guest for WASI calls we refuse.
const EFAULT: i32 = 21;
const EINVAL: i32 = 28;
const EFBIG: i32 = 27;
/// Most scatter-gather entries `fd_write` reads; the output is dropped, so this is a cap only.
const MAX_IOVECS: u32 = 16;
/// Largest `random_get` request.
const MAX_RANDOM_BYTES: usize = 256 * 1024;
/// Output that `fd_write` accepts per call; the output is dropped.
const MAX_WRITE_BYTES: u32 = 4 * 1024;

/// Per-plugin store state. The `ctx` is replaced at the start of every guest call.
pub(crate) struct HostState {
    dispatcher: Option<Arc<dyn HostDispatcher>>,
    pub ctx: CallContext,
    /// Cleared when the sandbox is torn down, so its queued host calls are skipped.
    pub alive: Arc<AtomicBool>,
    pub memory: Option<Memory>,
    pub deadline: Option<Instant>,
    pub timed_out: bool,
    /// A host response too large for the guest's buffer, waiting for `host_last_len` retry.
    pub pending: Option<Vec<u8>>,
    pub limits: GuestLimits,
}

impl HostState {
    pub fn new(
        dispatcher: Arc<dyn HostDispatcher>,
        ctx: CallContext,
        alive: Arc<AtomicBool>,
    ) -> Self {
        Self::with_dispatcher(Some(dispatcher), ctx, alive)
    }

    #[cfg(any(test, feature = "browser-engine", target_os = "emscripten"))]
    pub(crate) fn for_browser(ctx: CallContext) -> Self {
        Self::with_dispatcher(None, ctx, Arc::new(AtomicBool::new(true)))
    }

    fn with_dispatcher(
        dispatcher: Option<Arc<dyn HostDispatcher>>,
        ctx: CallContext,
        alive: Arc<AtomicBool>,
    ) -> Self {
        Self {
            dispatcher,
            ctx,
            alive,
            memory: None,
            deadline: None,
            timed_out: false,
            pending: None,
            limits: GuestLimits::default(),
        }
    }
}

/// Caps linear memory and tables. A refused growth is recorded, so the sandbox can report
/// `memory` even when the guest catches the failure and carries on.
#[derive(Default)]
pub(crate) struct GuestLimits {
    pub memory_denied: bool,
}

impl ResourceLimiter for GuestLimits {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool, LimiterError> {
        let allowed = desired <= MEMORY_LIMIT_BYTES && maximum.is_none_or(|max| desired <= max);
        if !allowed {
            self.memory_denied = true;
        }
        Ok(allowed)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool, LimiterError> {
        Ok(desired <= TABLE_LIMIT_ELEMENTS && maximum.is_none_or(|max| desired <= max))
    }

    fn instances(&self) -> usize {
        1
    }

    fn tables(&self) -> usize {
        1
    }

    fn memories(&self) -> usize {
        1
    }
}

/// Builds the linker with exactly the `peppy` imports and the WASI stubs of the allowlist.
pub(crate) fn linker(engine: &Engine) -> Result<Linker<HostState>, String> {
    let mut linker = Linker::new(engine);
    let map = |error: wasmi::errors::LinkerError| error.to_string();
    linker
        .func_wrap("peppy", "host_call", host_call)
        .map_err(map)?;
    linker
        .func_wrap("peppy", "host_last_len", host_last_len)
        .map_err(map)?;
    linker
        .func_wrap("wasi_snapshot_preview1", "random_get", random_get)
        .map_err(map)?;
    linker
        .func_wrap("wasi_snapshot_preview1", "clock_time_get", clock_time_get)
        .map_err(map)?;
    linker
        .func_wrap("wasi_snapshot_preview1", "fd_write", fd_write)
        .map_err(map)?;
    linker
        .func_wrap("wasi_snapshot_preview1", "environ_sizes_get", zero_sizes)
        .map_err(map)?;
    linker
        .func_wrap("wasi_snapshot_preview1", "environ_get", no_entries)
        .map_err(map)?;
    linker
        .func_wrap("wasi_snapshot_preview1", "args_sizes_get", zero_sizes)
        .map_err(map)?;
    linker
        .func_wrap("wasi_snapshot_preview1", "args_get", no_entries)
        .map_err(map)?;
    linker
        .func_wrap("wasi_snapshot_preview1", "proc_exit", proc_exit)
        .map_err(map)?;
    Ok(linker)
}

#[derive(Deserialize)]
struct HostRequest {
    method: String,
    #[serde(default)]
    args: Value,
}

#[derive(Clone, Copy, Debug)]
struct ReplyBuffer {
    pointer: u32,
    capacity: u32,
}

#[cfg(any(test, feature = "browser-engine", target_os = "emscripten"))]
#[derive(Debug)]
pub(crate) struct StorageGetTrap {
    pub(crate) key: String,
    buffer: ReplyBuffer,
}

#[cfg(any(test, feature = "browser-engine", target_os = "emscripten"))]
impl fmt::Display for StorageGetTrap {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("browser storage read")
    }
}

#[cfg(any(test, feature = "browser-engine", target_os = "emscripten"))]
impl wasmi::errors::HostError for StorageGetTrap {}

#[cfg(any(test, feature = "browser-engine", target_os = "emscripten"))]
fn suspend_storage_get(
    request: HostRequest,
    buffer: ReplyBuffer,
) -> Result<Option<Vec<u8>>, wasmi::Error> {
    use peppy_plugin_api::StorageKeyArgs;

    if request.method != "storage.get" {
        return Ok(Some(encode_response(Err(unavailable(
            "host call not available",
        )))));
    }
    if request.args.is_object()
        && let Ok(StorageKeyArgs { key }) = serde_json::from_value(request.args)
        && (1..=128).contains(&key.len())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
    {
        return Err(wasmi::Error::host(StorageGetTrap { key, buffer }));
    }
    Ok(Some(encode_response(Err(HostError {
        code: HostErrorCode::InvalidArgs,
        message: "storage key is invalid".to_owned(),
    }))))
}

#[cfg(any(test, feature = "browser-engine", target_os = "emscripten"))]
pub(crate) fn complete_storage_get(
    store: &mut wasmi::Store<HostState>,
    request: &StorageGetTrap,
    result: Result<Option<Value>, HostError>,
) -> i32 {
    let response = encode_response(result.map(|value| json!({ "value": value })));
    if response.len() > request.buffer.capacity as usize {
        store.data_mut().pending = Some(response);
        return -1;
    }
    let Some(memory) = store.data().memory else {
        return -2;
    };
    match memory.write(store, request.buffer.pointer as usize, &response) {
        Ok(()) => i32::try_from(response.len()).unwrap_or(-2),
        Err(_) => -2,
    }
}

/// The guest's wait ended at the call deadline. Raised as a trap; the sandbox classifies it as a
/// timeout because `HostState::timed_out` is set.
#[derive(Debug)]
struct DeadlinePassed;

impl fmt::Display for DeadlinePassed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("host call deadline passed")
    }
}

impl wasmi::errors::HostError for DeadlinePassed {}

/// `peppy.host_call(req_ptr, req_len, out_ptr, out_cap) -> i32`: `>= 0` bytes written, `-1` when
/// the buffer is too small (size via `host_last_len`), `-2` on a host error. Traps with a timeout
/// when the call's deadline passes while the host call is outstanding.
fn host_call(
    mut caller: Caller<'_, HostState>,
    req_ptr: u32,
    req_len: u32,
    out_ptr: u32,
    out_cap: u32,
) -> Result<i32, wasmi::Error> {
    if let Some(pending) = caller.data_mut().pending.take() {
        if pending.len() <= out_cap as usize {
            return Ok(write_response(&mut caller, out_ptr, &pending));
        }
        caller.data_mut().pending = Some(pending);
        return Ok(-1);
    }
    let Some(memory) = caller.data().memory else {
        return Ok(-2);
    };
    if req_len as usize > HOST_REQUEST_BYTES {
        return Ok(-2);
    }
    let mut request = vec![0u8; req_len as usize];
    if memory
        .read(&caller, req_ptr as usize, &mut request)
        .is_err()
    {
        return Ok(-2);
    }
    let buffer = ReplyBuffer {
        pointer: out_ptr,
        capacity: out_cap,
    };
    let Some(response) = dispatch_request(&mut caller, &request, buffer)? else {
        return Ok(-2);
    };
    if response.len() <= buffer.capacity as usize {
        Ok(write_response(&mut caller, buffer.pointer, &response))
    } else {
        caller.data_mut().pending = Some(response);
        Ok(-1)
    }
}

/// Runs one native request up to the call deadline, or suspends a typed browser request.
/// `Ok(None)` means no host answer is available; a trap suspends or ends the call.
fn dispatch_request(
    caller: &mut Caller<'_, HostState>,
    request: &[u8],
    #[cfg(any(test, feature = "browser-engine", target_os = "emscripten"))] buffer: ReplyBuffer,
    #[cfg(not(any(test, feature = "browser-engine", target_os = "emscripten")))] _: ReplyBuffer,
) -> Result<Option<Vec<u8>>, wasmi::Error> {
    let Some(deadline) = caller.data().deadline else {
        return Ok(None);
    };
    if Instant::now() >= deadline {
        return Err(deadline_passed(caller));
    }
    let encoded = match serde_json::from_slice::<HostRequest>(request) {
        Ok(request) => {
            let state = caller.data();
            let Some(dispatcher) = state.dispatcher.as_ref() else {
                #[cfg(any(test, feature = "browser-engine", target_os = "emscripten"))]
                return suspend_storage_get(request, buffer);
                #[cfg(not(any(test, feature = "browser-engine", target_os = "emscripten")))]
                return Ok(None);
            };
            let cancelled = Arc::new(AtomicBool::new(false));
            let (reply, answer) = mpsc::sync_channel(1);
            let job = HostJob {
                sandbox_alive: Arc::clone(&state.alive),
                cancelled: Arc::clone(&cancelled),
                dispatcher: Arc::clone(dispatcher),
                ctx: state.ctx.clone(),
                method: request.method,
                args: request.args,
                deadline,
                reply,
            };
            match executor().and_then(|pool| pool.submit(job)) {
                Err(error) => encode_response(Err(error)),
                Ok(()) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    match answer.recv_timeout(remaining) {
                        Ok(result) => encode_response(result),
                        Err(RecvTimeoutError::Timeout) => {
                            cancelled.store(true, Ordering::SeqCst);
                            return Err(deadline_passed(caller));
                        }
                        Err(RecvTimeoutError::Disconnected) => {
                            encode_response(Err(unavailable("host call failed")))
                        }
                    }
                }
            }
        }
        Err(_) => encode_response(Err(HostError {
            code: HostErrorCode::InvalidArgs,
            message: "host request is not valid JSON".to_owned(),
        })),
    };
    Ok(Some(encoded))
}

/// Marks the call as timed out and returns the trap that ends the guest.
fn deadline_passed(caller: &mut Caller<'_, HostState>) -> wasmi::Error {
    caller.data_mut().timed_out = true;
    wasmi::Error::host(DeadlinePassed)
}

/// Encodes a host answer in the guest's `{ok, value}` / `{ok:false, error}` envelope
/// (contracts-plugins.md §5). An answer over the response cap becomes `limit_exceeded`.
pub(crate) fn encode_response(result: Result<Value, HostError>) -> Vec<u8> {
    let encoded = envelope(result);
    if encoded.len() <= HOST_RESPONSE_BYTES {
        return encoded;
    }
    envelope(Err(HostError {
        code: HostErrorCode::LimitExceeded,
        message: "host response exceeds 1.5 MiB".to_owned(),
    }))
}

fn envelope(result: Result<Value, HostError>) -> Vec<u8> {
    let value = match result {
        Ok(value) => json!({ "ok": true, "value": value }),
        Err(error) => json!({
            "ok": false,
            "error": {
                "code": error.code,
                "message": error.message,
            },
        }),
    };
    serde_json::to_vec(&value).unwrap_or_else(|_| {
        b"{\"ok\":false,\"error\":{\"code\":\"unavailable\",\"message\":\"encoding failed\"}}"
            .to_vec()
    })
}

/// Writes a response into the guest buffer; `-2` when the guest's range is invalid.
fn write_response(caller: &mut Caller<'_, HostState>, out_ptr: u32, bytes: &[u8]) -> i32 {
    let Some(memory) = caller.data().memory else {
        return -2;
    };
    if memory.write(caller, out_ptr as usize, bytes).is_err() {
        return -2;
    }
    i32::try_from(bytes.len()).unwrap_or(-2)
}

fn host_last_len(caller: Caller<'_, HostState>) -> u32 {
    caller.data().pending.as_ref().map_or(0, |pending| {
        u32::try_from(pending.len()).unwrap_or(u32::MAX)
    })
}

fn random_get(mut caller: Caller<'_, HostState>, buf: u32, len: u32) -> i32 {
    if len as usize > MAX_RANDOM_BYTES {
        return EINVAL;
    }
    let Some(memory) = caller.data().memory else {
        return EFAULT;
    };
    let mut bytes = vec![0u8; len as usize];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .expect("OS randomness unavailable");
    match memory.write(&mut caller, buf as usize, &bytes) {
        Ok(()) => 0,
        Err(_) => EFAULT,
    }
}

fn clock_time_get(
    mut caller: Caller<'_, HostState>,
    _clock_id: u32,
    _precision: u64,
    time_ptr: u32,
) -> i32 {
    let Some(memory) = caller.data().memory else {
        return EFAULT;
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
        });
    match memory.write(&mut caller, time_ptr as usize, &nanos.to_le_bytes()) {
        Ok(()) => 0,
        Err(_) => EFAULT,
    }
}

/// `fd_write` drops the output (no file descriptors are granted) and reports it as written.
fn fd_write(
    mut caller: Caller<'_, HostState>,
    _fd: u32,
    iovs: u32,
    iovs_len: u32,
    written_ptr: u32,
) -> i32 {
    let Some(memory) = caller.data().memory else {
        return EFAULT;
    };
    if iovs_len > MAX_IOVECS {
        return EINVAL;
    }
    let mut total: u32 = 0;
    for index in 0..iovs_len {
        let mut entry = [0u8; 8];
        let offset = iovs as usize + index as usize * 8;
        if memory.read(&caller, offset, &mut entry).is_err() {
            return EFAULT;
        }
        let length = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
        total = total.saturating_add(length);
    }
    if total > MAX_WRITE_BYTES {
        return EFBIG;
    }
    match memory.write(&mut caller, written_ptr as usize, &total.to_le_bytes()) {
        Ok(()) => 0,
        Err(_) => EFAULT,
    }
}

/// `environ_sizes_get` and `args_sizes_get`: no environment and no arguments.
fn zero_sizes(mut caller: Caller<'_, HostState>, count_ptr: u32, size_ptr: u32) -> i32 {
    let Some(memory) = caller.data().memory else {
        return EFAULT;
    };
    let zero = 0u32.to_le_bytes();
    if memory
        .write(&mut caller, count_ptr as usize, &zero)
        .is_err()
        || memory.write(&mut caller, size_ptr as usize, &zero).is_err()
    {
        return EFAULT;
    }
    0
}

/// `environ_get` and `args_get`: nothing to copy.
fn no_entries(_caller: Caller<'_, HostState>, _pointers: u32, _buffer: u32) -> i32 {
    0
}

/// `proc_exit` traps the instance; the sandbox then stops.
fn proc_exit(_caller: Caller<'_, HostState>, code: i32) -> Result<(), wasmi::Error> {
    Err(wasmi::Error::i32_exit(code))
}
