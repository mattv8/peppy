//! Package and runtime together: the SDK hello example is previewed and installed through
//! `peppy-plugin-package`, loaded back, and every contributed surface is rendered through
//! `peppy-plugin-runtime`. Spec §7 "Real packages" for the desktop side.

use std::{path::PathBuf, sync::Arc};

use super::super::links::tests::{plugin_zip_manifest, test_public_key, test_signature};
use peppy_plugin_api::{
    validate_tree, CallContext, HostDispatcher, HostError, HostErrorCode, PluginRenderResult,
    RenderContext, SurfaceKind, SurfaceRef, Theme,
};
use peppy_plugin_package::PluginStore;
use peppy_plugin_runtime::{PluginSandbox, SandboxSpec};
use serde_json::{json, Value};
use tempfile::TempDir;

const GRANT_KEY: [u8; 32] = [7; 32];

/// Grants the hello plugin's calls and refuses everything else.
struct HelloGrants;

impl HostDispatcher for HelloGrants {
    fn call(&self, _ctx: &CallContext, method: &str, _args: Value) -> Result<Value, HostError> {
        match method {
            "conversations.list" => Ok(json!({ "items": [] })),
            "messages.page" => Ok(json!({ "items": [] })),
            "storage.get" => Ok(json!({ "value": null })),
            "storage.set" => Ok(json!({})),
            _ => Err(HostError {
                code: HostErrorCode::PermissionDenied,
                message: format!("{method} is not granted"),
            }),
        }
    }
}

fn hello_folder() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../packages/plugin-sdk/examples/hello")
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

#[test]
fn hello_example_installs_loads_and_renders_through_the_package_and_runtime() {
    let root = TempDir::new().expect("store root");
    let mut store = PluginStore::open(root.path(), "binding-a", GRANT_KEY).expect("store opens");

    let folder = hello_folder();
    let manifest = std::fs::read_to_string(folder.join("peppy-plugin.json")).unwrap();
    let main = std::fs::read_to_string(folder.join("main.js")).unwrap();
    let zip = plugin_zip_manifest(&manifest, &main);
    let preview = store
        .preview_signed_zip(&zip, &test_public_key(1), &test_signature(&zip, 1))
        .expect("hello previews as a valid package");
    assert_eq!(preview.manifest.id, "dev.peppy.hello");
    store.install(&preview.preview_id).expect("hello installs");

    let installed = store.load("dev.peppy.hello").expect("hello loads back");
    assert_eq!(installed.tree_hash, preview.tree_hash);
    let main = installed
        .files
        .iter()
        .find(|file| file.path == installed.manifest.main)
        .expect("main file is part of the installed tree");
    let source = String::from_utf8(main.bytes.clone()).expect("main is UTF-8");

    let sandbox = PluginSandbox::start(SandboxSpec {
        plugin_id: installed.manifest.id.clone(),
        instance: 1,
        dispatcher: Arc::new(HelloGrants),
    })
    .expect("sandbox starts");
    let handlers = sandbox
        .init(1, &installed.manifest, &source)
        .expect("hello initialises");
    assert_eq!(handlers.views, vec!["hello".to_owned()]);
    assert_eq!(handlers.conversation_tabs, vec!["notes".to_owned()]);
    assert_eq!(handlers.composer_actions, vec!["greet".to_owned()]);
    assert!(handlers.settings);

    for (kind, id) in [
        (SurfaceKind::View, "hello"),
        (SurfaceKind::ConversationTab, "notes"),
        (SurfaceKind::ComposerAction, "greet"),
        (SurfaceKind::Settings, "settings"),
    ] {
        let PluginRenderResult::Ok { tree } = sandbox.render(1, context(kind, id)) else {
            panic!("{id} did not render a tree");
        };
        validate_tree(&tree).unwrap_or_else(|error| panic!("{id} tree invalid: {error}"));
    }
}
