//! Inbound size limits through the real wasm guest: a plugin source near the 1 MiB `init` cap
//! (contracts-plugins.md §8) must reach the guest and register normally.

use std::{fs, path::PathBuf, sync::Arc};

use peppy_plugin_api::{CallContext, HostDispatcher, HostError, PluginManifest};
use peppy_plugin_runtime::{PluginSandbox, SandboxSpec};
use serde_json::Value;

/// The `init` source cap in contracts-plugins.md §8 is 1 MiB.
const SOURCE_BYTES: usize = 1024 * 1024 - 4096;

struct NoHost;

impl HostDispatcher for NoHost {
    fn call(&self, _ctx: &CallContext, method: &str, _args: Value) -> Result<Value, HostError> {
        Err(HostError {
            code: peppy_plugin_api::HostErrorCode::PermissionDenied,
            message: format!("{method} is not granted"),
        })
    }
}

fn example_manifest() -> PluginManifest {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/plugin-sdk/examples/hello/peppy-plugin.json");
    serde_json::from_str(&fs::read_to_string(path).expect("read manifest"))
        .expect("manifest parses")
}

/// The hello example's `main.js`, preceded by a block comment that pads the source to about 1 MiB.
fn padded_source() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/plugin-sdk/examples/hello/main.js");
    let hello = fs::read_to_string(path).expect("read main.js");
    let padding = "x".repeat(SOURCE_BYTES - hello.len() - "/*  */\n".len());
    let source = format!("/* {padding} */\n{hello}");
    assert!(source.len() > 1000 * 1024, "source is about 1 MiB");
    assert!(source.len() <= SOURCE_BYTES + 1024);
    source
}

#[test]
fn init_accepts_a_one_mebibyte_source() {
    let sandbox = PluginSandbox::start(SandboxSpec {
        plugin_id: "dev.peppy.hello".to_owned(),
        instance: 1,
        dispatcher: Arc::new(NoHost),
    })
    .expect("sandbox starts");

    let handlers = sandbox
        .init(1, &example_manifest(), &padded_source())
        .expect("a 1 MiB source initialises");
    assert_eq!(handlers.views, vec!["hello".to_owned()]);
    assert_eq!(handlers.composer_actions, vec!["greet".to_owned()]);
    assert!(handlers.settings);
}
