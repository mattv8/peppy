//! Sandbox tests: the happy path, every hostile case in spec §6, forged guest ABI values, the
//! import allowlist and the S1 no-native-engine rule. Measurements are `#[ignore]`d and run with
//! `--ignored --nocapture` (see `lanes/W2-P-RT.md`).

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use peppy_plugin_api::{
    ActionResult, CallContext, HostDispatcher, HostError, HostErrorCode, PluginActionResult,
    PluginErrorCode, PluginManifest, PluginMessage, PluginRenderResult, RenderContext, StopReason,
    SurfaceKind, SurfaceRef, Theme, UiEvent,
};
use serde_json::{Value, json};

use crate::{
    GuestHandlers, PluginSandbox, RuntimeError, RuntimeFailure, SandboxSpec,
    guest::{
        ACTION_OUTPUT_BYTES, CALL_INPUT_BYTES, HOST_REQUEST_BYTES, HOST_RESPONSE_BYTES,
        INIT_INPUT_BYTES, INIT_SOURCE_BYTES, RENDER_OUTPUT_BYTES, TREE_BYTES, fuel_per_second,
        fuel_slice,
    },
    host::encode_response,
    sandbox::{Failure, call_value, decode_action, decode_tree, parse_init},
};

const PLUGIN_SOURCE: &str = include_str!("../tests/fixtures/main.js");

/// Stores plugin storage in memory and grants nothing else but `context.current` and `fetch`.
#[derive(Default)]
struct FakeHost {
    storage: Mutex<BTreeMap<String, Value>>,
    calls: Mutex<Vec<String>>,
}

impl HostDispatcher for FakeHost {
    fn call(&self, ctx: &CallContext, method: &str, args: Value) -> Result<Value, HostError> {
        self.calls.lock().unwrap().push(method.to_owned());
        let mut storage = self.storage.lock().unwrap();
        match method {
            "context.current" => Ok(json!({ "surface": ctx.surface })),
            "storage.get" => {
                let key = args["key"].as_str().unwrap_or_default();
                Ok(json!({ "value": storage.get(key).cloned().unwrap_or(Value::Null) }))
            }
            "storage.set" => {
                let key = args["key"].as_str().unwrap_or_default().to_owned();
                storage.insert(key, args["value"].clone());
                Ok(json!({}))
            }
            "storage.keys" => Ok(json!({ "keys": storage.keys().collect::<Vec<_>>() })),
            "fetch.request" => Ok(json!({ "status": 200, "headers": {}, "bodyText": "ok" })),
            _ => Err(HostError {
                code: HostErrorCode::PermissionDenied,
                message: format!("{method} is not granted"),
            }),
        }
    }
}

fn manifest() -> PluginManifest {
    serde_json::from_str(include_str!(
        "../../../packages/contracts/fixtures/plugin-manifest-valid.json"
    ))
    .expect("manifest fixture parses")
}

fn sandbox(dispatcher: Arc<FakeHost>) -> PluginSandbox {
    sandbox_with_budget(dispatcher, None)
}

fn sandbox_with_budget(dispatcher: Arc<FakeHost>, budget: Option<Duration>) -> PluginSandbox {
    PluginSandbox::start(SandboxSpec {
        plugin_id: "com.example.notes".to_owned(),
        instance: 1,
        dispatcher,
        call_budget: budget,
    })
    .expect("sandbox starts")
}

fn context(kind: SurfaceKind, id: &str, locale: &str) -> RenderContext {
    RenderContext {
        surface: SurfaceRef {
            kind,
            id: id.to_owned(),
        },
        conversation_id: None,
        message_id: None,
        message: None,
        locale: locale.to_owned(),
        theme: Theme::Light,
    }
}

fn inbox(locale: &str) -> RenderContext {
    context(SurfaceKind::View, "inbox", locale)
}

fn started(dispatcher: Arc<FakeHost>) -> PluginSandbox {
    started_with_budget(dispatcher, None)
}

fn started_with_budget(dispatcher: Arc<FakeHost>, budget: Option<Duration>) -> PluginSandbox {
    let sandbox = sandbox_with_budget(dispatcher, budget);
    sandbox
        .init(1, &manifest(), PLUGIN_SOURCE)
        .expect("plugin initialises");
    sandbox
}

fn render_stop(result: PluginRenderResult) -> StopReason {
    match result {
        PluginRenderResult::Stopped { reason } => reason,
        other => panic!("expected a stop, got {other:?}"),
    }
}

#[test]
fn browser_guest_resumes_only_the_pending_storage_read() {
    use crate::{BrowserPlugin, BrowserStep, StorageRequestId};

    let mut plugin = BrowserPlugin::new(7, 1, manifest()).unwrap();
    assert!(matches!(
        plugin.begin_init(PLUGIN_SOURCE).unwrap(),
        BrowserStep::Initialized(_),
    ));
    let BrowserStep::StorageGet(request) = plugin.begin_render(inbox("slow")).unwrap() else {
        panic!("the embedded guest did not suspend for storage.get");
    };
    assert_eq!(request.key, "slow");
    assert_eq!(request.context.generation, 1);
    assert!(plugin.begin_render(inbox("en")).is_err());
    let wrong = StorageRequestId {
        instance: 8,
        ..request.id
    };
    assert!(plugin.resume_storage_get(wrong, Ok(None)).is_err());

    let BrowserStep::Rendered(PluginRenderResult::Ok { tree }) = plugin
        .resume_storage_get(request.id, Ok(Some(json!("from storage"))))
        .unwrap()
    else {
        panic!("a valid storage reply did not finish the render");
    };
    assert_eq!(
        serde_json::to_value(&tree.root).unwrap()["text"],
        "from storage"
    );
    assert!(plugin.resume_storage_get(request.id, Ok(None)).is_err());
    let BrowserStep::Rendered(PluginRenderResult::Ok { tree }) =
        plugin.begin_render(inbox("denied")).unwrap()
    else {
        panic!("an unsupported host method was dispatched");
    };
    assert_eq!(
        serde_json::to_value(tree.root).unwrap()["text"],
        "PeppyHostError:unavailable",
    );
}

fn browser_started() -> crate::BrowserPlugin {
    let mut plugin = crate::BrowserPlugin::new(7, 1, manifest()).unwrap();
    assert!(matches!(
        plugin.begin_init(PLUGIN_SOURCE).unwrap(),
        crate::BrowserStep::Initialized(_),
    ));
    plugin
}

fn storage_click() -> UiEvent {
    UiEvent::Click {
        id: "storage".to_owned(),
        item_id: None,
    }
}

fn translate_context(locale: &str) -> RenderContext {
    let mut ctx = context(SurfaceKind::MessageAction, "translate", locale);
    ctx.conversation_id = Some("c1".to_owned());
    ctx.message = Some(
        serde_json::from_value::<PluginMessage>(json!({
            "id": "m1",
            "conversationId": "c1",
            "direction": "incoming",
            "body": "hola",
            "sentAt": "2026-12-04T10:00:00Z",
            "attachments": []
        }))
        .expect("message fixture"),
    );
    ctx
}

#[test]
fn browser_action_suspends_for_storage_and_matches_native_output() {
    use crate::{BrowserStep, StorageRequestId};

    let host = Arc::new(FakeHost::default());
    host.storage
        .lock()
        .unwrap()
        .insert("slow".to_owned(), json!("from storage"));
    let native = started(Arc::clone(&host));
    let PluginActionResult::Ok { result: expected } =
        native.action(1, inbox("en"), storage_click())
    else {
        panic!("native action did not finish");
    };

    let mut plugin = browser_started();
    let BrowserStep::StorageGet(request) =
        plugin.begin_action(inbox("en"), storage_click()).unwrap()
    else {
        panic!("the browser action did not suspend for storage.get");
    };
    assert_eq!(request.key, "slow");
    assert!(plugin.begin_render(inbox("en")).is_err());
    let wrong = StorageRequestId {
        nonce: request.id.nonce + 1,
        ..request.id
    };
    assert!(plugin.resume_storage_get(wrong, Ok(None)).is_err());
    let BrowserStep::ActionCompleted(PluginActionResult::Ok { result }) = plugin
        .resume_storage_get(request.id, Ok(Some(json!("from storage"))))
        .unwrap()
    else {
        panic!("the browser action did not finish after its storage reply");
    };
    assert_eq!(result, expected);
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        json!({ "kind": "notice", "tone": "info", "text": "from storage" }),
    );
}

#[test]
fn browser_run_suspends_for_storage_and_matches_native_output() {
    use crate::BrowserStep;

    let host = Arc::new(FakeHost::default());
    host.storage
        .lock()
        .unwrap()
        .insert("slow".to_owned(), json!("from storage"));
    let native = started(Arc::clone(&host));
    let PluginActionResult::Ok { result: expected } = native.run(1, translate_context("slow"))
    else {
        panic!("native run did not finish");
    };

    let mut plugin = browser_started();
    let BrowserStep::StorageGet(request) = plugin.begin_run(translate_context("slow")).unwrap()
    else {
        panic!("the browser run did not suspend for storage.get");
    };
    let BrowserStep::ActionCompleted(PluginActionResult::Ok { result }) = plugin
        .resume_storage_get(request.id, Ok(Some(json!("from storage"))))
        .unwrap()
    else {
        panic!("the browser run did not finish after its storage reply");
    };
    assert_eq!(result, expected);
}

#[test]
fn invalid_browser_action_output_is_reported_and_the_instance_is_reused() {
    use crate::BrowserStep;

    let host = Arc::new(FakeHost::default());
    let native = started(Arc::clone(&host));
    let invalid = UiEvent::Click {
        id: "invalid".to_owned(),
        item_id: None,
    };
    let expected = native.action(1, inbox("en"), invalid.clone());
    assert_eq!(
        expected,
        PluginActionResult::Stopped {
            reason: StopReason::InvalidOutput
        }
    );

    let mut plugin = browser_started();
    assert!(matches!(
        plugin.begin_action(inbox("en"), invalid).unwrap(),
        BrowserStep::ActionCompleted(result) if result == expected,
    ));
    assert!(matches!(
        plugin.begin_run(translate_context("invalid")).unwrap(),
        BrowserStep::ActionCompleted(PluginActionResult::Stopped {
            reason: StopReason::InvalidOutput
        }),
    ));
    let BrowserStep::StorageGet(request) =
        plugin.begin_action(inbox("en"), storage_click()).unwrap()
    else {
        panic!("the instance did not serve a valid action after invalid output");
    };
    assert!(matches!(
        plugin
            .resume_storage_get(request.id, Ok(Some(json!("from storage"))))
            .unwrap(),
        BrowserStep::ActionCompleted(PluginActionResult::Ok { .. }),
    ));
    assert!(matches!(
        plugin.begin_render(inbox("en")).unwrap(),
        BrowserStep::Rendered(PluginRenderResult::Ok { .. }),
    ));
}

#[test]
fn browser_action_accepts_an_attachment_above_the_render_output_cap() {
    use crate::BrowserStep;

    let mut plugin = browser_started();
    let event = UiEvent::Click {
        id: "large-attachment".to_owned(),
        item_id: None,
    };
    let outcome = plugin
        .begin_action(
            context(SurfaceKind::ComposerAction, "templates", "en"),
            event,
        )
        .unwrap();
    let BrowserStep::ActionCompleted(PluginActionResult::Ok {
        result: ActionResult::Attach { bytes_base64, .. },
    }) = outcome
    else {
        panic!("the attachment did not fit the action budget: {outcome:?}");
    };
    assert_eq!(bytes_base64.len(), 4 * 83 * 1024);
    assert!(bytes_base64.len() > crate::RENDER_OUTPUT_BYTES);
}

#[test]
fn stale_browser_action_replies_do_not_advance_the_continuation() {
    use crate::{BrowserStep, StorageRequestId};

    let mut plugin = browser_started();
    let BrowserStep::StorageGet(request) = plugin.begin_run(translate_context("slow")).unwrap()
    else {
        panic!("the run did not suspend");
    };
    let stale = StorageRequestId {
        generation: request.id.generation + 1,
        ..request.id
    };
    assert!(plugin.resume_storage_get(stale, Ok(None)).is_err());
    assert!(plugin.begin_action(inbox("en"), storage_click()).is_err());
    assert!(matches!(
        plugin
            .resume_storage_get(request.id, Ok(Some(json!("from storage"))))
            .unwrap(),
        BrowserStep::ActionCompleted(PluginActionResult::Ok { .. }),
    ));
    assert!(plugin.resume_storage_get(request.id, Ok(None)).is_err());
}

#[test]
fn init_reports_the_registered_handlers() {
    let sandbox = sandbox(Arc::new(FakeHost::default()));
    let handlers = sandbox.init(1, &manifest(), PLUGIN_SOURCE).expect("init");
    assert_eq!(
        handlers,
        GuestHandlers {
            views: vec!["inbox".to_owned()],
            conversation_tabs: vec!["notes".to_owned()],
            message_actions: vec!["translate".to_owned()],
            composer_actions: vec!["templates".to_owned()],
            settings: true,
        }
    );
}

#[test]
fn happy_path_runs_view_tab_message_and_composer_handlers() {
    let host = Arc::new(FakeHost::default());
    let sandbox = started(Arc::clone(&host));

    let PluginRenderResult::Ok { tree } = sandbox.render(1, inbox("en")) else {
        panic!("view render failed");
    };
    assert_eq!(serde_json::to_value(&tree.root).unwrap()["type"], "stack");

    let click = UiEvent::Click {
        id: "refresh".to_owned(),
        item_id: None,
    };
    assert!(matches!(
        sandbox.action(1, inbox("en"), click),
        PluginActionResult::Ok {
            result: ActionResult::Render { .. }
        }
    ));

    let tab = context(SurfaceKind::ConversationTab, "notes", "en");
    assert!(matches!(
        sandbox.render(1, tab.clone()),
        PluginRenderResult::Ok { .. }
    ));
    let saved = sandbox.action(
        1,
        tab,
        UiEvent::Click {
            id: "save".to_owned(),
            item_id: None,
        },
    );
    assert!(matches!(
        saved,
        PluginActionResult::Ok {
            result: ActionResult::Notice { .. }
        }
    ));
    assert_eq!(
        host.storage.lock().unwrap().get("note"),
        Some(&json!("save"))
    );

    let mut message_ctx = context(SurfaceKind::MessageAction, "translate", "en");
    message_ctx.conversation_id = Some("c1".to_owned());
    message_ctx.message = Some(
        serde_json::from_value::<PluginMessage>(json!({
            "id": "m1",
            "conversationId": "c1",
            "direction": "incoming",
            "body": "hola",
            "sentAt": "2026-12-04T10:00:00Z",
            "attachments": []
        }))
        .expect("message fixture"),
    );
    assert_eq!(
        sandbox.run(1, message_ctx),
        PluginActionResult::Ok {
            result: ActionResult::Copy {
                text: "hola:messageAction".to_owned()
            }
        }
    );

    let composer = context(SurfaceKind::ComposerAction, "templates", "en");
    assert!(matches!(
        sandbox.render(1, composer.clone()),
        PluginRenderResult::Ok { .. }
    ));
    assert_eq!(
        sandbox.action(
            1,
            composer,
            UiEvent::Click {
                id: "insert".to_owned(),
                item_id: None
            }
        ),
        PluginActionResult::Ok {
            result: ActionResult::Insert {
                text: "Hello".to_owned()
            }
        }
    );

    assert!(
        host.calls
            .lock()
            .unwrap()
            .contains(&"context.current".to_owned())
    );
}

#[test]
fn settings_surface_uses_fetch_through_the_host() {
    let sandbox = started(Arc::new(FakeHost::default()));
    let settings = context(SurfaceKind::Settings, "settings", "en");
    assert_eq!(
        sandbox.render(1, settings),
        PluginRenderResult::Ok {
            tree: serde_json::from_value(json!({
                "version": 1,
                "root": { "type": "text", "text": "200 ok" }
            }))
            .unwrap()
        }
    );
}

#[test]
fn host_errors_reach_the_guest_as_peppy_host_error() {
    let sandbox = started(Arc::new(FakeHost::default()));
    let PluginRenderResult::Ok { tree } = sandbox.render(1, inbox("denied")) else {
        panic!("render failed");
    };
    assert_eq!(
        serde_json::to_value(&tree.root).unwrap()["text"],
        "PeppyHostError:permission_denied"
    );
}

#[test]
fn register_must_run_exactly_once() {
    let sandbox = sandbox(Arc::new(FakeHost::default()));
    let missing = sandbox.init(1, &manifest(), "const x = 1;");
    assert!(matches!(
        missing,
        Err(RuntimeFailure::Error {
            code: PluginErrorCode::InvalidOutput,
            ..
        })
    ));
    let twice = sandbox.init(1, &manifest(), "peppy.register({}); peppy.register({});");
    assert!(matches!(
        twice,
        Err(RuntimeFailure::Error {
            code: PluginErrorCode::InvalidOutput,
            ..
        })
    ));
}

#[test]
fn registered_ids_must_match_the_manifest() {
    let sandbox = sandbox(Arc::new(FakeHost::default()));
    let result = sandbox.init(
        1,
        &manifest(),
        "peppy.register({ views: { other: { render() {} } } });",
    );
    assert_eq!(
        result,
        Err(RuntimeFailure::Stopped(StopReason::InvalidOutput))
    );
}

#[test]
fn missing_handler_reports_handler_missing() {
    let sandbox = started(Arc::new(FakeHost::default()));
    let result = sandbox.render(1, context(SurfaceKind::View, "unknown", "en"));
    assert!(matches!(
        result,
        PluginRenderResult::Error {
            code: PluginErrorCode::HandlerMissing,
            ..
        }
    ));
}

#[test]
fn thrown_errors_are_reported_and_the_sandbox_keeps_serving() {
    let sandbox = started(Arc::new(FakeHost::default()));
    let PluginRenderResult::Error { code, message } = sandbox.render(1, inbox("throw")) else {
        panic!("expected a handler error");
    };
    assert_eq!(code, PluginErrorCode::HandlerThrew);
    assert!(message.contains("boom"));
    assert!(matches!(
        sandbox.render(1, inbox("en")),
        PluginRenderResult::Ok { .. }
    ));
}

#[test]
fn deep_recursion_throws_inside_the_guest() {
    let sandbox = started(Arc::new(FakeHost::default()));
    let recursed = sandbox.render(1, inbox("recurse"));
    println!("RECURSE => {recursed:?}");
    assert!(matches!(
        recursed,
        PluginRenderResult::Error {
            code: PluginErrorCode::HandlerThrew,
            ..
        }
    ));
    assert!(matches!(
        sandbox.render(1, inbox("en")),
        PluginRenderResult::Ok { .. }
    ));
}

#[test]
fn huge_return_value_is_invalid_output() {
    let sandbox = started(Arc::new(FakeHost::default()));
    assert_eq!(
        render_stop(sandbox.render(1, inbox("huge"))),
        StopReason::InvalidOutput
    );
    assert!(matches!(
        sandbox.render(1, inbox("en")),
        PluginRenderResult::Ok { .. }
    ));
}

/// The memory cap must stop the bomb before the wall budget does. The budget is widened for this
/// test only, so a loaded machine cannot turn the expected `Memory` into `Timeout`.
#[test]
fn memory_bomb_stops_the_sandbox_as_memory() {
    let sandbox = started_with_budget(Arc::new(FakeHost::default()), Some(Duration::from_secs(60)));
    assert_eq!(
        render_stop(sandbox.render(1, inbox("bomb"))),
        StopReason::Memory
    );
    assert_eq!(
        render_stop(sandbox.render(1, inbox("en"))),
        StopReason::Memory
    );
}

#[test]
fn infinite_loop_times_out_and_the_sandbox_is_rebuilt() {
    let sandbox = started(Arc::new(FakeHost::default()));
    let started_at = Instant::now();
    assert_eq!(
        render_stop(sandbox.render(1, inbox("loop"))),
        StopReason::Timeout
    );
    assert!(
        started_at.elapsed() < Duration::from_millis(2500),
        "loop was not cut off at the 2 s wall deadline"
    );
    assert!(matches!(
        sandbox.render(1, inbox("en")),
        PluginRenderResult::Ok { .. }
    ));
}

/// A host call that overruns the invocation deadline is abandoned and the call stops as a timeout.
#[test]
fn host_call_past_the_deadline_stops_the_call() {
    struct SlowHost;
    impl HostDispatcher for SlowHost {
        fn call(
            &self,
            _ctx: &CallContext,
            _method: &str,
            _args: Value,
        ) -> Result<Value, HostError> {
            std::thread::sleep(Duration::from_secs(5));
            Ok(json!({ "value": null }))
        }
    }
    let sandbox = PluginSandbox::start(SandboxSpec {
        plugin_id: "com.example.notes".to_owned(),
        instance: 1,
        dispatcher: Arc::new(SlowHost),
        call_budget: None,
    })
    .expect("sandbox starts");
    sandbox.init(1, &manifest(), PLUGIN_SOURCE).expect("init");
    let started_at = Instant::now();
    assert_eq!(
        render_stop(sandbox.render(1, inbox("slow"))),
        StopReason::Timeout
    );
    assert!(
        started_at.elapsed() < Duration::from_secs(4),
        "deadline was not enforced"
    );
}

#[test]
fn three_timeouts_within_a_minute_stop_the_sandbox() {
    let sandbox = started(Arc::new(FakeHost::default()));
    assert_eq!(
        render_stop(sandbox.render(1, inbox("loop"))),
        StopReason::Timeout
    );
    assert_eq!(
        render_stop(sandbox.render(1, inbox("loop"))),
        StopReason::Timeout
    );
    assert_eq!(
        render_stop(sandbox.render(1, inbox("loop"))),
        StopReason::TooManyTimeouts
    );
    assert_eq!(
        render_stop(sandbox.render(1, inbox("en"))),
        StopReason::TooManyTimeouts
    );
}

#[test]
fn unexpected_import_module_is_refused_at_load() {
    let bytes = guest_module(Some(("env", "abort")), 0, 0, 0);
    assert_eq!(
        crate::guest::compile(&bytes).err(),
        Some(RuntimeError::ImportNotAllowed("env.abort".to_owned()))
    );
}

#[test]
fn allowed_imports_pass_validation() {
    let bytes = guest_module(Some(("peppy", "host_call")), 0, 0, 0);
    assert!(crate::guest::compile(&bytes).is_ok());
}

#[test]
fn forged_result_pointer_is_invalid_output() {
    let sandbox = PluginSandbox::start_with_module(
        SandboxSpec {
            plugin_id: "com.example.notes".to_owned(),
            instance: 1,
            dispatcher: Arc::new(FakeHost::default()),
            call_budget: None,
        },
        &guest_module(None, 0x7fff_0000, 16, 0),
    )
    .expect("module loads");
    assert_eq!(
        sandbox.init(1, &manifest(), "x"),
        Err(RuntimeFailure::Stopped(StopReason::InvalidOutput))
    );
}

#[test]
fn forged_result_length_is_invalid_output() {
    let sandbox = PluginSandbox::start_with_module(
        SandboxSpec {
            plugin_id: "com.example.notes".to_owned(),
            instance: 1,
            dispatcher: Arc::new(FakeHost::default()),
            call_budget: None,
        },
        &guest_module(None, 1024, 0x7fff_ffff, 0),
    )
    .expect("module loads");
    assert_eq!(
        sandbox.init(1, &manifest(), "x"),
        Err(RuntimeFailure::Stopped(StopReason::InvalidOutput))
    );
}

#[test]
fn forged_negative_status_is_invalid_output() {
    let sandbox = PluginSandbox::start_with_module(
        SandboxSpec {
            plugin_id: "com.example.notes".to_owned(),
            instance: 1,
            dispatcher: Arc::new(FakeHost::default()),
            call_budget: None,
        },
        &guest_module(None, 1024, 0, -1),
    )
    .expect("module loads");
    assert_eq!(
        sandbox.init(1, &manifest(), "x"),
        Err(RuntimeFailure::Stopped(StopReason::InvalidOutput))
    );
}

#[test]
fn no_native_engine_is_linked() {
    // S1: the host crate depends on wasmi only; no JavaScript engine runs natively.
    let manifest_text = include_str!("../Cargo.toml");
    for forbidden in ["quickjs", "boa_engine", "v8", "deno_core", "mozjs"] {
        assert!(
            !manifest_text.contains(forbidden),
            "native engine dependency {forbidden} present"
        );
    }
    assert!(manifest_text.contains("wasmi"));
    assert!(crate::guest_wasm().starts_with(b"\0asm"));
}

#[test]
fn queue_capacity_is_bounded_at_32() {
    assert_eq!(crate::QUEUE_CAPACITY, 32);
}

/// Measures the fuel one `spin` call uses and the wall time it takes. Ignored; record the output.
#[test]
#[ignore = "measurement"]
fn measure_cold_start_call_latency_and_fuel_rate() {
    let dispatcher: Arc<dyn HostDispatcher> = Arc::new(FakeHost::default());

    let cold = Instant::now();
    crate::guest::compiled_guest().expect("guest compiles");
    let compile = cold.elapsed();

    let started_at = Instant::now();
    let sandbox = PluginSandbox::start(SandboxSpec {
        plugin_id: "com.example.notes".to_owned(),
        instance: 1,
        dispatcher,
        call_budget: None,
    })
    .expect("start");
    sandbox.init(1, &manifest(), PLUGIN_SOURCE).expect("init");
    let instantiate_and_init = started_at.elapsed();

    let mut samples = Vec::new();
    for _ in 0..200 {
        let call = Instant::now();
        assert!(matches!(
            sandbox.render(1, inbox("en")),
            PluginRenderResult::Ok { .. }
        ));
        samples.push(call.elapsed());
    }
    samples.sort();

    let spin_start = Instant::now();
    let spun = sandbox.render(1, inbox("spin"));
    let spin = spin_start.elapsed();
    assert!(
        matches!(spun, PluginRenderResult::Ok { .. }),
        "spin failed: {spun:?}"
    );
    let fuel = crate::sandbox::LAST_FUEL_USED.load(std::sync::atomic::Ordering::SeqCst);

    println!("guest compile (once per process): {compile:?}");
    println!("cold start (instantiate + init):  {instantiate_and_init:?}");
    println!(
        "render latency p50 {:?} p95 {:?}",
        samples[100], samples[190]
    );
    println!(
        "spin call: fuel {fuel}, wall {spin:?}, fuel/s {:.0}, fuel per 2 s {:.0}",
        fuel as f64 / spin.as_secs_f64(),
        fuel as f64 / spin.as_secs_f64() * 2.0
    );
}

/// Builds a guest-shaped module. `import` adds one function import; the exports return
/// `result_ptr`, `result_len` and `status`. `alloc` returns 1024 so the host writes input there.
fn guest_module(
    import: Option<(&str, &str)>,
    result_ptr: i32,
    result_len: i32,
    status: i32,
) -> Vec<u8> {
    fn leb_unsigned(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }
    fn leb_signed(mut value: i64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            let done = (value == 0 && byte & 0x40 == 0) || (value == -1 && byte & 0x40 != 0);
            if done {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }
    fn name(text: &str) -> Vec<u8> {
        let mut out = leb_unsigned(text.len() as u64);
        out.extend_from_slice(text.as_bytes());
        out
    }
    fn section(id: u8, body: Vec<u8>) -> Vec<u8> {
        let mut out = vec![id];
        out.extend(leb_unsigned(body.len() as u64));
        out.extend(body);
        out
    }
    fn vector(items: Vec<Vec<u8>>) -> Vec<u8> {
        let mut out = leb_unsigned(items.len() as u64);
        for item in items {
            out.extend(item);
        }
        out
    }
    fn body(code: Vec<u8>) -> Vec<u8> {
        let mut out = leb_unsigned(code.len() as u64 + 1);
        out.push(0); // no locals
        out.extend(code);
        out
    }
    fn const_i32(value: i32) -> Vec<u8> {
        let mut out = vec![0x41];
        out.extend(leb_signed(i64::from(value)));
        out.push(0x0b);
        out
    }
    const I32: u8 = 0x7f;
    let func_type = |params: &[u8], results: &[u8]| {
        let mut out = vec![0x60];
        out.extend(vector(params.iter().map(|p| vec![*p]).collect()));
        out.extend(vector(results.iter().map(|r| vec![*r]).collect()));
        out
    };
    let mut module = b"\0asm\x01\x00\x00\x00".to_vec();
    // Types: 0 (i32)->i32, 1 ()->(), 2 (i32,i32)->i32, 3 ()->i32.
    module.extend(section(
        1,
        vector(vec![
            func_type(&[I32], &[I32]),
            func_type(&[], &[]),
            func_type(&[I32, I32], &[I32]),
            func_type(&[], &[I32]),
        ]),
    ));
    if let Some((module_name, field)) = import {
        let mut entry = name(module_name);
        entry.extend(name(field));
        entry.push(0x00);
        entry.extend(leb_unsigned(0));
        module.extend(section(2, vector(vec![entry])));
    }
    // Functions: alloc, reset, init, call, result_ptr, result_len.
    module.extend(section(
        3,
        vector([0u8, 1, 2, 2, 3, 3].iter().map(|t| vec![*t]).collect()),
    ));
    // Memory: min 1, max 16 pages.
    module.extend(section(5, vector(vec![vec![0x01, 0x01, 0x10]])));
    let exports = [
        ("memory", 0x02u8, 0u8),
        ("peppy_alloc", 0x00, 0),
        ("peppy_reset", 0x00, 1),
        ("peppy_init", 0x00, 2),
        ("peppy_call", 0x00, 3),
        ("peppy_result_ptr", 0x00, 4),
        ("peppy_result_len", 0x00, 5),
    ];
    module.extend(section(
        7,
        vector(
            exports
                .iter()
                .map(|(export, kind, index)| {
                    let mut entry = name(export);
                    entry.push(*kind);
                    entry.extend(leb_unsigned(u64::from(*index)));
                    entry
                })
                .collect(),
        ),
    ));
    let bodies = vec![
        body(const_i32(1024)),
        body(vec![0x0b]),
        body(const_i32(status)),
        body(const_i32(status)),
        body(const_i32(result_ptr)),
        body(const_i32(result_len)),
    ];
    module.extend(section(10, vector(bodies)));
    module
}

/// Stops a call in the middle of a host call that outlives its deadline; the dispatcher writes
/// only while it is still inside the deadline, so the late write is never observable.
struct LateWriter {
    late_write: Arc<AtomicBool>,
}

impl HostDispatcher for LateWriter {
    fn call(&self, _ctx: &CallContext, _method: &str, _args: Value) -> Result<Value, HostError> {
        Ok(json!({ "value": null }))
    }

    fn call_with_deadline(
        &self,
        _ctx: &CallContext,
        _method: &str,
        _args: Value,
        deadline: Instant,
    ) -> Result<Value, HostError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(remaining + Duration::from_millis(300));
        if Instant::now() < deadline {
            self.late_write.store(true, Ordering::SeqCst);
        }
        Ok(json!({ "value": null }))
    }
}

#[test]
fn blocked_host_call_times_out_and_its_late_write_is_not_observable() {
    let late_write = Arc::new(AtomicBool::new(false));
    let sandbox = PluginSandbox::start(SandboxSpec {
        plugin_id: "com.example.notes".to_owned(),
        instance: 1,
        dispatcher: Arc::new(LateWriter {
            late_write: Arc::clone(&late_write),
        }),
        call_budget: None,
    })
    .expect("sandbox starts");
    sandbox.init(1, &manifest(), PLUGIN_SOURCE).expect("init");
    assert_eq!(
        render_stop(sandbox.render(1, inbox("slow"))),
        StopReason::Timeout
    );
    std::thread::sleep(Duration::from_millis(600));
    assert!(!late_write.load(Ordering::SeqCst));
}

#[test]
fn a_call_before_init_is_not_enabled() {
    let sandbox = sandbox(Arc::new(FakeHost::default()));
    assert!(matches!(
        sandbox.render(1, inbox("en")),
        PluginRenderResult::Error {
            code: PluginErrorCode::NotEnabled,
            ..
        }
    ));
    assert!(matches!(
        sandbox.action(
            1,
            inbox("en"),
            UiEvent::Click {
                id: "refresh".to_owned(),
                item_id: None,
            }
        ),
        PluginActionResult::Error {
            code: PluginErrorCode::NotEnabled,
            ..
        }
    ));
}

#[test]
fn a_failed_init_fences_later_calls() {
    let sandbox = sandbox(Arc::new(FakeHost::default()));
    assert!(sandbox.init(1, &manifest(), "const x = 1;").is_err());
    assert!(matches!(
        sandbox.render(1, inbox("en")),
        PluginRenderResult::Error {
            code: PluginErrorCode::NotEnabled,
            ..
        }
    ));
}

#[test]
fn a_successful_init_after_a_failure_lifts_the_fence() {
    let sandbox = sandbox(Arc::new(FakeHost::default()));
    assert!(sandbox.init(1, &manifest(), "const x = 1;").is_err());
    sandbox.init(2, &manifest(), PLUGIN_SOURCE).expect("init");
    assert!(matches!(
        sandbox.render(2, inbox("en")),
        PluginRenderResult::Ok { .. }
    ));
}

#[test]
fn oversized_init_source_is_refused_before_the_guest_runs() {
    let sandbox = sandbox(Arc::new(FakeHost::default()));
    let source = "a".repeat(INIT_SOURCE_BYTES + 1);
    assert!(matches!(
        sandbox.init(1, &manifest(), &source),
        Err(RuntimeFailure::Error {
            code: PluginErrorCode::InvalidRequest,
            ..
        })
    ));
}

#[test]
fn oversized_call_input_is_refused() {
    let sandbox = started(Arc::new(FakeHost::default()));
    let mut context = inbox("en");
    context.locale = "a".repeat(CALL_INPUT_BYTES);
    assert!(matches!(
        sandbox.render(1, context),
        PluginRenderResult::Error {
            code: PluginErrorCode::InvalidRequest,
            ..
        }
    ));
}

#[test]
fn transport_caps_match_contracts_section_8() {
    assert_eq!(INIT_INPUT_BYTES, 1_310_720);
    assert_eq!(INIT_SOURCE_BYTES, 1_048_576);
    assert_eq!(CALL_INPUT_BYTES, 262_144);
    assert_eq!(RENDER_OUTPUT_BYTES, 327_680);
    assert_eq!(TREE_BYTES, 262_144);
    assert_eq!(ACTION_OUTPUT_BYTES, 1_572_864);
    assert_eq!(HOST_REQUEST_BYTES, 524_288);
    assert_eq!(HOST_RESPONSE_BYTES, 1_572_864);
}

#[test]
fn host_response_at_the_cap_is_kept_and_one_byte_more_is_limit_exceeded() {
    let base = encode_response(Ok(json!("")));
    let at_cap = json!("x".repeat(HOST_RESPONSE_BYTES - base.len()));
    assert_eq!(encode_response(Ok(at_cap)).len(), HOST_RESPONSE_BYTES);
    let over = json!("x".repeat(HOST_RESPONSE_BYTES - base.len() + 1));
    let text = String::from_utf8(encode_response(Ok(over))).expect("utf-8");
    assert!(text.contains("limit_exceeded"), "{text}");
}

#[test]
fn a_render_tree_over_the_serialized_cap_is_invalid_output() {
    let tree = json!({
        "version": 1,
        "root": { "type": "text", "text": "x".repeat(TREE_BYTES) }
    });
    assert_eq!(
        decode_tree(tree).err(),
        Some(Failure::Stopped(StopReason::InvalidOutput))
    );
}

#[test]
fn malformed_guest_output_is_invalid_output() {
    let invalid = Failure::Stopped(StopReason::InvalidOutput);
    assert_eq!(
        call_value(r#"{"ok":true,"value":{},"extra":1}"#).err(),
        Some(invalid.clone())
    );
    assert_eq!(call_value(r#"{"ok":true}"#).err(), Some(invalid.clone()));
    assert_eq!(
        call_value(r#"{"ok":true,"value":null}"#).err(),
        Some(invalid.clone())
    );
    assert_eq!(
        call_value(r#"{"ok":false,"value":{},"error":{"code":"handler_threw","message":"x"}}"#)
            .err(),
        Some(invalid.clone())
    );
    assert_eq!(
        decode_tree(json!({
            "version": 1,
            "root": { "type": "text", "text": "x" },
            "extra": true
        }))
        .err(),
        Some(invalid.clone())
    );
    assert_eq!(
        decode_action(json!({ "kind": "notice", "tone": "info", "text": "x", "extra": 1 })).err(),
        Some(invalid.clone())
    );
    let manifest = manifest();
    let init = r#"{"ok":true,"handlers":{"views":["inbox"],"conversationTabs":["notes"],"messageActions":["translate"],"composerActions":["templates"],"settings":true,"extra":1}}"#;
    assert_eq!(
        parse_init(init, &manifest),
        Err(RuntimeFailure::Stopped(StopReason::InvalidOutput))
    );
}

#[test]
fn the_fuel_rate_is_calibrated_above_its_floor() {
    assert!(fuel_per_second() >= 100_000_000);
    assert!(fuel_slice() >= 1);
}

#[test]
fn init_gets_five_seconds_and_calls_keep_two() {
    use crate::sandbox::{Export, wall_deadline};
    assert_eq!(wall_deadline(Export::Init), Duration::from_secs(5));
    assert_eq!(wall_deadline(Export::Call), Duration::from_secs(2));
}
