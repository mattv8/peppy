//! Store tests: installs, recovery, approvals, and registry grants.

use super::{GrantFreshness, InstallSource, JOURNAL_FILE, PluginStore, SuccessorChange};
#[cfg(unix)]
use super::{MAX_INDEX_BYTES, MAX_JOURNAL_BYTES, MAX_POINTER_BYTES};
use crate::PluginLink;
use crate::clock::Clock;
use crate::commit::{FAIL_AT, Step};
use crate::registry::RegistryGrant;
use peppy_plugin_signature::registry::ReleaseApproval;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Freshness(Arc<Mutex<std::collections::HashMap<String, Vec<u8>>>>);

impl GrantFreshness for Freshness {
    fn get(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }

    fn set(&self, id: &str, value: &[u8]) -> std::io::Result<()> {
        self.0.lock().unwrap().insert(id.to_owned(), value.to_vec());
        Ok(())
    }
}

const KEY: [u8; 32] = [9; 32];
const ID: &str = "com.example.notes";

#[cfg(unix)]
#[test]
fn registry_reads_refuse_links_and_oversized_files() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path());
    fs::create_dir_all(store.registry_dir()).unwrap();
    assert!(store.read_index().unwrap().plugins.is_empty());
    let outside = root.path().join("outside.json");
    fs::write(&outside, br#"{"schema":1,"plugins":{}}"#).unwrap();
    symlink(&outside, store.index_path()).unwrap();
    assert!(store.read_index().is_err());
    fs::remove_file(store.index_path()).unwrap();
    fs::write(store.index_path(), vec![b' '; MAX_INDEX_BYTES as usize + 1]).unwrap();
    assert!(store.read_index().is_err());
    fs::remove_file(store.index_path()).unwrap();
    fs::hard_link(&outside, store.index_path()).unwrap();
    assert!(store.read_index().is_err());
    fs::remove_file(store.index_path()).unwrap();
    fs::create_dir(store.index_path()).unwrap();
    assert!(store.read_index().is_err());
    fs::remove_dir(store.index_path()).unwrap();
    fs::write(store.index_path(), br#"{"schema":1,"plugins":{}}"#).unwrap();
    assert!(store.read_index().unwrap().plugins.is_empty());
    fs::remove_dir_all(store.registry_dir()).unwrap();
    let other_registry = root.path().join("other-registry");
    fs::create_dir(&other_registry).unwrap();
    symlink(&other_registry, store.registry_dir()).unwrap();
    assert!(store.read_index().is_err());
}

#[cfg(unix)]
#[test]
fn installed_tree_must_not_be_a_symlink() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let mut store = open(root.path());
    let preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "original"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    let version = store.version_dir(ID, &preview.tree_hash).unwrap();
    let moved = sources.path().join("moved");
    fs::rename(&version, &moved).unwrap();
    symlink(&moved, &version).unwrap();
    assert!(store.load(ID).is_err());
}

#[cfg(unix)]
#[test]
fn pointer_and_successor_reads_refuse_links_and_oversized_files() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path());
    fs::create_dir_all(store.registry_dir()).unwrap();
    fs::create_dir_all(store.plugin_dir(ID)).unwrap();
    let target = root.path().join("target");
    fs::write(
        &target,
        serde_json::to_vec(&store.auth.seal_pointer(ID, &"a".repeat(64))).unwrap(),
    )
    .unwrap();
    symlink(&target, store.pointer_path(ID)).unwrap();
    assert!(store.pointer_tree(ID).is_none());
    fs::remove_file(store.pointer_path(ID)).unwrap();
    fs::copy(&target, store.pointer_path(ID)).unwrap();
    assert_eq!(store.pointer_tree(ID), Some("a".repeat(64)));
    fs::write(
        store.pointer_path(ID),
        vec![b' '; MAX_POINTER_BYTES as usize + 1],
    )
    .unwrap();
    assert!(store.pointer_tree(ID).is_none());
    let journal = store.registry_dir().join(JOURNAL_FILE);
    assert!(
        store
            .read_registry_entry(JOURNAL_FILE, MAX_JOURNAL_BYTES)
            .unwrap()
            .is_none()
    );
    symlink(&target, &journal).unwrap();
    assert!(
        store
            .read_registry_entry(JOURNAL_FILE, MAX_JOURNAL_BYTES)
            .is_err()
    );
    fs::remove_file(&journal).unwrap();
    fs::write(&journal, vec![b' '; MAX_JOURNAL_BYTES as usize + 1]).unwrap();
    assert!(
        store
            .read_registry_entry(JOURNAL_FILE, MAX_JOURNAL_BYTES)
            .is_err()
    );
}

struct FixedClock;

impl Clock for FixedClock {
    fn now_millis(&self) -> u64 {
        NOW * 1000
    }
}

/// The store clock of these tests, in seconds: `FixedClock` reads it as milliseconds.
const NOW: u64 = 1_000;

fn open(root: &Path) -> PluginStore {
    PluginStore::open_with_clock(root, "binding-a", KEY, Box::new(FixedClock)).expect("open")
}

fn folder(parent: &Path, version: &str, body: &str) -> PathBuf {
    let dir = parent.join(format!("pkg-{version}-{}", body.len()));
    fs::create_dir_all(&dir).expect("folder");
    let manifest = json!({
        "id": ID, "name": "Notes", "version": version, "apiVersion": 1,
        "main": "main.js", "permissions": ["storage"], "origins": [],
        "contributes": { "views": [{ "id": "inbox", "title": "Inbox" }] }
    });
    fs::write(dir.join("peppy-plugin.json"), manifest.to_string()).expect("manifest");
    fs::write(dir.join("main.js"), body).expect("main");
    dir
}

fn tab_folder(parent: &Path, version: &str, networks: Option<&[&str]>) -> PathBuf {
    let dir = parent.join(version);
    fs::create_dir_all(&dir).expect("folder");
    let mut tab = json!({ "id": "info", "title": "Info" });
    if let Some(networks) = networks {
        tab["networks"] = json!(networks);
    }
    let manifest = json!({
        "id": ID, "name": "Notes", "version": version, "apiVersion": 1,
        "main": "main.js", "permissions": [], "origins": [],
        "contributes": { "conversationTabs": [tab] }
    });
    fs::write(dir.join("peppy-plugin.json"), manifest.to_string()).expect("manifest");
    fs::write(dir.join("main.js"), "code").expect("main");
    dir
}

#[test]
fn damaged_package_remains_listed_without_untrusted_metadata() {
    for missing in [false, true] {
        let root = tempfile::tempdir().expect("root");
        let sources = tempfile::tempdir().expect("sources");
        let mut store = open(root.path());
        let preview = store
            .preview_folder(&folder(sources.path(), "1.0.0", "original"))
            .expect("preview");
        store.install(&preview.preview_id).expect("install");
        let dir = store.version_dir(ID, &preview.tree_hash).expect("version");
        if missing {
            fs::remove_dir_all(dir).expect("remove package");
        } else {
            fs::write(dir.join("main.js"), "changed").expect("change file");
        }

        let entries = store.list().expect("list");
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.manifest.id, ID);
        assert_ne!(entry.manifest.name, "Notes");
        assert!(entry.manifest.permissions.is_empty());
        assert!(entry.manifest.origins.is_empty());
        assert_eq!(entry.manifest.contributes, Default::default());
        assert!(entry.icon_data_url.is_none());
        assert!(!entry.enabled);
        assert!(!entry.approved);
        assert!(store.load(ID).is_err());
    }
}

#[test]
fn pending_preview_returns_frozen_metadata_until_consumed() {
    let root = tempfile::tempdir().expect("root");
    let sources = tempfile::tempdir().expect("sources");
    let mut store = open(root.path());
    let mut preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "original"))
        .expect("preview");
    let frozen = preview.clone();
    preview.requires_approval = false;
    preview.added.permissions.clear();
    assert_eq!(store.pending_preview(&preview.preview_id).unwrap(), frozen);
    store.install(&preview.preview_id).expect("install");
    assert!(store.pending_preview(&preview.preview_id).is_err());
}

#[test]
fn tab_network_updates_require_approval_except_reordering() {
    for (old, new, expected_key, approval) in [
        (
            Some(&["whatsapp"][..]),
            Some(&["whatsapp", "phone"][..]),
            "conversationTabs:info:networks:phone,whatsapp",
            true,
        ),
        (
            Some(&["whatsapp"][..]),
            None,
            "conversationTabs:info:networks:*",
            true,
        ),
        (
            Some(&["whatsapp", "phone"][..]),
            Some(&["whatsapp"][..]),
            "conversationTabs:info:networks:whatsapp",
            true,
        ),
        (
            Some(&["phone", "whatsapp"][..]),
            Some(&["whatsapp", "phone"][..]),
            "",
            false,
        ),
    ] {
        let root = tempfile::tempdir().expect("root");
        let sources = tempfile::tempdir().expect("sources");
        let mut store = open(root.path());
        let first = store
            .preview_folder(&tab_folder(sources.path(), "1.0.0", old))
            .expect("preview");
        assert!(first.requires_approval);
        store.install(&first.preview_id).expect("approve install");
        let update = store
            .preview_folder(&tab_folder(sources.path(), "1.1.0", new))
            .expect("update preview");
        assert_eq!(update.requires_approval, approval);
        if approval {
            assert_eq!(update.added.contributions, vec![expected_key]);
        } else {
            assert!(update.added.contributions.is_empty());
        }
        store.install(&update.preview_id).expect("approve update");
        assert!(store.list().expect("list")[0].approved);
        store.load(ID).expect("load approved update");
    }
}

#[test]
fn authenticated_legacy_tab_grant_requires_approval_after_reopening() {
    let root = tempfile::tempdir().expect("root");
    let sources = tempfile::tempdir().expect("sources");
    let mut store = open(root.path());
    let folder = tab_folder(sources.path(), "1.0.0", None);
    let preview = store.preview_folder(&folder).expect("preview");
    store.install(&preview.preview_id).expect("install");
    let mut index = store.read_index().expect("index");
    let record = index.plugins.get_mut(ID).expect("record");
    record
        .contributions
        .retain(|key| key == "conversationTabs:info");
    *record = store.auth.seal_record(record);
    store.write_index(&index).expect("write legacy record");
    drop(store);

    let mut reopened = open(root.path());
    assert!(!reopened.list().expect("list")[0].approved);
    assert!(reopened.load(ID).is_err());
    let preview = reopened.preview_folder(&folder).expect("preview");
    assert!(preview.requires_approval);
    reopened.install(&preview.preview_id).expect("approve");
    assert!(reopened.list().expect("list")[0].approved);
    reopened.load(ID).expect("load");
}

#[test]
fn an_interrupted_install_reopens_to_a_complete_old_or_new_state() {
    for step in [
        Step::Staged,
        Step::VersionPlaced,
        Step::RecordWritten,
        Step::PointerSwitched,
    ] {
        let root = tempfile::tempdir().expect("root");
        let sources = tempfile::tempdir().expect("sources");
        let mut store = open(root.path());
        let old = store
            .preview_folder(&folder(sources.path(), "1.0.0", "old"))
            .expect("old preview");
        store.install(&old.preview_id).expect("install old");
        let new = store
            .preview_folder(&folder(sources.path(), "1.1.0", "new"))
            .expect("new preview");

        FAIL_AT.with(|armed| armed.set(Some(step)));
        let outcome = store.install(&new.preview_id);
        FAIL_AT.with(|armed| armed.set(None));
        assert!(outcome.is_err(), "{step:?} injects a failure");
        drop(store);

        let reopened = open(root.path());
        let expected = match step {
            Step::Staged | Step::VersionPlaced => &old.tree_hash,
            Step::AnchorWritten | Step::RecordWritten | Step::PointerSwitched => &new.tree_hash,
        };
        let loaded = reopened
            .load(ID)
            .unwrap_or_else(|error| panic!("{step:?}: {error}"));
        assert_eq!(&loaded.tree_hash, expected, "{step:?}");
        let listed = reopened.list().expect("list");
        assert_eq!(listed.len(), 1, "{step:?}");
        assert!(listed[0].approved, "{step:?}");
        assert_eq!(&listed[0].tree_hash, expected, "{step:?}");
    }
}

#[test]
fn anchored_incomplete_successor_preserves_old_record_and_allows_listing() {
    for state in 0..3 {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let open = || {
            PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
                .unwrap()
        };
        let mut store = open();
        let old = store
            .preview_folder(&folder(sources.path(), "1.0.0", "old"))
            .unwrap();
        store.install(&old.preview_id).unwrap();
        let other_dir = folder(sources.path(), "2.0.0", "other");
        let manifest_path = other_dir.join("peppy-plugin.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest["id"] = json!("com.example.other");
        fs::write(manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let other = store.preview_folder(&other_dir).unwrap();
        store.install(&other.preview_id).unwrap();
        let new = store
            .preview_folder(&folder(sources.path(), "1.1.0", "new"))
            .unwrap();
        let mut record = store.read_index().unwrap().plugins[ID].clone();
        record.tree_hash = new.tree_hash.clone();
        record.version = "1.1.0".into();
        record.record_version += 1;
        let sealed = store.auth.seal_record(&record);
        if state != 0 {
            fs::create_dir_all(store.version_dir(ID, &new.tree_hash).unwrap()).unwrap();
        }
        store.stage_successor(ID, Some(sealed.clone())).unwrap();
        store.anchor_record(ID, &sealed).unwrap();
        if state == 2 {
            let mut index = store.read_index().unwrap();
            index.plugins.insert(ID.into(), sealed);
            store.write_index(&index).unwrap();
        }
        drop(store);
        let mut reopened = open();
        assert_eq!(
            &reopened.read_index().unwrap().plugins[ID].tree_hash,
            if state == 2 {
                &new.tree_hash
            } else {
                &old.tree_hash
            }
        );
        assert!(reopened.version_dir(ID, &old.tree_hash).unwrap().exists());
        let entries = reopened.list().unwrap();
        assert!(
            !entries
                .iter()
                .find(|entry| entry.manifest.id == ID)
                .unwrap()
                .approved
        );
        assert!(
            entries
                .iter()
                .find(|entry| entry.manifest.id == "com.example.other")
                .unwrap()
                .approved
        );
        assert!(reopened.load("com.example.other").is_ok());
        let journal = reopened.registry_dir().join(JOURNAL_FILE);
        let journal_before = fs::read(&journal).unwrap();
        let mut called = false;
        assert!(
            reopened
                .set_enabled_with("com.example.other", false, || called = true)
                .is_err()
        );
        assert!(!called);
        assert!(
            reopened
                .remove_with("com.example.other", || called = true)
                .is_err()
        );
        assert!(!called);
        assert_eq!(fs::read(journal).unwrap(), journal_before);
    }
}

#[test]
fn recovery_finishes_withdrawal_even_if_the_installed_tree_is_damaged() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let freshness = Freshness::default();
    let open = || {
        PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
            .unwrap()
    };
    let mut store = open();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "original"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    let mut index = store.read_index().unwrap();
    let mut record = index.plugins[ID].clone();
    record.registry = Some(RegistryGrant {
        approval: ReleaseApproval {
            plugin_id: ID.into(),
            version: "1.0.0".into(),
            archive_sha256: "a".repeat(64),
            archive_size: 1024,
            source_repo_id: 1,
            source_commit: "b".repeat(40),
            serial: 1,
        },
        signer: "c".repeat(64),
        generation: 1,
        revoked: false,
        status_expires_at: Some(NOW + 3_000),
    });
    store.commit_record(ID, &record, &mut index).unwrap();
    fs::write(
        store
            .version_dir(ID, &record.tree_hash)
            .unwrap()
            .join("main.js"),
        "damaged",
    )
    .unwrap();

    let registry = record.registry.as_mut().unwrap();
    registry.revoked = true;
    registry.generation = 2;
    record.record_version += 1;
    FAIL_AT.with(|armed| armed.set(Some(Step::AnchorWritten)));
    assert!(
        store
            .write_record_successor(
                ID,
                &record,
                &mut index,
                Some(SuccessorChange::RegistryStatus),
                || Ok(()),
            )
            .is_err()
    );
    drop(store);

    let mut reopened = open();
    assert!(
        reopened.read_index().unwrap().plugins[ID]
            .registry
            .as_ref()
            .unwrap()
            .revoked
    );
    assert!(reopened.load(ID).is_err());
    reopened.remove(ID).unwrap();
}

#[test]
fn protected_interrupted_install_never_promotes_an_unanchored_record() {
    for step in [
        Step::Staged,
        Step::VersionPlaced,
        Step::AnchorWritten,
        Step::RecordWritten,
        Step::PointerSwitched,
    ] {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let freshness = Freshness::default();
        let open = || {
            PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
                .unwrap()
        };
        let mut store = open();
        let old = store
            .preview_folder(&folder(sources.path(), "1.0.0", "old"))
            .unwrap();
        store.install(&old.preview_id).unwrap();
        let old_link = PluginLink {
            url: "https://github.com/a/old#pkg".into(),
            check_updates: false,
        };
        let new_link = PluginLink {
            url: "https://github.com/a/new#pkg".into(),
            check_updates: false,
        };
        let same = store
            .preview_folder(&folder(sources.path(), "1.0.0", "old"))
            .unwrap();
        store
            .install_with_source(
                &same.preview_id,
                InstallSource::Link(old_link.clone()),
                || {},
            )
            .unwrap();
        let new = store
            .preview_folder(&folder(sources.path(), "1.1.0", "new"))
            .unwrap();
        FAIL_AT.with(|armed| armed.set(Some(step)));
        assert!(
            store
                .install_with_source(
                    &new.preview_id,
                    InstallSource::Link(new_link.clone()),
                    || {}
                )
                .is_err()
        );
        FAIL_AT.with(|armed| armed.set(None));
        drop(store);
        let reopened = open();
        let expected = match step {
            Step::Staged | Step::VersionPlaced => &old.tree_hash,
            Step::AnchorWritten | Step::RecordWritten | Step::PointerSwitched => &new.tree_hash,
        };
        assert_eq!(&reopened.load(ID).unwrap().tree_hash, expected);
        let expected_link = match step {
            Step::Staged | Step::VersionPlaced => old_link,
            Step::AnchorWritten | Step::RecordWritten | Step::PointerSwitched => new_link,
        };
        assert_eq!(reopened.list().unwrap()[0].link, Some(expected_link));
    }
}

/// Freshness whose reads can be made to fail, as a credential store does when it is unavailable.
#[derive(Clone, Default)]
struct FlakyFreshness {
    inner: Freshness,
    failing: Arc<std::sync::atomic::AtomicBool>,
}

impl GrantFreshness for FlakyFreshness {
    fn get(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
        if self.failing.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("credential store unavailable"));
        }
        self.inner.get(id)
    }

    fn set(&self, id: &str, value: &[u8]) -> std::io::Result<()> {
        self.inner.set(id, value)
    }
}

#[test]
fn approval_reports_a_failed_read_as_an_error_not_as_a_revocation() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let freshness = FlakyFreshness::default();
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
            .unwrap();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "body"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    assert!(matches!(
        store.approval(ID).unwrap(),
        super::Approval::Approved { .. }
    ));
    assert!(matches!(
        store.approval("com.example.absent").unwrap(),
        super::Approval::NotInstalled
    ));
    freshness
        .failing
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(store.approval(ID).is_err());
    freshness
        .failing
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(
        store.approval(ID).unwrap(),
        super::Approval::Approved { .. }
    ));
}

#[test]
fn approvals_answers_each_plugin_from_one_registry_read() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open_protected(
        root.path(),
        "binding-a",
        KEY,
        Box::new(FlakyFreshness::default()),
    )
    .unwrap();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "body"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    let answers = store.approvals(&[ID, "com.example.absent"]).unwrap();
    assert_eq!(answers.len(), 2);
    assert!(matches!(
        answers[0].as_ref().unwrap(),
        super::Approval::Approved { .. }
    ));
    assert!(matches!(
        answers[1].as_ref().unwrap(),
        super::Approval::NotInstalled
    ));
}

/// The first file called `name` under `dir`, searching folders too.
#[cfg(unix)]
fn find_named_file(dir: &Path, name: &str) -> PathBuf {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path.file_name().is_some_and(|file| file == name) {
                return path;
            }
        }
    }
    panic!("no {name} under {}", dir.display());
}

/// Makes the installed `main.js` of `id` unopenable, or readable again.
#[cfg(unix)]
fn set_installed_main_readable(store: &PluginStore, id: &str, tree: &str, readable: bool) {
    use std::os::unix::fs::PermissionsExt;
    let version = store.version_dir(id, tree).unwrap();
    let main = find_named_file(&version, "main.js");
    let mode = if readable { 0o644 } else { 0o000 };
    fs::set_permissions(&main, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[test]
fn approval_reports_an_installed_file_that_cannot_be_opened_as_unknown() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open_protected(
        root.path(),
        "binding-a",
        KEY,
        Box::new(Freshness::default()),
    )
    .unwrap();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "body"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    set_installed_main_readable(&store, ID, &preview.tree_hash, false);
    let unknown = store.approval(ID);
    set_installed_main_readable(&store, ID, &preview.tree_hash, true);
    assert!(
        unknown.is_err(),
        "an unopenable file is unknown, not unapproved"
    );
    assert!(matches!(
        store.approval(ID).unwrap(),
        super::Approval::Approved { .. }
    ));
}

#[cfg(unix)]
#[test]
fn approval_reports_a_missing_executable_under_an_intact_record_as_unknown() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open_protected(
        root.path(),
        "binding-a",
        KEY,
        Box::new(Freshness::default()),
    )
    .unwrap();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "body"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    let version = store.version_dir(ID, &preview.tree_hash).unwrap();
    fs::remove_file(find_named_file(&version, "main.js")).unwrap();
    assert!(
        store.approval(ID).is_err(),
        "a missing file under an intact record is unknown, not unapproved"
    );
}

#[test]
fn approval_of_a_disabled_plugin_is_not_approved() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open_protected(
        root.path(),
        "binding-a",
        KEY,
        Box::new(Freshness::default()),
    )
    .unwrap();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "body"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    store.set_enabled(ID, false).unwrap();
    assert!(matches!(
        store.approval(ID).unwrap(),
        super::Approval::NotApproved
    ));
}

#[test]
fn approval_of_a_healthy_plugin_carries_its_grants() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open_protected(
        root.path(),
        "binding-a",
        KEY,
        Box::new(Freshness::default()),
    )
    .unwrap();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "body"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    match store.approval(ID).unwrap() {
        super::Approval::Approved { manifest, .. } => {
            assert!(
                manifest
                    .permissions
                    .contains(&peppy_plugin_api::Permission::Storage)
            );
        }
        other => panic!("expected an approved plugin, got {other:?}"),
    }
}

#[test]
fn an_old_disabled_record_behind_a_newer_anchor_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let (mut store, _, _) = store_with_one_plugin(root.path(), sources.path());
    store.set_enabled(ID, false).unwrap();
    let old_disabled = fs::read(index_file(root.path())).unwrap();
    store.set_enabled(ID, true).unwrap();
    fs::write(index_file(root.path()), &old_disabled).unwrap();
    assert!(
        store.approval(ID).is_err(),
        "a signed disable that the protected anchor has moved past is not proof"
    );
}

#[test]
fn an_old_disabled_record_with_a_conflicting_pointer_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let (mut store, freshness, _) = store_with_one_plugin(root.path(), sources.path());
    store.set_enabled(ID, false).unwrap();
    let old_disabled = fs::read(index_file(root.path())).unwrap();
    let old_anchor: serde_json::Value = serde_json::from_slice(&old_disabled).unwrap();
    let old_mac = old_anchor["plugins"][ID]["mac"]
        .as_str()
        .unwrap()
        .to_owned();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.1.0", "new"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    // The disabled record and its anchor are restored, while the pointer names the newer tree.
    fs::write(index_file(root.path()), &old_disabled).unwrap();
    freshness
        .0
        .lock()
        .unwrap()
        .insert(ID.to_owned(), old_mac.into_bytes());
    assert!(store.approval(ID).is_err());
}

#[cfg(unix)]
#[test]
fn a_current_disabled_record_is_not_approved_even_when_a_file_cannot_be_opened() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let (mut store, _, tree) = store_with_one_plugin(root.path(), sources.path());
    store.set_enabled(ID, false).unwrap();
    let version = store.version_dir(ID, &tree).unwrap();
    let main = find_named_file(&version, "main.js");
    set_installed_main_readable(&store, ID, &tree, false);
    let answer = store.approval(ID);
    set_installed_main_readable(&store, ID, &tree, true);
    assert!(matches!(answer.unwrap(), super::Approval::NotApproved));
    assert!(main.exists());
}

#[test]
fn an_invalid_id_present_as_a_key_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let (store, _, _) = store_with_one_plugin(root.path(), sources.path());
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(index_file(root.path())).unwrap()).unwrap();
    let record = index["plugins"][ID].clone();
    index["plugins"]["not a valid id"] = record;
    fs::write(index_file(root.path()), index.to_string()).unwrap();
    assert!(
        store.approval("not a valid id").is_err(),
        "a key that is present is not proof of absence"
    );
}

#[test]
fn an_anchor_without_its_index_key_is_unknown_not_removed() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let (store, _, _) = store_with_one_plugin(root.path(), sources.path());
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(index_file(root.path())).unwrap()).unwrap();
    index["plugins"].as_object_mut().unwrap().remove(ID);
    fs::write(index_file(root.path()), index.to_string()).unwrap();
    assert!(
        store.approval(ID).is_err(),
        "an interrupted install leaves its anchor before the key, which is not proof of removal"
    );
}

#[test]
fn batch_answers_each_id_in_order() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let freshness = Freshness::default();
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
            .unwrap();
    let preview = store
        .preview_developer_folder(&folder(sources.path(), "1.0.0", "dev"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    let batch = store.batch(&["com.example.absent", ID]).unwrap();
    assert!(batch.registry_expiries.is_empty());
    assert!(matches!(
        batch.answers[0],
        Ok(super::Approval::NotInstalled)
    ));
    assert!(matches!(
        batch.answers[1],
        Ok(super::Approval::Approved { .. })
    ));
}

#[test]
fn an_approved_developer_folder_reports_its_provenance() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let freshness = Freshness::default();
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
            .unwrap();
    let preview = store
        .preview_developer_folder(&folder(sources.path(), "1.0.0", "dev"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    match store.approval(ID).unwrap() {
        super::Approval::Approved { provenance, .. } => {
            assert_eq!(provenance, super::InstalledProvenance::DeveloperFolder);
        }
        other => panic!("expected an approved developer folder, got {other:?}"),
    }
}

#[test]
fn a_developer_folder_record_that_also_has_a_signer_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let freshness = Freshness::default();
    let mut store =
        PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
            .unwrap();
    let preview = store
        .preview_developer_folder(&folder(sources.path(), "1.0.0", "dev"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(index_file(root.path())).unwrap()).unwrap();
    let mut record: crate::grant::Record =
        serde_json::from_value(index["plugins"][ID].clone()).unwrap();
    record.signer = Some("not-a-developer-folder".into());
    let sealed = store.auth.seal_record(&record);
    freshness
        .0
        .lock()
        .unwrap()
        .insert(ID.to_owned(), sealed.mac.clone().unwrap().into_bytes());
    index["plugins"][ID] = serde_json::to_value(&sealed).unwrap();
    fs::write(index_file(root.path()), index.to_string()).unwrap();
    assert!(
        store.approval(ID).is_err(),
        "a developer-folder record with a signer matches neither provenance, so it is not proof"
    );
}

/// A registry install of `ID` verified at `NOW` (seconds), whose status runs until `expires`. The
/// store's clock is `FixedClock`, so the install and the test agree on the time.
/// The signing material of a registry release the store tests install.
struct Release {
    signing: p256::ecdsa::SigningKey,
    key: peppy_plugin_signature::PublisherKey,
    approval: peppy_plugin_signature::registry::SignedReleaseApproval,
}

fn registry_store(root: &Path, freshness: &Freshness, expires: u64) -> (PluginStore, Release) {
    use p256::ecdsa::{Signature, SigningKey, signature::hazmat::PrehashSigner};
    use p256::elliptic_curve::Generate;
    use p256::pkcs8::{EncodePublicKey, LineEnding};
    use peppy_plugin_signature::PublisherKey;
    use peppy_plugin_signature::registry::{
        ReleaseApproval, ReleaseStatus, SignedReleaseApproval, SignedReleaseStatus,
    };
    use sha2::{Digest, Sha256};
    use std::io::{Cursor, Write};
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("peppy-plugin.json", options).unwrap();
    write!(
        zip,
        "{}",
        json!({
            "id": ID, "name": "Notes", "version": "1.2.3", "apiVersion": 1,
            "main": "main.js", "permissions": ["storage"], "origins": [],
            "contributes": { "views": [{ "id": "inbox", "title": "Inbox" }] }
        })
    )
    .unwrap();
    zip.start_file("main.js", options).unwrap();
    zip.write_all(b"export default {}").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let signing = SigningKey::generate();
    let pem = signing
        .verifying_key()
        .to_public_key_pem(LineEnding::LF)
        .unwrap();
    let key = PublisherKey::from_pem(&pem).unwrap();
    let sign = |digest: [u8; 32]| {
        let signature: Signature = signing.sign_prehash(&digest).unwrap();
        base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            signature.to_der().as_bytes(),
        )
    };
    let approval = ReleaseApproval {
        plugin_id: ID.into(),
        version: "1.2.3".into(),
        archive_sha256: hex::encode(Sha256::digest(&bytes)),
        archive_size: bytes.len() as u64,
        source_repo_id: 42,
        source_commit: "a".repeat(40),
        serial: 7,
    };
    let status = ReleaseStatus {
        serial: approval.serial,
        archive_sha256: approval.archive_sha256.clone(),
        generation: 3,
        published: true,
        issued_at: NOW - 100,
        expires_at: expires,
    };
    let approval = SignedReleaseApproval {
        signature: sign(approval.digest().unwrap()),
        approval,
    };
    let status = SignedReleaseStatus {
        signature: sign(status.digest().unwrap()),
        status,
    };
    let verified = crate::registry::verify_registry_package(
        &bytes,
        &approval.approval,
        &approval,
        &status,
        &key,
        NOW,
        0,
    )
    .unwrap();
    let mut store = PluginStore::open_protected_with_clock(
        root,
        "binding-a",
        KEY,
        Box::new(freshness.clone()),
        Box::new(FixedClock),
    )
    .unwrap();
    let preview = store.preview_registry_package(verified, &key).unwrap();
    store.install(&preview.preview_id).unwrap();
    (
        store,
        Release {
            signing,
            key,
            approval,
        },
    )
}

/// A status of the release, signed with its key.
fn signed_status(
    release: &Release,
    generation: u64,
    issued_at: u64,
    expires_at: u64,
) -> peppy_plugin_signature::registry::SignedReleaseStatus {
    use p256::ecdsa::{Signature, signature::hazmat::PrehashSigner};
    use peppy_plugin_signature::registry::{ReleaseStatus, SignedReleaseStatus};
    let approval = &release.approval.approval;
    let status = ReleaseStatus {
        serial: approval.serial,
        archive_sha256: approval.archive_sha256.clone(),
        generation,
        published: true,
        issued_at,
        expires_at,
    };
    let signature: Signature = release
        .signing
        .sign_prehash(&status.digest().unwrap())
        .unwrap();
    SignedReleaseStatus {
        signature: base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            signature.to_der().as_bytes(),
        ),
        status,
    }
}

/// The index record of `ID`, edited by `edit` and sealed again, with its anchor moved to match.
fn reseal_registry_record(
    root: &Path,
    store: &PluginStore,
    freshness: &Freshness,
    edit: impl FnOnce(&mut crate::grant::Record),
) {
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(index_file(root)).unwrap()).unwrap();
    let mut record: crate::grant::Record =
        serde_json::from_value(index["plugins"][ID].clone()).unwrap();
    edit(&mut record);
    let sealed = store.auth.seal_record(&record);
    let mac = sealed.mac.clone().unwrap();
    freshness
        .0
        .lock()
        .unwrap()
        .insert(ID.to_owned(), format!("registry:{mac}").into_bytes());
    index["plugins"][ID] = serde_json::to_value(&sealed).unwrap();
    fs::write(index_file(root), index.to_string()).unwrap();
}

#[test]
fn a_registry_record_without_a_recorded_expiry_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let freshness = Freshness::default();
    let (store, _) = registry_store(root.path(), &freshness, NOW + 3_000);
    assert!(matches!(
        store.approval(ID).unwrap(),
        super::Approval::Approved {
            status_expires_at: Some(_),
            ..
        }
    ));
    reseal_registry_record(root.path(), &store, &freshness, |record| {
        record.registry.as_mut().unwrap().status_expires_at = None;
    });
    assert!(
        store.approval(ID).is_err(),
        "no evidence either way when the expiry was never recorded"
    );
}

#[test]
fn a_pre_change_registry_grant_parses_seals_and_authenticates() {
    // The grant as it serialized before `status_expires_at` existed.
    let legacy = r#"{"approval":{"plugin_id":"com.example.notes","version":"1.2.3","archive_sha256":"00","archive_size":1,"source_repo_id":42,"source_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","serial":7},"signer":"s","generation":3,"revoked":false}"#;
    let grant: RegistryGrant = serde_json::from_str(legacy).unwrap();
    assert_eq!(grant.status_expires_at, None);
    assert!(
        !serde_json::to_string(&grant)
            .unwrap()
            .contains("status_expires_at"),
        "an absent expiry serializes exactly as before, so old MACs still verify"
    );
    let root = tempfile::tempdir().unwrap();
    let freshness = Freshness::default();
    let (store, _) = registry_store(root.path(), &freshness, NOW + 3_000);
    reseal_registry_record(root.path(), &store, &freshness, |record| {
        record.registry.as_mut().unwrap().status_expires_at = None;
    });
    let index: serde_json::Value =
        serde_json::from_slice(&fs::read(index_file(root.path())).unwrap()).unwrap();
    let record: crate::grant::Record =
        serde_json::from_value(index["plugins"][ID].clone()).unwrap();
    assert!(store.auth.record_is_authentic(&record));
}

#[test]
fn an_interrupted_expiry_only_renewal_is_unknown_until_recovery_then_approved() {
    let root = tempfile::tempdir().unwrap();
    let freshness = Freshness::default();
    let (mut store, release) = registry_store(root.path(), &freshness, NOW + 3_000);
    // Same generation, later expiry: only the expiry raise writes a successor.
    let renewed = signed_status(&release, 3, NOW - 100, NOW + 6_000);
    FAIL_AT.with(|armed| armed.set(Some(Step::AnchorWritten)));
    assert!(store.load_registry(ID, &renewed, &release.key).is_err());
    assert!(
        store.approval(ID).is_err(),
        "the anchor moved and the index did not: unknown before recovery"
    );
    drop(store);
    let reopened = PluginStore::open_protected_with_clock(
        root.path(),
        "binding-a",
        KEY,
        Box::new(freshness.clone()),
        Box::new(FixedClock),
    )
    .unwrap();
    match reopened.approval(ID).unwrap() {
        super::Approval::Approved {
            status_expires_at, ..
        } => assert_eq!(status_expires_at, Some(NOW + 6_000)),
        other => panic!("expected the recovered later expiry, got {other:?}"),
    }
}

#[test]
fn a_grant_without_an_expiry_serializes_to_the_pre_change_bytes() {
    // The bytes the grant serialized to before `status_expires_at` existed, field for field.
    let before = r#"{"approval":{"plugin_id":"com.example.notes","version":"1.2.3","archive_sha256":"00","archive_size":1,"source_repo_id":42,"source_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","serial":7},"signer":"s","generation":3,"revoked":false}"#;
    let grant: RegistryGrant = serde_json::from_str(before).unwrap();
    assert_eq!(serde_json::to_string(&grant).unwrap(), before);
}

/// A record made by the current sealer in the old byte shape, with the expiry omitted, under
/// `KEY` and binding `binding-a`. It is verified as it is, never resealed.
#[test]
fn a_pre_change_sealed_record_verifies_without_resealing() {
    const PRE_CHANGE: &str = r#"{"contributions":["views:inbox"],"enabled":true,"installId":"66ce0fda9c525c223b7ffb784edc1e83","installedAt":"1970-01-01T00:16:40.000Z","mac":"f01a863f71dcb119d5af297ae99361734ad158277e07d65eb16f9fcd6908e812","origins":[],"permissions":["storage"],"pluginId":"com.example.notes","recordVersion":1,"registry":{"approval":{"archive_sha256":"7f226c447ad991e70bd90e13216f00f813b21c6854ba00ed847ebb43e6fb63de","archive_size":376,"plugin_id":"com.example.notes","serial":7,"source_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","source_repo_id":42,"version":"1.2.3"},"generation":3,"revoked":false,"signer":"fafa69babda0a7efa46ef3a3e42bd72d114857953c066c38c22d5f31a240d330"},"schema":1,"treeHash":"53210d5ba0b6481c971a9187c6e185c917279e87d6bc510e94a57797086c794c","updatedAt":"1970-01-01T00:16:40.000Z","version":"1.2.3"}"#;
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path());
    let record: crate::grant::Record = serde_json::from_str(PRE_CHANGE).unwrap();
    assert_eq!(record.registry.as_ref().unwrap().status_expires_at, None);
    assert!(store.auth.record_is_authentic(&record));
}

#[test]
fn batch_lists_authenticated_registry_expiries_only() {
    let root = tempfile::tempdir().unwrap();
    let freshness = Freshness::default();
    let (store, _) = registry_store(root.path(), &freshness, NOW + 3_000);
    let batch = store.batch(&[]).unwrap();
    assert_eq!(batch.registry_expiries, vec![(ID.to_owned(), NOW + 3_000)]);
    // A record that fails authentication contributes nothing: this list schedules, never proves.
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(index_file(root.path())).unwrap()).unwrap();
    index["plugins"][ID]["enabled"] = json!(false);
    fs::write(index_file(root.path()), index.to_string()).unwrap();
    assert!(store.batch(&[]).unwrap().registry_expiries.is_empty());
}

#[test]
fn an_empty_batch_reads_no_registry_entry() {
    let root = tempfile::tempdir().unwrap();
    let store = PluginStore::open_protected(
        root.path(),
        "binding-a",
        KEY,
        Box::new(Freshness::default()),
    )
    .unwrap();
    assert!(
        store.approvals(&[]).unwrap().is_empty(),
        "no index file is needed for no ids"
    );
}

/// The on-disk index file of the test binding.
fn index_file(root: &Path) -> PathBuf {
    root.join("binding-a")
        .join(super::REGISTRY_DIR)
        .join(crate::grant::INDEX_FILE)
}

/// A store with one installed plugin, and the freshness it anchors to.
fn store_with_one_plugin(root: &Path, sources: &Path) -> (PluginStore, Freshness, String) {
    let freshness = Freshness::default();
    let mut store =
        PluginStore::open_protected(root, "binding-a", KEY, Box::new(freshness.clone())).unwrap();
    let preview = store
        .preview_folder(&folder(sources, "1.0.0", "old"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    (store, freshness, preview.tree_hash)
}

#[test]
fn a_stale_authentic_pointer_beside_an_anchored_successor_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let (mut store, _, _) = store_with_one_plugin(root.path(), sources.path());
    let stale_pointer = fs::read(store.pointer_path(ID)).unwrap();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.1.0", "new"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    fs::write(store.pointer_path(ID), &stale_pointer).unwrap();
    assert!(
        store.approval(ID).is_err(),
        "a pointer naming another tree is an interrupted update, not a revocation"
    );
}

#[test]
fn an_anchor_updated_before_the_index_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let (mut store, _, _) = store_with_one_plugin(root.path(), sources.path());
    let index_before = fs::read(index_file(root.path())).unwrap();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.1.0", "new"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    fs::write(index_file(root.path()), &index_before).unwrap();
    assert!(store.approval(ID).is_err());
}

#[test]
fn a_missing_anchor_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let (store, freshness, _) = store_with_one_plugin(root.path(), sources.path());
    freshness.0.lock().unwrap().remove(ID);
    assert!(store.approval(ID).is_err());
}

#[test]
fn a_tampered_record_is_unknown_not_unapproved() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let (store, _, _) = store_with_one_plugin(root.path(), sources.path());
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(index_file(root.path())).unwrap()).unwrap();
    index["plugins"][ID]["enabled"] = json!(false);
    fs::write(index_file(root.path()), index.to_string()).unwrap();
    assert!(store.approval(ID).is_err());
}

#[test]
fn a_missing_index_file_is_unknown_for_an_installed_id() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let (store, _, _) = store_with_one_plugin(root.path(), sources.path());
    fs::remove_file(index_file(root.path())).unwrap();
    assert!(
        store.approval(ID).is_err(),
        "no index file is not proof of absence"
    );
}

#[test]
fn an_index_without_the_key_is_not_installed() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let (store, _, _) = store_with_one_plugin(root.path(), sources.path());
    assert!(matches!(
        store.approval("com.example.absent").unwrap(),
        super::Approval::NotInstalled
    ));
    assert!(matches!(
        store.approval("not a valid plugin id").unwrap(),
        super::Approval::NotInstalled
    ));
}

#[cfg(unix)]
#[test]
fn approvals_reads_the_index_once_and_keeps_each_answer_separate() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let mut store = PluginStore::open_protected(
        root.path(),
        "binding-a",
        KEY,
        Box::new(Freshness::default()),
    )
    .unwrap();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "body"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    set_installed_main_readable(&store, ID, &preview.tree_hash, false);
    super::INDEX_READS.with(|reads| reads.set(0));
    let answers = store.approvals(&[ID, "com.example.absent", ID]);
    let reads = super::INDEX_READS.with(|reads| reads.get());
    set_installed_main_readable(&store, ID, &preview.tree_hash, true);
    let answers = answers.unwrap();
    assert_eq!(reads, 1, "one index read for every plugin in the batch");
    assert!(answers[0].is_err());
    assert!(matches!(
        answers[1].as_ref().unwrap(),
        super::Approval::NotInstalled
    ));
    assert!(answers[2].is_err());
}

#[test]
fn protected_write_before_index_failure_leaves_old_record_unapproved() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let freshness = Freshness::default();
    let open = || {
        PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
            .unwrap()
    };
    let mut store = open();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "old"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    let mut record = store.read_index().unwrap().plugins[ID].clone();
    record.enabled = false;
    record.record_version += 1;
    store
        .anchor_record(ID, &store.auth.seal_record(&record))
        .unwrap();
    drop(store);
    let reopened = open();
    assert!(!reopened.list().unwrap()[0].approved);
    assert!(reopened.load(ID).is_err());
}

#[test]
fn staged_successor_without_anchor_change_keeps_old_record() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let freshness = Freshness::default();
    let open = || {
        PluginStore::open_protected(root.path(), "binding-a", KEY, Box::new(freshness.clone()))
            .unwrap()
    };
    let mut store = open();
    let preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "old"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    let mut record = store.read_index().unwrap().plugins[ID].clone();
    record.enabled = false;
    record.record_version += 1;
    store
        .stage_successor(ID, Some(store.auth.seal_record(&record)))
        .unwrap();
    drop(store);
    let reopened = open();
    let entry = &reopened.list().unwrap()[0];
    assert!(entry.approved && entry.enabled);
}

#[test]
fn authenticated_revision_overflow_returns_an_error() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let mut store = open(root.path());
    let preview = store
        .preview_folder(&folder(sources.path(), "1.0.0", "old"))
        .unwrap();
    store.install(&preview.preview_id).unwrap();
    let mut index = store.read_index().unwrap();
    let record = index.plugins.get_mut(ID).unwrap();
    record.record_version = u64::MAX;
    *record = store.auth.seal_record(record);
    store.write_index(&index).unwrap();
    assert!(store.set_enabled(ID, false).is_err());
}
