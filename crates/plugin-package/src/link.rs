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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_canonicalizes_links() {
        let link = parse_github_link("https://github.com/Owner/repo.git#my-plugin").unwrap();
        assert_eq!(link.canonical(), "https://github.com/Owner/repo#my-plugin");
        for value in [
            "http://github.com/a/b#c",
            "https://github.com/a/b/tree#c",
            "https://github.com/a/b?q=1#c",
            "https://github.com/a/b#C",
            "https://github.com/a/.git#c",
            "https://github.com/a/b#c#d",
        ] {
            assert!(parse_github_link(value).is_err(), "{value}");
        }
    }
}
