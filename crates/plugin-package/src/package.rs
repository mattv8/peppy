//! A complete package in memory: limits, manifest checks, assets and the tree hash.

use crate::error::{PackageError, Result, invalid, limit};
use crate::limits::{MAX_FILE_BYTES, MAX_FILES, MAX_ICON_BYTES, MAX_UNPACKED_BYTES};
use crate::paths::{check_entry_name, check_unique};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use peppy_plugin_api::{PluginManifest, validate_manifest};
use sha2::{Digest, Sha256};

pub const MANIFEST_FILE: &str = "peppy-plugin.json";

/// One regular file of a package. `path` is the package-relative, NFC, `/`-separated name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

/// A package that passed every check in [`validate_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPackage {
    pub manifest: PluginManifest,
    /// Sorted by path.
    pub files: Vec<PackageFile>,
    pub tree_hash: String,
}

/// Applies the file-level limits and checks the manifest, its main file, icon and assets.
pub fn validate_files(mut files: Vec<PackageFile>) -> Result<ValidatedPackage> {
    if files.len() > MAX_FILES {
        return Err(limit(format!("more than {MAX_FILES} files")));
    }
    if files
        .iter()
        .any(|file| file.bytes.len() as u64 > MAX_FILE_BYTES)
    {
        return Err(limit("a file is larger than 4 MiB"));
    }
    let unpacked: u64 = files.iter().map(|file| file.bytes.len() as u64).sum();
    if unpacked > MAX_UNPACKED_BYTES {
        return Err(limit("the package is larger than 40 MiB unpacked"));
    }
    let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    for path in &paths {
        check_entry_name(path)?;
    }
    check_unique(&paths)?;
    files.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));

    let manifest_file = find(&files, MANIFEST_FILE)
        .ok_or_else(|| invalid("peppy-plugin.json is missing from the package root"))?;
    let manifest: PluginManifest =
        serde_json::from_slice(&manifest_file.bytes).map_err(|error| {
            invalid(format!(
                "peppy-plugin.json is not a valid manifest: {error}"
            ))
        })?;
    validate_manifest(&manifest).map_err(PackageError::Invalid)?;

    if find(&files, &manifest.main).is_none() {
        return Err(invalid(format!("main file {:?} is missing", manifest.main)));
    }
    if let Some(icon_path) = &manifest.icon {
        let icon = find(&files, icon_path)
            .ok_or_else(|| invalid(format!("icon file {icon_path:?} is missing")))?;
        if icon.bytes.len() as u64 > MAX_ICON_BYTES {
            return Err(limit("the icon is larger than 256 KiB"));
        }
        if image_mime(&icon.bytes).is_none() {
            return Err(invalid("the icon is not a PNG, JPEG or WebP image"));
        }
    }
    for file in files.iter().filter(|file| file.path.starts_with("assets/")) {
        if !has_image_extension(&file.path) || image_mime(&file.bytes).is_none() {
            return Err(invalid(format!(
                "asset {:?} is not a PNG, JPEG or WebP image",
                file.path
            )));
        }
    }

    let tree_hash = tree_hash(&files);
    Ok(ValidatedPackage {
        manifest,
        files,
        tree_hash,
    })
}

/// SHA-256 over every file in sorted path order, each as `path NUL length NUL bytes`.
/// Lowercase hex, 64 characters.
pub fn tree_hash(files: &[PackageFile]) -> String {
    let mut sorted: Vec<&PackageFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    let mut hasher = Sha256::new();
    for file in sorted {
        hasher.update(file.path.as_bytes());
        hasher.update([0]);
        hasher.update(file.bytes.len().to_string().as_bytes());
        hasher.update([0]);
        hasher.update(&file.bytes);
    }
    hex::encode(hasher.finalize())
}

/// The MIME type of PNG, JPEG or WebP bytes, judged by their magic numbers.
pub fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(&b"WEBP"[..]) {
        Some("image/webp")
    } else {
        None
    }
}

/// The icon as a `data:` URL, when the manifest declares one.
pub fn icon_data_url(package: &ValidatedPackage) -> Option<String> {
    let icon_path = package.manifest.icon.as_ref()?;
    let icon = find(&package.files, icon_path)?;
    data_url(&icon.bytes)
}

/// Image bytes as a `data:` URL, when they are PNG, JPEG or WebP.
pub(crate) fn data_url(bytes: &[u8]) -> Option<String> {
    let mime = image_mime(bytes)?;
    Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

fn has_image_extension(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".webp"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn find<'a>(files: &'a [PackageFile], path: &str) -> Option<&'a PackageFile> {
    files.iter().find(|file| file.path == path)
}

#[cfg(test)]
mod tests {
    use super::{PackageFile, image_mime, tree_hash};

    fn file(path: &str, bytes: &[u8]) -> PackageFile {
        PackageFile {
            path: path.into(),
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn tree_hash_is_order_independent_and_content_sensitive() {
        let a = vec![file("a.js", b"1"), file("b.js", b"2")];
        let b = vec![file("b.js", b"2"), file("a.js", b"1")];
        assert_eq!(tree_hash(&a), tree_hash(&b));
        assert_eq!(tree_hash(&a).len(), 64);
        assert_ne!(
            tree_hash(&a),
            tree_hash(&[file("a.js", b"1x"), file("b.js", b"2")])
        );
        assert_ne!(
            tree_hash(&a),
            tree_hash(&[file("a.jsx", b"1"), file("b.js", b"2")])
        );
    }

    #[test]
    fn tree_hash_separates_path_and_content_boundaries() {
        // "ab" + "c" must not hash like "a" + "bc": the NUL and length framing prevents it.
        let one = vec![file("ab", b"c")];
        let two = vec![file("a", b"bc")];
        assert_ne!(tree_hash(&one), tree_hash(&two));
    }

    #[test]
    fn recognizes_png_jpeg_and_webp_magic_only() {
        assert_eq!(image_mime(b"\x89PNG\r\n\x1a\nxx"), Some("image/png"));
        assert_eq!(image_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(image_mime(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(image_mime(b"<svg/>"), None);
        assert_eq!(image_mime(b"RIFF\0\0\0\0WAVE"), None);
    }
}
