mod account_access;
pub(crate) mod admission;
mod attachments;
mod auth;
mod connectors;
mod devices;
mod diagnostics_grant;
mod drafts;
mod ingest;
mod instance;
mod key_profiles;
mod live_tickets;
mod live_ws;
mod mcp;
mod plugin_releases;
mod sync;
mod vault_identity;
mod wake;
mod ws;

pub use sync::{DrainStats, TransportOptions, compact_records, drain_outbox, prune_replay_log};

pub(crate) use devices::withdraw_legacy_retention_mutation;
pub use devices::{
    Credential, OwnerBootstrap, bootstrap_owner, create_owner, delete_vault_in_transaction,
};
pub use live_tickets::__test_consume_live_ticket;
pub(in crate::api) use {
    auth::*, devices::*, ingest::*, live_tickets::*, live_ws::*, wake::*, ws::*,
};

pub type PolicyFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

pub type EnrollmentAuthorizationFuture<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    Read,
    Sync,
    Export,
    Revoke,
    /// Removes an attachment while retaining the vault.
    AttachmentDelete,
    /// Removes the complete vault. Hosted policy requires account deletion.
    DeleteVault,
    Send,
    Upload,
    Publish,
}

#[derive(Clone, Debug)]
pub struct AccessPrincipal {
    pub vault_id: Uuid,
    pub device_id: Uuid,
    pub role: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeviceAttachmentRetentionError {
    Unsupported,
    Forbidden,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeviceAccountAccessError {
    Unsupported,
    Forbidden,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeviceDiagnosticsGrantError {
    Unsupported,
    InvalidRequest,
    Forbidden,
    RateLimited { retry_after_secs: u64 },
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttachmentStoragePolicy {
    pub allow_upload: bool,
    pub limit_bytes: i64,
    pub cleanup_authorized: bool,
    pub policy_version: Option<String>,
}

pub trait AccessPolicy: Send + Sync {
    fn authorize(&self, principal: AccessPrincipal, operation: Operation)
    -> PolicyFuture<'_, bool>;
    fn attachment_quota_bytes(&self, _principal: AccessPrincipal) -> PolicyFuture<'_, Option<i64>> {
        Box::pin(async { None })
    }
    fn attachment_storage_policy_in_transaction<'a>(
        &'a self,
        _principal: AccessPrincipal,
        configured_limit_bytes: i64,
        _connection: &'a mut sqlx::PgConnection,
    ) -> PolicyFuture<'a, Result<AttachmentStoragePolicy, sqlx::Error>> {
        Box::pin(async move {
            Ok(AttachmentStoragePolicy {
                allow_upload: true,
                limit_bytes: configured_limit_bytes,
                cleanup_authorized: false,
                policy_version: None,
            })
        })
    }
    fn device_attachment_storage_status(
        &self,
        _principal: AccessPrincipal,
    ) -> PolicyFuture<
        '_,
        Result<
            peppy_hosted_api::attachments::AttachmentStorageStatusResponse,
            DeviceAttachmentRetentionError,
        >,
    > {
        Box::pin(async { Err(DeviceAttachmentRetentionError::Unsupported) })
    }
    /// Owns authorization for this read. The handler authenticates the device only.
    fn device_account_access(
        &self,
        _principal: AccessPrincipal,
    ) -> PolicyFuture<
        '_,
        Result<peppy_hosted_api::account_access::AccountAccessResponse, DeviceAccountAccessError>,
    > {
        Box::pin(async { Err(DeviceAccountAccessError::Unsupported) })
    }
    /// Owns authorization and minting. The handler authenticates the device only.
    fn device_diagnostics_grant(
        &self,
        _principal: AccessPrincipal,
        _request: peppy_hosted_api::diagnostics::DiagnosticsGrantRequest,
    ) -> PolicyFuture<
        '_,
        Result<
            peppy_hosted_api::diagnostics::DiagnosticsGrantResponse,
            DeviceDiagnosticsGrantError,
        >,
    > {
        Box::pin(async { Err(DeviceDiagnosticsGrantError::Unsupported) })
    }
}

pub struct CommunityAccessPolicy;
impl AccessPolicy for CommunityAccessPolicy {
    fn authorize(
        &self,
        _principal: AccessPrincipal,
        _operation: Operation,
    ) -> PolicyFuture<'_, bool> {
        Box::pin(async { true })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnrollmentOperation {
    ManualChallenge,
    ManualComplete,
    CreateInvitation,
    ReadInvitation,
    ApproveInvitation,
    ConfirmInvitation,
    CancelInvitation,
    CreateComputerEnrollment,
    ReadComputerEnrollment,
    ApproveComputerEnrollment,
    ConfirmComputerEnrollment,
    CancelComputerEnrollment,
    PromoteOwner,
}

#[derive(Clone, Debug)]
pub struct EnrollmentAuthorizationRequest {
    pub headers: axum::http::HeaderMap,
    pub method: axum::http::Method,
    pub operation: EnrollmentOperation,
    pub vault_id: Option<Uuid>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnrollmentAuthContext {
    pub vault_id: Uuid,
    pub device_id: Option<Uuid>,
    pub role: String,
}

pub trait EnrollmentAuthorization: Send + Sync {
    fn authorize_enrollment(
        &self,
        request: EnrollmentAuthorizationRequest,
    ) -> EnrollmentAuthorizationFuture<'_, Result<EnrollmentAuthContext, axum::http::StatusCode>>;
}

pub struct CommunityEnrollmentAuthorization {
    db: PgPool,
    origin: Option<String>,
}

impl CommunityEnrollmentAuthorization {
    pub fn new(db: PgPool) -> Self {
        Self { db, origin: None }
    }

    pub fn with_origin(db: PgPool, origin: Option<&url::Url>) -> Self {
        Self {
            db,
            origin: origin.map(|value| value.origin().ascii_serialization()),
        }
    }
}

impl EnrollmentAuthorization for CommunityEnrollmentAuthorization {
    fn authorize_enrollment(
        &self,
        request: EnrollmentAuthorizationRequest,
    ) -> EnrollmentAuthorizationFuture<'_, Result<EnrollmentAuthContext, axum::http::StatusCode>>
    {
        Box::pin(async move {
            let browser = cookie_token(&request.headers).is_some();
            let token = request
                .headers
                .get("peppy-instance-session")
                .and_then(|value| value.to_str().ok())
                .or_else(|| cookie_token(&request.headers));
            let Some(token) = token else {
                return Err(axum::http::StatusCode::UNAUTHORIZED);
            };
            let row = instance::lookup_session(&self.db, token)
                .await
                .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)?
                .ok_or(axum::http::StatusCode::UNAUTHORIZED)?;
            if browser {
                let origin = request
                    .headers
                    .get("origin")
                    .and_then(|value| value.to_str().ok())
                    .ok_or(axum::http::StatusCode::FORBIDDEN)?;
                if self.origin.as_deref() != Some(origin) {
                    return Err(axum::http::StatusCode::FORBIDDEN);
                }
                let csrf = request
                    .headers
                    .get("x-peppy-csrf-token")
                    .and_then(|value| value.to_str().ok())
                    .ok_or(axum::http::StatusCode::FORBIDDEN)?;
                let expected = row.1;
                if expected.as_deref() != Some(crate::instance::digest(csrf.as_bytes()).as_slice())
                {
                    return Err(axum::http::StatusCode::FORBIDDEN);
                }
            }
            let vault_id = row.0.vault_id;
            Ok(EnrollmentAuthContext {
                vault_id,
                device_id: None,
                role: "owner".into(),
            })
        })
    }
}

use axum::{
    Extension, Json, Router,
    extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade},
    extract::{ConnectInfo, FromRequestParts, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ipnet::IpNet;
use peppy_domain::{DeviceId, VaultId};
use peppy_hosted_api::{DeviceRenameRequest, DeviceRosterDevice, DeviceRosterResponse};
use peppy_hosted_api::{
    PushConfig, PushConfigAdvertisement,
    enrollment::{
        ClaimInstanceRequest, ClaimInstanceResponse, ClientKind, DeploymentMode, EnrollmentDevice,
        EnrollmentRole, InstanceAccount, InstanceInfo, InstanceLoginRequest, InstanceManagement,
        InstanceSession, VaultMaterial,
    },
};
use peppy_protocol::{
    Envelope, EnvelopePurpose, LiveFrameV2, LiveHelloV2, MEMBERSHIP_PROTOCOL_VERSION,
    MembershipBootstrapV1, MembershipControlV1, MembershipDeviceV1, MembershipRoleV1,
    MembershipVersionV1, is_publisher_pin_origin_tag, publisher_pin_origin_tag,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Executor, PgPool, Row};
use std::{
    collections::HashMap,
    convert::Infallible,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use uuid::Uuid;

use crate::{
    config::Config,
    live_ticket_work::{
        ExecutionScope, OperationDeadline, TenantDevice, TicketDbWorkError, TicketDbWorkRegistry,
        TicketWorkflow,
    },
    scope,
    storage::Storage,
};

const TOKEN_BYTES_HEX: usize = 96;
/// Fixed dummy hash checked for unknown usernames so login spends comparable Argon2id
/// time. Its parameters match the libsodium INTERACTIVE limits used for stored admin hashes.
const DUMMY_ADMIN_PASSWORD_HASH: &str =
    "$argon2id$v=19$m=65536,t=2,p=1$c2FsdHNhbHRzYWx0cw$EwM3PQ8nhmqXBdGiYHhvPYGBuA1jw0dz45Etz12Z1TQ";

#[derive(Clone)]
pub(super) struct ApiState {
    pub(super) db: PgPool,
    committed: tokio::sync::broadcast::Sender<(Uuid, i64)>,
    presence_changed: tokio::sync::broadcast::Sender<Uuid>,
    drafts_changed: tokio::sync::broadcast::Sender<Uuid>,
    presence_touches: Arc<std::sync::Mutex<HashMap<(Uuid, Uuid), std::time::Instant>>>,
    storage: Option<Storage>,
    vault_attachment_quota_bytes: i64,
    upload_slots: Arc<tokio::sync::Semaphore>,
    options: Arc<TransportOptions>,
    instance_account_admissions: Arc<tokio::sync::Mutex<admission::LocalAdmissions>>,
    mcp_oauth_admissions: Arc<tokio::sync::Mutex<admission::LocalAdmissions>>,
    instance_password_slots: Arc<tokio::sync::Semaphore>,
    pub(super) instance_events: tokio::sync::broadcast::Sender<()>,
    pub(super) event_stream_slots: Arc<tokio::sync::Semaphore>,
    pub(super) event_stream_sessions: Arc<std::sync::Mutex<HashMap<Vec<u8>, usize>>>,
    policy: Arc<dyn AccessPolicy>,
    push_config: PushConfig,
    row_security: bool,
    rls_enforced: bool,
    instance_origin: Option<url::Url>,
    claim_policy: crate::instance::ClaimPolicy,
    setup_window_started: std::time::Instant,
    trusted_proxy_cidrs: Arc<Vec<IpNet>>,
    live_trusted_origin: Option<url::Origin>,
    live_hub: crate::live::LiveHub,
    live_ticket_work: TicketDbWorkRegistry,
    live_backend: Arc<crate::live_postgres::PgLiveBackend>,
    #[cfg(test)]
    live_backend_override: Option<Arc<dyn crate::live::LiveBackend>>,
    #[cfg(test)]
    live_publish_timeout: Duration,
    #[cfg(test)]
    live_ticket_test_hooks: LiveTicketTestHooks,
    live_readiness: tokio::sync::watch::Receiver<bool>,
    live_rate_limiter: Arc<std::sync::Mutex<crate::live::LiveRateLimiter>>,
    live_upgrade_limiter: Arc<std::sync::Mutex<crate::live::LiveRateLimiter>>,
    live_ticket_http_limiter: Arc<std::sync::Mutex<crate::live::LiveRateLimiter>>,
    connector_login: connectors::login::ConnectorLoginState,
    plugin_releases: plugin_releases::PluginReleaseState,
    pub(super) mcp_worker: Option<McpWorkerClient>,
    pub(super) enrollment_authorization: Arc<dyn EnrollmentAuthorization>,
    pub(super) mcp_consent_origin: Option<String>,
    pub(super) connector_worker: Option<connectors::ConnectorWorkerClient>,
}

#[derive(Clone)]
pub(super) struct McpWorkerClient {
    pub(super) url: url::Url,
    pub(super) token_file: std::path::PathBuf,
    pub(super) client: reqwest::Client,
}
struct PeerAddress(Option<IpAddr>);

const MAX_FORWARDED_HEADER_BYTES: usize = 8192;
const MAX_FORWARDED_HOPS: usize = 16;

impl FromRequestParts<ApiState> for PeerAddress {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &ApiState,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(address)| *address);
        Ok(Self(peer.map(|peer| {
            resolve_client_ip(peer, &parts.headers, &state.trusted_proxy_cidrs)
        })))
    }
}

fn resolve_client_ip(peer: SocketAddr, headers: &HeaderMap, trusted: &[IpNet]) -> IpAddr {
    if !trusted.iter().any(|network| network.contains(&peer.ip())) {
        return peer.ip();
    }
    let forwarded: Vec<_> = headers.get_all("x-forwarded-for").iter().collect();
    if forwarded.len() != 1 {
        return peer.ip();
    }
    let value = forwarded[0].as_bytes();
    if value.len() > MAX_FORWARDED_HEADER_BYTES {
        return peer.ip();
    }
    let hops: Option<Vec<IpAddr>> = std::str::from_utf8(value)
        .ok()
        .and_then(|value| {
            let hops: Vec<_> = value.split(',').map(str::trim).collect();
            (1..=MAX_FORWARDED_HOPS)
                .contains(&hops.len())
                .then_some(hops)
                .filter(|hops| hops.iter().all(|hop| !hop.is_empty()))
        })
        .and_then(|hops| hops.into_iter().map(|hop| hop.parse().ok()).collect());
    let Some(hops) = hops else {
        return peer.ip();
    };
    hops.into_iter()
        .rev()
        .find(|hop| !trusted.iter().any(|network| network.contains(hop)))
        .unwrap_or_else(|| peer.ip())
}

/// Capacity of the in-process commit-hint channel shared by all sockets.
const HINT_CAPACITY: usize = 1024;

/// Builds a storage-less API for tests that do not require attachments.
/// Production startup must use [`crate::ServerBuilder`] so storage is verified.
pub fn router(db: PgPool) -> Router {
    router_with_initialized_storage(db, None)
}

pub(crate) fn router_with_initialized_storage(
    db: PgPool,
    initialized_storage: Option<Storage>,
) -> Router {
    let config = Config::from_env().ok();
    let mut options = TransportOptions::default();
    if let Some(config) = &config {
        options.replay_retention = config.replay_retention;
    }
    let authorization = Arc::new(CommunityEnrollmentAuthorization::with_origin(
        db.clone(),
        config
            .as_ref()
            .and_then(|value| value.public_api_url.as_ref()),
    ));
    let (router, maintenance) = build_router(
        db.clone(),
        config,
        initialized_storage,
        options,
        None,
        PushConfigAdvertisement::default(),
        RouterAuthorization {
            policy: Arc::new(CommunityAccessPolicy),
            enrollment: authorization,
            claim_policy: crate::instance::configured_claim_policy(false)
                .expect("setup token configuration must be valid"),
            row_security: false,
            rls_enforced: false,
        },
    )
    .expect("router helper requires a valid enrollment origin");
    maintenance.start();
    router
}

/// Same as [`router`] with explicit transport timing/retention policy.
pub fn router_with_options(db: PgPool, options: TransportOptions) -> Router {
    let config = Config::from_env().ok();
    let authorization = Arc::new(CommunityEnrollmentAuthorization::with_origin(
        db.clone(),
        config
            .as_ref()
            .and_then(|value| value.public_api_url.as_ref()),
    ));
    let (router, maintenance) = build_router(
        db.clone(),
        config,
        None,
        options,
        None,
        PushConfigAdvertisement::default(),
        RouterAuthorization {
            policy: Arc::new(CommunityAccessPolicy),
            enrollment: authorization,
            claim_policy: crate::instance::configured_claim_policy(false)
                .expect("setup token configuration must be valid"),
            row_security: false,
            rls_enforced: false,
        },
    )
    .expect("router helper requires a valid enrollment origin");
    maintenance.start();
    router
}

/// Testable router variant with an explicit, fixed relay base URL.
pub fn router_with_options_and_relay(
    db: PgPool,
    options: TransportOptions,
    relay_url: url::Url,
) -> Router {
    let (router, maintenance) = build_router(
        db.clone(),
        None,
        None,
        options,
        Some(relay_url),
        PushConfigAdvertisement::default(),
        RouterAuthorization {
            policy: Arc::new(CommunityAccessPolicy),
            enrollment: Arc::new(CommunityEnrollmentAuthorization::new(db.clone())),
            claim_policy: crate::instance::configured_claim_policy(false)
                .expect("setup token configuration must be valid"),
            row_security: false,
            rls_enforced: false,
        },
    )
    .expect("router helper requires a valid enrollment origin");
    maintenance.start();
    router
}

pub(crate) struct RouterAuthorization {
    pub(crate) policy: Arc<dyn AccessPolicy>,
    pub(crate) enrollment: Arc<dyn EnrollmentAuthorization>,
    pub(crate) claim_policy: crate::instance::ClaimPolicy,
    pub(crate) row_security: bool,
    pub(crate) rls_enforced: bool,
}

pub(crate) struct Maintenance {
    pub(crate) db: PgPool,
    committed: tokio::sync::broadcast::Sender<(Uuid, i64)>,
    storage: Option<Storage>,
    options: TransportOptions,
    relay_url: Option<url::Url>,
    mcp_worker: Option<McpWorkerClient>,
    connector_worker: Option<connectors::ConnectorWorkerClient>,
}

impl Maintenance {
    pub(crate) fn start(self) {
        sync::spawn_maintenance(self.db.clone(), &self.committed, self.storage, self.options);
        spawn_instance_maintenance(self.db.clone());
        mcp::spawn_oauth_maintenance(self.db.clone());
        mcp::spawn_cleanup_maintenance(self.db.clone(), self.mcp_worker.clone());
        connectors::spawn_cleanup_maintenance(self.db.clone(), self.connector_worker.clone());
        if let Some(relay_url) = self.relay_url {
            spawn_wake_maintenance(self.db, &self.committed, relay_url);
        }
    }
}

fn spawn_instance_maintenance(db: PgPool) {
    let live_ticket_db = db.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            if let Err(error) = crate::live_ticket_maintenance::reap_live_tickets(
                &live_ticket_db,
                crate::live_ticket_maintenance::LIVE_TICKET_REAP_BATCH,
            )
            .await
            {
                tracing::warn!(
                    kind = database_error_kind(&error),
                    "live ticket retention sweep failed"
                );
            }
        }
    });
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3_600));
        loop {
            interval.tick().await;
            let result = sqlx::query(
                "DELETE FROM vault_requests WHERE (state IN ('denied', 'completed') OR (state IN ('pending', 'approved') AND expires_at < now())) AND created_at < now() - interval '30 days'",
            )
            .execute(&db)
            .await;
            if let Err(error) = result {
                tracing::warn!(%error, "instance request retention sweep failed");
            }
            let result = sqlx::query(
                "DELETE FROM vault_invites WHERE (state IN ('revoked', 'used') OR (state = 'active' AND expires_at < now())) AND created_at < now() - interval '30 days'",
            )
            .execute(&db)
            .await;
            if let Err(error) = result {
                tracing::warn!(%error, "instance invite retention sweep failed");
            }
            let result = sqlx::query(
                "DELETE FROM instance_admission_windows WHERE ctid IN (SELECT ctid FROM instance_admission_windows WHERE window_started < date_trunc('minute', now()) - interval '2 hours' ORDER BY window_started LIMIT 1000 FOR UPDATE SKIP LOCKED)",
            )
            .execute(&db)
            .await;
            if let Err(error) = result {
                tracing::warn!(%error, "instance admission retention sweep failed");
            }
            let result = crate::enrollment::computers::cleanup_expired_enrollments(&db).await;
            if let Err(error) = result {
                tracing::warn!(%error, "computer enrollment retention sweep failed");
            }
        }
    });
}

pub(crate) fn build_router(
    db: PgPool,
    config: Option<Config>,
    initialized_storage: Option<Storage>,
    options: TransportOptions,
    explicit_relay_url: Option<url::Url>,
    push_advertisement: PushConfigAdvertisement,
    authorization: RouterAuthorization,
) -> Result<(Router, Maintenance), &'static str> {
    build_router_with_live_backend(
        db,
        RouterBuildOptions {
            config,
            initialized_storage,
            transport: options,
            explicit_relay_url,
            push_advertisement,
        },
        authorization,
        #[cfg(test)]
        None,
    )
}

struct RouterBuildOptions {
    config: Option<Config>,
    initialized_storage: Option<Storage>,
    transport: TransportOptions,
    explicit_relay_url: Option<url::Url>,
    push_advertisement: PushConfigAdvertisement,
}

#[cfg(test)]
struct LiveBackendOverride {
    backend: Arc<dyn crate::live::LiveBackend>,
    readiness: tokio::sync::watch::Receiver<bool>,
    publish_timeout: Duration,
    hub_observer: Option<Arc<std::sync::Mutex<Option<crate::live::LiveHub>>>>,
    state_observer: Option<Arc<std::sync::Mutex<Option<ApiState>>>>,
    ticket_hooks: LiveTicketTestHooks,
}

fn build_router_with_live_backend(
    db: PgPool,
    build: RouterBuildOptions,
    authorization: RouterAuthorization,
    #[cfg(test)] live_override: Option<LiveBackendOverride>,
) -> Result<(Router, Maintenance), &'static str> {
    let RouterBuildOptions {
        config,
        initialized_storage,
        transport: options,
        explicit_relay_url,
        push_advertisement,
    } = build;
    let RouterAuthorization {
        policy,
        enrollment: enrollment_authorization,
        claim_policy,
        row_security,
        rls_enforced,
    } = authorization;
    let (committed, _) = tokio::sync::broadcast::channel(HINT_CAPACITY);
    let (presence_changed, _) = tokio::sync::broadcast::channel(HINT_CAPACITY);
    let (drafts_changed, _) = tokio::sync::broadcast::channel(HINT_CAPACITY);
    let storage = initialized_storage;
    let relay_url =
        explicit_relay_url.or_else(|| config.as_ref().and_then(|config| config.relay_url.clone()));
    let invitation_origin = config
        .as_ref()
        .and_then(|config| config.public_api_url.as_ref())
        .map(|origin| origin.origin().ascii_serialization());
    let vault_attachment_quota_bytes = config
        .as_ref()
        .map(|config| config.vault_attachment_quota_bytes)
        .unwrap_or(512 * 1024 * 1024);
    let trusted_proxy_cidrs = config
        .as_ref()
        .map(|config| config.trusted_proxy_cidrs.clone())
        .unwrap_or_default();
    let live_trusted_origin = config
        .as_ref()
        .and_then(|config| config.web_live_trusted_origin.clone());
    let mcp_worker = config
        .as_ref()
        .and_then(|config| {
            config
                .mcp_worker_url
                .clone()
                .zip(config.mcp_worker_token_file.clone())
        })
        .map(|(url, token_file)| McpWorkerClient {
            url,
            token_file,
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(5))
                .build()
                .expect("fixed worker client configuration is valid"),
        });
    let connector_worker = match config.as_ref() {
        Some(config) => connectors::ConnectorWorkerClient::from_config(config)
            .map_err(|_| "connector worker configuration is invalid")?,
        None => None,
    };
    let mcp_consent_origin = config.as_ref().and_then(|config| {
        let api = config.public_api_url.as_ref()?;
        let web = config.web_client.as_ref()?;
        let api_host = api.host_str()?;
        let host = web.host.trim_end_matches('.');
        if web.serves_all_hosts() || host.eq_ignore_ascii_case(api_host) {
            let mut origin = api.clone();
            origin.set_host(Some(host)).ok()?;
            Some(origin.origin().ascii_serialization())
        } else {
            Some(format!("{}://{}", api.scheme(), host))
        }
    });
    let push_config_response = push_advertisement
        .response()
        .expect("router requires a validated push configuration");
    let live_hub = crate::live::LiveHub::new();
    let live_backend = Arc::new(crate::live_postgres::PgLiveBackend::new(
        db.clone(),
        live_hub.clone(),
    ));
    let live_readiness = live_backend.subscribe_readiness();
    #[cfg(test)]
    let (
        live_backend_override,
        live_readiness,
        live_publish_timeout,
        live_ticket_test_hooks,
        live_state_observer,
    ) = match live_override {
        Some(live_override) => {
            if let Some(hub_observer) = live_override.hub_observer {
                *hub_observer
                    .lock()
                    .expect("live hub observer lock poisoned") = Some(live_hub.clone());
            }
            (
                Some(live_override.backend),
                live_override.readiness,
                live_override.publish_timeout,
                live_override.ticket_hooks,
                live_override.state_observer,
            )
        }
        None => (
            None,
            live_readiness,
            LIVE_PUBLISH_TIMEOUT,
            LiveTicketTestHooks::default(),
            None,
        ),
    };
    let router = Router::new()
        .route("/v1/vault", get(vault_header))
        .route("/v1/devices/{device_id}/revoke", post(revoke_device))
        .route("/v1/devices/{device_id}/name", put(rename_device))
        .route("/v1/devices/self/push-config", get(push_config))
        .route(
            "/v1/devices/self/retention-capability",
            put(attachments::set_retention_capability),
        )
        .route(
            "/v1/devices/self/wake-route",
            put(register_wake_route).delete(revoke_wake_route),
        )
        .route("/v1/devices", get(devices))
        .merge(mcp::routes())
        .merge(connectors::routes())
        .merge(plugin_releases::routes())
        .route(
            "/v1/capabilities",
            get(capabilities).post(update_capabilities),
        )
        .route("/v1/events", post(ingest))
        .route("/v1/publisher-pins", post(ingest_publisher_pin))
        .route(
            "/v1/compaction/capability",
            post(register_compaction_capability),
        )
        .route("/v1/commands", post(ingest))
        .route("/v1/events", get(sync::events))
        .route("/v1/snapshot", get(sync::snapshot_start))
        .route("/v1/snapshot/records", get(sync::snapshot_records))
        .route("/v1/snapshot/manifest", get(sync::snapshot_manifest))
        .route("/v1/commands/pending", get(sync::pending_commands))
        .route("/v1/drafts", get(drafts::list))
        .route(
            "/v1/drafts/{draft_id}/revisions/{revision_id}",
            put(drafts::put),
        )
        .route("/v1/drafts/{draft_id}/send", post(drafts::send))
        .route("/v1/drafts/{draft_id}/discard", post(drafts::discard))
        .route(
            "/v1/vault/key-profiles",
            get(key_profiles::list).post(key_profiles::register),
        )
        .route(
            "/v1/vault/key-profiles/{key_epoch}/activate",
            post(key_profiles::activate),
        )
        .route(
            "/v1/vault/identity",
            get(vault_identity::get).post(vault_identity::establish),
        )
        .route("/v1/vault", delete(delete_vault))
        .route("/v1/commands/{command_id}/receipts", post(receipt))
        .route(
            "/v1/attachments/reserve",
            post(attachments::reserve_attachment),
        )
        .route("/v1/attachments/usage", get(attachments::attachment_usage))
        .route(
            peppy_hosted_api::attachments::routes::DEVICE_ATTACHMENT_STORAGE_STATUS,
            get(attachments::device_attachment_storage_status),
        )
        .route(
            peppy_hosted_api::account_access::routes::DEVICE_ACCOUNT_ACCESS,
            get(account_access::device_account_access),
        )
        .route(
            peppy_hosted_api::diagnostics::GRANT_ROUTE,
            post(diagnostics_grant::device_diagnostics_grant)
                .layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/v1/attachments/{attachment_id}/upload",
            put(attachments::upload_attachment),
        )
        .route(
            "/v1/attachments/{attachment_id}/finalize",
            post(attachments::finalize_attachment),
        )
        .route(
            "/v1/attachments/{attachment_id}/retention-uses",
            post(attachments::register_retention_use),
        )
        .route(
            "/v1/attachments/{attachment_id}/retention-uses/{use_id}/release",
            post(attachments::release_retention_use),
        )
        .route(
            "/v1/attachments/{attachment_id}",
            get(attachments::download_attachment).delete(attachments::release_attachment),
        )
        .route(
            "/v1/attachments/{attachment_id}/references",
            post(attachments::register_attachment_references),
        )
        .route(
            "/v1/attachments/{attachment_id}/public-copies",
            post(attachments::create_public_copy),
        )
        .route(
            "/v1/public-copies/{share_id}/revoke",
            post(attachments::revoke_public_copy),
        )
        .route(
            "/file/mms-usercontent/{token}/{safe_name}",
            get(attachments::download_public_copy),
        )
        .route("/v1/ws", get(websocket))
        .route(
            "/v1/live/tickets",
            post(issue_live_ticket).delete(close_live_ticket_session),
        )
        .route("/v1/live", get(live_websocket));
    let router = if row_security {
        router
    } else {
        router.merge(instance::routes())
    };
    let state = ApiState {
        db: db.clone(),
        committed: committed.clone(),
        presence_changed,
        drafts_changed,
        presence_touches: Arc::new(std::sync::Mutex::new(HashMap::new())),
        storage: storage.clone(),
        vault_attachment_quota_bytes,
        upload_slots: Arc::new(tokio::sync::Semaphore::new(4)),
        options: Arc::new(options.clone()),
        instance_account_admissions: Arc::new(tokio::sync::Mutex::new(
            admission::LocalAdmissions::new(),
        )),
        mcp_oauth_admissions: Arc::new(tokio::sync::Mutex::new(admission::LocalAdmissions::new())),
        instance_password_slots: Arc::new(tokio::sync::Semaphore::new(2)),
        instance_events: tokio::sync::broadcast::channel(64).0,
        event_stream_slots: Arc::new(tokio::sync::Semaphore::new(32)),
        event_stream_sessions: Arc::new(std::sync::Mutex::new(HashMap::new())),
        policy: policy.clone(),
        push_config: push_config_response,
        row_security,
        rls_enforced,
        instance_origin: config
            .as_ref()
            .and_then(|config| config.public_api_url.clone()),
        claim_policy,
        setup_window_started: std::time::Instant::now(),
        trusted_proxy_cidrs: Arc::new(trusted_proxy_cidrs.clone()),
        live_trusted_origin,
        live_hub,
        live_ticket_work: TicketDbWorkRegistry::new(),
        live_backend,
        #[cfg(test)]
        live_backend_override,
        #[cfg(test)]
        live_publish_timeout,
        #[cfg(test)]
        live_ticket_test_hooks,
        live_readiness,
        live_rate_limiter: Arc::new(std::sync::Mutex::new(
            crate::live::LiveRateLimiter::default(),
        )),
        live_upgrade_limiter: Arc::new(std::sync::Mutex::new(
            crate::live::LiveRateLimiter::with_limit(crate::live::LIVE_UPGRADE_RATE_LIMIT),
        )),
        live_ticket_http_limiter: Arc::new(std::sync::Mutex::new(
            crate::live::LiveRateLimiter::with_limit(30),
        )),
        connector_login: connectors::login::ConnectorLoginState::new(),
        plugin_releases: plugin_releases::PluginReleaseState::new(),
        mcp_worker: mcp_worker.clone(),
        enrollment_authorization: enrollment_authorization.clone(),
        mcp_consent_origin,
        connector_worker: connector_worker.clone(),
    };
    #[cfg(test)]
    if let Some(observer) = live_state_observer {
        *observer.lock().expect("live state observer lock poisoned") = Some(state.clone());
    }
    let router = router.with_state(state);
    let manual_state = invitation_origin
        .as_ref()
        .map(|origin| {
            crate::enrollment::manual::EnrollmentRouterState::new(
                db.clone(),
                enrollment_authorization.clone(),
                row_security,
                origin.clone(),
            )
            .map_err(|_| "PUBLIC_API_URL produced an invalid manual-enrollment origin")
            .map(|state| state.with_rls_enforced(rls_enforced))
            .map(|state| state.with_trusted_proxy_cidrs(trusted_proxy_cidrs.clone()))
        })
        .transpose()?;
    let router = match manual_state {
        Some(state) => router.merge(crate::enrollment::manual::router(state)),
        None => router,
    };
    let promotion_state = invitation_origin
        .as_ref()
        .map(|origin| {
            crate::enrollment::promote::PromotionRouterState::new(
                db.clone(),
                policy.clone(),
                enrollment_authorization.clone(),
                row_security,
                rls_enforced,
                origin.clone(),
                trusted_proxy_cidrs.clone(),
            )
        })
        .transpose()?;
    let router = match promotion_state {
        Some(state) => router.merge(crate::enrollment::promote::router(state)),
        None => router,
    };
    let invitation_state = invitation_origin
        .map(|origin| {
            crate::enrollment::invitations::InvitationRouterState::new(
                db.clone(),
                enrollment_authorization.clone(),
                row_security,
                origin,
            )
            .map(|state| state.with_rls_enforced(rls_enforced))
            .map(|state| state.with_trusted_proxy_cidrs(trusted_proxy_cidrs.clone()))
            .map_err(|_| "PUBLIC_API_URL produced an invalid phone-enrollment origin")
        })
        .transpose()?;
    let router = match invitation_state {
        Some(state) => router.merge(crate::enrollment::invitations::router(state)),
        None => router,
    };
    let computer_enrollment_state = config
        .as_ref()
        .and_then(|config| config.public_api_url.as_ref())
        .map(|origin| origin.origin().ascii_serialization())
        .map(|origin| {
            crate::enrollment::computers::ComputerEnrollmentRouterState::new(
                db.clone(),
                enrollment_authorization.clone(),
                row_security,
                origin,
            )
            .map(|state| state.with_rls_enforced(rls_enforced))
            .map(|state| state.with_trusted_proxy_cidrs(trusted_proxy_cidrs.clone()))
            .map_err(|_| "PUBLIC_API_URL produced an invalid computer-enrollment origin")
        })
        .transpose()?;
    let router = match computer_enrollment_state {
        Some(state) => router.merge(crate::enrollment::computers::router(state)),
        None => router,
    };
    Ok((
        router,
        Maintenance {
            db,
            committed,
            storage,
            options,
            relay_url,
            mcp_worker: mcp_worker.clone(),
            connector_worker,
        },
    ))
}

#[derive(Debug)]
pub(super) struct ApiError(pub(super) StatusCode, pub(super) &'static str);
// Preserve the tuple interface while carrying this typed SQLx cause to IntoResponse.
const POOL_TIMEOUT_CODE: &str = "__internal_pool_timeout";

impl ApiError {
    fn code(&self) -> &'static str {
        if self.1 == POOL_TIMEOUT_CODE {
            "database_unavailable"
        } else {
            self.1
        }
    }
}

#[cfg(test)]
mod pool_timeout_response_tests {
    use super::*;

    #[tokio::test]
    async fn pool_timeout_response_preserves_wire_code_and_marks_reason() {
        let response = database_unavailable(&sqlx::Error::PoolTimedOut, "test").into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.extensions().get::<peppy_apm::FailureReason>(),
            Some(&peppy_apm::FailureReason::PoolTimedOut)
        );
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            json!({"code": "database_unavailable"})
        );
        let _recovered = database_unavailable(&sqlx::Error::PoolTimedOut, "recovered");
        let other = database_unavailable(&sqlx::Error::PoolClosed, "test").into_response();
        assert!(
            other
                .extensions()
                .get::<peppy_apm::FailureReason>()
                .is_none()
        );
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        let mut response = (self.0, Json(json!({"code":self.code()}))).into_response();
        if self.1 == POOL_TIMEOUT_CODE {
            response
                .extensions_mut()
                .insert(peppy_apm::FailureReason::PoolTimedOut);
        }
        response
    }
}
pub(super) type ApiResult<T> = Result<T, ApiError>;

pub(super) async fn instance_info(State(state): State<ApiState>) -> ApiResult<Json<InstanceInfo>> {
    let claimed: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM vault_owners WHERE is_admin)")
            .fetch_one(&state.db)
            .await
            .map_err(|error| database_unavailable(&error, "instance_info"))?;
    Ok(Json(InstanceInfo {
        mode: DeploymentMode::Community,
        claimed,
        setup_required: !claimed && state.claim_policy.requires_setup_token(),
        password_auth: claimed,
        qr_pairing: claimed,
        shared_secret_pairing: claimed,
    }))
}

fn decode_hex_digest(value: &str) -> Result<[u8; 32], ApiError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_credential_digest",
        ));
    }
    hex::decode(value)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_credential_digest",
        ))
}

fn decode_b64url<const N: usize>(value: &str, code: &'static str) -> Result<[u8; N], ApiError> {
    URL_SAFE_NO_PAD
        .decode(value)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(ApiError(StatusCode::UNPROCESSABLE_ENTITY, code))
}

pub(super) fn validate_proposed_device(
    device: &peppy_hosted_api::enrollment::ProposedDevice,
) -> Result<[u8; 32], ApiError> {
    crate::enrollment::validate_device_name(&device.name)
        .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid_device_name"))?;
    decode_b64url(&device.signing_public_key, "invalid_signing_public_key")
}

pub(super) fn validate_claim_material(
    request: &ClaimInstanceRequest,
) -> Result<([u8; 32], [u8; 32]), ApiError> {
    let profile_vault = validate_profile(
        &request.material.profile,
        &request.material.fingerprint,
        request.material.key_epoch,
    )
    .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid_vault_material"))?;
    if profile_vault.is_nil() || request.device.device_id.is_nil() {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_vault_material",
        ));
    }
    let header = URL_SAFE_NO_PAD
        .decode(&request.material.check_header)
        .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid_vault_material"))?;
    if header.is_empty() || header.len() > 1_048_576 {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_vault_material",
        ));
    }
    Ok((
        decode_b64url(
            &request.material.admission_public_key,
            "invalid_admission_public_key",
        )?,
        decode_hex_digest(&request.credential_digest)?,
    ))
}

/// Admission public key, credential digest and check header, in that order.
type OwnerMaterial = ([u8; 32], [u8; 32], Vec<u8>);

pub(super) fn validate_owner_material(
    material: &VaultMaterial,
    credential_digest: &str,
) -> Result<OwnerMaterial, ApiError> {
    validate_profile(&material.profile, &material.fingerprint, material.key_epoch)
        .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid_vault_material"))?;
    let check_header = URL_SAFE_NO_PAD
        .decode(&material.check_header)
        .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid_vault_material"))?;
    if check_header.is_empty() || check_header.len() > 1_048_576 {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_vault_material",
        ));
    }
    Ok((
        decode_b64url(
            &material.admission_public_key,
            "invalid_admission_public_key",
        )?,
        decode_hex_digest(credential_digest)?,
        check_header,
    ))
}

pub(super) async fn create_instance_session(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    client: ClientKind,
    vault_id: Uuid,
) -> ApiResult<InstanceSession> {
    let session_token = crate::instance::random_token()
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "session_unavailable"))?;
    let csrf_token = matches!(client, ClientKind::Browser)
        .then(|| crate::instance::browser_csrf_token(&session_token));
    sqlx::query("INSERT INTO instance_sessions(token_digest, csrf_digest, vault_id, expires_at) VALUES($1, $2, $3, now() + interval '12 hours')")
        .bind(crate::instance::digest(session_token.as_bytes()).as_slice())
        .bind(csrf_token.as_ref().map(|token| crate::instance::digest(token.as_bytes()).to_vec()))
        .bind(vault_id)
        .execute(&mut **transaction)
        .await
        .map_err(|error| database_unavailable(&error, "instance_session_create"))?;
    Ok(InstanceSession {
        session_token: Some(session_token),
        csrf_token,
        expires_in_seconds: 43_200,
    })
}

pub(super) async fn hash_admin_password(
    slots: Arc<tokio::sync::Semaphore>,
    password: String,
) -> ApiResult<String> {
    let _permit = slots
        .acquire_owned()
        .await
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "password_hash_failed"))?;
    tokio::task::spawn_blocking(move || crate::instance::password_hash(&password))
        .await
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "password_hash_failed"))?
        .map_err(|code| ApiError(StatusCode::SERVICE_UNAVAILABLE, code))
}

pub(super) async fn password_matches_admin(
    slots: Arc<tokio::sync::Semaphore>,
    hash: String,
    password: String,
) -> ApiResult<bool> {
    let _permit = slots
        .acquire_owned()
        .await
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "password_verify_failed"))?;
    tokio::task::spawn_blocking(move || crate::instance::password_matches(&hash, &password))
        .await
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "password_verify_failed"))
}

pub(super) fn instance_origin_matches(state: &ApiState, headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get("origin").and_then(|value| value.to_str().ok()) else {
        return false;
    };
    if let Some(expected) = &state.instance_origin {
        return origin == expected.origin().ascii_serialization();
    }
    let Ok(origin) = origin.parse::<url::Url>() else {
        return false;
    };
    let host = headers.get("host").and_then(|value| value.to_str().ok());
    let authority = origin.host_str().map(|hostname| match origin.port() {
        Some(port) => format!("{hostname}:{port}"),
        None => hostname.to_owned(),
    });
    matches!(origin.scheme(), "http" | "https")
        && origin
            .host_str()
            .is_some_and(|host| matches!(host, "localhost" | "127.0.0.1" | "[::1]"))
        && host
            .zip(authority.as_deref())
            .is_some_and(|(host, authority)| host == authority)
}

const INSTANCE_SESSION_COOKIE: &str = "__Host-Peppy-Instance-Session";
const LEGACY_INSTANCE_SESSION_COOKIE: &str = "Peppy-Instance-Session";

fn cookie_token(headers: &HeaderMap) -> Option<&str> {
    let cookies = headers.get("cookie")?.to_str().ok()?;
    cookies
        .split(';')
        .find_map(|part| part.trim().strip_prefix("__Host-Peppy-Instance-Session="))
        .or_else(|| {
            cookies
                .split(';')
                .find_map(|part| part.trim().strip_prefix("Peppy-Instance-Session="))
        })
}

fn instance_session_cookie(token: &str, max_age: u32) -> Result<HeaderValue, ApiError> {
    HeaderValue::from_str(&format!(
        "{INSTANCE_SESSION_COOKIE}={token}; Path=/; Max-Age={max_age}; Secure; HttpOnly; SameSite=Strict"
    ))
    .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "session_unavailable"))
}

fn clear_instance_session_cookie(name: &str) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{name}=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict"
    ))
    .expect("fixed cookie name is valid")
}

pub(super) fn instance_session_token(headers: &HeaderMap) -> Option<(&str, bool)> {
    cookie_token(headers)
        .map(|token| (token, true))
        .or_else(|| {
            headers
                .get("peppy-instance-session")
                .and_then(|value| value.to_str().ok())
                .map(|token| (token, false))
        })
}

pub(super) fn instance_session_response(
    mut session: InstanceSession,
    client: ClientKind,
) -> ApiResult<Response> {
    if !matches!(client, ClientKind::Browser) {
        return Ok(Json(session).into_response());
    }
    let session_token = session.session_token.as_deref().ok_or(ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "session_unavailable",
    ))?;
    let cookie = instance_session_cookie(session_token, session.expires_in_seconds)?;
    session.session_token = None;
    let mut response = Json(session).into_response();
    response.headers_mut().insert("set-cookie", cookie);
    Ok(response)
}

pub(super) fn instance_claim_response(
    vault_id: Uuid,
    device_id: Uuid,
    replayed: bool,
    mut session: InstanceSession,
    client: ClientKind,
) -> ApiResult<Response> {
    if !matches!(client, ClientKind::Browser) {
        return Ok(Json(ClaimInstanceResponse {
            vault_id,
            device_id,
            replayed,
            session,
        })
        .into_response());
    }
    let session_token = session.session_token.as_deref().ok_or(ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "session_unavailable",
    ))?;
    let cookie = instance_session_cookie(session_token, session.expires_in_seconds)?;
    session.session_token = None;
    let mut response = Json(ClaimInstanceResponse {
        vault_id,
        device_id,
        replayed,
        session,
    })
    .into_response();
    response.headers_mut().insert("set-cookie", cookie);
    Ok(response)
}

async fn replay_existing_instance_claim(
    state: &ApiState,
    transaction: sqlx::Transaction<'_, sqlx::Postgres>,
    existing: sqlx::postgres::PgRow,
    request: &ClaimInstanceRequest,
    request_digest: [u8; 32],
    peer: Option<IpAddr>,
) -> ApiResult<Response> {
    let operation_id: Uuid = existing.get("operation_id");
    let previous_digest: Vec<u8> = existing.get("request_digest");
    if operation_id != request.operation_id || previous_digest.as_slice() != request_digest {
        return Err(ApiError(StatusCode::CONFLICT, "instance_already_claimed"));
    }
    // Do not retain the owner lock while durable admission obtains a pooled
    // connection. Under replay load that otherwise exhausts the pool.
    drop(transaction);
    instance_account_admission(
        state,
        peer,
        admission::AdmissionOperation::ClaimReplay,
        "instance_claim_replay_limited",
    )
    .await?;
    let mut transaction = state
        .db
        .begin()
        .await
        .map_err(|error| database_unavailable(&error, "instance_claim_replay_begin"))?;
    let password_hash: String = existing.get("password_hash");
    if !password_matches_admin(
        state.instance_password_slots.clone(),
        password_hash,
        request.admin_password.clone(),
    )
    .await?
    {
        return Err(ApiError(StatusCode::CONFLICT, "instance_already_claimed"));
    }
    let session = create_instance_session(
        &mut transaction,
        request.device.kind,
        existing.get("vault_id"),
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| database_unavailable(&error, "instance_claim_replay"))?;
    instance_claim_response(
        existing.get("vault_id"),
        request.device.device_id,
        true,
        session,
        request.device.kind,
    )
}

async fn claim_instance(
    State(state): State<ApiState>,
    PeerAddress(peer): PeerAddress,
    headers: HeaderMap,
    Json(request): Json<ClaimInstanceRequest>,
) -> ApiResult<Response> {
    if matches!(request.device.kind, ClientKind::Browser)
        && !instance_origin_matches(&state, &headers)
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "invalid_origin"));
    }
    let request_digest = instance::request_digest(&request, &["admin_password", "setup_token"])?;
    let mut replay_transaction = state
        .db
        .begin()
        .await
        .map_err(|error| database_unavailable(&error, "instance_claim_begin"))?;
    if let Some(existing) = sqlx::query("SELECT vault_id, operation_id, request_digest, password_hash FROM vault_owners WHERE is_admin FOR UPDATE")
        .fetch_optional(&mut *replay_transaction).await.map_err(|error| database_unavailable(&error, "instance_claim_lookup"))?
    {
        return replay_existing_instance_claim(
            &state,
            replay_transaction,
            existing,
            &request,
            request_digest,
            peer,
        )
        .await;
    }
    drop(replay_transaction);

    // Fresh claims consume a bounded admission before token validation or expensive
    // material/password work. Replays intentionally retain their separate path.
    instance_account_admission(
        &state,
        peer,
        admission::AdmissionOperation::Claim,
        "instance_claim_limited",
    )
    .await?;
    if !fresh_claim_is_authorized(
        state.claim_policy,
        state.setup_window_started,
        std::time::Instant::now(),
        &request.setup_token,
    ) {
        return Err(claim_policy_error(state.claim_policy, &request.setup_token));
    }
    let username = instance::normalize_claim_username(&request.username)?;
    let (admission_public_key, credential_digest) = validate_claim_material(&request)?;
    let signing_public_key = validate_proposed_device(&request.device)?;
    crate::instance::validate_password(&request.admin_password)
        .map_err(|code| ApiError(StatusCode::UNPROCESSABLE_ENTITY, code))?;
    let vault_id = validate_profile(
        &request.material.profile,
        &request.material.fingerprint,
        request.material.key_epoch,
    )
    .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid_vault_material"))?;
    let mut transaction = state
        .db
        .begin()
        .await
        .map_err(|error| database_unavailable(&error, "instance_claim_begin"))?;
    if let Some(existing) = sqlx::query("SELECT vault_id, operation_id, request_digest, password_hash FROM vault_owners WHERE is_admin FOR UPDATE")
        .fetch_optional(&mut *transaction).await.map_err(|error| database_unavailable(&error, "instance_claim_lookup"))?
    {
        return replay_existing_instance_claim(
            &state,
            transaction,
            existing,
            &request,
            request_digest,
            peer,
        )
        .await;
    }
    if !fresh_claim_is_authorized(
        state.claim_policy,
        state.setup_window_started,
        std::time::Instant::now(),
        &request.setup_token,
    ) {
        return Err(claim_policy_error(state.claim_policy, &request.setup_token));
    }
    let password_hash = hash_admin_password(
        state.instance_password_slots.clone(),
        request.admin_password.clone(),
    )
    .await?;
    crate::api::bootstrap_owner(
        &mut transaction,
        OwnerBootstrap {
            vault_id,
            device_id: request.device.device_id,
            public_key_profile: request.material.profile.clone(),
            encrypted_vault_check_header: URL_SAFE_NO_PAD
                .decode(&request.material.check_header)
                .expect("validated"),
            profile_fingerprint: request.material.fingerprint.clone(),
            key_epoch: request.material.key_epoch,
            credential_digest,
        },
    )
    .await
    .map_err(|_| ApiError(StatusCode::CONFLICT, "instance_already_claimed"))?;
    crate::enrollment::register_owner_enrollment_metadata(
        &mut transaction,
        vault_id,
        request.device.device_id,
        request.material.key_epoch,
        crate::enrollment::OwnerEnrollmentMetadata {
            admission_public_key,
            signing_public_key,
            client_kind: request.device.kind,
            device_name: request.device.name.clone(),
        },
    )
    .await
    .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid_owner_metadata"))?;
    sqlx::query("INSERT INTO vault_owners(vault_id, username, password_hash, is_admin, operation_id, request_digest) VALUES($1, $2, $3, TRUE, $4, $5)")
        .bind(vault_id).bind(username).bind(password_hash).bind(request.operation_id).bind(request_digest.as_slice())
        .execute(&mut *transaction).await.map_err(|error| unique_conflict(error, "instance_already_claimed", "instance_claim_insert"))?;
    let session = create_instance_session(&mut transaction, request.device.kind, vault_id).await?;
    transaction
        .commit()
        .await
        .map_err(|error| database_unavailable(&error, "instance_claim_commit"))?;
    instance_claim_response(
        vault_id,
        request.device.device_id,
        false,
        session,
        request.device.kind,
    )
}

async fn instance_login(
    State(state): State<ApiState>,
    PeerAddress(peer): PeerAddress,
    headers: HeaderMap,
    Json(request): Json<InstanceLoginRequest>,
) -> ApiResult<Response> {
    if matches!(request.client, ClientKind::Browser) && !instance_origin_matches(&state, &headers) {
        return Err(ApiError(StatusCode::FORBIDDEN, "invalid_origin"));
    }
    instance_account_admission(
        &state,
        peer,
        admission::AdmissionOperation::Login,
        "instance_login_limited",
    )
    .await?;
    crate::instance::validate_password(&request.admin_password)
        .map_err(|code| ApiError(StatusCode::UNAUTHORIZED, code))?;
    let mut transaction = state
        .db
        .begin()
        .await
        .map_err(|error| database_unavailable(&error, "instance_login_begin"))?;
    let owner = if request.username.trim().is_empty() {
        sqlx::query("SELECT vault_id, password_hash FROM vault_owners WHERE is_admin")
            .fetch_optional(&mut *transaction)
            .await
    } else {
        let username = instance::normalize_username(&request.username)?;
        sqlx::query("SELECT vault_id, password_hash FROM vault_owners WHERE username=$1")
            .bind(username)
            .fetch_optional(&mut *transaction)
            .await
    }
    .map_err(|error| database_unavailable(&error, "instance_login_lookup"))?;
    let (vault_id, password_hash) = owner
        .map(|row| (Some(row.get("vault_id")), row.get("password_hash")))
        .unwrap_or((None, DUMMY_ADMIN_PASSWORD_HASH.into()));
    if !password_matches_admin(
        state.instance_password_slots.clone(),
        password_hash,
        request.admin_password,
    )
    .await?
    {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "invalid_admin_password"));
    }
    let Some(vault_id) = vault_id else {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "invalid_admin_password"));
    };
    let session = create_instance_session(&mut transaction, request.client, vault_id).await?;
    transaction
        .commit()
        .await
        .map_err(|error| database_unavailable(&error, "instance_login_commit"))?;
    instance_session_response(session, request.client)
}

pub(super) async fn instance_logout(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    instance::require_session(&state, &headers, true).await?;
    let (token, browser) = instance_session_token(&headers)
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_session"))?;
    sqlx::query("UPDATE instance_sessions SET revoked_at = now() WHERE token_digest = $1 AND revoked_at IS NULL")
        .bind(crate::instance::digest(token.as_bytes()).as_slice()).execute(&state.db).await
        .map_err(|error| database_unavailable(&error, "instance_logout"))?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    if browser {
        response.headers_mut().append(
            "set-cookie",
            clear_instance_session_cookie(INSTANCE_SESSION_COOKIE),
        );
        response.headers_mut().append(
            "set-cookie",
            clear_instance_session_cookie(LEGACY_INSTANCE_SESSION_COOKIE),
        );
    }
    Ok(response)
}

fn enrollment_role(role: String) -> Result<EnrollmentRole, ApiError> {
    match role.as_str() {
        "owner" => Ok(EnrollmentRole::Owner),
        "device" => Ok(EnrollmentRole::Device),
        "gateway" => Ok(EnrollmentRole::Gateway),
        _ => Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "invalid_device_role",
        )),
    }
}

fn client_kind(kind: String) -> Result<ClientKind, ApiError> {
    match kind.as_str() {
        "browser" => Ok(ClientKind::Browser),
        "desktop" => Ok(ClientKind::Desktop),
        "android" => Ok(ClientKind::Android),
        "ios" => Ok(ClientKind::Ios),
        _ => Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "invalid_device_kind",
        )),
    }
}

async fn instance_devices(db: &PgPool, vault_id: Uuid) -> ApiResult<Vec<EnrollmentDevice>> {
    let mut tx = scope::begin(db, vault_id)
        .await
        .map_err(|error| database_unavailable(&error, "instance_devices_begin"))?;
    let rows = sqlx::query("SELECT d.device_id, COALESCE(d.name, 'Unnamed device') name, COALESCE(d.kind, 'desktop') kind, d.role, d.revoked_at IS NOT NULL revoked, EXISTS(SELECT 1 FROM device_wake_routes routes WHERE routes.vault_id=d.vault_id AND routes.device_id=d.device_id AND routes.revoked_at IS NULL) gateway_online FROM devices d WHERE d.vault_id=$1 ORDER BY d.created_at")
        .bind(vault_id).fetch_all(&mut *tx).await
        .map_err(|error| database_unavailable(&error, "instance_devices"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "instance_devices_commit"))?;
    let presence_by_device = crate::presence::lookup_many_best_effort(
        db,
        vault_id,
        &rows
            .iter()
            .map(|row| (row.get("device_id"), row.get("revoked")))
            .collect::<Vec<_>>(),
    )
    .await;
    let mut devices = Vec::with_capacity(rows.len());
    for row in rows {
        let device_id = row.get("device_id");
        let revoked = row.get("revoked");
        let presence = presence_by_device.get(&device_id).cloned();
        let gateway_online = row.get("gateway_online");
        devices.push(EnrollmentDevice {
            device_id,
            name: row.get("name"),
            kind: client_kind(row.get("kind"))?,
            role: enrollment_role(row.get("role"))?,
            revoked,
            // This legacy field intentionally describes wake registration only.
            gateway_online,
            presence,
            wake_route: gateway_online,
        });
    }
    Ok(devices)
}

pub(super) async fn instance_account(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> ApiResult<Json<InstanceAccount>> {
    let vault_id = instance::require_session(&state, &headers, false)
        .await?
        .vault_id;
    let mut tx = scope::begin(&state.db, vault_id)
        .await
        .map_err(|error| database_unavailable(&error, "instance_account_begin"))?;
    let row = sqlx::query("SELECT v.public_key_profile, v.encrypted_vault_check_header, v.profile_fingerprint, v.key_epoch, keys.admission_public_key FROM vaults v JOIN vault_admission_keys keys ON keys.vault_id=v.vault_id AND keys.key_epoch=v.key_epoch WHERE v.vault_id=$1")
        .bind(vault_id).fetch_one(&mut *tx).await
        .map_err(|error| database_unavailable(&error, "instance_account"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "instance_account_commit"))?;
    Ok(Json(InstanceAccount {
        vault_id,
        material: VaultMaterial {
            profile: row.get("public_key_profile"),
            check_header: URL_SAFE_NO_PAD
                .encode(row.get::<Vec<u8>, _>("encrypted_vault_check_header")),
            fingerprint: row.get("profile_fingerprint"),
            key_epoch: row.get::<i32, _>("key_epoch") as u32,
            admission_public_key: URL_SAFE_NO_PAD
                .encode(row.get::<Vec<u8>, _>("admission_public_key")),
        },
        devices: instance_devices(&state.db, vault_id).await?,
    }))
}

pub(super) async fn instance_management(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> ApiResult<Json<InstanceManagement>> {
    let session = instance::require_session(&state, &headers, false)
        .await
        .map_err(|error| {
            if error.0 == StatusCode::UNAUTHORIZED {
                ApiError(StatusCode::FORBIDDEN, "admin_session_required")
            } else {
                error
            }
        })?;
    let vault_id = session.vault_id;
    let mut tx = scope::begin(&state.db, vault_id)
        .await
        .map_err(|error| database_unavailable(&error, "instance_storage_begin"))?;
    let storage_bytes: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(ciphertext_bytes), 0)::bigint FROM attachments WHERE vault_id=$1",
    )
    .bind(vault_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| database_unavailable(&error, "instance_storage"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "instance_storage_commit"))?;
    Ok(Json(InstanceManagement {
        vault_id,
        devices: instance_devices(&state.db, vault_id).await?,
        storage_bytes: storage_bytes.max(0) as u64,
        quota_bytes: state.vault_attachment_quota_bytes.max(0) as u64,
        replay_retention_days: state
            .options
            .replay_retention
            .as_secs()
            .saturating_div(86_400) as u32,
        is_admin: session.is_admin,
        username: session.username,
    }))
}

pub(super) async fn instance_revoke_device(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(device_id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let vault_id = instance::require_session(&state, &headers, true)
        .await?
        .vault_id;
    let mut tx = scope::begin(&state.db, vault_id)
        .await
        .map_err(|error| database_unavailable(&error, "instance_revoke_begin"))?;
    sqlx::query("SELECT 1 FROM vaults WHERE vault_id=$1 FOR UPDATE")
        .bind(vault_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "instance_revoke_lock"))?;
    revoke_device_transaction(
        &mut tx,
        vault_id,
        device_id,
        state.mcp_worker.is_some(),
        RevocationSource::Instance,
    )
    .await?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "instance_revoke_commit"))?;
    mcp::spawn_grant_fences(&state, vault_id, Some(device_id), None);
    crate::presence::revoke_best_effort(&state.db, vault_id, device_id).await;
    let _ = state.presence_changed.send(vault_id);
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) fn database_error_kind(error: &sqlx::Error) -> &'static str {
    match error {
        sqlx::Error::PoolTimedOut => "pool_timed_out",
        sqlx::Error::PoolClosed => "pool_closed",
        sqlx::Error::Io(_) => "io",
        sqlx::Error::WorkerCrashed => "worker_crashed",
        sqlx::Error::Database(_) => "database",
        _ => "other",
    }
}

pub(super) fn database_unavailable(error: &sqlx::Error, operation: &'static str) -> ApiError {
    tracing::warn!(
        operation,
        kind = database_error_kind(error),
        "database operation failed"
    );
    let code = if matches!(error, sqlx::Error::PoolTimedOut) {
        POOL_TIMEOUT_CODE
    } else {
        "database_unavailable"
    };
    ApiError(StatusCode::SERVICE_UNAVAILABLE, code)
}

fn insert_error(error: sqlx::Error, operation: &'static str) -> ApiError {
    unique_conflict(error, "idempotency_conflict", operation)
}

/// A unique violation is a client conflict with `code`; anything else is a
/// logged transient database failure.
pub(super) fn unique_conflict(
    error: sqlx::Error,
    code: &'static str,
    operation: &'static str,
) -> ApiError {
    if error
        .as_database_error()
        .and_then(|database| database.code())
        .is_some_and(|code| code == "23505")
    {
        ApiError(StatusCode::CONFLICT, code)
    } else {
        database_unavailable(&error, operation)
    }
}

#[cfg(test)]
mod live_socket_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_recipient_frame_has_no_delivery_deadline() {
        let frame = LiveFrameV2 {
            protocol_version: peppy_protocol::EPHEMERAL_V2_PROTOCOL_VERSION,
            kind: peppy_protocol::EphemeralSignalV2Kind::Typing,
            sender_device_id: DeviceId(Uuid::new_v4()),
            key_epoch: 1,
            session_id: Uuid::new_v4().to_string(),
            sent_at_ms: "1".into(),
            expires_at_ms: "2".into(),
            sequence: "1".into(),
            ciphertext_b64: STANDARD.encode([1_u8]),
        };

        assert!(live_frame_delivery_deadline(&frame, 3).is_none());
    }

    #[test]
    fn live_delivery_timeout_uses_the_smaller_send_and_frame_bounds() {
        assert_eq!(
            bounded_live_delivery_timeout(Duration::from_secs(5), Duration::from_secs(15)),
            Duration::from_secs(5)
        );
        assert_eq!(
            bounded_live_delivery_timeout(Duration::from_secs(5), Duration::from_millis(20)),
            Duration::from_millis(20)
        );
    }

    #[test]
    fn heartbeat_disconnects_before_replacing_an_unanswered_challenge() {
        assert_eq!(heartbeat_action(false), HeartbeatAction::SendChallenge);
        assert_eq!(heartbeat_action(true), HeartbeatAction::Disconnect);
    }

    #[test]
    fn keepalive_mode_keeps_legacy_and_lookup_errors_fast() {
        assert_eq!(keepalive_mode(false, false), KeepaliveMode::Fast);
        assert_eq!(keepalive_mode(false, true), KeepaliveMode::Fast);
        assert_eq!(keepalive_mode(true, false), KeepaliveMode::Idle);
        assert_eq!(keepalive_mode(true, true), KeepaliveMode::Fast);
        assert!(peers_or_fast(Err(sqlx::Error::PoolTimedOut)));
        assert!(!peers_or_fast(Ok(false)));
        assert!(peers_or_fast(Ok(true)));
    }

    #[test]
    fn heartbeat_delay_uses_idle_only_with_an_idle_length_lease() {
        let options = TransportOptions::default();
        let fast = options.heartbeat_interval;
        let idle = options.idle_heartbeat_interval;
        assert_eq!(heartbeat_delay(KeepaliveMode::Fast, false, &options), fast);
        assert_eq!(heartbeat_delay(KeepaliveMode::Fast, true, &options), fast);
        assert_eq!(heartbeat_delay(KeepaliveMode::Idle, false, &options), fast);
        assert_eq!(heartbeat_delay(KeepaliveMode::Idle, true, &options), idle);
    }

    #[test]
    fn idle_lease_is_longer_than_the_idle_interval() {
        let options = TransportOptions::default();
        assert!(
            KeepaliveMode::Idle.lease_seconds() as u128 * 1000
                > 2 * options.idle_heartbeat_interval.as_millis()
        );
        assert!(
            (KeepaliveMode::Fast.lease_seconds() as u128) * 1000
                > options.heartbeat_interval.as_millis()
        );
    }

    #[test]
    fn draft_hint_coalescer_enforces_leading_and_trailing_windows() {
        let start = tokio::time::Instant::now();
        let mut coalescer = DraftHintCoalescer::default();

        assert!(coalescer.notice(start));
        coalescer.sent(start);
        for _ in 0..100 {
            assert!(!coalescer.notice(start + Duration::from_millis(100)));
        }
        assert!(!coalescer.notice(start + Duration::from_millis(499)));
        assert!(!coalescer.timeout_expired(start + Duration::from_millis(499)));
        assert!(coalescer.timeout_expired(start + Duration::from_millis(500)));

        coalescer.sent(start + Duration::from_millis(500));
        assert!(!coalescer.notice(start + Duration::from_millis(500)));
        assert!(!coalescer.timeout_expired(start + Duration::from_millis(999)));
        assert!(coalescer.timeout_expired(start + Duration::from_millis(1_000)));
    }

    #[test]
    fn draft_hint_coalescer_has_no_trailing_send_without_a_pending_notice() {
        let start = tokio::time::Instant::now();
        let mut coalescer = DraftHintCoalescer::default();

        assert!(coalescer.notice(start));
        coalescer.sent(start);
        assert!(!coalescer.timeout_expired(start + Duration::from_millis(500)));
        assert!(coalescer.notice(start + Duration::from_millis(500)));
    }

    #[test]
    fn draft_hint_cooldown_starts_after_send_completion() {
        let notice_at = tokio::time::Instant::now();
        let send_completed_at = notice_at + Duration::from_millis(100);
        let mut coalescer = DraftHintCoalescer::default();

        assert!(coalescer.notice(notice_at));
        coalescer.sent(send_completed_at);
        assert!(!coalescer.notice(send_completed_at));
        assert!(!coalescer.timeout_expired(notice_at + Duration::from_millis(500)));
        assert!(!coalescer.timeout_expired(notice_at + Duration::from_millis(599)));
        assert!(coalescer.timeout_expired(notice_at + Duration::from_millis(600)));
    }

    #[test]
    fn touch_cache_throttles_one_device_without_throttling_another() {
        let touches = std::sync::Mutex::new(HashMap::new());
        let vault = Uuid::new_v4();
        let device = Uuid::new_v4();
        assert!(reserve_presence_touch(&touches, vault, device));
        assert!(!reserve_presence_touch(&touches, vault, device));
        assert!(reserve_presence_touch(&touches, vault, Uuid::new_v4()));
    }

    #[test]
    fn admission_operation_labels_preserve_source_digest() {
        for (operation, label) in [
            (admission::AdmissionOperation::Claim, b"claim".as_slice()),
            (
                admission::AdmissionOperation::ClaimReplay,
                b"claim-replay".as_slice(),
            ),
            (admission::AdmissionOperation::Login, b"login".as_slice()),
            (
                admission::AdmissionOperation::CreateVault,
                b"create-vault".as_slice(),
            ),
            (
                admission::AdmissionOperation::VaultRequest,
                b"vault-request".as_slice(),
            ),
        ] {
            assert_eq!(
                admission::source_digest(operation.as_str().as_bytes(), None),
                admission::source_digest(label, None)
            );
        }
    }

    #[test]
    fn wake_settlement_distinguishes_stale_work_from_database_failure() {
        assert_eq!(
            wake_settlement(Ok(sqlx::postgres::PgQueryResult::default()), "test"),
            Some(0)
        );
        assert_eq!(wake_settlement(Err(sqlx::Error::PoolClosed), "test"), None);
    }

    #[tokio::test]
    async fn terminal_websocket_write_cannot_wait_forever() {
        tokio::time::timeout(
            WS_TERMINAL_WRITE_TIMEOUT + Duration::from_secs(1),
            bounded_ws_terminal(std::future::pending()),
        )
        .await
        .expect("terminal write must be bounded");
        bounded_ws_terminal(async {}).await;
    }

    #[test]
    fn fresh_presence_touch_does_not_sweep_unrelated_entries() {
        let touches = std::sync::Mutex::new(HashMap::new());
        let vault = Uuid::new_v4();
        let device = Uuid::new_v4();
        let expired = Uuid::new_v4();
        assert!(reserve_presence_touch(&touches, vault, device));
        touches.lock().unwrap().insert(
            (vault, expired),
            std::time::Instant::now() - PRESENCE_TOUCH_CACHE_TTL - Duration::from_secs(1),
        );
        assert!(!reserve_presence_touch(&touches, vault, device));
        assert!(touches.lock().unwrap().contains_key(&(vault, expired)));
        assert!(reserve_presence_touch(&touches, vault, Uuid::new_v4()));
        assert!(!touches.lock().unwrap().contains_key(&(vault, expired)));
    }

    #[test]
    fn profile_requires_matching_vault_epoch_and_fingerprint() {
        let vault = Uuid::new_v4();
        let salt: Vec<Value> = (0_u8..16).map(|byte| json!(byte)).collect();
        let mut digest = Sha256::new();
        digest.update(b"peppy-key-profile-v1\0");
        digest.update(1_u16.to_be_bytes());
        for byte in 0_u8..16 {
            digest.update([byte]);
        }
        digest.update(vault.as_bytes());
        digest.update(3_u32.to_be_bytes());
        let fingerprint = hex::encode(digest.finalize());
        let profile = json!({"crypto_suite":1,"salt":salt,"vault_id":vault,"key_epoch":3});
        assert_eq!(validate_profile(&profile, &fingerprint, 3), Ok(vault));
        assert!(validate_profile(&profile, &fingerprint, 2).is_err());
    }

    #[test]
    fn community_policy_keeps_the_transaction_policy_extension_object_safe() {
        fn accepts_trait_object(_: &dyn AccessPolicy) {}

        accepts_trait_object(&CommunityAccessPolicy);
        let _ = <CommunityAccessPolicy as AccessPolicy>::attachment_storage_policy_in_transaction;
    }

    #[test]
    fn open_setup_window_closes_after_sixty_minutes() {
        let started = std::time::Instant::now();

        assert!(fresh_claim_is_authorized(
            crate::instance::ClaimPolicy::Open,
            started,
            started + Duration::from_secs(59 * 60 + 59),
            ""
        ));
        assert!(!fresh_claim_is_authorized(
            crate::instance::ClaimPolicy::Open,
            started,
            started + Duration::from_secs(60 * 60),
            ""
        ));
    }

    #[test]
    fn configured_setup_token_is_not_limited_by_the_open_window() {
        let started = std::time::Instant::now();
        let token = "a".repeat(32);

        assert!(fresh_claim_is_authorized(
            crate::instance::ClaimPolicy::TokenRequired(crate::instance::digest(token.as_bytes())),
            started,
            started + Duration::from_secs(60 * 60),
            &token
        ));
    }

    #[test]
    fn host_cookie_wins_over_a_legacy_cookie() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "cookie",
            HeaderValue::from_static(
                "Peppy-Instance-Session=legacy; __Host-Peppy-Instance-Session=current",
            ),
        );

        assert_eq!(cookie_token(&headers), Some("current"));
    }
}
