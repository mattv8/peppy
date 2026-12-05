//! Encrypted per-plugin key-value storage. The whole plugin map is one XChaCha20-Poly1305
//! envelope in `storage.bin`; the key is derived per plugin and binding, and the AAD binds the
//! ciphertext to both, so a file copied between plugins or bindings fails to open. Every read,
//! commit and folder delete for one plugin path runs under one shared lock, and each step checks
//! the instance lease, so a revoked handle never writes or recreates a folder.
use super::broker::Lease;
use super::dto::host_error;
use crate::fsutil;
use hkdf::Hkdf;
use peppy_crypto::{decrypt, encrypt, EncryptedEnvelope, KeyProfile, KeyPurpose, PurposeKey};
use peppy_plugin_api::{HostError, HostErrorCode};
use serde_json::Value;
use sha2::Sha256;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use zeroize::Zeroizing;

pub const STORAGE_FILE: &str = "storage.bin";
pub const MAX_KEY_BYTES: usize = 128;
pub const MAX_KEYS: usize = 1_000;
pub const MAX_VALUE_BYTES: usize = 64 * 1024;
pub const QUOTA_BYTES: usize = 5 * 1024 * 1024;
/// The envelope serializes ciphertext bytes as text, at most four bytes per byte, plus framing.
/// A larger file is refused before it is read.
pub const MAX_ENVELOPE_BYTES: usize = 4 * QUOTA_BYTES + 64 * 1024;
const STORAGE_INFO: &[u8] = b"peppy.plugins.storage.v1\0";
const GRANT_INFO: &[u8] = b"peppy.plugins.grant.v1\0";

/// The native app root and keyring service share the configured application identifier.
/// Distinct app roots sharing one keyring service are unsupported and are not serialized here;
/// rollback of the whole app root or OS keychain is outside the plugin-directory threat model.
pub(crate) fn host_lock_path(plugins_root: &Path) -> io::Result<PathBuf> {
    let parent = plugins_root
        .parent()
        .ok_or_else(|| io::Error::other("plugin root has no parent"))?;
    std::fs::create_dir_all(parent)?;
    Ok(parent.canonicalize()?.join("plugins-host.lock"))
}

pub(crate) fn acquire_host_lock(path: &Path) -> io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.try_lock().map_err(io::Error::from)?;
    Ok(file)
}

/// Derives the per-plugin, per-binding storage key from the host root secret (HKDF-SHA256).
pub fn derive_storage_key(
    root: &[u8; 32],
    profile: &KeyProfile,
    binding: &str,
    plugin_id: &str,
) -> Result<PurposeKey, HostError> {
    let mut info = STORAGE_INFO.to_vec();
    info.extend_from_slice(binding.as_bytes());
    info.push(0);
    info.extend_from_slice(plugin_id.as_bytes());
    let key = hkdf_expand(root, &info);
    PurposeKey::import_native_cache(*key, profile, KeyPurpose::LocalWrap)
        .map_err(|_| storage_unavailable())
}

/// HKDF-SHA256 with the zero salt and a 32-byte output. Expansion of 32 bytes cannot fail: the
/// limit is 255 hash blocks.
fn hkdf_expand(root: &[u8; 32], info: &[u8]) -> Zeroizing<[u8; 32]> {
    let hkdf = Hkdf::<Sha256>::new(None, root);
    let mut key = Zeroizing::new([0_u8; 32]);
    hkdf.expand(info, key.as_mut_slice())
        .expect("32 bytes is below the HKDF-SHA256 output limit");
    key
}

/// Derives the per-binding key that authenticates plugin grant records. It shares the root secret
/// with storage, under its own HKDF info string, so the two keys never coincide.
pub fn derive_grant_key(root: &[u8; 32], binding: &str) -> Zeroizing<[u8; 32]> {
    let mut info = GRANT_INFO.to_vec();
    info.extend_from_slice(binding.as_bytes());
    hkdf_expand(root, &info)
}

/// Removes everything a plugin stored: the whole plugin folder, including `storage.bin`. Runs
/// under the same path lock as every commit, so it never interleaves with one.
pub fn delete_plugin_folder(plugin_dir: &Path) -> io::Result<()> {
    let lock = path_lock(plugin_dir);
    let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    match std::fs::remove_dir_all(plugin_dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// One lock per plugin folder path, shared by every handle and by deletion.
fn path_lock(plugin_dir: &Path) -> Arc<Mutex<()>> {
    type Registry = Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>;
    static LOCKS: OnceLock<Registry> = OnceLock::new();
    let registry = LOCKS.get_or_init(Registry::default);
    let mut registry = registry.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(registry.entry(plugin_dir.to_path_buf()).or_default())
}

pub struct PluginStorage {
    path: PathBuf,
    key: PurposeKey,
    aad: Vec<u8>,
    path_lock: Arc<Mutex<()>>,
    #[cfg(test)]
    commit_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl PluginStorage {
    /// `plugin_dir` is `plugins/<binding>/<plugin-id>/`; the file is created lazily on first write.
    pub fn new(plugin_dir: &Path, key: PurposeKey, binding: &str, plugin_id: &str) -> Self {
        let mut aad = framed(plugin_id.as_bytes());
        aad.extend(framed(binding.as_bytes()));
        Self {
            path: plugin_dir.join(STORAGE_FILE),
            key,
            aad,
            path_lock: path_lock(plugin_dir),
            #[cfg(test)]
            commit_hook: Mutex::new(None),
        }
    }

    /// Test hook: runs once, inside the commit, after the envelope is built and before the lease
    /// is checked again.
    #[cfg(test)]
    pub fn on_commit(self, hook: impl FnOnce() + Send + 'static) -> Self {
        *self
            .commit_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(hook));
        self
    }

    pub fn get(&self, key: &str, lease: &Lease) -> Result<Option<Value>, HostError> {
        validate_key(key)?;
        let _guard = self.lock(lease)?;
        Ok(self.load()?.remove(key))
    }

    pub fn keys(&self, lease: &Lease) -> Result<Vec<String>, HostError> {
        let _guard = self.lock(lease)?;
        Ok(self.load()?.into_keys().collect())
    }

    pub fn set(&self, key: &str, value: Value, lease: &Lease) -> Result<(), HostError> {
        validate_key(key)?;
        let encoded = serde_json::to_vec(&value).map_err(|_| invalid_value())?;
        if encoded.len() > MAX_VALUE_BYTES {
            return Err(host_error(
                HostErrorCode::LimitExceeded,
                "Storage value exceeds 64 KiB.",
            ));
        }
        let _guard = self.lock(lease)?;
        let mut map = self.load()?;
        if !map.contains_key(key) && map.len() >= MAX_KEYS {
            return Err(host_error(
                HostErrorCode::LimitExceeded,
                "Plugin storage holds at most 1000 keys.",
            ));
        }
        map.insert(key.to_owned(), value);
        self.save(&map, lease)
    }

    pub fn remove(&self, key: &str, lease: &Lease) -> Result<(), HostError> {
        validate_key(key)?;
        let _guard = self.lock(lease)?;
        let mut map = self.load()?;
        if map.remove(key).is_some() {
            self.save(&map, lease)?;
        }
        Ok(())
    }

    /// Takes the path lock. The lease is checked before waiting and again once the lock is held,
    /// so a handle revoked while it waited does no work.
    fn lock(&self, lease: &Lease) -> Result<MutexGuard<'_, ()>, HostError> {
        lease.check()?;
        let guard = self.path_lock.lock().map_err(|_| storage_unavailable())?;
        lease.check()?;
        Ok(guard)
    }

    fn load(&self) -> Result<BTreeMap<String, Value>, HostError> {
        let size = match std::fs::metadata(&self.path) {
            Ok(metadata) => metadata.len(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new());
            }
            Err(_) => return Err(storage_unavailable()),
        };
        if size > MAX_ENVELOPE_BYTES as u64 {
            return Err(storage_unavailable());
        }
        let bytes = std::fs::read(&self.path).map_err(|_| storage_unavailable())?;
        let envelope: EncryptedEnvelope =
            serde_json::from_slice(&bytes).map_err(|_| storage_unavailable())?;
        let plaintext = Zeroizing::new(
            decrypt(&self.key, &self.aad, &envelope).map_err(|_| storage_unavailable())?,
        );
        serde_json::from_slice(&plaintext).map_err(|_| storage_unavailable())
    }

    fn save(&self, map: &BTreeMap<String, Value>, lease: &Lease) -> Result<(), HostError> {
        let plaintext = Zeroizing::new(serde_json::to_vec(map).map_err(|_| invalid_value())?);
        if plaintext.len() > QUOTA_BYTES {
            return Err(host_error(
                HostErrorCode::LimitExceeded,
                "Plugin storage quota of 5 MiB is full.",
            ));
        }
        let envelope =
            encrypt(&self.key, &self.aad, &plaintext).map_err(|_| storage_unavailable())?;
        let bytes = serde_json::to_vec(&envelope).map_err(|_| storage_unavailable())?;
        #[cfg(test)]
        self.run_commit_hook();
        // Last check before the first write: a revoked handle never creates the folder.
        lease.check()?;
        let parent = self.path.parent().ok_or_else(storage_unavailable)?;
        std::fs::create_dir_all(parent).map_err(|_| storage_unavailable())?;
        fsutil::write_private_atomic(&self.path, &bytes).map_err(|_| storage_unavailable())
    }

    #[cfg(test)]
    fn run_commit_hook(&self) {
        let hook = self
            .commit_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(hook) = hook {
            hook();
        }
    }
}

fn validate_key(key: &str) -> Result<(), HostError> {
    let valid = (1..=MAX_KEY_BYTES).contains(&key.len())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(host_error(
            HostErrorCode::InvalidArgs,
            "Storage key is invalid.",
        ))
    }
}

fn framed(bytes: &[u8]) -> Vec<u8> {
    let mut output = (bytes.len() as u32).to_be_bytes().to_vec();
    output.extend_from_slice(bytes);
    output
}

fn invalid_value() -> HostError {
    host_error(HostErrorCode::InvalidArgs, "Storage value is not JSON.")
}

fn storage_unavailable() -> HostError {
    host_error(HostErrorCode::Unavailable, "Plugin storage is unavailable.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    const ROOT: [u8; 32] = [7; 32];
    const BINDING: &str = "vault-a";
    // Known answers from an independent HKDF-SHA256 (RFC 5869, zero salt) over the info strings.
    const STORAGE_VECTOR: &str = "dba42ab3c9f5fabaf7cf7acc8ef8fe416c35c482855422c7d8a0ca1b9adab19b";
    const GRANT_VECTOR: &str = "a0a23abe7036adac592401a544540d989cf5b8b3e7cd8a88ca88beb07125486e";

    fn profile() -> KeyProfile {
        KeyProfile::new(Uuid::from_u128(1), 1).unwrap()
    }

    fn storage_bytes(binding: &str, plugin: &str) -> Vec<u8> {
        derive_storage_key(&ROOT, &profile(), binding, plugin)
            .unwrap()
            .with_native_cache_bytes(|bytes| bytes.to_vec())
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn storage_key_matches_the_hkdf_vector() {
        assert_eq!(
            hex(&storage_bytes(BINDING, "com.example.notes")),
            STORAGE_VECTOR
        );
    }

    #[test]
    fn grant_key_matches_the_hkdf_vector() {
        assert_eq!(hex(&derive_grant_key(&ROOT, BINDING)[..]), GRANT_VECTOR);
    }

    #[test]
    fn different_bindings_or_plugins_get_different_keys() {
        let base = storage_bytes(BINDING, "com.example.one");
        assert_ne!(base, storage_bytes(BINDING, "com.example.two"));
        assert_ne!(base, storage_bytes("vault-b", "com.example.one"));
        assert_ne!(
            derive_grant_key(&ROOT, BINDING)[..],
            derive_grant_key(&ROOT, "vault-b")[..]
        );
    }

    #[test]
    fn grant_and_storage_keys_differ_for_the_same_inputs() {
        assert_ne!(
            storage_bytes(BINDING, BINDING),
            derive_grant_key(&ROOT, BINDING).to_vec()
        );
    }

    fn storage_in(dir: &Path, binding: &str, plugin: &str) -> PluginStorage {
        let key = derive_storage_key(&ROOT, &profile(), binding, plugin).unwrap();
        PluginStorage::new(dir, key, binding, plugin)
    }

    fn live() -> Lease {
        Lease::new(0)
    }

    #[test]
    fn round_trips_and_removes_keys_without_plaintext_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let plugin_dir = dir.path().join("plugin");
        let storage = storage_in(&plugin_dir, BINDING, "com.example.notes");
        let lease = live();
        storage
            .set(
                "draft.1",
                serde_json::json!({"text": "secret-marker"}),
                &lease,
            )
            .unwrap();
        assert_eq!(
            storage.get("draft.1", &lease).unwrap(),
            Some(serde_json::json!({"text": "secret-marker"}))
        );
        assert_eq!(storage.keys(&lease).unwrap(), vec!["draft.1".to_owned()]);
        let on_disk = std::fs::read(plugin_dir.join(STORAGE_FILE)).unwrap();
        assert!(!on_disk.windows(13).any(|window| window == b"secret-marker"));
        storage.remove("draft.1", &lease).unwrap();
        assert_eq!(storage.get("draft.1", &lease).unwrap(), None);
    }

    #[test]
    fn ciphertext_swap_between_plugins_or_bindings_fails_to_open() {
        let dir = tempfile::tempdir().unwrap();
        let lease = live();
        let first_dir = dir.path().join("first");
        let first = storage_in(&first_dir, BINDING, "com.example.one");
        first.set("k", serde_json::json!(1), &lease).unwrap();
        let bytes = std::fs::read(first_dir.join(STORAGE_FILE)).unwrap();

        let other_plugin_dir = dir.path().join("other-plugin");
        std::fs::create_dir_all(&other_plugin_dir).unwrap();
        std::fs::write(other_plugin_dir.join(STORAGE_FILE), &bytes).unwrap();
        let other_plugin = storage_in(&other_plugin_dir, BINDING, "com.example.two");
        assert_eq!(
            other_plugin.get("k", &lease).unwrap_err().code,
            HostErrorCode::Unavailable
        );

        let other_binding_dir = dir.path().join("other-binding");
        std::fs::create_dir_all(&other_binding_dir).unwrap();
        std::fs::write(other_binding_dir.join(STORAGE_FILE), &bytes).unwrap();
        let other_binding = storage_in(&other_binding_dir, "vault-b", "com.example.one");
        assert_eq!(
            other_binding.get("k", &lease).unwrap_err().code,
            HostErrorCode::Unavailable
        );
    }

    #[test]
    fn enforces_key_value_and_quota_limits() {
        let dir = tempfile::tempdir().unwrap();
        let storage = storage_in(&dir.path().join("p"), BINDING, "com.example.limits");
        let lease = live();
        assert_eq!(
            storage
                .set("bad key", serde_json::json!(1), &lease)
                .unwrap_err()
                .code,
            HostErrorCode::InvalidArgs
        );
        assert_eq!(
            storage
                .set(&"k".repeat(MAX_KEY_BYTES + 1), serde_json::json!(1), &lease)
                .unwrap_err()
                .code,
            HostErrorCode::InvalidArgs
        );
        let big = "x".repeat(MAX_VALUE_BYTES);
        assert_eq!(
            storage
                .set("big", serde_json::json!(big), &lease)
                .unwrap_err()
                .code,
            HostErrorCode::LimitExceeded
        );
        let chunk = "y".repeat(MAX_VALUE_BYTES - 16);
        let mut stored = 0;
        let mut quota_error = None;
        for index in 0..200 {
            match storage.set(&format!("k{index}"), serde_json::json!(chunk), &lease) {
                Ok(()) => stored += 1,
                Err(error) => {
                    quota_error = Some(error);
                    break;
                }
            }
        }
        assert!(stored >= 70, "stored {stored}");
        assert_eq!(quota_error.unwrap().code, HostErrorCode::LimitExceeded);
    }

    #[test]
    fn key_count_is_capped_before_the_quota() {
        let dir = tempfile::tempdir().unwrap();
        let storage = storage_in(&dir.path().join("p"), BINDING, "com.example.keys");
        let lease = live();
        for index in 0..MAX_KEYS {
            storage
                .set(&format!("k{index}"), serde_json::json!(index), &lease)
                .unwrap();
        }
        assert_eq!(
            storage
                .set("one-more", serde_json::json!(0), &lease)
                .unwrap_err()
                .code,
            HostErrorCode::LimitExceeded
        );
        // Overwriting an existing key is still allowed at the cap.
        storage
            .set("k0", serde_json::json!("again"), &lease)
            .unwrap();
    }

    #[test]
    fn oversize_envelope_is_refused_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let plugin_dir = dir.path().join("plugin");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let file = std::fs::File::create(plugin_dir.join(STORAGE_FILE)).unwrap();
        file.set_len(MAX_ENVELOPE_BYTES as u64 + 1).unwrap();
        let storage = storage_in(&plugin_dir, BINDING, "com.example.big");
        assert_eq!(
            storage.get("k", &live()).unwrap_err().code,
            HostErrorCode::Unavailable
        );
    }

    #[test]
    fn a_revoked_handle_never_creates_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let plugin_dir = dir.path().join("plugin");
        let storage = storage_in(&plugin_dir, BINDING, "com.example.revoked");
        let lease = live();
        lease.cancel();
        assert_eq!(
            storage
                .set("k", serde_json::json!(1), &lease)
                .unwrap_err()
                .code,
            HostErrorCode::Stale
        );
        assert!(!plugin_dir.exists());
    }

    #[test]
    fn deleting_the_plugin_folder_removes_stored_data() {
        let dir = tempfile::tempdir().unwrap();
        let plugin_dir = dir.path().join("plugin");
        let lease = live();
        storage_in(&plugin_dir, BINDING, "com.example.gone")
            .set("k", serde_json::json!(true), &lease)
            .unwrap();
        delete_plugin_folder(&plugin_dir).unwrap();
        assert!(!plugin_dir.exists());
        let reopened = storage_in(&plugin_dir, BINDING, "com.example.gone");
        assert_eq!(reopened.get("k", &lease).unwrap(), None);
    }

    #[test]
    fn delete_waits_for_an_in_flight_commit_on_the_same_path() {
        let dir = tempfile::tempdir().unwrap();
        let plugin_dir = dir.path().join("plugin");
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let storage = storage_in(&plugin_dir, BINDING, "com.example.race").on_commit(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
        });
        let committer = std::thread::spawn(move || {
            storage
                .set("k", serde_json::json!(1), &Lease::new(0))
                .unwrap();
        });
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let deleter_dir = plugin_dir.clone();
        let (deleted_tx, deleted_rx) = std::sync::mpsc::channel();
        let deleter = std::thread::spawn(move || {
            delete_plugin_folder(&deleter_dir).unwrap();
            let _ = deleted_tx.send(());
        });
        assert!(deleted_rx
            .recv_timeout(std::time::Duration::from_millis(200))
            .is_err());
        release_tx.send(()).unwrap();
        committer.join().unwrap();
        deleter.join().unwrap();
        assert!(!plugin_dir.exists());
    }
}
