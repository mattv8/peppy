//! Sandbox engine for desktop plugins: the Boa guest is embedded and run by wasmi.
//!
//! One [`PluginSandbox`] per plugin runs on its own thread, with a bounded queue. The guest
//! module is compiled once per process. Host calls run on one shared pool of four workers and
//! are forwarded to the caller's [`peppy_plugin_api::HostDispatcher`] with the invocation's
//! remaining deadline.

mod error;
mod executor;
mod guest;
mod host;
mod sandbox;
mod validate;

#[cfg(test)]
mod tests;

pub use error::RuntimeError;
pub use guest::{
    ACTION_OUTPUT_BYTES, ALLOWED_IMPORTS, CALL_DEADLINE, CALL_INPUT_BYTES, FUEL_PER_CALL,
    HOST_REQUEST_BYTES, HOST_RESPONSE_BYTES, INIT_DEADLINE, INIT_INPUT_BYTES, INIT_SOURCE_BYTES,
    MEMORY_LIMIT_BYTES, RENDER_OUTPUT_BYTES, TABLE_LIMIT_ELEMENTS, TREE_BYTES,
};
#[cfg(any(test, feature = "browser-engine", target_os = "emscripten"))]
pub use sandbox::{BrowserPlugin, BrowserStep, BrowserStorageGet, StorageRequestId};
pub use sandbox::{GuestHandlers, PluginSandbox, QUEUE_CAPACITY, RuntimeFailure, SandboxSpec};
pub use validate::validate_action_result;

/// The compiled Boa guest (`wasm32-wasip1`), built and validated by `build.rs`.
pub fn guest_wasm() -> &'static [u8] {
    include_bytes!(concat!(env!("OUT_DIR"), "/peppy_plugin_guest.wasm"))
}
