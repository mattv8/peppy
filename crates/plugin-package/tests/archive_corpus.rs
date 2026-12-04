//! Archive and folder corpus: every refused shape from spec §4 and §6. Each case must fail with
//! the documented code and leave the store root empty.

mod support;

use peppy_plugin_package::{PackageFile, PluginStore, read_folder, read_zip, validate_files};
use std::io::Write;
use support::*;
use tempfile::TempDir;

const MB: usize = 1024 * 1024;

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
fn refuses_an_archive_over_20_mib_before_parsing() {
    let root = TempDir::new().expect("root");
    let clock = ManualClock::starting_at(0);
    let mut store = store_with_clock(root.path(), "binding-a", &clock);
    let too_big = vec![0u8; 20 * MB + 1];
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
