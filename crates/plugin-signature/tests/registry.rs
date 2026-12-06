use base64::{Engine, engine::general_purpose::STANDARD};
use p256::ecdsa::{Signature, SigningKey, signature::hazmat::PrehashSigner};
use p256::pkcs8::{EncodePublicKey, LineEnding};
use peppy_plugin_signature::{
    PublisherKey,
    registry::{ReleaseApproval, ReleaseStatus, SignedReleaseApproval, SignedReleaseStatus},
};
use sha2::{Digest, Sha256};

fn approval() -> ReleaseApproval {
    ReleaseApproval {
        plugin_id: "com.example.plugin".into(),
        version: "1.2.3".into(),
        archive_sha256: hex::encode(Sha256::digest(b"archive")),
        archive_size: 7,
        source_repo_id: 42,
        source_commit: "a".repeat(40),
        serial: 7,
    }
}

fn key() -> (SigningKey, PublisherKey) {
    let signing = SigningKey::from_bytes((&[1u8; 32]).into()).unwrap();
    let pem = signing
        .verifying_key()
        .to_public_key_pem(LineEnding::LF)
        .unwrap();
    (signing, PublisherKey::from_pem(&pem).unwrap())
}

fn sign(key: &SigningKey, digest: [u8; 32]) -> String {
    let signature: Signature = key.sign_prehash(&digest).unwrap();
    STANDARD.encode(signature.to_der().as_bytes())
}

#[test]
fn approval_domain_identity_archive_and_tamper() {
    let descriptor = approval();
    assert_eq!(
        serde_json::to_string(&descriptor).unwrap(),
        r#"{"plugin_id":"com.example.plugin","version":"1.2.3","archive_sha256":"0eb3e36bfb24dcd9bb1d1bece1531216b59539a8fde17ee80224af0653c92aa3","archive_size":7,"source_repo_id":42,"source_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","serial":7}"#
    );
    assert_eq!(
        hex::encode(descriptor.digest().unwrap()),
        "254eb65a27a8afc38e587ea5da3ccfbe096b80d637e09e68fdbcd77e825a2a7b"
    );
    let mut bytes = b"peppy.plugin-release-approval.v1\0".to_vec();
    bytes.extend(serde_json::to_vec(&descriptor).unwrap());
    assert_eq!(
        descriptor.digest().unwrap(),
        <[u8; 32]>::from(Sha256::digest(bytes))
    );
    assert!(descriptor.verify_archive(b"archive").is_ok());
    assert!(descriptor.verify_archive(b"archivE").is_err());
    let (signing, public) = key();
    let mut signed = SignedReleaseApproval {
        signature: sign(&signing, descriptor.digest().unwrap()),
        approval: descriptor,
    };
    assert!(signed.verify(&public).is_ok());
    let raw_zip_signature = sign(&signing, Sha256::digest(b"archive").into());
    assert!(
        SignedReleaseApproval {
            approval: signed.approval.clone(),
            signature: raw_zip_signature
        }
        .verify(&public)
        .is_err()
    );
    signed.approval.serial += 1;
    assert!(signed.verify(&public).is_err());
    for id in ["pro.peppy.foo", "COM.example", "a..b"] {
        let mut bad = approval();
        bad.plugin_id = id.into();
        assert!(bad.digest().is_err());
    }
    // Mirrors plugin-identity's ASCII reverse-DNS boundary cases.
    for id in ["a.b", "com.example-1.plugin", "1.2"] {
        let mut candidate = approval();
        candidate.plugin_id = id.into();
        assert!(candidate.digest().is_ok(), "{id}");
    }
    for id in ["a", "-a.b", "a.b-", "é.b", "a.\nb"] {
        let mut candidate = approval();
        candidate.plugin_id = id.into();
        assert!(candidate.digest().is_err(), "{id}");
    }
    for (length, valid) in [(98, true), (99, false)] {
        let mut candidate = approval();
        candidate.plugin_id = format!("a.{}", "b".repeat(length));
        assert_eq!(candidate.digest().is_ok(), valid);
    }
    for version in ["1.2.3-rc", "01.2.3", "1.2"] {
        let mut bad = approval();
        bad.version = version.into();
        assert!(bad.digest().is_err());
    }
}

#[test]
fn status_domain_freshness_and_identity() {
    let approval = approval();
    let status = ReleaseStatus {
        serial: approval.serial,
        archive_sha256: approval.archive_sha256.clone(),
        generation: 3,
        published: true,
        issued_at: 100,
        expires_at: 200,
    };
    assert_eq!(
        serde_json::to_string(&status).unwrap(),
        r#"{"serial":7,"archive_sha256":"0eb3e36bfb24dcd9bb1d1bece1531216b59539a8fde17ee80224af0653c92aa3","generation":3,"published":true,"issued_at":100,"expires_at":200}"#
    );
    assert_eq!(
        hex::encode(status.digest().unwrap()),
        "98f5c4c98e69bc009bb73ea234adf78f671faa21f6ccbe0842a432259f9e31e5"
    );
    let mut bytes = b"peppy.plugin-release-status.v1\0".to_vec();
    bytes.extend(serde_json::to_vec(&status).unwrap());
    assert_eq!(
        status.digest().unwrap(),
        <[u8; 32]>::from(Sha256::digest(bytes))
    );
    let (signing, public) = key();
    let cross_domain = sign(&signing, approval.digest().unwrap());
    assert!(
        SignedReleaseStatus {
            status: status.clone(),
            signature: cross_domain
        }
        .verify(&public, &approval, 3, 150)
        .is_err()
    );
    let mut signed = SignedReleaseStatus {
        signature: sign(&signing, status.digest().unwrap()),
        status,
    };
    assert!(signed.verify(&public, &approval, 3, 100).is_ok());
    assert!(signed.verify(&public, &approval, 4, 150).is_err());
    assert!(signed.verify(&public, &approval, 3, 99).is_err());
    assert!(signed.verify(&public, &approval, 3, 201).is_err());
    let mut other = approval.clone();
    other.serial += 1;
    assert!(signed.verify(&public, &other, 3, 150).is_err());
    signed.status.published = false;
    assert!(signed.verify(&public, &approval, 3, 150).is_err());
    signed.signature = sign(&signing, signed.status.digest().unwrap());
    assert!(signed.verify(&public, &approval, 3, 150).is_ok());
    signed.status.expires_at = 100 + 86401;
    assert!(signed.status.digest().is_err());
}
