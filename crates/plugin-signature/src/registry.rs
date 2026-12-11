//! Domain-separated registry approval and freshness proofs.

use crate::{PublisherKey, SignatureError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

const MAX_ARCHIVE_SIZE: u64 = 128 * 1024 * 1024;
const MAX_STATUS_LIFETIME: u64 = 24 * 60 * 60;

#[derive(Debug, Error)]
pub enum RegistryProofError {
    #[error("invalid registry proof")]
    Invalid,
    #[error("invalid registry signature: {0}")]
    Signature(#[from] SignatureError),
    #[error("cannot serialize registry proof: {0}")]
    Serialization(#[from] serde_json::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseApproval {
    pub plugin_id: String,
    pub version: String,
    pub archive_sha256: String,
    pub archive_size: u64,
    pub source_repo_id: u64,
    pub source_commit: String,
    pub serial: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedReleaseApproval {
    pub approval: ReleaseApproval,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseStatus {
    pub serial: u64,
    pub archive_sha256: String,
    pub generation: u64,
    pub published: bool,
    pub issued_at: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedReleaseStatus {
    pub status: ReleaseStatus,
    pub signature: String,
}

/// Whether `value` is exactly `len` lowercase hexadecimal characters.
pub fn is_lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_id(id: &str) -> bool {
    (3..=100).contains(&id.len())
        && !id.starts_with("pro.peppy.")
        && id.split('.').count() >= 2
        && id.split('.').all(|label| {
            let bytes = label.as_bytes();
            !bytes.is_empty()
                && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
                && (bytes[bytes.len() - 1].is_ascii_lowercase()
                    || bytes[bytes.len() - 1].is_ascii_digit())
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        })
}

fn valid_version(version: &str) -> bool {
    let parts: Vec<_> = version.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && (part.len() == 1 || !part.starts_with('0'))
                && part.bytes().all(|b| b.is_ascii_digit())
                && part.parse::<u64>().is_ok()
        })
}

fn digest<T: Serialize>(domain: &[u8], value: &T) -> Result<[u8; 32], RegistryProofError> {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(serde_json::to_vec(value)?);
    Ok(hash.finalize().into())
}

impl ReleaseApproval {
    pub fn digest(&self) -> Result<[u8; 32], RegistryProofError> {
        if !valid_id(&self.plugin_id)
            || !valid_version(&self.version)
            || !is_lower_hex(&self.archive_sha256, 64)
            || self.archive_size == 0
            || self.archive_size > MAX_ARCHIVE_SIZE
            || self.source_repo_id == 0
            || self.serial == 0
            || !(is_lower_hex(&self.source_commit, 40) || is_lower_hex(&self.source_commit, 64))
        {
            return Err(RegistryProofError::Invalid);
        }
        digest(b"peppy.plugin-release-approval.v1\0", self)
    }

    pub fn verify_archive(&self, archive: &[u8]) -> Result<(), RegistryProofError> {
        self.digest()?;
        if archive.len() as u64 != self.archive_size
            || hex::encode(Sha256::digest(archive)) != self.archive_sha256
        {
            return Err(RegistryProofError::Invalid);
        }
        Ok(())
    }
}

impl SignedReleaseApproval {
    pub fn verify(&self, key: &PublisherKey) -> Result<(), RegistryProofError> {
        key.verify_digest(&self.approval.digest()?, &self.signature)?;
        Ok(())
    }
}

impl ReleaseStatus {
    pub fn digest(&self) -> Result<[u8; 32], RegistryProofError> {
        if self.serial == 0
            || !is_lower_hex(&self.archive_sha256, 64)
            || self.generation == 0
            || self.issued_at == 0
            || self.expires_at <= self.issued_at
            || self.expires_at - self.issued_at > MAX_STATUS_LIFETIME
        {
            return Err(RegistryProofError::Invalid);
        }
        digest(b"peppy.plugin-release-status.v1\0", self)
    }
}

impl SignedReleaseStatus {
    /// Authenticates either published or withdrawn status; callers must check `published`.
    pub fn verify(
        &self,
        key: &PublisherKey,
        approval: &ReleaseApproval,
        min_generation: u64,
        now: u64,
    ) -> Result<(), RegistryProofError> {
        approval.digest()?;
        let digest = self.status.digest()?;
        if self.status.serial != approval.serial
            || self.status.archive_sha256 != approval.archive_sha256
            || self.status.generation < min_generation
            || now < self.status.issued_at
            || now > self.status.expires_at
        {
            return Err(RegistryProofError::Invalid);
        }
        key.verify_digest(&digest, &self.signature)?;
        Ok(())
    }
}
