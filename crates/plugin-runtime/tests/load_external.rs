//! Loads real plugin folders through the manifest contract and the wasm sandbox, then renders
//! every contributed surface. The bundled SDK hello example always runs. An external package
//! (a ZIP built by the companion repository) runs only when `PEPPY_PLUGIN_ZIP` names it:
//! `cargo test -p peppy-plugin-runtime --test load_external -- --include-ignored`.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

use peppy_plugin_api::{
    ActionResult, CallContext, HostDispatcher, HostError, HostErrorCode, PluginActionResult,
    PluginManifest, PluginRenderResult, RenderContext, SurfaceKind, SurfaceRef, Theme, UiEvent,
    validate_manifest, validate_tree,
};
use peppy_plugin_runtime::{GuestHandlers, PluginSandbox, SandboxSpec};
use serde_json::{Value, json};

/// Files of one plugin folder, keyed by package-relative path.
type Files = BTreeMap<String, Vec<u8>>;

/// A host that grants the calls a sample plugin needs and refuses everything else.
#[derive(Default)]
struct GrantedHost {
    storage: Mutex<BTreeMap<String, Value>>,
}

impl HostDispatcher for GrantedHost {
    fn call(&self, _ctx: &CallContext, method: &str, args: Value) -> Result<Value, HostError> {
        match method {
            "conversations.list" => Ok(json!({
                "items": [{ "id": "conv-1", "title": "Ana", "unread": 0, "group": false }]
            })),
            "messages.page" => Ok(json!({ "items": [] })),
            "storage.get" => {
                let key = args["key"].as_str().unwrap_or_default();
                let storage = self.storage.lock().unwrap();
                Ok(json!({ "value": storage.get(key).cloned().unwrap_or(Value::Null) }))
            }
            "storage.set" => {
                let key = args["key"].as_str().unwrap_or_default().to_owned();
                self.storage
                    .lock()
                    .unwrap()
                    .insert(key, args["value"].clone());
                Ok(json!({}))
            }
            _ => Err(HostError {
                code: HostErrorCode::PermissionDenied,
                message: format!("{method} is not granted"),
            }),
        }
    }
}

fn hello_folder() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packages/plugin-sdk/examples/hello")
}

/// Reads every regular file under `root`, recursively, keyed by its package-relative path with
/// `/` separators (the form the package crate stores). Symlinks are refused, as the package
/// reader refuses them.
fn read_folder(root: &Path) -> Files {
    let mut files = Files::new();
    collect_files(root, root, &mut files);
    files
}

fn collect_files(root: &Path, dir: &Path, files: &mut Files) {
    for entry in fs::read_dir(dir).expect("read plugin folder") {
        let entry = entry.expect("folder entry");
        let path = entry.path();
        let file_type = entry.file_type().expect("file type");
        assert!(
            !file_type.is_symlink(),
            "symlink in package: {}",
            path.display()
        );
        if file_type.is_dir() {
            collect_files(root, &path, files);
        } else {
            let relative = path.strip_prefix(root).expect("path under root");
            let key = relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            files.insert(key, fs::read(&path).expect("read file"));
        }
    }
}

/// Unpacks a ZIP with the system `unzip` into a fresh directory and reads it back.
fn read_zip(archive: &Path) -> Files {
    let dir = std::env::temp_dir().join(format!("peppy-load-external-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create extraction folder");
    let status = Command::new("unzip")
        .arg("-q")
        .arg(archive)
        .arg("-d")
        .arg(&dir)
        .status()
        .expect("run unzip");
    assert!(status.success(), "unzip refused {}", archive.display());
    let files = read_folder(&dir);
    let _ = fs::remove_dir_all(&dir);
    files
}

fn manifest_of(files: &Files) -> PluginManifest {
    let bytes = files.get("peppy-plugin.json").expect("manifest present");
    let manifest: PluginManifest = serde_json::from_slice(bytes).expect("manifest parses");
    validate_manifest(&manifest).expect("manifest passes the contract");
    manifest
}

fn main_source(files: &Files, manifest: &PluginManifest) -> String {
    let bytes = files
        .get(&manifest.main)
        .unwrap_or_else(|| panic!("main {} present", manifest.main));
    String::from_utf8(bytes.clone()).expect("main is UTF-8")
}

fn context(kind: SurfaceKind, id: &str) -> RenderContext {
    RenderContext {
        surface: SurfaceRef {
            kind,
            id: id.to_owned(),
        },
        conversation_id: Some("conv-1".to_owned()),
        message_id: None,
        message: None,
        locale: "en".to_owned(),
        theme: Theme::Light,
    }
}

/// The surfaces a manifest contributes, as `(kind, id)` pairs. Message actions need a
/// message to render, so they are not rendered here.
fn contributed_surfaces(manifest: &PluginManifest) -> Vec<(SurfaceKind, String)> {
    let contributes = serde_json::to_value(&manifest.contributes).expect("contributes serialize");
    let ids = |key: &str| -> Vec<String> {
        contributes[key]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| item["id"].as_str().expect("contribution id").to_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut surfaces = Vec::new();
    surfaces.extend(ids("views").into_iter().map(|id| (SurfaceKind::View, id)));
    surfaces.extend(
        ids("conversationTabs")
            .into_iter()
            .map(|id| (SurfaceKind::ConversationTab, id)),
    );
    surfaces.extend(
        ids("composerActions")
            .into_iter()
            .map(|id| (SurfaceKind::ComposerAction, id)),
    );
    if !contributes["settings"].is_null() {
        surfaces.push((SurfaceKind::Settings, "settings".to_owned()));
    }
    surfaces
}

/// Starts the sandbox, runs `init`, then renders every contributed surface and checks each
/// tree with the shared validator. Returns the registered handlers.
fn load_and_render_every_surface(files: &Files, plugin_label: &str) -> GuestHandlers {
    let manifest = manifest_of(files);
    let source = main_source(files, &manifest);
    let sandbox = PluginSandbox::start(SandboxSpec {
        plugin_id: manifest.id.clone(),
        instance: 1,
        dispatcher: Arc::new(GrantedHost::default()),
    })
    .unwrap_or_else(|error| panic!("{plugin_label}: sandbox starts: {error:?}"));
    let handlers = sandbox
        .init(1, &manifest, &source)
        .unwrap_or_else(|error| panic!("{plugin_label}: init: {error:?}"));

    let surfaces = contributed_surfaces(&manifest);
    assert!(
        !surfaces.is_empty(),
        "{plugin_label} contributes at least one surface"
    );
    for (kind, id) in surfaces {
        let result = sandbox.render(1, context(kind, &id));
        let PluginRenderResult::Ok { tree } = result else {
            panic!("{plugin_label}: {kind:?} {id} did not render: {result:?}");
        };
        validate_tree(&tree)
            .unwrap_or_else(|error| panic!("{plugin_label}: {kind:?} {id} tree invalid: {error}"));
    }
    handlers
}

#[test]
fn sdk_hello_example_loads_and_renders_every_surface() {
    let files = read_folder(&hello_folder());
    let manifest = manifest_of(&files);
    let handlers = load_and_render_every_surface(&files, "hello");

    assert_eq!(manifest.id, "dev.peppy.hello");
    assert_eq!(handlers.views, vec!["hello".to_owned()]);
    assert_eq!(handlers.conversation_tabs, vec!["notes".to_owned()]);
    assert_eq!(handlers.composer_actions, vec!["greet".to_owned()]);
    assert!(handlers.settings);
}

#[test]
#[ignore = "needs PEPPY_PLUGIN_ZIP pointing at a built external plugin package"]
fn external_package_from_env_loads_and_renders_every_surface() {
    let Ok(zip) = std::env::var("PEPPY_PLUGIN_ZIP") else {
        eprintln!("PEPPY_PLUGIN_ZIP is not set; skipping the external package load");
        return;
    };
    let files = read_zip(Path::new(&zip));
    let handlers = load_and_render_every_surface(&files, "external package");
    let manifest = manifest_of(&files);
    assert_eq!(handlers.views.len(), manifest_view_count(&manifest));
}

fn manifest_view_count(manifest: &PluginManifest) -> usize {
    contributed_surfaces(manifest)
        .iter()
        .filter(|(kind, _)| *kind == SurfaceKind::View)
        .count()
}

#[test]
fn nested_package_files_are_read_with_their_relative_paths() {
    let dir = std::env::temp_dir().join(format!("peppy-nested-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create folder");
    for (name, bytes) in read_folder(&hello_folder()) {
        let target = dir.join(&name);
        fs::create_dir_all(target.parent().expect("parent")).expect("create parent");
        fs::write(target, bytes).expect("copy file");
    }
    let icon = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    fs::create_dir_all(dir.join("assets")).expect("assets folder");
    fs::write(dir.join("assets/icon.png"), icon).expect("write nested asset");

    let files = read_folder(&dir);
    assert_eq!(
        files.get("assets/icon.png").map(Vec::as_slice),
        Some(&icon[..])
    );
    assert!(files.contains_key("peppy-plugin.json"));
    assert!(files.contains_key("main.js"));
    load_and_render_every_surface(&files, "hello with nested assets");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sdk_hello_example_action_round_trip_uses_the_loaded_handlers() {
    let files = read_folder(&hello_folder());
    let manifest = manifest_of(&files);
    let source = main_source(&files, &manifest);
    let sandbox = PluginSandbox::start(SandboxSpec {
        plugin_id: manifest.id.clone(),
        instance: 1,
        dispatcher: Arc::new(GrantedHost::default()),
    })
    .expect("sandbox starts");
    sandbox.init(1, &manifest, &source).expect("init");

    let result = sandbox.action(
        1,
        context(SurfaceKind::ComposerAction, "greet"),
        UiEvent::Click {
            id: "greet-hello".to_owned(),
            item_id: None,
        },
    );
    let PluginActionResult::Ok { result } = result else {
        panic!("composer action failed: {result:?}");
    };
    assert!(matches!(
        result,
        ActionResult::Insert { text } if text == "Hello there!"
    ));
}
