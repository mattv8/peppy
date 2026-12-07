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
