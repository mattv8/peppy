use peppy_plugin_package::{read_zip, validate_files};
use std::path::PathBuf;

/// Checks the desktop reader's view of an external ZIP: it parses, validates, carries the expected
/// plugin ID, and excludes the server subtree. Store admission is not exercised here, since an
/// unsigned official package is correctly refused by preview.
#[test]
fn external_combined_package_is_accepted_by_desktop_reader() {
    let Some(path) = std::env::var_os("PEPPY_PLUGIN_PACKAGE") else {
        eprintln!("PEPPY_PLUGIN_PACKAGE not set; skipping external package check");
        return;
    };
    let bytes = std::fs::read(PathBuf::from(path)).expect("external ZIP is readable");
    let files = read_zip(&bytes).expect("external ZIP reads");
    let package = validate_files(files).expect("external ZIP validates");
    if let Ok(expected) = std::env::var("PEPPY_PLUGIN_ID") {
        assert_eq!(package.manifest.id, expected);
    }
    assert!(!package.files.is_empty());
    assert!(
        package
            .files
            .iter()
            .all(|file| !file.path.starts_with("server/"))
    );
}
