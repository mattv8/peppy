//! OS secure storage through the maintained `keyring` crate: macOS Keychain
//! (Security.framework generic passwords), Windows Credential Manager, and the Linux Secret
//! Service. Secrets are passed in-process only; nothing is placed on a process argv. Other
//! platforms fail closed instead of falling back to keyring's in-memory mock store.
use crate::error::{BridgeError, BridgeResult};
#[cfg(not(any(target_os = "macos", test)))]
use zeroize::Zeroizing;
#[cfg(any(target_os = "macos", test))]
use zeroize::{Zeroize, Zeroizing};

pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>>;
    fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()>;
    /// Removes a secret. Stores without a physical delete primitive use an empty tombstone,
    /// which every credential reader treats as absent.
    fn delete(&self, account: &str) -> BridgeResult<()> {
        self.set(account, b"")
    }
}

#[derive(Clone, Copy)]
enum SecureStoreOperation {
    AccountRejected,
    BundledRecordRead,
    BundledRecordWrite,
    KeyringEntry,
    KeyringRead,
    KeyringReadback,
    KeyringVerify,
    KeyringWrite,
    LegacyRead,
    LegacyWrite,
    LockAcquire,
    LockOpen,
    LockPermissions,
    PassthroughRead,
    PassthroughWrite,
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    PlatformUnsupported,
    PluginStorageRoot,
    RecordEncode,
    RecordLimit,
}

impl SecureStoreOperation {
    #[cfg(any(target_os = "macos", test))]
    const ALL: &'static [Self] = &[
        Self::AccountRejected,
        Self::BundledRecordRead,
        Self::BundledRecordWrite,
        Self::KeyringEntry,
        Self::KeyringRead,
        Self::KeyringReadback,
        Self::KeyringVerify,
        Self::KeyringWrite,
        Self::LegacyRead,
        Self::LegacyWrite,
        Self::LockAcquire,
        Self::LockOpen,
        Self::LockPermissions,
        Self::PassthroughRead,
        Self::PassthroughWrite,
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        Self::PlatformUnsupported,
        Self::PluginStorageRoot,
        Self::RecordEncode,
        Self::RecordLimit,
    ];
    const fn token(self) -> &'static str {
        match self {
            Self::AccountRejected => "account-rejected",
            Self::BundledRecordRead => "bundled-record-read",
            Self::BundledRecordWrite => "bundled-record-write",
            Self::KeyringEntry => "keyring-entry",
            Self::KeyringRead => "keyring-read",
            Self::KeyringReadback => "keyring-readback",
            Self::KeyringVerify => "keyring-verify",
            Self::KeyringWrite => "keyring-write",
            Self::LegacyRead => "legacy-read",
            Self::LegacyWrite => "legacy-write",
            Self::LockAcquire => "lock-acquire",
            Self::LockOpen => "lock-open",
            Self::LockPermissions => "lock-permissions",
            Self::PassthroughRead => "passthrough-read",
            Self::PassthroughWrite => "passthrough-write",
            #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
            Self::PlatformUnsupported => "platform-unsupported",
            Self::PluginStorageRoot => "plugin-storage-root",
            Self::RecordEncode => "record-encode",
            Self::RecordLimit => "record-limit",
        }
    }

    #[cfg(any(target_os = "macos", test))]
    fn from_unavailable_error(error: &BridgeError) -> Option<Self> {
        if error.code != "secure-store-unavailable" {
            return None;
        }
        let token = error
            .message
            .strip_prefix(UNAVAILABLE_PREFIX)?
            .strip_suffix(UNAVAILABLE_SUFFIX)?;
        Self::ALL
            .iter()
            .copied()
            .find(|operation| operation.token() == token)
    }
}

const UNAVAILABLE_PREFIX: &str = "OS secure storage is unavailable or denied access during ";
const UNAVAILABLE_SUFFIX: &str = "; Peppy cannot safely continue.";

fn unavailable(operation: SecureStoreOperation) -> BridgeError {
    BridgeError::new(
        "secure-store-unavailable",
        format!(
            "{UNAVAILABLE_PREFIX}{}{UNAVAILABLE_SUFFIX}",
            operation.token()
        ),
    )
}

#[cfg(any(target_os = "macos", test))]
fn unavailable_from_inner(error: BridgeError, fallback: SecureStoreOperation) -> BridgeError {
    SecureStoreOperation::from_unavailable_error(&error)
        .map(unavailable)
        .unwrap_or_else(|| unavailable(fallback))
}

#[cfg(any(target_os = "macos", test))]
mod bundled {
    use super::{
        unavailable, unavailable_from_inner, BridgeError, BridgeResult, SecretStore,
        SecureStoreOperation, Zeroize, Zeroizing,
    };
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{Deserialize, Serialize};
    #[cfg(unix)]
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::{
        collections::{BTreeMap, HashMap},
        fs::{File, OpenOptions},
        path::PathBuf,
        sync::Mutex,
    };

    const MAX_RECORD_BYTES: usize = 64 * 1024;
    static BUNDLED_WRITE: Mutex<()> = Mutex::new(());

    fn invalid_record() -> BridgeError {
        BridgeError::new(
            "secure-store-unavailable",
            "A protected credential in secure storage is invalid; it was not replaced.",
        )
    }

    fn database_key_conflict() -> BridgeError {
        BridgeError::new(
            "database-key-conflict",
            "The protected database key already exists and was not replaced.",
        )
    }

    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct WireRecord {
        version: u8,
        entries: BTreeMap<String, String>,
    }

    #[derive(Clone, Default)]
    struct Record(BTreeMap<String, Zeroizing<Vec<u8>>>);

    enum CachedRecord {
        Record(Record),
        Poisoned,
    }

    pub(crate) struct Account {
        scope: String,
        field: String,
        record_account: String,
        is_db_key: bool,
    }

    fn parse_uuid(value: &str) -> Option<String> {
        let uuid = uuid::Uuid::parse_str(value).ok()?;
        (uuid.to_string() == value).then(|| uuid.to_string())
    }

    pub(crate) fn parse_account(account: &str) -> Option<Account> {
        let mut parts = account.split(':');
        let kind = parts.next()?;
        if !matches!(kind, "credential" | "db-key" | "key-cache" | "vault-secret")
            || parts.next()? != "v2"
        {
            return None;
        }
        let vault = parse_uuid(parts.next()?)?;
        let device = parse_uuid(parts.next()?)?;
        let field = match kind {
            "credential" | "db-key" | "vault-secret" if parts.next().is_none() => kind.to_owned(),
            "key-cache" => {
                let epoch = parts.next()?;
                if epoch.parse::<u32>().ok()?.to_string() != epoch || parts.next().is_some() {
                    return None;
                }
                format!("key-cache:{epoch}")
            }
            _ => return None,
        };
        let scope = format!("{vault}:{device}");
        Some(Account {
            record_account: format!("secrets:v3:{scope}"),
            scope,
            is_db_key: kind == "db-key",
            field,
        })
    }

    fn decode_record(bytes: &[u8]) -> BridgeResult<Record> {
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(invalid_record());
        }
        let wire: WireRecord = serde_json::from_slice(bytes).map_err(|_| invalid_record())?;
        if wire.version != 3 {
            return Err(invalid_record());
        }
        let mut record = Record::default();
        let mut entries = wire.entries;
        while let Some((field, mut encoded)) = entries.pop_first() {
            let decoded = STANDARD.decode(&encoded);
            encoded.zeroize();
            let decoded = match decoded {
                Ok(decoded) => decoded,
                Err(_) => {
                    entries.values_mut().for_each(Zeroize::zeroize);
                    return Err(invalid_record());
                }
            };
            record.0.insert(field, Zeroizing::new(decoded));
        }
        Ok(record)
    }

    fn encode_record(record: &Record) -> BridgeResult<Zeroizing<Vec<u8>>> {
        let mut entries = BTreeMap::new();
        for (field, value) in &record.0 {
            entries.insert(field.clone(), STANDARD.encode(value.as_slice()));
        }
        let mut wire = WireRecord {
            version: 3,
            entries,
        };
        let bytes = match serde_json::to_vec(&wire) {
            Ok(bytes) => bytes,
            Err(_) => {
                wire.entries.values_mut().for_each(Zeroize::zeroize);
                return Err(unavailable(SecureStoreOperation::RecordEncode));
            }
        };
        wire.entries.values_mut().for_each(Zeroize::zeroize);
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(unavailable(SecureStoreOperation::RecordLimit));
        }
        Ok(Zeroizing::new(bytes))
    }

    /// Consolidates the secrets for one vault/device into one secure-storage item.
    pub struct BundledStore<S: SecretStore> {
        inner: S,
        lock_path: PathBuf,
        cache: Mutex<HashMap<String, CachedRecord>>,
    }

    impl<S: SecretStore> BundledStore<S> {
        pub fn new(inner: S, lock_path: PathBuf) -> Self {
            Self {
                inner,
                lock_path,
                cache: Mutex::new(HashMap::new()),
            }
        }

        fn lock_file(&self) -> BridgeResult<File> {
            let mut options = OpenOptions::new();
            options.read(true).write(true).create(true);
            #[cfg(unix)]
            options.mode(0o600);
            let file = options
                .open(&self.lock_path)
                .map_err(|_| unavailable(SecureStoreOperation::LockOpen))?;
            #[cfg(unix)]
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|_| unavailable(SecureStoreOperation::LockPermissions))?;
            file.lock()
                .map_err(|_| unavailable(SecureStoreOperation::LockAcquire))?;
            Ok(file)
        }

        fn read_fresh(&self, account: &Account) -> BridgeResult<CachedRecord> {
            match self.inner.get(&account.record_account).map_err(|error| {
                unavailable_from_inner(error, SecureStoreOperation::BundledRecordRead)
            })? {
                Some(bytes) => decode_record(&bytes)
                    .map(CachedRecord::Record)
                    .or(Ok(CachedRecord::Poisoned)),
                None => Ok(CachedRecord::Record(Record::default())),
            }
        }

        /// `from_legacy` means `value` was just read from the legacy item, so that item is not
        /// read again (each extra read can prompt on macOS).
        pub(crate) fn write(
            &self,
            account: &Account,
            value: &[u8],
            from_legacy: bool,
        ) -> BridgeResult<()> {
            let _serialized = BUNDLED_WRITE
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let _lock = self.lock_file()?;
            let fresh = self.read_fresh(account)?;
            let mut record = match fresh {
                CachedRecord::Record(record) => record,
                CachedRecord::Poisoned => return Err(invalid_record()),
            };
            if from_legacy && record.0.contains_key(&account.field) {
                self.cache
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .insert(account.scope.clone(), CachedRecord::Record(record));
                return Ok(());
            }
            if account.is_db_key {
                if let Some(existing) = record.0.get("db-key") {
                    if existing.as_slice() != value {
                        return Err(database_key_conflict());
                    }
                    self.cache
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .insert(account.scope.clone(), CachedRecord::Record(record));
                    return Ok(());
                }
                if !from_legacy {
                    match self
                        .inner
                        .get(&format!("db-key:v2:{}", account.scope))
                        .map_err(|error| {
                            unavailable_from_inner(error, SecureStoreOperation::LegacyRead)
                        })? {
                        Some(existing) if existing.as_slice() != value => {
                            return Err(database_key_conflict())
                        }
                        Some(_) => {}
                        None => self
                            .inner
                            .set(&format!("db-key:v2:{}", account.scope), value)
                            .map_err(|error| {
                                unavailable_from_inner(error, SecureStoreOperation::LegacyWrite)
                            })?,
                    }
                }
            }
            record
                .0
                .insert(account.field.clone(), Zeroizing::new(value.to_vec()));
            let bytes = encode_record(&record)?;
            self.inner
                .set(&account.record_account, &bytes)
                .map_err(|error| {
                    unavailable_from_inner(error, SecureStoreOperation::BundledRecordWrite)
                })?;
            self.cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(account.scope.clone(), CachedRecord::Record(record));
            Ok(())
        }

        fn remove(&self, account: &Account, legacy_account: &str) -> BridgeResult<()> {
            let _serialized = BUNDLED_WRITE
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let _lock = self.lock_file()?;
            let mut record = match self.read_fresh(account)? {
                CachedRecord::Record(record) => record,
                CachedRecord::Poisoned => return Err(invalid_record()),
            };
            record.0.remove(&account.field);
            if record.0.is_empty() {
                self.inner
                    .delete(&account.record_account)
                    .map_err(|error| {
                        unavailable_from_inner(error, SecureStoreOperation::BundledRecordWrite)
                    })?;
            } else {
                let bytes = encode_record(&record)?;
                self.inner
                    .set(&account.record_account, &bytes)
                    .map_err(|error| {
                        unavailable_from_inner(error, SecureStoreOperation::BundledRecordWrite)
                    })?;
            }
            self.inner.delete(legacy_account).map_err(|error| {
                unavailable_from_inner(error, SecureStoreOperation::LegacyWrite)
            })?;
            self.cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(account.scope.clone(), CachedRecord::Record(record));
            Ok(())
        }
    }

    impl<S: SecretStore> SecretStore for BundledStore<S> {
        fn get(&self, account: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>> {
            if account.starts_with("secrets:") {
                return Err(unavailable(SecureStoreOperation::AccountRejected));
            }
            let Some(parsed) = parse_account(account) else {
                return self.inner.get(account).map_err(|error| {
                    unavailable_from_inner(error, SecureStoreOperation::PassthroughRead)
                });
            };
            let (found, poisoned) = {
                let mut cache = self
                    .cache
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if parsed.field == "credential" {
                    let fresh = self.read_fresh(&parsed)?;
                    cache.insert(parsed.scope.clone(), fresh);
                } else {
                    let needs_reload = !matches!(cache.get(&parsed.scope), Some(CachedRecord::Record(record)) if record.0.contains_key(&parsed.field));
                    if needs_reload
                        && !matches!(cache.get(&parsed.scope), Some(CachedRecord::Poisoned))
                    {
                        let fresh = self.read_fresh(&parsed)?;
                        cache.insert(parsed.scope.clone(), fresh);
                    }
                }
                match cache.get(&parsed.scope) {
                    Some(CachedRecord::Record(record)) => {
                        (record.0.get(&parsed.field).cloned(), false)
                    }
                    Some(CachedRecord::Poisoned) => (None, true),
                    None => (None, false),
                }
            };
            if found.is_some() {
                return Ok(found);
            }
            if parsed.field == "vault-secret" {
                return if poisoned {
                    Err(invalid_record())
                } else {
                    Ok(None)
                };
            }
            let legacy = self
                .inner
                .get(account)
                .map_err(|error| unavailable_from_inner(error, SecureStoreOperation::LegacyRead))?;
            if let Some(value) = &legacy {
                if !poisoned {
                    let _ = self.write(&parsed, value, true);
                }
            }
            if poisoned && legacy.is_none() {
                return Err(invalid_record());
            }
            Ok(legacy)
        }

        fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()> {
            if account.starts_with("secrets:") {
                return Err(unavailable(SecureStoreOperation::AccountRejected));
            }
            match parse_account(account) {
                Some(parsed) => self.write(&parsed, secret, false),
                None => self.inner.set(account, secret).map_err(|error| {
                    unavailable_from_inner(error, SecureStoreOperation::PassthroughWrite)
                }),
            }
        }

        fn delete(&self, account: &str) -> BridgeResult<()> {
            if account.starts_with("secrets:") {
                return Err(unavailable(SecureStoreOperation::AccountRejected));
            }
            match parse_account(account) {
                Some(parsed) => self.remove(&parsed, account),
                None => self.inner.delete(account).map_err(|error| {
                    unavailable_from_inner(error, SecureStoreOperation::PassthroughWrite)
                }),
            }
        }
    }
}

#[cfg(any(target_os = "macos", test))]
pub use bundled::BundledStore;

/// OS credential store scoped to the configured application identifier.
/// Unit tests use [`MemoryStore`] instead of touching the real keychain.
pub struct KeyringStore {
    service: String,
}

impl KeyringStore {
    pub fn new(service: String) -> Self {
        Self { service }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
impl SecretStore for KeyringStore {
    fn get(&self, account: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>> {
        let entry = keyring::Entry::new(&self.service, account)
            .map_err(|_| unavailable(SecureStoreOperation::KeyringEntry))?;
        match entry.get_secret() {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(unavailable(SecureStoreOperation::KeyringRead)),
        }
    }
    fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()> {
        let entry = keyring::Entry::new(&self.service, account)
            .map_err(|_| unavailable(SecureStoreOperation::KeyringEntry))?;
        entry
            .set_secret(secret)
            .map_err(|_| unavailable(SecureStoreOperation::KeyringWrite))?;
        // Read back so a silently non-persistent store can never be mistaken for success.
        let stored = Zeroizing::new(
            entry
                .get_secret()
                .map_err(|_| unavailable(SecureStoreOperation::KeyringReadback))?,
        );
        if stored.as_slice() == secret {
            Ok(())
        } else {
            Err(unavailable(SecureStoreOperation::KeyringVerify))
        }
    }
    fn delete(&self, account: &str) -> BridgeResult<()> {
        let entry = keyring::Entry::new(&self.service, account)
            .map_err(|_| unavailable(SecureStoreOperation::KeyringEntry))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(unavailable(SecureStoreOperation::KeyringWrite)),
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
impl SecretStore for KeyringStore {
    fn get(&self, _: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>> {
        Err(unavailable(SecureStoreOperation::PlatformUnsupported))
    }
    fn set(&self, _: &str, _: &[u8]) -> BridgeResult<()> {
        Err(unavailable(SecureStoreOperation::PlatformUnsupported))
    }
}

#[cfg(test)]
mod keyring_store_tests {
    use super::{unavailable, KeyringStore, SecureStoreOperation};

    #[test]
    fn every_diagnostic_stage_round_trips_without_exposing_unknown_errors() {
        for operation in SecureStoreOperation::ALL {
            let error = unavailable(*operation);
            let recovered = SecureStoreOperation::from_unavailable_error(&error).unwrap();
            assert_eq!(recovered.token(), operation.token());
        }
        let raw = super::BridgeError::new("secure-store-unavailable", "secret raw details");
        let sanitized = super::unavailable_from_inner(raw, SecureStoreOperation::BundledRecordRead);
        assert_eq!(
            sanitized,
            unavailable(SecureStoreOperation::BundledRecordRead)
        );
    }

    #[test]
    fn configured_services_keep_development_credentials_separate() {
        let production = KeyringStore::new("org.peppy.desktop".to_owned());
        let development = KeyringStore::new("org.peppy.desktop.dev".to_owned());

        assert_eq!(production.service, "org.peppy.desktop");
        assert_eq!(development.service, "org.peppy.desktop.dev");
        assert_ne!(production.service, development.service);
    }

    #[test]
    fn keyring_diagnostics_use_distinct_fixed_categories() {
        let entry = unavailable(SecureStoreOperation::KeyringEntry);
        let read = unavailable(SecureStoreOperation::KeyringRead);

        assert_eq!(entry.code, "secure-store-unavailable");
        assert_eq!(read.code, "secure-store-unavailable");
        assert_eq!(
            entry.message,
            "OS secure storage is unavailable or denied access during keyring-entry; Peppy cannot safely continue."
        );
        assert_eq!(
            read.message,
            "OS secure storage is unavailable or denied access during keyring-read; Peppy cannot safely continue."
        );
        assert_ne!(entry.message, read.message);
    }
}

/// The one secure-store record for the plugin storage root secret. Nothing else uses it.
// Wired by the plugin lifecycle lane; unreferenced until then.
#[allow(dead_code)]
pub const PLUGIN_STORAGE_ROOT_ACCOUNT: &str = "plugins.storage-root.v1";

/// Serializes creation of the root record. Held only around the create-if-absent sequence.
static PLUGIN_STORAGE_ROOT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[allow(dead_code)] // wired by the plugin lifecycle lane
/// Returns the 32-byte root that derives every plugin's storage key, creating it on first use.
/// The first read is lock-free; a miss takes the account lock and reads again, so only one caller
/// creates the record and every other caller reads back that same record. A present but malformed
/// record fails closed and is never replaced.
pub fn plugin_storage_root(store: &dyn SecretStore) -> BridgeResult<Zeroizing<[u8; 32]>> {
    if let Some(existing) = store.get(PLUGIN_STORAGE_ROOT_ACCOUNT)? {
        return plugin_storage_root_from_record(&existing);
    }
    let _creation = PLUGIN_STORAGE_ROOT_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = store.get(PLUGIN_STORAGE_ROOT_ACCOUNT)? {
        return plugin_storage_root_from_record(&existing);
    }
    let mut candidate = Zeroizing::new([0_u8; 32]);
    getrandom::fill(candidate.as_mut_slice())
        .map_err(|_| unavailable(SecureStoreOperation::PluginStorageRoot))?;
    store.set(PLUGIN_STORAGE_ROOT_ACCOUNT, candidate.as_slice())?;
    // Read back so the persisted record is the one every caller returns.
    let stored = store
        .get(PLUGIN_STORAGE_ROOT_ACCOUNT)?
        .ok_or_else(|| unavailable(SecureStoreOperation::PluginStorageRoot))?;
    plugin_storage_root_from_record(&stored)
}

#[allow(dead_code)] // wired by the plugin lifecycle lane
fn plugin_storage_root_from_record(record: &[u8]) -> BridgeResult<Zeroizing<[u8; 32]>> {
    let bytes: [u8; 32] = record
        .try_into()
        .map_err(|_| unavailable(SecureStoreOperation::PluginStorageRoot))?;
    Ok(Zeroizing::new(bytes))
}

#[cfg(test)]
mod plugin_storage_root_tests {
    use super::{plugin_storage_root, MemoryStore, PLUGIN_STORAGE_ROOT_ACCOUNT};
    use crate::error::BridgeResult;
    use crate::secure_store::SecretStore;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use zeroize::Zeroizing;

    /// Makes the first two reads wait for each other, so two callers both miss before either one
    /// creates the record.
    struct BarrierStore {
        inner: MemoryStore,
        reads: AtomicUsize,
        misses: Barrier,
    }

    impl SecretStore for BarrierStore {
        fn get(&self, account: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>> {
            let index = self.reads.fetch_add(1, Ordering::SeqCst);
            let value = self.inner.get(account)?;
            if index < 2 {
                self.misses.wait();
            }
            Ok(value)
        }

        fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()> {
            self.inner.set(account, secret)
        }
    }

    #[test]
    fn concurrent_first_use_returns_one_persisted_root() {
        let store = Arc::new(BarrierStore {
            inner: MemoryStore::default(),
            reads: AtomicUsize::new(0),
            misses: Barrier::new(2),
        });
        let callers: Vec<_> = (0..2)
            .map(|_| {
                let store = Arc::clone(&store);
                std::thread::spawn(move || plugin_storage_root(store.as_ref()).unwrap())
            })
            .collect();
        let roots: Vec<_> = callers
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        let persisted = store.get(PLUGIN_STORAGE_ROOT_ACCOUNT).unwrap().unwrap();
        assert_eq!(*roots[0], *roots[1]);
        assert_eq!(roots[0].as_slice(), persisted.as_slice());
    }

    #[test]
    fn root_is_created_once_and_then_reused() {
        let store = MemoryStore::default();
        let first = plugin_storage_root(&store).unwrap();
        let second = plugin_storage_root(&store).unwrap();
        assert_eq!(*first, *second);
        assert_ne!(*first, [0_u8; 32]);
        assert_eq!(
            store
                .get(PLUGIN_STORAGE_ROOT_ACCOUNT)
                .unwrap()
                .unwrap()
                .as_slice(),
            first.as_slice()
        );
    }

    #[test]
    fn malformed_root_record_fails_closed_and_is_preserved() {
        let store = MemoryStore::default();
        store.set(PLUGIN_STORAGE_ROOT_ACCOUNT, b"short").unwrap();
        let error = plugin_storage_root(&store).unwrap_err();
        assert_eq!(error.code, "secure-store-unavailable");
        assert_eq!(
            store
                .get(PLUGIN_STORAGE_ROOT_ACCOUNT)
                .unwrap()
                .unwrap()
                .as_slice(),
            b"short"
        );
    }
}

/// In-process store for unit tests only.
#[cfg(test)]
#[derive(Default)]
pub struct MemoryStore(pub std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>);

#[cfg(test)]
impl SecretStore for MemoryStore {
    fn get(&self, account: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(account)
            .cloned()
            .map(Zeroizing::new))
    }
    fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()> {
        self.0
            .lock()
            .unwrap()
            .insert(account.to_owned(), secret.to_vec());
        Ok(())
    }
    fn delete(&self, account: &str) -> BridgeResult<()> {
        self.0.lock().unwrap().remove(account);
        Ok(())
    }
}

#[cfg(test)]
mod bundled_tests {
    use super::*;
    use crate::secure_store::bundled::parse_account;
    use std::{
        fs::OpenOptions,
        path::PathBuf,
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc, Arc,
        },
        thread,
        time::Duration,
    };

    const VAULT: &str = "11111111-1111-1111-1111-111111111111";
    const DEVICE: &str = "22222222-2222-2222-2222-222222222222";

    #[derive(Clone, Default)]
    struct SharedStore {
        values: Arc<MemoryStore>,
        gets: Arc<AtomicUsize>,
    }

    impl SecretStore for SharedStore {
        fn get(&self, account: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>> {
            self.gets.fetch_add(1, Ordering::SeqCst);
            self.values.get(account)
        }
        fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()> {
            self.values.set(account, secret)
        }
    }

    struct FailingStore;

    impl SecretStore for FailingStore {
        fn get(&self, _: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>> {
            Err(BridgeError::new(
                "raw-store-error",
                "private-account-and-raw-error",
            ))
        }

        fn set(&self, _: &str, _: &[u8]) -> BridgeResult<()> {
            Err(BridgeError::new(
                "raw-store-error",
                "private-account-and-raw-error",
            ))
        }
    }

    struct CategorizedFailingStore {
        get_operation: Option<SecureStoreOperation>,
        set_operation: Option<SecureStoreOperation>,
    }

    impl SecretStore for CategorizedFailingStore {
        fn get(&self, _: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>> {
            self.get_operation
                .map_or_else(|| Ok(None), |operation| Err(unavailable(operation)))
        }

        fn set(&self, _: &str, _: &[u8]) -> BridgeResult<()> {
            self.set_operation
                .map_or_else(|| Ok(()), |operation| Err(unavailable(operation)))
        }
    }

    fn account(field: &str) -> String {
        if let Some(epoch) = field.strip_prefix("key-cache:") {
            format!("key-cache:v2:{VAULT}:{DEVICE}:{epoch}")
        } else {
            format!("{field}:v2:{VAULT}:{DEVICE}")
        }
    }
    fn bundled<S: SecretStore>(inner: S, path: PathBuf) -> BundledStore<S> {
        BundledStore::new(inner, path)
    }

    #[test]
    fn bundled_delete_removes_the_target_field_without_touching_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(MemoryStore::default(), dir.path().join("lock"));
        store.set(&account("db-key"), b"key").unwrap();
        store.set(&account("credential"), b"credential").unwrap();

        store.delete(&account("credential")).unwrap();

        assert!(store.get(&account("credential")).unwrap().is_none());
        assert_eq!(
            store.get(&account("db-key")).unwrap().unwrap().as_slice(),
            b"key"
        );
    }

    #[test]
    fn fresh_flow_dual_writes_only_database_key() {
        let inner = SharedStore::default();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner.clone(), dir.path().join("lock"));
        store.set(&account("db-key"), b"key").unwrap();
        store.set(&account("credential"), b"credential").unwrap();
        assert!(inner.values.get(&account("db-key")).unwrap().is_some());
        assert!(inner.values.get(&account("credential")).unwrap().is_none());
        assert!(inner
            .values
            .get(&format!("secrets:v3:{VAULT}:{DEVICE}"))
            .unwrap()
            .is_some());
    }

    #[test]
    fn migration_preserves_legacy_and_restart_reads_one_record() {
        let inner = SharedStore::default();
        inner
            .values
            .set(&account("credential"), b"credential")
            .unwrap();
        inner.values.set(&account("db-key"), b"key").unwrap();
        inner.values.set(&account("key-cache:1"), b"cache").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner.clone(), dir.path().join("lock"));
        for field in ["credential", "db-key", "key-cache:1"] {
            assert!(store.get(&account(field)).unwrap().is_some());
        }
        assert_eq!(
            inner
                .values
                .get(&account("credential"))
                .unwrap()
                .unwrap()
                .as_slice(),
            b"credential"
        );
        inner.gets.store(0, Ordering::SeqCst);
        let restart = bundled(inner.clone(), dir.path().join("lock"));
        for field in ["credential", "db-key", "key-cache:1"] {
            assert!(restart.get(&account(field)).unwrap().is_some());
        }
        assert_eq!(inner.gets.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn migration_reads_each_legacy_item_once() {
        let inner = SharedStore::default();
        inner
            .values
            .set(&account("credential"), b"credential")
            .unwrap();
        inner.values.set(&account("db-key"), b"key").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner.clone(), dir.path().join("lock"));
        inner.gets.store(0, Ordering::SeqCst);
        assert!(store.get(&account("credential")).unwrap().is_some());
        assert!(store.get(&account("db-key")).unwrap().is_some());
        // Record reads plus exactly one read of each legacy item.
        let record_reads = 4;
        assert_eq!(inner.gets.load(Ordering::SeqCst), record_reads + 2);
    }

    #[test]
    fn database_key_never_replaces_or_conflicts_with_legacy() {
        let inner = SharedStore::default();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner.clone(), dir.path().join("lock"));
        store.set(&account("db-key"), b"one").unwrap();
        assert_eq!(
            store.set(&account("db-key"), b"two").unwrap_err().code,
            "database-key-conflict"
        );
        assert!(store.set(&account("db-key"), b"one").is_ok());
        let other = SharedStore::default();
        other.values.set(&account("db-key"), b"old").unwrap();
        let conflict = bundled(other.clone(), dir.path().join("other"));
        assert_eq!(
            conflict.set(&account("db-key"), b"new").unwrap_err().code,
            "database-key-conflict"
        );
        assert!(other
            .values
            .get(&format!("secrets:v3:{VAULT}:{DEVICE}"))
            .unwrap()
            .is_none());
        assert_eq!(
            other
                .values
                .get(&account("db-key"))
                .unwrap()
                .unwrap()
                .as_slice(),
            b"old"
        );
    }

    #[test]
    fn vault_secret_is_replaceable_and_stored_in_the_bundled_record() {
        let inner = SharedStore::default();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner.clone(), dir.path().join("lock"));

        store.set(&account("vault-secret"), b"first").unwrap();
        store.set(&account("vault-secret"), b"second").unwrap();

        assert_eq!(
            store
                .get(&account("vault-secret"))
                .unwrap()
                .unwrap()
                .as_slice(),
            b"second"
        );
        assert!(inner
            .values
            .get(&account("vault-secret"))
            .unwrap()
            .is_none());
        let record: serde_json::Value = serde_json::from_slice(
            &inner
                .values
                .get(&format!("secrets:v3:{VAULT}:{DEVICE}"))
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(record["entries"]["vault-secret"].is_string());
    }

    #[test]
    fn vault_secret_does_not_migrate_a_legacy_item() {
        let inner = SharedStore::default();
        inner
            .values
            .set(&account("vault-secret"), b"unexpected legacy secret")
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner.clone(), dir.path().join("lock"));

        assert!(store.get(&account("vault-secret")).unwrap().is_none());
        assert!(inner
            .values
            .get(&format!("secrets:v3:{VAULT}:{DEVICE}"))
            .unwrap()
            .is_none());
    }

    #[test]
    fn corrupt_record_falls_back_to_legacy_and_refuses_set() {
        let inner = SharedStore::default();
        inner
            .values
            .set(&format!("secrets:v3:{VAULT}:{DEVICE}"), b"bad")
            .unwrap();
        inner.values.set(&account("credential"), b"legacy").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner.clone(), dir.path().join("lock"));
        assert_eq!(
            store
                .get(&account("credential"))
                .unwrap()
                .unwrap()
                .as_slice(),
            b"legacy"
        );
        assert_eq!(
            store.set(&account("credential"), b"new").unwrap_err().code,
            "secure-store-unavailable"
        );
        assert_eq!(
            inner
                .values
                .get(&format!("secrets:v3:{VAULT}:{DEVICE}"))
                .unwrap()
                .unwrap()
                .as_slice(),
            b"bad"
        );
    }

    #[test]
    fn corrupt_record_without_legacy_returns_an_error() {
        let inner = SharedStore::default();
        inner
            .values
            .set(&format!("secrets:v3:{VAULT}:{DEVICE}"), b"bad")
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner, dir.path().join("lock"));
        assert_eq!(
            store.get(&account("credential")).unwrap_err().code,
            "secure-store-unavailable"
        );
    }

    #[test]
    fn migration_does_not_replace_a_newer_record_value() {
        let inner = SharedStore::default();
        inner.values.set(&account("credential"), b"old").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner.clone(), dir.path().join("lock"));
        store.set(&account("credential"), b"new").unwrap();
        store
            .write(
                &parse_account(&account("credential")).unwrap(),
                b"old",
                true,
            )
            .unwrap();
        assert_eq!(
            store
                .get(&account("credential"))
                .unwrap()
                .unwrap()
                .as_slice(),
            b"new"
        );
        assert_eq!(
            inner
                .values
                .get(&account("credential"))
                .unwrap()
                .unwrap()
                .as_slice(),
            b"old"
        );
    }

    #[test]
    fn oversized_record_is_rejected_without_writing() {
        let inner = SharedStore::default();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner.clone(), dir.path().join("lock"));
        let oversized = vec![0; 64 * 1024];
        assert_eq!(
            store
                .set(&account("credential"), &oversized)
                .unwrap_err()
                .code,
            "secure-store-unavailable"
        );
        assert!(inner
            .values
            .get(&format!("secrets:v3:{VAULT}:{DEVICE}"))
            .unwrap()
            .is_none());
    }

    #[test]
    fn file_lock_blocks_writes_from_another_file_handle() {
        let inner = SharedStore::default();
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        lock.lock().unwrap();
        let store = Arc::new(bundled(inner.clone(), lock_path));
        let (done, received) = mpsc::channel();
        let writer = {
            let store = store.clone();
            thread::spawn(move || {
                done.send(store.set(&account("credential"), b"value"))
                    .unwrap()
            })
        };
        assert!(received.recv_timeout(Duration::from_millis(300)).is_err());
        drop(lock);
        received
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        writer.join().unwrap();
        assert_eq!(
            store
                .get(&account("credential"))
                .unwrap()
                .unwrap()
                .as_slice(),
            b"value"
        );
    }

    #[test]
    fn unusable_lock_path_refuses_writes() {
        let inner = SharedStore::default();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner.clone(), dir.path().to_path_buf());
        assert_eq!(
            store
                .set(&account("credential"), b"value")
                .unwrap_err()
                .code,
            "secure-store-unavailable"
        );
        assert!(inner
            .values
            .get(&format!("secrets:v3:{VAULT}:{DEVICE}"))
            .unwrap()
            .is_none());
    }

    #[test]
    fn diagnostics_classify_failures_without_exposing_private_details() {
        let directory = tempfile::tempdir().unwrap();
        let raw_path = directory.path().join("private-lock-path");
        drop(directory);
        let raw_path_text = raw_path.to_string_lossy().into_owned();
        let read_error = bundled(FailingStore, raw_path.clone())
            .get(&account("credential"))
            .unwrap_err();
        let lock_error = bundled(SharedStore::default(), raw_path)
            .set(&account("credential"), b"value")
            .unwrap_err();

        assert_eq!(read_error.code, "secure-store-unavailable");
        assert_eq!(lock_error.code, "secure-store-unavailable");
        assert_eq!(
            read_error.message,
            unavailable(SecureStoreOperation::BundledRecordRead).message
        );
        assert_eq!(
            lock_error.message,
            unavailable(SecureStoreOperation::LockOpen).message
        );
        assert_ne!(read_error.message, lock_error.message);
        for error in [&read_error, &lock_error] {
            assert!(!error.message.contains("private-account-and-raw-error"));
            assert!(!error.message.contains(&raw_path_text));
        }
    }

    #[test]
    fn bundled_store_preserves_recognized_inner_categories_and_redacts_unknown_errors() {
        let dir = tempfile::tempdir().unwrap();
        let readback = bundled(
            CategorizedFailingStore {
                get_operation: Some(SecureStoreOperation::KeyringReadback),
                set_operation: None,
            },
            dir.path().join("readback-lock"),
        )
        .get(&account("credential"))
        .unwrap_err();
        let write = bundled(
            CategorizedFailingStore {
                get_operation: None,
                set_operation: Some(SecureStoreOperation::KeyringWrite),
            },
            dir.path().join("write-lock"),
        )
        .set(&account("credential"), b"value")
        .unwrap_err();
        let unknown = bundled(FailingStore, dir.path().join("unknown-lock"))
            .get(&account("credential"))
            .unwrap_err();

        assert_eq!(
            readback.message,
            unavailable(SecureStoreOperation::KeyringReadback).message
        );
        assert_eq!(
            write.message,
            unavailable(SecureStoreOperation::KeyringWrite).message
        );
        assert_eq!(
            unknown.message,
            unavailable(SecureStoreOperation::BundledRecordRead).message
        );
        assert!(!unknown.message.contains("private-account-and-raw-error"));
    }

    #[test]
    fn missing_bundled_entry_remains_absent() {
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(SharedStore::default(), dir.path().join("lock"));

        assert!(store.get(&account("credential")).unwrap().is_none());
    }

    #[test]
    fn noncanonical_bundled_accounts_pass_through() {
        let inner = SharedStore::default();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner.clone(), dir.path().join("lock"));
        for account in [
            format!(
                "credential:v2:{}:{DEVICE}",
                "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_uppercase()
            ),
            format!("key-cache:v2:{VAULT}:{DEVICE}:01"),
            format!("key-cache:v2:{VAULT}:{DEVICE}:+1"),
            format!("credential:v2:{VAULT}:{DEVICE}:extra"),
        ] {
            store.set(&account, b"value").unwrap();
            assert_eq!(store.get(&account).unwrap().unwrap().as_slice(), b"value");
            assert_eq!(
                inner.values.get(&account).unwrap().unwrap().as_slice(),
                b"value"
            );
        }
    }

    #[test]
    fn credential_reloads_and_key_cache_miss_reloads() {
        let inner = SharedStore::default();
        let dir = tempfile::tempdir().unwrap();
        let first = bundled(inner.clone(), dir.path().join("lock"));
        let second = bundled(inner.clone(), dir.path().join("lock"));
        first.set(&account("credential"), b"one").unwrap();
        assert_eq!(
            second
                .get(&account("credential"))
                .unwrap()
                .unwrap()
                .as_slice(),
            b"one"
        );
        first.set(&account("credential"), b"two").unwrap();
        assert_eq!(
            second
                .get(&account("credential"))
                .unwrap()
                .unwrap()
                .as_slice(),
            b"two"
        );
        assert!(second.get(&account("key-cache:7")).unwrap().is_none());
        first.set(&account("key-cache:7"), b"cache").unwrap();
        assert_eq!(
            second
                .get(&account("key-cache:7"))
                .unwrap()
                .unwrap()
                .as_slice(),
            b"cache"
        );
    }

    #[test]
    fn unknown_and_secrets_accounts_are_handled_safely() {
        let inner = SharedStore::default();
        let dir = tempfile::tempdir().unwrap();
        let store = bundled(inner.clone(), dir.path().join("lock"));
        store.set("other", b"value").unwrap();
        assert_eq!(store.get("other").unwrap().unwrap().as_slice(), b"value");
        assert_eq!(
            store.get("secrets:v3:x").unwrap_err().code,
            "secure-store-unavailable"
        );
        assert_eq!(
            store.set("secrets:v3:x", b"x").unwrap_err().code,
            "secure-store-unavailable"
        );
    }

    #[test]
    fn epochs_coexist_and_file_lock_preserves_concurrent_updates() {
        let inner = SharedStore::default();
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("lock");
        let a = Arc::new(bundled(inner.clone(), lock.clone()));
        let b = Arc::new(bundled(inner.clone(), lock));
        let left = {
            let a = a.clone();
            thread::spawn(move || {
                for _ in 0..20 {
                    a.set(&account("db-key"), b"key").unwrap();
                    a.set(&account("key-cache:1"), b"one").unwrap();
                }
            })
        };
        let right = {
            let b = b.clone();
            thread::spawn(move || {
                for _ in 0..20 {
                    b.set(&account("credential"), b"credential").unwrap();
                    b.set(&account("key-cache:2"), b"two").unwrap();
                }
            })
        };
        left.join().unwrap();
        right.join().unwrap();
        let verify = bundled(inner, dir.path().join("lock"));
        for field in ["db-key", "credential", "key-cache:1", "key-cache:2"] {
            assert!(verify.get(&account(field)).unwrap().is_some());
        }
    }
}
