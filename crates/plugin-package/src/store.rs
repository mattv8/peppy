//! The per-binding plugin store: previews, atomic install, the authenticated registry, updates,
//! recovery and removal.
//!
//! Layout under `root`, for each binding:
//! - `.registry/index.json`: one MAC-sealed record per installed plugin id;
//! - `.lock`: the binding's OS file lock, held exclusively by every write;
//! - `.staging/`: work folders, renamed into place when complete and cleared on open;
//! - `<plugin-id>/versions/<tree-hash>/`: immutable package files;
//! - `<plugin-id>/current.json`: a MAC-sealed pointer to the installed version, switched atomically;
//! - `<plugin-id>/storage.bin`: plugin storage, kept across updates.
//!
//! An install stages the files, moves the version folder into place, writes the record, then
//! switches the pointer. Opening the store, and every write, first completes or discards whatever
//! a crash interrupted, so a reader sees either the complete old or the complete new state.

use crate::clock::{Clock, SystemClock, iso_utc};
use crate::commit::{
    BindingLock, Step, checkpoint, lock_exclusive, lock_shared, sync_dir, write_json_atomic,
    write_synced,
};
use crate::error::{PackageError, Result, invalid};
use crate::grant::{
    Authenticator, Grant, INDEX_FILE, Index, POINTER_FILE, Pointer, Record, is_tree_hash,
    parse_index, permission_delta,
};
use crate::limits::{MAX_PENDING_PREVIEWS, PREVIEW_TTL_MILLIS};
use crate::link::{PluginLink, parse_github_link};
use crate::package::{PackageFile, ValidatedPackage, icon_data_url, validate_files};
use crate::read::{
    open_dir_chain, read_bounded_entry, read_folder, read_open_folder, read_zip, read_zip_reader,
};
use crate::registry::{RegistryGrant, VerifiedRegistryPackage};
use crate::signed::verify_signed_package;
use peppy_plugin_api::{
    InstallCurrent, InstallKind, InstallPreview, InstallWarning, Permission, PluginManifest,
};
use peppy_plugin_signature::{
    PublisherKey,
    registry::{ReleaseApproval, SignedReleaseStatus},
};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// Independently protected current record anchors. Empty bytes are a durable removal tombstone.
/// The protection must not be rolled back together with the plugin directory.
pub trait GrantFreshness: Send + Sync {
    fn get(&self, plugin_id: &str) -> std::io::Result<Option<Vec<u8>>>;
    fn set(&self, plugin_id: &str, value: &[u8]) -> std::io::Result<()>;
}

const STAGING_DIR: &str = ".staging";
const REGISTRY_DIR: &str = ".registry";
const VERSIONS_DIR: &str = "versions";

#[cfg(test)]
thread_local! {
    /// Registry index reads made on this thread, so tests can count what a batch read costs.
    pub(crate) static INDEX_READS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
const JOURNAL_FILE: &str = "successor.json";
// An index can contain many grants; individual pointer and journal records are much smaller.
const MAX_INDEX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_POINTER_BYTES: u64 = 16 * 1024;
const MAX_JOURNAL_BYTES: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Successor {
    id: String,
    previous: Option<Vec<u8>>,
    record: Option<Record>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    change: Option<SuccessorChange>,
}

#[derive(Serialize, Deserialize)]
enum SuccessorChange {
    RegistryStatus,
    RegistryRemoval(RegistryGrant),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SealedSuccessor {
    successor: Successor,
    mac: String,
}

/// What the registry authoritatively says about one plugin. Only `Approved` authorizes anything.
/// `NotInstalled` and `NotApproved` need positive evidence. Every other failure is an `Err`, which
/// means the answer is unknown.
#[derive(Debug, Clone)]
pub enum Approval {
    NotInstalled,
    NotApproved,
    /// The verified manifest, and the provenance of the same record it was verified from, so one
    /// snapshot gives both the grants and how the plugin was authorized.
    Approved {
        manifest: Box<PluginManifest>,
        provenance: InstalledProvenance,
        /// The recorded status expiry (Unix seconds) of a registry install; `None` for every other
        /// provenance.
        status_expires_at: Option<u64>,
    },
    /// An authenticated, current, enabled, non-revoked registry install whose recorded status expiry
    /// is at or before the store's clock. Its rules are not this store's to keep past the host's
    /// grace period; the store only reports the time.
    Lapsed {
        manifest: Box<PluginManifest>,
        expired_at: u64,
    },
}

/// Answers for several plugins and the developer-folder records of the same index read.
#[derive(Debug, Default)]
pub struct RegistryBatch {
    /// One answer per requested id, in order.
    pub answers: Vec<Result<Approval>>,
    /// UNVERIFIED. Every record marked as a developer folder, read without authentication. A host may
    /// use it only to choose ids to drain (cancel leases, take gates); it is never authority to stop a
    /// running instance or to withdraw.
    pub developer_folders: Vec<String>,
    /// The recorded status expiry of each registry install that authenticates (MAC, anchor and pointer
    /// agree), is enabled and not revoked. Used only to schedule a recheck, never as evidence to withdraw.
    pub registry_expiries: Vec<(String, u64)>,
}

/// An installed plugin as the registry records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledEntry {
    pub manifest: PluginManifest,
    pub enabled: bool,
    pub tree_hash: String,
    pub installed_at: String,
    pub updated_at: String,
    /// The manifest icon as a `data:` URL, when it is a PNG, JPEG or WebP.
    pub icon_data_url: Option<String>,
    /// `false` when the record or its pointer fails authentication, or the installed files no
    /// longer match the grant. Such a plugin needs approval again and is never loaded.
    pub approved: bool,
    /// Authenticated source, absent for unapproved entries and file sources.
    pub link: Option<PluginLink>,
    /// How the installation was authorized. Unapproved entries are always `Unsigned`.
    pub provenance: InstalledProvenance,
}

/// How an installed plugin was authorized, read from its authenticated registry record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstalledProvenance {
    /// Installed from a ZIP whose signature was verified.
    Signed,
    /// Peppy registry approval; execution also requires a current publication proof.
    Registry,
    /// An unpacked developer folder, which runs only when developer folders are allowed.
    DeveloperFolder,
    /// A legacy or unsigned installation, which never runs automatically.
    Unsigned,
}

/// Source decision committed with an installation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum InstallSource {
    #[default]
    Keep,
    Link(PluginLink),
}

/// An installed plugin's files, re-verified against its approved tree hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPlugin {
    pub manifest: PluginManifest,
    pub files: Vec<PackageFile>,
    pub tree_hash: String,
}

struct PendingPreview {
    package: ValidatedPackage,
    preview: InstallPreview,
    baseline: PreviewBaseline,
    signature: Option<VerifiedSignature>,
    registry: Option<RegistryGrant>,
    registry_window: Option<Range<u64>>,
    developer_folder: bool,
    downgrade_from: Option<String>,
    expires_at: u64,
    sequence: u64,
}

struct VerifiedSignature {
    signer: String,
    archive_digest: String,
}

enum LoadProvenance {
    Any,
    Signed,
    DeveloperFolder,
}

#[derive(PartialEq, Eq)]
struct PreviewBaseline {
    record: Option<Record>,
    anchor: Option<Vec<u8>>,
    approved: bool,
}

/// Plugin packages of one binding under one root directory.
///
/// Previews live in memory only: each is single use, expires ten minutes after creation, and is
/// refused if the installed version has changed since it was made.
pub struct PluginStore {
    root: PathBuf,
    binding: String,
    auth: Authenticator,
    freshness: Option<Box<dyn GrantFreshness>>,
    clock: Box<dyn Clock>,
    previews: HashMap<String, PendingPreview>,
    next_sequence: u64,
}

impl PluginStore {
    /// Legacy trusted-fixture constructor without rollback protection. Do not use in a host.
    /// `grant_key` authenticates every record; the host derives it from its root secret.
    pub fn open(root: impl AsRef<Path>, binding: &str, grant_key: [u8; 32]) -> Result<Self> {
        Self::open_with_clock(root, binding, grant_key, Box::new(SystemClock))
    }

    /// Like [`PluginStore::open`] with an injected clock, used to test preview expiry.
    pub fn open_with_clock(
        root: impl AsRef<Path>,
        binding: &str,
        grant_key: [u8; 32],
        clock: Box<dyn Clock>,
    ) -> Result<Self> {
        Self::open_inner(root, binding, grant_key, clock, None)
    }

    /// Opens a rollback-protected store backed by state outside the plugin directory.
    pub fn open_protected(
        root: impl AsRef<Path>,
        binding: &str,
        grant_key: [u8; 32],
        freshness: Box<dyn GrantFreshness>,
    ) -> Result<Self> {
        Self::open_inner(
            root,
            binding,
            grant_key,
            Box::new(SystemClock),
            Some(freshness),
        )
    }

    /// Like [`PluginStore::open_protected`] with an injected clock. The host uses the same clock for
    /// the time-based answers it reads through [`PluginStore::now_secs`].
    pub fn open_protected_with_clock(
        root: impl AsRef<Path>,
        binding: &str,
        grant_key: [u8; 32],
        freshness: Box<dyn GrantFreshness>,
        clock: Box<dyn Clock>,
    ) -> Result<Self> {
        Self::open_inner(root, binding, grant_key, clock, Some(freshness))
    }

    /// The store's clock, in Unix seconds. Time-based answers (`Approval::Lapsed`) are judged against
    /// this clock, so a host that judges time with it agrees with the store.
    pub fn now_secs(&self) -> u64 {
        self.clock.now_millis() / 1000
    }

    fn open_inner(
        root: impl AsRef<Path>,
        binding: &str,
        grant_key: [u8; 32],
        clock: Box<dyn Clock>,
        freshness: Option<Box<dyn GrantFreshness>>,
    ) -> Result<Self> {
        check_binding(binding)?;
        let store = Self {
            root: root.as_ref().to_path_buf(),
            binding: binding.to_string(),
            auth: Authenticator::new(grant_key, binding),
            freshness,
            clock,
            previews: HashMap::new(),
            next_sequence: 0,
        };
        if store.binding_dir().is_dir() {
            let _lock = lock_exclusive(&store.binding_dir())?;
            store.recover_locked()?;
        }
        Ok(store)
    }

    /// Reads and checks a package folder and returns a single-use preview.
    pub fn preview_folder(&mut self, folder: &Path) -> Result<InstallPreview> {
        let package = validate_files(read_folder(folder)?)?;
        self.stage_preview(package, None, false, false)
    }

    /// Previews an explicitly authorized unsigned developer folder.
    pub fn preview_developer_folder(&mut self, folder: &Path) -> Result<InstallPreview> {
        let package = validate_files(read_folder(folder)?)?;
        self.stage_preview(package, None, true, false)
    }

    /// Reads and checks a ZIP package file and returns a single-use preview.
    pub fn preview_zip(&mut self, archive: &Path) -> Result<InstallPreview> {
        let package = validate_files(read_zip_reader(File::open(archive)?)?)?;
        self.stage_preview(package, None, false, false)
    }

    /// Checks ZIP bytes and returns a single-use preview.
    pub fn preview_zip_bytes(&mut self, bytes: &[u8]) -> Result<InstallPreview> {
        let package = validate_files(read_zip(bytes)?)?;
        self.stage_preview(package, None, false, false)
    }

    /// Verifies and parses the same immutable archive bytes.
    pub fn preview_signed_zip(
        &mut self,
        bytes: &[u8],
        key: &str,
        signature: &str,
    ) -> Result<InstallPreview> {
        let (package, signer, archive_digest) =
            verify_signed_package(bytes, key, signature)?.into_parts();
        self.stage_preview(
            package,
            Some(VerifiedSignature {
                signer,
                archive_digest,
            }),
            false,
            false,
        )
    }

    /// Verifies a directly selected signed ZIP, allowing a downgrade preview for native consent.
    pub fn preview_signed_local_zip(
        &mut self,
        bytes: &[u8],
        key: &str,
        signature: &str,
    ) -> Result<InstallPreview> {
        let (package, signer, archive_digest) =
            verify_signed_package(bytes, key, signature)?.into_parts();
        self.stage_preview(
            package,
            Some(VerifiedSignature {
                signer,
                archive_digest,
            }),
            false,
            true,
        )
    }

    /// Stage a reviewed ZIP without using publisher trust or a GitHub link.
    pub fn preview_registry_package(
        &mut self,
        verified: VerifiedRegistryPackage,
        key: &PublisherKey,
    ) -> Result<InstallPreview> {
        if self.freshness.is_none() {
            return Err(PackageError::NotApproved);
        }
        let (package, registry, window) =
            verified.into_parts(key, self.clock.now_millis() / 1000)?;
        self.stage_preview_inner(package, None, false, false, Some((registry, window)))
    }

    /// Returns the authenticated previous version for an explicit local downgrade preview.
    pub fn pending_downgrade_from(&self, preview_id: &str) -> Result<Option<String>> {
        self.previews
            .get(preview_id)
            .filter(|pending| pending.expires_at > self.clock.now_millis())
            .map(|pending| pending.downgrade_from.clone())
            .ok_or(PackageError::PreviewExpired)
    }

    /// Returns the verified publisher of an unexpired preview.
    pub fn pending_signer(&self, preview_id: &str) -> Result<Option<String>> {
        let pending = self
            .previews
            .get(preview_id)
            .filter(|pending| pending.expires_at > self.clock.now_millis())
            .ok_or(PackageError::PreviewExpired)?;
        Ok(pending
            .signature
            .as_ref()
            .map(|signature| signature.signer.clone()))
    }

    /// Returns the authenticated prior signer and link captured when this preview was created.
    /// `None` means there was no authenticated prior record. This is a historical snapshot, not
    /// authorization to load the old tree; installation rejects a changed baseline.
    pub fn pending_previous_identity(
        &self,
        preview_id: &str,
    ) -> Result<Option<(Option<String>, Option<PluginLink>)>> {
        let pending = self
            .previews
            .get(preview_id)
            .filter(|pending| pending.expires_at > self.clock.now_millis())
            .ok_or(PackageError::PreviewExpired)?;
        Ok(self
            .authenticated_baseline_record(&pending.package.manifest.id, &pending.baseline)
            .map(|record| (record.signer.clone(), record.link.clone())))
    }

    /// Returns the publisher from a fully authenticated and verified installation.
    pub fn installed_signer(&self, id: &str) -> Result<Option<String>> {
        check_plugin_id(id)?;
        let _lock = lock_shared(&self.binding_dir())?;
        let index = self.read_index()?;
        let (record, _) = self
            .approved_install(id, &index)
            .ok_or(PackageError::NotApproved)?;
        Ok(record.signer)
    }

    /// Returns the original, unexpired preview without consuming it.
    pub fn pending_preview(&self, preview_id: &str) -> Result<InstallPreview> {
        self.previews
            .get(preview_id)
            .filter(|pending| pending.expires_at > self.clock.now_millis())
            .map(|pending| pending.preview.clone())
            .ok_or(PackageError::PreviewExpired)
    }

    /// Installs the package a preview describes. The preview id is consumed whether or not the
    /// install succeeds. A preview whose installed baseline has changed is refused with
    /// `plugin-preview-expired`. An identical tree is a no-op only when its signer and source
    /// are unchanged; a lower version is refused.
    pub fn install(&mut self, preview_id: &str) -> Result<InstalledEntry> {
        self.install_with(preview_id, || {})
    }

    /// Runs the callback only after validation and immediately before a mutation.
    pub fn install_with(
        &mut self,
        preview_id: &str,
        before_write: impl FnOnce(),
    ) -> Result<InstalledEntry> {
        self.install_with_source(preview_id, InstallSource::Keep, before_write)
    }

    /// Installs code and its source in one authenticated successor transaction.
    pub fn install_with_source(
        &mut self,
        preview_id: &str,
        source: InstallSource,
        before_write: impl FnOnce(),
    ) -> Result<InstalledEntry> {
        self.install_internal(preview_id, source, false, before_write)
    }

    /// Commits a signed local downgrade, retaining its source. The caller must first obtain
    /// affirmative consent for this exact preview.
    pub fn install_approved_local_downgrade(
        &mut self,
        preview_id: &str,
        before_write: impl FnOnce(),
    ) -> Result<InstalledEntry> {
        self.install_internal(preview_id, InstallSource::Keep, true, before_write)
    }

    fn install_internal(
        &mut self,
        preview_id: &str,
        source: InstallSource,
        approved_downgrade: bool,
        before_write: impl FnOnce(),
    ) -> Result<InstalledEntry> {
        let source = match source {
            InstallSource::Link(link) => InstallSource::Link(canonical_link(link)?),
            other => other,
        };
        let now = self.clock.now_millis();
        self.purge_expired(now);
        let pending = self
            .previews
            .remove(preview_id)
            .ok_or(PackageError::PreviewExpired)?;
        let PendingPreview {
            package,
            baseline,
            expires_at,
            signature,
            registry,
            registry_window,
            developer_folder,
            downgrade_from,
            ..
        } = pending;
        if approved_downgrade != downgrade_from.is_some() {
            return Err(invalid("preview requires a matching install path"));
        }
        let id = package.manifest.id.clone();
        check_plugin_id(&id)?;
        if developer_folder && matches!(source, InstallSource::Link(_)) {
            return Err(invalid("developer folders cannot have a link source"));
        }
        if registry.is_some() && !matches!(source, InstallSource::Keep) {
            return Err(invalid("registry releases cannot have a link source"));
        }

        let _lock = self.write_guard()?;
        let now = self.clock.now_millis();
        let check_registry_window = || {
            if registry_window
                .as_ref()
                .is_some_and(|window| !window.contains(&(self.clock.now_millis() / 1000)))
            {
                return Err(PackageError::PreviewExpired);
            }
            Ok(())
        };
        check_registry_window()?;
        if expires_at <= now {
            return Err(PackageError::PreviewExpired);
        }
        let mut index = self.read_index()?;
        let (current, installed) = self.preview_baseline(&id, &index)?;
        if current != baseline || self.clock.now_millis() >= expires_at {
            return Err(PackageError::PreviewExpired);
        }
        if let Some(previous) = &downgrade_from {
            let record = self
                .authenticated_baseline_record(&id, &current)
                .ok_or(PackageError::PreviewExpired)?;
            if signature.is_none()
                || developer_folder
                || record.version != *previous
                || refuse_downgrade(&package.manifest.version, &record.version).is_ok()
            {
                return Err(PackageError::PreviewExpired);
            }
        } else if let Some(record) = self.authenticated_baseline_record(&id, &current) {
            refuse_downgrade(&package.manifest.version, &record.version)?;
        }
        // A damaged tree cannot supply an approved grant, but its authenticated record still
        // preserves settings and install identity for a signed or developer-folder repair.
        let prior =
            if installed.is_some() || signature.is_some() || developer_folder || registry.is_some()
            {
                self.authenticated_baseline_record(&id, &current)
            } else {
                None
            };
        // A reinstall of the same release keeps the longest expiry its authenticated grant recorded. A
        // different release, or an install after a remove, starts from its own verified expiry.
        let registry = registry.map(|grant| {
            carry_same_release_expiry(grant, prior.and_then(|record| record.registry.as_ref()))
        });
        let previous_link = prior.and_then(|record| record.link.clone());
        let link = match source {
            InstallSource::Keep if developer_folder => None,
            InstallSource::Keep => previous_link.clone(),
            InstallSource::Link(link) => Some(link),
        };
        if let Some((record, manifest)) = &installed
            && record.tree_hash == package.tree_hash
        {
            if record.link != link
                || record.signer.as_deref() != signature.as_ref().map(|s| s.signer.as_str())
                || (record.developer_folder == Some(true)) != developer_folder
                || record.registry != registry
            {
                let mut updated = record.clone();
                updated.link = link;
                updated.signer = signature.as_ref().map(|s| s.signer.clone());
                updated.archive_digest = signature.as_ref().map(|s| s.archive_digest.clone());
                updated.developer_folder = developer_folder.then_some(true);
                updated.registry = registry;
                updated.record_version = updated
                    .record_version
                    .checked_add(1)
                    .ok_or_else(|| invalid("record version exhausted"))?;
                before_write();
                self.write_record_successor(
                    &id,
                    &updated,
                    &mut index,
                    None,
                    check_registry_window,
                )?;
                return Ok(entry_of(
                    &updated,
                    manifest.clone(),
                    icon_data_url(&package),
                    true,
                ));
            }
            return Ok(entry_of(
                record,
                manifest.clone(),
                icon_data_url(&package),
                true,
            ));
        }

        let stamp = iso_utc(now);
        let (enabled, installed_at) = match prior {
            Some(record) => (record.enabled, record.installed_at.clone()),
            None => (true, stamp.clone()),
        };
        let record_version = match prior {
            Some(record) => record
                .record_version
                .checked_add(1)
                .ok_or_else(|| invalid("record version exhausted"))?,
            None => 1,
        };
        let mut record = Record::approve(
            &package.manifest,
            &package.tree_hash,
            enabled,
            installed_at,
            stamp,
            record_version,
        );
        record.link = link;
        record.signer = signature.as_ref().map(|s| s.signer.clone());
        record.archive_digest = signature.as_ref().map(|s| s.archive_digest.clone());
        record.developer_folder = developer_folder.then_some(true);
        record.install_id = if installed.is_none()
            && (signature.is_some() || developer_folder || registry.is_some())
        {
            prior.and_then(|record| record.install_id.clone())
        } else {
            None
        }
        .or_else(|| Some(new_preview_id()));
        record.registry = registry;
        let entry = entry_of(
            &record,
            package.manifest.clone(),
            icon_data_url(&package),
            true,
        );
        if self.clock.now_millis() >= expires_at {
            return Err(PackageError::PreviewExpired);
        }
        before_write();
        let committed = self.commit(&package, &record, &mut index, check_registry_window);
        // Success removes superseded versions; failure completes or discards the partial commit.
        let _ = self.recover_locked();
        committed?;
        Ok(entry)
    }

    /// Every installed plugin with a valid registry key, sorted by id. Unapproved entries use
    /// synthetic metadata and remain available for removal.
    pub fn list(&self) -> Result<Vec<InstalledEntry>> {
        let _lock = lock_shared(&self.binding_dir())?;
        let index = self.read_index()?;
        Ok(index
            .plugins
            .iter()
            .filter_map(|(id, record)| self.describe(id, record))
            .collect())
    }

    /// What the registry says about one plugin now. Unlike `list`, a read that fails is an error,
    /// never a plugin reported as unapproved, so a transient fault cannot look like a revocation.
    pub fn approval(&self, id: &str) -> Result<Approval> {
        let _lock = lock_shared(&self.binding_dir())?;
        let index = self.read_index_strict()?;
        self.approval_in(&index, id)
    }

    /// `approval` for several plugins from one registry read. Answers keep the order of `ids`.
    pub fn approvals(&self, ids: &[&str]) -> Result<Vec<Result<Approval>>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self.batch(ids)?.answers)
    }

    /// `approvals` plus the developer-folder records, from one strict index read. A missing or
    /// unreadable index is an error for every id, as it is for `approval`.
    pub fn batch(&self, ids: &[&str]) -> Result<RegistryBatch> {
        let _lock = lock_shared(&self.binding_dir())?;
        let index = self.read_index_strict()?;
        let answers = ids.iter().map(|id| self.approval_in(&index, id)).collect();
        let developer_folders = index
            .plugins
            .iter()
            .filter(|(_, record)| {
                record.registry.is_none() && record.developer_folder == Some(true)
            })
            .map(|(id, _)| id.clone())
            .collect();
        let registry_expiries = index
            .plugins
            .iter()
            .filter_map(|(id, record)| {
                self.schedulable_expiry(id, record)
                    .map(|expires_at| (id.clone(), expires_at))
            })
            .collect();
        Ok(RegistryBatch {
            answers,
            developer_folders,
            registry_expiries,
        })
    }

    /// Answers for one plugin from an index that was read in full. Only these states prove "no
    /// authority": no key for the id with no live anchor; an authenticated, current record that is
    /// disabled or revoked; an authenticated current record whose tree the store accepts. Every other
    /// state is unknown, including a record that fails authentication or names another id, an anchor
    /// that is missing or does not match the record's provenance, a pointer that is missing, malformed
    /// or names another tree, a developer-folder record that also has a signer, and every read failure.
    ///
    /// For a registry record with an agreeing anchor and pointer, in this order: revoked or disabled is
    /// `NotApproved`, which wins over time; a tree the store cannot validate is unknown; no recorded
    /// status expiry is unknown; a clock before the expiry is `Approved` with that expiry; otherwise
    /// `Lapsed`. Non-registry records are `Approved` with no expiry. The store reports time; the host
    /// decides what a lapse means.
    fn approval_in(&self, index: &Index, id: &str) -> Result<Approval> {
        let Some(record) = index.plugins.get(id) else {
            return self.absent_key_answer(id);
        };
        if check_plugin_id(id).is_err() || record.plugin_id != id {
            return Err(unreadable_entry());
        }
        // The anchor is the provenance-aware one `record_anchor` computes. A signed record is proof only
        // while the anchor and the pointer still agree with it, whatever its enabled flag says.
        if !self.auth.record_is_authentic(record) || !self.is_fresh(id, record) {
            return Err(unreadable_entry());
        }
        match self.pointer_tree_checked(id)? {
            Some(tree) if tree == record.tree_hash => {}
            _ => return Err(unreadable_entry()),
        }
        if record.registry.is_none()
            && record.developer_folder == Some(true)
            && !is_developer_folder_shape(record)
        {
            return Err(unreadable_entry());
        }
        // A revoked registry grant and a disabled record are both written by an authenticated successor
        // that moved the anchor in the same commit, so with the anchor and pointer agreeing they are current.
        if record.registry.as_ref().is_some_and(|grant| grant.revoked) || !record.enabled {
            return Ok(Approval::NotApproved);
        }
        // `load_registry` stays the only gate that runs a registry install: it verifies a fresh signed
        // status. The answer here is installed-state evidence, bounded by the recorded expiry.
        let package = self.validated_tree(id, record)?;
        let manifest = Box::new(package.manifest);
        let Some(grant) = &record.registry else {
            return Ok(Approval::Approved {
                manifest,
                provenance: provenance_of(record),
                status_expires_at: None,
            });
        };
        // A registry install is current only until its recorded status expiry. A record with no
        // recorded expiry gives no evidence either way.
        let Some(expires_at) = grant.status_expires_at else {
            return Err(unreadable_entry());
        };
        if self.now_secs() < expires_at {
            Ok(Approval::Approved {
                manifest,
                provenance: InstalledProvenance::Registry,
                status_expires_at: Some(expires_at),
            })
        } else {
            Ok(Approval::Lapsed {
                manifest,
                expired_at: expires_at,
            })
        }
    }

    /// The answer for an id with no key in an index that was read in full. A plugin is not installed
    /// only when no live anchor names it: no anchor, an empty anchor left by a removal, or a registry
    /// tombstone for this same id. Any other anchor is an install or removal that has not finished
    /// (the anchor moves before the index), so it is unknown.
    fn absent_key_answer(&self, id: &str) -> Result<Approval> {
        if check_plugin_id(id).is_err() {
            return Ok(Approval::NotInstalled);
        }
        let anchor = match &self.freshness {
            Some(freshness) => freshness.get(id)?,
            None => None,
        };
        match anchor.as_deref() {
            None | Some([]) => Ok(Approval::NotInstalled),
            Some(value) if value.starts_with(REGISTRY_TOMBSTONE_PREFIX) => {
                if read_registry_tombstone(value)?.approval.plugin_id == id {
                    Ok(Approval::NotInstalled)
                } else {
                    Err(unreadable_entry())
                }
            }
            Some(_) => Err(unreadable_entry()),
        }
    }

    /// The installed files of one approved plugin, verified against the approved tree hash.
    pub fn load(&self, id: &str) -> Result<InstalledPlugin> {
        self.load_inner(id, LoadProvenance::Any)
    }

    /// Loads a signed installation, authenticating its signer and tree under the same lock.
    pub fn load_signed(&self, id: &str) -> Result<InstalledPlugin> {
        self.load_inner(id, LoadProvenance::Signed)
    }

    /// Loads only an authenticated developer-folder installation and its verified tree.
    pub fn load_developer_folder(&self, id: &str) -> Result<InstalledPlugin> {
        self.load_inner(id, LoadProvenance::DeveloperFolder)
    }

    /// Reads the authenticated registry selection without granting execution.
    pub fn registry_release(&self, id: &str) -> Result<ReleaseApproval> {
        check_plugin_id(id)?;
        let _lock = lock_shared(&self.binding_dir())?;
        let index = self.read_index()?;
        let record = index.plugins.get(id).ok_or(PackageError::NotFound)?;
        if !self.registry_record_is_authentic(id, record) {
            return Err(PackageError::NotApproved);
        }
        Ok(record
            .registry
            .as_ref()
            .ok_or(PackageError::NotApproved)?
            .approval
            .clone())
    }

    /// Verifies current status and persists the generation fence before returning any code.
    pub fn load_registry(
        &mut self,
        id: &str,
        signed_status: &SignedReleaseStatus,
        key: &PublisherKey,
    ) -> Result<InstalledPlugin> {
        check_plugin_id(id)?;
        let _lock = self.write_guard()?;
        let mut index = self.read_index()?;
        let record = index.plugins.get(id).ok_or(PackageError::NotFound)?;
        if !self.registry_record_is_authentic(id, record) {
            return Err(PackageError::NotApproved);
        }
        let registry = record.registry.as_ref().ok_or(PackageError::NotApproved)?;
        let now = self.clock.now_millis() / 1000;
        let status = &signed_status.status;
        if registry.revoked || registry.signer != key.fingerprint() || now >= status.expires_at {
            return Err(PackageError::NotApproved);
        }
        signed_status
            .verify(key, &registry.approval, registry.generation, now)
            .map_err(|_| PackageError::NotApproved)?;
        // The recorded expiry only moves forward: an older status that is still valid leaves it alone.
        let recorded = registry.status_expires_at;
        let raises_expiry = recorded.is_none_or(|expires| status.expires_at > expires);
        if status.generation > registry.generation || !status.published || raises_expiry {
            let mut updated = record.clone();
            updated.record_version = updated
                .record_version
                .checked_add(1)
                .ok_or_else(|| invalid("record version exhausted"))?;
            let mut grant = registry.clone();
            grant.generation = status.generation;
            grant.revoked = !status.published;
            grant.status_expires_at =
                Some(recorded.map_or(status.expires_at, |expires| expires.max(status.expires_at)));
            updated.registry = Some(grant);
            self.write_record_successor(
                id,
                &updated,
                &mut index,
                Some(SuccessorChange::RegistryStatus),
                || Ok(()),
            )?;
        }
        let record = index.plugins.get(id).ok_or(PackageError::NotFound)?;
        if !status.published || !record.enabled {
            return Err(PackageError::NotApproved);
        }
        let package = self.validated_install(id, record)?;
        if self.clock.now_millis() / 1000 >= status.expires_at {
            return Err(PackageError::NotApproved);
        }
        Ok(InstalledPlugin {
            manifest: package.manifest,
            files: package.files,
            tree_hash: package.tree_hash,
        })
    }

    fn load_inner(&self, id: &str, provenance: LoadProvenance) -> Result<InstalledPlugin> {
        check_plugin_id(id)?;
        let _lock = lock_shared(&self.binding_dir())?;
        let index = self.read_index()?;
        let record = index.plugins.get(id).ok_or(PackageError::NotFound)?;
        if record.registry.is_some() {
            return Err(PackageError::NotApproved);
        }
        let package = self.validated_install(id, record)?;
        let shape_matches = match provenance {
            LoadProvenance::Any => true,
            LoadProvenance::Signed => is_signed_shape(record),
            LoadProvenance::DeveloperFolder => is_developer_folder_shape(record),
        };
        if !shape_matches {
            return Err(PackageError::NotApproved);
        }
        Ok(InstalledPlugin {
            manifest: package.manifest,
            files: package.files,
            tree_hash: package.tree_hash,
        })
    }

    /// Turns a plugin on or off without touching its files or grants.
    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        self.set_enabled_with(id, enabled, || {})
    }

    /// Returns the authenticated link for an approved installed plugin.
    pub fn link(&self, id: &str) -> Result<Option<PluginLink>> {
        check_plugin_id(id)?;
        let _lock = lock_shared(&self.binding_dir())?;
        let index = self.read_index()?;
        if !index.plugins.contains_key(id) {
            return Err(PackageError::NotFound);
        }
        let (record, _) = self
            .approved_install(id, &index)
            .ok_or(PackageError::NotApproved)?;
        Ok(record.link)
    }

    fn change_link(
        &mut self,
        id: &str,
        change: impl FnOnce(Option<PluginLink>) -> Result<Option<PluginLink>>,
    ) -> Result<()> {
        check_plugin_id(id)?;
        let _lock = self.write_guard()?;
        let mut index = self.read_index()?;
        let (mut record, _) = self.approved_install(id, &index).ok_or_else(|| {
            if index.plugins.contains_key(id) {
                PackageError::NotApproved
            } else {
                PackageError::NotFound
            }
        })?;
        record.link = change(record.link)?;
        record.record_version = record
            .record_version
            .checked_add(1)
            .ok_or_else(|| invalid("record version exhausted"))?;
        self.commit_record(id, &record, &mut index)
    }

    fn commit_record(&self, id: &str, record: &Record, index: &mut Index) -> Result<()> {
        self.write_record_successor(id, record, index, None, || Ok(()))
    }

    fn write_record_successor(
        &self,
        id: &str,
        record: &Record,
        index: &mut Index,
        change: Option<SuccessorChange>,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let sealed = self.auth.seal_record(record);
        self.stage_successor_change(id, Some(sealed.clone()), change)?;
        check()?;
        self.anchor_record(id, &sealed)?;
        checkpoint(Step::AnchorWritten)?;
        index.plugins.insert(id.to_string(), sealed);
        self.write_index(index)?;
        self.clear_successor()
    }

    /// Changes the update-check setting for an existing link.
    pub fn set_check_updates(&mut self, id: &str, enabled: bool) -> Result<()> {
        self.change_link(id, |link| {
            let mut link = link.ok_or_else(|| invalid("plugin has no link"))?;
            link.check_updates = enabled;
            Ok(Some(link))
        })
    }

    /// Runs the callback after guarded recovery and preflight, before the requested mutation.
    pub fn set_enabled_with(
        &mut self,
        id: &str,
        enabled: bool,
        before_write: impl FnOnce(),
    ) -> Result<()> {
        check_plugin_id(id)?;
        let _lock = self.write_guard()?;
        let mut index = self.read_index()?;
        let mut record = index.plugins.get(id).ok_or(PackageError::NotFound)?.clone();
        if self.approved_install(id, &index).is_none() {
            return Err(PackageError::NotApproved);
        }
        record.enabled = enabled;
        record.record_version = record
            .record_version
            .checked_add(1)
            .ok_or_else(|| invalid("record version exhausted"))?;
        let sealed = self.auth.seal_record(&record);
        before_write();
        self.stage_successor(id, Some(sealed.clone()))?;
        self.anchor_record(id, &sealed)?;
        index.plugins.insert(id.to_string(), sealed);
        self.write_index(&index)?;
        self.clear_successor()
    }

    /// Deletes the plugin's folder, including its storage file, and its registry entry, and
    /// invalidates its pending previews. The host deletes the plugin's secure-store key.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        self.remove_with(id, || {})
    }

    /// Runs the callback after guarded recovery and preflight, before the requested mutation.
    pub fn remove_with(&mut self, id: &str, before_write: impl FnOnce()) -> Result<()> {
        check_plugin_id(id)?;
        let _lock = self.write_guard()?;
        let mut index = self.read_index()?;
        let record = index.plugins.remove(id).ok_or(PackageError::NotFound)?;
        let mut removal = None;
        let mut target = Vec::new();
        if let Some(freshness) = &self.freshness
            && let Some(anchor) = freshness.get(id)?
            && has_registry_anchor(Some(&anchor))
        {
            let registry = if anchor.starts_with(REGISTRY_TOMBSTONE_PREFIX) {
                read_registry_tombstone(&anchor)?
            } else {
                if !self.registry_record_is_authentic(id, &record) {
                    return Err(PackageError::NotApproved);
                }
                record.registry.ok_or(PackageError::NotApproved)?
            };
            target = registry_tombstone(&registry)?;
            removal = Some(SuccessorChange::RegistryRemoval(registry));
        }
        before_write();
        self.stage_successor_change(id, None, removal)?;
        if let Some(freshness) = &self.freshness {
            freshness.set(id, &target)?;
        }
        self.previews
            .retain(|_, pending| pending.package.manifest.id != id);
        self.write_index(&index)?;
        let dir = self.plugin_dir(id);
        if dir.exists() {
            fs::create_dir_all(self.staging_dir())?;
            let trash = self.staging_dir().join(random_name());
            fs::rename(&dir, &trash)?;
            fs::remove_dir_all(&trash)?;
        }
        self.clear_successor()
    }

    fn stage_preview(
        &mut self,
        package: ValidatedPackage,
        signature: Option<VerifiedSignature>,
        developer_folder: bool,
        local_signed: bool,
    ) -> Result<InstallPreview> {
        self.stage_preview_inner(package, signature, developer_folder, local_signed, None)
    }

    fn stage_preview_inner(
        &mut self,
        package: ValidatedPackage,
        signature: Option<VerifiedSignature>,
        developer_folder: bool,
        local_signed: bool,
        registry: Option<(RegistryGrant, Range<u64>)>,
    ) -> Result<InstallPreview> {
        let now = self.clock.now_millis();
        self.purge_expired(now);
        let id = package.manifest.id.clone();
        check_plugin_id(&id)?;
        if id == "pro.peppy.whatsapp" && signature.is_none() {
            return Err(invalid("official plugin requires the official publisher"));
        }
        let _lock = lock_shared(&self.binding_dir())?;
        let index = self.read_index()?;
        let (baseline, installed) = self.preview_baseline(&id, &index)?;
        let prior = self.authenticated_baseline_record(&id, &baseline);
        let (registry, registry_window, expires_at) = match registry {
            Some((registry, window)) => {
                match (prior, baseline.anchor.as_deref()) {
                    (Some(prior), _) => {
                        let previous = prior.registry.as_ref().ok_or(PackageError::NotApproved)?;
                        check_registry_successor(previous, &registry)?;
                    }
                    (None, Some(anchor)) if !anchor.is_empty() => {
                        let previous = read_registry_tombstone(anchor)?;
                        check_registry_successor(&previous, &registry)?;
                    }
                    (None, _) => {}
                }
                let expires_at = (now + PREVIEW_TTL_MILLIS).min(window.end.saturating_mul(1000));
                (Some(registry), Some(window), expires_at)
            }
            None => {
                if has_registry_anchor(baseline.anchor.as_deref())
                    || prior.is_some_and(|record| record.registry.is_some())
                {
                    return Err(PackageError::NotApproved);
                }
                (None, None, now + PREVIEW_TTL_MILLIS)
            }
        };
        let downgrade_from = if local_signed {
            prior
                .filter(|record| {
                    refuse_downgrade(&package.manifest.version, &record.version).is_err()
                })
                .map(|record| record.version.clone())
        } else {
            None
        };
        if signature.is_none() && prior.is_some_and(|record| record.signer.is_some()) {
            return Err(invalid(
                "signed plugin cannot be replaced by an unsigned package",
            ));
        }
        if downgrade_from.is_none()
            && let Some(record) = prior
        {
            refuse_downgrade(&package.manifest.version, &record.version)?;
        }
        let kind = match &installed {
            None => InstallKind::New,
            Some((record, _)) if record.tree_hash == package.tree_hash => InstallKind::Same,
            Some(_) => InstallKind::Update,
        };
        let candidate = Grant::of(&package.manifest);
        let previous = installed.as_ref().map(|(record, _)| record.grant());
        let (added, mut removed) = permission_delta(previous.as_ref(), &candidate);
        if downgrade_from.is_some()
            && installed.is_none()
            && let Some(record) = prior
        {
            removed = permission_delta(Some(&record.grant()), &candidate).1;
        }
        let signer_changed = installed.as_ref().is_some_and(|(record, _)| {
            record.signer.as_deref() != signature.as_ref().map(|s| s.signer.as_str())
                || (record.developer_folder == Some(true)) != developer_folder
        });
        let requires_approval = downgrade_from.is_some()
            || signer_changed
            || match kind {
                InstallKind::New => true,
                InstallKind::Update => {
                    !added.permissions.is_empty()
                        || !added.origins.is_empty()
                        || !added.contributions.is_empty()
                }
                InstallKind::Same => false,
            };
        let current = installed.map(|(_, manifest)| InstallCurrent {
            version: manifest.version,
            permissions: manifest.permissions,
            origins: manifest.origins,
            contributes: manifest.contributes,
        });
        let preview_id = new_preview_id();
        let byte_size: u64 = package
            .files
            .iter()
            .map(|file| file.bytes.len() as u64)
            .sum();
        let preview = InstallPreview {
            preview_id: preview_id.clone(),
            kind,
            manifest: package.manifest.clone(),
            icon_data_url: icon_data_url(&package),
            file_count: u32::try_from(package.files.len()).unwrap_or(u32::MAX),
            byte_size: u32::try_from(byte_size).unwrap_or(u32::MAX),
            tree_hash: package.tree_hash.clone(),
            current,
            added,
            removed,
            requires_approval,
            warnings: {
                let mut warnings = warnings_for(&package.manifest);
                if signature.is_some() || registry.is_some() {
                    warnings.retain(|warning| *warning != InstallWarning::Unsigned);
                }
                warnings
            },
            link: None,
            source_change_only: None,
        };
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        self.previews.insert(
            preview_id,
            PendingPreview {
                package,
                preview: preview.clone(),
                baseline,
                signature,
                registry,
                registry_window,
                developer_folder,
                downgrade_from,
                expires_at,
                sequence,
            },
        );
        self.evict_overflow();
        Ok(preview)
    }

    fn purge_expired(&mut self, now: u64) {
        self.previews.retain(|_, pending| pending.expires_at > now);
    }

    fn evict_overflow(&mut self) {
        while self.previews.len() > MAX_PENDING_PREVIEWS {
            let oldest = self
                .previews
                .iter()
                .min_by_key(|(_, pending)| pending.sequence)
                .map(|(id, _)| id.clone());
            match oldest {
                Some(id) => {
                    self.previews.remove(&id);
                }
                None => break,
            }
        }
    }

    /// Stages the package, moves it into place, writes the record and switches the pointer.
    /// Each step is a checkpoint, so the commit tests can fail it at that exact point.
    fn commit(
        &self,
        package: &ValidatedPackage,
        record: &Record,
        index: &mut Index,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let id = package.manifest.id.as_str();
        let work = self.staging_dir().join(random_name());
        write_package_files(&work, &package.files)?;
        checkpoint(Step::Staged)?;
        self.place_version(&work, id, &package.tree_hash)?;
        for dir in [
            self.versions_dir(id),
            self.plugin_dir(id),
            self.binding_dir(),
        ] {
            sync_dir(&dir)?;
        }
        for ancestor in self
            .root
            .ancestors()
            .filter(|path| !path.as_os_str().is_empty())
        {
            sync_dir(ancestor)?;
        }
        if self.root.is_relative() {
            sync_dir(Path::new("."))?;
        }
        checkpoint(Step::VersionPlaced)?;
        let sealed = self.auth.seal_record(record);
        self.stage_successor(id, Some(sealed.clone()))?;
        check()?;
        self.anchor_record(id, &sealed)?;
        checkpoint(Step::AnchorWritten)?;
        index.plugins.insert(id.to_string(), sealed);
        self.write_index(index)?;
        checkpoint(Step::RecordWritten)?;
        write_json_atomic(
            &self.pointer_path(id),
            &self.auth.seal_pointer(id, &package.tree_hash),
        )?;
        checkpoint(Step::PointerSwitched)?;
        self.clear_successor()
    }

    fn place_version(&self, work: &Path, id: &str, tree_hash: &str) -> Result<()> {
        let destination = self.versions_dir(id).join(tree_hash);
        fs::create_dir_all(self.versions_dir(id))?;
        if !destination.exists() {
            fs::rename(work, &destination)?;
            return Ok(());
        }
        // The same tree name already exists: replace it, keeping it until the rename succeeds.
        let trash = self.staging_dir().join(random_name());
        fs::rename(&destination, &trash)?;
        if let Err(error) = fs::rename(work, &destination) {
            let _ = fs::rename(&trash, &destination);
            return Err(error.into());
        }
        let _ = fs::remove_dir_all(&trash);
        Ok(())
    }

    /// Takes the binding lock exclusively and completes or discards any interrupted commit.
    fn write_guard(&self) -> Result<BindingLock> {
        let lock = lock_exclusive(&self.binding_dir())?;
        if !self.recover_locked()? {
            return Err(PackageError::NotApproved);
        }
        Ok(lock)
    }

    /// Runs under the exclusive lock. Clears staging, removes temporary files, rolls a verified
    /// record forward to its pointer, drops orphaned plugin folders and unreferenced versions.
    fn recover_locked(&self) -> Result<bool> {
        if !self.recover_successor()? {
            return Ok(false);
        }
        let index = self.read_index()?;
        remove_temporaries(&self.registry_dir())?;
        for path in children(&self.staging_dir())? {
            remove_path(&path)?;
        }
        for dir in child_folders(&self.binding_dir())? {
            let id = file_name(&dir);
            if let Some(record) = index.plugins.get(&id) {
                self.recover_plugin(&id, record)?;
            }
        }
        Ok(true)
    }

    fn stage_successor(&self, id: &str, record: Option<Record>) -> Result<()> {
        self.stage_successor_change(id, record, None)
    }

    fn stage_successor_change(
        &self,
        id: &str,
        record: Option<Record>,
        change: Option<SuccessorChange>,
    ) -> Result<()> {
        let Some(freshness) = &self.freshness else {
            return Ok(());
        };
        let successor = Successor {
            id: id.to_owned(),
            previous: freshness.get(id)?,
            record,
            change,
        };
        let mac = self.auth.journal_tag(&successor);
        fs::create_dir_all(self.registry_dir())?;
        sync_dir(&self.binding_dir())?;
        write_json_atomic(
            &self.registry_dir().join(JOURNAL_FILE),
            &SealedSuccessor { successor, mac },
        )
    }

    fn clear_successor(&self) -> Result<()> {
        if self.freshness.is_some() {
            match fs::remove_file(self.registry_dir().join(JOURNAL_FILE)) {
                Ok(()) => sync_dir(&self.registry_dir())?,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn recover_successor(&self) -> Result<bool> {
        let Some(freshness) = &self.freshness else {
            return Ok(true);
        };
        let bytes = match self.read_registry_entry(JOURNAL_FILE, MAX_JOURNAL_BYTES)? {
            Some(bytes) => bytes,
            None => return Ok(true),
        };
        let journal: SealedSuccessor =
            serde_json::from_slice(&bytes).map_err(|_| invalid("invalid successor journal"))?;
        let successor = journal.successor;
        check_plugin_id(&successor.id)?;
        if !self.auth.journal_is_authentic(&successor, &journal.mac) {
            return Err(invalid("invalid successor journal"));
        }
        let target = match &successor.record {
            Some(record)
                if record.plugin_id == successor.id && self.auth.record_is_authentic(record) =>
            {
                record_anchor(record).ok_or(PackageError::NotApproved)?
            }
            Some(_) => return Err(invalid("invalid successor record")),
            None => match &successor.change {
                Some(SuccessorChange::RegistryRemoval(registry)) => registry_tombstone(registry)?,
                _ => Vec::new(),
            },
        };
        let current = freshness.get(&successor.id)?;
        if current.as_deref() == Some(target.as_slice()) {
            let mut index = self.read_index()?;
            match successor.record {
                Some(record) => {
                    let status_only =
                        matches!(successor.change, Some(SuccessorChange::RegistryStatus));
                    if !status_only && self.validated_tree(&successor.id, &record).is_err() {
                        return Ok(false);
                    }
                    index.plugins.insert(successor.id.clone(), record.clone());
                    self.write_index(&index)?;
                    if !status_only {
                        write_json_atomic(
                            &self.pointer_path(&successor.id),
                            &self.auth.seal_pointer(&successor.id, &record.tree_hash),
                        )?;
                    }
                }
                None => {
                    index.plugins.remove(&successor.id);
                    self.write_index(&index)?;
                    let dir = self.plugin_dir(&successor.id);
                    if dir.exists() {
                        fs::remove_dir_all(dir)?;
                    }
                }
            }
            self.clear_successor()?;
            Ok(true)
        } else if current == successor.previous {
            self.clear_successor()?;
            Ok(true)
        } else {
            Err(invalid("successor anchor unavailable"))
        }
    }

    fn recover_plugin(&self, id: &str, record: &Record) -> Result<()> {
        let mut keep = Vec::new();
        let fresh = match &self.freshness {
            Some(freshness) => freshness.get(id)? == record_anchor(record),
            None => record.registry.is_none(),
        };
        if record.plugin_id == id && self.auth.record_is_authentic(record) && fresh {
            let target = record.tree_hash.as_str();
            let pointed = self.pointer_tree(id);
            let version_ready = check_plugin_id(id).is_ok()
                && is_tree_hash(target)
                && open_dir_chain(&self.root, &[&self.binding, id, VERSIONS_DIR, target]).is_ok();
            if pointed.as_deref() != Some(target) && version_ready {
                write_json_atomic(&self.pointer_path(id), &self.auth.seal_pointer(id, target))?;
            }
            keep.push(record.tree_hash.clone());
        } else {
            // An uncertain protected write must not discard either potentially useful tree.
            return Ok(());
        }
        remove_temporaries(&self.plugin_dir(id))?;
        for version in children(&self.versions_dir(id))? {
            if !keep.contains(&file_name(&version)) {
                remove_path(&version)?;
            }
        }
        Ok(())
    }

    fn read_index(&self) -> Result<Index> {
        #[cfg(test)]
        INDEX_READS.with(|reads| reads.set(reads.get() + 1));
        let path = self.index_path();
        match self.read_registry_entry(INDEX_FILE, MAX_INDEX_BYTES)? {
            Some(bytes) => parse_index(&bytes, &path),
            None => Ok(Index::default()),
        }
    }

    /// The index for a strict lookup. Unlike `read_index`, a missing index file is an error: an empty
    /// registry must not be mistaken for proof that every plugin was removed.
    fn read_index_strict(&self) -> Result<Index> {
        #[cfg(test)]
        INDEX_READS.with(|reads| reads.set(reads.get() + 1));
        let bytes = open_dir_chain(&self.root, &[&self.binding, REGISTRY_DIR])
            .map_err(PackageError::from)
            .and_then(|dir| read_bounded_entry(&dir, INDEX_FILE, MAX_INDEX_BYTES))?;
        parse_index(&bytes, &self.index_path())
    }

    fn read_registry_entry(&self, name: &str, max_bytes: u64) -> Result<Option<Vec<u8>>> {
        let result = (|| {
            let dir = open_dir_chain(&self.root, &[&self.binding, REGISTRY_DIR])?;
            read_bounded_entry(&dir, name, max_bytes)
        })();
        match result {
            Ok(bytes) => Ok(Some(bytes)),
            Err(PackageError::Storage(error)) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn write_index(&self, index: &Index) -> Result<()> {
        fs::create_dir_all(self.registry_dir())?;
        write_json_atomic(&self.index_path(), index)
    }

    /// The tree hash the pointer names, when the pointer authenticates for this plugin.
    fn pointer_tree(&self, id: &str) -> Option<String> {
        check_plugin_id(id).ok()?;
        let dir = open_dir_chain(&self.root, &[&self.binding, id]).ok()?;
        let bytes = read_bounded_entry(&dir, POINTER_FILE, MAX_POINTER_BYTES).ok()?;
        let pointer: Pointer = serde_json::from_slice(&bytes).ok()?;
        (pointer.plugin_id == id && self.auth.pointer_is_authentic(&pointer))
            .then_some(pointer.tree_hash)
    }

    /// The tree hash the pointer names. A missing or unreadable-as-pointer file is `None`; any
    /// other read failure is an error.
    fn pointer_tree_checked(&self, id: &str) -> Result<Option<String>> {
        let read = open_dir_chain(&self.root, &[&self.binding, id])
            .map_err(PackageError::from)
            .and_then(|dir| read_bounded_entry(&dir, POINTER_FILE, MAX_POINTER_BYTES));
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(PackageError::Storage(error)) if error.kind() == ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let Ok(pointer) = serde_json::from_slice::<Pointer>(&bytes) else {
            return Ok(None);
        };
        Ok(
            (pointer.plugin_id == id && self.auth.pointer_is_authentic(&pointer))
                .then_some(pointer.tree_hash),
        )
    }

    /// Whether the record authenticates and the pointer names its version.
    fn is_approved(&self, id: &str, record: &Record) -> bool {
        record.plugin_id == id
            && self.auth.record_is_authentic(record)
            && self.is_fresh(id, record)
            && self.pointer_tree(id).as_deref() == Some(record.tree_hash.as_str())
    }

    fn registry_record_is_authentic(&self, id: &str, record: &Record) -> bool {
        self.freshness.is_some()
            && record.registry.is_some()
            && record.plugin_id == id
            && self.auth.record_is_authentic(record)
            && self.is_fresh(id, record)
    }

    /// The recorded expiry of a registry record that authenticates the way the strict lookup does: its
    /// MAC, its protected anchor and its pointer agree, and it is enabled and not revoked. No tree
    /// validation; the answer only schedules a recheck.
    fn schedulable_expiry(&self, id: &str, record: &Record) -> Option<u64> {
        let grant = record.registry.as_ref()?;
        if record.plugin_id != id
            || !self.auth.record_is_authentic(record)
            || !self.is_fresh(id, record)
            || self.pointer_tree_checked(id).ok()?.as_deref() != Some(record.tree_hash.as_str())
            || !record.enabled
            || grant.revoked
        {
            return None;
        }
        grant.status_expires_at
    }

    fn is_fresh(&self, id: &str, record: &Record) -> bool {
        let Some(freshness) = &self.freshness else {
            return record.registry.is_none();
        };
        let Some(anchor) = record_anchor(record) else {
            return false;
        };
        matches!(freshness.get(id), Ok(Some(value)) if value == anchor)
    }

    fn anchor_record(&self, id: &str, record: &Record) -> Result<()> {
        if let Some(freshness) = &self.freshness {
            let anchor = record_anchor(record).ok_or(PackageError::NotApproved)?;
            freshness.set(id, &anchor)?;
        }
        Ok(())
    }

    fn validated_install(&self, id: &str, record: &Record) -> Result<ValidatedPackage> {
        if !self.is_approved(id, record) {
            return Err(PackageError::NotApproved);
        }
        self.validated_tree(id, record)
    }

    fn validated_tree(&self, id: &str, record: &Record) -> Result<ValidatedPackage> {
        check_plugin_id(id)?;
        if !is_tree_hash(&record.tree_hash) {
            return Err(PackageError::NotApproved);
        }
        let dir = open_dir_chain(
            &self.root,
            &[&self.binding, id, VERSIONS_DIR, &record.tree_hash],
        )?;
        let package = validate_files(read_open_folder(dir, &mut |_| {})?)?;
        if package.manifest.id != id
            || package.manifest.version != record.version
            || package.tree_hash != record.tree_hash
            || Grant::of(&package.manifest) != record.grant()
        {
            return Err(PackageError::TreeHashMismatch);
        }
        Ok(package)
    }

    fn preview_baseline(
        &self,
        id: &str,
        index: &Index,
    ) -> Result<(PreviewBaseline, Option<(Record, PluginManifest)>)> {
        let record = index.plugins.get(id).cloned();
        let anchor = match &self.freshness {
            Some(freshness) => freshness.get(id)?,
            None => None,
        };
        let installed = record.as_ref().and_then(|record| {
            let fresh = self.baseline_is_fresh(record, anchor.as_deref());
            if record.plugin_id != id
                || !self.auth.record_is_authentic(record)
                || !fresh
                || self.pointer_tree(id).as_deref() != Some(record.tree_hash.as_str())
            {
                return None;
            }
            self.validated_tree(id, record)
                .ok()
                .map(|package| (record.clone(), package.manifest))
        });
        let baseline = PreviewBaseline {
            record,
            anchor,
            approved: installed.is_some(),
        };
        Ok((baseline, installed))
    }

    fn authenticated_baseline_record<'a>(
        &self,
        id: &str,
        baseline: &'a PreviewBaseline,
    ) -> Option<&'a Record> {
        baseline.record.as_ref().filter(|record| {
            record.plugin_id == id
                && self.auth.record_is_authentic(record)
                && self.baseline_is_fresh(record, baseline.anchor.as_deref())
        })
    }

    fn baseline_is_fresh(&self, record: &Record, anchor: Option<&[u8]>) -> bool {
        if self.freshness.is_none() {
            return record.registry.is_none();
        }
        anchor.is_some() && record_anchor(record).as_deref() == anchor
    }

    /// The record and manifest of a plugin that is approved right now. The installed files must
    /// also hash to the approved tree: an edited file is not approved, whatever the registry says.
    fn approved_install(&self, id: &str, index: &Index) -> Option<(Record, PluginManifest)> {
        let record = index.plugins.get(id)?;
        let package = self.validated_install(id, record).ok()?;
        Some((record.clone(), package.manifest))
    }

    /// The summary of one registry record, built from the record already read from the index.
    fn describe(&self, id: &str, record: &Record) -> Option<InstalledEntry> {
        check_plugin_id(id).ok()?;
        match self.validated_install(id, record) {
            Ok(package) => {
                let icon = icon_data_url(&package);
                Some(entry_of(record, package.manifest, icon, true))
            }
            Err(_) => Some(entry_of(record, placeholder_manifest(id), None, false)),
        }
    }

    fn binding_dir(&self) -> PathBuf {
        self.root.join(&self.binding)
    }

    fn registry_dir(&self) -> PathBuf {
        self.binding_dir().join(REGISTRY_DIR)
    }

    fn index_path(&self) -> PathBuf {
        self.registry_dir().join(INDEX_FILE)
    }

    fn staging_dir(&self) -> PathBuf {
        self.binding_dir().join(STAGING_DIR)
    }

    fn plugin_dir(&self, id: &str) -> PathBuf {
        self.binding_dir().join(id)
    }

    fn versions_dir(&self, id: &str) -> PathBuf {
        self.plugin_dir(id).join(VERSIONS_DIR)
    }

    /// The version folder for `tree_hash`. Only a well-formed tree hash names a folder.
    #[cfg(test)]
    fn version_dir(&self, id: &str, tree_hash: &str) -> Option<PathBuf> {
        is_tree_hash(tree_hash).then(|| self.versions_dir(id).join(tree_hash))
    }

    fn pointer_path(&self, id: &str) -> PathBuf {
        self.plugin_dir(id).join(POINTER_FILE)
    }
}

/// The error for a registry entry that is authenticated but cannot be read back.
fn unreadable_entry() -> PackageError {
    PackageError::Storage(std::io::Error::other(
        "the registry entry could not be read",
    ))
}

const REGISTRY_ANCHOR_PREFIX: &[u8] = b"registry:";
const REGISTRY_TOMBSTONE_PREFIX: &[u8] = b"registry:removed:";

fn has_registry_anchor(anchor: Option<&[u8]>) -> bool {
    anchor.is_some_and(|value| value.starts_with(REGISTRY_ANCHOR_PREFIX))
}

fn record_anchor(record: &Record) -> Option<Vec<u8>> {
    let mac = record.mac.as_deref()?.as_bytes();
    if record.registry.is_some() {
        Some([REGISTRY_ANCHOR_PREFIX, mac].concat())
    } else {
        Some(mac.to_vec())
    }
}

/// `incoming` with the longer of its own expiry and the authenticated current grant's, when both name the
/// same release (approval, archive and identity). Any other grant is returned unchanged.
fn carry_same_release_expiry(
    mut incoming: RegistryGrant,
    current: Option<&RegistryGrant>,
) -> RegistryGrant {
    if let Some(current) = current.filter(|current| current.approval == incoming.approval) {
        incoming.status_expires_at = match (current.status_expires_at, incoming.status_expires_at) {
            (Some(kept), Some(new)) => Some(kept.max(new)),
            (kept, new) => kept.or(new),
        };
    }
    incoming
}

fn registry_tombstone(grant: &RegistryGrant) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(grant).map_err(|_| invalid("invalid registry removal"))?;
    Ok([REGISTRY_TOMBSTONE_PREFIX, &payload].concat())
}

fn read_registry_tombstone(anchor: &[u8]) -> Result<RegistryGrant> {
    let bytes = anchor
        .strip_prefix(REGISTRY_TOMBSTONE_PREFIX)
        .ok_or(PackageError::NotApproved)?;
    serde_json::from_slice(bytes).map_err(|_| PackageError::NotApproved)
}

fn check_registry_successor(previous: &RegistryGrant, next: &RegistryGrant) -> Result<()> {
    let old = &previous.approval;
    let new = &next.approval;
    let same_release = old == new && !previous.revoked && next.generation >= previous.generation;
    let newer_release = new.serial > old.serial
        && matches!(
            (Version::parse(&new.version), Version::parse(&old.version)),
            (Ok(new_version), Ok(old_version))
                if new_version.major == old_version.major && new_version > old_version
        );
    if previous.signer != next.signer
        || old.plugin_id != new.plugin_id
        || old.source_repo_id != new.source_repo_id
        || !(same_release || newer_release)
    {
        return Err(PackageError::NotApproved);
    }
    Ok(())
}

/// A signed installation: a signer and archive digest, and not a developer folder.
fn is_signed_shape(record: &Record) -> bool {
    record.signer.is_some()
        && record.archive_digest.is_some()
        && record.developer_folder != Some(true)
}

/// An unsigned developer folder without a link. The official id is never a developer folder.
fn is_developer_folder_shape(record: &Record) -> bool {
    record.plugin_id != "pro.peppy.whatsapp"
        && record.developer_folder == Some(true)
        && record.signer.is_none()
        && record.archive_digest.is_none()
        && record.link.is_none()
}

/// Provenance of an authenticated record. Callers must authenticate it first.
fn provenance_of(record: &Record) -> InstalledProvenance {
    if record.registry.is_some() {
        InstalledProvenance::Registry
    } else if is_signed_shape(record) {
        InstalledProvenance::Signed
    } else if is_developer_folder_shape(record) {
        InstalledProvenance::DeveloperFolder
    } else {
        InstalledProvenance::Unsigned
    }
}

fn entry_of(
    record: &Record,
    manifest: PluginManifest,
    icon_data_url: Option<String>,
    approved: bool,
) -> InstalledEntry {
    InstalledEntry {
        provenance: if approved {
            provenance_of(record)
        } else {
            InstalledProvenance::Unsigned
        },
        manifest,
        enabled: approved && record.enabled,
        tree_hash: if approved {
            record.tree_hash.clone()
        } else {
            "0".repeat(64)
        },
        installed_at: if approved {
            record.installed_at.clone()
        } else {
            String::new()
        },
        updated_at: if approved {
            record.updated_at.clone()
        } else {
            String::new()
        },
        icon_data_url,
        approved,
        link: if approved { record.link.clone() } else { None },
    }
}

fn canonical_link(link: PluginLink) -> Result<PluginLink> {
    Ok(PluginLink {
        url: parse_github_link(&link.url)?.canonical(),
        check_updates: link.check_updates,
    })
}

fn placeholder_manifest(id: &str) -> PluginManifest {
    PluginManifest {
        id: id.to_string(),
        name: "Unapproved plugin".to_string(),
        version: "0.0.0".to_string(),
        api_version: 1,
        description: None,
        author: None,
        homepage: None,
        main: "main.js".to_string(),
        icon: None,
        permissions: Vec::new(),
        origins: Vec::new(),
        contributes: Default::default(),
    }
}

fn write_package_files(dir: &Path, files: &[PackageFile]) -> Result<()> {
    fs::create_dir_all(dir)?;
    let mut dirs = std::collections::BTreeSet::new();
    dirs.insert(dir.to_path_buf());
    for file in files {
        let target = dir.join(&file.path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
            let mut current = parent;
            while current != dir {
                dirs.insert(current.to_path_buf());
                current = current
                    .parent()
                    .ok_or_else(|| invalid("invalid package path"))?;
            }
        }
        write_synced(&target, &file.bytes)?;
    }
    let mut dirs: Vec<_> = dirs.into_iter().collect();
    dirs.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for path in dirs {
        sync_dir(&path)?;
    }
    if let Some(parent) = dir.parent() {
        sync_dir(parent)?;
    }
    Ok(())
}

/// Entries of `dir`, or none when the folder does not exist.
fn children(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut paths = Vec::new();
    for entry in entries {
        paths.push(entry?.path());
    }
    Ok(paths)
}

/// Plugin folders of a binding: every folder whose name is not an internal dot-name.
fn child_folders(binding_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut folders = Vec::new();
    for path in children(binding_dir)? {
        let is_folder = fs::symlink_metadata(&path)?.is_dir();
        if is_folder && !file_name(&path).starts_with('.') {
            folders.push(path);
        }
    }
    Ok(folders)
}

/// Removes the temporary siblings a crashed write left behind.
fn remove_temporaries(dir: &Path) -> Result<()> {
    for path in children(dir)? {
        let name = file_name(&path);
        if name.starts_with('.') && name.ends_with(".tmp") && path.is_file() {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

fn remove_path(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn refuse_downgrade(candidate: &str, installed: &str) -> Result<()> {
    match (Version::parse(candidate), Version::parse(installed)) {
        (Ok(new), Ok(old)) if new < old => Err(PackageError::Downgrade {
            candidate: candidate.to_string(),
            installed: installed.to_string(),
        }),
        _ => Ok(()),
    }
}

fn warnings_for(manifest: &PluginManifest) -> Vec<InstallWarning> {
    let mut warnings = vec![InstallWarning::Unsigned];
    if !manifest.origins.is_empty() {
        warnings.push(InstallWarning::NetworkAccess);
    }
    for permission in &manifest.permissions {
        let warning = match permission {
            Permission::MessagesReadAll => InstallWarning::ReadsAllMessages,
            Permission::MessagesReadOpen => InstallWarning::ReadsOpenConversation,
            Permission::ContactsRead => InstallWarning::ReadsContacts,
            Permission::MediaRead => InstallWarning::ReadsMedia,
            Permission::PhoneRules => InstallWarning::PhoneRules,
            Permission::PhoneSends => InstallWarning::PhoneSends,
            Permission::ConversationsList | Permission::Storage => continue,
        };
        warnings.push(warning);
    }
    warnings
}

/// Plugin ids are reverse-DNS labels, so they can never hold a separator or `..`.
fn check_plugin_id(id: &str) -> Result<()> {
    let labels: Vec<&str> = id.split('.').collect();
    let valid = (3..=100).contains(&id.len())
        && labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        });
    if valid {
        Ok(())
    } else {
        Err(PackageError::NotFound)
    }
}

fn check_binding(binding: &str) -> Result<()> {
    let first_is_alphanumeric = binding
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric());
    let valid = binding.len() <= 128
        && first_is_alphanumeric
        && binding
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(invalid("the binding id is not allowed"))
    }
}

fn random_name() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn new_preview_id() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

#[cfg(test)]
mod commit_tests {
    use super::{GrantFreshness, InstallSource, JOURNAL_FILE, PluginStore, SuccessorChange};
    #[cfg(unix)]
    use super::{MAX_INDEX_BYTES, MAX_JOURNAL_BYTES, MAX_POINTER_BYTES};
    use crate::PluginLink;
    use crate::clock::Clock;
    use crate::commit::{FAIL_AT, Step};
    use crate::registry::RegistryGrant;
    use peppy_plugin_signature::registry::ReleaseApproval;
    use serde_json::json;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Freshness(Arc<Mutex<std::collections::HashMap<String, Vec<u8>>>>);

    impl GrantFreshness for Freshness {
        fn get(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
            Ok(self.0.lock().unwrap().get(id).cloned())
        }

        fn set(&self, id: &str, value: &[u8]) -> std::io::Result<()> {
            self.0.lock().unwrap().insert(id.to_owned(), value.to_vec());
            Ok(())
        }
    }

    const KEY: [u8; 32] = [9; 32];
    const ID: &str = "com.example.notes";

    #[cfg(unix)]
    #[test]
    fn registry_reads_refuse_links_and_oversized_files() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let store = open(root.path());
        fs::create_dir_all(store.registry_dir()).unwrap();
        assert!(store.read_index().unwrap().plugins.is_empty());
        let outside = root.path().join("outside.json");
        fs::write(&outside, br#"{"schema":1,"plugins":{}}"#).unwrap();
        symlink(&outside, store.index_path()).unwrap();
        assert!(store.read_index().is_err());
        fs::remove_file(store.index_path()).unwrap();
        fs::write(store.index_path(), vec![b' '; MAX_INDEX_BYTES as usize + 1]).unwrap();
        assert!(store.read_index().is_err());
        fs::remove_file(store.index_path()).unwrap();
        fs::hard_link(&outside, store.index_path()).unwrap();
        assert!(store.read_index().is_err());
        fs::remove_file(store.index_path()).unwrap();
        fs::create_dir(store.index_path()).unwrap();
        assert!(store.read_index().is_err());
        fs::remove_dir(store.index_path()).unwrap();
        fs::write(store.index_path(), br#"{"schema":1,"plugins":{}}"#).unwrap();
        assert!(store.read_index().unwrap().plugins.is_empty());
        fs::remove_dir_all(store.registry_dir()).unwrap();
        let other_registry = root.path().join("other-registry");
        fs::create_dir(&other_registry).unwrap();
        symlink(&other_registry, store.registry_dir()).unwrap();
        assert!(store.read_index().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn installed_tree_must_not_be_a_symlink() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let mut store = open(root.path());
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "original"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        let version = store.version_dir(ID, &preview.tree_hash).unwrap();
        let moved = sources.path().join("moved");
        fs::rename(&version, &moved).unwrap();
        symlink(&moved, &version).unwrap();
        assert!(store.load(ID).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn pointer_and_successor_reads_refuse_links_and_oversized_files() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let store = open(root.path());
        fs::create_dir_all(store.registry_dir()).unwrap();
        fs::create_dir_all(store.plugin_dir(ID)).unwrap();
        let target = root.path().join("target");
        fs::write(
            &target,
            serde_json::to_vec(&store.auth.seal_pointer(ID, &"a".repeat(64))).unwrap(),
        )
        .unwrap();
        symlink(&target, store.pointer_path(ID)).unwrap();
        assert!(store.pointer_tree(ID).is_none());
        fs::remove_file(store.pointer_path(ID)).unwrap();
        fs::copy(&target, store.pointer_path(ID)).unwrap();
        assert_eq!(store.pointer_tree(ID), Some("a".repeat(64)));
        fs::write(
            store.pointer_path(ID),
            vec![b' '; MAX_POINTER_BYTES as usize + 1],
        )
        .unwrap();
        assert!(store.pointer_tree(ID).is_none());
        let journal = store.registry_dir().join(JOURNAL_FILE);
        assert!(
            store
                .read_registry_entry(JOURNAL_FILE, MAX_JOURNAL_BYTES)
                .unwrap()
                .is_none()
        );
        symlink(&target, &journal).unwrap();
        assert!(
            store
                .read_registry_entry(JOURNAL_FILE, MAX_JOURNAL_BYTES)
                .is_err()
        );
        fs::remove_file(&journal).unwrap();
        fs::write(&journal, vec![b' '; MAX_JOURNAL_BYTES as usize + 1]).unwrap();
        assert!(
            store
                .read_registry_entry(JOURNAL_FILE, MAX_JOURNAL_BYTES)
                .is_err()
        );
    }

    struct FixedClock;

    impl Clock for FixedClock {
        fn now_millis(&self) -> u64 {
            NOW * 1000
        }
    }

    /// The store clock of these tests, in seconds: `FixedClock` reads it as milliseconds.
    const NOW: u64 = 1_000;

    fn open(root: &Path) -> PluginStore {
        PluginStore::open_with_clock(root, "binding-a", KEY, Box::new(FixedClock)).expect("open")
    }

    fn folder(parent: &Path, version: &str, body: &str) -> PathBuf {
        let dir = parent.join(format!("pkg-{version}-{}", body.len()));
        fs::create_dir_all(&dir).expect("folder");
        let manifest = json!({
            "id": ID, "name": "Notes", "version": version, "apiVersion": 1,
            "main": "main.js", "permissions": ["storage"], "origins": [],
            "contributes": { "views": [{ "id": "inbox", "title": "Inbox" }] }
        });
        fs::write(dir.join("peppy-plugin.json"), manifest.to_string()).expect("manifest");
        fs::write(dir.join("main.js"), body).expect("main");
        dir
    }

    fn tab_folder(parent: &Path, version: &str, networks: Option<&[&str]>) -> PathBuf {
        let dir = parent.join(version);
        fs::create_dir_all(&dir).expect("folder");
        let mut tab = json!({ "id": "info", "title": "Info" });
        if let Some(networks) = networks {
            tab["networks"] = json!(networks);
        }
        let manifest = json!({
            "id": ID, "name": "Notes", "version": version, "apiVersion": 1,
            "main": "main.js", "permissions": [], "origins": [],
            "contributes": { "conversationTabs": [tab] }
        });
        fs::write(dir.join("peppy-plugin.json"), manifest.to_string()).expect("manifest");
        fs::write(dir.join("main.js"), "code").expect("main");
        dir
    }

    #[test]
    fn damaged_package_remains_listed_without_untrusted_metadata() {
        for missing in [false, true] {
            let root = tempfile::tempdir().expect("root");
            let sources = tempfile::tempdir().expect("sources");
            let mut store = open(root.path());
            let preview = store
                .preview_folder(&folder(sources.path(), "1.0.0", "original"))
                .expect("preview");
            store.install(&preview.preview_id).expect("install");
            let dir = store.version_dir(ID, &preview.tree_hash).expect("version");
            if missing {
                fs::remove_dir_all(dir).expect("remove package");
            } else {
                fs::write(dir.join("main.js"), "changed").expect("change file");
            }

            let entries = store.list().expect("list");
            assert_eq!(entries.len(), 1);
            let entry = &entries[0];
            assert_eq!(entry.manifest.id, ID);
            assert_ne!(entry.manifest.name, "Notes");
            assert!(entry.manifest.permissions.is_empty());
            assert!(entry.manifest.origins.is_empty());
            assert_eq!(entry.manifest.contributes, Default::default());
            assert!(entry.icon_data_url.is_none());
            assert!(!entry.enabled);
            assert!(!entry.approved);
            assert!(store.load(ID).is_err());
        }
    }

    #[test]
    fn pending_preview_returns_frozen_metadata_until_consumed() {
        let root = tempfile::tempdir().expect("root");
        let sources = tempfile::tempdir().expect("sources");
        let mut store = open(root.path());
        let mut preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "original"))
            .expect("preview");
        let frozen = preview.clone();
        preview.requires_approval = false;
        preview.added.permissions.clear();
        assert_eq!(store.pending_preview(&preview.preview_id).unwrap(), frozen);
        store.install(&preview.preview_id).expect("install");
        assert!(store.pending_preview(&preview.preview_id).is_err());
    }

    #[test]
    fn tab_network_updates_require_approval_except_reordering() {
        for (old, new, expected_key, approval) in [
            (
                Some(&["whatsapp"][..]),
                Some(&["whatsapp", "phone"][..]),
                "conversationTabs:info:networks:phone,whatsapp",
                true,
            ),
            (
                Some(&["whatsapp"][..]),
                None,
                "conversationTabs:info:networks:*",
                true,
            ),
            (
                Some(&["whatsapp", "phone"][..]),
                Some(&["whatsapp"][..]),
                "conversationTabs:info:networks:whatsapp",
                true,
            ),
            (
                Some(&["phone", "whatsapp"][..]),
                Some(&["whatsapp", "phone"][..]),
                "",
                false,
            ),
        ] {
            let root = tempfile::tempdir().expect("root");
            let sources = tempfile::tempdir().expect("sources");
            let mut store = open(root.path());
            let first = store
                .preview_folder(&tab_folder(sources.path(), "1.0.0", old))
                .expect("preview");
            assert!(first.requires_approval);
            store.install(&first.preview_id).expect("approve install");
            let update = store
                .preview_folder(&tab_folder(sources.path(), "1.1.0", new))
                .expect("update preview");
            assert_eq!(update.requires_approval, approval);
            if approval {
                assert_eq!(update.added.contributions, vec![expected_key]);
            } else {
                assert!(update.added.contributions.is_empty());
            }
            store.install(&update.preview_id).expect("approve update");
            assert!(store.list().expect("list")[0].approved);
            store.load(ID).expect("load approved update");
        }
    }

    #[test]
    fn authenticated_legacy_tab_grant_requires_approval_after_reopening() {
        let root = tempfile::tempdir().expect("root");
        let sources = tempfile::tempdir().expect("sources");
        let mut store = open(root.path());
        let folder = tab_folder(sources.path(), "1.0.0", None);
        let preview = store.preview_folder(&folder).expect("preview");
        store.install(&preview.preview_id).expect("install");
        let mut index = store.read_index().expect("index");
        let record = index.plugins.get_mut(ID).expect("record");
        record
            .contributions
            .retain(|key| key == "conversationTabs:info");
        *record = store.auth.seal_record(record);
        store.write_index(&index).expect("write legacy record");
        drop(store);

        let mut reopened = open(root.path());
        assert!(!reopened.list().expect("list")[0].approved);
        assert!(reopened.load(ID).is_err());
        let preview = reopened.preview_folder(&folder).expect("preview");
        assert!(preview.requires_approval);
        reopened.install(&preview.preview_id).expect("approve");
        assert!(reopened.list().expect("list")[0].approved);
        reopened.load(ID).expect("load");
    }

    #[test]
    fn an_interrupted_install_reopens_to_a_complete_old_or_new_state() {
        for step in [
            Step::Staged,
            Step::VersionPlaced,
            Step::RecordWritten,
            Step::PointerSwitched,
        ] {
            let root = tempfile::tempdir().expect("root");
            let sources = tempfile::tempdir().expect("sources");
            let mut store = open(root.path());
            let old = store
                .preview_folder(&folder(sources.path(), "1.0.0", "old"))
                .expect("old preview");
            store.install(&old.preview_id).expect("install old");
            let new = store
                .preview_folder(&folder(sources.path(), "1.1.0", "new"))
                .expect("new preview");

            FAIL_AT.with(|armed| armed.set(Some(step)));
            let outcome = store.install(&new.preview_id);
            FAIL_AT.with(|armed| armed.set(None));
            assert!(outcome.is_err(), "{step:?} injects a failure");
            drop(store);

            let reopened = open(root.path());
            let expected = match step {
                Step::Staged | Step::VersionPlaced => &old.tree_hash,
                Step::AnchorWritten | Step::RecordWritten | Step::PointerSwitched => &new.tree_hash,
            };
            let loaded = reopened
                .load(ID)
                .unwrap_or_else(|error| panic!("{step:?}: {error}"));
            assert_eq!(&loaded.tree_hash, expected, "{step:?}");
            let listed = reopened.list().expect("list");
            assert_eq!(listed.len(), 1, "{step:?}");
            assert!(listed[0].approved, "{step:?}");
            assert_eq!(&listed[0].tree_hash, expected, "{step:?}");
        }
    }

    #[test]
    fn anchored_incomplete_successor_preserves_old_record_and_allows_listing() {
        for state in 0..3 {
            let root = tempfile::tempdir().unwrap();
            let sources = tempfile::tempdir().unwrap();
            let freshness = Freshness::default();
            let open = || {
                PluginStore::open_protected(
                    root.path(),
                    "binding-a",
                    KEY,
                    Box::new(freshness.clone()),
                )
                .unwrap()
            };
            let mut store = open();
            let old = store
                .preview_folder(&folder(sources.path(), "1.0.0", "old"))
                .unwrap();
            store.install(&old.preview_id).unwrap();
            let other_dir = folder(sources.path(), "2.0.0", "other");
            let manifest_path = other_dir.join("peppy-plugin.json");
            let mut manifest: serde_json::Value =
                serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
            manifest["id"] = json!("com.example.other");
            fs::write(manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
            let other = store.preview_folder(&other_dir).unwrap();
            store.install(&other.preview_id).unwrap();
            let new = store
                .preview_folder(&folder(sources.path(), "1.1.0", "new"))
                .unwrap();
            let mut record = store.read_index().unwrap().plugins[ID].clone();
            record.tree_hash = new.tree_hash.clone();
            record.version = "1.1.0".into();
            record.record_version += 1;
            let sealed = store.auth.seal_record(&record);
            if state != 0 {
                fs::create_dir_all(store.version_dir(ID, &new.tree_hash).unwrap()).unwrap();
            }
            store.stage_successor(ID, Some(sealed.clone())).unwrap();
            store.anchor_record(ID, &sealed).unwrap();
            if state == 2 {
                let mut index = store.read_index().unwrap();
                index.plugins.insert(ID.into(), sealed);
                store.write_index(&index).unwrap();
            }
            drop(store);
            let mut reopened = open();
            assert_eq!(
                &reopened.read_index().unwrap().plugins[ID].tree_hash,
                if state == 2 {
                    &new.tree_hash
                } else {
                    &old.tree_hash
                }
            );
            assert!(reopened.version_dir(ID, &old.tree_hash).unwrap().exists());
            let entries = reopened.list().unwrap();
            assert!(
                !entries
                    .iter()
                    .find(|entry| entry.manifest.id == ID)
                    .unwrap()
                    .approved
            );
            assert!(
                entries
                    .iter()
                    .find(|entry| entry.manifest.id == "com.example.other")
                    .unwrap()
                    .approved
            );
            assert!(reopened.load("com.example.other").is_ok());
            let journal = reopened.registry_dir().join(JOURNAL_FILE);
            let journal_before = fs::read(&journal).unwrap();
            let mut called = false;
            assert!(
                reopened
                    .set_enabled_with("com.example.other", false, || called = true)
                    .is_err()
            );
            assert!(!called);
            assert!(
                reopened
                    .remove_with("com.example.other", || called = true)
                    .is_err()
            );
            assert!(!called);
            assert_eq!(fs::read(journal).unwrap(), journal_before);
        }
    }

    #[test]
    fn recovery_finishes_withdrawal_even_if_the_installed_tree_is_damaged() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let open = || {
            PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
                .unwrap()
        };
        let mut store = open();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "original"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        let mut index = store.read_index().unwrap();
        let mut record = index.plugins[ID].clone();
        record.registry = Some(RegistryGrant {
            approval: ReleaseApproval {
                plugin_id: ID.into(),
                version: "1.0.0".into(),
                archive_sha256: "a".repeat(64),
                archive_size: 1024,
                source_repo_id: 1,
                source_commit: "b".repeat(40),
                serial: 1,
            },
            signer: "c".repeat(64),
            generation: 1,
            revoked: false,
            status_expires_at: Some(NOW + 3_000),
        });
        store.commit_record(ID, &record, &mut index).unwrap();
        fs::write(
            store
                .version_dir(ID, &record.tree_hash)
                .unwrap()
                .join("main.js"),
            "damaged",
        )
        .unwrap();

        let registry = record.registry.as_mut().unwrap();
        registry.revoked = true;
        registry.generation = 2;
        record.record_version += 1;
        FAIL_AT.with(|armed| armed.set(Some(Step::AnchorWritten)));
        assert!(
            store
                .write_record_successor(
                    ID,
                    &record,
                    &mut index,
                    Some(SuccessorChange::RegistryStatus),
                    || Ok(()),
                )
                .is_err()
        );
        drop(store);

        let mut reopened = open();
        assert!(
            reopened.read_index().unwrap().plugins[ID]
                .registry
                .as_ref()
                .unwrap()
                .revoked
        );
        assert!(reopened.load(ID).is_err());
        reopened.remove(ID).unwrap();
    }

    #[test]
    fn protected_interrupted_install_never_promotes_an_unanchored_record() {
        for step in [
            Step::Staged,
            Step::VersionPlaced,
            Step::AnchorWritten,
            Step::RecordWritten,
            Step::PointerSwitched,
        ] {
            let root = tempfile::tempdir().unwrap();
            let sources = tempfile::tempdir().unwrap();
            let freshness = Freshness::default();
            let open = || {
                PluginStore::open_protected(
                    root.path(),
                    "binding-a",
                    KEY,
                    Box::new(freshness.clone()),
                )
                .unwrap()
            };
            let mut store = open();
            let old = store
                .preview_folder(&folder(sources.path(), "1.0.0", "old"))
                .unwrap();
            store.install(&old.preview_id).unwrap();
            let old_link = PluginLink {
                url: "https://github.com/a/old#pkg".into(),
                check_updates: false,
            };
            let new_link = PluginLink {
                url: "https://github.com/a/new#pkg".into(),
                check_updates: false,
            };
            let same = store
                .preview_folder(&folder(sources.path(), "1.0.0", "old"))
                .unwrap();
            store
                .install_with_source(
                    &same.preview_id,
                    InstallSource::Link(old_link.clone()),
                    || {},
                )
                .unwrap();
            let new = store
                .preview_folder(&folder(sources.path(), "1.1.0", "new"))
                .unwrap();
            FAIL_AT.with(|armed| armed.set(Some(step)));
            assert!(
                store
                    .install_with_source(
                        &new.preview_id,
                        InstallSource::Link(new_link.clone()),
                        || {}
                    )
                    .is_err()
            );
            FAIL_AT.with(|armed| armed.set(None));
            drop(store);
            let reopened = open();
            let expected = match step {
                Step::Staged | Step::VersionPlaced => &old.tree_hash,
                Step::AnchorWritten | Step::RecordWritten | Step::PointerSwitched => &new.tree_hash,
            };
            assert_eq!(&reopened.load(ID).unwrap().tree_hash, expected);
            let expected_link = match step {
                Step::Staged | Step::VersionPlaced => old_link,
                Step::AnchorWritten | Step::RecordWritten | Step::PointerSwitched => new_link,
            };
            assert_eq!(reopened.list().unwrap()[0].link, Some(expected_link));
        }
    }

    /// Freshness whose reads can be made to fail, as a credential store does when it is unavailable.
    #[derive(Clone, Default)]
    struct FlakyFreshness {
        inner: Freshness,
        failing: Arc<std::sync::atomic::AtomicBool>,
    }

    impl GrantFreshness for FlakyFreshness {
        fn get(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
            if self.failing.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(std::io::Error::other("credential store unavailable"));
            }
            self.inner.get(id)
        }

        fn set(&self, id: &str, value: &[u8]) -> std::io::Result<()> {
            self.inner.set(id, value)
        }
    }

    #[test]
    fn approval_reports_a_failed_read_as_an_error_not_as_a_revocation() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let freshness = FlakyFreshness::default();
        let mut store =
            PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
                .unwrap();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "body"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        assert!(matches!(
            store.approval(ID).unwrap(),
            super::Approval::Approved { .. }
        ));
        assert!(matches!(
            store.approval("com.example.absent").unwrap(),
            super::Approval::NotInstalled
        ));
        freshness
            .failing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(store.approval(ID).is_err());
        freshness
            .failing
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(matches!(
            store.approval(ID).unwrap(),
            super::Approval::Approved { .. }
        ));
    }

    #[test]
    fn approvals_answers_each_plugin_from_one_registry_read() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let mut store = PluginStore::open_protected(
            root.path(),
            "binding-a",
            KEY,
            Box::new(FlakyFreshness::default()),
        )
        .unwrap();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "body"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        let answers = store.approvals(&[ID, "com.example.absent"]).unwrap();
        assert_eq!(answers.len(), 2);
        assert!(matches!(
            answers[0].as_ref().unwrap(),
            super::Approval::Approved { .. }
        ));
        assert!(matches!(
            answers[1].as_ref().unwrap(),
            super::Approval::NotInstalled
        ));
    }

    /// The first file called `name` under `dir`, searching folders too.
    #[cfg(unix)]
    fn find_named_file(dir: &Path, name: &str) -> PathBuf {
        let mut pending = vec![dir.to_path_buf()];
        while let Some(folder) = pending.pop() {
            for entry in fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.file_name().is_some_and(|file| file == name) {
                    return path;
                }
            }
        }
        panic!("no {name} under {}", dir.display());
    }

    /// Makes the installed `main.js` of `id` unopenable, or readable again.
    #[cfg(unix)]
    fn set_installed_main_readable(store: &PluginStore, id: &str, tree: &str, readable: bool) {
        use std::os::unix::fs::PermissionsExt;
        let version = store.version_dir(id, tree).unwrap();
        let main = find_named_file(&version, "main.js");
        let mode = if readable { 0o644 } else { 0o000 };
        fs::set_permissions(&main, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn approval_reports_an_installed_file_that_cannot_be_opened_as_unknown() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let mut store = PluginStore::open_protected(
            root.path(),
            "binding-a",
            KEY,
            Box::new(Freshness::default()),
        )
        .unwrap();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "body"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        set_installed_main_readable(&store, ID, &preview.tree_hash, false);
        let unknown = store.approval(ID);
        set_installed_main_readable(&store, ID, &preview.tree_hash, true);
        assert!(
            unknown.is_err(),
            "an unopenable file is unknown, not unapproved"
        );
        assert!(matches!(
            store.approval(ID).unwrap(),
            super::Approval::Approved { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn approval_reports_a_missing_executable_under_an_intact_record_as_unknown() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let mut store = PluginStore::open_protected(
            root.path(),
            "binding-a",
            KEY,
            Box::new(Freshness::default()),
        )
        .unwrap();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "body"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        let version = store.version_dir(ID, &preview.tree_hash).unwrap();
        fs::remove_file(find_named_file(&version, "main.js")).unwrap();
        assert!(
            store.approval(ID).is_err(),
            "a missing file under an intact record is unknown, not unapproved"
        );
    }

    #[test]
    fn approval_of_a_disabled_plugin_is_not_approved() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let mut store = PluginStore::open_protected(
            root.path(),
            "binding-a",
            KEY,
            Box::new(Freshness::default()),
        )
        .unwrap();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "body"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        store.set_enabled(ID, false).unwrap();
        assert!(matches!(
            store.approval(ID).unwrap(),
            super::Approval::NotApproved
        ));
    }

    #[test]
    fn approval_of_a_healthy_plugin_carries_its_grants() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let mut store = PluginStore::open_protected(
            root.path(),
            "binding-a",
            KEY,
            Box::new(Freshness::default()),
        )
        .unwrap();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "body"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        match store.approval(ID).unwrap() {
            super::Approval::Approved { manifest, .. } => {
                assert!(
                    manifest
                        .permissions
                        .contains(&peppy_plugin_api::Permission::Storage)
                );
            }
            other => panic!("expected an approved plugin, got {other:?}"),
        }
    }

    #[test]
    fn an_old_disabled_record_behind_a_newer_anchor_is_unknown() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let (mut store, _, _) = store_with_one_plugin(root.path(), sources.path());
        store.set_enabled(ID, false).unwrap();
        let old_disabled = fs::read(index_file(root.path())).unwrap();
        store.set_enabled(ID, true).unwrap();
        fs::write(index_file(root.path()), &old_disabled).unwrap();
        assert!(
            store.approval(ID).is_err(),
            "a signed disable that the protected anchor has moved past is not proof"
        );
    }

    #[test]
    fn an_old_disabled_record_with_a_conflicting_pointer_is_unknown() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let (mut store, freshness, _) = store_with_one_plugin(root.path(), sources.path());
        store.set_enabled(ID, false).unwrap();
        let old_disabled = fs::read(index_file(root.path())).unwrap();
        let old_anchor: serde_json::Value = serde_json::from_slice(&old_disabled).unwrap();
        let old_mac = old_anchor["plugins"][ID]["mac"]
            .as_str()
            .unwrap()
            .to_owned();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.1.0", "new"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        // The disabled record and its anchor are restored, while the pointer names the newer tree.
        fs::write(index_file(root.path()), &old_disabled).unwrap();
        freshness
            .0
            .lock()
            .unwrap()
            .insert(ID.to_owned(), old_mac.into_bytes());
        assert!(store.approval(ID).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_current_disabled_record_is_not_approved_even_when_a_file_cannot_be_opened() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let (mut store, _, tree) = store_with_one_plugin(root.path(), sources.path());
        store.set_enabled(ID, false).unwrap();
        let version = store.version_dir(ID, &tree).unwrap();
        let main = find_named_file(&version, "main.js");
        set_installed_main_readable(&store, ID, &tree, false);
        let answer = store.approval(ID);
        set_installed_main_readable(&store, ID, &tree, true);
        assert!(matches!(answer.unwrap(), super::Approval::NotApproved));
        assert!(main.exists());
    }

    #[test]
    fn an_invalid_id_present_as_a_key_is_unknown() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let (store, _, _) = store_with_one_plugin(root.path(), sources.path());
        let mut index: serde_json::Value =
            serde_json::from_slice(&fs::read(index_file(root.path())).unwrap()).unwrap();
        let record = index["plugins"][ID].clone();
        index["plugins"]["not a valid id"] = record;
        fs::write(index_file(root.path()), index.to_string()).unwrap();
        assert!(
            store.approval("not a valid id").is_err(),
            "a key that is present is not proof of absence"
        );
    }

    #[test]
    fn an_anchor_without_its_index_key_is_unknown_not_removed() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let (store, _, _) = store_with_one_plugin(root.path(), sources.path());
        let mut index: serde_json::Value =
            serde_json::from_slice(&fs::read(index_file(root.path())).unwrap()).unwrap();
        index["plugins"].as_object_mut().unwrap().remove(ID);
        fs::write(index_file(root.path()), index.to_string()).unwrap();
        assert!(
            store.approval(ID).is_err(),
            "an interrupted install leaves its anchor before the key, which is not proof of removal"
        );
    }

    #[test]
    fn a_developer_folder_install_is_approved_by_the_registry_store() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let mut store =
            PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
                .unwrap();
        let preview = store
            .preview_developer_folder(&folder(sources.path(), "1.0.0", "dev"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        assert!(matches!(
            store.approval(ID).unwrap(),
            super::Approval::Approved { .. }
        ));
    }

    #[test]
    fn batch_names_every_developer_folder_record_and_answers_each_id() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let mut store =
            PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
                .unwrap();
        let preview = store
            .preview_developer_folder(&folder(sources.path(), "1.0.0", "dev"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        let batch = store.batch(&["com.example.absent", ID]).unwrap();
        assert_eq!(batch.developer_folders, vec![ID.to_owned()]);
        assert!(matches!(
            batch.answers[0],
            Ok(super::Approval::NotInstalled)
        ));
        assert!(matches!(
            batch.answers[1],
            Ok(super::Approval::Approved { .. })
        ));
    }

    #[test]
    fn an_approved_developer_folder_reports_its_provenance() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let mut store =
            PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
                .unwrap();
        let preview = store
            .preview_developer_folder(&folder(sources.path(), "1.0.0", "dev"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        match store.approval(ID).unwrap() {
            super::Approval::Approved { provenance, .. } => {
                assert_eq!(provenance, super::InstalledProvenance::DeveloperFolder);
            }
            other => panic!("expected an approved developer folder, got {other:?}"),
        }
    }

    #[test]
    fn a_developer_folder_record_that_also_has_a_signer_is_unknown() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let mut store =
            PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
                .unwrap();
        let preview = store
            .preview_developer_folder(&folder(sources.path(), "1.0.0", "dev"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        let mut index: serde_json::Value =
            serde_json::from_slice(&fs::read(index_file(root.path())).unwrap()).unwrap();
        let mut record: crate::grant::Record =
            serde_json::from_value(index["plugins"][ID].clone()).unwrap();
        record.signer = Some("not-a-developer-folder".into());
        let sealed = store.auth.seal_record(&record);
        freshness
            .0
            .lock()
            .unwrap()
            .insert(ID.to_owned(), sealed.mac.clone().unwrap().into_bytes());
        index["plugins"][ID] = serde_json::to_value(&sealed).unwrap();
        fs::write(index_file(root.path()), index.to_string()).unwrap();
        assert!(
            store.approval(ID).is_err(),
            "a developer-folder record with a signer matches neither provenance, so it is not proof"
        );
    }

    /// A registry install of `ID` verified at `NOW` (seconds), whose status runs until `expires`. The
    /// store's clock is `FixedClock`, so the install and the test agree on the time.
    /// The signing material of a registry release the store tests install.
    struct Release {
        signing: p256::ecdsa::SigningKey,
        key: peppy_plugin_signature::PublisherKey,
        approval: peppy_plugin_signature::registry::SignedReleaseApproval,
    }

    fn registry_store(root: &Path, freshness: &Freshness, expires: u64) -> (PluginStore, Release) {
        use p256::ecdsa::{Signature, SigningKey, signature::hazmat::PrehashSigner};
        use p256::elliptic_curve::Generate;
        use p256::pkcs8::{EncodePublicKey, LineEnding};
        use peppy_plugin_signature::PublisherKey;
        use peppy_plugin_signature::registry::{
            ReleaseApproval, ReleaseStatus, SignedReleaseApproval, SignedReleaseStatus,
        };
        use sha2::{Digest, Sha256};
        use std::io::{Cursor, Write};
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("peppy-plugin.json", options).unwrap();
        write!(
            zip,
            "{}",
            json!({
                "id": ID, "name": "Notes", "version": "1.2.3", "apiVersion": 1,
                "main": "main.js", "permissions": ["storage"], "origins": [],
                "contributes": { "views": [{ "id": "inbox", "title": "Inbox" }] }
            })
        )
        .unwrap();
        zip.start_file("main.js", options).unwrap();
        zip.write_all(b"export default {}").unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let signing = SigningKey::generate();
        let pem = signing
            .verifying_key()
            .to_public_key_pem(LineEnding::LF)
            .unwrap();
        let key = PublisherKey::from_pem(&pem).unwrap();
        let sign = |digest: [u8; 32]| {
            let signature: Signature = signing.sign_prehash(&digest).unwrap();
            base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                signature.to_der().as_bytes(),
            )
        };
        let approval = ReleaseApproval {
            plugin_id: ID.into(),
            version: "1.2.3".into(),
            archive_sha256: hex::encode(Sha256::digest(&bytes)),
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
            issued_at: NOW - 100,
            expires_at: expires,
        };
        let approval = SignedReleaseApproval {
            signature: sign(approval.digest().unwrap()),
            approval,
        };
        let status = SignedReleaseStatus {
            signature: sign(status.digest().unwrap()),
            status,
        };
        let verified = crate::registry::verify_registry_package(
            &bytes,
            &approval.approval,
            &approval,
            &status,
            &key,
            NOW,
            0,
        )
        .unwrap();
        let mut store = PluginStore::open_protected_with_clock(
            root,
            "binding-a",
            KEY,
            Box::new(freshness.clone()),
            Box::new(FixedClock),
        )
        .unwrap();
        let preview = store.preview_registry_package(verified, &key).unwrap();
        store.install(&preview.preview_id).unwrap();
        (
            store,
            Release {
                signing,
                key,
                approval,
            },
        )
    }

    /// A status of the release, signed with its key.
    fn signed_status(
        release: &Release,
        generation: u64,
        issued_at: u64,
        expires_at: u64,
    ) -> peppy_plugin_signature::registry::SignedReleaseStatus {
        use p256::ecdsa::{Signature, signature::hazmat::PrehashSigner};
        use peppy_plugin_signature::registry::{ReleaseStatus, SignedReleaseStatus};
        let approval = &release.approval.approval;
        let status = ReleaseStatus {
            serial: approval.serial,
            archive_sha256: approval.archive_sha256.clone(),
            generation,
            published: true,
            issued_at,
            expires_at,
        };
        let signature: Signature = release
            .signing
            .sign_prehash(&status.digest().unwrap())
            .unwrap();
        SignedReleaseStatus {
            signature: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                signature.to_der().as_bytes(),
            ),
            status,
        }
    }

    /// The index record of `ID`, edited by `edit` and sealed again, with its anchor moved to match.
    fn reseal_registry_record(
        root: &Path,
        store: &PluginStore,
        freshness: &Freshness,
        edit: impl FnOnce(&mut crate::grant::Record),
    ) {
        let mut index: serde_json::Value =
            serde_json::from_slice(&fs::read(index_file(root)).unwrap()).unwrap();
        let mut record: crate::grant::Record =
            serde_json::from_value(index["plugins"][ID].clone()).unwrap();
        edit(&mut record);
        let sealed = store.auth.seal_record(&record);
        let mac = sealed.mac.clone().unwrap();
        freshness
            .0
            .lock()
            .unwrap()
            .insert(ID.to_owned(), format!("registry:{mac}").into_bytes());
        index["plugins"][ID] = serde_json::to_value(&sealed).unwrap();
        fs::write(index_file(root), index.to_string()).unwrap();
    }

    #[test]
    fn a_registry_record_without_a_recorded_expiry_is_unknown() {
        let root = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let (store, _) = registry_store(root.path(), &freshness, NOW + 3_000);
        assert!(matches!(
            store.approval(ID).unwrap(),
            super::Approval::Approved {
                status_expires_at: Some(_),
                ..
            }
        ));
        reseal_registry_record(root.path(), &store, &freshness, |record| {
            record.registry.as_mut().unwrap().status_expires_at = None;
        });
        assert!(
            store.approval(ID).is_err(),
            "no evidence either way when the expiry was never recorded"
        );
    }

    #[test]
    fn a_pre_change_registry_grant_parses_seals_and_authenticates() {
        // The grant as it serialized before `status_expires_at` existed.
        let legacy = r#"{"approval":{"plugin_id":"com.example.notes","version":"1.2.3","archive_sha256":"00","archive_size":1,"source_repo_id":42,"source_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","serial":7},"signer":"s","generation":3,"revoked":false}"#;
        let grant: RegistryGrant = serde_json::from_str(legacy).unwrap();
        assert_eq!(grant.status_expires_at, None);
        assert!(
            !serde_json::to_string(&grant)
                .unwrap()
                .contains("status_expires_at"),
            "an absent expiry serializes exactly as before, so old MACs still verify"
        );
        let root = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let (store, _) = registry_store(root.path(), &freshness, NOW + 3_000);
        reseal_registry_record(root.path(), &store, &freshness, |record| {
            record.registry.as_mut().unwrap().status_expires_at = None;
        });
        let index: serde_json::Value =
            serde_json::from_slice(&fs::read(index_file(root.path())).unwrap()).unwrap();
        let record: crate::grant::Record =
            serde_json::from_value(index["plugins"][ID].clone()).unwrap();
        assert!(store.auth.record_is_authentic(&record));
    }

    #[test]
    fn an_interrupted_expiry_only_renewal_is_unknown_until_recovery_then_approved() {
        let root = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let (mut store, release) = registry_store(root.path(), &freshness, NOW + 3_000);
        // Same generation, later expiry: only the expiry raise writes a successor.
        let renewed = signed_status(&release, 3, NOW - 100, NOW + 6_000);
        FAIL_AT.with(|armed| armed.set(Some(Step::AnchorWritten)));
        assert!(store.load_registry(ID, &renewed, &release.key).is_err());
        assert!(
            store.approval(ID).is_err(),
            "the anchor moved and the index did not: unknown before recovery"
        );
        drop(store);
        let reopened = PluginStore::open_protected_with_clock(
            root.path(),
            "binding-a",
            KEY,
            Box::new(freshness.clone()),
            Box::new(FixedClock),
        )
        .unwrap();
        match reopened.approval(ID).unwrap() {
            super::Approval::Approved {
                status_expires_at, ..
            } => assert_eq!(status_expires_at, Some(NOW + 6_000)),
            other => panic!("expected the recovered later expiry, got {other:?}"),
        }
    }

    #[test]
    fn a_grant_without_an_expiry_serializes_to_the_pre_change_bytes() {
        // The bytes the grant serialized to before `status_expires_at` existed, field for field.
        let before = r#"{"approval":{"plugin_id":"com.example.notes","version":"1.2.3","archive_sha256":"00","archive_size":1,"source_repo_id":42,"source_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","serial":7},"signer":"s","generation":3,"revoked":false}"#;
        let grant: RegistryGrant = serde_json::from_str(before).unwrap();
        assert_eq!(serde_json::to_string(&grant).unwrap(), before);
    }

    /// A record sealed by the format before `status_expires_at` existed, as the store wrote it under
    /// `KEY` and binding `binding-a`. It is verified as it is, never resealed.
    #[test]
    fn a_pre_change_sealed_record_verifies_without_resealing() {
        const PRE_CHANGE: &str = r#"{"contributions":["views:inbox"],"enabled":true,"installId":"66ce0fda9c525c223b7ffb784edc1e83","installedAt":"1970-01-01T00:16:40.000Z","mac":"f01a863f71dcb119d5af297ae99361734ad158277e07d65eb16f9fcd6908e812","origins":[],"permissions":["storage"],"pluginId":"com.example.notes","recordVersion":1,"registry":{"approval":{"archive_sha256":"7f226c447ad991e70bd90e13216f00f813b21c6854ba00ed847ebb43e6fb63de","archive_size":376,"plugin_id":"com.example.notes","serial":7,"source_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","source_repo_id":42,"version":"1.2.3"},"generation":3,"revoked":false,"signer":"fafa69babda0a7efa46ef3a3e42bd72d114857953c066c38c22d5f31a240d330"},"schema":1,"treeHash":"53210d5ba0b6481c971a9187c6e185c917279e87d6bc510e94a57797086c794c","updatedAt":"1970-01-01T00:16:40.000Z","version":"1.2.3"}"#;
        let root = tempfile::tempdir().unwrap();
        let store = open(root.path());
        let record: crate::grant::Record = serde_json::from_str(PRE_CHANGE).unwrap();
        assert_eq!(record.registry.as_ref().unwrap().status_expires_at, None);
        assert!(store.auth.record_is_authentic(&record));
    }

    #[test]
    fn batch_lists_authenticated_registry_expiries_only() {
        let root = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let (store, _) = registry_store(root.path(), &freshness, NOW + 3_000);
        let batch = store.batch(&[]).unwrap();
        assert_eq!(batch.registry_expiries, vec![(ID.to_owned(), NOW + 3_000)]);
        // A record that fails authentication contributes nothing: this list schedules, never proves.
        let mut index: serde_json::Value =
            serde_json::from_slice(&fs::read(index_file(root.path())).unwrap()).unwrap();
        index["plugins"][ID]["enabled"] = json!(false);
        fs::write(index_file(root.path()), index.to_string()).unwrap();
        assert!(store.batch(&[]).unwrap().registry_expiries.is_empty());
    }

    #[test]
    fn an_empty_batch_reads_no_registry_entry() {
        let root = tempfile::tempdir().unwrap();
        let store = PluginStore::open_protected(
            root.path(),
            "binding-a",
            KEY,
            Box::new(Freshness::default()),
        )
        .unwrap();
        assert!(
            store.approvals(&[]).unwrap().is_empty(),
            "no index file is needed for no ids"
        );
    }

    /// The on-disk index file of the test binding.
    fn index_file(root: &Path) -> PathBuf {
        root.join("binding-a")
            .join(super::REGISTRY_DIR)
            .join(crate::grant::INDEX_FILE)
    }

    /// A store with one installed plugin, and the freshness it anchors to.
    fn store_with_one_plugin(root: &Path, sources: &Path) -> (PluginStore, Freshness, String) {
        let freshness = Freshness::default();
        let mut store =
            PluginStore::open_protected(root, "binding-a", KEY, Box::new(freshness.clone()))
                .unwrap();
        let preview = store
            .preview_folder(&folder(sources, "1.0.0", "old"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        (store, freshness, preview.tree_hash)
    }

    #[test]
    fn a_stale_authentic_pointer_beside_an_anchored_successor_is_unknown() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let (mut store, _, _) = store_with_one_plugin(root.path(), sources.path());
        let stale_pointer = fs::read(store.pointer_path(ID)).unwrap();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.1.0", "new"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        fs::write(store.pointer_path(ID), &stale_pointer).unwrap();
        assert!(
            store.approval(ID).is_err(),
            "a pointer naming another tree is an interrupted update, not a revocation"
        );
    }

    #[test]
    fn an_anchor_updated_before_the_index_is_unknown() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let (mut store, _, _) = store_with_one_plugin(root.path(), sources.path());
        let index_before = fs::read(index_file(root.path())).unwrap();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.1.0", "new"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        fs::write(index_file(root.path()), &index_before).unwrap();
        assert!(store.approval(ID).is_err());
    }

    #[test]
    fn a_missing_anchor_is_unknown() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let (store, freshness, _) = store_with_one_plugin(root.path(), sources.path());
        freshness.0.lock().unwrap().remove(ID);
        assert!(store.approval(ID).is_err());
    }

    #[test]
    fn a_tampered_record_is_unknown_not_unapproved() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let (store, _, _) = store_with_one_plugin(root.path(), sources.path());
        let mut index: serde_json::Value =
            serde_json::from_slice(&fs::read(index_file(root.path())).unwrap()).unwrap();
        index["plugins"][ID]["enabled"] = json!(false);
        fs::write(index_file(root.path()), index.to_string()).unwrap();
        assert!(store.approval(ID).is_err());
    }

    #[test]
    fn a_missing_index_file_is_unknown_for_an_installed_id() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let (store, _, _) = store_with_one_plugin(root.path(), sources.path());
        fs::remove_file(index_file(root.path())).unwrap();
        assert!(
            store.approval(ID).is_err(),
            "no index file is not proof of absence"
        );
    }

    #[test]
    fn an_index_without_the_key_is_not_installed() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let (store, _, _) = store_with_one_plugin(root.path(), sources.path());
        assert!(matches!(
            store.approval("com.example.absent").unwrap(),
            super::Approval::NotInstalled
        ));
        assert!(matches!(
            store.approval("not a valid plugin id").unwrap(),
            super::Approval::NotInstalled
        ));
    }

    #[cfg(unix)]
    #[test]
    fn approvals_reads_the_index_once_and_keeps_each_answer_separate() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let mut store = PluginStore::open_protected(
            root.path(),
            "binding-a",
            KEY,
            Box::new(Freshness::default()),
        )
        .unwrap();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "body"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        set_installed_main_readable(&store, ID, &preview.tree_hash, false);
        super::INDEX_READS.with(|reads| reads.set(0));
        let answers = store.approvals(&[ID, "com.example.absent", ID]);
        let reads = super::INDEX_READS.with(|reads| reads.get());
        set_installed_main_readable(&store, ID, &preview.tree_hash, true);
        let answers = answers.unwrap();
        assert_eq!(reads, 1, "one index read for every plugin in the batch");
        assert!(answers[0].is_err());
        assert!(matches!(
            answers[1].as_ref().unwrap(),
            super::Approval::NotInstalled
        ));
        assert!(answers[2].is_err());
    }

    #[test]
    fn protected_write_before_index_failure_leaves_old_record_unapproved() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let open = || {
            PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
                .unwrap()
        };
        let mut store = open();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "old"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        let mut record = store.read_index().unwrap().plugins[ID].clone();
        record.enabled = false;
        record.record_version += 1;
        store
            .anchor_record(ID, &store.auth.seal_record(&record))
            .unwrap();
        drop(store);
        let reopened = open();
        assert!(!reopened.list().unwrap()[0].approved);
        assert!(reopened.load(ID).is_err());
    }

    #[test]
    fn staged_successor_without_anchor_change_keeps_old_record() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let open = || {
            PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
                .unwrap()
        };
        let mut store = open();
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "old"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        let mut record = store.read_index().unwrap().plugins[ID].clone();
        record.enabled = false;
        record.record_version += 1;
        store
            .stage_successor(ID, Some(store.auth.seal_record(&record)))
            .unwrap();
        drop(store);
        let reopened = open();
        let entry = &reopened.list().unwrap()[0];
        assert!(entry.approved && entry.enabled);
    }

    #[test]
    fn authenticated_revision_overflow_returns_an_error() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let mut store = open(root.path());
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "old"))
            .unwrap();
        store.install(&preview.preview_id).unwrap();
        let mut index = store.read_index().unwrap();
        let record = index.plugins.get_mut(ID).unwrap();
        record.record_version = u64::MAX;
        *record = store.auth.seal_record(record);
        store.write_index(&index).unwrap();
        assert!(store.set_enabled(ID, false).is_err());
    }
}
