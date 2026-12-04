//! Runs the SDK's hello example (`packages/plugin-sdk/examples/hello`) through the real wasm guest.
//! Every contributed surface is rendered or acted on, every returned tree must pass the shared
//! validator, and every action must return the expected `ActionResult` kind.

use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use peppy_plugin_api::{
    ActionResult, CallContext, HostDispatcher, HostError, HostErrorCode, InputValue, NoticeTone,
    PluginActionResult, PluginManifest, PluginRenderResult, RenderContext, SurfaceKind, SurfaceRef,
    Theme, UiEvent, UiTree, validate_tree,
};
use peppy_plugin_runtime::{GuestHandlers, PluginSandbox, SandboxSpec};
use serde_json::{Value, json};

/// In-memory host: the hello plugin's granted methods, and nothing else.
#[derive(Default)]
struct HelloHost {
    storage: Mutex<BTreeMap<String, Value>>,
}

impl HostDispatcher for HelloHost {
    fn call(&self, _ctx: &CallContext, method: &str, args: Value) -> Result<Value, HostError> {
        let mut storage = self.storage.lock().unwrap();
        match method {
            "conversations.list" => Ok(json!({
                "items": [
                    { "id": "conv-1", "title": "Ana", "unread": 2, "group": false },
                    { "id": "conv-2", "title": "Family", "unread": 0, "group": true }
                ]
            })),
            "messages.page" => Ok(json!({ "items": [] })),
            "storage.get" => {
                let key = args["key"].as_str().unwrap_or_default();
                Ok(json!({ "value": storage.get(key).cloned().unwrap_or(Value::Null) }))
            }
            "storage.set" => {
                let key = args["key"].as_str().unwrap_or_default().to_owned();
                storage.insert(key, args["value"].clone());
                Ok(json!({}))
            }
            _ => Err(HostError {
                code: HostErrorCode::PermissionDenied,
                message: format!("{method} is not granted"),
            }),
        }
    }
}

fn example_path(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/plugin-sdk/examples/hello")
        .join(file)
}

fn example_manifest() -> PluginManifest {
    let text = fs::read_to_string(example_path("peppy-plugin.json")).expect("read manifest");
    serde_json::from_str(&text).expect("manifest parses")
}

fn example_source() -> String {
    fs::read_to_string(example_path("main.js")).expect("read main.js")
}

fn context(kind: SurfaceKind, id: &str) -> RenderContext {
    RenderContext {
        surface: SurfaceRef {
            kind,
            id: id.to_owned(),
        },
        conversation_id: None,
        message_id: None,
        message: None,
        locale: "en".to_owned(),
        theme: Theme::Light,
    }
}

fn with_conversation(mut ctx: RenderContext, conversation_id: &str) -> RenderContext {
    ctx.conversation_id = Some(conversation_id.to_owned());
    ctx
}

fn click(id: &str, item_id: Option<&str>) -> UiEvent {
    UiEvent::Click {
        id: id.to_owned(),
        item_id: item_id.map(str::to_owned),
    }
}

fn submit(id: &str, values: &[(&str, &str)]) -> UiEvent {
    UiEvent::Submit {
        id: id.to_owned(),
        values: values
            .iter()
            .map(|(key, value)| ((*key).to_owned(), InputValue::Text((*value).to_owned())))
            .collect(),
    }
}

fn started() -> (PluginSandbox, GuestHandlers) {
    let sandbox = PluginSandbox::start(SandboxSpec {
        plugin_id: "dev.peppy.hello".to_owned(),
        instance: 1,
        dispatcher: Arc::new(HelloHost::default()),
    })
    .expect("sandbox starts");
    let handlers = sandbox
        .init(1, &example_manifest(), &example_source())
        .expect("hello plugin initialises");
    (sandbox, handlers)
}

/// Unwraps a render result and checks its tree with the shared validator.
fn render_tree(result: PluginRenderResult) -> UiTree {
    let PluginRenderResult::Ok { tree } = result else {
        panic!("render did not return a tree: {result:?}");
    };
    validate_tree(&tree).expect("rendered tree passes validate_tree");
    tree
}

/// Unwraps an action result and checks its kind.
fn action_kind(result: PluginActionResult) -> ActionResult {
    let PluginActionResult::Ok { result } = result else {
        panic!("action did not return a result: {result:?}");
    };
    result
}

#[test]
fn init_reports_every_contribution() {
    let (_sandbox, handlers) = started();
    assert_eq!(
        handlers,
        GuestHandlers {
            views: vec!["hello".to_owned()],
            conversation_tabs: vec!["notes".to_owned()],
            message_actions: Vec::new(),
            composer_actions: vec!["greet".to_owned()],
            settings: true,
        }
    );
}

#[test]
fn view_renders_recent_conversations_and_opens_one_on_click() {
    let (sandbox, _) = started();
    let tree = render_tree(sandbox.render(1, context(SurfaceKind::View, "hello")));
    let rendered = serde_json::to_value(&tree).unwrap();
    assert_eq!(rendered["root"]["type"], "stack");

    let result = action_kind(sandbox.action(
        1,
        context(SurfaceKind::View, "hello"),
        click("open-conversation", Some("conv-1")),
    ));
    assert!(matches!(
        result,
        ActionResult::Open { conversation_id } if conversation_id == "conv-1"
    ));

    let result = action_kind(sandbox.action(
        1,
        context(SurfaceKind::View, "hello"),
        click("unknown", None),
    ));
    assert!(matches!(result, ActionResult::None {}));
}

#[test]
fn conversation_tab_renders_with_and_without_a_conversation() {
    let (sandbox, _) = started();

    let without = render_tree(sandbox.render(1, context(SurfaceKind::ConversationTab, "notes")));
    assert_eq!(
        serde_json::to_value(&without).unwrap()["root"]["type"],
        "empty"
    );

    let ctx = with_conversation(context(SurfaceKind::ConversationTab, "notes"), "conv-1");
    render_tree(sandbox.render(1, ctx.clone()));

    let result = action_kind(sandbox.action(1, ctx, click("anything", None)));
    assert!(matches!(result, ActionResult::None {}));
}

#[test]
fn composer_action_inserts_the_greeting_and_ignores_other_clicks() {
    let (sandbox, _) = started();
    render_tree(sandbox.render(1, context(SurfaceKind::ComposerAction, "greet")));

    let result = action_kind(sandbox.action(
        1,
        context(SurfaceKind::ComposerAction, "greet"),
        click("greet-hello", None),
    ));
    assert!(matches!(
        result,
        ActionResult::Insert { text } if text == "Hello there!"
    ));

    let result = action_kind(sandbox.action(
        1,
        context(SurfaceKind::ComposerAction, "greet"),
        click("greet-thanks", None),
    ));
    assert!(matches!(
        result,
        ActionResult::Insert { text } if text == "Thanks, there."
    ));

    let result = action_kind(sandbox.action(
        1,
        context(SurfaceKind::ComposerAction, "greet"),
        UiEvent::Change {
            id: "greet-hello".to_owned(),
            value: InputValue::Flag(true),
        },
    ));
    assert!(matches!(result, ActionResult::None {}));
}

#[test]
fn settings_renders_a_form_and_saves_the_name() {
    let (sandbox, _) = started();
    let tree = render_tree(sandbox.render(1, context(SurfaceKind::Settings, "settings")));
    assert_eq!(serde_json::to_value(&tree).unwrap()["root"]["type"], "form");

    let result = action_kind(sandbox.action(
        1,
        context(SurfaceKind::Settings, "settings"),
        submit("save-name", &[("name", "Sam")]),
    ));
    assert!(matches!(
        result,
        ActionResult::Notice { tone: NoticeTone::Info, text } if text == "Saved."
    ));

    render_tree(sandbox.render(1, context(SurfaceKind::Settings, "settings")));

    let result = action_kind(sandbox.action(
        1,
        context(SurfaceKind::Settings, "settings"),
        submit("save-name", &[("name", "   ")]),
    ));
    assert!(matches!(
        result,
        ActionResult::Notice {
            tone: NoticeTone::Warning,
            ..
        }
    ));
}

#[test]
fn saved_name_is_used_by_the_composer_action() {
    let (sandbox, _) = started();
    action_kind(sandbox.action(
        1,
        context(SurfaceKind::Settings, "settings"),
        submit("save-name", &[("name", "Sam")]),
    ));

    let result = action_kind(sandbox.action(
        1,
        context(SurfaceKind::ComposerAction, "greet"),
        click("greet-thanks", None),
    ));
    assert!(matches!(
        result,
        ActionResult::Insert { text } if text == "Thanks, Sam."
    ));
}

#[test]
fn host_errors_are_peppy_host_errors_with_a_code() {
    // Same contributions as the example manifest, so `init` accepts the registration.
    let source = r#"
        const surface = {
          render() {
            try {
              peppy.host.call("not.granted", {});
              return peppy.ui.tree(peppy.ui.empty("no error"));
            } catch (error) {
              const isHostError = error instanceof PeppyHostError;
              return peppy.ui.tree(peppy.ui.empty(String(isHostError), error.code + ": " + error.message));
            }
          },
          action() { return { kind: "none" }; },
        };
        peppy.register({
          views: { hello: surface },
          conversationTabs: { notes: surface },
          composerActions: { greet: surface },
          settings: surface,
        });
    "#;
    let sandbox = PluginSandbox::start(SandboxSpec {
        plugin_id: "dev.peppy.hello".to_owned(),
        instance: 1,
        dispatcher: Arc::new(HelloHost::default()),
    })
    .expect("sandbox starts");
    sandbox
        .init(1, &example_manifest(), source)
        .expect("registration matches the manifest");

    let tree = render_tree(sandbox.render(1, context(SurfaceKind::View, "hello")));
    let rendered = serde_json::to_value(&tree).unwrap();
    assert_eq!(rendered["root"]["title"], "true");
    assert_eq!(
        rendered["root"]["text"],
        "permission_denied: not.granted is not granted"
    );
}
