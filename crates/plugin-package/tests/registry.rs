use base64::{Engine, engine::general_purpose::STANDARD};
use p256::ecdsa::{Signature, SigningKey, signature::hazmat::PrehashSigner};
use p256::elliptic_curve::Generate;
use p256::pkcs8::{EncodePublicKey, LineEnding};
use peppy_plugin_package::{
    GrantFreshness, PluginStore, VerifiedRegistryPackage,
    verify_registry_package as verify_expected,
};
use peppy_plugin_signature::{
    PublisherKey,
    registry::{ReleaseApproval, ReleaseStatus, SignedReleaseApproval, SignedReleaseStatus},
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Cursor, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

fn archive(id: &str, version: &str) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("peppy-plugin.json", options).unwrap();
    write!(
        zip,
        "{}",
        serde_json::json!({
            "id": id, "name": "Notes", "version": version, "apiVersion": 1,
            "main": "main.js", "permissions": ["storage"], "origins": [],
            "contributes": { "views": [{ "id": "inbox", "title": "Inbox" }] }
        })
    )
    .unwrap();
    zip.start_file("main.js", options).unwrap();
    zip.write_all(b"export default {}").unwrap();
    zip.finish().unwrap().into_inner()
}

fn sign(key: &SigningKey, digest: [u8; 32]) -> String {
    let signature: Signature = key.sign_prehash(&digest).unwrap();
    STANDARD.encode(signature.to_der().as_bytes())
}

fn fixture(
    bytes: &[u8],
) -> (
    SigningKey,
    PublisherKey,
    SignedReleaseApproval,
    SignedReleaseStatus,
) {
    let signing = SigningKey::generate();
    let pem = signing
        .verifying_key()
        .to_public_key_pem(LineEnding::LF)
        .unwrap();
    let public = PublisherKey::from_pem(&pem).unwrap();
    let approval = ReleaseApproval {
        plugin_id: "com.example.plugin".into(),
        version: "1.2.3".into(),
        archive_sha256: hex::encode(Sha256::digest(bytes)),
        archive_size: bytes.len() as u64,
        source_repo_id: 42,
        source_commit: "a".repeat(40),
        serial: 7,
    };
    let status = ReleaseStatus {
        serial: approval.serial,
        archive_sha256: approval.archive_sha256.clone(),
        generation: 3,
        published: true,
        issued_at: 100,
        expires_at: 200,
    };
    let approval = SignedReleaseApproval {
        signature: sign(&signing, approval.digest().unwrap()),
        approval,
    };
    let status = SignedReleaseStatus {
        signature: sign(&signing, status.digest().unwrap()),
        status,
    };
    (signing, public, approval, status)
}

fn verify_registry_package(
    bytes: &[u8],
    approval: &SignedReleaseApproval,
    status: &SignedReleaseStatus,
    key: &PublisherKey,
    now: u64,
    min_generation: u64,
) -> peppy_plugin_package::Result<VerifiedRegistryPackage> {
    verify_expected(
        bytes,
        &approval.approval,
        approval,
        status,
        key,
        now,
        min_generation,
    )
}

#[test]
fn rejects_mismatch_with_independently_expected_descriptor() {
    let bytes = archive("com.example.plugin", "1.2.3");
    let (_, public, approval, status) = fixture(&bytes);
    for expected in [
        ReleaseApproval {
            source_repo_id: 43,
            ..approval.approval.clone()
        },
        ReleaseApproval {
            source_commit: "b".repeat(40),
            ..approval.approval.clone()
        },
        ReleaseApproval {
            version: "1.2.4".into(),
            ..approval.approval.clone()
        },
    ] {
        assert!(verify_expected(&bytes, &expected, &approval, &status, &public, 150, 3).is_err());
    }
}

#[test]
fn accepts_only_authenticated_published_matching_archive() {
    let bytes = archive("com.example.plugin", "1.2.3");
    let (key, public, approval, status) = fixture(&bytes);
    let verified = verify_registry_package(&bytes, &approval, &status, &public, 150, 3).unwrap();
    assert_eq!(verified.package().manifest.id, "com.example.plugin");
    assert_eq!(verified.approval(), &approval.approval);
    assert_eq!(verified.status(), &status.status);
    let mut tampered = bytes.clone();
    tampered[0] ^= 1;
    assert!(verify_registry_package(&tampered, &approval, &status, &public, 150, 3).is_err());
    let (_, other, _, _) = fixture(&bytes);
    assert!(verify_registry_package(&bytes, &approval, &status, &other, 150, 3).is_err());
    let mut bad = approval.clone();
    bad.approval.serial += 1;
    assert!(verify_registry_package(&bytes, &bad, &status, &public, 150, 3).is_err());
    let mut bad = status.clone();
    bad.status.generation += 1;
    assert!(verify_registry_package(&bytes, &approval, &bad, &public, 150, 3).is_err());
    assert!(verify_registry_package(&bytes, &approval, &status, &public, 201, 3).is_err());
    assert!(verify_registry_package(&bytes, &approval, &status, &public, 200, 3).is_err());
    assert!(verify_registry_package(&bytes, &approval, &status, &public, 99, 3).is_err());
    assert!(verify_registry_package(&bytes, &approval, &status, &public, 150, 4).is_err());
    let mut removed = status.clone();
    removed.status.published = false;
    removed.signature = sign(&key, removed.status.digest().unwrap());
    assert!(verify_registry_package(&bytes, &approval, &removed, &public, 150, 3).is_err());
    let mut unrelated = status.clone();
    unrelated.status.serial += 1;
    unrelated.signature = sign(&key, unrelated.status.digest().unwrap());
    assert!(verify_registry_package(&bytes, &approval, &unrelated, &public, 150, 3).is_err());
}

#[test]
fn rejects_manifest_identity_mismatches_and_reserved_ids() {
    for (id, version) in [
        ("com.example.other", "1.2.3"),
        ("com.example.plugin", "1.2.4"),
        ("pro.peppy.whatsapp", "1.2.3"),
    ] {
        let bytes = archive(id, version);
        let (_, public, approval, status) = fixture(&bytes);
        assert!(verify_registry_package(&bytes, &approval, &status, &public, 150, 3).is_err());
    }
    let bytes = archive("com.example.plugin", "1.2.3");
    let (_, public, mut approval, status) = fixture(&bytes);
    approval.approval.plugin_id = "pro.peppy.whatsapp".into();
    assert!(verify_registry_package(&bytes, &approval, &status, &public, 150, 3).is_err());
}

#[test]
fn rejects_authenticated_invalid_zip() {
    let bytes = b"not a zip";
    let (_, public, approval, status) = fixture(bytes);
    assert!(verify_registry_package(bytes, &approval, &status, &public, 150, 3).is_err());
}

#[derive(Clone, Default)]
struct ProtectedAnchors(Arc<Mutex<HashMap<String, Vec<u8>>>>);

impl GrantFreshness for ProtectedAnchors {
    fn get(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }

    fn set(&self, id: &str, value: &[u8]) -> std::io::Result<()> {
        self.0.lock().unwrap().insert(id.into(), value.to_vec());
        Ok(())
    }
}

#[test]
fn registry_install_survives_reopen_but_never_falls_back_to_a_generic_package() {
    let bytes = archive("com.example.plugin", "1.2.3");
    let (signing, key, approval, mut status) = fixture(&bytes);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    status.status.issued_at = now;
    status.status.expires_at = now + 900;
    status.signature = sign(&signing, status.status.digest().unwrap());
    let verified = verify_registry_package(&bytes, &approval, &status, &key, now, 0).unwrap();
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let open = || {
        PluginStore::open_protected(root.path(), "binding", [5; 32], Box::new(anchors.clone()))
            .unwrap()
    };
    let mut store = open();
    let preview = store.preview_registry_package(verified, &key).unwrap();
    store.install(&preview.preview_id).unwrap();
    drop(store);
    let mut store = open();
    let plugin_id = &approval.approval.plugin_id;
    assert_eq!(
        store
            .load_registry(plugin_id, &status, &key)
            .unwrap()
            .manifest
            .id,
        *plugin_id,
    );
    assert!(store.load(plugin_id).is_err());
    assert!(store.load_signed(plugin_id).is_err());
    assert!(store.preview_zip_bytes(&bytes).is_err());

    let tree_hash = store.list().unwrap().remove(0).tree_hash;
    let main = root
        .path()
        .join("binding")
        .join(plugin_id)
        .join("versions")
        .join(tree_hash)
        .join("main.js");
    let original_main = std::fs::read(&main).unwrap();
    std::fs::write(&main, b"damaged").unwrap();
    let mut renewed = status.clone();
    renewed.status.generation += 1;
    renewed.signature = sign(&signing, renewed.status.digest().unwrap());
    assert!(store.load_registry(plugin_id, &renewed, &key).is_err());
    std::fs::write(&main, original_main).unwrap();
    drop(store);
    let mut store = open();
    assert!(store.load_registry(plugin_id, &status, &key).is_err());
    assert!(store.load_registry(plugin_id, &renewed, &key).is_ok());

    let mut revoked = renewed.clone();
    revoked.status.generation += 1;
    revoked.status.published = false;
    revoked.signature = sign(&signing, revoked.status.digest().unwrap());
    assert!(store.load_registry(plugin_id, &revoked, &key).is_err());
    drop(store);
    let mut store = open();
    assert!(store.load_registry(plugin_id, &renewed, &key).is_err());
    let registry_index = root.path().join("binding/.registry/index.json");
    let saved = std::fs::read(&registry_index).unwrap();
    std::fs::remove_file(&registry_index).unwrap();
    assert!(store.preview_zip_bytes(&bytes).is_err());
    std::fs::write(&registry_index, saved).unwrap();
    store.remove(plugin_id).unwrap();
    assert!(store.list().unwrap().is_empty());
    assert!(store.preview_zip_bytes(&bytes).is_err());
    let verified = verify_registry_package(&bytes, &approval, &renewed, &key, now, 0).unwrap();
    assert!(store.preview_registry_package(verified, &key).is_err());
}

/// A registry install of `com.example.plugin` in a fresh store, with its approval and status.
fn installed_registry(
    root: &std::path::Path,
    anchors: &ProtectedAnchors,
) -> (PluginStore, SigningKey, PublisherKey, SignedReleaseStatus) {
    let bytes = archive("com.example.plugin", "1.2.3");
    let (signing, key, approval, mut status) = fixture(&bytes);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    status.status.issued_at = now;
    status.status.expires_at = now + 900;
    status.signature = sign(&signing, status.status.digest().unwrap());
    let verified = verify_registry_package(&bytes, &approval, &status, &key, now, 0).unwrap();
    let mut store =
        PluginStore::open_protected(root, "binding", [5; 32], Box::new(anchors.clone())).unwrap();
    let preview = store.preview_registry_package(verified, &key).unwrap();
    store.install(&preview.preview_id).unwrap();
    (store, signing, key, status)
}

fn registry_index(root: &std::path::Path) -> std::path::PathBuf {
    root.join("binding/.registry/index.json")
}

#[test]
fn a_registry_install_is_approved_while_the_registry_says_so() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let (store, _, _, _) = installed_registry(root.path(), &anchors);
    match store.approval("com.example.plugin").unwrap() {
        peppy_plugin_package::Approval::Approved { manifest, .. } => {
            assert_eq!(manifest.id, "com.example.plugin");
        }
        other => panic!("expected an approved registry install, got {other:?}"),
    }
}

#[test]
fn a_revoked_registry_install_is_not_approved() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let (mut store, signing, key, status) = installed_registry(root.path(), &anchors);
    let mut revoked = status.clone();
    revoked.status.generation += 1;
    revoked.status.published = false;
    revoked.signature = sign(&signing, revoked.status.digest().unwrap());
    assert!(
        store
            .load_registry("com.example.plugin", &revoked, &key)
            .is_err()
    );
    let answer = store.approval("com.example.plugin");
    assert!(
        matches!(answer, Ok(peppy_plugin_package::Approval::NotApproved)),
        "{answer:?}"
    );
}

#[test]
fn a_disabled_registry_install_is_not_approved() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let (mut store, _, _, _) = installed_registry(root.path(), &anchors);
    store.set_enabled("com.example.plugin", false).unwrap();
    assert!(matches!(
        store.approval("com.example.plugin").unwrap(),
        peppy_plugin_package::Approval::NotApproved
    ));
}

#[test]
fn a_removed_registry_install_is_not_installed_and_its_tombstone_is_not_a_grant() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let (mut store, _, _, _) = installed_registry(root.path(), &anchors);
    store.remove("com.example.plugin").unwrap();
    assert!(matches!(
        store.approval("com.example.plugin").unwrap(),
        peppy_plugin_package::Approval::NotInstalled
    ));
}

#[test]
fn a_registry_tombstone_beside_an_index_entry_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let (mut store, _, _, _) = installed_registry(root.path(), &anchors);
    let before_removal = std::fs::read(registry_index(root.path())).unwrap();
    store.remove("com.example.plugin").unwrap();
    // The removal's tombstone is the anchor; an index that still holds the entry conflicts with it.
    std::fs::write(registry_index(root.path()), before_removal).unwrap();
    assert!(store.approval("com.example.plugin").is_err());
}

#[test]
fn a_registry_anchor_without_its_index_key_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let (store, _, _, _) = installed_registry(root.path(), &anchors);
    let mut index: serde_json::Value =
        serde_json::from_slice(&std::fs::read(registry_index(root.path())).unwrap()).unwrap();
    index["plugins"]
        .as_object_mut()
        .unwrap()
        .remove("com.example.plugin");
    std::fs::write(registry_index(root.path()), index.to_string()).unwrap();
    assert!(
        store.approval("com.example.plugin").is_err(),
        "a registry anchor that names a record is not proof that the plugin was removed"
    );
}

/// A clock the test sets. The store reads it in milliseconds.
#[derive(Clone)]
struct ManualClock(Arc<AtomicU64>);

impl ManualClock {
    fn at(secs: u64) -> Self {
        Self(Arc::new(AtomicU64::new(secs * 1000)))
    }

    fn set_secs(&self, secs: u64) {
        self.0.store(secs * 1000, Ordering::SeqCst);
    }
}

impl peppy_plugin_package::Clock for ManualClock {
    fn now_millis(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

const ISSUED: u64 = 1_000_000;
const EXPIRES: u64 = ISSUED + 3_600;

fn status_at(
    signing: &SigningKey,
    approval: &peppy_plugin_signature::registry::ReleaseApproval,
    generation: u64,
    published: bool,
    issued_at: u64,
    expires_at: u64,
) -> SignedReleaseStatus {
    let status = peppy_plugin_signature::registry::ReleaseStatus {
        serial: approval.serial,
        archive_sha256: approval.archive_sha256.clone(),
        generation,
        published,
        issued_at,
        expires_at,
    };
    SignedReleaseStatus {
        signature: sign(signing, status.digest().unwrap()),
        status,
    }
}

/// A registry install of `com.example.plugin` whose first status runs from `ISSUED` to `expires`,
/// on a store whose clock is `clock`. Returns what renewals need to sign again.
fn registry_store_until(
    root: &std::path::Path,
    anchors: &ProtectedAnchors,
    clock: &ManualClock,
    expires: u64,
) -> (PluginStore, SigningKey, PublisherKey, SignedReleaseApproval) {
    let bytes = archive("com.example.plugin", "1.2.3");
    let (signing, key, approval, _) = fixture(&bytes);
    let status = status_at(&signing, &approval.approval, 3, true, ISSUED, expires);
    let verified = verify_registry_package(&bytes, &approval, &status, &key, ISSUED, 0).unwrap();
    clock.set_secs(ISSUED);
    let mut store = PluginStore::open_protected_with_clock(
        root,
        "binding",
        [5; 32],
        Box::new(anchors.clone()),
        Box::new(clock.clone()),
    )
    .unwrap();
    let preview = store.preview_registry_package(verified, &key).unwrap();
    store.install(&preview.preview_id).unwrap();
    (store, signing, key, approval)
}

fn approved_expiry(store: &PluginStore) -> Option<u64> {
    match store.approval("com.example.plugin").unwrap() {
        peppy_plugin_package::Approval::Approved {
            status_expires_at, ..
        } => status_expires_at,
        other => panic!("expected an approved install, got {other:?}"),
    }
}

#[test]
fn a_current_registry_status_is_approved_with_its_recorded_expiry() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let clock = ManualClock::at(ISSUED);
    let (store, _, _, _) = registry_store_until(root.path(), &anchors, &clock, EXPIRES);
    assert_eq!(approved_expiry(&store), Some(EXPIRES));
}

#[test]
fn a_registry_install_lapses_at_its_status_expiry() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let clock = ManualClock::at(ISSUED);
    let (store, _, _, _) = registry_store_until(root.path(), &anchors, &clock, EXPIRES);
    clock.set_secs(EXPIRES);
    assert!(matches!(
        store.approval("com.example.plugin").unwrap(),
        peppy_plugin_package::Approval::Lapsed { expired_at, .. } if expired_at == EXPIRES
    ));
}

#[test]
fn a_registry_install_is_still_approved_one_second_before_its_expiry() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let clock = ManualClock::at(ISSUED);
    let (store, _, _, _) = registry_store_until(root.path(), &anchors, &clock, EXPIRES);
    clock.set_secs(EXPIRES - 1);
    assert_eq!(approved_expiry(&store), Some(EXPIRES));
}

#[test]
fn a_renewed_status_through_load_registry_raises_the_recorded_expiry() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let clock = ManualClock::at(ISSUED);
    let (mut store, signing, key, approval) =
        registry_store_until(root.path(), &anchors, &clock, EXPIRES);
    let renewed_expiry = EXPIRES + 3_600;
    let renewed = status_at(
        &signing,
        &approval.approval,
        4,
        true,
        ISSUED + 100,
        renewed_expiry,
    );
    clock.set_secs(ISSUED + 100);
    store
        .load_registry("com.example.plugin", &renewed, &key)
        .unwrap();
    assert_eq!(approved_expiry(&store), Some(renewed_expiry));
}

#[test]
fn an_older_valid_status_does_not_lower_the_recorded_expiry() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let clock = ManualClock::at(ISSUED);
    let (mut store, signing, key, approval) =
        registry_store_until(root.path(), &anchors, &clock, EXPIRES);
    let renewed_expiry = EXPIRES + 3_600;
    let renewed = status_at(
        &signing,
        &approval.approval,
        4,
        true,
        ISSUED + 100,
        renewed_expiry,
    );
    clock.set_secs(ISSUED + 100);
    store
        .load_registry("com.example.plugin", &renewed, &key)
        .unwrap();
    // Still valid at this clock, with the same generation, but it ends sooner.
    let older = status_at(&signing, &approval.approval, 4, true, ISSUED + 50, EXPIRES);
    store
        .load_registry("com.example.plugin", &older, &key)
        .unwrap();
    assert_eq!(approved_expiry(&store), Some(renewed_expiry));
}

#[test]
fn a_revoked_lapsed_registry_install_is_not_approved() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let clock = ManualClock::at(ISSUED);
    let (mut store, signing, key, approval) =
        registry_store_until(root.path(), &anchors, &clock, EXPIRES);
    let revoked = status_at(&signing, &approval.approval, 4, false, ISSUED, EXPIRES);
    assert!(
        store
            .load_registry("com.example.plugin", &revoked, &key)
            .is_err()
    );
    clock.set_secs(EXPIRES + 1);
    assert!(matches!(
        store.approval("com.example.plugin").unwrap(),
        peppy_plugin_package::Approval::NotApproved
    ));
}

#[test]
fn a_disabled_lapsed_registry_install_is_not_approved() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let clock = ManualClock::at(ISSUED);
    let (mut store, _, _, _) = registry_store_until(root.path(), &anchors, &clock, EXPIRES);
    store.set_enabled("com.example.plugin", false).unwrap();
    clock.set_secs(EXPIRES + 1);
    assert!(matches!(
        store.approval("com.example.plugin").unwrap(),
        peppy_plugin_package::Approval::NotApproved
    ));
}

#[test]
fn an_interrupted_status_renewal_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let clock = ManualClock::at(ISSUED);
    let (mut store, signing, key, approval) =
        registry_store_until(root.path(), &anchors, &clock, EXPIRES);
    let before = std::fs::read(registry_index(root.path())).unwrap();
    let renewed = status_at(
        &signing,
        &approval.approval,
        4,
        true,
        ISSUED + 100,
        EXPIRES + 3_600,
    );
    clock.set_secs(ISSUED + 100);
    store
        .load_registry("com.example.plugin", &renewed, &key)
        .unwrap();
    // The anchor moved to the renewed record; the index write is lost.
    std::fs::write(registry_index(root.path()), before).unwrap();
    assert!(store.approval("com.example.plugin").is_err());
}

fn record_version_of(root: &std::path::Path) -> u64 {
    let index: serde_json::Value =
        serde_json::from_slice(&std::fs::read(registry_index(root)).unwrap()).unwrap();
    index["plugins"]["com.example.plugin"]["recordVersion"]
        .as_u64()
        .unwrap()
}

#[test]
fn an_expiry_only_renewal_writes_a_successor_and_raises_the_expiry() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let clock = ManualClock::at(ISSUED);
    let (mut store, signing, key, approval) =
        registry_store_until(root.path(), &anchors, &clock, EXPIRES);
    let before = record_version_of(root.path());
    // Same generation (3), published, later expiry: nothing but the expiry changes.
    let renewed = status_at(
        &signing,
        &approval.approval,
        3,
        true,
        ISSUED + 100,
        EXPIRES + 3_600,
    );
    clock.set_secs(ISSUED + 100);
    store
        .load_registry("com.example.plugin", &renewed, &key)
        .unwrap();
    assert_eq!(
        record_version_of(root.path()),
        before + 1,
        "a successor was written"
    );
    assert_eq!(approved_expiry(&store), Some(EXPIRES + 3_600));
}

/// Previews and installs a verified release of `com.example.plugin` at `version` and `serial`, with a
/// status that runs from `ISSUED` to `expires`, all signed with `signing`.
fn install_release_again(
    store: &mut PluginStore,
    signing: &SigningKey,
    key: &PublisherKey,
    version: &str,
    serial: u64,
    expires: u64,
) {
    let bytes = archive("com.example.plugin", version);
    let release = peppy_plugin_signature::registry::ReleaseApproval {
        plugin_id: "com.example.plugin".into(),
        version: version.into(),
        archive_sha256: hex::encode(Sha256::digest(&bytes)),
        archive_size: bytes.len() as u64,
        source_repo_id: 42,
        source_commit: "a".repeat(40),
        serial,
    };
    let approval = SignedReleaseApproval {
        signature: sign(signing, release.digest().unwrap()),
        approval: release,
    };
    let status = status_at(signing, &approval.approval, 3, true, ISSUED, expires);
    let verified = verify_registry_package(&bytes, &approval, &status, key, ISSUED, 0).unwrap();
    let preview = store.preview_registry_package(verified, key).unwrap();
    store.install(&preview.preview_id).unwrap();
}

#[test]
fn a_reinstall_of_the_same_release_keeps_the_longer_recorded_expiry() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let clock = ManualClock::at(ISSUED);
    let (mut store, signing, key, _) = registry_store_until(root.path(), &anchors, &clock, EXPIRES);
    // The same release again, under an older but still valid proof.
    install_release_again(&mut store, &signing, &key, "1.2.3", 7, ISSUED + 1_800);
    assert_eq!(
        approved_expiry(&store),
        Some(EXPIRES),
        "an identical release never lowers its recorded expiry"
    );
}

#[test]
fn a_different_release_starts_from_its_own_verified_expiry() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let clock = ManualClock::at(ISSUED);
    let (mut store, signing, key, _) = registry_store_until(root.path(), &anchors, &clock, EXPIRES);
    install_release_again(&mut store, &signing, &key, "1.2.4", 8, ISSUED + 1_800);
    assert_eq!(approved_expiry(&store), Some(ISSUED + 1_800));
}

#[test]
fn an_install_after_a_remove_starts_from_its_own_expiry() {
    let root = tempfile::tempdir().unwrap();
    let anchors = ProtectedAnchors::default();
    let clock = ManualClock::at(ISSUED);
    let (mut store, signing, key, _) = registry_store_until(root.path(), &anchors, &clock, EXPIRES);
    store.remove("com.example.plugin").unwrap();
    install_release_again(&mut store, &signing, &key, "1.2.3", 7, ISSUED + 1_800);
    assert_eq!(approved_expiry(&store), Some(ISSUED + 1_800));
}
