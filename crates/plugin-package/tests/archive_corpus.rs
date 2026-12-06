//! Archive and folder corpus: every refused shape from spec §4 and §6. Each case must fail with
//! the documented code and leave the store root empty.

mod support;

use peppy_plugin_package::{PackageFile, PluginStore, read_folder, read_zip, validate_files};
use std::io::Write;
use support::*;
use tempfile::TempDir;

const MB: usize = 1024 * 1024;

#[test]
fn combined_package_skips_large_server_content() {
    let mut entries = minimal_entries(&valid_manifest());
    entries.push(("server/program".into(), vec![42; 41 * MB]));
    let bytes = zip_entries(&entries);
    let root = TempDir::new().unwrap();
    let clock = ManualClock::starting_at(0);
    let mut store = store_with_clock(root.path(), "binding-a", &clock);
    let preview = store.preview_zip_bytes(&bytes).unwrap();
    assert_eq!(preview.file_count, 2);
    let path = root.path().join("download.zip");
    std::fs::write(&path, &bytes).unwrap();
    let streamed = store.preview_zip(&path).unwrap();
    assert_eq!(preview.tree_hash, streamed.tree_hash);
    store.install(&preview.preview_id).unwrap();
}

#[test]
fn server_names_are_checked_and_server_file_is_desktop() {
    let bad = zip_with(|w| {
        w.start_file("server/../bad", deflated()).unwrap();
        w.write_all(b"x").unwrap();
    });
    refuse_zip(bad, "plugin-invalid-package");
    let mut entries = minimal_entries(&valid_manifest());
    entries.push(("server".into(), vec![1; 4 * MB + 1]));
    refuse_zip(zip_entries(&entries), "plugin-limit");
}

#[test]
fn folder_server_subtree_does_not_change_tree_hash() {
    let folder = TempDir::new().unwrap();
    for (name, bytes) in minimal_entries(&valid_manifest()) {
        std::fs::write(folder.path().join(name), bytes).unwrap();
    }
    let plain = validate_files(read_folder(folder.path()).unwrap()).unwrap();
    std::fs::create_dir(folder.path().join("server")).unwrap();
    std::fs::write(folder.path().join("server/program"), vec![0; 4 * MB + 1]).unwrap();
    let combined = validate_files(read_folder(folder.path()).unwrap()).unwrap();
    assert_eq!(plain.tree_hash, combined.tree_hash);
    let root = TempDir::new().unwrap();
    let clock = ManualClock::starting_at(0);
    let mut store = store_with_clock(root.path(), "binding-a", &clock);
    let preview = store.preview_folder(folder.path()).unwrap();
    store.install(&preview.preview_id).unwrap();
}

#[test]
fn sealed_link_round_trips_and_survives_local_update() {
    use peppy_plugin_package::PluginLink;
    let root = TempDir::new().unwrap();
    let clock = ManualClock::starting_at(0);
    let mut store = store_with_clock(root.path(), "binding-a", &clock);
    let preview = store
        .preview_zip_bytes(&zip_entries(&minimal_entries(&valid_manifest())))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    let id = "com.example.notes";
    let same = store
        .preview_zip_bytes(&zip_entries(&minimal_entries(&valid_manifest())))
        .unwrap();
    store
        .install_with_source(
            &same.preview_id,
            peppy_plugin_package::InstallSource::Link(PluginLink {
                url: "https://github.com/a/b.git#notes".into(),
                check_updates: true,
            }),
            || {},
        )
        .unwrap();
    assert_eq!(
        store.link(id).unwrap().unwrap().url,
        "https://github.com/a/b#notes"
    );
    store.set_check_updates(id, false).unwrap();
    let update = manifest("1.1.0", &["storage"], &[]);
    let preview = store
        .preview_zip_bytes(&zip_entries(&minimal_entries(&update)))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    assert!(!store.link(id).unwrap().unwrap().check_updates);
    assert_eq!(store.list().unwrap()[0].link, store.link(id).unwrap());
}

#[test]
fn same_tree_source_changes_are_committed_with_the_preview() {
    use peppy_plugin_package::{InstallSource, PluginLink};
    let root = TempDir::new().unwrap();
    let clock = ManualClock::starting_at(0);
    let mut store = store_with_clock(root.path(), "binding-a", &clock);
    let bytes = zip_entries(&minimal_entries(&valid_manifest()));
    let preview = store.preview_zip_bytes(&bytes).unwrap();
    store.install(&preview.preview_id).unwrap();
    let preview = store.preview_zip_bytes(&bytes).unwrap();
    let link = PluginLink {
        url: "https://github.com/a/b.git#notes".into(),
        check_updates: false,
    };
    let entry = store
        .install_with_source(&preview.preview_id, InstallSource::Link(link), || {})
        .unwrap();
    assert_eq!(entry.link.unwrap().url, "https://github.com/a/b#notes");
    assert_eq!(
        store.list().unwrap()[0].link.as_ref().unwrap().url,
        "https://github.com/a/b#notes"
    );
}

#[test]
fn server_entries_count_toward_archive_cap() {
    let entries: Vec<_> = (0..2001).map(|i| (format!("server/{i}"), vec![])).collect();
    refuse_zip(zip_entries(&entries), "plugin-limit");
}

#[test]
fn overcount_is_rejected_before_local_header_validation_even_with_forged_count() {
    let entries: Vec<_> = (0..2001).map(|i| (format!("server/{i}"), vec![])).collect();
    let mut bytes = zip_entries(&entries);
    bytes[0] = 0;
    let eocd = bytes.windows(4).rposition(|w| w == b"PK\x05\x06").unwrap();
    bytes[eocd + 8..eocd + 12].copy_from_slice(&[1, 0, 1, 0]);
    assert_code(read_zip(&bytes), "plugin-limit");
}

#[test]
fn zip_comment_may_contain_end_signature_bytes() {
    let mut bytes = zip_entries(&minimal_entries(&valid_manifest()));
    let end = bytes.len() - 22;
    let comment = b"release PK\x05\x06";
    bytes[end + 20..end + 22].copy_from_slice(&(comment.len() as u16).to_le_bytes());
    bytes.extend_from_slice(comment);
    assert!(read_zip(&bytes).is_ok());
}

#[test]
fn zip64_locator_requires_legacy_sentinels() {
    let mut bytes = zip_entries(&minimal_entries(&valid_manifest()));
    let end = bytes.len() - 22;
    let mut locator = vec![0; 20];
    locator[..4].copy_from_slice(b"PK\x06\x07");
    bytes.splice(end..end, locator);
    assert_code(read_zip(&bytes), "plugin-invalid-package");
}

fn zip64_archive() -> Vec<u8> {
    let mut bytes = zip_entries(&minimal_entries(&valid_manifest()));
    let end = bytes.len() - 22;
    let old = bytes[end..].to_vec();
    let count = u16::from_le_bytes(old[10..12].try_into().unwrap()) as u64;
    let size = u32::from_le_bytes(old[12..16].try_into().unwrap()) as u64;
    let offset = u32::from_le_bytes(old[16..20].try_into().unwrap()) as u64;
    bytes.truncate(end);
    let mut record = [0u8; 56];
    record[..4].copy_from_slice(b"PK\x06\x06");
    record[4..12].copy_from_slice(&44u64.to_le_bytes());
    record[24..32].copy_from_slice(&count.to_le_bytes());
    record[32..40].copy_from_slice(&count.to_le_bytes());
    record[40..48].copy_from_slice(&size.to_le_bytes());
    record[48..56].copy_from_slice(&offset.to_le_bytes());
    bytes.extend_from_slice(&record);
    let mut locator = [0u8; 20];
    locator[..4].copy_from_slice(b"PK\x06\x07");
    locator[8..16].copy_from_slice(&(end as u64).to_le_bytes());
    locator[16..20].copy_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&locator);
    let mut eocd = old;
    eocd[8..12].copy_from_slice(&[255; 4]);
    eocd[12..20].fill(255);
    bytes.extend_from_slice(&eocd);
    bytes
}

#[test]
fn zip64_record_must_end_at_its_locator() {
    let mut bytes = zip64_archive();
    assert!(read_zip(&bytes).is_ok());
    let record = bytes.len() - 22 - 20 - 56;
    bytes[record + 4..record + 12].copy_from_slice(&45u64.to_le_bytes());
    assert_code(read_zip(&bytes), "plugin-invalid-package");
}

#[test]
fn forged_legacy_count_cannot_select_a_smaller_zip64_directory() {
    let mut bytes = zip64_archive();
    let end = bytes.len() - 22;
    bytes[end + 8..end + 12].copy_from_slice(&2001u16.to_le_bytes().repeat(2));
    bytes[end + 12..end + 20].fill(0);
    assert_code(read_zip(&bytes), "plugin-invalid-package");
}

#[test]
fn zip64_sentinel_without_locator_is_rejected() {
    let mut bytes = zip_entries(&minimal_entries(&valid_manifest()));
    let end = bytes.len() - 22;
    bytes[end + 10..end + 12].fill(255);
    assert_code(read_zip(&bytes), "plugin-invalid-package");
}

fn valid_manifest() -> String {
    manifest("1.0.0", &["storage"], &[])
}

fn with_main(extra: Vec<(&str, &[u8])>) -> Vec<(String, Vec<u8>)> {
    let mut entries = minimal_entries(&valid_manifest());
    for (name, bytes) in extra {
        entries.push((name.to_string(), bytes.to_vec()));
    }
    entries
}

/// Runs a ZIP through preview and asserts it is refused and nothing was written.
fn refuse_zip(bytes: Vec<u8>, code: &str) {
    let root = TempDir::new().expect("root");
    let clock = ManualClock::starting_at(0);
    let mut store = store_with_clock(root.path(), "binding-a", &clock);
    assert_code(store.preview_zip_bytes(&bytes), code);
    assert!(
        root_is_empty(root.path()),
        "refused archive left files behind"
    );
}

fn zip_entries(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let refs: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    zip_files(&refs)
}

#[test]
fn accepts_a_minimal_zip_package() {
    let root = TempDir::new().expect("root");
    let clock = ManualClock::starting_at(0);
    let mut store = store_with_clock(root.path(), "binding-a", &clock);
    let preview = store
        .preview_zip_bytes(&zip_entries(&minimal_entries(&valid_manifest())))
        .expect("valid package previews");
    assert_eq!(preview.file_count, 2);
    assert_eq!(preview.tree_hash.len(), 64);
}

#[test]
fn refuses_parent_directory_traversal() {
    for name in ["../evil.js", "a/../../x.js", "a/./b.js"] {
        refuse_zip(
            zip_with(|w| {
                w.start_file(name, deflated()).unwrap();
                w.write_all(b"x").unwrap();
            }),
            "plugin-invalid-package",
        );
    }
}

#[test]
fn refuses_absolute_and_drive_paths() {
    for name in ["/etc/passwd", "C:/x.js", "C:x.js"] {
        refuse_zip(
            zip_with(|w| {
                w.start_file(name, deflated()).unwrap();
                w.write_all(b"x").unwrap();
            }),
            "plugin-invalid-package",
        );
    }
}

#[test]
fn refuses_backslash_names_and_empty_components() {
    for name in ["a\\b.js", "a//b.js"] {
        refuse_zip(
            zip_with(|w| {
                w.start_file(name, deflated()).unwrap();
                w.write_all(b"x").unwrap();
            }),
            "plugin-invalid-package",
        );
    }
}

#[test]
fn refuses_symbolic_links() {
    let bytes = zip_with(|w| {
        w.add_symlink("link.js", "main.js", deflated()).unwrap();
    });
    refuse_zip(bytes, "plugin-invalid-package");
}

#[test]
fn refuses_duplicate_names() {
    // The ZIP writer refuses duplicate names, so write a second entry under a same-length name and
    // rewrite its bytes (local and central header) to the first name.
    let mut entries = minimal_entries(&valid_manifest());
    entries.push(("main.jx".to_string(), b"second".to_vec()));
    let mut bytes = zip_entries(&entries);
    replace_bytes(&mut bytes, b"main.jx", b"main.js");
    refuse_zip(bytes, "plugin-invalid-package");
}

#[test]
fn refuses_case_colliding_names() {
    let entries = with_main(vec![("Main.js", b"x".as_slice())]);
    refuse_zip(zip_entries(&entries), "plugin-invalid-package");
}

#[test]
fn refuses_nfd_names() {
    // "é" written as e + combining acute is not NFC.
    let entries = with_main(vec![("assets/cafe\u{301}.png", b"x".as_slice())]);
    refuse_zip(zip_entries(&entries), "plugin-invalid-package");
}

#[test]
fn refuses_windows_reserved_names() {
    for name in ["CON.js", "aux/x.js", "lpt1.txt", "nul"] {
        refuse_zip(
            zip_with(|w| {
                w.start_file(name, deflated()).unwrap();
                w.write_all(b"x").unwrap();
            }),
            "plugin-invalid-package",
        );
    }
}

#[test]
fn refuses_file_that_is_also_a_folder() {
    let entries = with_main(vec![
        ("notes", b"file".as_slice()),
        ("notes/inner.txt", b"x".as_slice()),
    ]);
    refuse_zip(zip_entries(&entries), "plugin-invalid-package");
}

#[test]
fn refuses_encrypted_entries() {
    let mut bytes = zip_entries(&minimal_entries(&valid_manifest()));
    mark_encrypted(&mut bytes);
    refuse_zip(bytes, "plugin-invalid-package");
}

#[test]
fn refuses_non_deflate_entries() {
    let bytes = zip_with(|w| {
        w.start_file("main.js", stored()).unwrap();
        w.write_all(MAIN_JS.as_bytes()).unwrap();
        w.start_file("peppy-plugin.json", stored()).unwrap();
        w.write_all(valid_manifest().as_bytes()).unwrap();
    });
    refuse_zip(bytes, "plugin-invalid-package");
}

#[test]
fn refuses_an_entry_over_4_mib() {
    let big = vec![b'a'; 4 * MB + 1];
    let entries = with_main(vec![("assets/big.png", big.as_slice())]);
    refuse_zip(zip_entries(&entries), "plugin-limit");
}

#[test]
fn refuses_more_than_40_mib_unpacked() {
    // Eleven 4 MiB entries: each is allowed, the total is not. Zeros compress well, so the archive stays small.
    let chunk = vec![0u8; 4 * MB];
    let mut entries = minimal_entries(&valid_manifest());
    for i in 0..11 {
        entries.push((format!("data/chunk{i}.bin"), chunk.clone()));
    }
    refuse_zip(zip_entries(&entries), "plugin-limit");
}

#[test]
fn refuses_more_than_500_files() {
    let mut entries = minimal_entries(&valid_manifest());
    for i in 0..499 {
        entries.push((format!("data/f{i}.txt"), b"x".to_vec()));
    }
    refuse_zip(zip_entries(&entries), "plugin-limit");
}

#[test]
fn refuses_an_archive_over_128_mib_before_parsing() {
    let root = TempDir::new().expect("root");
    let clock = ManualClock::starting_at(0);
    let mut store = store_with_clock(root.path(), "binding-a", &clock);
    let too_big = vec![0u8; 128 * MB + 1];
    assert_code(store.preview_zip_bytes(&too_big), "plugin-limit");
    assert!(root_is_empty(root.path()));
}

#[test]
fn refuses_non_zip_bytes() {
    refuse_zip(b"this is not a zip".to_vec(), "plugin-invalid-package");
}

#[test]
fn refuses_a_package_without_manifest_or_main() {
    refuse_zip(
        zip_files(&[("main.js", MAIN_JS.as_bytes())]),
        "plugin-invalid-package",
    );
    refuse_zip(
        zip_files(&[("peppy-plugin.json", valid_manifest().as_bytes())]),
        "plugin-invalid-package",
    );
}

#[test]
fn refuses_invalid_manifest_json_and_unknown_fields() {
    let bad_json = b"{ not json";
    refuse_zip(
        zip_files(&[
            ("peppy-plugin.json", bad_json.as_slice()),
            ("main.js", MAIN_JS.as_bytes()),
        ]),
        "plugin-invalid-package",
    );
    let mut value: serde_json::Value = serde_json::from_str(&valid_manifest()).unwrap();
    value["surprise"] = serde_json::json!(true);
    refuse_zip(
        zip_entries(&minimal_entries(&value.to_string())),
        "plugin-invalid-package",
    );
}

#[test]
fn refuses_icon_that_is_not_an_image() {
    let manifest_json = serde_json::json!({
        "id": "com.example.notes", "name": "Notes", "version": "1.0.0", "apiVersion": 1,
        "main": "main.js", "icon": "assets/icon.png", "permissions": [], "origins": [],
        "contributes": { "views": [{ "id": "inbox", "title": "Inbox" }] }
    })
    .to_string();
    let entries = vec![
        ("peppy-plugin.json".to_string(), manifest_json.into_bytes()),
        ("main.js".to_string(), MAIN_JS.as_bytes().to_vec()),
        ("assets/icon.png".to_string(), b"<svg></svg>".to_vec()),
    ];
    refuse_zip(zip_entries(&entries), "plugin-invalid-package");
}

#[test]
fn refuses_non_image_assets() {
    let entries = with_main(vec![("assets/notes.txt", b"hello".as_slice())]);
    refuse_zip(zip_entries(&entries), "plugin-invalid-package");
}

#[test]
fn refuses_oversize_icon() {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.resize(256 * 1024 + 1, 0);
    let manifest_json = serde_json::json!({
        "id": "com.example.notes", "name": "Notes", "version": "1.0.0", "apiVersion": 1,
        "main": "main.js", "icon": "assets/icon.png", "permissions": [], "origins": [],
        "contributes": { "views": [{ "id": "inbox", "title": "Inbox" }] }
    })
    .to_string();
    let entries = vec![
        ("peppy-plugin.json".to_string(), manifest_json.into_bytes()),
        ("main.js".to_string(), MAIN_JS.as_bytes().to_vec()),
        ("assets/icon.png".to_string(), png),
    ];
    refuse_zip(zip_entries(&entries), "plugin-limit");
}

#[test]
fn folder_refuses_file_over_4_mib() {
    let dir = TempDir::new().expect("dir");
    let mut entries = minimal_entries(&valid_manifest());
    entries.push(("assets/big.bin".to_string(), vec![0u8; 4 * MB + 1]));
    write_folder(dir.path(), &entries);
    assert_code(read_folder(dir.path()), "plugin-limit");
}

#[test]
fn refuses_names_that_collide_after_case_folding() {
    // Built in memory: a case-insensitive volume (macOS default) cannot hold both spellings on disk.
    let mut files: Vec<PackageFile> = minimal_entries(&valid_manifest())
        .into_iter()
        .map(|(path, bytes)| PackageFile { path, bytes })
        .collect();
    files.push(PackageFile {
        path: "MAIN.JS".into(),
        bytes: b"other".to_vec(),
    });
    assert_code(validate_files(files), "plugin-invalid-package");
}

#[cfg(unix)]
#[test]
fn folder_refuses_symbolic_links() {
    let dir = TempDir::new().expect("dir");
    write_folder(dir.path(), &minimal_entries(&valid_manifest()));
    std::os::unix::fs::symlink(dir.path().join("main.js"), dir.path().join("alias.js"))
        .expect("link");
    assert_code(read_folder(dir.path()), "plugin-invalid-package");
}

#[cfg(unix)]
#[test]
fn folder_refuses_non_regular_files() {
    let dir = TempDir::new().expect("dir");
    write_folder(dir.path(), &minimal_entries(&valid_manifest()));
    let _socket = std::os::unix::net::UnixListener::bind(dir.path().join("sock")).expect("socket");
    assert_code(read_folder(dir.path()), "plugin-invalid-package");
}

#[test]
fn folder_refuses_more_than_500_files() {
    let dir = TempDir::new().expect("dir");
    let mut entries = minimal_entries(&valid_manifest());
    for i in 0..499 {
        entries.push((format!("data/f{i}.txt"), b"x".to_vec()));
    }
    write_folder(dir.path(), &entries);
    assert_code(read_folder(dir.path()), "plugin-limit");
}

#[test]
fn folder_preview_accepts_valid_package_and_refuses_bad_one_without_writes() {
    let dir = TempDir::new().expect("dir");
    write_folder(dir.path(), &minimal_entries(&valid_manifest()));
    let root = TempDir::new().expect("root");
    let clock = ManualClock::starting_at(0);
    let mut store: PluginStore = store_with_clock(root.path(), "binding-a", &clock);
    store
        .preview_folder(dir.path())
        .expect("valid folder previews");

    let bad = TempDir::new().expect("bad");
    write_folder(
        bad.path(),
        &[("main.js".to_string(), MAIN_JS.as_bytes().to_vec())],
    );
    assert_code(store.preview_folder(bad.path()), "plugin-invalid-package");
    assert!(root_is_empty(root.path()));
}

#[test]
fn read_zip_returns_files_in_archive_order_without_directories() {
    let bytes = zip_with(|w| {
        w.add_directory("assets/", deflated()).unwrap();
        w.start_file("main.js", deflated()).unwrap();
        w.write_all(b"x").unwrap();
    });
    let files: Vec<PackageFile> = read_zip(&bytes).expect("reads");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "main.js");
}
