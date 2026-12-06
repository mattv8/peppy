//! Authenticated registry and grant records, pointer integrity, updates, previews, removal and
//! concurrent stores.

mod support;

use peppy_plugin_api::InstallKind;
use peppy_plugin_package::{GrantFreshness, PluginStore, read_folder, tree_hash};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use support::*;
use tempfile::TempDir;

const NOTES: &str = "com.example.notes";
const OTHER: &str = "com.example.other";

#[derive(Clone, Default)]
struct MemoryFreshness(Arc<Mutex<HashMap<String, Vec<u8>>>>);

struct UncertainFreshness {
    inner: MemoryFreshness,
    fail: Arc<AtomicBool>,
}

struct RejectFreshness {
    inner: MemoryFreshness,
    fail: Arc<AtomicBool>,
}

struct UnavailableRead {
    inner: MemoryFreshness,
    unavailable: Arc<AtomicBool>,
}

impl GrantFreshness for UnavailableRead {
    fn get(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("read unavailable"));
        }
        self.inner.get(id)
    }

    fn set(&self, id: &str, value: &[u8]) -> std::io::Result<()> {
        self.inner.set(id, value)?;
        self.unavailable.store(true, Ordering::SeqCst);
        Err(std::io::Error::other("uncertain write"))
    }
}

impl GrantFreshness for RejectFreshness {
    fn get(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.inner.get(id)
    }

    fn set(&self, id: &str, value: &[u8]) -> std::io::Result<()> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("write rejected"));
        }
        self.inner.set(id, value)
    }
}

impl GrantFreshness for UncertainFreshness {
    fn get(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.inner.get(id)
    }

    fn set(&self, id: &str, value: &[u8]) -> std::io::Result<()> {
        self.inner.set(id, value)?;
        if self.fail.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("uncertain write"));
        }
        Ok(())
    }
}

impl GrantFreshness for MemoryFreshness {
    fn get(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }

    fn set(&self, id: &str, value: &[u8]) -> std::io::Result<()> {
        self.0.lock().unwrap().insert(id.to_owned(), value.to_vec());
        Ok(())
    }
}

#[test]
fn restored_registry_cannot_undo_disable() {
    let env = Env::new();
    let freshness = MemoryFreshness::default();
    let mut store = PluginStore::open_protected(
        env.root.path(),
        "binding-a",
        GRANT_KEY,
        Box::new(freshness.clone()),
    )
    .unwrap();
    env.install(&mut store, "orig", NOTES, "1.0.0", &["storage"]);
    let index = env.binding_dir("binding-a").join(".registry/index.json");
    let old = fs::read(&index).unwrap();
    store.set_enabled(NOTES, false).unwrap();
    fs::write(index, old).unwrap();
    assert!(!store.list().unwrap()[0].approved);
}

#[test]
fn restored_registry_cannot_undo_enable() {
    let env = Env::new();
    let freshness = MemoryFreshness::default();
    let mut store =
        PluginStore::open_protected(env.root.path(), "binding-a", GRANT_KEY, Box::new(freshness))
            .unwrap();
    env.install(&mut store, "orig", NOTES, "1.0.0", &["storage"]);
    store.set_enabled(NOTES, false).unwrap();
    let index = env.binding_dir("binding-a").join(".registry/index.json");
    let old = fs::read(&index).unwrap();
    store.set_enabled(NOTES, true).unwrap();
    fs::write(index, old).unwrap();
    assert!(!store.list().unwrap()[0].approved);
}

#[test]
fn legacy_record_requires_new_consent_in_protected_store() {
    let env = Env::new();
    let mut legacy = env.store("binding-a");
    let folder = env.folder("orig", NOTES, "1.0.0", &["storage"]);
    let preview = legacy.preview_folder(&folder).unwrap();
    legacy.install(&preview.preview_id).unwrap();
    drop(legacy);
    let mut store = PluginStore::open_protected(
        env.root.path(),
        "binding-a",
        GRANT_KEY,
        Box::new(MemoryFreshness::default()),
    )
    .unwrap();
    assert!(!store.list().unwrap()[0].approved);
    assert!(store.preview_folder(&folder).unwrap().requires_approval);
}

#[test]
fn protected_records_survive_reopen_and_cannot_be_restored_after_removal() {
    let env = Env::new();
    let freshness = MemoryFreshness::default();
    let open = || {
        PluginStore::open_protected(
            env.root.path(),
            "binding-a",
            GRANT_KEY,
            Box::new(freshness.clone()),
        )
        .unwrap()
    };
    let mut store = open();
    env.install(&mut store, "orig", NOTES, "1.0.0", &["storage"]);
    let snapshot = env.sources.path().join("snapshot");
    copy_tree(&env.binding_dir("binding-a"), &snapshot);
    drop(store);
    let mut store = open();
    assert!(store.list().unwrap()[0].approved);
    store.remove(NOTES).unwrap();
    copy_tree(&snapshot, &env.binding_dir("binding-a"));
    assert!(!store.list().unwrap()[0].approved);
    assert!(store.load(NOTES).is_err());
}

#[test]
fn restored_expanded_grant_cannot_undo_shrink() {
    let env = Env::new();
    let freshness = MemoryFreshness::default();
    let mut store =
        PluginStore::open_protected(env.root.path(), "binding-a", GRANT_KEY, Box::new(freshness))
            .unwrap();
    env.install(
        &mut store,
        "old",
        NOTES,
        "1.0.0",
        &["storage", "contacts:read"],
    );
    let snapshot = env.sources.path().join("snapshot");
    copy_tree(&env.binding_dir("binding-a"), &snapshot);
    env.install(&mut store, "new", NOTES, "1.1.0", &["storage"]);
    copy_tree(&snapshot, &env.binding_dir("binding-a"));
    assert!(!store.list().unwrap()[0].approved);
    assert!(store.load(NOTES).is_err());
}

#[test]
fn uncertain_anchor_write_never_restores_the_old_grant() {
    let env = Env::new();
    let freshness = MemoryFreshness::default();
    let fail = Arc::new(AtomicBool::new(false));
    let mut store = PluginStore::open_protected(
        env.root.path(),
        "binding-a",
        GRANT_KEY,
        Box::new(UncertainFreshness {
            inner: freshness,
            fail: fail.clone(),
        }),
    )
    .unwrap();
    env.install(&mut store, "orig", NOTES, "1.0.0", &["storage"]);
    fail.store(true, Ordering::SeqCst);
    let mut retired = false;
    assert!(
        store
            .set_enabled_with(NOTES, false, || retired = true)
            .is_err()
    );
    assert!(retired);
    assert!(!store.list().unwrap()[0].approved);
    assert!(store.load(NOTES).is_err());
}

#[test]
fn removal_retires_before_uncertain_anchor_write() {
    let env = Env::new();
    let fail = Arc::new(AtomicBool::new(false));
    let mut store = PluginStore::open_protected(
        env.root.path(),
        "binding-a",
        GRANT_KEY,
        Box::new(UncertainFreshness {
            inner: MemoryFreshness::default(),
            fail: fail.clone(),
        }),
    )
    .unwrap();
    env.install(&mut store, "orig", NOTES, "1.0.0", &["storage"]);
    fail.store(true, Ordering::SeqCst);
    let mut retired = false;
    assert!(store.remove_with(NOTES, || retired = true).is_err());
    assert!(retired);
    assert!(store.load(NOTES).is_err());
}

#[test]
fn applied_anchor_write_recovers_disabled_record_after_restart() {
    let env = Env::new();
    let freshness = MemoryFreshness::default();
    let fail = Arc::new(AtomicBool::new(false));
    let open = || {
        PluginStore::open_protected(
            env.root.path(),
            "binding-a",
            GRANT_KEY,
            Box::new(UncertainFreshness {
                inner: freshness.clone(),
                fail: fail.clone(),
            }),
        )
        .unwrap()
    };
    let mut store = open();
    env.install(&mut store, "orig", NOTES, "1.0.0", &["storage"]);
    fail.store(true, Ordering::SeqCst);
    assert!(store.set_enabled(NOTES, false).is_err());
    drop(store);
    fail.store(false, Ordering::SeqCst);
    let reopened = open();
    let entry = &reopened.list().unwrap()[0];
    assert!(entry.approved);
    assert!(!entry.enabled);
}

#[test]
fn ambiguous_recovery_keeps_journal_until_protected_read_returns() {
    let env = Env::new();
    let freshness = MemoryFreshness::default();
    let mut initial = PluginStore::open_protected(
        env.root.path(),
        "binding-a",
        GRANT_KEY,
        Box::new(freshness.clone()),
    )
    .unwrap();
    env.install(&mut initial, "orig", NOTES, "1.0.0", &["storage"]);
    drop(initial);
    let unavailable = Arc::new(AtomicBool::new(false));
    let open = || {
        PluginStore::open_protected(
            env.root.path(),
            "binding-a",
            GRANT_KEY,
            Box::new(UnavailableRead {
                inner: freshness.clone(),
                unavailable: unavailable.clone(),
            }),
        )
    };
    let mut store = open().unwrap();
    assert!(store.set_enabled(NOTES, false).is_err());
    drop(store);
    assert!(open().is_err());
    assert!(open().is_err());
    unavailable.store(false, Ordering::SeqCst);
    let entry = open().unwrap().list().unwrap().remove(0);
    assert!(entry.approved && !entry.enabled);
}

#[test]
fn rejected_anchor_write_discards_staged_successor_on_restart() {
    let env = Env::new();
    let freshness = MemoryFreshness::default();
    let fail = Arc::new(AtomicBool::new(false));
    let open = || {
        PluginStore::open_protected(
            env.root.path(),
            "binding-a",
            GRANT_KEY,
            Box::new(RejectFreshness {
                inner: freshness.clone(),
                fail: fail.clone(),
            }),
        )
        .unwrap()
    };
    let mut store = open();
    env.install(&mut store, "orig", NOTES, "1.0.0", &["storage"]);
    fail.store(true, Ordering::SeqCst);
    assert!(store.set_enabled(NOTES, false).is_err());
    drop(store);
    let reopened = open();
    let entry = &reopened.list().unwrap()[0];
    assert!(entry.approved && entry.enabled);
}

#[test]
fn applied_removal_write_recovers_tombstone_after_restart() {
    let env = Env::new();
    let freshness = MemoryFreshness::default();
    let fail = Arc::new(AtomicBool::new(false));
    let open = || {
        PluginStore::open_protected(
            env.root.path(),
            "binding-a",
            GRANT_KEY,
            Box::new(UncertainFreshness {
                inner: freshness.clone(),
                fail: fail.clone(),
            }),
        )
        .unwrap()
    };
    let mut store = open();
    env.install(&mut store, "orig", NOTES, "1.0.0", &["storage"]);
    fail.store(true, Ordering::SeqCst);
    assert!(store.remove(NOTES).is_err());
    drop(store);
    fail.store(false, Ordering::SeqCst);
    assert!(open().list().unwrap().is_empty());
}

#[test]
fn applied_shrink_write_recovers_new_grants_after_restart() {
    let env = Env::new();
    let freshness = MemoryFreshness::default();
    let fail = Arc::new(AtomicBool::new(false));
    let open = || {
        PluginStore::open_protected(
            env.root.path(),
            "binding-a",
            GRANT_KEY,
            Box::new(UncertainFreshness {
                inner: freshness.clone(),
                fail: fail.clone(),
            }),
        )
        .unwrap()
    };
    let mut store = open();
    env.install(
        &mut store,
        "old",
        NOTES,
        "1.0.0",
        &["storage", "contacts:read"],
    );
    let folder = env.folder("new", NOTES, "1.1.0", &["storage"]);
    let preview = store.preview_folder(&folder).unwrap();
    fail.store(true, Ordering::SeqCst);
    assert!(store.install(&preview.preview_id).is_err());
    drop(store);
    fail.store(false, Ordering::SeqCst);
    let entry = open().list().unwrap().remove(0);
    assert!(entry.approved);
    assert_eq!(entry.tree_hash, preview.tree_hash);
    assert_eq!(entry.manifest.permissions.len(), 1);
}

#[test]
fn unsigned_revision_cannot_block_reapproval() {
    let env = Env::new();
    let freshness = MemoryFreshness::default();
    let mut store =
        PluginStore::open_protected(env.root.path(), "binding-a", GRANT_KEY, Box::new(freshness))
            .unwrap();
    let folder = env.folder("orig", NOTES, "1.0.0", &["storage"]);
    let preview = store.preview_folder(&folder).unwrap();
    store.install(&preview.preview_id).unwrap();
    env.edit_index("binding-a", |value| {
        value["plugins"][NOTES]["recordVersion"] = json!(u64::MAX)
    });
    let preview = store.preview_folder(&folder).unwrap();
    assert!(preview.requires_approval);
    store.install(&preview.preview_id).unwrap();
}

struct Env {
    root: TempDir,
    sources: TempDir,
    clock: ManualClock,
}

impl Env {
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

    fn binding_dir(&self, binding: &str) -> PathBuf {
        self.root.path().join(binding)
    }

    fn folder(&self, name: &str, id: &str, version: &str, permissions: &[&str]) -> PathBuf {
        let dir = self.sources.path().join(name);
        let entries = minimal_entries(&manifest_for(id, version, permissions));
        write_folder(&dir, &entries);
        dir
    }

    /// Installs `id` at `version` and returns the tree hash of what was installed.
    fn install(
        &self,
        store: &mut PluginStore,
        name: &str,
        id: &str,
        version: &str,
        permissions: &[&str],
    ) -> String {
        let folder = self.folder(name, id, version, permissions);
        let preview = store.preview_folder(&folder).expect("preview");
        store.install(&preview.preview_id).expect("install");
        preview.tree_hash
    }

    /// Rewrites the registry of `binding` as JSON, the way an attacker with file access could.
    fn edit_index(&self, binding: &str, edit: impl FnOnce(&mut Value)) {
        let path = self.binding_dir(binding).join(".registry/index.json");
        let mut value: Value =
            serde_json::from_slice(&fs::read(&path).expect("read")).expect("json");
        edit(&mut value);
        fs::write(path, serde_json::to_vec_pretty(&value).expect("encode")).expect("write");
    }
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}

#[test]
fn tampered_package_with_a_matching_plaintext_hash_is_refused() {
    let env = Env::new();
    let mut store = env.store("binding-a");
    let tree = env.install(&mut store, "orig", NOTES, "1.0.0", &["storage"]);

    // Forge a version folder whose name matches its own tampered bytes, then point the record
    // at it. The record's MAC was made over the original tree, so it no longer verifies.
    let versions = env.binding_dir("binding-a").join(NOTES).join("versions");
    let mut entries: Vec<(String, Vec<u8>)> = read_folder(&versions.join(&tree))
        .expect("read")
        .into_iter()
        .map(|file| (file.path, file.bytes))
        .collect();
    for (name, bytes) in &mut entries {
        if name == "main.js" {
            *bytes = b"peppy.register({ forged: true });".to_vec();
        }
    }
    let forged_dir = versions.join("forged");
    write_folder(&forged_dir, &entries);
    let forged_tree = tree_hash(&read_folder(&forged_dir).expect("read forged"));
    fs::rename(&forged_dir, versions.join(&forged_tree)).expect("rename");
    env.edit_index("binding-a", |index| {
        index["plugins"][NOTES]["treeHash"] = json!(forged_tree);
    });

    assert_code(store.load(NOTES), "plugin-invalid-package");
    assert!(!store.list().expect("list")[0].approved);
}

#[test]
fn altered_capability_in_the_registry_is_refused() {
    let env = Env::new();
    let mut store = env.store("binding-a");
    env.install(&mut store, "notes", NOTES, "1.0.0", &["storage"]);
    env.edit_index("binding-a", |index| {
        index["plugins"][NOTES]["permissions"] = json!(["storage", "messages:read:all"]);
    });

    assert_code(store.load(NOTES), "plugin-invalid-package");
    assert!(!store.list().expect("list")[0].approved);
}

#[test]
fn grant_records_cannot_be_swapped_between_plugins_or_bindings() {
    let env = Env::new();
    let mut store = env.store("binding-a");
    env.install(&mut store, "notes", NOTES, "1.0.0", &["storage"]);
    env.install(&mut store, "other", OTHER, "1.0.0", &["media:read"]);

    // Plugin swap: the notes record moved into the other plugin's slot.
    env.edit_index("binding-a", |index| {
        index["plugins"][OTHER] = index["plugins"][NOTES].clone();
    });
    assert_code(store.load(OTHER), "plugin-invalid-package");
    store.load(NOTES).expect("the untouched plugin still loads");

    // Binding swap: the same registry and folders copied under another binding.
    copy_tree(&env.binding_dir("binding-a"), &env.binding_dir("binding-b"));
    let other_binding = env.store("binding-b");
    assert_code(other_binding.load(NOTES), "plugin-invalid-package");
    assert!(
        other_binding
            .list()
            .expect("list")
            .iter()
            .all(|e| !e.approved)
    );
}

#[test]
fn legacy_or_unauthenticated_records_need_approval_and_never_load() {
    let env = Env::new();
    let mut store = env.store("binding-a");
    env.install(&mut store, "notes", NOTES, "1.0.0", &["storage"]);

    // A legacy record has no MAC at all.
    env.edit_index("binding-a", |index| {
        index["plugins"][NOTES]
            .as_object_mut()
            .expect("record")
            .remove("mac");
    });
    assert_code(store.load(NOTES), "plugin-invalid-package");
    assert!(!store.list().expect("list")[0].approved);

    // A forged MAC is no better.
    env.edit_index("binding-a", |index| {
        index["plugins"][NOTES]["mac"] = json!("00".repeat(32));
    });
    assert_code(store.load(NOTES), "plugin-invalid-package");
    assert!(!store.list().expect("list")[0].approved);
}

#[test]
fn a_preview_is_refused_once_the_installed_baseline_has_changed() {
    let env = Env::new();
    let mut store = env.store("binding-a");
    env.install(&mut store, "v1", NOTES, "1.0.0", &["storage", "media:read"]);

    // A removal-only update, previewed against the 1.0.0 baseline.
    let removal = env.folder("v2", NOTES, "1.0.1", &["storage"]);
    let stale = store.preview_folder(&removal).expect("preview");
    assert!(!stale.requires_approval);
    assert_eq!(stale.removed.permissions.len(), 1);

    // Another update lands first and changes the baseline.
    let wider = env.folder(
        "v3",
        NOTES,
        "1.1.0",
        &["storage", "media:read", "messages:read:all"],
    );
    let fresh = store.preview_folder(&wider).expect("preview");
    store.install(&fresh.preview_id).expect("install");

    assert_code(store.install(&stale.preview_id), "plugin-preview-expired");
    assert_eq!(store.list().expect("list")[0].manifest.version, "1.1.0");
}

#[test]
fn removing_a_plugin_invalidates_its_pending_previews() {
    let env = Env::new();
    let mut store = env.store("binding-a");
    env.install(&mut store, "v1", NOTES, "1.0.0", &["storage"]);
    let update = env.folder("v2", NOTES, "1.0.1", &["storage"]);
    let pending = store.preview_folder(&update).expect("preview");

    store.remove(NOTES).expect("remove");
    assert_code(store.install(&pending.preview_id), "plugin-preview-expired");

    let reinstall = store
        .preview_folder(&update)
        .expect("a fresh preview after removal");
    assert_eq!(reinstall.kind, InstallKind::New);
}

#[test]
fn plugin_storage_survives_an_update() {
    let env = Env::new();
    let mut store = env.store("binding-a");
    env.install(&mut store, "v1", NOTES, "1.0.0", &["storage"]);
    let storage = env.binding_dir("binding-a").join(NOTES).join("storage.bin");
    fs::write(&storage, b"kept across updates").expect("write storage");

    env.install(&mut store, "v2", NOTES, "1.0.1", &["storage"]);
    assert_eq!(
        fs::read(&storage).expect("read storage"),
        b"kept across updates"
    );
    assert_eq!(store.list().expect("list")[0].manifest.version, "1.0.1");
}

#[test]
fn listed_entries_carry_the_icon_data_url() {
    let env = Env::new();
    let mut store = env.store("binding-a");
    let manifest = json!({
        "id": NOTES, "name": "Notes", "version": "1.0.0", "apiVersion": 1,
        "main": "main.js", "icon": "assets/icon.png", "permissions": [], "origins": [],
        "contributes": { "views": [{ "id": "inbox", "title": "Inbox" }] }
    })
    .to_string();
    let dir = env.sources.path().join("icon");
    let mut entries = minimal_entries(&manifest);
    entries.push(("assets/icon.png".into(), b"\x89PNG\r\n\x1a\nrest".to_vec()));
    write_folder(&dir, &entries);
    let preview = store.preview_folder(&dir).expect("preview");
    store.install(&preview.preview_id).expect("install");

    let listed = store.list().expect("list");
    assert!(
        listed[0]
            .icon_data_url
            .as_deref()
            .is_some_and(|url| url.starts_with("data:image/png;base64,"))
    );
}

#[test]
fn two_stores_on_one_binding_serialize_their_installs() {
    let env = Env::new();
    let root = env.root.path().to_path_buf();
    let mut workers = Vec::new();
    for worker in 0..2 {
        let folders: Vec<(PathBuf, String)> = (0..5)
            .map(|i| {
                let id = format!("com.example.w{worker}i{i}");
                let folder = env.folder(&format!("w{worker}i{i}"), &id, "1.0.0", &["storage"]);
                (folder, id)
            })
            .collect();
        let root = root.clone();
        let clock = env.clock.clone();
        workers.push(thread::spawn(move || {
            let mut store =
                PluginStore::open_with_clock(&root, "binding-a", GRANT_KEY, Box::new(clock))
                    .expect("open");
            for (folder, _) in folders {
                let preview = store.preview_folder(&folder).expect("preview");
                store.install(&preview.preview_id).expect("install");
            }
        }));
    }
    for worker in workers {
        worker.join().expect("worker finished");
    }

    let listed = env.store("binding-a").list().expect("list");
    assert_eq!(listed.len(), 10);
    assert!(listed.iter().all(|entry| entry.approved));
}

#[test]
fn a_modified_installed_file_is_never_an_unchanged_reinstall() {
    let env = Env::new();
    let mut store = env.store("binding-a");
    let tree = env.install(&mut store, "orig", NOTES, "1.0.0", &["storage"]);

    // Edit the installed main.js in place. The registry record and pointer still authenticate.
    let installed = env
        .binding_dir("binding-a")
        .join(NOTES)
        .join("versions")
        .join(&tree)
        .join("main.js");
    fs::write(&installed, b"peppy.register({ tampered: true });").expect("tamper");

    // Reinstalling the original package must not report "unchanged" over the tampered files.
    let original = env.folder("again", NOTES, "1.0.0", &["storage"]);
    let preview = store.preview_folder(&original).expect("preview");
    assert_eq!(preview.kind, InstallKind::New);
    assert!(preview.requires_approval);
    assert!(!store.list().expect("list")[0].approved);
    assert_code(store.load(NOTES), "plugin-invalid-package");

    // Approving the reinstall restores the installed tree.
    store.install(&preview.preview_id).expect("reinstall");
    assert!(store.list().expect("list")[0].approved);
    assert_eq!(store.load(NOTES).expect("load").tree_hash, tree);
}
