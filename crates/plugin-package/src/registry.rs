use crate::error::{Result, invalid};
use crate::package::{ValidatedPackage, validate_files};
use crate::read::read_zip;
use peppy_plugin_signature::{
    PublisherKey,
    registry::{ReleaseApproval, ReleaseStatus, SignedReleaseApproval, SignedReleaseStatus},
};
use serde::{Deserialize, Serialize};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistryGrant {
    pub approval: ReleaseApproval,
    pub signer: String,
    pub generation: u64,
    pub revoked: bool,
    /// Expiry (Unix seconds) of the latest verified status. Raised by `load_registry`, never lowered.
    /// Absent in records written before it existed, which are then unknown for lookups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_expires_at: Option<u64>,
}

/// A package authenticated against an explicitly pinned registry key at a particular time.
///
/// Freshness is not permanent: consumers must revalidate the retained proofs against their
/// current clock and persisted minimum generation before later admission or execution.
pub struct VerifiedRegistryPackage {
    package: ValidatedPackage,
    approval: SignedReleaseApproval,
    status: SignedReleaseStatus,
}

impl VerifiedRegistryPackage {
    pub fn package(&self) -> &ValidatedPackage {
        &self.package
    }

    pub fn approval(&self) -> &ReleaseApproval {
        &self.approval.approval
    }

    pub fn status(&self) -> &ReleaseStatus {
        &self.status.status
    }

    pub(crate) fn into_parts(
        self,
        key: &PublisherKey,
        now: u64,
    ) -> Result<(ValidatedPackage, RegistryGrant, Range<u64>)> {
        self.approval
            .verify(key)
            .map_err(|_| invalid("invalid registry approval"))?;
        self.status
            .verify(key, &self.approval.approval, 1, now)
            .map_err(|_| invalid("invalid registry status"))?;
        let status = self.status.status;
        if !status.published || now >= status.expires_at {
            return Err(invalid("registry release is not currently published"));
        }
        let grant = RegistryGrant {
            approval: self.approval.approval,
            signer: key.fingerprint(),
            generation: status.generation,
            revoked: false,
            status_expires_at: Some(status.expires_at),
        };
        Ok((self.package, grant, status.issued_at..status.expires_at))
    }
}

/// Authenticate both registry proofs and the exact ZIP before validating its package contents.
/// The key must be pinned by the caller; neither publisher signatures nor source links establish
/// registry trust. `now` is Unix seconds and `min_generation` is the caller's replay fence.
/// `expected` must come from an independent trusted release selection.
pub fn verify_registry_package(
    bytes: &[u8],
    expected: &ReleaseApproval,
    approval: &SignedReleaseApproval,
    status: &SignedReleaseStatus,
    registry_key: &PublisherKey,
    now: u64,
    min_generation: u64,
) -> Result<VerifiedRegistryPackage> {
    approval
        .verify(registry_key)
        .map_err(|_| invalid("invalid registry approval"))?;
    if &approval.approval != expected {
        return Err(invalid("registry approval does not match expected release"));
    }
    status
        .verify(registry_key, &approval.approval, min_generation, now)
        .map_err(|_| invalid("invalid registry status"))?;
    if !status.status.published || now >= status.status.expires_at {
        return Err(invalid("registry release is not published"));
    }
    approval
        .approval
        .verify_archive(bytes)
        .map_err(|_| invalid("registry archive mismatch"))?;
    let package = validate_files(read_zip(bytes)?)?;
    if package.manifest.id != approval.approval.plugin_id
        || package.manifest.version != approval.approval.version
    {
        return Err(invalid("registry manifest identity mismatch"));
    }
    Ok(VerifiedRegistryPackage {
        package,
        approval: approval.clone(),
        status: status.clone(),
    })
}
