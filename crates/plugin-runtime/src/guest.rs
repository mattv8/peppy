//! The compiled guest: one wasmi engine and one validated module per process (decisions.md
//! "Plugin engine", W0-SEC S1/S2). wasmi is an interpreter with fuel metering; there is no native
//! JavaScript fallback and no JIT.

use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

use wasmi::{CompilationMode, Config, Engine, ExternType, Linker, Module, Store};

use crate::error::RuntimeError;

/// Total fuel one guest call may use (`init`, `render`, `action` or `run`). A secondary cap: the
/// wall deadline ends a call first on a slow host. Calibrated on Apple Silicon, release build:
/// about 9.0e9 fuel per second (`lanes/W2-P-RT.md`, measurement test).
pub const FUEL_PER_CALL: u64 = 18_000_000_000;
/// Wall-clock budget for one guest call, shared by every host call it makes.
pub const CALL_DEADLINE: Duration = Duration::from_secs(2);
/// Wall-clock budget for `init`, which parses the whole source (up to 1 MiB) once per load.
pub const INIT_DEADLINE: Duration = Duration::from_secs(5);
/// Linear-memory cap for one plugin instance.
pub const MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
/// Largest number of table elements one plugin instance may hold.
pub const TABLE_LIMIT_ELEMENTS: usize = 10_000;

/// Transport caps (contracts-plugins.md §8), checked at each channel.
/// `peppy_init` input, including the manifest.
pub const INIT_INPUT_BYTES: usize = 1_310_720;
/// `peppy_init` input: the plugin source.
pub const INIT_SOURCE_BYTES: usize = 1_048_576;
/// `peppy_call` input.
pub const CALL_INPUT_BYTES: usize = 262_144;
/// `peppy_call` output for `render`; the serialized tree is capped by [`TREE_BYTES`]. Init output
/// uses the same cap.
pub const RENDER_OUTPUT_BYTES: usize = 327_680;
/// Serialized UI tree returned by `render`.
pub const TREE_BYTES: usize = 262_144;
/// `peppy_call` output for `action` and `run`.
pub const ACTION_OUTPUT_BYTES: usize = 1_572_864;
/// `host_call` request.
pub const HOST_REQUEST_BYTES: usize = 524_288;
/// `host_call` response, including the `{ok, value}` envelope.
pub const HOST_RESPONSE_BYTES: usize = 1_572_864;

/// Wasm operand-stack cap in value slots (about 2 MiB).
const MAX_STACK_HEIGHT: usize = 256 * 1024;
/// Wasm call depth cap; Boa recursion is limited well below this by the JavaScript runtime.
const MAX_CALL_DEPTH: usize = 16_384;
/// Fuel slices per second of wall time: the wall deadline is checked between slices.
const SLICES_PER_SECOND: u64 = 20;
/// Lowest fuel rate accepted from calibration.
const FUEL_PER_SECOND_FLOOR: u64 = 100_000_000;
/// How long calibration runs the spin loop before it reads the fuel rate.
const CALIBRATION_WINDOW: Duration = Duration::from_millis(20);
/// Upper bound on the fuel calibration may grant the spin loop.
const MAX_CALIBRATION_FUEL: u64 = 1 << 40;
/// `(func (export "spin") (loop (br 0)))`: a guest loop that only ends when it runs out of fuel.
const SPIN_WASM: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // header
    0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type: () -> ()
    0x03, 0x02, 0x01, 0x00, // function 0 has type 0
    0x07, 0x08, 0x01, 0x04, 0x73, 0x70, 0x69, 0x6e, 0x00, 0x00, // export "spin"
    0x0a, 0x09, 0x01, 0x07, 0x00, 0x03, 0x40, 0x0c, 0x00, 0x0b, 0x0b, // code: loop, br 0
];

/// The only imports a guest may declare (S2). Any other module or field fails validation.
pub const ALLOWED_IMPORTS: &[(&str, &str)] = &[
    ("peppy", "host_call"),
    ("peppy", "host_last_len"),
    ("wasi_snapshot_preview1", "random_get"),
    ("wasi_snapshot_preview1", "clock_time_get"),
    ("wasi_snapshot_preview1", "fd_write"),
    ("wasi_snapshot_preview1", "environ_sizes_get"),
    ("wasi_snapshot_preview1", "environ_get"),
    ("wasi_snapshot_preview1", "args_sizes_get"),
    ("wasi_snapshot_preview1", "args_get"),
    ("wasi_snapshot_preview1", "proc_exit"),
];

/// The engine and the validated module, shared by every sandbox in the process.
pub struct CompiledGuest {
    pub engine: Engine,
    pub module: Module,
}

/// Compiles the embedded guest once per process.
pub fn compiled_guest() -> Result<&'static CompiledGuest, RuntimeError> {
    static GUEST: OnceLock<Result<CompiledGuest, RuntimeError>> = OnceLock::new();
    GUEST
        .get_or_init(|| compile(crate::guest_wasm()))
        .as_ref()
        .map_err(Clone::clone)
}

/// Builds the wasmi engine and validates the module's import list against the allowlist.
pub fn compile(bytes: &[u8]) -> Result<CompiledGuest, RuntimeError> {
    let engine = Engine::new(&engine_config());
    let module = Module::new(&engine, bytes)
        .map_err(|error| RuntimeError::InvalidGuest(error.to_string()))?;
    validate_imports(&module)?;
    Ok(CompiledGuest { engine, module })
}

/// Fuel the host grants per wall-clock second, measured once per process.
pub fn fuel_per_second() -> u64 {
    static RATE: OnceLock<u64> = OnceLock::new();
    *RATE.get_or_init(|| measure_fuel_per_second(SPIN_WASM).unwrap_or(FUEL_PER_SECOND_FLOOR))
}

/// Fuel granted per slice: about 50 ms of guest work at the measured rate.
pub fn fuel_slice() -> u64 {
    (fuel_per_second() / SLICES_PER_SECOND).max(1)
}

fn engine_config() -> Config {
    let mut config = Config::default();
    // Eager translation: with the default lazy mode, wasmi charges a function's translation fuel
    // to the first call that reaches it. A slice that runs out mid-translation then returns an
    // unresumable error, so a call's outcome would depend on the calibrated slice size.
    config
        .consume_fuel(true)
        .compilation_mode(CompilationMode::Eager)
        .set_max_stack_height(MAX_STACK_HEIGHT)
        .set_max_recursion_depth(MAX_CALL_DEPTH);
    config
}

/// Runs the spin loop with doubling fuel until it has run for the calibration window.
fn measure_fuel_per_second(bytes: &[u8]) -> Option<u64> {
    let engine = Engine::new(&engine_config());
    let module = Module::new(&engine, bytes).ok()?;
    let mut store = Store::new(&engine, ());
    let instance = Linker::<()>::new(&engine)
        .instantiate_and_start(&mut store, &module)
        .ok()?;
    let spin = instance.get_typed_func::<(), ()>(&store, "spin").ok()?;
    let mut budget = 1_000_000_u64;
    loop {
        store.set_fuel(budget).ok()?;
        let started = Instant::now();
        // The loop never returns; it ends by running out of fuel.
        let _ = spin.call(&mut store, ());
        let elapsed = started.elapsed();
        if elapsed >= CALIBRATION_WINDOW || budget >= MAX_CALIBRATION_FUEL {
            let seconds = elapsed.as_secs_f64().max(1e-9);
            return Some((budget as f64 / seconds) as u64);
        }
        budget *= 2;
    }
}

fn validate_imports(module: &Module) -> Result<(), RuntimeError> {
    for import in module.imports() {
        let allowed = ALLOWED_IMPORTS.iter().any(|(allowed_module, field)| {
            *allowed_module == import.module() && *field == import.name()
        });
        let is_function = matches!(import.ty(), ExternType::Func(_));
        if !allowed || !is_function {
            return Err(RuntimeError::ImportNotAllowed(format!(
                "{}.{}",
                import.module(),
                import.name()
            )));
        }
    }
    Ok(())
}
