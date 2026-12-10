use crate::error::{Result, invalid};
use serde::{Deserialize, Serialize};

/// Authenticated update source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginLink {
    pub url: String,
    pub check_updates: bool,
}

pub use peppy_plugin_identity::GitHubLink;

/// Parses the exact GitHub source syntax and removes the optional `.git` suffix.
pub fn parse_github_link(url: &str) -> Result<GitHubLink> {
    peppy_plugin_identity::parse_github_link(url)
        .ok_or_else(|| invalid("invalid GitHub plugin link"))
}
