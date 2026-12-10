/// Reverse-DNS manifest ID, with at least two ASCII labels.
pub fn valid_plugin_id(id: &str) -> bool {
    let labels: Vec<&str> = id.split('.').collect();
    (3..=100).contains(&id.chars().count())
        && !id.chars().any(char::is_control)
        && labels.len() >= 2
        && labels.iter().all(|label| {
            let bytes = label.as_bytes();
            !bytes.is_empty()
                && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
                && (bytes[bytes.len() - 1].is_ascii_lowercase()
                    || bytes[bytes.len() - 1].is_ascii_digit())
                && bytes
                    .iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        })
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

/// Parses the existing package link grammar, including optional `.git`.
pub fn parse_github_link(url: &str) -> Option<GitHubLink> {
    let rest = url.strip_prefix("https://github.com/")?;
    let (path, package) = rest.split_once('#')?;
    let (owner, repo) = path.split_once('/')?;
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
        return None;
    }
    Some(GitHubLink {
        owner: owner.into(),
        repo: repo.into(),
        package: package.into(),
    })
}

/// A pin must use the already-authorized canonical spelling and valid server coordinates.
pub fn is_canonical_pin_source(source: &str) -> bool {
    parse_github_link(source).is_some_and(|link| {
        !matches!(link.owner.as_str(), "." | "..")
            && !matches!(link.repo.as_str(), "." | "..")
            && link.canonical() == source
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
            assert!(parse_github_link(value).is_none(), "{value}");
        }
    }

    #[test]
    fn canonical_pins_preserve_exact_spelling_and_reject_dot_coordinates() {
        assert!(is_canonical_pin_source(
            "https://github.com/Owner/Repo#package"
        ));
        assert!(is_canonical_pin_source(
            "https://github.com/owner/repo#package"
        ));
        assert_ne!(
            parse_github_link("https://github.com/Owner/Repo#package"),
            parse_github_link("https://github.com/owner/repo#package")
        );
        for source in [
            "https://github.com/Owner/Repo.git#package",
            "https://github.com/./Repo#package",
            "https://github.com/../Repo#package",
            "https://github.com/Owner/.#package",
            "https://github.com/Owner/..#package",
            "https://GitHub.com/Owner/Repo#package",
            "https://github.com/Owner/Repo#Package",
        ] {
            assert!(!is_canonical_pin_source(source), "{source}");
        }
    }

    #[test]
    fn existing_link_parser_keeps_dot_parts_and_strips_only_lowercase_git() {
        assert_eq!(
            parse_github_link("https://github.com/./Repo.git#package")
                .unwrap()
                .canonical(),
            "https://github.com/./Repo#package"
        );
        assert_eq!(
            parse_github_link("https://github.com/Owner/Repo.GIT#package")
                .unwrap()
                .repo,
            "Repo.GIT"
        );
    }

    #[test]
    fn manifest_ids_follow_reverse_dns_grammar() {
        for id in ["a.b", "com.example-1.plugin", "1.2"] {
            assert!(valid_plugin_id(id), "{id}");
        }
        for id in ["a", "a..b", "A.b", "-a.b", "a.b-", "é.b", "a.\nb"] {
            assert!(!valid_plugin_id(id), "{id}");
        }
        assert!(valid_plugin_id(&format!("a.{}", "b".repeat(98))));
        assert!(!valid_plugin_id(&format!("a.{}", "b".repeat(99))));
    }
}
