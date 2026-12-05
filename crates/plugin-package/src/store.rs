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
    BindingLock, Step, checkpoint, lock_exclusive, lock_shared, write_json_atomic,
};
use crate::error::{PackageError, Result, invalid};
use crate::grant::{
    Authenticator, Grant, INDEX_FILE, Index, POINTER_FILE, Pointer, Record, is_tree_hash,
    parse_index, permission_delta,
};
use crate::limits::{MAX_ICON_BYTES, MAX_PACKED_BYTES, MAX_PENDING_PREVIEWS, PREVIEW_TTL_MILLIS};
use crate::package::{
    MANIFEST_FILE, PackageFile, ValidatedPackage, data_url, icon_data_url, validate_files,
};
use crate::read::{read_folder, read_zip};
use peppy_plugin_api::{
    InstallCurrent, InstallKind, InstallPreview, InstallWarning, Permission, PluginManifest,
    validate_manifest,
};
use semver::Version;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

const STAGING_DIR: &str = ".staging";
const REGISTRY_DIR: &str = ".registry";
const VERSIONS_DIR: &str = "versions";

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
    /// The installed tree hash when the preview was made, or `None` for a new plugin.
    baseline: Option<String>,
    expires_at: u64,
    sequence: u64,
}

/// Plugin packages of one binding under one root directory.
///
/// Previews live in memory only: each is single use, expires ten minutes after creation, and is
/// refused if the installed version has changed since it was made.
pub struct PluginStore {
    root: PathBuf,
    binding: String,
    auth: Authenticator,
    clock: Box<dyn Clock>,
    previews: HashMap<String, PendingPreview>,
    next_sequence: u64,
}

impl PluginStore {
    /// Opens the store for `binding` under `root`, completing any interrupted commit first.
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
        check_binding(binding)?;
        let store = Self {
            root: root.as_ref().to_path_buf(),
            binding: binding.to_string(),
            auth: Authenticator::new(grant_key, binding),
            clock,
            previews: HashMap::new(),
            next_sequence: 0,
        };
        if store.binding_dir().is_dir() {
            let _lock = store.write_guard()?;
        }
        Ok(store)
    }

    /// Reads and checks a package folder and returns a single-use preview.
    pub fn preview_folder(&mut self, folder: &Path) -> Result<InstallPreview> {
        let package = validate_files(read_folder(folder)?)?;
        self.stage_preview(package)
    }

    /// Reads and checks a ZIP package file and returns a single-use preview.
    pub fn preview_zip(&mut self, archive: &Path) -> Result<InstallPreview> {
        let mut bytes = Vec::new();
        File::open(archive)?
            .take(MAX_PACKED_BYTES + 1)
            .read_to_end(&mut bytes)?;
        self.preview_zip_bytes(&bytes)
    }

    /// Checks ZIP bytes and returns a single-use preview.
    pub fn preview_zip_bytes(&mut self, bytes: &[u8]) -> Result<InstallPreview> {
        let package = validate_files(read_zip(bytes)?)?;
        self.stage_preview(package)
    }

    /// Installs the package a preview describes. The preview id is consumed whether or not the
    /// install succeeds. A preview whose installed baseline has changed is refused with
    /// `plugin-preview-expired`. Reinstalling an identical tree is a no-op; a lower version is
    /// refused.
    pub fn install(&mut self, preview_id: &str) -> Result<InstalledEntry> {
        let now = self.clock.now_millis();
        self.purge_expired(now);
        let pending = self
            .previews
            .remove(preview_id)
            .ok_or(PackageError::PreviewExpired)?;
        let PendingPreview {
            package, baseline, ..
        } = pending;
        let id = package.manifest.id.clone();
        check_plugin_id(&id)?;

        let _lock = self.write_guard()?;
        let mut index = self.read_index()?;
        let installed = self.approved_install(&id, &index);
        let installed_tree = installed
            .as_ref()
            .map(|(record, _)| record.tree_hash.clone());
        if installed_tree != baseline {
            return Err(PackageError::PreviewExpired);
        }
        if let Some((record, manifest)) = &installed {
            if record.tree_hash == package.tree_hash {
                return Ok(entry_of(
                    record,
                    manifest.clone(),
                    icon_data_url(&package),
                    true,
                ));
            }
            refuse_downgrade(&package.manifest.version, &manifest.version)?;
        }

        let stamp = iso_utc(now);
        let (enabled, installed_at) = match &installed {
            Some((record, _)) => (record.enabled, record.installed_at.clone()),
            None => (true, stamp.clone()),
        };
        let record_version = index
            .plugins
            .get(&id)
            .map_or(1, |record| record.record_version + 1);
        let record = Record::approve(
            &package.manifest,
            &package.tree_hash,
            enabled,
            installed_at,
            stamp,
            record_version,
        );
        let entry = entry_of(
            &record,
            package.manifest.clone(),
            icon_data_url(&package),
            true,
        );
        let committed = self.commit(&package, &record, &mut index);
        // Success removes superseded versions; failure completes or discards the partial commit.
        let _ = self.recover_locked();
        committed?;
        Ok(entry)
    }

    /// Every installed plugin of this binding, sorted by id. Entries whose folders are unreadable
    /// are left out; an entry that fails authentication is listed with `approved` set to `false`.
    pub fn list(&self) -> Result<Vec<InstalledEntry>> {
        let _lock = lock_shared(&self.binding_dir())?;
        let index = self.read_index()?;
        Ok(index
            .plugins
            .iter()
            .filter_map(|(id, record)| self.describe(id, record))
            .collect())
    }

    /// The installed files of one approved plugin, verified against the approved tree hash.
    pub fn load(&self, id: &str) -> Result<InstalledPlugin> {
        check_plugin_id(id)?;
        let _lock = lock_shared(&self.binding_dir())?;
        let index = self.read_index()?;
        let record = index.plugins.get(id).ok_or(PackageError::NotFound)?;
        if !self.is_approved(id, record) {
            return Err(PackageError::NotApproved);
        }
        let dir = self
            .version_dir(id, &record.tree_hash)
            .ok_or(PackageError::NotApproved)?;
        let package = validate_files(read_folder(&dir)?)?;
        if package.manifest.id != id
            || package.tree_hash != record.tree_hash
            || Grant::of(&package.manifest) != record.grant()
        {
            return Err(PackageError::TreeHashMismatch);
        }
        Ok(InstalledPlugin {
            manifest: package.manifest,
            files: package.files,
            tree_hash: package.tree_hash,
        })
    }

    /// Turns a plugin on or off without touching its files or grants.
    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        check_plugin_id(id)?;
        let _lock = self.write_guard()?;
        let mut index = self.read_index()?;
        let mut record = index.plugins.get(id).ok_or(PackageError::NotFound)?.clone();
        if self.approved_install(id, &index).is_none() {
            return Err(PackageError::NotApproved);
        }
        record.enabled = enabled;
        record.record_version += 1;
        index
            .plugins
            .insert(id.to_string(), self.auth.seal_record(&record));
        self.write_index(&index)
    }

    /// Deletes the plugin's folder, including its storage file, and its registry entry, and
    /// invalidates its pending previews. The host deletes the plugin's secure-store key.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        check_plugin_id(id)?;
        let _lock = self.write_guard()?;
        let mut index = self.read_index()?;
        if index.plugins.remove(id).is_none() {
            return Err(PackageError::NotFound);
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
        Ok(())
    }

    fn stage_preview(&mut self, package: ValidatedPackage) -> Result<InstallPreview> {
        let now = self.clock.now_millis();
        self.purge_expired(now);
        let id = package.manifest.id.clone();
        check_plugin_id(&id)?;
        let index = self.snapshot()?;
        let installed = self.approved_install(&id, &index);
        let baseline = installed
            .as_ref()
            .map(|(record, _)| record.tree_hash.clone());
        let kind = match &installed {
            None => InstallKind::New,
            Some((record, _)) if record.tree_hash == package.tree_hash => InstallKind::Same,
            Some((_, manifest)) => {
                refuse_downgrade(&package.manifest.version, &manifest.version)?;
                InstallKind::Update
            }
        };
        let candidate = Grant::of(&package.manifest);
        let previous = installed.as_ref().map(|(record, _)| record.grant());
        let (added, removed) = permission_delta(previous.as_ref(), &candidate);
        let requires_approval = match kind {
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
            warnings: warnings_for(&package.manifest),
        };
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        self.previews.insert(
            preview_id,
            PendingPreview {
                package,
                baseline,
                expires_at: now + PREVIEW_TTL_MILLIS,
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
    fn commit(&self, package: &ValidatedPackage, record: &Record, index: &mut Index) -> Result<()> {
        let id = package.manifest.id.as_str();
        let work = self.staging_dir().join(random_name());
        write_package_files(&work, &package.files)?;
        checkpoint(Step::Staged)?;
        self.place_version(&work, id, &package.tree_hash)?;
        checkpoint(Step::VersionPlaced)?;
        index
            .plugins
            .insert(id.to_string(), self.auth.seal_record(record));
        self.write_index(index)?;
        checkpoint(Step::RecordWritten)?;
        write_json_atomic(
            &self.pointer_path(id),
            &self.auth.seal_pointer(id, &package.tree_hash),
        )?;
        checkpoint(Step::PointerSwitched)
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
        self.recover_locked()?;
        Ok(lock)
    }

    /// Runs under the exclusive lock. Clears staging, removes temporary files, rolls a verified
    /// record forward to its pointer, drops orphaned plugin folders and unreferenced versions.
    fn recover_locked(&self) -> Result<()> {
        let index = self.read_index()?;
        remove_temporaries(&self.registry_dir())?;
        for path in children(&self.staging_dir())? {
            remove_path(&path)?;
        }
        for dir in child_folders(&self.binding_dir())? {
            let id = file_name(&dir);
            match index.plugins.get(&id) {
                Some(record) => self.recover_plugin(&id, record)?,
                None => fs::remove_dir_all(&dir)?,
            }
        }
        Ok(())
    }

    fn recover_plugin(&self, id: &str, record: &Record) -> Result<()> {
        let mut keep = Vec::new();
        if record.plugin_id == id && self.auth.record_is_authentic(record) {
            let target = record.tree_hash.as_str();
            let pointed = self.pointer_tree(id);
            let version_ready = self.version_dir(id, target).is_some_and(|dir| dir.is_dir());
            if pointed.as_deref() != Some(target) && version_ready {
                write_json_atomic(&self.pointer_path(id), &self.auth.seal_pointer(id, target))?;
            }
            keep.push(record.tree_hash.clone());
        } else if let Some(tree) = self.pointer_tree(id) {
            keep.push(tree);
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
        let path = self.index_path();
        match fs::read(&path) {
            Ok(bytes) => parse_index(&bytes, &path),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Index::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn write_index(&self, index: &Index) -> Result<()> {
        fs::create_dir_all(self.registry_dir())?;
        write_json_atomic(&self.index_path(), index)
    }

    /// The registry read under a shared lock.
    fn snapshot(&self) -> Result<Index> {
        let _lock = lock_shared(&self.binding_dir())?;
        self.read_index()
    }

    /// The tree hash the pointer names, when the pointer authenticates for this plugin.
    fn pointer_tree(&self, id: &str) -> Option<String> {
        let bytes = fs::read(self.pointer_path(id)).ok()?;
        let pointer: Pointer = serde_json::from_slice(&bytes).ok()?;
        (pointer.plugin_id == id && self.auth.pointer_is_authentic(&pointer))
            .then_some(pointer.tree_hash)
    }

    /// Whether the record authenticates and the pointer names its version.
    fn is_approved(&self, id: &str, record: &Record) -> bool {
        record.plugin_id == id
            && self.auth.record_is_authentic(record)
            && self.pointer_tree(id).as_deref() == Some(record.tree_hash.as_str())
    }

    fn is_grant_approved(&self, id: &str, record: &Record, manifest: &PluginManifest) -> bool {
        self.is_approved(id, record) && manifest.id == id && Grant::of(manifest) == record.grant()
    }

    /// The record and manifest of a plugin that is approved right now. The installed files must
    /// also hash to the approved tree: an edited file is not approved, whatever the registry says.
    fn approved_install(&self, id: &str, index: &Index) -> Option<(Record, PluginManifest)> {
        let record = index.plugins.get(id)?;
        let dir = self.version_dir(id, &record.tree_hash)?;
        let manifest = read_manifest(&dir).ok()?;
        (self.is_grant_approved(id, record, &manifest) && installed_tree_matches(&dir, record))
            .then(|| (record.clone(), manifest))
    }

    /// The summary of one registry record, built from the record already read from the index.
    fn describe(&self, id: &str, record: &Record) -> Option<InstalledEntry> {
        check_plugin_id(id).ok()?;
        let dir = self.version_dir(id, &record.tree_hash)?;
        let manifest = read_manifest(&dir).ok()?;
        let approved =
            self.is_grant_approved(id, record, &manifest) && installed_tree_matches(&dir, record);
        let icon = icon_url(&dir, &manifest);
        Some(entry_of(record, manifest, icon, approved))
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
    fn version_dir(&self, id: &str, tree_hash: &str) -> Option<PathBuf> {
        is_tree_hash(tree_hash).then(|| self.versions_dir(id).join(tree_hash))
    }

    fn pointer_path(&self, id: &str) -> PathBuf {
        self.plugin_dir(id).join(POINTER_FILE)
    }
}

fn entry_of(
    record: &Record,
    manifest: PluginManifest,
    icon_data_url: Option<String>,
    approved: bool,
) -> InstalledEntry {
    InstalledEntry {
        manifest,
        enabled: record.enabled,
        tree_hash: record.tree_hash.clone(),
        installed_at: record.installed_at.clone(),
        updated_at: record.updated_at.clone(),
        icon_data_url,
        approved,
    }
}

fn read_manifest(package_dir: &Path) -> Result<PluginManifest> {
    let bytes = fs::read(package_dir.join(MANIFEST_FILE))?;
    let manifest: PluginManifest = serde_json::from_slice(&bytes)
        .map_err(|error| PackageError::CorruptRegistry(format!("installed manifest: {error}")))?;
    validate_manifest(&manifest).map_err(PackageError::CorruptRegistry)?;
    Ok(manifest)
}

/// The icon of an installed plugin as a `data:` URL, read with the same size limit as a package.
fn icon_url(dir: &Path, manifest: &PluginManifest) -> Option<String> {
    let icon = manifest.icon.as_ref()?;
    let mut bytes = Vec::new();
    File::open(dir.join(icon))
        .ok()?
        .take(MAX_ICON_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_ICON_BYTES {
        return None;
    }
    data_url(&bytes)
}

fn write_package_files(dir: &Path, files: &[PackageFile]) -> Result<()> {
    fs::create_dir_all(dir)?;
    for file in files {
        let target = dir.join(&file.path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, &file.bytes)?;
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

/// Whether the installed files of one version still hash to the tree the registry approved.
fn installed_tree_matches(dir: &Path, record: &Record) -> bool {
    read_folder(dir)
        .ok()
        .and_then(|files| validate_files(files).ok())
        .is_some_and(|package| package.tree_hash == record.tree_hash)
}

#[cfg(test)]
mod commit_tests {
    use super::PluginStore;
    use crate::clock::Clock;
    use crate::commit::{FAIL_AT, Step};
    use serde_json::json;
    use std::fs;
    use std::path::{Path, PathBuf};

    const KEY: [u8; 32] = [9; 32];
    const ID: &str = "com.example.notes";

    struct FixedClock;

    impl Clock for FixedClock {
        fn now_millis(&self) -> u64 {
            1_000_000
        }
    }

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
                Step::RecordWritten | Step::PointerSwitched => &new.tree_hash,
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
}
