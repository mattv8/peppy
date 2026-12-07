use crate::{Contributions, Permission, PluginManifest, StopReason};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginState {
    Enabled,
    Disabled,
    Stopped,
    Error,
    NeedsApproval,
}

/// Where an installed plugin came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind")]
#[serde(rename_all = "snake_case")]
#[serde(rename_all_fields = "camelCase")]
#[serde(deny_unknown_fields)]
pub enum PluginSource {
    File,
    Link {
        /// Canonical form: `https://github.com/<owner>/<repo>#<package>` (no `.git`).
        url: String,
        /// The per-plugin "Check for updates" switch. Default true.
        check_updates: bool,
        /// RFC 3339; absent until the first successful check.
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        last_checked_at: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginUpdate {
    pub version: String,
    pub tag: String,
}

/// Installed plugin as the settings screen shows it. Carries no paths or keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub homepage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub icon_data_url: Option<String>,
    pub state: PluginState,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stop_reason: Option<StopReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error_message: Option<String>,
    pub permissions: Vec<Permission>,
    pub origins: Vec<String>,
    pub contributes: Contributions,
    pub installed_at: String,
    pub updated_at: String,
    /// 64 lowercase hex characters: SHA-256 over sorted path and content.
    pub tree_hash: String,
    pub source: PluginSource,
    /// None when checks are off or nothing newer is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub update_available: Option<PluginUpdate>,
}

/// Permissions, origins or contribution keys that a new or updated plugin adds or removes.
/// Keys are `<kind>:<id>`. Conversation tabs also have a
/// `conversationTabs:<id>:networks:<ids>` key, with ids sorted and comma-separated,
/// or `conversationTabs:<id>:networks:*` when unrestricted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PermissionDelta {
    pub permissions: Vec<Permission>,
    pub origins: Vec<String>,
    pub contributions: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum InstallWarning {
    Unsigned,
    NetworkAccess,
    ReadsAllMessages,
    ReadsOpenConversation,
    ReadsContacts,
    ReadsMedia,
    PhoneRules,
    PhoneSends,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum InstallKind {
    New,
    Update,
    Same,
}

/// The installed version a preview would replace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstallCurrent {
    pub version: String,
    pub permissions: Vec<Permission>,
    pub origins: Vec<String>,
    pub contributes: Contributions,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstallPreview {
    /// Random, single use, expires 10 minutes after creation.
    pub preview_id: String,
    pub kind: InstallKind,
    pub manifest: PluginManifest,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub icon_data_url: Option<String>,
    pub file_count: u32,
    pub byte_size: u32,
    pub tree_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub current: Option<InstallCurrent>,
    pub added: PermissionDelta,
    pub removed: PermissionDelta,
    /// True for a new install, added capabilities, or a new or changed signer.
    pub requires_approval: bool,
    /// Includes `unsigned` when no signature was verified.
    pub warnings: Vec<InstallWarning>,
    /// The release a link preview came from.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub link: Option<InstallLink>,
    /// `Some(true)` only when the verified tree and signer are unchanged and only the recorded
    /// source changes: a record-only commit that leaves the installed files as they are.
    /// Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub source_change_only: Option<bool>,
}

/// The release a link preview came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstallLink {
    pub url: String,
    pub tag: String,
}
