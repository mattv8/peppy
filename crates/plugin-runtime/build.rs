//! Builds the Boa guest for `wasm32-wasip1`, validates the module and copies it into `OUT_DIR`.

use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const GUEST_ARTIFACT: &str = "peppy_plugin_guest.wasm";
const FETCH_COMMAND: &str =
    "cargo fetch --locked --manifest-path crates/plugin-runtime/guest/Cargo.toml";
/// 64 MiB in 64 KiB wasm pages.
const MAX_MEMORY_PAGES: u32 = 1024;
/// `DYLD_FALLBACK_LIBRARY_PATH` is needed on macOS: cargo sets it so the toolchain's `rust-lld`
/// can load `libLLVM.dylib`, and without it the guest link aborts. It is a loader search path only.
const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "RUSTUP_HOME",
    "CARGO_HOME",
    "RUSTUP_TOOLCHAIN",
    "DYLD_FALLBACK_LIBRARY_PATH",
];
/// Windows has no `HOME`; cargo, rustup and the linker need these to locate profiles and temp space.
/// Host build scripts link with MSVC, which rustc finds through the Visual Studio installer
/// (`vswhere` under `ProgramFiles(x86)`, instance data under `ProgramData`) or a developer prompt's
/// variables. Without them it falls back to the first `link.exe` on `PATH`, which on CI runners is
/// Git's coreutils `link`. These are system and toolchain locations only, never credentials.
#[cfg(windows)]
const WINDOWS_ENV_ALLOWLIST: &[&str] = &[
    "USERPROFILE",
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ComSpec",
    "PATHEXT",
    "TEMP",
    "TMP",
    "LOCALAPPDATA",
    "APPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "PROCESSOR_ARCHITECTURE",
    "PROCESSOR_ARCHITEW6432",
    "NUMBER_OF_PROCESSORS",
    "VSINSTALLDIR",
    "VCINSTALLDIR",
    "VCToolsInstallDir",
    "VCToolsVersion",
    "VisualStudioVersion",
    "WindowsSdkDir",
    "WindowsSDKVersion",
    "UniversalCRTSdkDir",
    "UCRTVersion",
    "INCLUDE",
    "LIB",
    "LIBPATH",
];
#[cfg(not(windows))]
const WINDOWS_ENV_ALLOWLIST: &[&str] = &[];
const PEPPY_IMPORTS: &[&str] = &["host_call", "host_last_len"];
const WASI_IMPORTS: &[&str] = &[
    "random_get",
    "clock_time_get",
    "fd_write",
    "environ_sizes_get",
    "environ_get",
    "args_sizes_get",
    "args_get",
    "proc_exit",
];

fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("out dir"));
    let guest_dir = manifest_dir.join("guest");

    for path in [
        "guest/src",
        "guest/Cargo.toml",
        "guest/Cargo.lock",
        "guest/.cargo",
        "../../rust-toolchain.toml",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }

    let artifact = build_guest(&guest_dir);
    let bytes = fs::read(&artifact).expect("read built plugin guest");
    if let Err(reason) = validate_module(&bytes) {
        panic!("plugin guest failed validation: {reason}");
    }
    fs::write(out_dir.join(GUEST_ARTIFACT), &bytes).expect("copy validated guest into OUT_DIR");
}

/// Runs an offline, locked nested build of the guest with an allowlisted environment.
///
/// The guest keeps its default target directory, and `.cargo/config.toml` in the guest
/// directory applies because the nested cargo runs from there.
fn build_guest(guest_dir: &Path) -> PathBuf {
    let cargo: OsString = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let mut command = Command::new(cargo);
    command
        .current_dir(guest_dir)
        .args([
            "build",
            "--release",
            "--locked",
            "--offline",
            "--target",
            "wasm32-wasip1",
            "--manifest-path",
        ])
        .arg(guest_dir.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(guest_dir.join("target"))
        .env_clear();
    for key in ENV_ALLOWLIST.iter().chain(WINDOWS_ENV_ALLOWLIST) {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    let status = command
        .status()
        .expect("spawn nested cargo for the plugin guest");
    if !status.success() {
        panic!(
            "plugin guest build failed ({status}); if sources are missing, run: {FETCH_COMMAND}"
        );
    }
    guest_dir
        .join("target/wasm32-wasip1/release")
        .join(GUEST_ARTIFACT)
}

/// Checks the import allowlist and the single memory's maximum (decisions.md, W0-SEC S2/S3).
fn validate_module(bytes: &[u8]) -> Result<(), String> {
    let mut reader = Reader::new(bytes);
    if reader.take(8)? != [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00] {
        return Err("not a wasm 1.0 module".into());
    }
    let mut memories = 0u32;
    while !reader.is_empty() {
        let id = reader.byte()?;
        let size = reader.u32()? as usize;
        let mut section = Reader::new(reader.take(size)?);
        match id {
            2 => validate_imports(&mut section)?,
            5 => {
                for _ in 0..section.u32()? {
                    validate_memory_limits(&mut section)?;
                    memories += 1;
                }
            }
            _ => {}
        }
    }
    if memories != 1 {
        return Err(format!("expected exactly one memory, found {memories}"));
    }
    Ok(())
}

fn validate_imports(section: &mut Reader) -> Result<(), String> {
    for _ in 0..section.u32()? {
        let module = section.name()?;
        let field = section.name()?;
        let kind = section.byte()?;
        if kind != 0 {
            return Err(format!("import {module}.{field} is not a function"));
        }
        section.u32()?; // type index
        let allowed = match module {
            "peppy" => PEPPY_IMPORTS.contains(&field),
            "wasi_snapshot_preview1" => WASI_IMPORTS.contains(&field),
            _ => false,
        };
        if !allowed {
            return Err(format!("import {module}.{field} is not on the allowlist"));
        }
    }
    Ok(())
}

fn validate_memory_limits(section: &mut Reader) -> Result<(), String> {
    let flags = section.byte()?;
    if flags > 1 {
        return Err(format!(
            "memory limit flags {flags:#x} use unsupported features"
        ));
    }
    let minimum = section.u32()?;
    if flags == 0 {
        return Err("memory has no declared maximum".into());
    }
    let maximum = section.u32()?;
    if maximum > MAX_MEMORY_PAGES || minimum > maximum {
        return Err(format!(
            "memory maximum {maximum} pages exceeds {MAX_MEMORY_PAGES}"
        ));
    }
    Ok(())
}

/// Minimal bounds-checked wasm binary reader; only what validation needs.
struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn is_empty(&self) -> bool {
        self.position >= self.bytes.len()
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], String> {
        let end = self.position.checked_add(count).ok_or("length overflow")?;
        let slice = self
            .bytes
            .get(self.position..end)
            .ok_or("truncated module")?;
        self.position = end;
        Ok(slice)
    }

    fn byte(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, String> {
        let mut value: u32 = 0;
        for shift in (0..35).step_by(7) {
            let byte = self.byte()?;
            if shift == 28 && byte & 0xf0 != 0 {
                return Err("LEB128 u32 overflow".into());
            }
            value |= u32::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("LEB128 u32 too long".into())
    }

    fn name(&mut self) -> Result<&'a str, String> {
        let length = self.u32()? as usize;
        std::str::from_utf8(self.take(length)?).map_err(|_| "import name is not UTF-8".into())
    }
}
