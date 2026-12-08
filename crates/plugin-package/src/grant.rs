//! Registry records and the current-version pointer, each authenticated with HMAC-SHA256.
//!
//! A MAC covers the binding, the record's own JSON (its plugin id, version, tree hash, grants,
//! enabled state and record version) and the domain. A record moved to another plugin or binding,
//! or edited on disk, fails verification and is never approved.

use crate::error::{PackageError, Result};
use hmac::{Hmac, KeyInit, Mac};
use peppy_plugin_api::{Contributions, Permission, PermissionDelta, PluginManifest};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::BTreeMap;

pub const SCHEMA_VERSION: u32 = 1;
pub const INDEX_FILE: &str = "index.json";
pub const POINTER_FILE: &str = "current.json";

const RECORD_DOMAIN: &[u8] = b"peppy.plugins.record.v1\0";
const POINTER_DOMAIN: &[u8] = b"peppy.plugins.pointer.v1\0";
const JOURNAL_DOMAIN: &[u8] = b"peppy.plugins.journal.v1\0";

type HmacSha256 = Hmac<Sha256>;

/// What the person approved for one plugin: its permissions, origins and contribution keys.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Grant {
    pub permissions: Vec<Permission>,
    pub origins: Vec<String>,
    /// Sorted `<kind>:<id>` keys. Tabs also have `conversationTabs:<id>:networks:<ids>`,
    /// with sorted comma-separated ids, or `*` when unrestricted.
    pub contributions: Vec<String>,
}

impl Grant {
    pub fn of(manifest: &PluginManifest) -> Self {
        Self {
            permissions: manifest.permissions.clone(),
            origins: manifest.origins.clone(),
            contributions: contribution_keys(&manifest.contributes),
        }
    }
}

/// One installed plugin as the registry records it. `mac` is `None` for legacy or unsealed records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Record {
    pub schema: u32,
    pub plugin_id: String,
    pub version: String,
    pub tree_hash: String,
    pub permissions: Vec<Permission>,
    pub origins: Vec<String>,
    pub contributions: Vec<String>,
    pub enabled: bool,
    pub installed_at: String,
    pub updated_at: String,
    pub record_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<crate::link::PluginLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub developer_folder: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) registry: Option<crate::registry::RegistryGrant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
}

impl Record {
    /// An unsealed record for an approved manifest. Seal it before writing.
    pub fn approve(
        manifest: &PluginManifest,
        tree_hash: &str,
        enabled: bool,
        installed_at: String,
        updated_at: String,
        record_version: u64,
    ) -> Self {
        let grant = Grant::of(manifest);
        Self {
            schema: SCHEMA_VERSION,
            plugin_id: manifest.id.clone(),
            version: manifest.version.clone(),
            tree_hash: tree_hash.to_string(),
            permissions: grant.permissions,
            origins: grant.origins,
            contributions: grant.contributions,
            enabled,
            installed_at,
            updated_at,
            record_version,
            install_id: None,
            link: None,
            signer: None,
            archive_digest: None,
            developer_folder: None,
            registry: None,
            mac: None,
        }
    }

    pub fn grant(&self) -> Grant {
        Grant {
            permissions: self.permissions.clone(),
            origins: self.origins.clone(),
            contributions: self.contributions.clone(),
        }
    }

    fn unsigned(&self) -> Self {
        Self {
            mac: None,
            ..self.clone()
        }
    }
}

/// The authenticated pointer to a plugin's installed version folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pointer {
    pub schema: u32,
    pub plugin_id: String,
    pub tree_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
}

/// The registry of one binding: one record per installed plugin id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Index {
    pub schema: u32,
    pub plugins: BTreeMap<String, Record>,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            schema: SCHEMA_VERSION,
            plugins: BTreeMap::new(),
        }
    }
}

/// Seals and checks records and pointers for one binding under one key.
pub struct Authenticator {
    key: [u8; 32],
    binding: String,
}

impl Authenticator {
    pub(crate) fn journal_tag<T: Serialize>(&self, value: &T) -> String {
        self.tag(JOURNAL_DOMAIN, value)
    }

    pub(crate) fn journal_is_authentic<T: Serialize>(&self, value: &T, tag: &str) -> bool {
        self.verify(JOURNAL_DOMAIN, value, Some(tag))
    }

    pub fn new(key: [u8; 32], binding: &str) -> Self {
        Self {
            key,
            binding: binding.to_string(),
        }
    }

    /// The record with its MAC set.
    pub fn seal_record(&self, record: &Record) -> Record {
        let mut sealed = record.unsigned();
        sealed.mac = Some(self.tag(RECORD_DOMAIN, &sealed));
        sealed
    }

    pub fn record_is_authentic(&self, record: &Record) -> bool {
        self.verify(RECORD_DOMAIN, &record.unsigned(), record.mac.as_deref())
    }

    pub fn seal_pointer(&self, plugin_id: &str, tree_hash: &str) -> Pointer {
        let mut pointer = Pointer {
            schema: SCHEMA_VERSION,
            plugin_id: plugin_id.to_string(),
            tree_hash: tree_hash.to_string(),
            mac: None,
        };
        pointer.mac = Some(self.tag(POINTER_DOMAIN, &pointer));
        pointer
    }

    pub fn pointer_is_authentic(&self, pointer: &Pointer) -> bool {
        let mut unsigned = pointer.clone();
        unsigned.mac = None;
        self.verify(POINTER_DOMAIN, &unsigned, pointer.mac.as_deref())
    }

    fn tag<T: Serialize>(&self, domain: &[u8], unsigned: &T) -> String {
        let json = serde_json::to_vec(unsigned).unwrap_or_default();
        hex::encode(self.mac(domain, &json).finalize().into_bytes())
    }

    fn verify<T: Serialize>(&self, domain: &[u8], unsigned: &T, tag: Option<&str>) -> bool {
        let Some(tag) = tag.and_then(|hex_tag| hex::decode(hex_tag).ok()) else {
            return false;
        };
        let json = serde_json::to_vec(unsigned).unwrap_or_default();
        self.mac(domain, &json).verify_slice(&tag).is_ok()
    }

    fn mac(&self, domain: &[u8], json: &[u8]) -> HmacSha256 {
        let mut mac =
            HmacSha256::new_from_slice(&self.key).expect("HMAC accepts a key of any length");
        mac.update(domain);
        mac.update(&(self.binding.len() as u64).to_be_bytes());
        mac.update(self.binding.as_bytes());
        mac.update(json);
        mac
    }
}

/// Sorted `<kind>:<id>` keys, plus `conversationTabs:<id>:networks:<ids>` for each
/// tab. Network ids are sorted and comma-separated; `*` means unrestricted.
pub fn contribution_keys(contributes: &Contributions) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(views) = &contributes.views {
        push_keys(
            &mut keys,
            "views",
            views.iter().map(|item| item.id.as_str()),
        );
    }
    if let Some(tabs) = &contributes.conversation_tabs {
        push_keys(
            &mut keys,
            "conversationTabs",
            tabs.iter().map(|item| item.id.as_str()),
        );
        for tab in tabs {
            let networks = tab.networks.as_ref().map_or_else(
                || "*".to_string(),
                |networks| {
                    let mut networks = networks.clone();
                    networks.sort();
                    networks.join(",")
                },
            );
            keys.push(format!("conversationTabs:{}:networks:{networks}", tab.id));
        }
    }
    if let Some(actions) = &contributes.message_actions {
        push_keys(
            &mut keys,
            "messageActions",
            actions.iter().map(|item| item.id.as_str()),
        );
    }
    if let Some(actions) = &contributes.composer_actions {
        push_keys(
            &mut keys,
            "composerActions",
            actions.iter().map(|item| item.id.as_str()),
        );
    }
    if contributes.settings.is_some() {
        keys.push("settings:settings".to_string());
    }
    keys.sort();
    keys
}

fn push_keys<'a>(keys: &mut Vec<String>, kind: &str, ids: impl Iterator<Item = &'a str>) {
    keys.extend(ids.map(|id| format!("{kind}:{id}")));
}

/// Grants that `new` adds and removes relative to `old`. With no old grant, everything is added.
pub fn permission_delta(old: Option<&Grant>, new: &Grant) -> (PermissionDelta, PermissionDelta) {
    let empty = Grant::default();
    let old = old.unwrap_or(&empty);
    let added = PermissionDelta {
        permissions: difference(&new.permissions, &old.permissions),
        origins: difference(&new.origins, &old.origins),
        contributions: difference(&new.contributions, &old.contributions),
    };
    let removed = PermissionDelta {
        permissions: difference(&old.permissions, &new.permissions),
        origins: difference(&old.origins, &new.origins),
        contributions: difference(&old.contributions, &new.contributions),
    };
    (added, removed)
}

fn difference<T: Clone + PartialEq>(from: &[T], minus: &[T]) -> Vec<T> {
    from.iter()
        .filter(|item| !minus.contains(item))
        .cloned()
        .collect()
}

/// Whether `tree_hash` has the shape of one (64 lowercase hex characters), so it is safe as a
/// folder name.
pub fn is_tree_hash(tree_hash: &str) -> bool {
    tree_hash.len() == 64
        && tree_hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn parse_index(bytes: &[u8], path: &std::path::Path) -> Result<Index> {
    serde_json::from_slice(bytes)
        .map_err(|error| PackageError::CorruptRegistry(format!("{}: {error}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::{
        Authenticator, Grant, Record, SCHEMA_VERSION, contribution_keys, permission_delta,
    };
    use peppy_plugin_api::Permission;

    #[test]
    fn tab_networks_are_authenticated_in_canonical_order() {
        let tabs = |networks: serde_json::Value| {
            serde_json::from_value(serde_json::json!({
                "conversationTabs": [{"id": "info", "title": "Info", "networks": networks}]
            }))
            .unwrap()
        };
        let left = contribution_keys(&tabs(serde_json::json!(["phone", "whatsapp"])));
        let right = contribution_keys(&tabs(serde_json::json!(["whatsapp", "phone"])));
        let changed = contribution_keys(&tabs(serde_json::json!(["whatsapp"])));
        assert_eq!(left, right);
        assert_ne!(left, changed);
        let unrestricted = contribution_keys(
            &serde_json::from_value(serde_json::json!({
                "conversationTabs": [{"id": "info", "title": "Info"}]
            }))
            .unwrap(),
        );
        let old = Grant {
            contributions: changed,
            ..Grant::default()
        };
        let new = Grant {
            contributions: unrestricted,
            ..Grant::default()
        };
        assert!(
            !permission_delta(Some(&old), &new)
                .0
                .contributions
                .is_empty()
        );
    }

    fn grant(permissions: Vec<Permission>, origins: Vec<&str>, contributions: Vec<&str>) -> Grant {
        Grant {
            permissions,
            origins: origins.into_iter().map(String::from).collect(),
            contributions: contributions.into_iter().map(String::from).collect(),
        }
    }

    fn sample_record() -> Record {
        Record {
            schema: SCHEMA_VERSION,
            plugin_id: "com.example.notes".into(),
            version: "1.0.0".into(),
            tree_hash: "0".repeat(64),
            permissions: vec![Permission::Storage],
            origins: vec![],
            contributions: vec![],
            enabled: true,
            installed_at: "1970-01-01T00:00:00.000Z".into(),
            updated_at: "1970-01-01T00:00:00.000Z".into(),
            record_version: 1,
            install_id: None,
            link: None,
            signer: None,
            archive_digest: None,
            developer_folder: None,
            registry: None,
            mac: None,
        }
    }

    #[test]
    fn delta_reports_additions_and_removals_both_ways() {
        let old = grant(vec![Permission::Storage], vec![], vec!["views:inbox"]);
        let new = grant(
            vec![Permission::MediaRead],
            vec!["https://api.example.com"],
            vec!["views:inbox", "settings:settings"],
        );
        let (added, removed) = permission_delta(Some(&old), &new);
        assert_eq!(added.permissions, vec![Permission::MediaRead]);
        assert_eq!(added.origins, vec!["https://api.example.com".to_string()]);
        assert_eq!(added.contributions, vec!["settings:settings".to_string()]);
        assert_eq!(removed.permissions, vec![Permission::Storage]);
        assert!(removed.origins.is_empty());
    }

    #[test]
    fn no_old_grant_adds_everything() {
        let new = grant(vec![Permission::Storage], vec![], vec!["views:inbox"]);
        let (added, removed) = permission_delta(None, &new);
        assert_eq!(added.permissions, vec![Permission::Storage]);
        assert_eq!(added.contributions, vec!["views:inbox".to_string()]);
        assert!(removed.permissions.is_empty());
    }

    #[test]
    fn a_sealed_record_verifies_only_under_its_own_binding_and_content() {
        let sealed = Authenticator::new([1; 32], "binding-a").seal_record(&sample_record());
        assert!(Authenticator::new([1; 32], "binding-a").record_is_authentic(&sealed));
        assert!(!Authenticator::new([1; 32], "binding-b").record_is_authentic(&sealed));
        assert!(!Authenticator::new([2; 32], "binding-a").record_is_authentic(&sealed));
        let mut edited = sealed.clone();
        edited.enabled = false;
        assert!(!Authenticator::new([1; 32], "binding-a").record_is_authentic(&edited));
        assert!(!Authenticator::new([1; 32], "binding-a").record_is_authentic(&sample_record()));
    }

    #[test]
    fn old_record_shape_verifies_and_link_tampering_fails() {
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct OldRecord<'a> {
            schema: u32,
            plugin_id: &'a str,
            version: &'a str,
            tree_hash: &'a str,
            permissions: &'a [Permission],
            origins: &'a [String],
            contributions: &'a [String],
            enabled: bool,
            installed_at: &'a str,
            updated_at: &'a str,
            record_version: u64,
        }
        let record = sample_record();
        let old = OldRecord {
            schema: record.schema,
            plugin_id: &record.plugin_id,
            version: &record.version,
            tree_hash: &record.tree_hash,
            permissions: &record.permissions,
            origins: &record.origins,
            contributions: &record.contributions,
            enabled: record.enabled,
            installed_at: &record.installed_at,
            updated_at: &record.updated_at,
            record_version: record.record_version,
        };
        let auth = Authenticator::new([1; 32], "binding-a");
        let mut value = serde_json::to_value(&old).unwrap();
        value["mac"] = auth.tag(super::RECORD_DOMAIN, &old).into();
        let restored: Record = serde_json::from_value(value).unwrap();
        assert!(auth.record_is_authentic(&restored));
        let mut linked = restored;
        linked.link = Some(crate::PluginLink {
            url: "https://github.com/a/b#c".into(),
            check_updates: true,
        });
        let mut sealed = auth.seal_record(&linked);
        assert!(auth.record_is_authentic(&sealed));
        sealed.link.as_mut().unwrap().url = "https://github.com/a/other#c".into();
        assert!(!auth.record_is_authentic(&sealed));
    }
}
