use base64::{Engine, engine::general_purpose::STANDARD};
use peppy_plugin_package::{
    GrantFreshness, InstallSource, InstalledProvenance, PluginLink, PluginStore,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

// OpenSSL-generated public test vectors; the private keys were discarded.
const KEY1: &str = "-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEqFy4GHhtkIUPFI3wPxz23pM0Q/M1\nNfjXl2PltHzfNc/lv20bY6AeQRcjm5mrlASDXeSunGt2iALRTXg8+S1KIw==\n-----END PUBLIC KEY-----\n";
const KEY2: &str = "-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAESLreIG8cBYs7QK9orFWxjv1B4gpJ\n3fi+CQ00VMwVUUCraApTMI6rWhqcgfegis7oyDgK0aZZ6kHjJ4k1+4sfug==\n-----END PUBLIC KEY-----\n";
const SIG1: &str = "MEUCIQDPe0iqJfNqzCz3eUpYvSeMSMuNYMDt+R8cAPtXPETDKwIgEUF4KWLc2m5Qxl1NvTO2gJD3dOkh9aJ1hPy+ySmcL88=";
const SIG2: &str = "MEQCIBggWuqCOIU9F7fN0kRpeyMT7iW+4Dj11wj+HSbJL7NeAiBHwWzKvtDAykFzD8RUMz5ORH+JCinzvmCE0Q9z0dHWKg==";
const ZIP: &str = "UEsDBBQAAAAIAEdEhl3JiEq4gAAAALIAAAARAAAAcGVwcHktcGx1Z2luLmpzb241jjEKwzAMRe+i2Zhk9Q26dOxSMjipKCqRZWw3DRjfPVbbTOK/hz6/Aj3AwSJscfccV7RBCmYwEDxjV9d/3DBlktDJaAc7dOIj3U44GmBPavXYl35ETExZfQZ3nwxIoiedYZFQEs1vbXcVNsKPmvobRGGWvXcUKquuuHxzm1o7AFBLAwQUAAAACABHRIZdRargvBQAAAASAAAABwAAAG1haW4uanNLrSjILypRSElNSyzNKVGorrUGAFBLAQIUAxQAAAAIAEdEhl3JiEq4gAAAALIAAAARAAAAAAAAAAAAAACAAQAAAABwZXBweS1wbHVnaW4uanNvblBLAQIUAxQAAAAIAEdEhl1FquC8FAAAABIAAAAHAAAAAAAAAAAAAACAAa8AAABtYWluLmpzUEsFBgAAAAACAAIAdAAAAOgAAAAAAA==";
const ID: &str = "com.example.notes";
const DOWNGRADE_KEY: &str = "-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE9WjsOSNS0pkwcaCM236UVK5E3TfA\n9N/h5JK8j2yIeM2W+BliFbfrs6RDLv1IWNF/+8aP5OotxXo/uooX4fwnAQ==\n-----END PUBLIC KEY-----\n";
const OLD_ZIP: &str = "UEsDBBQAAAAIABFOhl3JiEq4gAAAALIAAAARAAAAcGVwcHktcGx1Z2luLmpzb241jjEKwzAMRe+i2Zhk9Q26dOxSMjipKCqRZWw3DRjfPVbbTOK/hz6/Aj3AwSJscfccV7RBCmYwEDxjV9d/3DBlktDJaAc7dOIj3U44GmBPavXYl35ETExZfQZ3nwxIoiedYZFQEs1vbXcVNsKPmvobRGGWvXcUKquuuHxzm1o7AFBLAwQUAAAACAARToZdRargvBQAAAASAAAABwAAAG1haW4uanNLrSjILypRSElNSyzNKVGorrUGAFBLAQIUAxQAAAAIABFOhl3JiEq4gAAAALIAAAARAAAAAAAAAAAAAACAAQAAAABwZXBweS1wbHVnaW4uanNvblBLAQIUAxQAAAAIABFOhl1FquC8FAAAABIAAAAHAAAAAAAAAAAAAACAAa8AAABtYWluLmpzUEsFBgAAAAACAAIAdAAAAOgAAAAAAA==";
const OLD_SIG: &str = "MEYCIQCCpznPJ+YyofFvlp4c5gyQl8DsRMt5MtIaRd3astwjSwIhANNDTmmO8y7HnQ5hkm5s0U5grmI0Z+H2vT/TdDXL121G";
const NEW_ZIP: &str = "UEsDBBQAAAAIABFOhl0ku6hLgAAAALIAAAARAAAAcGVwcHktcGx1Z2luLmpzb241jjEOwjAMRe/iOYoKY27AwsiCOqSthYzqOEpCqRTl7sRAJ+u/J3/9CrSAg1nY4u45rmiDFMxgIHjGrq7/uGHKJKGTsx3s0ImPdDvgyQB7UqvHPvUjYmLK6jO4+2hAEj3oCLOEkmh6abursBG+1dTfIAqT7L2jUFl1xeWb29jaB1BLAwQUAAAACAARToZdRargvBQAAAASAAAABwAAAG1haW4uanNLrSjILypRSElNSyzNKVGorrUGAFBLAQIUAxQAAAAIABFOhl0ku6hLgAAAALIAAAARAAAAAAAAAAAAAACAAQAAAABwZXBweS1wbHVnaW4uanNvblBLAQIUAxQAAAAIABFOhl1FquC8FAAAABIAAAAHAAAAAAAAAAAAAACAAa8AAABtYWluLmpzUEsFBgAAAAACAAIAdAAAAOgAAAAAAA==";
const NEW_SIG: &str = "MEUCIQCeU3Gjt9fRM+oyVhfMZXL9cw0PKsOM7MwWA8ic2V+I9QIgSYMmikIfh32FUsgSBi1fMYT251RS52SzQ41vb69/io8=";
const NEWER_ZIP: &str = "UEsDBBQAAAAIABFOhl1/qvYagAAAALIAAAARAAAAcGVwcHktcGx1Z2luLmpzb241jjEKwzAMRe+i2ZiUbr5Bl45dSgYnEUUlsoztpgHju9dqm0n899DnV6AFHMzCFnfPcUUbpGAGA8EzdnX9xw1TJgmdnO1gh058pNsBTwbYk1o99qkfERNTVp/B3UcDkuhBR5gllETTS9tdhY3wrab+BlGYZO8dhcqqKy7f3MbWPlBLAwQUAAAACAARToZdRargvBQAAAASAAAABwAAAG1haW4uanNLrSjILypRSElNSyzNKVGorrUGAFBLAQIUAxQAAAAIABFOhl1/qvYagAAAALIAAAARAAAAAAAAAAAAAACAAQAAAABwZXBweS1wbHVnaW4uanNvblBLAQIUAxQAAAAIABFOhl1FquC8FAAAABIAAAAHAAAAAAAAAAAAAACAAa8AAABtYWluLmpzUEsFBgAAAAACAAIAdAAAAOgAAAAAAA==";
const NEWER_SIG: &str = "MEUCIQDd/JWSU2w5iv6p3Yu/F5ooNPKEBagA8dbdEatTZy32+AIgOPXL53TyEbLA18UY+jgTxVmx6ERVYv8/BM3VYq16Sg0=";

#[test]
fn local_signed_downgrade_requires_explicit_commit_and_preserves_settings() {
    let root = tempfile::tempdir().unwrap();
    let fresh = Freshness::default();
    let open = || {
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh.clone()))
            .unwrap()
    };
    let mut store = open();
    let newer = store
        .preview_signed_zip(&STANDARD.decode(NEW_ZIP).unwrap(), DOWNGRADE_KEY, NEW_SIG)
        .unwrap();
    let link = PluginLink {
        url: "https://github.com/Old/repo#notes".into(),
        check_updates: false,
    };
    store
        .install_with_source(&newer.preview_id, InstallSource::Link(link.clone()), || {})
        .unwrap();
    store.set_enabled(ID, false).unwrap();
    let old = STANDARD.decode(OLD_ZIP).unwrap();
    assert!(
        store
            .preview_signed_zip(&old, DOWNGRADE_KEY, OLD_SIG)
            .is_err()
    );
    let preview = store
        .preview_signed_local_zip(&old, DOWNGRADE_KEY, OLD_SIG)
        .unwrap();
    assert!(preview.requires_approval);
    assert_eq!(
        store
            .pending_downgrade_from(&preview.preview_id)
            .unwrap()
            .as_deref(),
        Some("2.0.0")
    );
    let mut called = false;
    assert!(
        store
            .install_with(&preview.preview_id, || called = true)
            .is_err()
    );
    assert!(!called);
    assert_eq!(store.list().unwrap()[0].manifest.version, "2.0.0");
    assert_eq!(store.link(ID).unwrap(), Some(link.clone()));
    let preview = store
        .preview_signed_local_zip(&old, DOWNGRADE_KEY, OLD_SIG)
        .unwrap();
    store
        .install_approved_local_downgrade(&preview.preview_id, || called = true)
        .unwrap();
    assert!(called);
    assert!(
        store
            .install_approved_local_downgrade(&preview.preview_id, || {})
            .is_err()
    );
    drop(store);
    let store = open();
    assert_eq!(store.load_signed(ID).unwrap().manifest.version, "1.0.0");
    assert!(!store.list().unwrap()[0].enabled);
    assert_eq!(store.link(ID).unwrap(), Some(link));
}

#[test]
fn local_downgrade_is_fenced_by_changed_baseline_and_ordinary_previews() {
    let root = tempfile::tempdir().unwrap();
    let fresh = Freshness::default();
    let open = || {
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh.clone()))
            .unwrap()
    };
    let mut store = open();
    let newer = store
        .preview_signed_zip(&STANDARD.decode(NEW_ZIP).unwrap(), DOWNGRADE_KEY, NEW_SIG)
        .unwrap();
    store.install(&newer.preview_id).unwrap();
    let ordinary = store
        .preview_signed_zip(&STANDARD.decode(NEW_ZIP).unwrap(), DOWNGRADE_KEY, NEW_SIG)
        .unwrap();
    assert!(
        store
            .install_approved_local_downgrade(&ordinary.preview_id, || {})
            .is_err()
    );
    let preview = store
        .preview_signed_local_zip(&STANDARD.decode(OLD_ZIP).unwrap(), DOWNGRADE_KEY, OLD_SIG)
        .unwrap();
    let mut other = open();
    let successor = other
        .preview_signed_zip(
            &STANDARD.decode(NEWER_ZIP).unwrap(),
            DOWNGRADE_KEY,
            NEWER_SIG,
        )
        .unwrap();
    other.install(&successor.preview_id).unwrap();
    let mut called = false;
    assert!(
        store
            .install_approved_local_downgrade(&preview.preview_id, || called = true)
            .is_err()
    );
    assert!(!called);
    assert_eq!(store.list().unwrap()[0].manifest.version, "3.0.0");
}

#[test]
fn local_downgrade_uses_damaged_authenticated_baseline() {
    let root = tempfile::tempdir().unwrap();
    let fresh = Freshness::default();
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh)).unwrap();
    let newer = store
        .preview_signed_zip(&STANDARD.decode(NEW_ZIP).unwrap(), DOWNGRADE_KEY, NEW_SIG)
        .unwrap();
    store.install(&newer.preview_id).unwrap();
    let path = root
        .path()
        .join("binding-a")
        .join(ID)
        .join("versions")
        .join(&newer.tree_hash)
        .join("main.js");
    std::fs::write(path, b"tampered").unwrap();
    let old = STANDARD.decode(OLD_ZIP).unwrap();
    assert!(
        store
            .preview_signed_zip(&old, DOWNGRADE_KEY, OLD_SIG)
            .is_err()
    );
    let preview = store
        .preview_signed_local_zip(&old, DOWNGRADE_KEY, OLD_SIG)
        .unwrap();
    assert_eq!(
        store
            .pending_downgrade_from(&preview.preview_id)
            .unwrap()
            .as_deref(),
        Some("2.0.0")
    );
    assert!(preview.requires_approval);
    store
        .install_approved_local_downgrade(&preview.preview_id, || {})
        .unwrap();
    assert_eq!(store.load_signed(ID).unwrap().manifest.version, "1.0.0");
}

#[test]
fn damaged_authenticated_unsigned_baseline_rejects_ordinary_lower_previews() {
    let root = tempfile::tempdir().unwrap();
    let folder = developer_folder();
    let manifest_path = folder.path().join("peppy-plugin.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest["version"] = "2.0.0".into();
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    let initial = store.preview_folder(folder.path()).unwrap();
    store.install(&initial.preview_id).unwrap();
    let installed = root
        .path()
        .join("binding-a")
        .join(ID)
        .join("versions")
        .join(&initial.tree_hash)
        .join("main.js");
    std::fs::write(installed, b"tampered").unwrap();
    manifest["version"] = "1.0.0".into();
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let old = STANDARD.decode(OLD_ZIP).unwrap();
    assert_eq!(
        store.preview_folder(folder.path()).unwrap_err().code(),
        "plugin-downgrade"
    );
    assert_eq!(
        store.preview_zip_bytes(&old).unwrap_err().code(),
        "plugin-downgrade"
    );
    let archive = root.path().join("old.zip");
    std::fs::write(&archive, &old).unwrap();
    assert_eq!(
        store.preview_zip(&archive).unwrap_err().code(),
        "plugin-downgrade"
    );
    assert_eq!(
        store
            .preview_developer_folder(folder.path())
            .unwrap_err()
            .code(),
        "plugin-downgrade"
    );
    assert_eq!(
        store
            .preview_signed_zip(&old, DOWNGRADE_KEY, OLD_SIG)
            .unwrap_err()
            .code(),
        "plugin-downgrade"
    );
}

#[test]
fn damaged_unauthenticated_baseline_does_not_block_lower_preview() {
    let root = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    let newer = store
        .preview_zip_bytes(&STANDARD.decode(NEW_ZIP).unwrap())
        .unwrap();
    store.install(&newer.preview_id).unwrap();
    let installed = root
        .path()
        .join("binding-a")
        .join(ID)
        .join("versions")
        .join(&newer.tree_hash)
        .join("main.js");
    std::fs::write(installed, b"tampered").unwrap();
    let index_path = root.path().join("binding-a/.registry/index.json");
    let mut index: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&index_path).unwrap()).unwrap();
    index["plugins"][ID]["version"] = "9.0.0".into();
    std::fs::write(index_path, serde_json::to_vec(&index).unwrap()).unwrap();
    let preview = store
        .preview_zip_bytes(&STANDARD.decode(OLD_ZIP).unwrap())
        .unwrap();
    assert!(preview.requires_approval);
    assert!(preview.current.is_none());
    store.install(&preview.preview_id).unwrap();
}

#[test]
fn damaged_authenticated_downgrade_reports_historical_removed_grant() {
    let root = tempfile::tempdir().unwrap();
    let folder = developer_folder();
    let path = folder.path().join("peppy-plugin.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["version"] = "2.0.0".into();
    manifest["permissions"] = serde_json::json!(["storage"]);
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    let initial = store.preview_folder(folder.path()).unwrap();
    store.install(&initial.preview_id).unwrap();
    let installed = root
        .path()
        .join("binding-a")
        .join(ID)
        .join("versions")
        .join(&initial.tree_hash)
        .join("main.js");
    std::fs::write(installed, b"tampered").unwrap();
    assert!(store.load(ID).is_err());
    let preview = store
        .preview_signed_local_zip(&STANDARD.decode(OLD_ZIP).unwrap(), DOWNGRADE_KEY, OLD_SIG)
        .unwrap();
    assert!(preview.requires_approval);
    assert!(preview.current.is_none());
    assert_eq!(
        preview.removed.permissions,
        vec![peppy_plugin_api::Permission::Storage]
    );
    assert!(store.load(ID).is_err());
}

#[derive(Clone, Default)]
struct Freshness(Arc<Mutex<HashMap<String, Vec<u8>>>>);

impl GrantFreshness for Freshness {
    fn get(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }
    fn set(&self, id: &str, value: &[u8]) -> std::io::Result<()> {
        self.0.lock().unwrap().insert(id.to_owned(), value.to_vec());
        Ok(())
    }
}

struct FailSecondRead {
    inner: Freshness,
    reads: Arc<AtomicUsize>,
}

impl GrantFreshness for FailSecondRead {
    fn get(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
        if self.reads.fetch_add(1, Ordering::SeqCst) != 0 {
            return Err(std::io::Error::other("unexpected second anchor read"));
        }
        self.inner.get(id)
    }
    fn set(&self, id: &str, value: &[u8]) -> std::io::Result<()> {
        self.inner.set(id, value)
    }
}

fn zip() -> Vec<u8> {
    STANDARD.decode(ZIP).unwrap()
}

#[test]
fn signed_package_verifier_binds_archive_identity_to_the_validated_tree() {
    let bytes = zip();
    let verified = peppy_plugin_package::verify_signed_package(&bytes, KEY1, SIG1).unwrap();
    assert_eq!(verified.package().manifest.id, ID);
    assert_eq!(
        verified.archive_digest(),
        hex::encode(Sha256::digest(&bytes))
    );
    let signer = peppy_plugin_signature::PublisherKey::from_pem(KEY1)
        .unwrap()
        .fingerprint();
    assert_eq!(verified.signer(), signer);
    assert_eq!(
        verified.package().tree_hash,
        peppy_plugin_package::tree_hash(&verified.package().files)
    );
    let mut tampered = bytes;
    tampered[0] ^= 1;
    assert!(peppy_plugin_package::verify_signed_package(&tampered, KEY1, SIG1).is_err());
    assert!(peppy_plugin_package::verify_signed_package(&zip(), KEY2, SIG1).is_err());
}

fn developer_folder() -> tempfile::TempDir {
    use std::io::Read;
    let dir = tempfile::tempdir().unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip())).unwrap();
    for name in ["peppy-plugin.json", "main.js"] {
        let mut bytes = Vec::new();
        archive
            .by_name(name)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        std::fs::write(dir.path().join(name), bytes).unwrap();
    }
    dir
}

#[test]
fn damaged_repair_preview_preserves_prior_signer_and_link_for_consent() {
    let root = tempfile::tempdir().unwrap();
    let fresh = Freshness::default();
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh)).unwrap();
    let old_link = PluginLink {
        url: "https://github.com/Old/repo#notes".into(),
        check_updates: false,
    };
    let new_link = PluginLink {
        url: "https://github.com/New/repo#notes".into(),
        check_updates: true,
    };
    let first = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    assert_eq!(
        store.pending_previous_identity(&first.preview_id).unwrap(),
        None
    );
    let old_signer = store.pending_signer(&first.preview_id).unwrap();
    store
        .install_with_source(
            &first.preview_id,
            InstallSource::Link(old_link.clone()),
            || {},
        )
        .unwrap();
    let path = root
        .path()
        .join("binding-a")
        .join(ID)
        .join("versions")
        .join(&first.tree_hash)
        .join("main.js");
    std::fs::write(path, b"tampered").unwrap();
    assert!(store.installed_signer(ID).is_err());
    let repair = store.preview_signed_zip(&zip(), KEY2, SIG2).unwrap();
    let new_signer = store.pending_signer(&repair.preview_id).unwrap();
    assert_ne!(old_signer, new_signer);
    assert_eq!(
        store.pending_previous_identity(&repair.preview_id).unwrap(),
        Some((old_signer, Some(old_link)))
    );
    assert!(repair.requires_approval);
    store
        .install_with_source(
            &repair.preview_id,
            InstallSource::Link(new_link.clone()),
            || {},
        )
        .unwrap();
    assert_eq!(store.installed_signer(ID).unwrap(), new_signer);
    assert_eq!(store.link(ID).unwrap(), Some(new_link));
    assert!(store.pending_previous_identity(&repair.preview_id).is_err());
}

#[test]
fn damaged_repair_identity_snapshot_cannot_commit_over_a_changed_baseline() {
    let root = tempfile::tempdir().unwrap();
    let fresh = Freshness::default();
    let open = || {
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh.clone()))
            .unwrap()
    };
    let mut first = open();
    let initial = first.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    first.install(&initial.preview_id).unwrap();
    let path = root
        .path()
        .join("binding-a")
        .join(ID)
        .join("versions")
        .join(&initial.tree_hash)
        .join("main.js");
    std::fs::write(path, b"tampered").unwrap();
    let stale = first.preview_signed_zip(&zip(), KEY2, SIG2).unwrap();
    let old_identity = first.pending_previous_identity(&stale.preview_id).unwrap();
    let mut other = open();
    let replacement = other.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    other.install(&replacement.preview_id).unwrap();
    assert_eq!(
        first.pending_previous_identity(&stale.preview_id).unwrap(),
        old_identity
    );
    let mut called = false;
    let error = first
        .install_with(&stale.preview_id, || called = true)
        .unwrap_err();
    assert_eq!(error.code(), "plugin-preview-expired");
    assert!(!called);
}

#[test]
fn preview_identity_does_not_trust_an_unauthenticated_record() {
    let root = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    let initial = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    store.install(&initial.preview_id).unwrap();
    let path = root.path().join("binding-a/.registry/index.json");
    let mut index: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    index["plugins"][ID]["signer"] = "forged".into();
    std::fs::write(path, serde_json::to_vec(&index).unwrap()).unwrap();
    let preview = store.preview_signed_zip(&zip(), KEY2, SIG2).unwrap();
    assert_eq!(
        store
            .pending_previous_identity(&preview.preview_id)
            .unwrap(),
        None
    );
    assert!(store.pending_previous_identity("missing").is_err());
}

#[test]
fn developer_provenance_requires_consent_and_authenticates_on_load() {
    let root = tempfile::tempdir().unwrap();
    let folder = developer_folder();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    let legacy = store.preview_zip_bytes(&zip()).unwrap();
    store.install(&legacy.preview_id).unwrap();
    assert!(store.load_developer_folder(ID).is_err());
    let preview = store.preview_developer_folder(folder.path()).unwrap();
    assert!(preview.requires_approval);
    store.install(&preview.preview_id).unwrap();
    assert!(store.load_developer_folder(ID).is_ok());
    assert!(store.load_signed(ID).is_err());
    assert!(
        !store
            .preview_developer_folder(folder.path())
            .unwrap()
            .requires_approval
    );
    drop(store);
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    assert!(store.load_developer_folder(ID).is_ok());
    let unsigned = store.preview_zip_bytes(&zip()).unwrap();
    assert!(unsigned.requires_approval);
    store.install(&unsigned.preview_id).unwrap();
    assert!(store.load_developer_folder(ID).is_err());
    let path = root.path().join("binding-a/.registry/index.json");
    let mut index: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    index["plugins"][ID]["developerFolder"] = true.into();
    std::fs::write(path, serde_json::to_vec(&index).unwrap()).unwrap();
    assert!(store.load_developer_folder(ID).is_err());
}

#[test]
fn developer_folder_cannot_replace_signed_or_claim_official_identity() {
    let root = tempfile::tempdir().unwrap();
    let folder = developer_folder();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    let signed = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    store.install(&signed.preview_id).unwrap();
    assert!(store.preview_developer_folder(folder.path()).is_err());
    let path = folder.path().join("peppy-plugin.json");
    let manifest = std::fs::read_to_string(&path)
        .unwrap()
        .replace(ID, "pro.peppy.whatsapp");
    std::fs::write(path, manifest).unwrap();
    assert!(store.preview_developer_folder(folder.path()).is_err());
}

#[test]
fn developer_preview_cannot_be_installed_with_a_link_source() {
    let root = tempfile::tempdir().unwrap();
    let folder = developer_folder();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    let preview = store.preview_developer_folder(folder.path()).unwrap();
    let link = PluginLink {
        url: "https://github.com/Owner/repo#notes".into(),
        check_updates: true,
    };
    assert!(
        store
            .install_with_source(&preview.preview_id, InstallSource::Link(link), || {})
            .is_err()
    );
}

#[test]
fn developer_first_install_requires_approval_and_tree_integrity() {
    let root = tempfile::tempdir().unwrap();
    let folder = developer_folder();
    let fresh = Freshness::default();
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh.clone()))
            .unwrap();
    let preview = store.preview_developer_folder(folder.path()).unwrap();
    assert!(preview.requires_approval);
    store.install(&preview.preview_id).unwrap();
    drop(store);
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh)).unwrap();
    assert!(store.load_developer_folder(ID).is_ok());
    let signed = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    assert!(signed.requires_approval);
    store.install(&signed.preview_id).unwrap();
    assert!(store.load_developer_folder(ID).is_err());
    assert!(store.load_signed(ID).is_ok());
}

#[test]
fn developer_load_rejects_a_modified_tree() {
    let root = tempfile::tempdir().unwrap();
    let folder = developer_folder();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    let preview = store.preview_developer_folder(folder.path()).unwrap();
    store.install(&preview.preview_id).unwrap();
    store.set_enabled(ID, false).unwrap();
    let path = root
        .path()
        .join("binding-a")
        .join(ID)
        .join("versions")
        .join(&preview.tree_hash)
        .join("main.js");
    std::fs::write(path, b"tampered").unwrap();
    assert!(store.load_developer_folder(ID).is_err());
    let repair = store.preview_developer_folder(folder.path()).unwrap();
    assert!(repair.requires_approval);
    store.install(&repair.preview_id).unwrap();
    assert!(!store.list().unwrap()[0].enabled);
}

#[test]
fn invalid_signature_is_rejected_before_preview() {
    let root = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    assert!(
        store
            .preview_signed_zip(b"not a zip", "bad key", "bad signature")
            .is_err()
    );
}

#[test]
fn signed_install_reopens_and_cannot_be_replaced_unsigned() {
    let root = tempfile::tempdir().unwrap();
    let fresh = Freshness::default();
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh.clone()))
            .unwrap();
    let preview = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    assert!(preview.requires_approval);
    let signer = store.pending_signer(&preview.preview_id).unwrap().unwrap();
    store.install(&preview.preview_id).unwrap();
    let index: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.path().join("binding-a/.registry/index.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        index["plugins"][ID]["archiveDigest"],
        hex::encode(Sha256::digest(zip()))
    );
    drop(store);
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh)).unwrap();
    assert_eq!(store.installed_signer(ID).unwrap(), Some(signer));
    assert!(store.preview_zip_bytes(&zip()).is_err());
    let mut tampered = zip();
    tampered[0] ^= 1;
    assert!(store.preview_signed_zip(&tampered, KEY1, SIG1).is_err());
}

#[test]
fn signed_repair_and_signer_change_require_approval() {
    let root = tempfile::tempdir().unwrap();
    let fresh = Freshness::default();
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh.clone()))
            .unwrap();
    let unsigned = store.preview_zip_bytes(&zip()).unwrap();
    store.install(&unsigned.preview_id).unwrap();
    let repair = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    assert!(repair.requires_approval);
    store.install(&repair.preview_id).unwrap();
    drop(store);
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh)).unwrap();
    let first = store.installed_signer(ID).unwrap().unwrap();
    let same = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    assert!(!same.requires_approval);
    let changed = store.preview_signed_zip(&zip(), KEY2, SIG2).unwrap();
    assert!(changed.requires_approval);
    let second = store.pending_signer(&changed.preview_id).unwrap().unwrap();
    assert_ne!(first, second);
    store.install(&changed.preview_id).unwrap();
    assert_eq!(store.installed_signer(ID).unwrap(), Some(second));
}

#[test]
fn altered_authenticated_signer_is_not_accepted() {
    let root = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    let preview = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    store.install(&preview.preview_id).unwrap();
    let path = root.path().join("binding-a/.registry/index.json");
    let mut index: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    index["plugins"][ID]["signer"] = "attacker".into();
    std::fs::write(path, serde_json::to_vec(&index).unwrap()).unwrap();
    assert!(store.installed_signer(ID).is_err());
    assert!(store.load_signed(ID).is_err());
}

#[test]
fn official_id_cannot_be_installed_unsigned() {
    use std::io::Write;
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    writer.start_file("peppy-plugin.json", options).unwrap();
    writer.write_all(br#"{"id":"pro.peppy.whatsapp","name":"WhatsApp","version":"1.0.0","apiVersion":1,"main":"main.js","permissions":[],"origins":[],"contributes":{"views":[{"id":"inbox","title":"Inbox"}]}}"#).unwrap();
    writer.start_file("main.js", options).unwrap();
    writer.write_all(b"export default {};").unwrap();
    let bytes = writer.finish().unwrap().into_inner();
    let root = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    assert!(store.preview_zip_bytes(&bytes).is_err());
}

#[test]
fn official_id_rejects_a_valid_signature_from_another_publisher() {
    let key = "-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEeiXL5bNMEr3DrsrwEW0ZouNSJZAh\nfyNlm1xkSEHX7AA8UfkQCMw/uskLqWAJxzqRy9OTTo5ousdOx+qMaCoXaQ==\n-----END PUBLIC KEY-----\n";
    let signature = "MEYCIQD3Qz+vQGWUJbw1UxJI3aWmA/PdfLICtcaoCCNkCW/DCgIhAI/tut4A/rSIHegSXmj421/Oq1j8TELQiWweGmlp63fp";
    let bytes = STANDARD.decode("UEsDBBQAAAAIAFlFhl2ydhfrgwAAALYAAAARAAAAcGVwcHktcGx1Z2luLmpzb241jrEOwjAMRP/FcxS1azdGfgAG1CEFqxiRxEpCC4ry77WLOp3uPel0FegBA3CKlpH5Z9enK9kxg4HgPIq7KjntZMGUKQaBve1sJ8QxXQ7YG/CO1GrYVxbPmDxl9RmG22ggJprpKPcYSqLpU1BAhYVwVVP/pyhM8Ssbhcpbj5z33sbWNlBLAwQUAAAACABZRYZdRargvBQAAAASAAAABwAAAG1haW4uanNLrSjILypRSElNSyzNKVGorrUGAFBLAQIUAxQAAAAIAFlFhl2ydhfrgwAAALYAAAARAAAAAAAAAAAAAACAAQAAAABwZXBweS1wbHVnaW4uanNvblBLAQIUAxQAAAAIAFlFhl1FquC8FAAAABIAAAAHAAAAAAAAAAAAAACAAbIAAABtYWluLmpzUEsFBgAAAAACAAIAdAAAAOsAAAAAAA==").unwrap();
    let publisher = peppy_plugin_signature::PublisherKey::from_pem(key).unwrap();
    publisher
        .verify_digest(&Sha256::digest(&bytes).into(), signature)
        .unwrap();
    assert!(peppy_plugin_package::verify_signed_package(&bytes, key, signature).is_err());
    let root = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    assert!(store.preview_signed_zip(&bytes, key, signature).is_err());
}

#[test]
fn unsigned_preview_refuses_signed_install_without_rechecking_anchor() {
    let root = tempfile::tempdir().unwrap();
    let fresh = Freshness::default();
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh.clone()))
            .unwrap();
    let preview = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    store.install(&preview.preview_id).unwrap();
    drop(store);
    let reads = Arc::new(AtomicUsize::new(0));
    // Start with a wrapper that tolerates recovery and reset its count after opening.
    let guard = FailSecondRead {
        inner: fresh,
        reads: reads.clone(),
    };
    // Opening performs one read during recovery.
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(guard)).unwrap();
    reads.store(0, Ordering::SeqCst);
    assert!(store.preview_zip_bytes(&zip()).is_err());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

fn only_entry(store: &PluginStore) -> peppy_plugin_package::InstalledEntry {
    let mut entries = store.list().unwrap();
    assert_eq!(entries.len(), 1);
    entries.remove(0)
}

#[test]
fn listed_provenance_follows_the_authenticated_record() {
    let root = tempfile::tempdir().unwrap();
    let folder = developer_folder();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    let legacy = store.preview_zip_bytes(&zip()).unwrap();
    store.install(&legacy.preview_id).unwrap();
    let entry = only_entry(&store);
    assert!(entry.approved);
    assert_eq!(entry.provenance, InstalledProvenance::Unsigned);

    let developer = store.preview_developer_folder(folder.path()).unwrap();
    store.install(&developer.preview_id).unwrap();
    let entry = only_entry(&store);
    assert!(entry.approved);
    assert_eq!(entry.provenance, InstalledProvenance::DeveloperFolder);

    let signed = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    store.install(&signed.preview_id).unwrap();
    let entry = only_entry(&store);
    assert!(entry.approved);
    assert_eq!(entry.provenance, InstalledProvenance::Signed);

    let file = root
        .path()
        .join("binding-a")
        .join(ID)
        .join("versions")
        .join(&signed.tree_hash)
        .join("main.js");
    std::fs::write(file, b"tampered").unwrap();
    let entry = only_entry(&store);
    assert!(!entry.approved);
    assert_eq!(entry.provenance, InstalledProvenance::Unsigned);
}

#[test]
fn signed_load_requires_an_authenticated_signer_and_matching_tree() {
    let root = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open(root.path(), "binding-a", [7; 32]).unwrap();
    let unsigned = store.preview_zip_bytes(&zip()).unwrap();
    store.install(&unsigned.preview_id).unwrap();
    assert!(store.load(ID).is_ok());
    assert!(store.load_signed(ID).is_err());
    let signed = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    store.install(&signed.preview_id).unwrap();
    assert_eq!(store.load_signed(ID).unwrap().tree_hash, signed.tree_hash);
    let file = root
        .path()
        .join("binding-a")
        .join(ID)
        .join("versions")
        .join(&signed.tree_hash)
        .join("main.js");
    std::fs::write(file, b"tampered").unwrap();
    assert!(store.load_signed(ID).is_err());
}

#[test]
fn signed_repair_preserves_authenticated_settings_not_damaged_grant() {
    let root = tempfile::tempdir().unwrap();
    let fresh = Freshness::default();
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh.clone()))
            .unwrap();
    let first = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    let link = PluginLink {
        url: "https://github.com/Owner/repo#notes".into(),
        check_updates: true,
    };
    store
        .install_with_source(&first.preview_id, InstallSource::Link(link.clone()), || {})
        .unwrap();
    store.set_enabled(ID, false).unwrap();
    let index_path = root.path().join("binding-a/.registry/index.json");
    let before: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&index_path).unwrap()).unwrap();
    let file = root
        .path()
        .join("binding-a")
        .join(ID)
        .join("versions")
        .join(&first.tree_hash)
        .join("main.js");
    std::fs::write(file, b"tampered").unwrap();
    let repair = store.preview_signed_zip(&zip(), KEY1, SIG1).unwrap();
    assert!(repair.requires_approval);
    assert!(repair.current.is_none());
    store.install(&repair.preview_id).unwrap();
    let after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&index_path).unwrap()).unwrap();
    assert_eq!(
        after["plugins"][ID]["installedAt"],
        before["plugins"][ID]["installedAt"]
    );
    assert_eq!(
        after["plugins"][ID]["installId"],
        before["plugins"][ID]["installId"]
    );
    assert_eq!(
        after["plugins"][ID]["recordVersion"].as_u64().unwrap(),
        before["plugins"][ID]["recordVersion"].as_u64().unwrap() + 1
    );
    drop(store);
    let store =
        PluginStore::open_protected(root.path(), "binding-a", [7; 32], Box::new(fresh)).unwrap();
    assert!(!store.list().unwrap()[0].enabled);
    assert_eq!(store.link(ID).unwrap(), Some(link));
    assert!(store.load_signed(ID).is_ok());
}
