use super::*;

/// Constant-time for equal lengths.
pub(super) fn same_bytes(left: &[u8], right: &[u8]) -> bool {
    libsodium_rs::utils::memcmp(left, right)
}

pub(super) fn key_cache_bytes(
    config: &ClientConfig,
    epoch: u32,
    keys: &EpochKeys,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    if keys.fingerprint.len() != FINGERPRINT_HEX_BYTES {
        return Err(Error::Crypto);
    }
    let mut out = Zeroizing::new(Vec::with_capacity(KEY_CACHE_BYTES));
    out.extend_from_slice(KEY_CACHE_MAGIC);
    // Keys restored from a V1 cache have no compaction key; re-exporting them yields the
    // identical V1 cache (which still matches its recorded check) rather than failing.
    out.push(if keys.compaction.is_some() {
        KEY_CACHE_VERSION
    } else {
        1
    });
    out.extend_from_slice(config.vault_id.0.as_bytes());
    out.extend_from_slice(config.device_id.0.as_bytes());
    out.extend_from_slice(&epoch.to_be_bytes());
    out.extend_from_slice(keys.fingerprint.as_bytes());
    keys.command
        .with_native_cache_bytes(|bytes| out.extend_from_slice(bytes));
    keys.event
        .with_native_cache_bytes(|bytes| out.extend_from_slice(bytes));
    if let Some(compaction) = &keys.compaction {
        compaction.with_native_cache_bytes(|bytes| out.extend_from_slice(bytes));
    }
    Ok(out)
}

/// SHA-256 over the complete bound cache; recorded locally at passphrase unlock.
pub(super) fn key_cache_check(cache: &[u8]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(KEY_CACHE_CHECK_DOMAIN);
    digest.update(cache);
    digest.finalize().into()
}
