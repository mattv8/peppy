//! Previews: staging an archive or folder, the pending preview, expiry and eviction.

use super::*;

impl PluginStore {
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

    /// Returns the original, unexpired preview without consuming it.
    pub fn pending_preview(&self, preview_id: &str) -> Result<InstallPreview> {
        self.previews
            .get(preview_id)
            .filter(|pending| pending.expires_at > self.clock.now_millis())
            .map(|pending| pending.preview.clone())
            .ok_or(PackageError::PreviewExpired)
    }

    pub(super) fn stage_preview(
        &mut self,
        package: ValidatedPackage,
        signature: Option<VerifiedSignature>,
        developer_folder: bool,
        local_signed: bool,
    ) -> Result<InstallPreview> {
        self.stage_preview_inner(package, signature, developer_folder, local_signed, None)
    }

    pub(super) fn stage_preview_inner(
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
        if id == OFFICIAL_WHATSAPP_PLUGIN_ID && signature.is_none() {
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
                let expires_at = now
                    .saturating_add(PREVIEW_TTL_MILLIS)
                    .min(window.end.saturating_mul(1000));
                (Some(registry), Some(window), expires_at)
            }
            None => {
                if has_registry_anchor(baseline.anchor.as_deref())
                    || prior.is_some_and(|record| record.registry.is_some())
                {
                    return Err(PackageError::NotApproved);
                }
                (None, None, now.saturating_add(PREVIEW_TTL_MILLIS))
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

    pub(super) fn purge_expired(&mut self, now: u64) {
        self.previews.retain(|_, pending| pending.expires_at > now);
    }

    pub(super) fn evict_overflow(&mut self) {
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

    pub(super) fn preview_baseline(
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

    pub(super) fn authenticated_baseline_record<'a>(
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

    pub(super) fn baseline_is_fresh(&self, record: &Record, anchor: Option<&[u8]>) -> bool {
        if self.freshness.is_none() {
            return record.registry.is_none();
        }
        anchor.is_some() && record_anchor(record).as_deref() == anchor
    }
}

pub(super) fn placeholder_manifest(id: &str) -> PluginManifest {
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

pub(super) fn warnings_for(manifest: &PluginManifest) -> Vec<InstallWarning> {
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

pub(super) fn new_preview_id() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}
