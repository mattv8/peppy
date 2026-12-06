use crate::error::{Result, invalid};
use serde::{Deserialize, Serialize};

/// Authenticated update source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginLink {
    pub url: String,
    pub check_updates: bool,
}

/// Parsed GitHub release source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubLink {
    pub owner: String,
    pub repo: String,
    pub package: String,
}

impl GitHubLink {
    pub fn canonical(&self) -> String {
        format!(
            "https://github.com/{}/{}#{}",
            self.owner, self.repo, self.package
        )
    }
}

/// Parses the exact GitHub source syntax and removes the optional `.git` suffix.
pub fn parse_github_link(url: &str) -> Result<GitHubLink> {
    let invalid_link = || invalid("invalid GitHub plugin link");
    let rest = url
        .strip_prefix("https://github.com/")
        .ok_or_else(invalid_link)?;
    let (path, package) = rest.split_once('#').ok_or_else(invalid_link)?;
    let (owner, repo) = path.split_once('/').ok_or_else(invalid_link)?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let valid_part = |part: &str| {
        !part.is_empty()
            && part.len() <= 100
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
    };
    if !valid_part(owner)
        || !valid_part(repo)
        || package.is_empty()
        || package.len() > 64
        || !package.as_bytes()[0].is_ascii_lowercase()
        || !package
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return Err(invalid_link());
    }
    Ok(GitHubLink {
        owner: owner.into(),
        repo: repo.into(),
        package: package.into(),
    })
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
