//! Folder packages may not contain hard links: a second name for an outside file would let the
//! reader read bytes the package does not own.

#![cfg(unix)]

mod support;

use peppy_plugin_package::{PluginStore, read_folder};
use std::fs;
use support::*;
use tempfile::TempDir;

#[test]
fn a_hard_linked_package_file_is_refused() {
    let root = TempDir::new().expect("root");
    let sources = TempDir::new().expect("sources");
    let outside = sources.path().join("outside.txt");
    fs::write(&outside, b"not part of the package").expect("write outside");

    let folder = sources.path().join("linked");
    write_folder(
        &folder,
        &minimal_entries(&manifest_for("com.example.notes", "1.0.0", &[])),
    );
    fs::hard_link(&outside, folder.join("extra.js")).expect("hard link");

    assert_code(read_folder(&folder), "plugin-invalid-package");
    let clock = ManualClock::starting_at(1);
    let mut store: PluginStore = store_with_clock(root.path(), "binding-a", &clock);
    assert_code(store.preview_folder(&folder), "plugin-invalid-package");
}
