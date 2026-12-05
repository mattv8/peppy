//! Readers for the two package sources: a folder on disk and a ZIP archive.
//!
//! Both readers enforce the byte and count limits while reading, not only from declared sizes.
//! The folder reader walks directory handles and opens every entry without following links, then
//! checks the opened handle itself: a regular file with one link, read from that same handle.

use crate::error::{PackageError, Result, invalid, limit};
use crate::limits::{
    MAX_ENTRIES_SCANNED, MAX_FILE_BYTES, MAX_FILES, MAX_PACKED_BYTES, MAX_UNPACKED_BYTES,
};
use crate::package::PackageFile;
use crate::paths::check_entry_name;
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;
use zip::result::ZipError;
use zip::{CompressionMethod, ZipArchive};

const S_IFMT: u32 = 0o170000;
const S_IFREG: u32 = 0o100000;
const S_IFDIR: u32 = 0o040000;

/// Reads every regular file under `root`. Symbolic links, hard links and other non-regular
/// entries are refused.
pub fn read_folder(root: &Path) -> Result<Vec<PackageFile>> {
    read_folder_observed(root, &mut |_| {})
}

/// [`read_folder`] with a hook that runs after each file is listed and before it is opened. Tests
/// use it to swap a file for a link at the exact moment that would race a read.
pub(crate) fn read_folder_observed(
    root: &Path,
    before_open: &mut dyn FnMut(&str),
) -> Result<Vec<PackageFile>> {
    let base = Dir::open_ambient_dir(root, ambient_authority())?;
    read_open_folder(base, before_open)
}

pub(crate) fn read_open_folder(
    base: Dir,
    before_open: &mut dyn FnMut(&str),
) -> Result<Vec<PackageFile>> {
    let mut files = Vec::new();
    let mut unpacked: u64 = 0;
    let mut visited = 0usize;
    let mut pending = vec![(base, String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        for entry in dir.entries()? {
            let entry = entry?;
            visited += 1;
            if visited > MAX_ENTRIES_SCANNED {
                return Err(limit("the folder holds too many entries"));
            }
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| invalid("a file name is not UTF-8"))?;
            let relative = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                return Err(invalid(format!("{relative:?} is a symbolic link")));
            }
            if file_type.is_dir() {
                check_entry_name(&relative)?;
                let child = Dir::from_std_file(open_entry(&dir, &name, &relative, true)?);
                pending.push((child, relative));
            } else if file_type.is_file() {
                let relative = check_entry_name(&relative)?;
                if files.len() >= MAX_FILES {
                    return Err(limit(format!("more than {MAX_FILES} files")));
                }
                before_open(&relative);
                let bytes = read_regular_file(&dir, &name, &relative)?;
                unpacked += bytes.len() as u64;
                if unpacked > MAX_UNPACKED_BYTES {
                    return Err(limit("the package is larger than 40 MiB unpacked"));
                }
                files.push(PackageFile {
                    path: relative,
                    bytes,
                });
            } else {
                return Err(invalid(format!(
                    "{relative:?} is not a regular file or folder"
                )));
            }
        }
    }
    Ok(files)
}

/// Opens each known component separately so no intermediate link can redirect a read.
pub(crate) fn open_dir_chain(root: &Path, components: &[&str]) -> std::io::Result<Dir> {
    let mut dir = Dir::open_ambient_dir(root, ambient_authority())?;
    for component in components {
        let mut options = OpenOptions::new();
        options.read(true);
        no_follow(&mut options, true);
        dir = Dir::from_std_file(dir.open_with(component, &options)?.into_std());
    }
    Ok(dir)
}

pub(crate) fn read_bounded_entry(dir: &Dir, name: &str, max_bytes: u64) -> Result<Vec<u8>> {
    let mut options = OpenOptions::new();
    options.read(true);
    no_follow(&mut options, false);
    let file = dir.open_with(name, &options)?.into_std();
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid(format!("{name:?} is not a regular file")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(invalid(format!("{name:?} is hard-linked")));
        }
    }
    if metadata.len() > max_bytes {
        return Err(limit(format!("{name:?} exceeds its size limit")));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(limit(format!("{name:?} exceeds its size limit")));
    }
    Ok(bytes)
}

/// Opens one entry of `dir` without following a link at the final component. A link, or a
/// directory that is not one, fails to open rather than resolving outside the package.
fn open_entry(dir: &Dir, name: &str, relative: &str, directory: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    no_follow(&mut options, directory);
    dir.open_with(name, &options)
        .map(|file| file.into_std())
        .map_err(|error| {
            invalid(format!(
                "{relative:?} cannot be opened as a plain entry: {error}"
            ))
        })
}

fn read_regular_file(dir: &Dir, name: &str, relative: &str) -> Result<Vec<u8>> {
    let file = open_entry(dir, name, relative, false)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid(format!("{relative:?} is not a regular file")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(invalid(format!("{relative:?} is hard-linked")));
        }
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(limit(format!("{relative:?} is larger than 4 MiB")));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(limit(format!("{relative:?} is larger than 4 MiB")));
    }
    Ok(bytes)
}

#[cfg(unix)]
fn no_follow(options: &mut OpenOptions, directory: bool) {
    use cap_std::fs::OpenOptionsExt;
    // O_NONBLOCK keeps a file swapped for a FIFO between listing and open from blocking;
    // the opened handle is then rejected because it is not a regular file.
    let kind_flag = if directory {
        libc::O_DIRECTORY
    } else {
        libc::O_NONBLOCK
    };
    options.custom_flags(libc::O_NOFOLLOW | kind_flag);
}

#[cfg(not(unix))]
fn no_follow(_options: &mut OpenOptions, _directory: bool) {}

/// Reads the regular files of a ZIP archive held in memory. Directory entries are validated and
/// skipped. Encrypted, symbolic-link, non-regular and non-deflate entries are refused before any
/// content is decompressed.
pub fn read_zip(bytes: &[u8]) -> Result<Vec<PackageFile>> {
    if bytes.len() as u64 > MAX_PACKED_BYTES {
        return Err(limit("the archive is larger than 20 MiB"));
    }
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| invalid(format!("not a readable ZIP archive: {error}")))?;
    // The crate keeps one entry per name and does not report the others, so duplicate names only
    // show up here. This also refuses overlapping entries and mismatched local headers.
    archive
        .validate_header_consistency()
        .map_err(|error| invalid(format!("archive headers are inconsistent: {error}")))?;
    if archive.len() > MAX_ENTRIES_SCANNED {
        return Err(limit("the archive holds too many entries"));
    }

    let mut wanted: Vec<(usize, String)> = Vec::new();
    let mut declared: u64 = 0;
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(zip_error)?;
        let raw_name = entry
            .name()
            .map_err(|_| invalid("an entry name is not UTF-8"))?
            .into_owned();
        if entry.encrypted() {
            return Err(invalid(format!("entry {raw_name:?} is encrypted")));
        }
        if entry.is_symlink() {
            return Err(invalid(format!("entry {raw_name:?} is a symbolic link")));
        }
        if let Some(mode) = entry.unix_mode() {
            let kind = mode & S_IFMT;
            if kind != 0 && kind != S_IFREG && kind != S_IFDIR {
                return Err(invalid(format!("entry {raw_name:?} is not a regular file")));
            }
        }
        if entry.is_dir() || raw_name.ends_with('/') {
            check_entry_name(raw_name.trim_end_matches('/'))?;
            continue;
        }
        let path = check_entry_name(&raw_name)?;
        if entry.compression() != CompressionMethod::Deflated {
            return Err(invalid(format!("entry {path:?} is not deflate-compressed")));
        }
        if entry.size() > MAX_FILE_BYTES {
            return Err(limit(format!("entry {path:?} is larger than 4 MiB")));
        }
        declared += entry.size();
        if declared > MAX_UNPACKED_BYTES {
            return Err(limit("the archive is larger than 40 MiB unpacked"));
        }
        if wanted.len() >= MAX_FILES {
            return Err(limit(format!("more than {MAX_FILES} files")));
        }
        wanted.push((index, path));
    }

    let mut files = Vec::with_capacity(wanted.len());
    let mut unpacked: u64 = 0;
    for (index, path) in wanted {
        let entry = archive.by_index(index).map_err(zip_error)?;
        let mut content = Vec::new();
        entry
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut content)
            .map_err(|error| invalid(format!("entry {path:?} cannot be read: {error}")))?;
        if content.len() as u64 > MAX_FILE_BYTES {
            return Err(limit(format!("entry {path:?} is larger than 4 MiB")));
        }
        unpacked += content.len() as u64;
        if unpacked > MAX_UNPACKED_BYTES {
            return Err(limit("the archive is larger than 40 MiB unpacked"));
        }
        files.push(PackageFile {
            path,
            bytes: content,
        });
    }
    Ok(files)
}

fn zip_error(error: ZipError) -> PackageError {
    invalid(format!("unreadable archive entry: {error}"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::read_folder_observed;
    use crate::error::PackageError;
    use std::fs;

    #[test]
    fn a_file_swapped_for_a_link_before_open_is_refused_without_reading_the_target() {
        let package = tempfile::tempdir().expect("package");
        let outside = tempfile::tempdir().expect("outside");
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, b"OUTSIDE-BYTES").expect("secret");
        fs::write(package.path().join("main.js"), b"ok").expect("main");

        let mut swapped = false;
        let result = read_folder_observed(package.path(), &mut |relative| {
            if relative == "main.js" {
                fs::remove_file(package.path().join("main.js")).expect("remove");
                std::os::unix::fs::symlink(&secret, package.path().join("main.js")).expect("link");
                swapped = true;
            }
        });

        assert!(swapped, "the swap happened between listing and opening");
        let error = result.expect_err("the link is refused");
        assert!(matches!(error, PackageError::Invalid(_)), "{error}");
        assert!(!error.to_string().contains("OUTSIDE"));
    }
}
