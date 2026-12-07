//! Single-threaded guest invocation for a browser worker. The worker owns the
//! instance and authorizes each suspended request against its current grant.

use std::time::{Duration, Instant};

use peppy_plugin_api::{HostError, PluginActionResult, UiEvent};
use wasmi::ResumableCallHostTrap;

use super::{
    ACTION_OUTPUT_BYTES, CALL_INPUT_BYTES, CallContext, CallInput, ExecError, Export,
    GuestHandlers, HostState, INIT_INPUT_BYTES, INIT_SOURCE_BYTES, InitInput, Live,
    PluginErrorCode, PluginManifest, PluginRenderResult, PreparedInvocation, RENDER_OUTPUT_BYTES,
    RenderContext, ResumableCall, RuntimeFailure, StopReason, Val, Value, action_failed,
    call_value, classify, compiled_guest, decode_action, decode_tree, failure_to_init,
    instantiate_live, int_result, overran, parse_init, refused, render_failed, wall_deadline,
};
use crate::host::{StorageGetTrap, complete_storage_get};

/// Unique within a worker, which must never reuse an instance identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StorageRequestId {
    pub instance: u64,
    pub generation: u64,
    pub nonce: u64,
}

#[derive(Clone, Debug)]
pub struct BrowserStorageGet {
    pub id: StorageRequestId,
    pub context: CallContext,
    pub key: String,
    deadline: Instant,
}

impl BrowserStorageGet {
    /// The worker must schedule `expire_storage_get` using this remaining time.
    /// Each new suspension uses the original invocation deadline.
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

#[derive(Debug)]
pub enum BrowserStep {
    Initialized(GuestHandlers),
    Rendered(PluginRenderResult),
    /// An immediate or resumed action result. Invalid output here does not retire the guest.
    ActionCompleted(PluginActionResult),
    StorageGet(BrowserStorageGet),
}

/// Which guest call a suspension belongs to. It decides how the final output is decoded and
/// which output cap applies. `action` and `run` share one kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Completion {
    Init,
    Render,
    Action,
}

impl Completion {
    fn export(self) -> Export {
        match self {
            Self::Init => Export::Init,
            Self::Render | Self::Action => Export::Call,
        }
    }

    fn max_output(self) -> usize {
        match self {
            Self::Init | Self::Render => RENDER_OUTPUT_BYTES,
            Self::Action => ACTION_OUTPUT_BYTES,
        }
    }
}

struct Suspension {
    id: StorageRequestId,
    call: ResumableCallHostTrap,
    invocation: PreparedInvocation,
    completion: Completion,
}

/// Owns a single grant-bound Boa instance. The worker retires it on lock or
/// revocation. A terminal invocation error drops its guest. A render result
/// can separately report an invalid tree without stopping later calls.
pub struct BrowserPlugin {
    context: CallContext,
    manifest: PluginManifest,
    live: Option<Live>,
    suspension: Option<Suspension>,
    nonce: u64,
    initialized: bool,
}

impl BrowserPlugin {
    pub fn new(
        instance: u64,
        generation: u64,
        manifest: PluginManifest,
    ) -> Result<Self, RuntimeFailure> {
        let context = CallContext {
            plugin_id: manifest.id.clone(),
            instance,
            generation,
            surface: None,
            conversation_id: None,
            message_id: None,
        };
        let guest = compiled_guest().map_err(|error| unavailable(&error.to_string()))?;
        let live = instantiate_live(guest, HostState::for_browser(context.clone()))
            .map_err(failure_to_init)?;
        Ok(Self {
            context,
            manifest,
            live: Some(live),
            suspension: None,
            nonce: 0,
            initialized: false,
        })
    }

    pub fn begin_init(&mut self, source: &str) -> Result<BrowserStep, RuntimeFailure> {
        if self.initialized {
            return Err(refused("plugin is already initialized"));
        }
        if source.len() > INIT_SOURCE_BYTES {
            return Err(refused("plugin source exceeds 1 MiB"));
        }
        let input = InitInput {
            api_version: 1,
            plugin_id: &self.manifest.id,
            manifest: &self.manifest,
            source,
        };
        let text = serde_json::to_string(&input).map_err(|_| refused("invalid plugin input"))?;
        if text.len() > INIT_INPUT_BYTES {
            return Err(refused("plugin input exceeds 1.25 MiB"));
        }
        self.begin(Completion::Init, &text, self.context.clone())
    }

    pub fn begin_render(&mut self, context: RenderContext) -> Result<BrowserStep, RuntimeFailure> {
        self.begin_call(Completion::Render, "render", context, None)
    }

    /// Starts a view, conversation tab, settings or composer `action`. The result is
    /// validated and returned for the caller to apply.
    pub fn begin_action(
        &mut self,
        context: RenderContext,
        event: UiEvent,
    ) -> Result<BrowserStep, RuntimeFailure> {
        self.begin_call(Completion::Action, "action", context, Some(&event))
    }

    /// Starts a message action's `run`. Its result is validated like `begin_action`.
    pub fn begin_run(&mut self, context: RenderContext) -> Result<BrowserStep, RuntimeFailure> {
        self.begin_call(Completion::Action, "run", context, None)
    }

    fn begin_call(
        &mut self,
        completion: Completion,
        op: &'static str,
        context: RenderContext,
        event: Option<&UiEvent>,
    ) -> Result<BrowserStep, RuntimeFailure> {
        if !self.initialized {
            return Err(refused("plugin is not initialized"));
        }
        let input = CallInput {
            op,
            surface: &context.surface,
            context: &context,
            event,
        };
        let text = serde_json::to_string(&input).map_err(|_| refused("invalid plugin input"))?;
        if text.len() > CALL_INPUT_BYTES {
            return Err(refused("call input exceeds 256 KiB"));
        }
        let mut host_context = self.context.clone();
        host_context.surface = Some(context.surface);
        host_context.conversation_id = context.conversation_id;
        host_context.message_id = context.message_id;
        self.begin(completion, &text, host_context)
    }

    /// The owner must recheck the grant before calling this. An unrelated or
    /// consumed reply cannot modify guest memory or advance the invocation.
    pub fn resume_storage_get(
        &mut self,
        id: StorageRequestId,
        result: Result<Option<Value>, HostError>,
    ) -> Result<BrowserStep, RuntimeFailure> {
        if !self
            .suspension
            .as_ref()
            .is_some_and(|pending| pending.id == id)
        {
            return Err(refused("storage reply is stale"));
        }
        let pending = self.suspension.take().expect("matching suspension");
        let mut live = self
            .live
            .take()
            .ok_or_else(|| unavailable("plugin is stopped"))?;
        if overran(&live.store) {
            return Err(RuntimeFailure::Stopped(StopReason::Timeout));
        }
        let request = pending
            .call
            .host_error()
            .downcast_ref::<StorageGetTrap>()
            .ok_or(RuntimeFailure::Stopped(StopReason::Trap))?;
        let reply = complete_storage_get(&mut live.store, request, result);
        let mut outputs = [Val::I32(0)];
        let step = pending
            .call
            .resume(&mut live.store, &[Val::I32(reply)], &mut outputs)
            .map_err(|error| stop(classify(&error, &live.store)))?;
        self.drive(live, pending.completion, pending.invocation, outputs, step)
    }

    /// Permanently invalidates this instance and all outstanding replies.
    pub fn retire(&mut self) {
        self.suspension = None;
        self.live = None;
    }

    /// Expires only the currently pending, overdue request. If a timer fires
    /// early, use `BrowserStorageGet::remaining` and schedule it again.
    pub fn expire_storage_get(&mut self, id: StorageRequestId) -> bool {
        if self.suspension.as_ref().is_some_and(|pending| {
            pending.id == id && Instant::now() >= pending.invocation.budget.deadline
        }) {
            self.retire();
            return true;
        }
        false
    }

    fn begin(
        &mut self,
        completion: Completion,
        input: &str,
        context: CallContext,
    ) -> Result<BrowserStep, RuntimeFailure> {
        if let Some(id) = self.suspension.as_ref().map(|pending| pending.id) {
            if self.expire_storage_get(id) {
                return Err(RuntimeFailure::Stopped(StopReason::Timeout));
            }
            return Err(refused("plugin has a pending host call"));
        }
        let mut live = self
            .live
            .take()
            .ok_or_else(|| unavailable("plugin is stopped"))?;
        let export = completion.export();
        let mut invocation = PreparedInvocation::begin(
            &mut live,
            input,
            context,
            completion.max_output(),
            wall_deadline(export),
        )
        .map_err(stop)?;
        let entry = match export {
            Export::Init => live.init,
            Export::Call => live.call,
        };
        let mut outputs = [Val::I32(0)];
        invocation.budget.grant(&mut live.store).map_err(stop)?;
        let step = entry
            .call_resumable(
                &mut live.store,
                &[
                    Val::I32(invocation.pointer as i32),
                    Val::I32(invocation.length as i32),
                ],
                &mut outputs,
            )
            .map_err(|error| stop(classify(&error, &live.store)))?;
        self.drive(live, completion, invocation, outputs, step)
    }

    fn drive(
        &mut self,
        mut live: Live,
        completion: Completion,
        mut invocation: PreparedInvocation,
        mut outputs: [Val; 1],
        mut step: ResumableCall,
    ) -> Result<BrowserStep, RuntimeFailure> {
        loop {
            if live.store.data().limits.memory_denied {
                return Err(RuntimeFailure::Stopped(StopReason::Memory));
            }
            if overran(&live.store) {
                return Err(RuntimeFailure::Stopped(StopReason::Timeout));
            }
            match step {
                ResumableCall::Finished => {
                    let status = int_result(&outputs).map_err(stop)?;
                    let output = invocation.finish(&mut live, status).map_err(stop)?;
                    let result = self.result(completion, &output)?;
                    if overran(&live.store) {
                        return Err(RuntimeFailure::Stopped(StopReason::Timeout));
                    }
                    self.live = Some(live);
                    return Ok(result);
                }
                ResumableCall::OutOfFuel(call) => {
                    invocation.budget.grant(&mut live.store).map_err(stop)?;
                    step = call
                        .resume(&mut live.store, &mut outputs)
                        .map_err(|error| stop(classify(&error, &live.store)))?;
                }
                ResumableCall::HostTrap(call) => {
                    let request = call
                        .host_error()
                        .downcast_ref::<StorageGetTrap>()
                        .ok_or(RuntimeFailure::Stopped(StopReason::Trap))?;
                    self.nonce = self
                        .nonce
                        .checked_add(1)
                        .ok_or_else(|| unavailable("host request identifiers exhausted"))?;
                    let context = live.store.data().ctx.clone();
                    let id = StorageRequestId {
                        instance: context.instance,
                        generation: context.generation,
                        nonce: self.nonce,
                    };
                    let request = BrowserStorageGet {
                        id,
                        context,
                        key: request.key.clone(),
                        deadline: invocation.budget.deadline,
                    };
                    self.suspension = Some(Suspension {
                        id,
                        call,
                        invocation,
                        completion,
                    });
                    self.live = Some(live);
                    return Ok(BrowserStep::StorageGet(request));
                }
            }
        }
    }

    fn result(
        &mut self,
        completion: Completion,
        output: &str,
    ) -> Result<BrowserStep, RuntimeFailure> {
        match completion {
            Completion::Init => {
                let handlers = parse_init(output, &self.manifest)?;
                self.initialized = true;
                Ok(BrowserStep::Initialized(handlers))
            }
            Completion::Render => {
                let rendered = match call_value(output).and_then(decode_tree) {
                    Ok(tree) => PluginRenderResult::Ok { tree },
                    Err(failure) => render_failed(failure),
                };
                Ok(BrowserStep::Rendered(rendered))
            }
            Completion::Action => {
                let completed = match call_value(output).and_then(decode_action) {
                    Ok(result) => PluginActionResult::Ok { result },
                    Err(failure) => action_failed(failure),
                };
                Ok(BrowserStep::ActionCompleted(completed))
            }
        }
    }
}

fn unavailable(message: &str) -> RuntimeFailure {
    RuntimeFailure::Error {
        code: PluginErrorCode::Unavailable,
        message: super::truncate(message),
    }
}

fn stop(error: ExecError) -> RuntimeFailure {
    RuntimeFailure::Stopped(match error {
        ExecError::Timeout => StopReason::Timeout,
        ExecError::Fatal(reason) => reason,
        ExecError::Protocol => StopReason::InvalidOutput,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_plugin_api::{SurfaceKind, SurfaceRef, Theme};

    const SOURCE: &str = include_str!("../../tests/fixtures/main.js");

    fn initialized(source: &str) -> BrowserPlugin {
        let manifest = serde_json::from_str(include_str!(
            "../../../../packages/contracts/fixtures/plugin-manifest-valid.json"
        ))
        .unwrap();
        let mut plugin = BrowserPlugin::new(42, 3, manifest).unwrap();
        assert!(matches!(
            plugin.begin_init(source).unwrap(),
            BrowserStep::Initialized(_)
        ));
        plugin
    }

    fn inbox(locale: &str) -> RenderContext {
        RenderContext {
            surface: SurfaceRef {
                kind: SurfaceKind::View,
                id: "inbox".into(),
            },
            conversation_id: None,
            message_id: None,
            message: None,
            locale: locale.into(),
            theme: Theme::Light,
        }
    }

    fn suspended(source: &str) -> (BrowserPlugin, BrowserStorageGet) {
        let mut plugin = initialized(source);
        let BrowserStep::StorageGet(request) = plugin.begin_render(inbox("slow")).unwrap() else {
            panic!("expected a suspended storage read");
        };
        (plugin, request)
    }

    #[test]
    fn expired_storage_reply_retires_the_invocation() {
        let (mut plugin, request) = suspended(SOURCE);
        let deadline = Instant::now() - Duration::from_millis(1);
        plugin.live.as_mut().unwrap().store.data_mut().deadline = Some(deadline);
        assert!(matches!(
            plugin.resume_storage_get(request.id, Ok(None)),
            Err(RuntimeFailure::Stopped(StopReason::Timeout)),
        ));
        assert!(plugin.live.is_none());
        assert!(plugin.resume_storage_get(request.id, Ok(None)).is_err());
    }

    #[test]
    fn retiring_an_instance_invalidates_its_outstanding_read() {
        let (mut plugin, request) = suspended(SOURCE);
        plugin.retire();
        assert!(plugin.resume_storage_get(request.id, Ok(None)).is_err());
        assert!(plugin.live.is_none());
    }

    #[test]
    fn timer_expires_only_the_pending_request_even_without_a_reply() {
        let (mut plugin, request) = suspended(SOURCE);
        assert!(!plugin.expire_storage_get(request.id));
        plugin
            .suspension
            .as_mut()
            .unwrap()
            .invocation
            .budget
            .deadline = Instant::now() - Duration::from_millis(1);
        let stale = StorageRequestId {
            nonce: 0,
            ..request.id
        };
        assert!(!plugin.expire_storage_get(stale));
        assert!(plugin.expire_storage_get(request.id));
        assert!(plugin.live.is_none());
        assert!(plugin.resume_storage_get(request.id, Ok(None)).is_err());
    }

    #[test]
    fn two_storage_reads_share_one_deadline_and_total_fuel_budget() {
        let source = SOURCE.replace(
            r#"String(peppy.storage.get("slow"))"#,
            r#"(peppy.storage.get("slow"), String(peppy.storage.get("second")))"#,
        );
        let (mut funded, first) = suspended(&source);
        let BrowserStep::StorageGet(second) =
            funded.resume_storage_get(first.id, Ok(None)).unwrap()
        else {
            panic!("the second read did not suspend");
        };
        assert_eq!(second.key, "second");
        assert_eq!(first.deadline, second.deadline);
        assert!(second.id.nonce > first.id.nonce);
        assert!(funded.resume_storage_get(first.id, Ok(None)).is_err());
        assert!(!funded.expire_storage_get(first.id));
        assert!(matches!(
            funded.resume_storage_get(second.id, Ok(None)).unwrap(),
            BrowserStep::Rendered(PluginRenderResult::Ok { .. }),
        ));

        let (mut exhausted, request) = suspended(&source);
        exhausted
            .suspension
            .as_mut()
            .unwrap()
            .invocation
            .budget
            .granted = super::super::FUEL_PER_CALL;
        exhausted.live.as_mut().unwrap().store.set_fuel(0).unwrap();
        assert!(matches!(
            exhausted.resume_storage_get(request.id, Ok(None)),
            Err(RuntimeFailure::Stopped(StopReason::Timeout)),
        ));
        assert!(exhausted.live.is_none());
    }

    #[test]
    fn larger_storage_reply_uses_guest_buffer_retry_without_dispatching_again() {
        let source = SOURCE.replace(
            r#"String(peppy.storage.get("slow"))"#,
            r#"String(peppy.storage.get("slow").length)"#,
        );
        let (mut plugin, request) = suspended(&source);
        // This exceeds Boa's 16 KiB initial host-call response buffer.
        let text = "x".repeat(32 * 1024);
        let BrowserStep::Rendered(PluginRenderResult::Ok { tree }) = plugin
            .resume_storage_get(request.id, Ok(Some(Value::String(text.clone()))))
            .unwrap()
        else {
            panic!("the guest did not finish after its buffer retry");
        };
        assert_eq!(
            serde_json::to_value(tree.root).unwrap()["text"],
            text.len().to_string()
        );
    }

    #[test]
    fn malformed_storage_arguments_fail_without_suspending() {
        let source = SOURCE.replace(
            r#"peppy.host.call("nope", {})"#,
            r#"peppy.host.call("storage.get", ["slow"])"#,
        );
        let mut plugin = initialized(&source);
        let BrowserStep::Rendered(PluginRenderResult::Ok { tree }) =
            plugin.begin_render(inbox("denied")).unwrap()
        else {
            panic!("malformed storage arguments reached the broker");
        };
        assert_eq!(
            serde_json::to_value(tree.root).unwrap()["text"],
            "PeppyHostError:invalid_args"
        );
    }
}
