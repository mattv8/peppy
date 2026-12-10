use std::io::{self, Write};

use peppy_plugin_api::{
    HostError, HostErrorCode, PluginActionResult, PluginRenderResult, RenderContext, UiEvent,
};
use peppy_plugin_runtime::{
    BrowserStep, BrowserStorageGet, HOST_RESPONSE_BYTES, RuntimeFailure, StorageRequestId,
};
use peppy_plugin_signature::PEPPY_PUBLISHER_KEY_PEM;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{BrowserEngine, EngineError, MAX_ARCHIVE_BYTES};

pub(crate) const MAX_CONTROL: usize = 2 * 1024 * 1024;
pub(crate) const MAX_STAGE_CONTROL: usize = 8 * 1024;
const MAX_RESPONSE: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Stage {
        signature: String,
        #[serde(default, deserialize_with = "optional_key")]
        key: Option<String>,
    },
    Activate {
        signer: String,
        digest: String,
        instance: String,
        generation: String,
    },
    Render {
        instance: String,
        generation: String,
        context: RenderContext,
    },
    Action {
        instance: String,
        generation: String,
        context: RenderContext,
        event: UiEvent,
    },
    Run {
        instance: String,
        generation: String,
        context: RenderContext,
    },
    ResumeStorageGet {
        instance: String,
        generation: String,
        nonce: String,
        reply: Reply,
    },
    ExpireStorageGet {
        instance: String,
        generation: String,
        nonce: String,
    },
    Retire {
        instance: String,
        generation: String,
    },
    DiscardStage {},
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_plugin_runtime::BrowserPlugin;
    use std::{thread, time::Duration};

    fn engine(source: &str) -> BrowserEngine {
        let manifest = serde_json::from_str(include_str!(
            "../../../packages/contracts/fixtures/plugin-manifest-valid.json"
        ))
        .unwrap();
        let mut plugin = BrowserPlugin::new(1, 2, manifest).unwrap();
        let step = plugin.begin_init(source).unwrap();
        let mut engine = BrowserEngine {
            active: Some((1, 2, plugin)),
            max_instance: 1,
            ..Default::default()
        };
        engine.step(step);
        engine
    }

    fn call(engine: &mut BrowserEngine, command: Value) -> Value {
        serde_json::from_slice(&engine.dispatch(&serde_json::to_vec(&command).unwrap(), &[]))
            .unwrap()
    }

    fn render(locale: &str) -> Value {
        json!({"op":"render","instance":"1","generation":"2","context":{"surface":{"kind":"view","id":"inbox"},"locale":locale,"theme":"light"}})
    }

    #[test]
    fn guest_error_text_is_not_exposed_and_invalid_output_is_nonterminal() {
        let source = r#"
            peppy.register({views:{inbox:{
                render(ctx) {
                    if (ctx.locale === "throw") throw new Error("boom");
                    if (ctx.locale === "huge") return peppy.ui.tree(peppy.ui.text("x".repeat(300 * 1024)));
                    return peppy.ui.tree(peppy.ui.text("ok"));
                },
                action() { throw new Error("secret-marker"); }
            }},
            conversationTabs:{notes:{render() {}, action() {}}},
            messageActions:{translate:{run() {}}},
            composerActions:{templates:{render() {}, action() {}}},
            settings:{render() {}}
            });
        "#;
        let mut engine = engine(source);
        let result = call(&mut engine, render("throw"));
        assert_eq!(result["value"]["result"]["code"], "handler_threw");
        assert!(!result.to_string().contains("boom"));
        assert_eq!(
            call(&mut engine, render("huge"))["value"]["result"]["reason"],
            "invalid_output"
        );
        assert_eq!(
            call(&mut engine, render("en"))["value"]["result"]["status"],
            "ok"
        );
        let mut action = render("en");
        action["op"] = json!("action");
        action["event"] = json!({"type":"click","id":"marker"});
        let result = call(&mut engine, action);
        assert_eq!(result["value"]["result"]["code"], "handler_threw");
        assert!(!result.to_string().contains("secret-marker"));
    }

    #[test]
    fn begin_timeout_retires_the_active_guest_and_pending_request() {
        for op in ["render", "action", "run"] {
            let mut engine = engine(include_str!("../../plugin-runtime/tests/fixtures/main.js"));
            let pending = call(&mut engine, render("slow"));
            assert_eq!(pending["value"]["kind"], "storage_get");
            thread::sleep(Duration::from_millis(2100));
            let mut command = render("en");
            command["op"] = json!(op);
            if op == "action" {
                command["event"] = json!({"type":"click","id":"x"});
            }
            assert_eq!(call(&mut engine, command)["error"]["code"], "stopped");
            assert_eq!(
                call(
                    &mut engine,
                    json!({"op":"expire_storage_get","instance":"1","generation":"2","nonce":pending["value"]["nonce"]})
                )["error"]["code"],
                "stale"
            );
            assert_eq!(
                call(
                    &mut engine,
                    json!({"op":"retire","instance":"1","generation":"2"})
                )["error"]["code"],
                "stale"
            );
        }
    }

    #[test]
    fn init_failure_after_storage_resume_retires_instance() {
        let mut engine = engine("peppy.storage.get('slow'); throw new Error('secret-marker');");
        let pending = engine.pending.as_ref().expect("init suspended").id;
        let result = call(
            &mut engine,
            json!({"op":"resume_storage_get","instance":"1","generation":"2","nonce":pending.nonce.to_string(),"reply":{"kind":"value","value":null}}),
        );
        assert_eq!(result["error"]["code"], "runtime_error");
        assert_eq!(
            call(
                &mut engine,
                json!({"op":"retire","instance":"1","generation":"2"})
            )["error"]["code"],
            "stale"
        );
    }

    #[test]
    fn large_archive_control_is_refused_before_decoding() {
        let mut engine = BrowserEngine::default();
        let control = vec![b' '; MAX_STAGE_CONTROL + 1];
        let result: Value = serde_json::from_slice(&engine.dispatch(&control, b"archive")).unwrap();
        assert_eq!(result["error"]["code"], "limit");
    }
}

fn optional_key<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Value { value: Value },
    Denied {},
}

fn id(text: &str) -> Result<u64, &'static str> {
    let value = text.parse::<u64>().map_err(|_| "invalid_request")?;
    if value == 0 || value.to_string() != text {
        return Err("invalid_request");
    }
    Ok(value)
}

fn request(
    instance: &str,
    generation: &str,
    nonce: &str,
) -> Result<StorageRequestId, &'static str> {
    Ok(StorageRequestId {
        instance: id(instance)?,
        generation: id(generation)?,
        nonce: id(nonce)?,
    })
}

fn suspension(pending: &BrowserStorageGet) -> Value {
    let nanos = pending.remaining().as_nanos();
    let remaining = nanos.div_ceil(1_000_000).min(5000) as u64;
    json!({"kind":"storage_get","instance":pending.id.instance.to_string(),
        "generation":pending.id.generation.to_string(),"nonce":pending.id.nonce.to_string(),
        "key":pending.key,"remainingMs":remaining})
}

struct LimitedWriter {
    bytes: Vec<u8>,
    limit: usize,
}
impl Write for LimitedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(io::Error::other("size limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn bounded<T: Serialize>(value: &T, limit: usize) -> Option<Vec<u8>> {
    let mut writer = LimitedWriter {
        bytes: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut writer, value).ok()?;
    Some(writer.bytes)
}

fn failure(code: &str) -> Value {
    json!({"ok":false,"error":{"code":code}})
}
fn runtime_failure(error: RuntimeFailure) -> Value {
    match error {
        RuntimeFailure::Stopped(reason) => {
            json!({"ok":false,"error":{"code":"stopped","reason":reason}})
        }
        RuntimeFailure::Error { .. } => failure("runtime_error"),
    }
}
fn engine_failure(error: EngineError) -> Value {
    match error {
        EngineError::ArchiveTooLarge => failure("limit"),
        EngineError::InvalidPackage | EngineError::InvalidSource => failure("invalid_package"),
        EngineError::ActiveInstance => failure("busy"),
        EngineError::CandidateMismatch => failure("candidate_mismatch"),
        EngineError::RetiredInstance => failure("stale"),
        EngineError::Runtime(error) => runtime_failure(error),
    }
}

impl BrowserEngine {
    /// Execute one strictly typed broker command. The archive is separate from JSON.
    pub(crate) fn dispatch(&mut self, control: &[u8], archive: &[u8]) -> Vec<u8> {
        let result = self.dispatch_inner(control, archive);
        bounded(&result, MAX_RESPONSE)
            .unwrap_or_else(|| br#"{"ok":false,"error":{"code":"limit"}}"#.to_vec())
    }

    fn dispatch_inner(&mut self, control: &[u8], archive: &[u8]) -> Value {
        if control.len() > MAX_CONTROL
            || archive.len() > MAX_ARCHIVE_BYTES
            || (!archive.is_empty() && control.len() > MAX_STAGE_CONTROL)
        {
            self.candidate = None;
            return failure("limit");
        }
        let command: Command = match serde_json::from_slice(control) {
            Ok(command) => command,
            Err(_) => {
                self.candidate = None;
                return failure("invalid_request");
            }
        };
        if !matches!(command, Command::Stage { .. }) && !archive.is_empty() {
            self.candidate = None;
            return failure("invalid_request");
        }
        let outcome = self.execute(command, control.len(), archive);
        match outcome {
            Ok(value) => json!({"ok":true,"value":value}),
            Err(error) => error,
        }
    }

    fn execute(
        &mut self,
        command: Command,
        control_len: usize,
        archive: &[u8],
    ) -> Result<Value, Value> {
        let invalid = |code| failure(code);
        match command {
            Command::Stage { signature, key } => {
                if control_len > MAX_STAGE_CONTROL || archive.is_empty() {
                    self.candidate = None;
                    return Err(failure(if control_len > MAX_STAGE_CONTROL {
                        "limit"
                    } else {
                        "invalid_request"
                    }));
                }
                let staged = self
                    .stage(
                        archive,
                        key.as_deref().unwrap_or(PEPPY_PUBLISHER_KEY_PEM),
                        &signature,
                    )
                    .map_err(engine_failure)?;
                Ok(
                    json!({"kind":"staged","manifest":staged.manifest,"signer":staged.signer,"digest":staged.digest}),
                )
            }
            Command::Activate {
                signer,
                digest,
                instance,
                generation,
            } => {
                let instance = id(&instance).map_err(invalid)?;
                let generation = id(&generation).map_err(invalid)?;
                let step = self
                    .activate(&signer, &digest, instance, generation)
                    .map_err(engine_failure)?;
                Ok(self.step(step))
            }
            Command::Render {
                instance,
                generation,
                context,
            } => {
                let plugin = self
                    .active_mut(
                        id(&instance).map_err(invalid)?,
                        id(&generation).map_err(invalid)?,
                    )
                    .ok_or_else(|| failure("stale"))?;
                let result = plugin.begin_render(context);
                self.begin_result(result)
            }
            Command::Action {
                instance,
                generation,
                context,
                event,
            } => {
                let plugin = self
                    .active_mut(
                        id(&instance).map_err(invalid)?,
                        id(&generation).map_err(invalid)?,
                    )
                    .ok_or_else(|| failure("stale"))?;
                let result = plugin.begin_action(context, event);
                self.begin_result(result)
            }
            Command::Run {
                instance,
                generation,
                context,
            } => {
                let plugin = self
                    .active_mut(
                        id(&instance).map_err(invalid)?,
                        id(&generation).map_err(invalid)?,
                    )
                    .ok_or_else(|| failure("stale"))?;
                let result = plugin.begin_run(context);
                self.begin_result(result)
            }
            Command::ResumeStorageGet {
                instance,
                generation,
                nonce,
                reply,
            } => {
                let id = request(&instance, &generation, &nonce).map_err(invalid)?;
                if !self
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.id == id)
                {
                    return Err(failure("stale"));
                }
                let result = match reply {
                    Reply::Value { value } => {
                        if bounded(
                            &json!({"ok":true,"value":{"value":value}}),
                            HOST_RESPONSE_BYTES,
                        )
                        .is_none()
                        {
                            return Err(failure("limit"));
                        }
                        Ok(if value.is_null() { None } else { Some(value) })
                    }
                    Reply::Denied {} => Err(HostError {
                        code: HostErrorCode::PermissionDenied,
                        message: "denied".to_owned(),
                    }),
                };
                let plugin = self
                    .active_mut(id.instance, id.generation)
                    .ok_or_else(|| failure("stale"))?;
                match plugin.resume_storage_get(id, result) {
                    Ok(step) => Ok(self.step(step)),
                    Err(error) => {
                        self.retire();
                        Err(runtime_failure(error))
                    }
                }
            }
            Command::ExpireStorageGet {
                instance,
                generation,
                nonce,
            } => {
                let id = request(&instance, &generation, &nonce).map_err(invalid)?;
                let pending = self
                    .pending
                    .as_ref()
                    .filter(|pending| pending.id == id)
                    .cloned()
                    .ok_or_else(|| failure("stale"))?;
                let plugin = self
                    .active_mut(id.instance, id.generation)
                    .ok_or_else(|| failure("stale"))?;
                if plugin.expire_storage_get(id) {
                    self.retire();
                    Ok(json!({"kind":"expired"}))
                } else {
                    Ok(suspension(&pending))
                }
            }
            Command::Retire {
                instance,
                generation,
            } => {
                if self
                    .active_mut(
                        id(&instance).map_err(invalid)?,
                        id(&generation).map_err(invalid)?,
                    )
                    .is_none()
                {
                    return Err(failure("stale"));
                }
                self.retire();
                Ok(json!({"kind":"retired"}))
            }
            Command::DiscardStage {} => {
                self.candidate = None;
                Ok(json!({"kind":"discarded"}))
            }
        }
    }

    fn begin_result(
        &mut self,
        result: Result<BrowserStep, RuntimeFailure>,
    ) -> Result<Value, Value> {
        match result {
            Ok(step) => Ok(self.step(step)),
            Err(error) => {
                if matches!(error, RuntimeFailure::Stopped(_)) {
                    self.retire();
                }
                Err(runtime_failure(error))
            }
        }
    }

    fn step(&mut self, step: BrowserStep) -> Value {
        self.pending = None;
        match step {
            BrowserStep::Initialized(_) => json!({"kind":"initialized"}),
            BrowserStep::Rendered(mut result) => {
                if let PluginRenderResult::Error { message, .. } = &mut result {
                    *message = "Plugin execution failed".to_owned();
                }
                json!({"kind":"rendered","result":result})
            }
            BrowserStep::ActionCompleted(mut result) => {
                if let PluginActionResult::Error { message, .. } = &mut result {
                    *message = "Plugin execution failed".to_owned();
                }
                json!({"kind":"action_completed","result":result})
            }
            BrowserStep::StorageGet(pending) => {
                let value = suspension(&pending);
                self.pending = Some(pending);
                value
            }
        }
    }
}
