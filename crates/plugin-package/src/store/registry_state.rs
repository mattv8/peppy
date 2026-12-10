//! The index and registry state: listing, loading, enabling, links and anchored records.

use super::*;

impl PluginStore {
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

    pub(super) fn load_inner(
        &self,
        id: &str,
        provenance: LoadProvenance,
    ) -> Result<InstalledPlugin> {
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

    pub(super) fn change_link(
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

    pub(super) fn commit_record(&self, id: &str, record: &Record, index: &mut Index) -> Result<()> {
        self.write_record_successor(id, record, index, None, || Ok(()))
    }

    pub(super) fn write_record_successor(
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
        before_write();
        self.write_record_successor(id, &record, &mut index, None, || Ok(()))
    }

    pub(super) fn read_index(&self) -> Result<Index> {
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
    pub(super) fn read_index_strict(&self) -> Result<Index> {
        #[cfg(test)]
        INDEX_READS.with(|reads| reads.set(reads.get() + 1));
        let bytes = open_dir_chain(&self.root, &[&self.binding, REGISTRY_DIR])
            .map_err(PackageError::from)
            .and_then(|dir| read_bounded_entry(&dir, INDEX_FILE, MAX_INDEX_BYTES))?;
        parse_index(&bytes, &self.index_path())
    }

    pub(super) fn read_registry_entry(
        &self,
        name: &str,
        max_bytes: u64,
    ) -> Result<Option<Vec<u8>>> {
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

    pub(super) fn write_index(&self, index: &Index) -> Result<()> {
        fs::create_dir_all(self.registry_dir())?;
        write_json_atomic(&self.index_path(), index)
    }

    /// The tree hash the pointer names, when the pointer authenticates for this plugin.
    pub(super) fn pointer_tree(&self, id: &str) -> Option<String> {
        check_plugin_id(id).ok()?;
        let dir = open_dir_chain(&self.root, &[&self.binding, id]).ok()?;
        let bytes = read_bounded_entry(&dir, POINTER_FILE, MAX_POINTER_BYTES).ok()?;
        let pointer: Pointer = serde_json::from_slice(&bytes).ok()?;
        (pointer.plugin_id == id && self.auth.pointer_is_authentic(&pointer))
            .then_some(pointer.tree_hash)
    }

    /// The tree hash the pointer names. A missing or unreadable-as-pointer file is `None`; any
    /// other read failure is an error.
    pub(super) fn pointer_tree_checked(&self, id: &str) -> Result<Option<String>> {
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

    pub(super) fn is_fresh(&self, id: &str, record: &Record) -> bool {
        let Some(freshness) = &self.freshness else {
            return record.registry.is_none();
        };
        let Some(anchor) = record_anchor(record) else {
            return false;
        };
        matches!(freshness.get(id), Ok(Some(value)) if value == anchor)
    }

    pub(super) fn anchor_record(&self, id: &str, record: &Record) -> Result<()> {
        if let Some(freshness) = &self.freshness {
            let anchor = record_anchor(record).ok_or(PackageError::NotApproved)?;
            freshness.set(id, &anchor)?;
        }
        Ok(())
    }
}

pub(super) const REGISTRY_ANCHOR_PREFIX: &[u8] = b"registry:";

pub(super) const REGISTRY_TOMBSTONE_PREFIX: &[u8] = b"registry:removed:";

pub(super) fn has_registry_anchor(anchor: Option<&[u8]>) -> bool {
    anchor.is_some_and(|value| value.starts_with(REGISTRY_ANCHOR_PREFIX))
}

pub(super) fn record_anchor(record: &Record) -> Option<Vec<u8>> {
    let mac = record.mac.as_deref()?.as_bytes();
    if record.registry.is_some() {
        Some([REGISTRY_ANCHOR_PREFIX, mac].concat())
    } else {
        Some(mac.to_vec())
    }
}

/// `incoming` with the longer of its own expiry and the authenticated current grant's, when both name the
/// same release (approval, archive and identity). Any other grant is returned unchanged.
pub(super) fn carry_same_release_expiry(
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

pub(super) fn registry_tombstone(grant: &RegistryGrant) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(grant).map_err(|_| invalid("invalid registry removal"))?;
    Ok([REGISTRY_TOMBSTONE_PREFIX, &payload].concat())
}

pub(super) fn read_registry_tombstone(anchor: &[u8]) -> Result<RegistryGrant> {
    let bytes = anchor
        .strip_prefix(REGISTRY_TOMBSTONE_PREFIX)
        .ok_or(PackageError::NotApproved)?;
    serde_json::from_slice(bytes).map_err(|_| PackageError::NotApproved)
}

pub(super) fn check_registry_successor(
    previous: &RegistryGrant,
    next: &RegistryGrant,
) -> Result<()> {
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

pub(super) fn canonical_link(link: PluginLink) -> Result<PluginLink> {
    Ok(PluginLink {
        url: parse_github_link(&link.url)?.canonical(),
        check_updates: link.check_updates,
    })
}
