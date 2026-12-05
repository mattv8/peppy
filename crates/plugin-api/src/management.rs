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
    /// True for `new`, and for `update` when `added` has any entry.
    pub requires_approval: bool,
    /// Always includes `unsigned`.
    pub warnings: Vec<InstallWarning>,
}
