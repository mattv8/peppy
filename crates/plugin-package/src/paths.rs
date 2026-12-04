//! Entry-name rules shared by the folder and ZIP readers.

use crate::error::{PackageError, Result};
use crate::limits::{MAX_COMPONENT_BYTES, MAX_PATH_BYTES};
use std::collections::HashSet;
use unicode_normalization::UnicodeNormalization;

/// Checks one entry name and returns it as the package path.
///
/// Rejects absolute paths, traversal, empty components, backslashes, drive letters, control and
/// Windows-forbidden characters, non-NFC names, Windows reserved device names and over-long names.
pub fn check_entry_name(raw: &str) -> Result<String> {
    let reject = |reason: &str| PackageError::Invalid(format!("entry {raw:?} {reason}"));
    if raw.is_empty() || raw.len() > MAX_PATH_BYTES {
        return Err(reject("has an invalid length"));
    }
    if raw.starts_with('/') {
        return Err(reject("is an absolute path"));
    }
    if raw
        .chars()
        .any(|c| c.is_control() || matches!(c, '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return Err(reject("contains a forbidden character"));
    }
    if raw.nfc().ne(raw.chars()) {
        return Err(reject("is not NFC-normalized"));
    }
    for component in raw.split('/') {
        if component.is_empty() {
            return Err(reject("has an empty path component"));
        }
        if component == "." || component == ".." {
            return Err(reject("uses path traversal"));
        }
        if component.len() > MAX_COMPONENT_BYTES {
            return Err(reject("has a path component that is too long"));
        }
        if component.ends_with('.') || component.ends_with(' ') {
            return Err(reject("ends with a dot or a space"));
        }
        let stem = component.split('.').next().unwrap_or(component);
        if is_windows_reserved(stem) {
            return Err(reject("uses a Windows reserved name"));
        }
    }
    Ok(raw.to_string())
}

fn is_windows_reserved(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = upper.as_bytes();
    bytes.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && matches!(bytes[3], b'1'..=b'9')
}

/// The key two names share when they would collide on a case-insensitive or NFC-normalizing file system.
pub fn collision_key(name: &str) -> String {
    name.nfc().collect::<String>().to_lowercase()
}

/// Refuses duplicate names, names that collide by case or normalization, and a name used both as a
/// file and as a folder prefix.
pub fn check_unique(paths: &[String]) -> Result<()> {
    let mut keys = HashSet::with_capacity(paths.len());
    for path in paths {
        if !keys.insert(collision_key(path)) {
            return Err(PackageError::Invalid(format!(
                "entry {path:?} duplicates or collides with another entry"
            )));
        }
    }
    for path in paths {
        let parts: Vec<&str> = path.split('/').collect();
        for depth in 1..parts.len() {
            let prefix = parts[..depth].join("/");
            if keys.contains(&collision_key(&prefix)) {
                return Err(PackageError::Invalid(format!(
                    "entry {path:?} needs {prefix:?} to be a folder"
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{check_entry_name, check_unique};

    #[test]
    fn accepts_ordinary_package_names() {
        for name in [
            "peppy-plugin.json",
            "assets/icon.png",
            "docs/README.md",
            "a/b/c.js",
        ] {
            assert_eq!(check_entry_name(name).expect(name), name);
        }
    }

    #[test]
    fn rejects_unsafe_names() {
        for name in [
            "",
            "/abs",
            "../x",
            "a/../b",
            "./x",
            "a//b",
            "a\\b",
            "C:x",
            "x:y",
            "x.",
            "x ",
            "CON",
            "con.txt",
            "a/nul/b",
            "COM1.js",
            "LPT9",
            "e\u{301}.png",
            "tab\tname",
            "a/\u{7f}",
        ] {
            assert!(
                check_entry_name(name).is_err(),
                "{name:?} should be refused"
            );
        }
    }

    #[test]
    fn allows_device_like_words_that_are_not_reserved() {
        for name in ["CONTEXT.js", "COM10.js", "LPT0.js", "nullable.js"] {
            assert!(check_entry_name(name).is_ok(), "{name:?} should be allowed");
        }
    }

    #[test]
    fn detects_case_and_file_folder_collisions() {
        assert!(check_unique(&["Main.js".into(), "main.js".into()]).is_err());
        assert!(check_unique(&["a".into(), "a/b.js".into()]).is_err());
        assert!(check_unique(&["a/b.js".into(), "a/c.js".into()]).is_ok());
    }
}
