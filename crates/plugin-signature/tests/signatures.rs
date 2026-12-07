use base64::{Engine, engine::general_purpose::STANDARD};
use peppy_plugin_signature::{PEPPY_PUBLISHER_KEY_PEM, PublisherKey, SignatureError};
use sha2::{Digest, Sha256};

// Generated and verified independently with OpenSSL dgst -sha256 -sign/-verify.
const KEY: &str = "-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE2yWWMrSwd/iBd1jH+8QkEbZLwbEq\nKpj5fI2Xfp/XHm3X/cbqfvfiTo1aZSUXbPfK4b9C1LVgW8Pn8XWvbnpVqg==\n-----END PUBLIC KEY-----\n";
const COMPRESSED_KEY: &str = "-----BEGIN PUBLIC KEY-----\nMDkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDIgAC2yWWMrSwd/iBd1jH+8QkEbZLwbEq\nKpj5fI2Xfp/XHm0=\n-----END PUBLIC KEY-----\n";
const SIGNATURE: &str = "MEUCICKkC0mpKLTyh84gZnUKNf0jBa9yPwnWhq0pATv3YzE2AiEA1WEbAsJJykP7QwcT5IqxeaC9gCHSlkYZv0MyBbBI4S0=";
const ZIP: &[u8] = include_bytes!("vector.zip");

#[test]
fn compressed_spki_canonicalizes_to_uncompressed_spki() {
    let key = PublisherKey::from_pem(COMPRESSED_KEY).unwrap();
    assert_eq!(key.canonical_pem().unwrap(), KEY);
    assert_eq!(
        key.fingerprint(),
        "f5a6e6976f008dc53d96d3ccd163dff8edad82f557948d4a4e492de1d0b9bf59"
    );
    assert!(
        key.verify_digest(&Sha256::digest(ZIP).into(), SIGNATURE)
            .is_ok()
    );
}

#[test]
fn verifies_openssl_signature_over_exact_zip_digest() {
    let key = PublisherKey::from_pem(KEY).unwrap();
    let canonical = key.canonical_pem().unwrap();
    assert_eq!(
        PublisherKey::from_pem(&canonical).unwrap().fingerprint(),
        key.fingerprint()
    );
    let digest: [u8; 32] = Sha256::digest(ZIP).into();
    assert_eq!(
        hex::encode(digest),
        "bb89a7a88af7421a36103453b2231c9b2321030ef907ad416108cff9d0a06ab2"
    );
    assert!(key.verify_digest(&digest, SIGNATURE).is_ok());
    assert!(
        key.verify_digest(&Sha256::digest(digest).into(), SIGNATURE)
            .is_err()
    );
    assert!(
        key.verify_digest(&Sha256::digest(b"tampered").into(), SIGNATURE)
            .is_err()
    );
    assert!(
        PublisherKey::from_pem(PEPPY_PUBLISHER_KEY_PEM)
            .unwrap()
            .verify_digest(&digest, SIGNATURE)
            .is_err()
    );
}

#[test]
fn official_fingerprint_and_invalid_inputs() {
    let key = PublisherKey::from_pem(PEPPY_PUBLISHER_KEY_PEM).unwrap();
    assert_eq!(
        key.fingerprint(),
        "0e1e548a3831ec367cdab8081509cbfdd31afc936d5965401a4a297bb99f38b4"
    );
    assert!(PublisherKey::from_pem("not a key").is_err());
    assert!(PublisherKey::from_pem(&"a".repeat(4097)).is_err());
    for signature in ["", "not base64!", "AAAA", &"A".repeat(4097)] {
        assert!(matches!(
            key.verify_digest(&[0; 32], signature),
            Err(SignatureError::InvalidSignature)
        ));
    }
}

#[test]
fn rejects_valid_der_signature_with_trailing_data() {
    let key = PublisherKey::from_pem(KEY).unwrap();
    let digest: [u8; 32] = Sha256::digest(ZIP).into();
    let mut der = STANDARD.decode(SIGNATURE).unwrap();
    der.push(0);
    assert!(matches!(
        key.verify_digest(&digest, &STANDARD.encode(der)),
        Err(SignatureError::InvalidSignature)
    ));
}
