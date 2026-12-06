//! Package limits from spec §4 and `contracts-plugins.md` §1.

/// Archive size as received (ZIP file bytes).
pub const MAX_PACKED_BYTES: u64 = 128 * 1024 * 1024;
/// Files in one package (directories do not count).
pub const MAX_FILES: usize = 500;
/// Total unpacked bytes of all files in one package.
pub const MAX_UNPACKED_BYTES: u64 = 40 * 1024 * 1024;
/// Bytes of one file.
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Bytes of the manifest icon.
pub const MAX_ICON_BYTES: u64 = 256 * 1024;
/// Directory and archive entries visited before refusing a package outright.
pub const MAX_ENTRIES_SCANNED: usize = 2_000;
/// Bytes of one entry name, including separators.
pub const MAX_PATH_BYTES: usize = 1_024;
/// Bytes of one path component.
pub const MAX_COMPONENT_BYTES: usize = 255;
/// A preview is single use and expires this long after creation.
pub const PREVIEW_TTL_MILLIS: u64 = 10 * 60 * 1000;
/// Previews kept in memory per store; the oldest is dropped first.
pub const MAX_PENDING_PREVIEWS: usize = 8;
