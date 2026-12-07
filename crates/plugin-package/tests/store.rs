//! Store lifecycle: previews, single-use ids, expiry, install kinds, downgrade, state and remove.

mod support;

use peppy_plugin_api::{InstallKind, InstallWarning, Permission};
use peppy_plugin_package::{PluginStore, tree_hash};
use std::fs;
use std::path::PathBuf;
use support::*;
use tempfile::TempDir;

const TEN_MINUTES: u64 = 10 * 60 * 1000;

/// A store root, a separate source folder for packages, and a clock the test moves by hand.
struct Fixture {
    root: TempDir,
    sources: TempDir,
    clock: ManualClock,
}

impl Fixture {
    fn new() -> Self {
        Self {
            root: TempDir::new().expect("root"),
            sources: TempDir::new().expect("sources"),
            clock: ManualClock::starting_at(1_000_000),
        }
    }

    fn store(&self, binding: &str) -> PluginStore {
        store_with_clock(self.root.path(), binding, &self.clock)
    }

    /// Writes a folder package (manifest, main.js and extra files) and returns its path.
    fn folder(&self, name: &str, manifest_json: &str) -> PathBuf {
        let dir = self.sources.path().join(name);
        write_folder(&dir, &minimal_entries(manifest_json));
        dir
    }
}

#[test]
fn new_package_previews_as_new_and_requires_approval() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let folder = fx.folder(
        "new",
        &manifest(
            "1.0.0",
            &["messages:read:open", "storage"],
            &["https://api.example.com"],
        ),
    );
    let preview = store.preview_folder(&folder).expect("preview");

    assert_eq!(preview.kind, InstallKind::New);
    assert!(preview.requires_approval);
    assert!(preview.current.is_none());
    assert_eq!(preview.tree_hash.len(), 64);
    assert_eq!(preview.file_count, 2);
    assert!(preview.warnings.contains(&InstallWarning::Unsigned));
    assert!(preview.warnings.contains(&InstallWarning::NetworkAccess));
    assert!(
        preview
            .warnings
            .contains(&InstallWarning::ReadsOpenConversation)
    );
    assert!(!preview.warnings.contains(&InstallWarning::ReadsAllMessages));
    assert_eq!(preview.added.permissions.len(), 2);
    assert!(
        preview
            .added
            .contributions
            .contains(&"views:inbox".to_string())
    );
    assert_eq!(preview.preview_id.len(), 32);
}

#[test]
fn preview_icon_is_returned_as_data_url() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let manifest_json = serde_json::json!({
        "id": "com.example.notes", "name": "Notes", "version": "1.0.0", "apiVersion": 1,
        "main": "main.js", "icon": "assets/icon.png", "permissions": [], "origins": [],
        "contributes": { "views": [{ "id": "inbox", "title": "Inbox" }] }
    })
    .to_string();
    let dir = fx.sources.path().join("icon");
    let mut entries = minimal_entries(&manifest_json);
    entries.push((
        "assets/icon.png".to_string(),
        b"\x89PNG\r\n\x1a\nrest".to_vec(),
    ));
    write_folder(&dir, &entries);

    let preview = store.preview_folder(&dir).expect("preview");
    assert!(
        preview
            .icon_data_url
            .expect("icon")
            .starts_with("data:image/png;base64,")
    );
}

#[test]
fn install_round_trips_through_list_and_load() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let folder = fx.folder("rt", &manifest("1.0.0", &["storage"], &[]));
    let preview = store.preview_folder(&folder).expect("preview");
    let installed = store.install(&preview.preview_id).expect("install");

    assert!(installed.enabled);
    assert_eq!(installed.tree_hash, preview.tree_hash);
    assert_eq!(installed.manifest.id, "com.example.notes");

    let listed = store.list().expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].tree_hash, preview.tree_hash);

    let loaded = store.load("com.example.notes").expect("load");
    assert_eq!(loaded.tree_hash, preview.tree_hash);
    assert_eq!(loaded.files.len(), 2);
    let names: Vec<&str> = loaded.files.iter().map(|f| f.path.as_str()).collect();
    assert!(names.contains(&"main.js") && names.contains(&"peppy-plugin.json"));
    assert_eq!(tree_hash(&loaded.files), loaded.tree_hash);
}

#[test]
fn stale_preview_does_not_retire_after_disable() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let mut other = fx.store("binding-a");
    let folder = fx.folder("baseline", &manifest("1.0.0", &["storage"], &[]));
    let first = store.preview_folder(&folder).unwrap();
    store.install(&first.preview_id).unwrap();
    let preview = store.preview_folder(&folder).unwrap();
    other.set_enabled("com.example.notes", false).unwrap();
    let mut called = false;
    assert!(
        store
            .install_with(&preview.preview_id, || called = true)
            .is_err()
    );
    assert!(!called);
}

#[test]
fn identical_install_does_not_retire() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let folder = fx.folder("same", &manifest("1.0.0", &["storage"], &[]));
    let first = store.preview_folder(&folder).unwrap();
    store.install(&first.preview_id).unwrap();
    let preview = store.preview_folder(&folder).unwrap();
    let mut called = false;
    store
        .install_with(&preview.preview_id, || called = true)
        .unwrap();
    assert!(!called);
}

#[test]
fn mutation_calls_before_write() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let folder = fx.folder("new-callback", &manifest("1.0.0", &["storage"], &[]));
    let preview = store.preview_folder(&folder).unwrap();
    let mut called = false;
    store
        .install_with(&preview.preview_id, || called = true)
        .unwrap();
    assert!(called);
}

#[test]
fn missing_target_does_not_call_mutation_callbacks() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let mut called = false;
    assert!(
        store
            .set_enabled_with("com.example.missing", false, || called = true)
            .is_err()
    );
    assert!(!called);
    assert!(
        store
            .remove_with("com.example.missing", || called = true)
            .is_err()
    );
    assert!(!called);
}

#[test]
fn identical_reinstall_does_not_recreate_preview_baseline() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let mut other = fx.store("binding-a");
    let folder = fx.folder("reinstall", &manifest("1.0.0", &["storage"], &[]));
    let first = store.preview_folder(&folder).unwrap();
    store.install(&first.preview_id).unwrap();
    let stale = store.preview_folder(&folder).unwrap();
    other.remove("com.example.notes").unwrap();
    let replacement = other.preview_folder(&folder).unwrap();
    other.install(&replacement.preview_id).unwrap();
    let mut called = false;
    assert!(
        store
            .install_with(&stale.preview_id, || called = true)
            .is_err()
    );
    assert!(!called);
}

#[test]
fn preview_ids_are_single_use() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let folder = fx.folder("once", &manifest("1.0.0", &["storage"], &[]));
    let preview = store.preview_folder(&folder).expect("preview");
    store.install(&preview.preview_id).expect("first install");
    assert_code(store.install(&preview.preview_id), "plugin-preview-expired");
}

#[test]
fn unknown_preview_id_is_refused() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    assert_code(
        store.install("0123456789abcdef0123456789abcdef"),
        "plugin-preview-expired",
    );
}

#[test]
fn preview_expires_at_ten_minutes() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let folder = fx.folder("expiry", &manifest("1.0.0", &["storage"], &[]));
    let preview = store.preview_folder(&folder).expect("preview");
    fx.clock.advance(TEN_MINUTES);
    assert_code(store.install(&preview.preview_id), "plugin-preview-expired");
}

#[test]
fn preview_one_millisecond_before_expiry_installs() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let folder = fx.folder("edge", &manifest("1.0.0", &["storage"], &[]));
    let preview = store.preview_folder(&folder).expect("preview");
    fx.clock.advance(TEN_MINUTES - 1);
    store.install(&preview.preview_id).expect("still valid");
}

#[test]
fn identical_tree_previews_as_same_and_install_is_a_no_op() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let folder = fx.folder("same", &manifest("1.0.0", &["storage"], &[]));
    let first = store.preview_folder(&folder).expect("preview");
    store.install(&first.preview_id).expect("install");
    let again = store.preview_folder(&folder).expect("preview again");
    assert_eq!(again.kind, InstallKind::Same);
    assert!(!again.requires_approval);
    assert!(again.current.is_some());
    let before = store.list().expect("list");
    store.install(&again.preview_id).expect("no-op install");
    assert_eq!(store.list().expect("list"), before);
}

#[test]
fn update_with_new_permission_needs_approval() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let v1 = fx.folder("v1", &manifest("1.0.0", &["storage"], &[]));
    let p1 = store.preview_folder(&v1).expect("preview");
    store.install(&p1.preview_id).expect("install");

    let v2 = fx.folder(
        "v2",
        &manifest("1.1.0", &["storage", "messages:read:all"], &[]),
    );
    let p2 = store.preview_folder(&v2).expect("preview update");
    assert_eq!(p2.kind, InstallKind::Update);
    assert!(p2.requires_approval);
    assert_eq!(p2.added.permissions, vec![Permission::MessagesReadAll]);
    assert!(p2.removed.permissions.is_empty());
    assert!(p2.warnings.contains(&InstallWarning::ReadsAllMessages));
    assert_eq!(p2.current.expect("current").version, "1.0.0");
}

#[test]
fn update_that_only_changes_code_does_not_need_approval() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let v1 = fx.folder("code1", &manifest("1.0.0", &["storage"], &[]));
    let p1 = store.preview_folder(&v1).expect("preview");
    store.install(&p1.preview_id).expect("install");

    let v2 = fx.folder("code2", &manifest("1.0.1", &["storage"], &[]));
    fs::write(
        v2.join("main.js"),
        "peppy.register({ views: { inbox: { render(ctx) { return {}; } } } }); // patched",
    )
    .expect("write");
    let p2 = store.preview_folder(&v2).expect("preview");
    assert_eq!(p2.kind, InstallKind::Update);
    assert!(!p2.requires_approval);
}

#[test]
fn phone_permissions_add_their_own_install_warnings() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let rules_only = fx.folder("rules-only", &manifest("1.0.0", &["phone:rules"], &[]));
    let preview = store.preview_folder(&rules_only).expect("preview");
    assert!(preview.warnings.contains(&InstallWarning::PhoneRules));
    assert!(!preview.warnings.contains(&InstallWarning::PhoneSends));

    let with_sends = fx.folder(
        "with-sends",
        &manifest("1.0.0", &["phone:rules", "phone:sends"], &[]),
    );
    let preview = store.preview_folder(&with_sends).expect("preview");
    assert!(preview.warnings.contains(&InstallWarning::PhoneRules));
    assert!(preview.warnings.contains(&InstallWarning::PhoneSends));
}

#[test]
fn update_adding_phone_sends_requires_approval() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let v1 = fx.folder("sends1", &manifest("1.0.0", &["phone:rules"], &[]));
    let p1 = store.preview_folder(&v1).expect("preview");
    store.install(&p1.preview_id).expect("install");

    let v2 = fx.folder(
        "sends2",
        &manifest("1.1.0", &["phone:rules", "phone:sends"], &[]),
    );
    let p2 = store.preview_folder(&v2).expect("preview update");
    assert_eq!(p2.kind, InstallKind::Update);
    assert!(p2.requires_approval);
    assert_eq!(p2.added.permissions, vec![Permission::PhoneSends]);
    assert!(p2.removed.permissions.is_empty());
    assert!(p2.warnings.contains(&InstallWarning::PhoneSends));
}

#[test]
fn update_removing_a_permission_reports_removed_without_approval() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let v1 = fx.folder("rm1", &manifest("1.0.0", &["storage", "media:read"], &[]));
    let p1 = store.preview_folder(&v1).expect("preview");
    store.install(&p1.preview_id).expect("install");
    let v2 = fx.folder("rm2", &manifest("1.0.1", &["storage"], &[]));
    let p2 = store.preview_folder(&v2).expect("preview");
    assert_eq!(p2.removed.permissions, vec![Permission::MediaRead]);
    assert!(!p2.requires_approval);
}

#[test]
fn lower_version_is_refused_without_a_preview() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let v2 = fx.folder("down2", &manifest("2.0.0", &["storage"], &[]));
    let p2 = store.preview_folder(&v2).expect("preview");
    store.install(&p2.preview_id).expect("install");

    let v1 = fx.folder("down1", &manifest("1.9.9", &["storage"], &[]));
    assert_code(store.preview_folder(&v1), "plugin-downgrade");
}

#[test]
fn set_enabled_round_trips_and_survives_update() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let v1 = fx.folder("en1", &manifest("1.0.0", &["storage"], &[]));
    let p1 = store.preview_folder(&v1).expect("preview");
    store.install(&p1.preview_id).expect("install");

    store
        .set_enabled("com.example.notes", false)
        .expect("disable");
    assert!(!store.list().expect("list")[0].enabled);

    let v2 = fx.folder("en2", &manifest("1.0.1", &["storage"], &[]));
    let p2 = store.preview_folder(&v2).expect("preview");
    store.install(&p2.preview_id).expect("update");
    assert!(
        !store.list().expect("list")[0].enabled,
        "update keeps the disabled state"
    );

    store
        .set_enabled("com.example.notes", true)
        .expect("enable");
    assert!(store.list().expect("list")[0].enabled);
}

#[test]
fn remove_deletes_files_and_registry_entry() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let folder = fx.folder("rem", &manifest("1.0.0", &["storage"], &[]));
    let preview = store.preview_folder(&folder).expect("preview");
    store.install(&preview.preview_id).expect("install");
    let plugin_dir = fx.root.path().join("binding-a").join("com.example.notes");
    assert!(plugin_dir.exists());

    store.remove("com.example.notes").expect("remove");
    assert!(!plugin_dir.exists());
    assert!(store.list().expect("list").is_empty());
    assert_code(store.load("com.example.notes"), "plugin-not-found");
    assert_code(store.remove("com.example.notes"), "plugin-not-found");
    assert_code(
        store.set_enabled("com.example.notes", true),
        "plugin-not-found",
    );
}

#[test]
fn change_under_an_unchanged_manifest_is_detected_on_load() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let folder = fx.folder("tamper", &manifest("1.0.0", &["storage"], &[]));
    let preview = store.preview_folder(&folder).expect("preview");
    store.install(&preview.preview_id).expect("install");

    let main = fx
        .root
        .path()
        .join("binding-a/com.example.notes/versions")
        .join(&preview.tree_hash)
        .join("main.js");
    fs::write(&main, "peppy.register({}); // injected").expect("tamper");
    assert_code(store.load("com.example.notes"), "plugin-invalid-package");
}

#[test]
fn added_file_under_an_unchanged_manifest_is_detected_on_load() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let folder = fx.folder("extra", &manifest("1.0.0", &["storage"], &[]));
    let preview = store.preview_folder(&folder).expect("preview");
    store.install(&preview.preview_id).expect("install");

    fs::write(
        fx.root
            .path()
            .join("binding-a/com.example.notes/versions")
            .join(&preview.tree_hash)
            .join("extra.js"),
        "x",
    )
    .expect("add");
    assert_code(store.load("com.example.notes"), "plugin-invalid-package");
}

#[test]
fn bindings_have_separate_registries() {
    let fx = Fixture::new();
    let mut a = fx.store("binding-a");
    let b = fx.store("binding-b");
    let folder = fx.folder("bind", &manifest("1.0.0", &["storage"], &[]));
    let preview = a.preview_folder(&folder).expect("preview");
    a.install(&preview.preview_id).expect("install");
    assert_eq!(a.list().expect("list").len(), 1);
    assert!(b.list().expect("list").is_empty());
    assert_code(b.load("com.example.notes"), "plugin-not-found");
}

#[test]
fn rejects_path_like_bindings_and_plugin_ids() {
    let fx = Fixture::new();
    assert!(
        PluginStore::open_with_clock(
            fx.root.path(),
            "../escape",
            GRANT_KEY,
            Box::new(fx.clock.clone())
        )
        .is_err()
    );
    let store = fx.store("binding-a");
    assert_code(store.load("../../etc"), "plugin-not-found");
    assert_code(store.load("com.example..notes"), "plugin-not-found");
}

#[test]
fn preview_zip_installs_the_same_tree_as_the_folder() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let entries = minimal_entries(&manifest("1.0.0", &["storage"], &[]));
    let refs: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    let zip_path = fx.sources.path().join("package.zip");
    fs::write(&zip_path, zip_files(&refs)).expect("write zip");

    let from_zip = store.preview_zip(&zip_path).expect("zip preview");
    let folder = fx.folder("zipcmp", &manifest("1.0.0", &["storage"], &[]));
    let from_folder = store.preview_folder(&folder).expect("folder preview");
    assert_eq!(from_zip.tree_hash, from_folder.tree_hash);
    store
        .install(&from_zip.preview_id)
        .expect("install from zip");
}

#[test]
fn pending_previews_are_bounded_and_the_oldest_is_evicted() {
    let fx = Fixture::new();
    let mut store = fx.store("binding-a");
    let folder = fx.folder("many", &manifest("1.0.0", &["storage"], &[]));
    let first = store.preview_folder(&folder).expect("first");
    for _ in 0..8 {
        store.preview_folder(&folder).expect("more previews");
    }
    assert_code(store.install(&first.preview_id), "plugin-preview-expired");
}
