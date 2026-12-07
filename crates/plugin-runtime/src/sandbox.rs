//! One sandbox per plugin: a dedicated thread owns the wasmi store and instance, and serves a
//! bounded queue of calls. Traps and memory exhaustion stop the sandbox for good; a timeout
//! discards the instance (its JavaScript state may be half-run) and re-creates it on the next
//! call; a third timeout within 60 s stops the sandbox. A call before a successful `init` is
//! refused, and a failed `init` fences every later call.

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use peppy_plugin_api::{
    ActionResult, CallContext, HostDispatcher, PluginActionResult, PluginErrorCode, PluginManifest,
    PluginRenderResult, RenderContext, StopReason, SurfaceRef, UiEvent, UiTree, validate_tree,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wasmi::{Func, Instance, Memory, ResumableCall, Store, TrapCode, Val};

use crate::{
    error::RuntimeError,
    guest::{
        ACTION_OUTPUT_BYTES, CALL_DEADLINE, CALL_INPUT_BYTES, CompiledGuest, FUEL_PER_CALL,
        INIT_DEADLINE, INIT_INPUT_BYTES, INIT_SOURCE_BYTES, RENDER_OUTPUT_BYTES, TREE_BYTES,
        compiled_guest, fuel_slice,
    },
    host::{HostState, linker},
    validate::validate_action_result,
};

#[cfg(any(test, feature = "browser-engine", target_os = "emscripten"))]
mod browser;
#[cfg(any(test, feature = "browser-engine", target_os = "emscripten"))]
pub use browser::{BrowserPlugin, BrowserStep, BrowserStorageGet, StorageRequestId};

/// Fuel the last guest call used, read by the measurement test.
#[cfg(test)]
pub(crate) static LAST_FUEL_USED: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Calls waiting per sandbox. A full queue answers `unavailable` instead of blocking the caller.
pub const QUEUE_CAPACITY: usize = 32;
/// Three timeouts inside this window stop the sandbox.
const TIMEOUT_WINDOW: Duration = Duration::from_secs(60);
const TIMEOUTS_TO_STOP: usize = 3;
/// How long a caller waits for its reply before reporting the sandbox unavailable.
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_MESSAGE_CHARS: usize = 500;

/// Identity the host gives a sandbox; host calls carry it.
#[derive(Clone)]
pub struct SandboxSpec {
    pub plugin_id: String,
    pub instance: u64,
    pub dispatcher: Arc<dyn HostDispatcher>,
    /// Test-only: replaces the wall budget of render and action calls, so a test can reach the
    /// memory cap without racing the deadline on a loaded machine.
    #[cfg(test)]
    pub call_budget: Option<Duration>,
}

/// Handler ids the guest registered, which must equal the manifest's contributions.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GuestHandlers {
    pub views: Vec<String>,
    pub conversation_tabs: Vec<String>,
    pub message_actions: Vec<String>,
    pub composer_actions: Vec<String>,
    pub settings: bool,
}

/// A failed `init`, either a stop or a guest or host error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeFailure {
    Stopped(StopReason),
    Error {
        code: PluginErrorCode,
        message: String,
    },
}

/// Handle to one plugin's sandbox thread. Dropping it tears the sandbox down: its queued host
/// calls are skipped and the thread ends once its queue drains.
pub struct PluginSandbox {
    jobs: SyncSender<Job>,
    alive: Arc<AtomicBool>,
}

impl Drop for PluginSandbox {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
    }
}

enum Job {
    Init {
        generation: u64,
        manifest: Box<PluginManifest>,
        source: String,
        reply: SyncSender<Result<GuestHandlers, RuntimeFailure>>,
    },
    Render {
        generation: u64,
        context: Box<RenderContext>,
        reply: SyncSender<PluginRenderResult>,
    },
    Action {
        generation: u64,
        context: Box<RenderContext>,
        event: Box<UiEvent>,
        reply: SyncSender<PluginActionResult>,
    },
    Run {
        generation: u64,
        context: Box<RenderContext>,
        reply: SyncSender<PluginActionResult>,
    },
}

impl PluginSandbox {
    /// Starts the sandbox thread. The guest is compiled once per process on first use.
    pub fn start(spec: SandboxSpec) -> Result<Self, RuntimeError> {
        Self::spawn(spec, compiled_guest())
    }

    #[cfg(test)]
    pub(crate) fn start_with_module(spec: SandboxSpec, bytes: &[u8]) -> Result<Self, RuntimeError> {
        let guest = crate::guest::compile(bytes)?;
        Self::spawn(spec, Ok(Box::leak(Box::new(guest))))
    }

    fn spawn(
        spec: SandboxSpec,
        guest: Result<&'static CompiledGuest, RuntimeError>,
    ) -> Result<Self, RuntimeError> {
        let (jobs, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
        let alive = Arc::new(AtomicBool::new(true));
        let worker = Worker::new(spec, guest, Arc::clone(&alive));
        thread::Builder::new()
            .name(format!("peppy-plugin-{}", worker.spec.plugin_id))
            .spawn(move || worker.serve(&receiver))
            .map_err(|error| RuntimeError::Spawn(error.to_string()))?;
        Ok(Self { jobs, alive })
    }

    /// Evaluates `main.js` and checks the registered handler ids against the manifest. A failure
    /// fences every later call until a successful `init`.
    pub fn init(
        &self,
        generation: u64,
        manifest: &PluginManifest,
        source: &str,
    ) -> Result<GuestHandlers, RuntimeFailure> {
        self.request(
            |reply| Job::Init {
                generation,
                manifest: Box::new(manifest.clone()),
                source: source.to_owned(),
                reply,
            },
            |message| {
                Err(RuntimeFailure::Error {
                    code: PluginErrorCode::Unavailable,
                    message,
                })
            },
        )
    }

    /// Runs a view's or settings' or composer action's `render`, or a tab's `render`.
    pub fn render(&self, generation: u64, context: RenderContext) -> PluginRenderResult {
        self.request(
            |reply| Job::Render {
                generation,
                context: Box::new(context),
                reply,
            },
            unavailable_render,
        )
    }

    /// Runs `action(ctx, event)` for a view, conversation tab, settings or composer action.
    pub fn action(
        &self,
        generation: u64,
        context: RenderContext,
        event: UiEvent,
    ) -> PluginActionResult {
        self.request(
            |reply| Job::Action {
                generation,
                context: Box::new(context),
                event: Box::new(event),
                reply,
            },
            unavailable_action,
        )
    }

    /// Runs a message action's `run(ctx)`.
    pub fn run(&self, generation: u64, context: RenderContext) -> PluginActionResult {
        self.request(
            |reply| Job::Run {
                generation,
                context: Box::new(context),
                reply,
            },
            unavailable_action,
        )
    }

    fn request<R>(
        &self,
        build: impl FnOnce(SyncSender<R>) -> Job,
        unavailable: impl FnOnce(String) -> R,
    ) -> R
    where
        R: Send + 'static,
    {
        let (reply, answer) = mpsc::sync_channel(1);
        match self.jobs.try_send(build(reply)) {
            Ok(()) => answer
                .recv_timeout(REPLY_TIMEOUT)
                .unwrap_or_else(|_| unavailable("plugin sandbox did not answer".to_owned())),
            Err(TrySendError::Full(_)) => unavailable("plugin sandbox is busy".to_owned()),
            Err(TrySendError::Disconnected(_)) => {
                unavailable("plugin sandbox is not running".to_owned())
            }
        }
    }
}

fn unavailable_render(message: String) -> PluginRenderResult {
    PluginRenderResult::Error {
        code: PluginErrorCode::Unavailable,
        message,
    }
}

fn unavailable_action(message: String) -> PluginActionResult {
    PluginActionResult::Error {
        code: PluginErrorCode::Unavailable,
        message,
    }
}

/// Why one guest call did not produce a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    Stopped(StopReason),
    Error {
        code: PluginErrorCode,
        message: String,
    },
}

/// How a wasm call ended without a result.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExecError {
    Timeout,
    Fatal(StopReason),
    Protocol,
}

/// The live wasm instance and its exports. Calls go through `guarded`, which slices fuel so the
/// wall deadline is checked while the guest runs.
struct Live {
    store: Store<HostState>,
    memory: Memory,
    alloc: Func,
    reset: Func,
    init: Func,
    call: Func,
    result_ptr: Func,
    result_len: Func,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Export {
    Init,
    Call,
}

/// What `init` established; replayed when the instance is re-created after a timeout.
struct Initialized {
    generation: u64,
    manifest: Box<PluginManifest>,
    input: String,
    handlers: GuestHandlers,
}

enum SandboxState {
    Uninitialized,
    Ready(Initialized),
    Failed,
}

struct Worker {
    spec: SandboxSpec,
    guest: Result<&'static CompiledGuest, RuntimeError>,
    /// Cleared by `PluginSandbox::drop`; queued jobs of a torn-down sandbox are skipped.
    alive: Arc<AtomicBool>,
    state: SandboxState,
    live: Option<Live>,
    /// A permanent stop: trap, memory exhaustion or too many timeouts.
    stopped: Option<StopReason>,
    timeouts: VecDeque<Instant>,
}

impl Worker {
    fn new(
        spec: SandboxSpec,
        guest: Result<&'static CompiledGuest, RuntimeError>,
        alive: Arc<AtomicBool>,
    ) -> Self {
        Self {
            spec,
            guest,
            alive,
            state: SandboxState::Uninitialized,
            live: None,
            stopped: None,
            timeouts: VecDeque::new(),
        }
    }

    fn serve(mut self, receiver: &Receiver<Job>) {
        while let Ok(job) = receiver.recv() {
            if self.alive.load(Ordering::SeqCst) {
                self.handle(job);
            }
        }
    }

    fn handle(&mut self, job: Job) {
        match job {
            Job::Init {
                generation,
                manifest,
                source,
                reply,
            } => {
                let _ = reply.send(self.init(generation, &manifest, &source));
            }
            Job::Render {
                generation,
                context,
                reply,
            } => {
                let _ = reply.send(self.render(generation, &context));
            }
            Job::Action {
                generation,
                context,
                event,
                reply,
            } => {
                let _ = reply.send(self.action(generation, &context, &event));
            }
            Job::Run {
                generation,
                context,
                reply,
            } => {
                let _ = reply.send(self.run(generation, &context));
            }
        }
    }

    /// Runs `init` on a fresh instance. Any failure leaves the sandbox fenced.
    fn init(
        &mut self,
        generation: u64,
        manifest: &PluginManifest,
        source: &str,
    ) -> Result<GuestHandlers, RuntimeFailure> {
        match self.start_plugin(generation, manifest, source) {
            Ok(initialized) => {
                let handlers = initialized.handlers.clone();
                self.state = SandboxState::Ready(initialized);
                Ok(handlers)
            }
            Err(failure) => {
                self.state = SandboxState::Failed;
                Err(failure)
            }
        }
    }

    fn start_plugin(
        &mut self,
        generation: u64,
        manifest: &PluginManifest,
        source: &str,
    ) -> Result<Initialized, RuntimeFailure> {
        if let Some(reason) = self.stopped {
            return Err(RuntimeFailure::Stopped(reason));
        }
        let input = InitInput {
            api_version: 1,
            plugin_id: &self.spec.plugin_id,
            manifest,
            source,
        };
        let text = serde_json::to_string(&input).map_err(|_| RuntimeFailure::Error {
            code: PluginErrorCode::InvalidRequest,
            message: "plugin input cannot be serialized".to_owned(),
        })?;
        if source.len() > INIT_SOURCE_BYTES {
            return Err(refused("plugin source exceeds 1 MiB"));
        }
        if text.len() > INIT_INPUT_BYTES {
            return Err(refused("plugin input exceeds 1.25 MiB"));
        }
        self.live = None;
        let context = self.host_context(generation, None);
        let output = self
            .invoke(Export::Init, &text, context, RENDER_OUTPUT_BYTES)
            .map_err(failure_to_init)?;
        let handlers = parse_init(&output, manifest)?;
        Ok(Initialized {
            generation,
            manifest: Box::new(manifest.clone()),
            input: text,
            handlers,
        })
    }

    fn render(&mut self, generation: u64, context: &RenderContext) -> PluginRenderResult {
        let input = CallInput {
            op: "render",
            surface: &context.surface,
            context,
            event: None,
        };
        match self
            .call_guest(generation, &input, context, RENDER_OUTPUT_BYTES)
            .and_then(decode_tree)
        {
            Ok(tree) => PluginRenderResult::Ok { tree },
            Err(failure) => render_failed(failure),
        }
    }

    fn action(
        &mut self,
        generation: u64,
        context: &RenderContext,
        event: &UiEvent,
    ) -> PluginActionResult {
        let input = CallInput {
            op: "action",
            surface: &context.surface,
            context,
            event: Some(event),
        };
        self.action_result(generation, &input, context)
    }

    fn run(&mut self, generation: u64, context: &RenderContext) -> PluginActionResult {
        let input = CallInput {
            op: "run",
            surface: &context.surface,
            context,
            event: None,
        };
        self.action_result(generation, &input, context)
    }

    fn action_result(
        &mut self,
        generation: u64,
        input: &CallInput<'_>,
        context: &RenderContext,
    ) -> PluginActionResult {
        match self
            .call_guest(generation, input, context, ACTION_OUTPUT_BYTES)
            .and_then(decode_action)
        {
            Ok(result) => PluginActionResult::Ok { result },
            Err(failure) => action_failed(failure),
        }
    }

    /// Serializes one call, runs it, and returns the guest's `value` (or its error).
    fn call_guest(
        &mut self,
        generation: u64,
        input: &CallInput<'_>,
        context: &RenderContext,
        max_output: usize,
    ) -> Result<Value, Failure> {
        if !matches!(self.state, SandboxState::Ready(_)) {
            return Err(Failure::Error {
                code: PluginErrorCode::NotEnabled,
                message: "plugin is not initialised".to_owned(),
            });
        }
        let text = serde_json::to_string(input).map_err(|_| Failure::Error {
            code: PluginErrorCode::InvalidRequest,
            message: "render context cannot be serialized".to_owned(),
        })?;
        if text.len() > CALL_INPUT_BYTES {
            return Err(Failure::Error {
                code: PluginErrorCode::InvalidRequest,
                message: "call input exceeds 256 KiB".to_owned(),
            });
        }
        let host_context = self.host_context(generation, Some(context));
        let output = self.invoke(Export::Call, &text, host_context, max_output)?;
        call_value(&output)
    }

    fn host_context(&self, generation: u64, context: Option<&RenderContext>) -> CallContext {
        CallContext {
            plugin_id: self.spec.plugin_id.clone(),
            instance: self.spec.instance,
            generation,
            surface: context.map(|context| context.surface.clone()),
            conversation_id: context.and_then(|context| context.conversation_id.clone()),
            message_id: context.and_then(|context| context.message_id.clone()),
        }
    }

    /// Runs one guest export with the stop, timeout and replay policy applied.
    fn invoke(
        &mut self,
        export: Export,
        input: &str,
        context: CallContext,
        max_output: usize,
    ) -> Result<String, Failure> {
        if let Some(reason) = self.stopped {
            return Err(Failure::Stopped(reason));
        }
        if self.live.is_none() {
            self.instantiate()?;
            if export == Export::Call {
                self.replay_init()?;
            }
        }
        let budget = self.call_budget(export);
        let result = match self.live.as_mut() {
            Some(live) => execute(live, export, input, context, max_output, budget),
            None => {
                return Err(Failure::Error {
                    code: PluginErrorCode::Unavailable,
                    message: "plugin sandbox has no instance".to_owned(),
                });
            }
        };
        match result {
            Ok(text) => Ok(text),
            Err(error) => Err(self.stop_after(error)),
        }
    }

    /// Applies the stop policy to a failed execution and returns the failure for the caller.
    fn stop_after(&mut self, error: ExecError) -> Failure {
        match error {
            ExecError::Protocol => Failure::Stopped(StopReason::InvalidOutput),
            ExecError::Fatal(reason) => {
                self.live = None;
                self.stopped = Some(reason);
                Failure::Stopped(reason)
            }
            ExecError::Timeout => {
                self.live = None;
                Failure::Stopped(self.record_timeout())
            }
        }
    }

    /// Records a timeout and stops the sandbox after three within the window.
    fn record_timeout(&mut self) -> StopReason {
        let now = Instant::now();
        self.timeouts.push_back(now);
        while self
            .timeouts
            .front()
            .is_some_and(|first| now.duration_since(*first) > TIMEOUT_WINDOW)
        {
            self.timeouts.pop_front();
        }
        if self.timeouts.len() >= TIMEOUTS_TO_STOP {
            self.stopped = Some(StopReason::TooManyTimeouts);
            return StopReason::TooManyTimeouts;
        }
        StopReason::Timeout
    }

    /// Re-evaluates the stored `main.js` in a fresh instance after a timeout discarded the last.
    /// The replayed handlers must match the first `init`; otherwise the sandbox is fenced.
    fn replay_init(&mut self) -> Result<(), Failure> {
        let (generation, input, manifest, expected) = match &self.state {
            SandboxState::Ready(initialized) => (
                initialized.generation,
                initialized.input.clone(),
                initialized.manifest.clone(),
                initialized.handlers.clone(),
            ),
            _ => {
                return Err(Failure::Error {
                    code: PluginErrorCode::NotEnabled,
                    message: "plugin is not initialised".to_owned(),
                });
            }
        };
        let context = self.host_context(generation, None);
        let outcome = match self.live.as_mut() {
            Some(live) => execute(
                live,
                Export::Init,
                &input,
                context,
                RENDER_OUTPUT_BYTES,
                wall_deadline(Export::Init),
            ),
            None => Err(ExecError::Protocol),
        };
        let output = match outcome {
            Ok(output) => output,
            Err(error) => {
                let failure = self.stop_after(error);
                self.state = SandboxState::Failed;
                return Err(failure);
            }
        };
        match parse_init(&output, &manifest) {
            Ok(handlers) if handlers == expected => Ok(()),
            _ => {
                self.live = None;
                self.state = SandboxState::Failed;
                Err(Failure::Stopped(StopReason::InvalidOutput))
            }
        }
    }

    fn instantiate(&mut self) -> Result<(), Failure> {
        let guest = self.guest.clone().map_err(|error| Failure::Error {
            code: PluginErrorCode::Unavailable,
            message: truncate(&error.to_string()),
        })?;
        let context = self.host_context(0, None);
        let state = HostState::new(
            Arc::clone(&self.spec.dispatcher),
            context,
            Arc::clone(&self.alive),
        );
        self.live = Some(instantiate_live(guest, state)?);
        Ok(())
    }
}

fn instantiate_live(guest: &CompiledGuest, state: HostState) -> Result<Live, Failure> {
    let mut store = Store::new(&guest.engine, state);
    store.limiter(|state: &mut HostState| &mut state.limits);
    store.set_fuel(fuel_slice()).map_err(instantiate_error)?;
    let linker = linker(&guest.engine).map_err(instantiate_error)?;
    let instance = linker
        .instantiate_and_start(&mut store, &guest.module)
        .map_err(instantiate_error)?;
    bind_exports(store, instance).map_err(instantiate_error)
}

fn instantiate_error(error: impl std::fmt::Display) -> Failure {
    Failure::Error {
        code: PluginErrorCode::Unavailable,
        message: truncate(&error.to_string()),
    }
}

fn refused(message: &str) -> RuntimeFailure {
    RuntimeFailure::Error {
        code: PluginErrorCode::InvalidRequest,
        message: message.to_owned(),
    }
}

fn bind_exports(mut store: Store<HostState>, instance: Instance) -> Result<Live, String> {
    let memory = instance
        .get_memory(&store, "memory")
        .ok_or_else(|| "guest exports no memory".to_owned())?;
    store.data_mut().memory = Some(memory);
    let signature = |name: &str| format!("guest export {name} has the wrong signature");
    let alloc = instance
        .get_typed_func::<u32, u32>(&store, "peppy_alloc")
        .map_err(|_| signature("peppy_alloc"))?;
    let reset = instance
        .get_typed_func::<(), ()>(&store, "peppy_reset")
        .map_err(|_| signature("peppy_reset"))?;
    let init = instance
        .get_typed_func::<(u32, u32), i32>(&store, "peppy_init")
        .map_err(|_| signature("peppy_init"))?;
    let call = instance
        .get_typed_func::<(u32, u32), i32>(&store, "peppy_call")
        .map_err(|_| signature("peppy_call"))?;
    let result_ptr = instance
        .get_typed_func::<(), u32>(&store, "peppy_result_ptr")
        .map_err(|_| signature("peppy_result_ptr"))?;
    let result_len = instance
        .get_typed_func::<(), u32>(&store, "peppy_result_len")
        .map_err(|_| signature("peppy_result_len"))?;
    Ok(Live {
        store,
        memory,
        alloc: *alloc.func(),
        reset: *reset.func(),
        init: *init.func(),
        call: *call.func(),
        result_ptr: *result_ptr.func(),
        result_len: *result_len.func(),
    })
}

/// Fuel and deadline for one guest call. Fuel is granted in slices; the wall deadline is checked
/// each time a slice runs out.
struct FuelBudget {
    deadline: Instant,
    slice: u64,
    granted: u64,
}

impl FuelBudget {
    fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            slice: fuel_slice(),
            granted: 0,
        }
    }

    /// Grants the next slice, never more than the call's total fuel.
    fn grant(&mut self, store: &mut Store<HostState>) -> Result<(), ExecError> {
        let remaining = FUEL_PER_CALL.saturating_sub(self.granted);
        if remaining == 0 {
            return Err(ExecError::Timeout);
        }
        let amount = self.slice.min(remaining);
        store
            .set_fuel(amount)
            .map_err(|_| ExecError::Fatal(StopReason::Trap))?;
        self.granted += amount;
        Ok(())
    }
}

/// Runs one export to its result, resuming after each exhausted fuel slice until the wall
/// deadline or the total fuel budget ends the call.
fn guarded(
    store: &mut Store<HostState>,
    budget: &mut FuelBudget,
    func: &Func,
    params: &[Val],
    results: usize,
) -> Result<Vec<Val>, ExecError> {
    budget.grant(store)?;
    let mut outputs = vec![Val::I32(0); results];
    let mut step = func
        .call_resumable(&mut *store, params, &mut outputs)
        .map_err(|error| classify(&error, &*store))?;
    loop {
        match step {
            ResumableCall::Finished => return Ok(outputs),
            // A host call that trapped (the deadline wait) is a timeout, anything else a trap.
            ResumableCall::HostTrap(_) => {
                return Err(if overran(store) {
                    ExecError::Timeout
                } else {
                    ExecError::Fatal(StopReason::Trap)
                });
            }
            ResumableCall::OutOfFuel(call) => {
                if Instant::now() >= budget.deadline {
                    return Err(ExecError::Timeout);
                }
                budget.grant(store)?;
                step = call
                    .resume(&mut *store, &mut outputs)
                    .map_err(|error| classify(&error, &*store))?;
            }
        }
    }
}

/// The single `i32` result of a guest export.
fn int_result(values: &[Val]) -> Result<i32, ExecError> {
    match values {
        [Val::I32(value)] => Ok(*value),
        _ => Err(ExecError::Protocol),
    }
}

/// State shared across the preparation, entry and result phases of one invocation.
struct PreparedInvocation {
    budget: FuelBudget,
    pointer: u32,
    length: u32,
    max_output: usize,
}

impl PreparedInvocation {
    fn begin(
        live: &mut Live,
        input: &str,
        context: CallContext,
        max_output: usize,
        duration: Duration,
    ) -> Result<Self, ExecError> {
        let deadline = Instant::now() + duration;
        let state = live.store.data_mut();
        state.ctx = context;
        state.deadline = Some(deadline);
        state.timed_out = false;
        state.pending = None;
        let mut budget = FuelBudget::new(deadline);
        guarded(&mut live.store, &mut budget, &live.reset, &[], 0)?;
        let length = u32::try_from(input.len()).map_err(|_| ExecError::Protocol)?;
        // Lengths and pointers cross the ABI as bit-identical `i32` values.
        let pointer = int_result(&guarded(
            &mut live.store,
            &mut budget,
            &live.alloc,
            &[Val::I32(length as i32)],
            1,
        )?)? as u32;
        if length > 0 && pointer == 0 {
            return Err(ExecError::Protocol);
        }
        live.memory
            .write(&mut live.store, pointer as usize, input.as_bytes())
            .map_err(|_| ExecError::Protocol)?;
        Ok(Self {
            budget,
            pointer,
            length,
            max_output,
        })
    }

    fn finish(mut self, live: &mut Live, status: i32) -> Result<String, ExecError> {
        #[cfg(test)]
        LAST_FUEL_USED.store(
            self.budget
                .granted
                .saturating_sub(live.store.get_fuel().unwrap_or(0)),
            std::sync::atomic::Ordering::SeqCst,
        );
        if live.store.data().limits.memory_denied {
            return Err(ExecError::Fatal(StopReason::Memory));
        }
        if overran(&live.store) {
            return Err(ExecError::Timeout);
        }
        if status != 0 {
            return Err(ExecError::Protocol);
        }
        let result_pointer = int_result(&guarded(
            &mut live.store,
            &mut self.budget,
            &live.result_ptr,
            &[],
            1,
        )?)? as u32;
        let result_length = int_result(&guarded(
            &mut live.store,
            &mut self.budget,
            &live.result_len,
            &[],
            1,
        )?)? as u32 as usize;
        if result_length > self.max_output {
            return Err(ExecError::Protocol);
        }
        let mut buffer = vec![0u8; result_length];
        live.memory
            .read(&live.store, result_pointer as usize, &mut buffer)
            .map_err(|_| ExecError::Protocol)?;
        String::from_utf8(buffer).map_err(|_| ExecError::Protocol)
    }
}

/// One guest export call with the wall deadline, fuel slices and output cap applied.
fn execute(
    live: &mut Live,
    export: Export,
    input: &str,
    context: CallContext,
    max_output: usize,
    budget: Duration,
) -> Result<String, ExecError> {
    let mut invocation = PreparedInvocation::begin(live, input, context, max_output, budget)?;
    let entry = match export {
        Export::Init => &live.init,
        Export::Call => &live.call,
    };
    let status = int_result(&guarded(
        &mut live.store,
        &mut invocation.budget,
        entry,
        &[
            Val::I32(invocation.pointer as i32),
            Val::I32(invocation.length as i32),
        ],
        1,
    )?)?;
    invocation.finish(live, status)
}

impl Worker {
    /// The wall budget for this call: the spec's test override for render and action, else the
    /// production budget for the export.
    fn call_budget(&self, export: Export) -> Duration {
        #[cfg(test)]
        {
            if let (Export::Call, Some(budget)) = (export, self.spec.call_budget) {
                return budget;
            }
        }
        wall_deadline(export)
    }
}

/// Wall budget for one guest export: `init` gets [`INIT_DEADLINE`], render and action keep
/// [`CALL_DEADLINE`].
pub(crate) fn wall_deadline(export: Export) -> Duration {
    match export {
        Export::Init => INIT_DEADLINE,
        Export::Call => CALL_DEADLINE,
    }
}

/// True when the host call deadline has passed, whether or not a host call reported it.
fn overran(store: &Store<HostState>) -> bool {
    store.data().timed_out
        || store
            .data()
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
}

/// Maps a wasm trap to the stop reason. A refused memory growth is out of memory; fuel exhaustion
/// and a passed deadline are timeouts; anything else is a trap.
fn classify(error: &wasmi::Error, store: &Store<HostState>) -> ExecError {
    if store.data().limits.memory_denied {
        return ExecError::Fatal(StopReason::Memory);
    }
    if overran(store) {
        return ExecError::Timeout;
    }
    match error.as_trap_code() {
        Some(TrapCode::OutOfFuel) => ExecError::Timeout,
        _ => ExecError::Fatal(StopReason::Trap),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitInput<'a> {
    api_version: u8,
    plugin_id: &'a str,
    manifest: &'a PluginManifest,
    source: &'a str,
}

#[derive(Serialize)]
struct CallInput<'a> {
    op: &'static str,
    surface: &'a SurfaceRef,
    #[serde(rename = "ctx")]
    context: &'a RenderContext,
    #[serde(skip_serializing_if = "Option::is_none")]
    event: Option<&'a UiEvent>,
}

/// The guest's `init` envelope (contracts-plugins.md §5). Strict: unknown fields are invalid.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InitEnvelope {
    ok: bool,
    #[serde(default)]
    handlers: Option<HandlersWire>,
    #[serde(default)]
    error: Option<GuestErrorWire>,
}

/// The guest's `render`, `action` and `run` envelope. Strict: unknown fields are invalid.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallEnvelope {
    ok: bool,
    #[serde(default)]
    value: Option<Value>,
    #[serde(default)]
    error: Option<GuestErrorWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct HandlersWire {
    views: Vec<String>,
    conversation_tabs: Vec<String>,
    message_actions: Vec<String>,
    composer_actions: Vec<String>,
    settings: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestErrorWire {
    code: String,
    message: String,
}

impl HandlersWire {
    fn into_handlers(self) -> GuestHandlers {
        GuestHandlers {
            views: self.views,
            conversation_tabs: self.conversation_tabs,
            message_actions: self.message_actions,
            composer_actions: self.composer_actions,
            settings: self.settings,
        }
    }
}

/// Decodes the `init` envelope. The registered ids must equal the manifest's contributions.
pub(crate) fn parse_init(
    output: &str,
    manifest: &PluginManifest,
) -> Result<GuestHandlers, RuntimeFailure> {
    let envelope: InitEnvelope = serde_json::from_str(output).map_err(|_| invalid_init())?;
    match (envelope.ok, envelope.handlers, envelope.error) {
        (true, Some(handlers), None) => {
            let handlers = handlers.into_handlers();
            if contributions_match(&handlers, manifest) {
                Ok(handlers)
            } else {
                Err(invalid_init())
            }
        }
        (false, None, Some(error)) => Err(RuntimeFailure::Error {
            code: guest_error_code(&error.code),
            message: truncate(&error.message),
        }),
        _ => Err(invalid_init()),
    }
}

fn invalid_init() -> RuntimeFailure {
    RuntimeFailure::Stopped(StopReason::InvalidOutput)
}

/// Decodes a `render`, `action` or `run` envelope and returns its `value`.
pub(crate) fn call_value(output: &str) -> Result<Value, Failure> {
    let envelope: CallEnvelope = serde_json::from_str(output).map_err(|_| invalid())?;
    match (envelope.ok, envelope.value, envelope.error) {
        (true, Some(value), None) => Ok(value),
        (false, None, Some(error)) => Err(Failure::Error {
            code: guest_error_code(&error.code),
            message: truncate(&error.message),
        }),
        _ => Err(invalid()),
    }
}

fn invalid() -> Failure {
    Failure::Stopped(StopReason::InvalidOutput)
}

fn guest_error_code(code: &str) -> PluginErrorCode {
    match code {
        "handler_missing" => PluginErrorCode::HandlerMissing,
        "handler_threw" => PluginErrorCode::HandlerThrew,
        _ => PluginErrorCode::InvalidOutput,
    }
}

fn truncate(text: &str) -> String {
    text.chars().take(MAX_MESSAGE_CHARS).collect()
}

fn failure_to_init(failure: Failure) -> RuntimeFailure {
    match failure {
        Failure::Stopped(reason) => RuntimeFailure::Stopped(reason),
        Failure::Error { code, message } => RuntimeFailure::Error { code, message },
    }
}

fn render_failed(failure: Failure) -> PluginRenderResult {
    match failure {
        Failure::Stopped(reason) => PluginRenderResult::Stopped { reason },
        Failure::Error { code, message } => PluginRenderResult::Error { code, message },
    }
}

fn action_failed(failure: Failure) -> PluginActionResult {
    match failure {
        Failure::Stopped(reason) => PluginActionResult::Stopped { reason },
        Failure::Error { code, message } => PluginActionResult::Error { code, message },
    }
}

/// Checks a rendered tree: strict decoding, the 256 KiB serialized cap and the tree rules.
pub(crate) fn decode_tree(value: Value) -> Result<UiTree, Failure> {
    let fits = serde_json::to_vec(&value).is_ok_and(|bytes| bytes.len() <= TREE_BYTES);
    if !fits {
        return Err(invalid());
    }
    let tree: UiTree = serde_json::from_value(value).map_err(|_| invalid())?;
    validate_tree(&tree).map_err(|_| invalid())?;
    Ok(tree)
}

/// Checks an action result: strict decoding and the result rules.
pub(crate) fn decode_action(value: Value) -> Result<ActionResult, Failure> {
    let result: ActionResult = serde_json::from_value(value).map_err(|_| invalid())?;
    validate_action_result(&result).map_err(|_| invalid())?;
    Ok(result)
}

/// The guest's registered ids must match the manifest's contributions exactly.
fn contributions_match(handlers: &GuestHandlers, manifest: &PluginManifest) -> bool {
    let contributions = &manifest.contributes;
    same_ids(
        &handlers.views,
        contributions
            .views
            .iter()
            .flatten()
            .map(|item| item.id.as_str()),
    ) && same_ids(
        &handlers.conversation_tabs,
        contributions
            .conversation_tabs
            .iter()
            .flatten()
            .map(|item| item.id.as_str()),
    ) && same_ids(
        &handlers.message_actions,
        contributions
            .message_actions
            .iter()
            .flatten()
            .map(|item| item.id.as_str()),
    ) && same_ids(
        &handlers.composer_actions,
        contributions
            .composer_actions
            .iter()
            .flatten()
            .map(|item| item.id.as_str()),
    ) && handlers.settings == contributions.settings.is_some()
}

fn same_ids<'a>(actual: &[String], expected: impl Iterator<Item = &'a str>) -> bool {
    let mut actual: Vec<&str> = actual.iter().map(String::as_str).collect();
    let mut expected: Vec<&str> = expected.collect();
    actual.sort_unstable();
    expected.sort_unstable();
    actual == expected
}
