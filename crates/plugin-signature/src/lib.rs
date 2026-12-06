//! Verification primitives for detached P-256 package signatures.
//!
//! Callers must hash the exact package bytes and authenticate the publisher key
//! independently; a successful signature does not establish trust by itself.

use base64::{Engine, engine::general_purpose::STANDARD};
use p256::{
    PublicKey,
    ecdsa::{Signature, VerifyingKey, signature::hazmat::PrehashVerifier},
    pkcs8::{DecodePublicKey, EncodePublicKey},
};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// The official publisher's public key, in SPKI PEM format.
pub const PEPPY_PUBLISHER_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----\n\
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEoQ5lUAVYoWY1c8XU2DPDyLbZ4XrO\n\
rHH5LINEzckqgg8YloPQ/U+uwQcZUnjCo+F+gg1tQq6kCARQHi+3PHJlpw==\n\
-----END PUBLIC KEY-----\n";

const MAX_PEM_BYTES: usize = 4096;
pub mod registry;
// P-256 DER signatures are at most 72 bytes, or 96 Base64 characters.
const MAX_SIGNATURE_BYTES: usize = 128;

#[derive(Debug, Error)]
pub enum SignatureError {
    #[error("invalid P-256 public key")]
    InvalidPublicKey,
    #[error("invalid detached signature")]
    InvalidSignature,
    #[error("signature verification failed")]
    VerificationFailed,
}

/// A parsed P-256 public key and its canonical SPKI fingerprint.
pub struct PublisherKey {
    verifying_key: VerifyingKey,
    fingerprint: String,
}

impl PublisherKey {
    pub fn from_pem(pem: &str) -> Result<Self, SignatureError> {
        if pem.len() > MAX_PEM_BYTES {
            return Err(SignatureError::InvalidPublicKey);
        }
        let public_key =
            PublicKey::from_public_key_pem(pem).map_err(|_| SignatureError::InvalidPublicKey)?;
        let der = public_key
            .to_public_key_der()
            .map_err(|_| SignatureError::InvalidPublicKey)?;
        Ok(Self {
            verifying_key: VerifyingKey::from(public_key),
            fingerprint: hex::encode(Sha256::digest(der.as_bytes())),
        })
    }

    pub fn fingerprint(&self) -> String {
        self.fingerprint.clone()
    }

    /// Returns the canonical SPKI PEM corresponding to this key.
    pub fn canonical_pem(&self) -> Result<String, SignatureError> {
        self.verifying_key
            .to_public_key_pem(p256::pkcs8::LineEnding::LF)
            .map_err(|_| SignatureError::InvalidPublicKey)
    }

    /// Verify a signature over the SHA-256 digest of the exact package bytes.
    pub fn verify_digest(&self, digest: &[u8; 32], signature: &str) -> Result<(), SignatureError> {
        if signature.len() > MAX_SIGNATURE_BYTES {
            return Err(SignatureError::InvalidSignature);
        }
        let der = STANDARD
            .decode(signature.trim())
            .map_err(|_| SignatureError::InvalidSignature)?;
        let signature = Signature::from_der(&der).map_err(|_| SignatureError::InvalidSignature)?;
        self.verifying_key
            .verify_prehash(digest, &signature)
            .map_err(|_| SignatureError::VerificationFailed)
    }
}
