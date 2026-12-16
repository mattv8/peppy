use std::{
    fs, io,
    io::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::IntoResponse,
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use peppy_hosted_api::mcp::{
    McpDeviceState, McpWorkerActivateRequest, McpWorkerCallRequest, McpWorkerCancelRequest,
    McpWorkerCompleteRequest, McpWorkerPrepareRequest, McpWorkerRevokeGrantRequest,
    McpWorkerRevokeRequest, McpWorkerStatusRequest, McpWorkerStatusResponse, McpWorkerWebhookOp,
    McpWorkerWebhookRequest,
};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, watch},
    task::JoinHandle,
};

use crate::{
    config::WorkerConfig,
    custody::read_private,
    enrollment::EnrollmentManager,
    registry::{RegistryStartup, RevokedGrant, RuntimeRegistry},
    tools::ToolError,
};

/// How often abandoned claimants are swept even without enrollment traffic.
const CLAIM_SWEEP_INTERVAL: Duration = Duration::from_secs(30);
const CALL_WORK_LOCK_TIMEOUT: Duration = Duration::from_secs(4);
const LIFECYCLE_STARTING: u8 = 0;
const LIFECYCLE_READY: u8 = 1;
const LIFECYCLE_STOPPING: u8 = 2;

#[derive(Clone)]
pub struct WorkerHttp {
    token: Arc<str>,
    enrollments: Arc<Mutex<EnrollmentManager>>,
    runtimes: Arc<RuntimeRegistry>,
    sweep_stop: Arc<watch::Sender<bool>>,
    sweep_task: Arc<Mutex<Option<JoinHandle<()>>>>,
    lifecycle: Arc<AtomicU8>,
}

pub struct WorkerStartup {
    worker: WorkerHttp,
    registry_startup: RegistryStartup,
}

impl WorkerHttp {
    pub fn new(config: WorkerConfig) -> Result<Self, std::io::Error> {
        let token = load_or_create_control_token(&config.worker_token_file)?;
        let runtimes = RuntimeRegistry::open(config.clone()).map_err(std::io::Error::other)?;
        let (sweep_stop, _) = watch::channel(false);
        Ok(Self {
            token: Arc::from(token.trim()),
            enrollments: Arc::new(Mutex::new(EnrollmentManager::new(config))),
            runtimes: Arc::new(runtimes),
            sweep_stop: Arc::new(sweep_stop),
            sweep_task: Arc::new(Mutex::new(None)),
            lifecycle: Arc::new(AtomicU8::new(LIFECYCLE_READY)),
        })
    }

    pub fn starting(config: WorkerConfig) -> io::Result<(Self, WorkerStartup)> {
        let token = load_or_create_control_token(&config.worker_token_file)?;
        let (runtimes, registry_startup) =
            RuntimeRegistry::prepare(config.clone()).map_err(io::Error::other)?;
        let (sweep_stop, _) = watch::channel(false);
        let worker = Self {
            token: Arc::from(token.trim()),
            enrollments: Arc::new(Mutex::new(EnrollmentManager::new(config))),
            runtimes: Arc::new(runtimes),
            sweep_stop: Arc::new(sweep_stop),
            sweep_task: Arc::new(Mutex::new(None)),
            lifecycle: Arc::new(AtomicU8::new(LIFECYCLE_STARTING)),
        };
        Ok((
            worker.clone(),
            WorkerStartup {
                worker,
                registry_startup,
            },
        ))
    }

    fn is_ready(&self) -> bool {
        self.lifecycle.load(Ordering::Acquire) == LIFECYCLE_READY
    }

    fn require_ready(&self) -> Result<(), StatusCode> {
        if self.is_ready() {
            Ok(())
        } else {
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }

    pub async fn start_sync(&self) {
        self.runtimes.start_sync().await;
        self.start_claim_sweep().await;
    }

    async fn start_claim_sweep(&self) {
        let enrollments = self.enrollments.clone();
        let mut stop = self.sweep_stop.subscribe();
        let mut task = self.sweep_task.lock().await;
        // A stop sent before this subscription is never observed by `changed()`.
        if *stop.borrow() || task.is_some() {
            return;
        }
        *task = Some(tokio::spawn(async move {
            let mut interval = tokio::time::interval(CLAIM_SWEEP_INTERVAL);
            loop {
                tokio::select! {
                    _ = stop.changed() => return,
                    _ = interval.tick() => enrollments.lock().await.sweep_expired(Instant::now()),
                }
            }
        }));
    }

    pub async fn shutdown(&self) {
        self.lifecycle.store(LIFECYCLE_STOPPING, Ordering::Release);
        self.sweep_stop.send_replace(true);
        if let Some(task) = self.sweep_task.lock().await.take() {
            let _ = task.await;
        }
        self.runtimes.shutdown().await;
    }

    pub fn router(self) -> Router {
        let public = Router::new()
            .route("/healthz", get(healthz))
            .route("/readyz", get(readyz));
        let control = Router::new()
            .route("/internal/mcp/prepare", post(prepare))
            .route("/internal/mcp/activate", post(activate))
            .route("/internal/mcp/complete", post(complete))
            .route("/internal/mcp/cancel", post(cancel))
            .route("/internal/mcp/status", post(status))
            .route("/internal/mcp/revoke", post(revoke))
            .route("/internal/mcp/revoke-grant", post(revoke_grant))
            .route("/internal/mcp/webhooks", post(webhooks))
            .layer(DefaultBodyLimit::max(64 * 1024));
        let calls = Router::new()
            .route("/internal/mcp/call", post(call))
            .layer(DefaultBodyLimit::max(4 * 1024 * 1024));
        let internal = control
            .merge(calls)
            .layer(middleware::from_fn_with_state(self.clone(), guard_internal));
        public
            .merge(internal)
            .layer(middleware::from_fn(peppy_apm::http))
            .with_state(self)
    }
}

impl WorkerStartup {
    pub async fn complete(self) {
        self.registry_startup.finish_async().await;
        if self.worker.lifecycle.load(Ordering::Acquire) == LIFECYCLE_STARTING {
            self.worker.start_claim_sweep().await;
        }
        if self
            .worker
            .lifecycle
            .compare_exchange(
                LIFECYCLE_STARTING,
                LIFECYCLE_READY,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            self.worker.shutdown().await;
        }
    }
}

async fn guard_internal(
    State(state): State<WorkerHttp>,
    request: Request,
    next: Next,
) -> axum::response::Response {
    let webhook = request.uri().path() == "/internal/mcp/webhooks";
    let rejected = authorize(request.headers(), &state).and_then(|()| state.require_ready());
    if let Err(status) = rejected {
        if webhook {
            let code = if status == StatusCode::UNAUTHORIZED {
                "unauthorized"
            } else {
                "mcp_unavailable"
            };
            return error(status, code).into_response();
        }
        return status.into_response();
    }
    next.run(request).await
}

fn load_or_create_control_token(path: &Path) -> io::Result<String> {
    match read_control_token(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => create_control_token(path),
        result => result,
    }
}

fn read_control_token(path: &Path) -> io::Result<String> {
    let token = String::from_utf8(read_private(path)?)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid worker token"))?;
    if token.trim().len() < 32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid worker token",
        ));
    }
    Ok(token)
}

fn create_control_token(path: &Path) -> io::Result<String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "worker token requires a private directory",
            )
        })?;
    fs::create_dir_all(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    libsodium_rs::ensure_init().map_err(io::Error::other)?;
    let mut bytes = [0_u8; 32];
    libsodium_rs::random::fill_bytes(&mut bytes);
    let token = URL_SAFE_NO_PAD.encode(bytes);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return read_control_token(path);
        }
        Err(error) => return Err(error),
    };
    file.write_all(token.as_bytes())?;
    file.sync_all()?;
    #[cfg(unix)]
    crate::custody::validate_private_file(&file)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(token)
}

async fn healthz() -> &'static str {
    "ok"
}

async fn readyz(State(state): State<WorkerHttp>) -> (StatusCode, &'static str) {
    if state.is_ready() {
        (StatusCode::OK, "ready")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "starting")
    }
}

fn authorize(headers: &HeaderMap, state: &WorkerHttp) -> Result<(), StatusCode> {
    let value = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let supplied = value
        .strip_prefix("Bearer ")
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if subtle_eq(supplied.as_bytes(), state.token.as_bytes()) {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

/// Constant-time comparison (`sodium_memcmp`); unequal lengths compare unequal.
fn subtle_eq(left: &[u8], right: &[u8]) -> bool {
    libsodium_rs::utils::memcmp(left, right)
}

async fn prepare(
    State(state): State<WorkerHttp>,
    Json(request): Json<McpWorkerPrepareRequest>,
) -> Result<Json<Value>, StatusCode> {
    state
        .enrollments
        .lock()
        .await
        .prepare(request)
        .map(|value| Json(serde_json::to_value(value).expect("worker DTO serializes")))
        .map_err(|_| StatusCode::BAD_REQUEST)
}

async fn activate(
    State(state): State<WorkerHttp>,
    Json(request): Json<McpWorkerActivateRequest>,
) -> Result<Json<Value>, StatusCode> {
    state
        .enrollments
        .lock()
        .await
        .activate(request)
        .map(|value| Json(serde_json::to_value(value).expect("worker DTO serializes")))
        .map_err(|_| StatusCode::BAD_REQUEST)
}

async fn complete(
    State(state): State<WorkerHttp>,
    Json(request): Json<McpWorkerCompleteRequest>,
) -> Result<Json<Value>, StatusCode> {
    let vault_id = request.vault_id;
    state
        .runtimes
        .complete(&mut *state.enrollments.lock().await, request)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    Ok(Json(json!({"vault_id": vault_id, "state":"offline"})))
}

async fn cancel(
    State(state): State<WorkerHttp>,
    Json(request): Json<McpWorkerCancelRequest>,
) -> Result<StatusCode, StatusCode> {
    state.enrollments.lock().await.cancel(request);
    Ok(StatusCode::NO_CONTENT)
}

async fn status(
    State(state): State<WorkerHttp>,
    Json(request): Json<McpWorkerStatusRequest>,
) -> Result<Json<McpWorkerStatusResponse>, StatusCode> {
    let runtime = state.runtimes.get(request.vault_id).await;
    Ok(Json(
        worker_status_response(&request, runtime.as_deref()).await,
    ))
}

async fn worker_status_response(
    request: &McpWorkerStatusRequest,
    runtime: Option<&crate::runtime::Runtime>,
) -> McpWorkerStatusResponse {
    let device_id = runtime
        .map(|runtime| runtime.device_id().0)
        .unwrap_or(request.device_id);
    let (state, last_synced_at) = match runtime {
        Some(runtime) => (
            match runtime.state().await {
                crate::runtime::RuntimeState::Offline => McpDeviceState::Offline,
                crate::runtime::RuntimeState::Online => McpDeviceState::Online,
                crate::runtime::RuntimeState::NeedsApproval => McpDeviceState::NeedsApproval,
                crate::runtime::RuntimeState::Revoked => McpDeviceState::Revoked,
            },
            runtime.last_synced_at().await.and_then(sync_timestamp),
        ),
        None => (McpDeviceState::NeedsApproval, None),
    };
    McpWorkerStatusResponse {
        vault_id: request.vault_id,
        device_id,
        state,
        last_synced_at,
    }
}

#[cfg(test)]
pub(crate) async fn status_response(
    vault_id: uuid::Uuid,
    runtime: Option<&crate::runtime::Runtime>,
) -> Value {
    let device_id = runtime
        .map(|runtime| runtime.device_id().0)
        .unwrap_or(uuid::Uuid::nil());
    serde_json::to_value(
        worker_status_response(
            &McpWorkerStatusRequest {
                vault_id,
                device_id,
            },
            runtime,
        )
        .await,
    )
    .expect("worker status DTO serializes")
}

fn sync_timestamp(time: std::time::SystemTime) -> Option<String> {
    let elapsed = time.duration_since(std::time::UNIX_EPOCH).ok()?;
    let seconds: libc::time_t = elapsed.as_secs().try_into().ok()?;
    let mut utc = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: both pointers refer to valid, correctly aligned storage, and
    // gmtime_r initializes utc before returning a non-null pointer.
    let utc = unsafe {
        if libc::gmtime_r(&seconds, utc.as_mut_ptr()).is_null() {
            return None;
        }
        utc.assume_init()
    };
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        utc.tm_year + 1900,
        utc.tm_mon + 1,
        utc.tm_mday,
        utc.tm_hour,
        utc.tm_min,
        utc.tm_sec,
        elapsed.subsec_millis(),
    ))
}

async fn revoke(
    State(state): State<WorkerHttp>,
    Json(request): Json<McpWorkerRevokeRequest>,
) -> Result<impl IntoResponse, StatusCode> {
    state
        .runtimes
        .revoke(request.vault_id, request.device_id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn revoke_grant(
    State(state): State<WorkerHttp>,
    Json(request): Json<McpWorkerRevokeGrantRequest>,
) -> Result<StatusCode, StatusCode> {
    state
        .runtimes
        .revoke_grant(RevokedGrant {
            vault_id: request.vault_id,
            device_id: request.device_id,
            grant_id: request.grant_id,
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn webhooks(
    State(state): State<WorkerHttp>,
    Json(request): Json<McpWorkerWebhookRequest>,
) -> Result<axum::response::Response, (StatusCode, Json<Value>)> {
    let runtime = state
        .runtimes
        .get(request.vault_id)
        .await
        .ok_or_else(|| error(StatusCode::CONFLICT, "mcp_device_required"))?;
    if runtime.device_id().0 != request.device_id {
        return Err(error(StatusCode::CONFLICT, "mcp_device_required"));
    }
    let engine = state.runtimes.webhooks();
    engine
        .update_source_origin(request.vault_id, request.device_id, &request.source_origin)
        .await
        .map_err(webhook_error)?;
    let response: Result<Value, crate::webhooks::engine::WebhookError> = match request.op {
        McpWorkerWebhookOp::List => engine
            .list(request.vault_id, request.device_id)
            .await
            .and_then(to_value),
        McpWorkerWebhookOp::Create => match request.input {
            Some(input) => engine.create(&runtime, input).await.and_then(to_value),
            None => Err(crate::webhooks::engine::WebhookError::Code(
                "webhook_filter_invalid",
            )),
        },
        McpWorkerWebhookOp::Update => match (request.id, request.input) {
            (Some(id), Some(input)) => engine.update(&runtime, id, input).await.and_then(to_value),
            _ => Err(crate::webhooks::engine::WebhookError::Code(
                "webhook_filter_invalid",
            )),
        },
        McpWorkerWebhookOp::Delete => match request.id {
            Some(id) => {
                return engine
                    .delete(&runtime, id)
                    .await
                    .map(|_| StatusCode::NO_CONTENT.into_response())
                    .map_err(webhook_error);
            }
            None => return Err(error(StatusCode::BAD_REQUEST, "webhook_not_found")),
        },
        McpWorkerWebhookOp::RevealSecret => match request.id {
            Some(id) => engine.reveal(&runtime, id).await.and_then(to_value),
            None => Err(crate::webhooks::engine::WebhookError::Missing),
        },
        McpWorkerWebhookOp::RotateSecret => match request.id {
            Some(id) => engine.rotate(&runtime, id).await.and_then(to_value),
            None => Err(crate::webhooks::engine::WebhookError::Missing),
        },
        McpWorkerWebhookOp::Test => match request.id {
            Some(id) => engine.test(&runtime, id).await.and_then(to_value),
            None => Err(crate::webhooks::engine::WebhookError::Missing),
        },
    };
    response
        .map(Json)
        .map(IntoResponse::into_response)
        .map_err(webhook_error)
}

fn to_value<T: serde::Serialize>(value: T) -> Result<Value, crate::webhooks::engine::WebhookError> {
    serde_json::to_value(value)
        .map_err(|_| crate::webhooks::engine::WebhookError::Code("mcp_unavailable"))
}

fn error(status: StatusCode, code: &'static str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"code": code})))
}
fn webhook_error(
    webhook_error: crate::webhooks::engine::WebhookError,
) -> (StatusCode, Json<Value>) {
    match webhook_error {
        crate::webhooks::engine::WebhookError::Missing => {
            error(StatusCode::NOT_FOUND, "webhook_not_found")
        }
        crate::webhooks::engine::WebhookError::Code("webhook_limit") => {
            error(StatusCode::CONFLICT, "webhook_limit")
        }
        crate::webhooks::engine::WebhookError::Code("mcp_unavailable") => {
            error(StatusCode::SERVICE_UNAVAILABLE, "mcp_unavailable")
        }
        crate::webhooks::engine::WebhookError::Code(code) => error(StatusCode::BAD_REQUEST, code),
    }
}

async fn call(
    State(state): State<WorkerHttp>,
    Json(request): Json<McpWorkerCallRequest>,
) -> Result<Json<Value>, StatusCode> {
    let runtime = state
        .runtimes
        .get(request.vault_id)
        .await
        .ok_or(StatusCode::NOT_FOUND)?;
    if runtime.device_id().0 != request.device_id {
        return Err(StatusCode::FORBIDDEN);
    }
    runtime
        .ensure_live()
        .await
        .map_err(|_| StatusCode::FORBIDDEN)?;
    let result = match request.request.get("method").and_then(Value::as_str) {
        Some("tools/list") => crate::tools::list_tools(&request.scopes),
        Some("tools/call") => {
            let _work = tokio::time::timeout(CALL_WORK_LOCK_TIMEOUT, runtime.work_guard())
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            runtime
                .ensure_live()
                .await
                .map_err(|_| StatusCode::FORBIDDEN)?;
            crate::tools::call_tool(&runtime, &request)
                .await
                .map_err(|error| match error {
                    ToolError::Revoked => StatusCode::FORBIDDEN,
                    _ => StatusCode::BAD_REQUEST,
                })?
        }
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    runtime
        .ensure_live()
        .await
        .map_err(|_| StatusCode::FORBIDDEN)?;
    if serde_json::to_vec(&result)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .len()
        > 4 * 1024 * 1024
    {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn revoke_grant_unknown_runtime_requires_authentication() {
        use super::*;
        let root = tempfile::tempdir().unwrap();
        let config = crate::config::WorkerConfig {
            api_url: "http://127.0.0.1:1".into(),
            public_api_url: "http://127.0.0.1:1".into(),
            state_dir: root.path().join("state"),
            key_file: root.path().join("storage-key"),
            worker_token_file: root.path().join("control-token"),
            bind_addr: ([127, 0, 0, 1], 0).into(),
        };
        let worker = WorkerHttp::new(config.clone()).unwrap();
        let token = fs::read_to_string(&config.worker_token_file).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/internal/mcp/revoke-grant",
            listener.local_addr().unwrap()
        );
        let server =
            tokio::spawn(async move { axum::serve(listener, worker.router()).await.unwrap() });
        let client = reqwest::Client::new();
        let grant = RevokedGrant {
            vault_id: uuid::Uuid::new_v4(),
            device_id: uuid::Uuid::new_v4(),
            grant_id: uuid::Uuid::new_v4(),
        };
        let body = json!({"vault_id":grant.vault_id,"device_id":grant.device_id,"grant_id":grant.grant_id});
        let bad = client
            .post(&url)
            .bearer_auth("wrong")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
        let good = client
            .post(&url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(good.status(), StatusCode::NO_CONTENT);
        server.abort();
        let reopened = RuntimeRegistry::open(config).unwrap();
        assert!(reopened.has_revoked_grant(grant).await);
    }
    use super::{WorkerHttp, create_control_token, load_or_create_control_token, subtle_eq};
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use std::{fs, io, net::SocketAddr};

    use crate::config::WorkerConfig;

    #[test]
    fn generated_control_tokens_have_independent_32_byte_random_values() {
        let root = tempfile::tempdir().unwrap();
        let first = load_or_create_control_token(&root.path().join("first/token")).unwrap();
        let second = load_or_create_control_token(&root.path().join("second/token")).unwrap();
        assert_eq!(URL_SAFE_NO_PAD.decode(&first).unwrap().len(), 32);
        assert_eq!(URL_SAFE_NO_PAD.decode(&second).unwrap().len(), 32);
        assert!(first != second, "independent token files reused a secret");
    }

    #[test]
    fn existing_control_token_is_preserved_byte_for_byte() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("token");
        let original = format!("  {}\n", "existing-control-token".repeat(3));
        fs::write(&path, &original).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(load_or_create_control_token(&path).unwrap() == original);
        assert!(create_control_token(&path).unwrap() == original);
        assert!(fs::read(&path).unwrap() == original.as_bytes());
    }

    #[test]
    fn invalid_existing_control_token_is_never_replaced_even_by_racing_creator() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("token");
        for original in [
            b"".as_slice(),
            b"short",
            b"                                 ",
            b"\xff\xfe",
        ] {
            fs::write(&path, original).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            }
            assert_eq!(
                load_or_create_control_token(&path).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(
                create_control_token(&path).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert!(fs::read(&path).unwrap() == original);
        }
    }

    #[cfg(unix)]
    #[test]
    fn control_token_must_be_a_private_regular_file_without_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("token");
        fs::write(&path, "existing-control-token-value-that-is-long-enough").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_or_create_control_token(&path).is_err());

        let target = root.path().join("target");
        fs::write(&target, "existing-control-token-value-that-is-long-enough").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        let link = root.path().join("link");
        symlink(&target, &link).unwrap();
        assert!(load_or_create_control_token(&link).is_err());
    }

    #[test]
    fn control_token_comparison_rejects_wrong_length_and_bytes() {
        assert!(subtle_eq(b"secret", b"secret"));
        assert!(!subtle_eq(b"secret", b"secreu"));
        assert!(!subtle_eq(b"secret", b"short"));
    }

    #[tokio::test]
    async fn revoke_missing_binding_directory_returns_no_content() {
        let root = tempfile::tempdir().unwrap();
        let config = WorkerConfig {
            api_url: "http://127.0.0.1:1".into(),
            public_api_url: "http://127.0.0.1:1".into(),
            state_dir: root.path().join("state"),
            key_file: root.path().join("storage-key"),
            worker_token_file: root.path().join("control-token"),
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        };
        let worker = WorkerHttp::new(config.clone()).unwrap();
        let token = fs::read_to_string(&config.worker_token_file).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, worker.router()).await.unwrap();
        });

        let response = reqwest::Client::new()
            .post(format!("http://{address}/internal/mcp/revoke"))
            .bearer_auth(token.trim())
            .json(&serde_json::json!({
                "vault_id": uuid::Uuid::new_v4(),
                "device_id": uuid::Uuid::new_v4(),
            }))
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
        server.abort();
    }

    #[tokio::test]
    async fn shutdown_overlaps_paused_startup_without_leaking_tasks() {
        let root = tempfile::tempdir().unwrap();
        let config = WorkerConfig {
            api_url: "http://127.0.0.1:1".into(),
            public_api_url: "http://127.0.0.1:1".into(),
            state_dir: root.path().join("state"),
            key_file: root.path().join("storage-key"),
            worker_token_file: root.path().join("control-token"),
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        };
        let (worker, mut startup) = WorkerHttp::starting(config).unwrap();
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        startup.registry_startup.pause = Some((entered.clone(), release.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let served = worker.clone();
        let server =
            tokio::spawn(async move { axum::serve(listener, served.router()).await.unwrap() });
        let task = tokio::spawn(startup.complete());
        entered.notified().await;
        worker.shutdown().await;
        release.notify_one();
        task.await.unwrap();
        assert!(!worker.is_ready());
        assert!(worker.sweep_task.lock().await.is_none());
        assert!(!worker.runtimes.has_running_tasks().await);
        assert_eq!(
            reqwest::get(format!("{origin}/readyz"))
                .await
                .unwrap()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        server.abort();
    }

    #[tokio::test]
    async fn startup_restores_persisted_runtime_before_readiness() {
        let root = tempfile::tempdir().unwrap();
        let config = WorkerConfig {
            api_url: "http://127.0.0.1:1".into(),
            public_api_url: "http://127.0.0.1:1".into(),
            state_dir: root.path().join("state"),
            key_file: root.path().join("storage-key"),
            worker_token_file: root.path().join("control-token"),
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        };
        let registry = RuntimeRegistry::open(config.clone()).unwrap();
        let temp_runtime = root.path().join("runtime");
        let runtime = crate::runtime::Runtime::test_runtime_for_registry(
            temp_runtime.clone(),
            config.api_url.clone(),
        );
        let vault_id = runtime.vault_id();
        let device_id = runtime.device_id();
        let key_cache = runtime.client().export_native_key_cache(1).unwrap();
        crate::custody::Custody::open_existing(temp_runtime.join("custody"), &config.key_file)
            .unwrap();
        crate::runtime::Runtime::persist_approved(
            temp_runtime.clone(),
            config.key_file.clone(),
            crate::runtime::ApprovedBinding {
                vault_id,
                device_id,
                database_key: [7; 32],
                device_credential: "test-device-token".into(),
                key_cache,
                completion: crate::runtime::CompletionBinding {
                    operation_id: uuid::Uuid::new_v4(),
                    admission: [0; 32],
                },
            },
        )
        .unwrap();
        registry.insert(runtime).await.unwrap();
        registry.shutdown().await;
        drop(registry);
        let vault_dir = crate::registry::vault_state_dir(&config.state_dir, vault_id.0);
        fs::create_dir_all(vault_dir.parent().unwrap()).unwrap();
        fs::rename(temp_runtime, vault_dir).unwrap();

        let (worker, mut startup) = WorkerHttp::starting(config.clone()).unwrap();
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        startup.registry_startup.pause = Some((entered.clone(), release.clone()));
        let token = fs::read_to_string(&config.worker_token_file).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let served = worker.clone();
        let server =
            tokio::spawn(async move { axum::serve(listener, served.router()).await.unwrap() });
        let task = tokio::spawn(startup.complete());
        entered.notified().await;
        let client = reqwest::Client::new();
        let status_url = format!("{origin}/internal/mcp/status");
        let body = json!({"vault_id":vault_id.0, "device_id":device_id.0});
        assert_eq!(
            client
                .get(format!("{origin}/readyz"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            client
                .post(&status_url)
                .bearer_auth(token.trim())
                .json(&body)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        release.notify_one();
        task.await.unwrap();
        let ready = client.get(format!("{origin}/readyz")).send().await.unwrap();
        assert_eq!(ready.status(), StatusCode::OK);
        assert_eq!(ready.text().await.unwrap(), "ready");
        let status = client
            .post(status_url)
            .bearer_auth(token.trim())
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(status.status(), StatusCode::OK);
        let body: Value = status.json().await.unwrap();
        assert_eq!(body["state"], "offline");
        assert_eq!(body["device_id"], device_id.0.to_string());
        worker.shutdown().await;
        server.abort();
    }

    #[tokio::test]
    async fn startup_gates_requests_before_body_extraction() {
        let root = tempfile::tempdir().unwrap();
        let config = WorkerConfig {
            api_url: "http://127.0.0.1:1".into(),
            public_api_url: "http://127.0.0.1:1".into(),
            state_dir: root.path().join("state"),
            key_file: root.path().join("storage-key"),
            worker_token_file: root.path().join("control-token"),
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        };
        let (worker, _startup) = WorkerHttp::starting(config.clone()).unwrap();
        let token = fs::read_to_string(&config.worker_token_file).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server =
            tokio::spawn(async move { axum::serve(listener, worker.router()).await.unwrap() });
        let client = reqwest::Client::new();
        for route in ["status", "webhooks"] {
            for body in ["{bad".to_owned(), "x".repeat(64 * 1024 + 1)] {
                for authenticated in [false, true] {
                    let mut request = client
                        .post(format!("{origin}/internal/mcp/{route}"))
                        .header("content-type", "application/json")
                        .body(body.clone());
                    if authenticated {
                        request = request.bearer_auth(token.trim());
                    }
                    let response = request.send().await.unwrap();
                    let expected = if authenticated {
                        StatusCode::SERVICE_UNAVAILABLE
                    } else {
                        StatusCode::UNAUTHORIZED
                    };
                    assert_eq!(response.status(), expected);
                    if route == "webhooks" {
                        let code = if authenticated {
                            "mcp_unavailable"
                        } else {
                            "unauthorized"
                        };
                        assert_eq!(
                            response.json::<Value>().await.unwrap(),
                            json!({"code": code})
                        );
                    }
                }
            }
        }
        server.abort();
    }

    #[tokio::test]
    async fn startup_after_shutdown_does_not_become_ready() {
        let root = tempfile::tempdir().unwrap();
        let config = WorkerConfig {
            api_url: "http://127.0.0.1:1".into(),
            public_api_url: "http://127.0.0.1:1".into(),
            state_dir: root.path().join("state"),
            key_file: root.path().join("storage-key"),
            worker_token_file: root.path().join("control-token"),
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        };
        let (worker, startup) = WorkerHttp::starting(config).unwrap();
        worker.shutdown().await;
        startup.complete().await;
        assert!(!worker.is_ready());
    }

    #[tokio::test]
    async fn startup_exposes_liveness_before_authenticated_readiness() {
        let root = tempfile::tempdir().unwrap();
        let config = WorkerConfig {
            api_url: "http://127.0.0.1:1".into(),
            public_api_url: "http://127.0.0.1:1".into(),
            state_dir: root.path().join("state"),
            key_file: root.path().join("storage-key"),
            worker_token_file: root.path().join("control-token"),
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        };
        let (worker, startup) = WorkerHttp::starting(config.clone()).unwrap();
        let token = fs::read_to_string(&config.worker_token_file).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let served = worker.clone();
        let server =
            tokio::spawn(async move { axum::serve(listener, served.router()).await.unwrap() });
        let client = reqwest::Client::new();
        let health = client
            .get(format!("{origin}/healthz"))
            .send()
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);
        assert_eq!(health.text().await.unwrap(), "ok");
        let ready = client.get(format!("{origin}/readyz")).send().await.unwrap();
        assert_eq!(ready.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(ready.text().await.unwrap(), "starting");
        let vault_id = uuid::Uuid::new_v4();
        let device_id = uuid::Uuid::new_v4();
        let status = json!({"vault_id": vault_id, "device_id": device_id});
        let url = format!("{origin}/internal/mcp/status");
        assert_eq!(
            client
                .post(&url)
                .json(&status)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client
                .post(&url)
                .bearer_auth(token.trim())
                .json(&status)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        let webhook = json!({"vault_id": vault_id, "device_id": device_id, "source_origin": "http://127.0.0.1:1", "op": "list"});
        let response = client
            .post(format!("{origin}/internal/mcp/webhooks"))
            .bearer_auth(token.trim())
            .json(&webhook)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"code":"mcp_unavailable"})
        );
        startup.complete().await;
        let ready = client.get(format!("{origin}/readyz")).send().await.unwrap();
        assert_eq!(ready.status(), StatusCode::OK);
        assert_eq!(ready.text().await.unwrap(), "ready");
        assert_eq!(
            client
                .post(&url)
                .bearer_auth(token.trim())
                .json(&status)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        worker.shutdown().await;
        server.abort();
    }

    #[tokio::test]
    async fn cancel_requires_the_control_token_and_rejects_malformed_bodies() {
        let root = tempfile::tempdir().unwrap();
        let config = WorkerConfig {
            api_url: "http://127.0.0.1:1".into(),
            public_api_url: "http://127.0.0.1:1".into(),
            state_dir: root.path().join("state"),
            key_file: root.path().join("storage-key"),
            worker_token_file: root.path().join("control-token"),
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        };
        let worker = WorkerHttp::new(config.clone()).unwrap();
        let token = fs::read_to_string(&config.worker_token_file).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/internal/mcp/cancel",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, worker.router()).await.unwrap();
        });
        let body = serde_json::json!({
            "vault_id": uuid::Uuid::new_v4(),
            "owner_device_id": uuid::Uuid::new_v4(),
            "invitation_id": uuid::Uuid::new_v4(),
        });
        let client = reqwest::Client::new();

        let missing = client.post(&url).json(&body).send().await.unwrap();
        assert_eq!(missing.status(), reqwest::StatusCode::UNAUTHORIZED);
        let wrong = client
            .post(&url)
            .bearer_auth("not-the-control-token-value-0000000000")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(wrong.status(), reqwest::StatusCode::UNAUTHORIZED);
        let malformed = client
            .post(&url)
            .bearer_auth(token.trim())
            .header("content-type", "application/json")
            .body("{")
            .send()
            .await
            .unwrap();
        assert_eq!(malformed.status(), reqwest::StatusCode::BAD_REQUEST);
        let accepted = client
            .post(&url)
            .bearer_auth(token.trim())
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(accepted.status(), reqwest::StatusCode::NO_CONTENT);
        server.abort();
    }

    /// Test-only gateway. It answers a valid roster and capability route. While
    /// armed, the capability response waits at a barrier so a send can be held
    /// during route selection, before its command write.
    struct RouteGate {
        armed: std::sync::atomic::AtomicBool,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
        roster: Value,
        vault: Value,
        capabilities: Value,
    }

    async fn serve_route_gateway(
        listener: tokio::net::TcpListener,
        roster: Value,
        vault: Value,
        capabilities: Value,
    ) -> Arc<RouteGate> {
        use std::sync::atomic::Ordering;
        async fn devices(State(gate): State<Arc<RouteGate>>) -> Json<Value> {
            Json(gate.roster.clone())
        }
        async fn vault_route(State(gate): State<Arc<RouteGate>>) -> Json<Value> {
            Json(gate.vault.clone())
        }
        async fn capability_route(State(gate): State<Arc<RouteGate>>) -> Json<Value> {
            if gate.armed.load(Ordering::SeqCst) {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
            Json(gate.capabilities.clone())
        }
        let gate = Arc::new(RouteGate {
            armed: std::sync::atomic::AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            roster,
            vault,
            capabilities,
        });
        let router = Router::new()
            .route("/v1/devices", get(devices))
            .route("/v1/vault", get(vault_route))
            .route("/v1/capabilities", get(capability_route))
            .with_state(gate.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        gate
    }

    struct RouteStack {
        worker: WorkerHttp,
        runtime: Arc<crate::runtime::Runtime>,
        gate: Arc<RouteGate>,
        control: String,
        token: String,
    }

    /// A worker whose runtime routes sends through the test gateway. The control
    /// route is served over real HTTP, as the host calls it.
    async fn route_stack(root: &Path) -> RouteStack {
        let config = WorkerConfig {
            api_url: "http://127.0.0.1:1".into(),
            public_api_url: "http://127.0.0.1:1".into(),
            state_dir: root.join("state"),
            key_file: root.join("storage-key"),
            worker_token_file: root.join("control-token"),
            bind_addr: ([127, 0, 0, 1], 0).into(),
        };
        let worker = WorkerHttp::new(config.clone()).unwrap();
        let token = fs::read_to_string(&config.worker_token_file)
            .unwrap()
            .trim()
            .to_owned();
        let gateway = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", gateway.local_addr().unwrap());
        let runtime =
            crate::runtime::Runtime::test_runtime_for_registry(root.join("runtime"), origin);
        let gateway_device = uuid::Uuid::new_v4();
        let roster = json!({"devices":[
            {"device_id":runtime.device_id().0,"role":"device","revoked":false},
            {"device_id":gateway_device,"role":"gateway","revoked":false,
             "presence":{"state":"connected","last_seen_age_seconds":null}}
        ]});
        let capabilities = json!({"capabilities":[{"device_id":gateway_device,"simulator":false,
            "capabilities":{"sims":[{"subscription_id":"sim-1","sms":"available",
            "mms":"available","mms_content_version":2}]}}]});
        let profile = runtime.client().active_key_profile().unwrap();
        let vault = json!({
            "vault_id": runtime.vault_id().0,
            "device_id": runtime.device_id().0,
            "key_epoch": profile.key_epoch,
            "profile_fingerprint": profile.fingerprint().unwrap(),
        });
        let gate = serve_route_gateway(gateway, roster, vault, capabilities).await;
        let vault_id = runtime.vault_id().0;
        worker.runtimes.insert(runtime).await.unwrap();
        let runtime = worker.runtimes.get(vault_id).await.unwrap();

        let control_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let control = format!("http://{}", control_listener.local_addr().unwrap());
        let served = worker.clone();
        tokio::spawn(async move {
            axum::serve(control_listener, served.router())
                .await
                .unwrap()
        });
        RouteStack {
            worker,
            runtime,
            gate,
            control,
            token,
        }
    }

    fn send_request(
        runtime: &crate::runtime::Runtime,
        grant_id: uuid::Uuid,
        name: &str,
        arguments: Value,
    ) -> McpWorkerCallRequest {
        McpWorkerCallRequest {
            vault_id: runtime.vault_id().0,
            device_id: runtime.device_id().0,
            grant_id,
            scopes: vec![
                peppy_hosted_api::mcp::McpScope::MessagesSend,
                peppy_hosted_api::mcp::McpScope::MediaSend,
            ],
            request: json!({"method":"tools/call","params":{"name":name,"arguments":arguments}}),
        }
    }

    async fn call_through_http_handler(
        worker: WorkerHttp,
        token: String,
        request: McpWorkerCallRequest,
    ) -> Result<Value, StatusCode> {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        authorize(&headers, &worker)?;
        worker.require_ready()?;
        call(State(worker), Json(request))
            .await
            .map(|Json(value)| value)
    }

    async fn post_revoke_grant(
        control: String,
        token: String,
        grant: RevokedGrant,
    ) -> reqwest::StatusCode {
        reqwest::Client::new()
            .post(format!("{control}/internal/mcp/revoke-grant"))
            .bearer_auth(token)
            .json(&json!({"vault_id":grant.vault_id,"device_id":grant.device_id,"grant_id":grant.grant_id}))
            .send()
            .await
            .unwrap()
            .status()
    }

    fn queued_message_id(result: &Value) -> Value {
        assert_eq!(result["isError"], false, "{result}");
        let payload: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["status"], "queued");
        payload["message_id"].clone()
    }

    #[tokio::test]
    async fn revoke_waits_for_a_send_routing_at_the_barrier_and_refuses_its_write() {
        use std::sync::atomic::Ordering;
        use std::time::Duration;
        let root = tempfile::tempdir().unwrap();
        let stack = route_stack(root.path()).await;
        let grant = RevokedGrant {
            vault_id: stack.runtime.vault_id().0,
            device_id: stack.runtime.device_id().0,
            grant_id: uuid::Uuid::new_v4(),
        };
        let arguments =
            json!({"recipients":["15551234567"],"text":"held","idempotency_key":"held"});
        stack.gate.armed.store(true, Ordering::SeqCst);
        let call = tokio::spawn(call_through_http_handler(
            stack.worker.clone(),
            stack.token.clone(),
            send_request(&stack.runtime, grant.grant_id, "send_message", arguments),
        ));
        tokio::time::timeout(Duration::from_secs(5), stack.gate.entered.notified())
            .await
            .expect("the send never reached route selection");

        let revoke = tokio::spawn(post_revoke_grant(
            stack.control.clone(),
            stack.token.clone(),
            grant,
        ));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !stack.worker.runtimes.has_revoked_grant(grant).await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the tombstone was not recorded");
        assert!(
            !revoke.is_finished(),
            "revoke-grant was acknowledged while the send held the work guard"
        );

        stack.gate.armed.store(false, Ordering::SeqCst);
        stack.gate.release.notify_one();
        let refused = call.await.unwrap();
        assert_eq!(refused, Err(StatusCode::FORBIDDEN));
        assert_eq!(revoke.await.unwrap(), StatusCode::NO_CONTENT);
        assert_eq!(stack.runtime.client().pending_outbox_count().unwrap(), 1);
    }

    #[tokio::test]
    async fn send_queued_before_revoke_replays_and_later_fresh_writes_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let stack = route_stack(root.path()).await;
        let grant = RevokedGrant {
            vault_id: stack.runtime.vault_id().0,
            device_id: stack.runtime.device_id().0,
            grant_id: uuid::Uuid::new_v4(),
        };
        let before =
            |key: &str| json!({"recipients":["15551234567"],"text":"before","idempotency_key":key});
        let queued = call_through_http_handler(
            stack.worker.clone(),
            stack.token.clone(),
            send_request(
                &stack.runtime,
                grant.grant_id,
                "send_message",
                before("before"),
            ),
        )
        .await
        .unwrap();
        let message_id = queued_message_id(&queued);
        assert_eq!(stack.runtime.client().pending_outbox_count().unwrap(), 2);

        assert_eq!(
            post_revoke_grant(stack.control.clone(), stack.token.clone(), grant).await,
            StatusCode::NO_CONTENT
        );

        let replay = call_through_http_handler(
            stack.worker.clone(),
            stack.token.clone(),
            send_request(
                &stack.runtime,
                grant.grant_id,
                "send_message",
                before("before"),
            ),
        )
        .await
        .unwrap();
        assert_eq!(queued_message_id(&replay), message_id);

        let fresh = call_through_http_handler(
            stack.worker.clone(),
            stack.token.clone(),
            send_request(
                &stack.runtime,
                grant.grant_id,
                "send_message",
                before("after"),
            ),
        )
        .await;
        assert_eq!(fresh, Err(StatusCode::FORBIDDEN));
        assert_eq!(stack.runtime.client().pending_outbox_count().unwrap(), 2);
    }

    #[tokio::test]
    async fn status_response_reports_actual_runtime_identity_and_honest_missing_binding() {
        let root = tempfile::tempdir().unwrap();
        let config = WorkerConfig {
            api_url: "http://127.0.0.1:1".into(),
            public_api_url: "http://127.0.0.1:1".into(),
            state_dir: root.path().join("state"),
            key_file: root.path().join("storage-key"),
            worker_token_file: root.path().join("control-token"),
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        };
        let worker = WorkerHttp::new(config.clone()).unwrap();
        let runtime_state_dir = root.path().join("runtime");
        fs::create_dir(&runtime_state_dir).unwrap();
        let runtime = crate::runtime::Runtime::test_runtime_for_registry(
            runtime_state_dir,
            "http://127.0.0.1:1".into(),
        );
        let runtime_vault_id = runtime.vault_id().0;
        let runtime_device_id = runtime.device_id().0;
        worker.runtimes.insert(runtime).await.unwrap();
        let token = fs::read_to_string(&config.worker_token_file).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/internal/mcp/status",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, worker.router()).await.unwrap();
        });
        let requested_foreign_device_id = uuid::Uuid::new_v4();

        let response = reqwest::Client::new()
            .post(&url)
            .bearer_auth(token.trim())
            .json(&serde_json::json!({
                "vault_id": runtime_vault_id,
                "device_id": requested_foreign_device_id,
            }))
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap(),
            serde_json::json!({
                "vault_id": runtime_vault_id,
                "device_id": runtime_device_id,
                "state": "offline",
                "last_synced_at": null,
            })
        );
        let missing_vault_id = uuid::Uuid::new_v4();
        let missing_device_id = uuid::Uuid::new_v4();
        let missing = reqwest::Client::new()
            .post(url)
            .bearer_auth(token.trim())
            .json(&serde_json::json!({
                "vault_id": missing_vault_id,
                "device_id": missing_device_id,
            }))
            .send()
            .await
            .unwrap();

        assert_eq!(missing.status(), reqwest::StatusCode::OK);
        assert_eq!(
            missing.json::<serde_json::Value>().await.unwrap(),
            serde_json::json!({
                "vault_id": missing_vault_id,
                "device_id": missing_device_id,
                "state": "needs_approval",
                "last_synced_at": null,
            })
        );
        server.abort();
    }
}
