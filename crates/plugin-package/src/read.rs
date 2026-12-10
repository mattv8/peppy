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
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};
use std::cell::Cell;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::rc::Rc;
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
                return Err(limit("the folder holds more than 2,000 entries"));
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
            if relative.starts_with("server/") || (relative == "server" && file_type.is_dir()) {
                check_entry_name(&relative)?;
                if file_type.is_dir() {
                    let child = dir.open_dir_nofollow(&name)?;
                    pending.push((child, relative));
                }
                continue;
            }
            if file_type.is_symlink() {
                return Err(invalid(format!("{relative:?} is a symbolic link")));
            }
            if file_type.is_dir() {
                check_entry_name(&relative)?;
                let child = dir.open_dir_nofollow(&name).map_err(|error| {
                    invalid(format!(
                        "{relative:?} cannot be opened as a plain entry: {error}"
                    ))
                })?;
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
        dir = dir.open_dir_nofollow(component)?;
    }
    Ok(dir)
}

pub(crate) fn read_bounded_entry(dir: &Dir, name: &str, max_bytes: u64) -> Result<Vec<u8>> {
    read_bounded_regular_file(dir, name, name, max_bytes, PackageError::from, || {
        limit(format!("{name:?} exceeds its size limit"))
    })
}

/// Reads a single-link regular file through `dir` without following links, refusing it beyond
/// `max_bytes` both by its metadata and by what it actually yields. `label` names the entry in
/// refusals; the error builders decide how opening failures and oversize reads are reported.
fn read_bounded_regular_file(
    dir: &Dir,
    name: &str,
    label: &str,
    max_bytes: u64,
    open_error: impl FnOnce(std::io::Error) -> PackageError,
    too_large: impl Fn() -> PackageError,
) -> Result<Vec<u8>> {
    let file = open_file(dir, name).map_err(open_error)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid(format!("{label:?} is not a regular file")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(invalid(format!("{label:?} is hard-linked")));
        }
    }
    if metadata.len() > max_bytes {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(too_large());
    }
    Ok(bytes)
}

fn open_file(dir: &Dir, name: &str) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    options.follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        // Avoid blocking if a file is swapped for a FIFO before opening.
        options.custom_flags(libc::O_NONBLOCK);
    }
    dir.open_with(name, &options).map(|file| file.into_std())
}

fn read_regular_file(dir: &Dir, name: &str, relative: &str) -> Result<Vec<u8>> {
    read_bounded_regular_file(
        dir,
        name,
        relative,
        MAX_FILE_BYTES,
        |error| {
            invalid(format!(
                "{relative:?} cannot be opened as a plain entry: {error}"
            ))
        },
        || limit(format!("{relative:?} is larger than 4 MiB")),
    )
}

/// Reads the desktop files of a ZIP archive held in memory. Directory entries are validated and
/// skipped. Encrypted, symbolic-link, non-regular and non-deflate desktop entries are refused.
pub fn read_zip(bytes: &[u8]) -> Result<Vec<PackageFile>> {
    read_zip_reader(Cursor::new(bytes))
}

/// Reads a ZIP from a seekable source without buffering the archive.
pub(crate) fn read_zip_reader<R: Read + Seek>(mut reader: R) -> Result<Vec<PackageFile>> {
    let length = reader.seek(SeekFrom::End(0))?;
    if length > MAX_PACKED_BYTES {
        return Err(limit("the archive is larger than 128 MiB"));
    }
    let (start, directory, count) = preflight_central_directory(&mut reader, length)?;
    let parsing = Rc::new(Cell::new(true));
    let view = ArchiveView::new(reader, start, directory, count, Rc::clone(&parsing));
    let mut archive = ZipArchive::with_config(
        zip::read::Config {
            archive_offset: zip::read::ArchiveOffset::Known(0),
        },
        view,
    )
    .map_err(|error| invalid(format!("not a readable ZIP archive: {error}")))?;
    parsing.set(false);
    if archive.len() > MAX_ENTRIES_SCANNED {
        return Err(limit("the archive holds more than 2,000 entries"));
    }
    // The crate keeps one entry per name and does not report the others, so duplicate names only
    // show up here. This also refuses overlapping entries and mismatched local headers.
    archive
        .validate_header_consistency()
        .map_err(|error| invalid(format!("archive headers are inconsistent: {error}")))?;

    let mut wanted: Vec<(usize, String)> = Vec::new();
    let mut declared: u64 = 0;
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(zip_error)?;
        let raw_name = entry
            .name()
            .map_err(|_| invalid("an entry name is not UTF-8"))?
            .into_owned();
        let path = check_entry_name(raw_name.trim_end_matches('/'))?;
        if raw_name.starts_with("server/") {
            continue;
        }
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
            continue;
        }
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

// Count the actual central headers before the ZIP crate allocates metadata or reads local headers.
fn preflight_central_directory<R: Read + Seek>(
    reader: &mut R,
    length: u64,
) -> Result<(u64, Vec<u8>, u16)> {
    let tail_len = length.min(22 + u16::MAX as u64);
    reader.seek(SeekFrom::Start(length - tail_len))?;
    let mut tail = vec![0; tail_len as usize];
    reader.read_exact(&mut tail)?;
    let pos = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| {
            tail[i..].starts_with(b"PK\x05\x06")
                && i + 22 + u16::from_le_bytes([tail[i + 20], tail[i + 21]]) as usize == tail.len()
        })
        .ok_or_else(|| invalid("missing ZIP end record"))?;
    // The ZIP reader tries earlier end records on errors. Do not let it fall back to a directory
    // other than the one counted here.
    if (0..tail.len().saturating_sub(21)).any(|i| {
        i != pos
            && tail[i..].starts_with(b"PK\x05\x06")
            && i + 22 + u16::from_le_bytes([tail[i + 20], tail[i + 21]]) as usize <= tail.len()
    }) {
        return Err(invalid("ambiguous ZIP end records"));
    }
    let end = length - tail_len + pos as u64;
    let u32_at = |bytes: &[u8], offset: usize| {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    };
    let mut size = u32_at(&tail[pos..], 12) as u64;
    let mut declared_offset = u32_at(&tail[pos..], 16) as u64;
    let mut directory_end = end;
    let mut expected = u16::from_le_bytes([tail[pos + 10], tail[pos + 11]]) as u64;
    let mut locator = [0; 20];
    let has_locator = if end >= 20 {
        reader.seek(SeekFrom::Start(end - 20))?;
        reader.read_exact(&mut locator)?;
        &locator[..4] == b"PK\x06\x07"
    } else {
        false
    };
    let zip64 = size == u32::MAX as u64
        || u32_at(&tail[pos..], 16) == u32::MAX
        || expected == u16::MAX as u64;
    if zip64 != has_locator {
        return Err(invalid("inconsistent ZIP64 locator"));
    }
    if zip64 {
        let zip64_end = u64::from_le_bytes(locator[8..16].try_into().unwrap());
        if zip64_end
            .checked_add(56)
            .is_none_or(|end64| end64 > end - 20)
        {
            return Err(invalid("invalid ZIP64 record location"));
        }
        reader.seek(SeekFrom::Start(zip64_end))?;
        let mut record = [0; 56];
        reader.read_exact(&mut record)?;
        if &record[..4] != b"PK\x06\x06" {
            return Err(invalid("invalid ZIP64 end record"));
        }
        let record_size = u64::from_le_bytes(record[4..12].try_into().unwrap());
        if record_size < 44
            || zip64_end
                .checked_add(12)
                .and_then(|n| n.checked_add(record_size))
                != Some(end - 20)
        {
            return Err(invalid("invalid ZIP64 record length"));
        }
        size = u64::from_le_bytes(record[40..48].try_into().unwrap());
        expected = u64::from_le_bytes(record[32..40].try_into().unwrap());
        declared_offset = u64::from_le_bytes(record[48..56].try_into().unwrap());
        directory_end = zip64_end;
    }
    let start = directory_end
        .checked_sub(size)
        .ok_or_else(|| invalid("invalid ZIP directory size"))?;
    if declared_offset != start {
        return Err(invalid(
            "ZIP central directory offset does not match its size",
        ));
    }
    reader.seek(SeekFrom::Start(start))?;
    let mut offset = start;
    let mut count = 0;
    let mut directory = Vec::new();
    while offset < directory_end {
        if directory_end - offset < 46 {
            return Err(invalid("invalid ZIP central directory"));
        }
        let mut header = [0; 46];
        reader.read_exact(&mut header)?;
        if &header[..4] != b"PK\x01\x02" {
            return Err(invalid("invalid ZIP central directory"));
        }
        count += 1;
        if count > MAX_ENTRIES_SCANNED {
            return Err(limit("the archive holds more than 2,000 entries"));
        }
        let variable: u64 = [28, 30, 32]
            .into_iter()
            .map(|i| u16::from_le_bytes([header[i], header[i + 1]]) as u64)
            .sum();
        offset = offset
            .checked_add(46 + variable)
            .ok_or_else(|| invalid("invalid ZIP central directory"))?;
        if offset > directory_end {
            return Err(invalid("invalid ZIP central directory"));
        }
        directory.extend_from_slice(&header);
        let length = directory.len();
        directory.resize(length + variable as usize, 0);
        reader.read_exact(&mut directory[length..])?;
    }
    if count as u64 != expected {
        return Err(invalid("ZIP entry count does not match central directory"));
    }
    let scan_start = directory.len().saturating_sub(65_557);
    for i in scan_start..directory.len().saturating_sub(21) {
        if directory[i..].starts_with(b"PK\x05\x06") {
            let comment = u16::from_le_bytes([directory[i + 20], directory[i + 21]]) as usize;
            if i + 22 + comment <= directory.len() + 22 {
                return Err(invalid("ambiguous ZIP end records"));
            }
        }
    }
    Ok((start, directory, count as u16))
}

// During metadata parsing, the library sees only the checked central-directory snapshot and a
// synthetic end record. Local data is exposed only after metadata materialization has completed.
struct ArchiveView<R> {
    reader: R,
    start: u64,
    directory: Vec<u8>,
    end_record: [u8; 22],
    position: u64,
    parsing: Rc<Cell<bool>>,
}

impl<R> ArchiveView<R> {
    fn new(reader: R, start: u64, directory: Vec<u8>, count: u16, parsing: Rc<Cell<bool>>) -> Self {
        let mut end_record = [0; 22];
        end_record[..4].copy_from_slice(b"PK\x05\x06");
        end_record[8..10].copy_from_slice(&count.to_le_bytes());
        end_record[10..12].copy_from_slice(&count.to_le_bytes());
        end_record[12..16].copy_from_slice(&(directory.len() as u32).to_le_bytes());
        end_record[16..20].copy_from_slice(&(start as u32).to_le_bytes());
        Self {
            reader,
            start,
            directory,
            end_record,
            position: 0,
            parsing,
        }
    }
    fn len(&self) -> u64 {
        self.start + self.directory.len() as u64 + 22
    }
}

impl<R: Read + Seek> Read for ArchiveView<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let remaining = self
            .len()
            .saturating_sub(self.position)
            .min(buf.len() as u64) as usize;
        if remaining == 0 {
            return Ok(0);
        }
        let directory_end = self.start + self.directory.len() as u64;
        let n;
        if self.position < self.start {
            n = remaining.min((self.start - self.position) as usize);
            if self.parsing.get() {
                buf[..n].fill(0);
            } else {
                self.reader.seek(SeekFrom::Start(self.position))?;
                self.reader.read_exact(&mut buf[..n])?;
            }
        } else if self.position < directory_end {
            n = remaining.min((directory_end - self.position) as usize);
            let offset = (self.position - self.start) as usize;
            buf[..n].copy_from_slice(&self.directory[offset..offset + n]);
        } else {
            n = remaining;
            let offset = (self.position - directory_end) as usize;
            buf[..n].copy_from_slice(&self.end_record[offset..offset + n]);
        }
        self.position += n as u64;
        Ok(n)
    }
}

impl<R: Read + Seek> Seek for ArchiveView<R> {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        let position = match from {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::End(n) => i128::from(self.len()) + i128::from(n),
            SeekFrom::Current(n) => i128::from(self.position) + i128::from(n),
        };
        self.position =
            u64::try_from(position).map_err(|_| std::io::Error::other("invalid ZIP seek"))?;
        Ok(self.position)
    }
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
