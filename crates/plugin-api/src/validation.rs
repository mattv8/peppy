//! Shared limit checks for manifests and UI trees. Each check returns a fixed reason on failure.

use url::{Host, Url};

pub(crate) const MAX_STRING: usize = 4000;

pub(crate) fn require(ok: bool, reason: &str) -> Result<(), String> {
    if ok { Ok(()) } else { Err(reason.to_owned()) }
}

/// Character count within `min..=max`, with no control characters.
pub(crate) fn text(value: &str, min: usize, max: usize) -> bool {
    let count = value.chars().count();
    (min..=max).contains(&count) && !value.chars().any(char::is_control)
}

/// Like `text`, but `\n` and `\t` are allowed. Used for body text fields only.
pub(crate) fn body_text(value: &str, min: usize, max: usize) -> bool {
    let count = value.chars().count();
    (min..=max).contains(&count)
        && !value
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
}

/// `^[a-z][a-z0-9-]{0,31}$`
pub(crate) fn contrib_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// `^[A-Za-z0-9_-]{1,64}$`
pub(crate) fn node_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// Package-relative path: no backslash, no leading slash, no empty, `.` or `..` parts, no colon,
/// and one of the allowed extensions (case-sensitive).
pub(crate) fn relative_file(path: &str, extensions: &[&str]) -> bool {
    text(path, 1, MAX_STRING)
        && !path.contains('\\')
        && !path.starts_with('/')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != ".." && !part.contains(':'))
        && extensions.iter().any(|ext| path.ends_with(ext))
}

/// Absolute `https:` URL with a host, at most `max` characters.
pub(crate) fn https_url(value: &str, max: usize) -> bool {
    text(value, 1, max)
        && Url::parse(value).is_ok_and(|url| url.scheme() == "https" && url.host().is_some())
}

/// Normalized `https://host` or `https://host:port` origin with a domain host (no IP literals).
pub(crate) fn origin(value: &str) -> bool {
    if !text(value, 1, MAX_STRING) || value.to_ascii_lowercase() != value {
        return false;
    }
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    let serialized = url.origin().ascii_serialization();
    url.scheme() == "https"
        && matches!(url.host(), Some(Host::Domain(_)))
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && (serialized == value || value.strip_suffix(":443") == Some(serialized.as_str()))
}
