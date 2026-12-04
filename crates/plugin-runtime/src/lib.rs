//! Sandbox engine for desktop plugins: the Boa guest is embedded and run by wasmi.

/// The compiled Boa guest (`wasm32-wasip1`), built by `build.rs`.
pub fn guest_wasm() -> &'static [u8] {
    include_bytes!(concat!(env!("OUT_DIR"), "/peppy_plugin_guest.wasm"))
}
