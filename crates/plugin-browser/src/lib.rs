use peppy_plugin_api::PluginManifest;
use peppy_plugin_package::{VerifiedSignedPackage, verify_signed_package};
use peppy_plugin_runtime::{BrowserPlugin, BrowserStep, RuntimeFailure};

const MAX_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    manifest: PluginManifest,
    signer: String,
    digest: String,
}

#[derive(Debug)]
enum EngineError {
    ArchiveTooLarge,
    InvalidPackage,
    ActiveInstance,
    CandidateMismatch,
    RetiredInstance,
    InvalidSource,
    Runtime(RuntimeFailure),
}

/// A single-worker engine. Publisher trust and permission grants are broker decisions.
#[derive(Default)]
struct BrowserEngine {
    candidate: Option<VerifiedSignedPackage>,
    active: Option<(u64, u64, BrowserPlugin)>,
    max_instance: u64,
    pending: Option<peppy_plugin_runtime::BrowserStorageGet>,
}

impl BrowserEngine {
    /// Verify without executing; failed staging always discards the previous candidate.
    fn stage(
        &mut self,
        archive: &[u8],
        key: &str,
        signature: &str,
    ) -> Result<Candidate, EngineError> {
        self.candidate = None;
        if self.active.is_some() {
            return Err(EngineError::ActiveInstance);
        }
        if archive.len() > MAX_ARCHIVE_BYTES {
            return Err(EngineError::ArchiveTooLarge);
        }
        let verified = verify_signed_package(archive, key, signature)
            .map_err(|_| EngineError::InvalidPackage)?;
        let result = Candidate {
            manifest: verified.package().manifest.clone(),
            signer: verified.signer().to_owned(),
            digest: verified.archive_digest().to_owned(),
        };
        self.candidate = Some(verified);
        Ok(result)
    }

    /// Consume the exact approved candidate and initialize its validated main file.
    fn activate(
        &mut self,
        signer: &str,
        digest: &str,
        instance: u64,
        generation: u64,
    ) -> Result<BrowserStep, EngineError> {
        if self.active.is_some() {
            return Err(EngineError::ActiveInstance);
        }
        let candidate = self
            .candidate
            .as_ref()
            .ok_or(EngineError::CandidateMismatch)?;
        if candidate.signer() != signer || candidate.archive_digest() != digest {
            return Err(EngineError::CandidateMismatch);
        }
        if instance == 0 || instance <= self.max_instance {
            return Err(EngineError::RetiredInstance);
        }
        let candidate = self.candidate.take().expect("candidate was checked");
        self.max_instance = instance;
        let package = candidate.package();
        let source = package
            .files
            .iter()
            .find(|file| file.path == package.manifest.main)
            .and_then(|file| std::str::from_utf8(&file.bytes).ok())
            .ok_or(EngineError::InvalidSource)?;
        let mut plugin = BrowserPlugin::new(instance, generation, package.manifest.clone())
            .map_err(EngineError::Runtime)?;
        let step = plugin.begin_init(source).map_err(EngineError::Runtime)?;
        drop(candidate);
        self.active = Some((instance, generation, plugin));
        Ok(step)
    }

    /// Access the active guest only with its exact worker identity.
    fn active_mut(&mut self, instance: u64, generation: u64) -> Option<&mut BrowserPlugin> {
        self.active.as_mut().and_then(|(id, epoch, plugin)| {
            (*id == instance && *epoch == generation).then_some(plugin)
        })
    }

    /// Clear staged and active authority, including pending guest calls.
    fn retire(&mut self) {
        self.candidate = None;
        self.pending = None;
        if let Some((_, _, mut plugin)) = self.active.take() {
            plugin.retire();
        }
    }
}

mod dispatch;
mod ffi;
#[cfg(test)]
mod tests;
pub use ffi::{
    peppy_plugin_browser_archive_ptr, peppy_plugin_browser_clear_buffers,
    peppy_plugin_browser_dispatch, peppy_plugin_browser_prepare, peppy_plugin_browser_response_len,
};
