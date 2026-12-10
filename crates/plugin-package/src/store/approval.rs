//! Approval answers: whether an installed plugin is approved, with its signer and provenance.

use super::*;

impl PluginStore {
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
        let _lock = lock_shared(&self.binding_dir())?;
        let index = self.read_index_strict()?;
        Ok(ids.iter().map(|id| self.approval_in(&index, id)).collect())
    }

    /// `approvals` plus the registry status expiries, from one strict index read. A missing or
    /// unreadable index is an error for every id, as it is for `approval`.
    pub fn batch(&self, ids: &[&str]) -> Result<RegistryBatch> {
        let _lock = lock_shared(&self.binding_dir())?;
        let index = self.read_index_strict()?;
        let answers = ids.iter().map(|id| self.approval_in(&index, id)).collect();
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
    pub(super) fn approval_in(&self, index: &Index, id: &str) -> Result<Approval> {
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
    pub(super) fn absent_key_answer(&self, id: &str) -> Result<Approval> {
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

    /// Whether the record authenticates and the pointer names its version.
    pub(super) fn is_approved(&self, id: &str, record: &Record) -> bool {
        record.plugin_id == id
            && self.auth.record_is_authentic(record)
            && self.is_fresh(id, record)
            && self.pointer_tree(id).as_deref() == Some(record.tree_hash.as_str())
    }

    pub(super) fn registry_record_is_authentic(&self, id: &str, record: &Record) -> bool {
        self.freshness.is_some()
            && record.registry.is_some()
            && record.plugin_id == id
            && self.auth.record_is_authentic(record)
            && self.is_fresh(id, record)
    }

    /// The recorded expiry of a registry record that authenticates the way the strict lookup does: its
    /// MAC, its protected anchor and its pointer agree, and it is enabled and not revoked. No tree
    /// validation; the answer only schedules a recheck.
    pub(super) fn schedulable_expiry(&self, id: &str, record: &Record) -> Option<u64> {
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

    /// The record and manifest of a plugin that is approved right now. The installed files must
    /// also hash to the approved tree: an edited file is not approved, whatever the registry says.
    pub(super) fn approved_install(
        &self,
        id: &str,
        index: &Index,
    ) -> Option<(Record, PluginManifest)> {
        let record = index.plugins.get(id)?;
        let package = self.validated_install(id, record).ok()?;
        Some((record.clone(), package.manifest))
    }

    /// The summary of one registry record, built from the record already read from the index.
    pub(super) fn describe(&self, id: &str, record: &Record) -> Option<InstalledEntry> {
        check_plugin_id(id).ok()?;
        match self.validated_install(id, record) {
            Ok(package) => {
                let icon = icon_data_url(&package);
                Some(entry_of(record, package.manifest, icon, true))
            }
            Err(_) => Some(entry_of(record, placeholder_manifest(id), None, false)),
        }
    }
}

/// The error for a registry entry that is authenticated but cannot be read back.
pub(super) fn unreadable_entry() -> PackageError {
    PackageError::Storage(std::io::Error::other(
        "the registry entry could not be read",
    ))
}

/// A signed installation: a signer and archive digest, and not a developer folder.
pub(super) fn is_signed_shape(record: &Record) -> bool {
    record.signer.is_some()
        && record.archive_digest.is_some()
        && record.developer_folder != Some(true)
}

/// An unsigned developer folder without a link. The official id is never a developer folder.
pub(super) fn is_developer_folder_shape(record: &Record) -> bool {
    record.plugin_id != OFFICIAL_WHATSAPP_PLUGIN_ID
        && record.developer_folder == Some(true)
        && record.signer.is_none()
        && record.archive_digest.is_none()
        && record.link.is_none()
}

/// Provenance of an authenticated record. Callers must authenticate it first.
pub(super) fn provenance_of(record: &Record) -> InstalledProvenance {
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

pub(super) fn entry_of(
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
