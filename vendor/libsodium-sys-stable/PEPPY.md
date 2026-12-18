# Peppy vendored `libsodium-sys-stable`

This directory is a maintained local copy of crates.io package
[`libsodium-sys-stable` 1.24.6](https://crates.io/crates/libsodium-sys-stable/1.24.6),
licensed under MIT OR Apache-2.0. The downloaded crate archive SHA-256 is:

`b6513f7ca2de7338a74fab1e69ffaee2bf9897d111d571915355251e0ca661f5`

All retained upstream source, build, license, manifest-original, test, example,
and bundled libsodium source archive and signature files, except `build.rs`, are
byte-for-byte copies of that package. `LATEST.tar.gz` and `LATEST.tar.gz.minisig`
are required build inputs for the maintained bundled libsodium 1.0.22 source. The
upstream `Cargo.lock` is intentionally omitted because its `.gitignore` excludes it.

The upstream `Cargo.toml` requires build dependency `zip` version `9.5` or
newer within the compatible major version, retaining `deflate` and disabled
default features. The earlier Peppy pin is no longer needed.

## Local changes

When `build.rs` falls back to the precompiled MSVC binaries, every Cargo profile
selects the Release library, and the unused `is_release` field was removed. The
Debug library runs the Argon2id KDF unoptimized, and Cargo's `opt-level` cannot
optimize a precompiled library. Release builds already linked this same library.
Re-apply this patch when re-vendoring the crate.

## Audit coverage

`cargo-deny` skips advisories for path dependencies, so the vendored local copy
is not covered by root and desktop advisory graphs. The `upstream-audit.lock`
file pins the upstream registry package version and is validated and audited
separately by `infra/audit/check-vendored.py`, which is run in CI after
`cargo-deny`. This ensures upstream advisories are still checked automatically
without suppression.

To refresh `upstream-audit.lock` when updating the vendored package:

1. Update `vendor/libsodium-sys-stable/` with a new archive from crates.io and
   verify the new version in the manifest.
2. Check the upstream `zip` requirement against current advisory fixes.
3. Edit `upstream-audit.lock` to match the package name and version, and update
   the checksum from the crates.io package details.
4. Run `just audit-dependencies` to validate the lock and audit it.
5. Commit both the updated manifest and the refreshed lock.
