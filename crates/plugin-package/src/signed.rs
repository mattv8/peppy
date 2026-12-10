use crate::error::{Result, invalid};
use crate::package::{ValidatedPackage, validate_files};
use crate::read::read_zip;
use peppy_plugin_signature::{PEPPY_PUBLISHER_KEY_PEM, PublisherKey};
use sha2::{Digest, Sha256};

/// The first-party WhatsApp plugin, which only the official publisher may sign.
pub(crate) const OFFICIAL_WHATSAPP_PLUGIN_ID: &str = "pro.peppy.whatsapp";

/// A validated package bound to its verified archive and canonical publisher key.
///
/// Signature verification alone does not establish publisher trust. The host or browser broker
/// must independently pin or obtain consent for the key before admitting the package.
pub struct VerifiedSignedPackage {
    package: ValidatedPackage,
    signer: String,
    archive_digest: String,
}

impl VerifiedSignedPackage {
    /// The validated files and manifest, borrowed so the verified value cannot be changed.
    pub fn package(&self) -> &ValidatedPackage {
        &self.package
    }

    /// SHA-256 fingerprint of the publisher's canonical SPKI.
    pub fn signer(&self) -> &str {
        &self.signer
    }

    /// SHA-256 digest of the exact archive bytes.
    pub fn archive_digest(&self) -> &str {
        &self.archive_digest
    }

    pub(crate) fn into_parts(self) -> (ValidatedPackage, String, String) {
        (self.package, self.signer, self.archive_digest)
    }
}

/// Verify the exact ZIP bytes, then validate those same bytes as a plugin package.
///
/// Except for the reserved official ID, successful verification does not establish trust:
/// the caller must separately enforce publisher pinning or explicit consent.
pub fn verify_signed_package(
    bytes: &[u8],
    key: &str,
    signature: &str,
) -> Result<VerifiedSignedPackage> {
    let publisher = PublisherKey::from_pem(key).map_err(|_| invalid("invalid publisher key"))?;
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    publisher
        .verify_digest(&digest, signature)
        .map_err(|_| invalid("invalid package signature"))?;
    let package = validate_files(read_zip(bytes)?)?;
    let signer = publisher.fingerprint();
    if package.manifest.id == OFFICIAL_WHATSAPP_PLUGIN_ID {
        let official = PublisherKey::from_pem(PEPPY_PUBLISHER_KEY_PEM)
            .map_err(|_| invalid("invalid official publisher key"))?;
        if signer != official.fingerprint() {
            return Err(invalid("official plugin requires the official publisher"));
        }
    }
    Ok(VerifiedSignedPackage {
        package,
        signer,
        archive_digest: hex::encode(digest),
    })
}
