use peppy_plugin_package::PluginStore;
use std::path::PathBuf;

#[test]
fn external_combined_package_is_accepted_by_desktop_reader() {
    let Some(path) = std::env::var_os("PEPPY_PLUGIN_PACKAGE") else {
        eprintln!("PEPPY_PLUGIN_PACKAGE not set; skipping external package check");
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open(root.path(), "external-package-test", [7; 32]).unwrap();
    let preview = store
        .preview_zip(&PathBuf::from(path))
        .expect("external ZIP previews");
    if let Ok(expected) = std::env::var("PEPPY_PLUGIN_ID") {
        assert_eq!(preview.manifest.id, expected);
    }
    let entry = store
        .install(&preview.preview_id)
        .expect("external ZIP installs");
    let installed = store.load(&entry.manifest.id).unwrap();
    assert!(
        installed
            .files
            .iter()
            .all(|file| !file.path.starts_with("server/"))
    );
    assert_eq!(installed.files.len(), preview.file_count as usize);
}
