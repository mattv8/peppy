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

mod approval;
mod commit_flow;
mod preview;
mod registry_state;
#[cfg(test)]
mod tests;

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
use crate::signed::{OFFICIAL_WHATSAPP_PLUGIN_ID, verify_signed_package};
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

pub(super) const STAGING_DIR: &str = ".staging";
pub(super) const REGISTRY_DIR: &str = ".registry";
pub(super) const VERSIONS_DIR: &str = "versions";

#[cfg(test)]
thread_local! {
    /// Registry index reads made on this thread, so tests can count what a batch read costs.
    pub(crate) static INDEX_READS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
pub(super) const JOURNAL_FILE: &str = "successor.json";
// An index can contain many grants; individual pointer and journal records are much smaller.
pub(super) const MAX_INDEX_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const MAX_POINTER_BYTES: u64 = 16 * 1024;
pub(super) const MAX_JOURNAL_BYTES: u64 = 1024 * 1024;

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

/// Approval answers and registry status expiries from the same index read.
#[derive(Debug, Default)]
pub struct RegistryBatch {
    /// One answer per requested id, in order.
    pub answers: Vec<Result<Approval>>,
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

use approval::*;
use commit_flow::*;
use preview::*;
use registry_state::*;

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

    pub(super) fn open_inner(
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

    pub(super) fn binding_dir(&self) -> PathBuf {
        self.root.join(&self.binding)
    }

    pub(super) fn registry_dir(&self) -> PathBuf {
        self.binding_dir().join(REGISTRY_DIR)
    }

    pub(super) fn index_path(&self) -> PathBuf {
        self.registry_dir().join(INDEX_FILE)
    }

    pub(super) fn staging_dir(&self) -> PathBuf {
        self.binding_dir().join(STAGING_DIR)
    }

    pub(super) fn plugin_dir(&self, id: &str) -> PathBuf {
        self.binding_dir().join(id)
    }

    pub(super) fn versions_dir(&self, id: &str) -> PathBuf {
        self.plugin_dir(id).join(VERSIONS_DIR)
    }

    /// The version folder for `tree_hash`. Only a well-formed tree hash names a folder.
    #[cfg(test)]
    pub(super) fn version_dir(&self, id: &str, tree_hash: &str) -> Option<PathBuf> {
        is_tree_hash(tree_hash).then(|| self.versions_dir(id).join(tree_hash))
    }

    pub(super) fn pointer_path(&self, id: &str) -> PathBuf {
        self.plugin_dir(id).join(POINTER_FILE)
    }
}

/// Plugin ids are reverse-DNS labels, so they can never hold a separator or `..`.
pub(super) fn check_plugin_id(id: &str) -> Result<()> {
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

pub(super) fn check_binding(binding: &str) -> Result<()> {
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
