//! Atomic install and update, removal, and crash recovery of the on-disk state.

use super::*;

impl PluginStore {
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

    pub(super) fn install_internal(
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

    /// Stages the package, moves it into place, writes the record and switches the pointer.
    /// Each step is a checkpoint, so the commit tests can fail it at that exact point.
    pub(super) fn commit(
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

    pub(super) fn place_version(&self, work: &Path, id: &str, tree_hash: &str) -> Result<()> {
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
    pub(super) fn write_guard(&self) -> Result<BindingLock> {
        let lock = lock_exclusive(&self.binding_dir())?;
        if !self.recover_locked()? {
            return Err(PackageError::NotApproved);
        }
        Ok(lock)
    }

    /// Runs under the exclusive lock. Clears staging, removes temporary files, rolls a verified
    /// record forward to its pointer, drops orphaned plugin folders and unreferenced versions.
    pub(super) fn recover_locked(&self) -> Result<bool> {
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

    pub(super) fn stage_successor(&self, id: &str, record: Option<Record>) -> Result<()> {
        self.stage_successor_change(id, record, None)
    }

    pub(super) fn stage_successor_change(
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

    pub(super) fn clear_successor(&self) -> Result<()> {
        if self.freshness.is_some() {
            match fs::remove_file(self.registry_dir().join(JOURNAL_FILE)) {
                Ok(()) => sync_dir(&self.registry_dir())?,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    pub(super) fn recover_successor(&self) -> Result<bool> {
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

    pub(super) fn recover_plugin(&self, id: &str, record: &Record) -> Result<()> {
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

    pub(super) fn validated_install(&self, id: &str, record: &Record) -> Result<ValidatedPackage> {
        if !self.is_approved(id, record) {
            return Err(PackageError::NotApproved);
        }
        self.validated_tree(id, record)
    }

    pub(super) fn validated_tree(&self, id: &str, record: &Record) -> Result<ValidatedPackage> {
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
}

pub(super) fn write_package_files(dir: &Path, files: &[PackageFile]) -> Result<()> {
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
pub(super) fn children(dir: &Path) -> Result<Vec<PathBuf>> {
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
pub(super) fn child_folders(binding_dir: &Path) -> Result<Vec<PathBuf>> {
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
pub(super) fn remove_temporaries(dir: &Path) -> Result<()> {
    for path in children(dir)? {
        let name = file_name(&path);
        if name.starts_with('.') && name.ends_with(".tmp") && path.is_file() {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

pub(super) fn remove_path(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub(super) fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(super) fn refuse_downgrade(candidate: &str, installed: &str) -> Result<()> {
    match (Version::parse(candidate), Version::parse(installed)) {
        (Ok(new), Ok(old)) if new < old => Err(PackageError::Downgrade {
            candidate: candidate.to_string(),
            installed: installed.to_string(),
        }),
        _ => Ok(()),
    }
}

pub(super) fn random_name() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
