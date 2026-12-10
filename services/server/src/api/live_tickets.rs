//! Live-socket ticket issuance, consumption, and HTTP budgets.

use super::*;

#[cfg(test)]
#[derive(Clone)]
pub(in crate::api) struct LiveTicketTestGate {
    pub(in crate::api) inner: Arc<LiveTicketTestGateInner>,
}

#[cfg(test)]
pub(in crate::api) struct LiveTicketTestGateInner {
    pub(in crate::api) block_calls: usize,
    pub(in crate::api) entered: std::sync::atomic::AtomicUsize,
    pub(in crate::api) entered_notify: tokio::sync::Notify,
    pub(in crate::api) releases: tokio::sync::Semaphore,
}

#[cfg(test)]
impl LiveTicketTestGate {
    pub(in crate::api) fn new(block_calls: usize) -> Self {
        Self {
            inner: Arc::new(LiveTicketTestGateInner {
                block_calls,
                entered: std::sync::atomic::AtomicUsize::new(0),
                entered_notify: tokio::sync::Notify::new(),
                releases: tokio::sync::Semaphore::new(0),
            }),
        }
    }

    pub(in crate::api) async fn enter(&self) {
        self.enter_after(0).await;
    }

    pub(in crate::api) async fn enter_after(&self, skip_calls: usize) {
        let call = self
            .inner
            .entered
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.inner.entered_notify.notify_waiters();
        if call > skip_calls && call <= skip_calls + self.inner.block_calls {
            self.inner
                .releases
                .acquire()
                .await
                .expect("live ticket test gate remains open")
                .forget();
        }
    }

    pub(in crate::api) async fn wait_for_entries(&self, expected: usize) {
        loop {
            let notified = self.inner.entered_notify.notified();
            if self.inner.entered.load(std::sync::atomic::Ordering::SeqCst) >= expected {
                return;
            }
            notified.await;
        }
    }

    pub(in crate::api) fn release_one(&self) {
        self.inner.releases.add_permits(1);
    }

    pub(in crate::api) fn entries(&self) -> usize {
        self.inner.entered.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
#[derive(Default)]
pub(in crate::api) struct LiveTicketWorkProbe {
    pub(in crate::api) cancellation_receivers:
        std::sync::Mutex<Vec<tokio::sync::watch::Receiver<bool>>>,
    pub(in crate::api) receiver_recorded: tokio::sync::Notify,
    pub(in crate::api) workflows_disposed: std::sync::atomic::AtomicUsize,
    pub(in crate::api) workflow_disposed: tokio::sync::Notify,
}

#[cfg(test)]
impl LiveTicketWorkProbe {
    pub(in crate::api) fn record_receiver(&self, receiver: tokio::sync::watch::Receiver<bool>) {
        self.cancellation_receivers
            .lock()
            .expect("work cancellation receiver lock poisoned")
            .push(receiver);
        self.receiver_recorded.notify_waiters();
    }

    pub(in crate::api) async fn wait_for_receiver(
        &self,
        index: usize,
    ) -> tokio::sync::watch::Receiver<bool> {
        loop {
            let notified = self.receiver_recorded.notified();
            if let Some(receiver) = self
                .cancellation_receivers
                .lock()
                .expect("work cancellation receiver lock poisoned")
                .get(index)
                .cloned()
            {
                return receiver;
            }
            notified.await;
        }
    }

    pub(in crate::api) async fn wait_for_cancellation(&self, index: usize) {
        let mut receiver = self.wait_for_receiver(index).await;
        while !*receiver.borrow_and_update() {
            receiver
                .changed()
                .await
                .expect("work cancellation sender remains alive until cancellation");
        }
    }

    pub(in crate::api) fn record_disposal(&self) {
        self.workflows_disposed
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.workflow_disposed.notify_waiters();
    }

    pub(in crate::api) async fn wait_for_disposals(&self, expected: usize) {
        loop {
            let notified = self.workflow_disposed.notified();
            if self
                .workflows_disposed
                .load(std::sync::atomic::Ordering::SeqCst)
                >= expected
            {
                return;
            }
            notified.await;
        }
    }
}

#[cfg(test)]
pub(in crate::api) struct LiveTicketWorkflowDropProbe(pub(in crate::api) Arc<LiveTicketWorkProbe>);

#[cfg(test)]
impl Drop for LiveTicketWorkflowDropProbe {
    fn drop(&mut self) {
        self.0.record_disposal();
    }
}

#[cfg(test)]
#[derive(Clone, Default)]
pub(in crate::api) struct LiveTicketTestHooks {
    pub(in crate::api) operation_budget: Option<Duration>,
    pub(in crate::api) recheck_operation_budget: Option<Duration>,
    pub(in crate::api) http_operation_budget: Option<Duration>,
    pub(in crate::api) recheck_interval: Option<Duration>,
    pub(in crate::api) lease_duration: Option<Duration>,
    pub(in crate::api) clock_ms: Option<Arc<std::sync::atomic::AtomicU64>>,
    pub(in crate::api) after_device_claim: Option<LiveTicketTestGate>,
    pub(in crate::api) after_sample: Option<LiveTicketTestGate>,
    pub(in crate::api) before_commit: Option<LiveTicketTestGate>,
    pub(in crate::api) after_commit: Option<LiveTicketTestGate>,
    pub(in crate::api) after_validation: Option<LiveTicketTestGate>,
    pub(in crate::api) membership_after_version: Option<LiveTicketTestGate>,
    pub(in crate::api) sampled_at: Arc<std::sync::Mutex<Vec<String>>>,
    pub(in crate::api) credential_query_started: Arc<std::sync::atomic::AtomicUsize>,
    pub(in crate::api) session_query_started: Arc<std::sync::atomic::AtomicUsize>,
    pub(in crate::api) renewal_update_started: Arc<std::sync::atomic::AtomicUsize>,
    pub(in crate::api) commit_started: Arc<std::sync::atomic::AtomicUsize>,
    pub(in crate::api) work_probe: Arc<LiveTicketWorkProbe>,
}

#[derive(Deserialize)]
pub(in crate::api) struct LiveTicketRequest {
    pub(in crate::api) session_id: String,
    #[serde(default)]
    pub(in crate::api) lifetime_handle: LifetimeHandleInput,
}

#[derive(Default)]
pub(in crate::api) enum LifetimeHandleInput {
    #[default]
    Missing,
    Value(Value),
}

impl<'de> Deserialize<'de> for LifetimeHandleInput {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Value::deserialize(deserializer).map(Self::Value)
    }
}
#[derive(Serialize)]
pub(in crate::api) struct LiveTicketResponse {
    pub(in crate::api) ticket: String,
    pub(in crate::api) expires_at_ms: i64,
    pub(in crate::api) lifetime_handle: String,
}

pub(in crate::api) const DRAFT_HINT_COOLDOWN: Duration = Duration::from_millis(500);

pub(in crate::api) fn lifetime_refused() -> ApiError {
    ApiError(StatusCode::CONFLICT, LIVE_TICKET_LIFETIME_REFUSED)
}

pub(in crate::api) fn live_ticket_lifetime_handle(value: &str) -> ApiResult<i64> {
    let bytes: [u8; 8] = URL_SAFE_NO_PAD
        .decode(value)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(lifetime_refused)?;
    let incarnation = i64::from_be_bytes(bytes);
    (incarnation > 0 && URL_SAFE_NO_PAD.encode(bytes) == value)
        .then_some(incarnation)
        .ok_or_else(lifetime_refused)
}

pub(in crate::api) fn requested_lifetime_handle(
    input: &LifetimeHandleInput,
) -> ApiResult<Option<i64>> {
    match input {
        LifetimeHandleInput::Missing => Ok(None),
        LifetimeHandleInput::Value(Value::String(value)) => {
            live_ticket_lifetime_handle(value).map(Some)
        }
        LifetimeHandleInput::Value(_) => Err(lifetime_refused()),
    }
}

pub(in crate::api) fn required_lifetime_handle(input: &LifetimeHandleInput) -> ApiResult<i64> {
    requested_lifetime_handle(input)?.ok_or_else(lifetime_refused)
}

pub(in crate::api) fn encode_live_ticket_lifetime_handle(incarnation: i64) -> String {
    URL_SAFE_NO_PAD.encode(incarnation.to_be_bytes())
}

pub(in crate::api) fn live_ticket_session_hash(value: &str) -> ApiResult<Vec<u8>> {
    let bytes = URL_SAFE_NO_PAD
        .decode(value)
        .ok()
        .filter(|bytes| bytes.len() == 16)
        .ok_or(ApiError(
            StatusCode::BAD_REQUEST,
            "live_ticket_session_invalid",
        ))?;
    (URL_SAFE_NO_PAD.encode(&bytes) == value)
        .then(|| Sha256::digest(bytes).to_vec())
        .ok_or(ApiError(
            StatusCode::BAD_REQUEST,
            "live_ticket_session_invalid",
        ))
}

/// Resolves a ticket's tenant through the narrow SECURITY DEFINER function, then
/// consumes it under that tenant's RLS scope. PostgreSQL supplies acceptance time
/// after all row locks have been acquired.
pub(in crate::api) struct ConsumedLiveTicket {
    pub(in crate::api) principal: Principal,
    pub(in crate::api) session_id: [u8; 16],
    pub(in crate::api) session_incarnation: i64,
    pub(in crate::api) connection_id: i64,
    pub(in crate::api) replaced: Option<crate::live::LiveTicketIdentity>,
}

pub(in crate::api) const LIVE_TICKET_HTTP_OPERATION_BUDGET: Duration = Duration::from_secs(60);

pub(in crate::api) fn ticket_http_deadline(state: &ApiState) -> OperationDeadline {
    #[cfg(test)]
    if let Some(budget) = state.live_ticket_test_hooks.http_operation_budget {
        return OperationDeadline::after(budget);
    }
    #[cfg(not(test))]
    let _ = state;
    OperationDeadline::after(LIVE_TICKET_HTTP_OPERATION_BUDGET)
}

pub(in crate::api) fn ticket_http_unavailable() -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, "live_unavailable")
}

pub(in crate::api) fn ticket_work_unavailable(
    error: &TicketDbWorkError,
    operation: &'static str,
) -> ApiError {
    let kind = match error {
        TicketDbWorkError::Database(error) => database_error_kind(error),
        TicketDbWorkError::Deadline => "deadline",
        TicketDbWorkError::Cancelled => "cancelled",
        TicketDbWorkError::Capacity => "capacity",
        TicketDbWorkError::Unsettled => "unsettled",
        TicketDbWorkError::ChildStopped => "child_stopped",
        TicketDbWorkError::Panicked => "panicked",
    };
    tracing::warn!(operation, kind, "live ticket database work failed");
    ticket_http_unavailable()
}

pub(in crate::api) async fn await_ticket_http<T>(
    deadline: OperationDeadline,
    operation: impl std::future::Future<Output = ApiResult<T>>,
) -> ApiResult<T> {
    let remaining = deadline.remaining().ok_or_else(ticket_http_unavailable)?;
    let result = tokio::time::timeout(remaining, operation)
        .await
        .map_err(|_| ticket_http_unavailable())?;
    deadline.remaining().ok_or_else(ticket_http_unavailable)?;
    result
}

pub(in crate::api) async fn run_ticket_http_work<T: Send + 'static>(
    registry: &TicketDbWorkRegistry,
    pool: &PgPool,
    deadline: OperationDeadline,
    workflow: TicketWorkflow<ApiResult<T>>,
) -> ApiResult<T> {
    let (cancel, cancellation) = tokio::sync::watch::channel(false);
    let mut guard = TicketWorkCancellationGuard(Some(cancel));
    let work = registry
        .spawn(pool.clone(), deadline, cancellation, workflow)
        .map_err(|error| ticket_work_unavailable(&error, "live_ticket_http"))?;
    let remaining = deadline.remaining().ok_or_else(ticket_http_unavailable)?;
    let result = tokio::time::timeout(remaining, work.outcome())
        .await
        .map_err(|_| ticket_http_unavailable())?;
    guard.disarm();
    deadline.remaining().ok_or_else(ticket_http_unavailable)?;
    result.map_err(|error| ticket_work_unavailable(&error, "live_ticket_http"))?
}

pub(in crate::api) async fn refuse_ticket_http<T>(
    scope: &mut ExecutionScope,
    error: ApiError,
) -> Result<ApiResult<T>, TicketDbWorkError> {
    scope.stage().await?.execute("ROLLBACK").await?;
    scope.settled();
    Ok(Err(error))
}

pub(in crate::api) async fn consume_live_ticket(
    pool: &PgPool,
    session_id: [u8; 16],
    secret: [u8; 32],
) -> ApiResult<ConsumedLiveTicket> {
    consume_live_ticket_owned(
        &TicketDbWorkRegistry::new(),
        pool,
        OperationDeadline::after(LIVE_TICKET_HTTP_OPERATION_BUDGET),
        session_id,
        secret,
    )
    .await
}

pub(in crate::api) async fn consume_live_ticket_owned(
    registry: &TicketDbWorkRegistry,
    pool: &PgPool,
    deadline: OperationDeadline,
    session_id: [u8; 16],
    secret: [u8; 32],
) -> ApiResult<ConsumedLiveTicket> {
    let digest = Sha256::digest(secret).to_vec();
    let session_hash = Sha256::digest(session_id).to_vec();
    let workflow: TicketWorkflow<ApiResult<ConsumedLiveTicket>> = Box::new(move |scope| {
        Box::pin(async move {
            let invalid = || ApiError(StatusCode::UNAUTHORIZED, "live_ticket_invalid");
            scope.stage().await?.execute("BEGIN").await?;
            scope
                .stage()
                .await?
                .execute("SET LOCAL lock_timeout='60s'")
                .await?;
            scope
                .stage()
                .await?
                .execute("SET LOCAL statement_timeout='60s'")
                .await?;
            let vault: Option<Uuid> =
                sqlx::query_scalar("SELECT vault_id FROM community_resolve_live_ticket_vault($1)")
                    .bind(&digest)
                    .fetch_optional(scope.stage().await?)
                    .await?;
            let Some(vault) = vault else {
                return refuse_ticket_http(scope, invalid()).await;
            };
            sqlx::query("SELECT set_config('peppy.vault_id',$1,true)")
                .bind(vault.to_string())
                .execute(scope.stage().await?)
                .await?;
            let device: Option<Uuid> = sqlx::query_scalar(
                "SELECT device_id FROM live_tickets WHERE ticket_digest=$1 AND vault_id=$2",
            )
            .bind(&digest)
            .bind(vault)
            .fetch_optional(scope.stage().await?)
            .await?;
            let Some(device) = device else {
                return refuse_ticket_http(scope, invalid()).await;
            };
            // Reject immutable/committed invalidity before capacity can mask it. The
            // locked checks below remain authoritative after the device permit is held.
            let valid_before_capacity: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM devices d JOIN device_credentials c ON c.vault_id=d.vault_id AND c.device_id=d.device_id JOIN live_ticket_sessions s ON s.vault_id=d.vault_id AND s.device_id=d.device_id JOIN live_tickets t ON t.vault_id=s.vault_id AND t.device_id=s.device_id AND t.session_id_hash=s.session_id_hash AND t.session_incarnation=s.session_incarnation WHERE d.vault_id=$1 AND d.device_id=$2 AND d.revoked_at IS NULL AND c.revoked_at IS NULL AND s.session_id_hash=$3 AND s.state='open' AND s.lease_until>clock_timestamp() AND t.ticket_digest=$4 AND t.consumed_at IS NULL AND t.expires_at>clock_timestamp())")
                .bind(vault).bind(device).bind(&session_hash).bind(&digest)
                .fetch_one(scope.stage().await?).await?;
            if !valid_before_capacity {
                return refuse_ticket_http(scope, invalid()).await;
            }
            scope
                .claim_device(TenantDevice {
                    vault_id: vault,
                    device_id: device,
                })
                .await?;
            let principal = sqlx::query("SELECT d.role,c.token_digest FROM devices d JOIN device_credentials c ON c.vault_id=d.vault_id AND c.device_id=d.device_id WHERE d.vault_id=$1 AND d.device_id=$2 AND d.revoked_at IS NULL AND c.revoked_at IS NULL FOR UPDATE OF d")
                .bind(vault).bind(device).fetch_optional(scope.stage().await?).await?;
            let Some(principal) = principal else {
                return refuse_ticket_http(scope, invalid()).await;
            };
            let session: Option<(String, i64, Option<i64>)> = sqlx::query_as("SELECT state,session_incarnation,active_connection_id FROM live_ticket_sessions WHERE vault_id=$1 AND device_id=$2 AND session_id_hash=$3 FOR UPDATE")
                .bind(vault).bind(device).bind(&session_hash)
                .fetch_optional(scope.stage().await?).await?;
            let Some((state, session_incarnation, previous_connection)) = session else {
                return refuse_ticket_http(scope, invalid()).await;
            };
            let ticket: Option<(i64, bool)> = sqlx::query_as("SELECT session_incarnation,consumed_at IS NULL FROM live_tickets WHERE ticket_digest=$1 AND vault_id=$2 AND device_id=$3 AND session_id_hash=$4 FOR UPDATE")
                .bind(&digest).bind(vault).bind(device).bind(&session_hash)
                .fetch_optional(scope.stage().await?).await?;
            let Some((ticket_incarnation, unconsumed)) = ticket else {
                return refuse_ticket_http(scope, invalid()).await;
            };
            let sample_started = std::time::Instant::now();
            let accepted_at: String = sqlx::query_scalar("SELECT clock_timestamp()::text")
                .fetch_one(scope.stage().await?)
                .await?;
            let sample_finished = std::time::Instant::now();
            debug_assert!(sample_finished >= sample_started);
            if state != "open" || ticket_incarnation != session_incarnation || !unconsumed {
                return refuse_ticket_http(scope, invalid()).await;
            }
            let live_at_acceptance: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM live_ticket_sessions s JOIN live_tickets t ON t.vault_id=s.vault_id AND t.device_id=s.device_id AND t.session_id_hash=s.session_id_hash AND t.session_incarnation=s.session_incarnation WHERE s.vault_id=$1 AND s.device_id=$2 AND s.session_id_hash=$3 AND t.ticket_digest=$4 AND s.session_incarnation=$5 AND s.state='open' AND s.lease_until>$6::timestamptz AND t.consumed_at IS NULL AND t.expires_at>$6::timestamptz)")
                .bind(vault).bind(device).bind(&session_hash).bind(&digest)
                .bind(session_incarnation).bind(&accepted_at)
                .fetch_one(scope.stage().await?).await?;
            if !live_at_acceptance {
                return refuse_ticket_http(scope, invalid()).await;
            }
            let connection_id = match crate::live_ticket_authority::allocate_connection_id(
                scope.stage().await?,
                vault,
                device,
            )
            .await
            {
                Ok(connection_id) => connection_id,
                Err(crate::live_ticket_authority::AllocationError::Exhausted) => {
                    return refuse_ticket_http(scope, invalid()).await;
                }
                Err(crate::live_ticket_authority::AllocationError::Database(error)) => {
                    return Err(error.into());
                }
            };
            let consumed: Option<i32> = sqlx::query_scalar("UPDATE live_tickets SET consumed_at=$5::timestamptz WHERE ticket_digest=$1 AND vault_id=$2 AND device_id=$3 AND session_id_hash=$4 AND session_incarnation=$6 AND consumed_at IS NULL AND expires_at>$5::timestamptz RETURNING 1")
                .bind(&digest).bind(vault).bind(device).bind(&session_hash)
                .bind(&accepted_at).bind(session_incarnation)
                .fetch_optional(scope.stage().await?).await?;
            if consumed.is_none() {
                return refuse_ticket_http(scope, invalid()).await;
            }
            let updated = sqlx::query("UPDATE live_ticket_sessions SET active_connection_id=$5,lease_until=$6::timestamptz+interval '90 seconds' WHERE vault_id=$1 AND device_id=$2 AND session_id_hash=$3 AND session_incarnation=$4 AND state='open' AND lease_until>$6::timestamptz")
                .bind(vault).bind(device).bind(&session_hash).bind(session_incarnation)
                .bind(connection_id).bind(&accepted_at)
                .execute(scope.stage().await?).await?;
            if updated.rows_affected() != 1 {
                return refuse_ticket_http(scope, invalid()).await;
            }
            scope.stage().await?.execute("COMMIT").await?;
            scope.settled();
            Ok(Ok(ConsumedLiveTicket {
                principal: Principal {
                    vault,
                    device,
                    role: principal.get("role"),
                    token_digest: principal.get("token_digest"),
                },
                session_id,
                session_incarnation,
                connection_id,
                replaced: previous_connection.map(|connection| {
                    crate::live::LiveTicketIdentity::new(
                        session_id,
                        session_incarnation,
                        connection,
                    )
                }),
            }))
        })
    });
    run_ticket_http_work(registry, pool, deadline, workflow).await
}

#[doc(hidden)]
pub async fn __test_consume_live_ticket(
    pool: &PgPool,
    session_id: [u8; 16],
    secret: [u8; 32],
) -> Result<crate::ConsumedTicketIds, &'static str> {
    let consumed = consume_live_ticket(pool, session_id, secret)
        .await
        .map_err(|_| "live_ticket_invalid")?;
    Ok(crate::ConsumedTicketIds {
        vault_id: consumed.principal.vault,
        device_id: consumed.principal.device,
        session_id,
    })
}

pub(in crate::api) async fn begin_ticket_http_device(
    scope: &mut ExecutionScope,
    p: &Principal,
) -> Result<bool, TicketDbWorkError> {
    scope
        .claim_device(TenantDevice {
            vault_id: p.vault,
            device_id: p.device,
        })
        .await?;
    scope.stage().await?.execute("BEGIN").await?;
    sqlx::query("SELECT set_config('peppy.vault_id',$1,true)")
        .bind(p.vault.to_string())
        .execute(scope.stage().await?)
        .await?;
    scope
        .stage()
        .await?
        .execute("SET LOCAL lock_timeout='60s'")
        .await?;
    scope
        .stage()
        .await?
        .execute("SET LOCAL statement_timeout='60s'")
        .await?;
    let locked: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM devices WHERE vault_id=$1 AND device_id=$2 FOR UPDATE")
            .bind(p.vault)
            .bind(p.device)
            .fetch_optional(scope.stage().await?)
            .await?;
    if locked.is_none() {
        return Ok(false);
    }
    let role: Option<String> = sqlx::query_scalar("SELECT d.role FROM device_credentials c JOIN devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id WHERE c.token_digest=$1 AND c.vault_id=$2 AND c.device_id=$3 AND c.revoked_at IS NULL AND d.revoked_at IS NULL")
        .bind(&p.token_digest).bind(p.vault).bind(p.device)
        .fetch_optional(scope.stage().await?).await?;
    Ok(role.as_deref() == Some(p.role.as_str()))
}

pub(in crate::api) async fn commit_ticket_http(
    scope: &mut ExecutionScope,
) -> Result<(), TicketDbWorkError> {
    scope.stage().await?.execute("COMMIT").await?;
    scope.settled();
    Ok(())
}

pub(in crate::api) async fn terminalize_ticket_http(
    scope: &mut ExecutionScope,
    p: &Principal,
    session: &[u8],
    incarnation: i64,
    accepted_at: &str,
    state: &str,
) -> Result<(), TicketDbWorkError> {
    sqlx::query("UPDATE live_ticket_sessions SET state=$6,closed_at=$5::timestamptz,lease_until=NULL WHERE vault_id=$1 AND device_id=$2 AND session_id_hash=$3 AND session_incarnation=$4 AND state='open'")
        .bind(p.vault).bind(p.device).bind(session).bind(incarnation).bind(accepted_at).bind(state)
        .execute(scope.stage().await?).await?;
    sqlx::query("DELETE FROM live_tickets WHERE vault_id=$1 AND device_id=$2 AND session_id_hash=$3 AND session_incarnation=$4 AND consumed_at IS NULL")
        .bind(p.vault).bind(p.device).bind(session).bind(incarnation)
        .execute(scope.stage().await?).await?;
    Ok(())
}

pub(in crate::api) async fn issue_live_ticket(
    State(state): State<ApiState>,
    PeerAddress(peer): PeerAddress,
    headers: HeaderMap,
    Json(request): Json<LiveTicketRequest>,
) -> ApiResult<(StatusCode, Json<LiveTicketResponse>)> {
    let deadline = ticket_http_deadline(&state);
    if state.live_trusted_origin.is_none() {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "live_ticket_unsupported",
        ));
    }
    let ready = if cfg!(test) {
        *state.live_readiness.borrow()
    } else {
        state.live_backend.is_ready()
    };
    if !ready {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "live_unavailable",
        ));
    }
    let session = live_ticket_session_hash(&request.session_id)?;
    let lifetime = requested_lifetime_handle(&request.lifetime_handle)?;
    let p = await_ticket_http(
        deadline,
        authenticated_without_presence(&state, &headers, Operation::Sync),
    )
    .await?;
    admit_ticket_http_attempt(&state, &p, peer)?;
    libsodium_rs::ensure_init().map_err(|_| ticket_http_unavailable())?;
    let mut ticket = [0_u8; 32];
    libsodium_rs::random::fill_bytes(&mut ticket);
    let principal = p.clone();
    let workflow: TicketWorkflow<ApiResult<LiveTicketResponse>> = Box::new(move |scope| {
        Box::pin(async move {
            issue_ticket_http_owned(scope, &principal, &session, lifetime, ticket).await
        })
    });
    let response =
        run_ticket_http_work(&state.live_ticket_work, &state.db, deadline, workflow).await?;
    await_ticket_http(deadline, async {
        touch_authenticated_presence(&state, &p).await;
        Ok(())
    })
    .await?;
    Ok((StatusCode::CREATED, Json(response)))
}

pub(in crate::api) async fn issue_ticket_http_owned(
    scope: &mut ExecutionScope,
    p: &Principal,
    session: &[u8],
    lifetime: Option<i64>,
    ticket: [u8; 32],
) -> Result<ApiResult<LiveTicketResponse>, TicketDbWorkError> {
    if !begin_ticket_http_device(scope, p).await? {
        return refuse_ticket_http(scope, ApiError(StatusCode::UNAUTHORIZED, "invalid_bearer"))
            .await;
    }
    let current: Option<(String, i64)> = sqlx::query_as("SELECT state,session_incarnation FROM live_ticket_sessions WHERE vault_id=$1 AND device_id=$2 AND session_id_hash=$3 FOR UPDATE")
        .bind(p.vault).bind(p.device).bind(session).fetch_optional(scope.stage().await?).await?;
    let existing = match (lifetime, current) {
        (Some(handle), Some((state, incarnation))) if state == "open" && handle == incarnation => {
            Some(incarnation)
        }
        (None, None) => None,
        _ => return refuse_ticket_http(scope, lifetime_refused()).await,
    };
    let replaceable: Option<(Vec<u8>, i64)> = if existing.is_none() {
        let open: Option<(Vec<u8>, i64, Option<i64>)> = sqlx::query_as("SELECT session_id_hash,session_incarnation,active_connection_id FROM live_ticket_sessions WHERE vault_id=$1 AND device_id=$2 AND state='open' FOR UPDATE")
            .bind(p.vault).bind(p.device).fetch_optional(scope.stage().await?).await?;
        match open {
            Some((session, incarnation, None)) => Some((session, incarnation)),
            Some(_) => return refuse_ticket_http(scope, ticket_rate_limited()).await,
            None => None,
        }
    } else {
        None
    };
    let accepted_at: String = sqlx::query_scalar("SELECT clock_timestamp()::text")
        .fetch_one(scope.stage().await?)
        .await?;
    if let Some(incarnation) = existing {
        let active: bool = sqlx::query_scalar("SELECT lease_until>$5::timestamptz FROM live_ticket_sessions WHERE vault_id=$1 AND device_id=$2 AND session_id_hash=$3 AND session_incarnation=$4")
            .bind(p.vault).bind(p.device).bind(session).bind(incarnation).bind(&accepted_at)
            .fetch_one(scope.stage().await?).await?;
        if !active {
            terminalize_ticket_http(scope, p, session, incarnation, &accepted_at, "terminal")
                .await?;
            commit_ticket_http(scope).await?;
            return Ok(Err(lifetime_refused()));
        }
    } else {
        let retained: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM live_ticket_sessions WHERE vault_id=$1 AND device_id=$2",
        )
        .bind(p.vault)
        .bind(p.device)
        .fetch_one(scope.stage().await?)
        .await?;
        if retained >= 32 {
            return refuse_ticket_http(scope, ticket_rate_limited()).await;
        }
    }
    let (issued, created): (i64, i64) = sqlx::query_as("SELECT count(*) FILTER (WHERE event_kind='ticket_issue'),count(*) FILTER (WHERE event_kind='session_create') FROM live_ticket_admission_events WHERE vault_id=$1 AND device_id=$2 AND created_at>$3::timestamptz-interval '60 seconds'")
        .bind(p.vault).bind(p.device).bind(&accepted_at).fetch_one(scope.stage().await?).await?;
    if issued >= LIVE_TICKET_SESSION_LIMIT
        || (existing.is_none() && created >= LIVE_TICKET_SESSION_LIMIT)
    {
        return refuse_ticket_http(scope, ticket_rate_limited()).await;
    }
    let replaced_hash = replaceable.as_ref().map(|(hash, _)| hash.as_slice());
    let unused: i64 = sqlx::query_scalar("SELECT count(*) FROM live_tickets WHERE vault_id=$1 AND device_id=$2 AND consumed_at IS NULL AND expires_at>$3::timestamptz AND ($4::bytea IS NULL OR session_id_hash<>$4)")
        .bind(p.vault).bind(p.device).bind(&accepted_at).bind(replaced_hash)
        .fetch_one(scope.stage().await?).await?;
    if unused >= 2 {
        return refuse_ticket_http(scope, ticket_rate_limited()).await;
    }
    let incarnation = if let Some(incarnation) = existing {
        incarnation
    } else {
        let incarnation = match crate::live_ticket_authority::allocate_session_incarnation(
            scope.stage().await?,
            p.vault,
            p.device,
        )
        .await
        {
            Ok(value) => value,
            Err(crate::live_ticket_authority::AllocationError::Exhausted) => {
                return refuse_ticket_http(scope, lifetime_refused()).await;
            }
            Err(crate::live_ticket_authority::AllocationError::Database(error)) => {
                return Err(error.into());
            }
        };
        if let Some((old_session, old_incarnation)) = replaceable {
            terminalize_ticket_http(
                scope,
                p,
                &old_session,
                old_incarnation,
                &accepted_at,
                "terminal",
            )
            .await?;
        }
        sqlx::query("INSERT INTO live_ticket_sessions(vault_id,device_id,session_id_hash,session_incarnation,state,created_at,lease_until) VALUES($1,$2,$3,$4,'open',$5::timestamptz,$5::timestamptz+interval '90 seconds')")
            .bind(p.vault).bind(p.device).bind(session).bind(incarnation).bind(&accepted_at)
            .execute(scope.stage().await?).await?;
        incarnation
    };
    sqlx::query("UPDATE live_ticket_sessions SET lease_until=$5::timestamptz+interval '90 seconds' WHERE vault_id=$1 AND device_id=$2 AND session_id_hash=$3 AND session_incarnation=$4 AND state='open'")
        .bind(p.vault).bind(p.device).bind(session).bind(incarnation).bind(&accepted_at)
        .execute(scope.stage().await?).await?;
    let expires_at_ms: i64 = sqlx::query_scalar("INSERT INTO live_tickets(ticket_digest,vault_id,device_id,session_id_hash,session_incarnation,issued_at,expires_at) VALUES($1,$2,$3,$4,$5,$6::timestamptz,$6::timestamptz+interval '30 seconds') RETURNING (extract(epoch FROM expires_at)*1000)::bigint")
        .bind(Sha256::digest(ticket).as_slice()).bind(p.vault).bind(p.device).bind(session).bind(incarnation).bind(&accepted_at)
        .fetch_one(scope.stage().await?).await?;
    sqlx::query("INSERT INTO live_ticket_admission_events(event_id,vault_id,device_id,event_kind,created_at) VALUES($1,$2,$3,'ticket_issue',$4::timestamptz)")
        .bind(Uuid::new_v4()).bind(p.vault).bind(p.device).bind(&accepted_at)
        .execute(scope.stage().await?).await?;
    if existing.is_none() {
        sqlx::query("INSERT INTO live_ticket_admission_events(event_id,vault_id,device_id,event_kind,created_at) VALUES($1,$2,$3,'session_create',$4::timestamptz)")
            .bind(Uuid::new_v4()).bind(p.vault).bind(p.device).bind(&accepted_at)
            .execute(scope.stage().await?).await?;
    }
    commit_ticket_http(scope).await?;
    Ok(Ok(LiveTicketResponse {
        ticket: URL_SAFE_NO_PAD.encode(ticket),
        expires_at_ms,
        lifetime_handle: encode_live_ticket_lifetime_handle(incarnation),
    }))
}

pub(in crate::api) fn ticket_rate_limited() -> ApiError {
    ApiError(StatusCode::TOO_MANY_REQUESTS, "live_ticket_rate_limited")
}

pub(in crate::api) fn admit_ticket_http_attempt(
    state: &ApiState,
    p: &Principal,
    peer: Option<IpAddr>,
) -> ApiResult<()> {
    if state
        .live_ticket_http_limiter
        .lock()
        .expect("ticket HTTP limiter lock poisoned")
        .allow(DeviceId(p.device), peer)
    {
        Ok(())
    } else {
        Err(ticket_rate_limited())
    }
}

pub(in crate::api) async fn close_live_ticket_session(
    State(state): State<ApiState>,
    PeerAddress(peer): PeerAddress,
    headers: HeaderMap,
    Json(request): Json<LiveTicketRequest>,
) -> ApiResult<StatusCode> {
    let deadline = ticket_http_deadline(&state);
    let session = live_ticket_session_hash(&request.session_id)?;
    let incarnation = required_lifetime_handle(&request.lifetime_handle)?;
    let p = await_ticket_http(
        deadline,
        authenticated_without_presence(&state, &headers, Operation::Sync),
    )
    .await?;
    admit_ticket_http_attempt(&state, &p, peer)?;
    let session_id: [u8; 16] = URL_SAFE_NO_PAD
        .decode(&request.session_id)
        .expect("live_ticket_session_hash validated session ID")
        .try_into()
        .expect("live_ticket_session_hash validated session length");
    let principal = p.clone();
    let workflow: TicketWorkflow<ApiResult<Option<crate::live::LiveTicketIdentity>>> = Box::new(
        move |scope| {
            Box::pin(async move {
                let p = &principal;
                if !begin_ticket_http_device(scope, p).await? {
                    return refuse_ticket_http(
                        scope,
                        ApiError(StatusCode::UNAUTHORIZED, "invalid_bearer"),
                    )
                    .await;
                }
                let current: Option<(String, i64, Option<i64>)> = sqlx::query_as("SELECT state,session_incarnation,active_connection_id FROM live_ticket_sessions WHERE vault_id=$1 AND device_id=$2 AND session_id_hash=$3 FOR UPDATE")
                .bind(p.vault).bind(p.device).bind(&session).fetch_optional(scope.stage().await?).await?;
                if !matches!(current, Some((ref state, current_incarnation, _)) if state == "open" && current_incarnation == incarnation)
                {
                    return refuse_ticket_http(scope, lifetime_refused()).await;
                }
                let accepted_at: String = sqlx::query_scalar("SELECT clock_timestamp()::text")
                    .fetch_one(scope.stage().await?)
                    .await?;
                terminalize_ticket_http(scope, p, &session, incarnation, &accepted_at, "closed")
                    .await?;
                let ticket = current.and_then(|(_, _, connection_id)| {
                    connection_id.map(|connection_id| {
                        crate::live::LiveTicketIdentity::new(session_id, incarnation, connection_id)
                    })
                });
                commit_ticket_http(scope).await?;
                Ok(Ok(ticket))
            })
        },
    );
    let ticket =
        run_ticket_http_work(&state.live_ticket_work, &state.db, deadline, workflow).await?;
    if let Some(ticket) = ticket {
        publish_committed_ticket_control(
            &state,
            &p,
            ticket,
            crate::live::LiveControlKind::Close,
            deadline,
        )
        .await;
    }
    await_ticket_http(deadline, async {
        touch_authenticated_presence(&state, &p).await;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(in crate::api) async fn publish_committed_ticket_control(
    state: &ApiState,
    p: &Principal,
    ticket: crate::live::LiveTicketIdentity,
    kind: crate::live::LiveControlKind,
    deadline: OperationDeadline,
) {
    let Some(remaining) = deadline.remaining() else {
        return;
    };
    state
        .live_hub
        .cancel_ticket_exact(VaultId(p.vault), DeviceId(p.device), ticket);
    #[cfg(test)]
    let backend = state
        .live_backend_override
        .clone()
        .unwrap_or_else(|| state.live_backend.clone());
    #[cfg(not(test))]
    let backend: Arc<dyn crate::live::LiveBackend> = state.live_backend.clone();
    // A missed control is repaired by exact durable revalidation, never a retry
    // of the committed authority mutation.
    let _ = tokio::time::timeout(
        remaining.min(Duration::from_millis(250)),
        backend.publish_control(VaultId(p.vault), DeviceId(p.device), ticket, kind),
    )
    .await;
}

pub(in crate::api) struct TicketWorkCancellationGuard(
    pub(in crate::api) Option<tokio::sync::watch::Sender<bool>>,
);

impl TicketWorkCancellationGuard {
    pub(in crate::api) fn cancel(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(true);
        }
    }

    pub(in crate::api) fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TicketWorkCancellationGuard {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(in crate::api) const LIVE_TICKET_OPERATION_BUDGET: Duration = Duration::from_secs(5);
pub(in crate::api) const LIVE_TICKET_LEASE_DURATION: Duration = Duration::from_secs(90);

pub(in crate::api) fn live_ticket_operation_deadline(_state: &ApiState) -> OperationDeadline {
    #[cfg(test)]
    if let Some(budget) = _state.live_ticket_test_hooks.operation_budget {
        return OperationDeadline::after(budget);
    }
    OperationDeadline::after(LIVE_TICKET_OPERATION_BUDGET)
}

pub(in crate::api) fn live_ticket_recheck_operation_deadline(
    state: &ApiState,
) -> OperationDeadline {
    #[cfg(test)]
    if let Some(budget) = state.live_ticket_test_hooks.recheck_operation_budget {
        return OperationDeadline::after(budget);
    }
    live_ticket_operation_deadline(state)
}

pub(in crate::api) fn live_ticket_lease_duration(_state: &ApiState) -> Duration {
    #[cfg(test)]
    if let Some(duration) = _state.live_ticket_test_hooks.lease_duration {
        return duration;
    }
    LIVE_TICKET_LEASE_DURATION
}

pub(in crate::api) async fn live_ticket_after_validation_hook(
    state: &ApiState,
    deadline: OperationDeadline,
    cancellation: Option<&mut tokio::sync::watch::Receiver<bool>>,
    readiness: &mut tokio::sync::watch::Receiver<bool>,
    shutdown: &mut Option<tokio::sync::watch::Receiver<bool>>,
) -> Option<LiveRevalidation> {
    #[cfg(not(test))]
    {
        let _ = (state, deadline, cancellation, readiness, shutdown);
        None
    }
    #[cfg(test)]
    {
        let mut cancellation = cancellation;
        let Some(gate) = state.live_ticket_test_hooks.after_validation.as_ref() else {
            return live_ticket_signal_status(
                deadline,
                cancellation.as_deref_mut(),
                readiness,
                shutdown,
            );
        };
        let Some(remaining) = deadline.remaining() else {
            return Some(LiveRevalidation::Unavailable);
        };
        let wait = gate.enter();
        if let Some(cancellation) = cancellation.as_deref_mut() {
            tokio::select! {
                biased;
                changed = cancellation.changed() => {
                    let _ = changed;
                    return Some(LiveRevalidation::Cancelled);
                }
                _ = wait_for_shutdown(shutdown) => return Some(LiveRevalidation::Cancelled),
                changed = readiness.changed() => {
                    let _ = changed;
                    return Some(LiveRevalidation::Unavailable);
                }
                _ = tokio::time::sleep(remaining) => return Some(LiveRevalidation::Unavailable),
                _ = wait => {}
            }
        } else {
            tokio::select! {
                biased;
                _ = wait_for_shutdown(shutdown) => return Some(LiveRevalidation::Cancelled),
                changed = readiness.changed() => {
                    let _ = changed;
                    return Some(LiveRevalidation::Unavailable);
                }
                _ = tokio::time::sleep(remaining) => return Some(LiveRevalidation::Unavailable),
                _ = wait => {}
            }
        }
        live_ticket_signal_status(deadline, cancellation, readiness, shutdown)
    }
}

pub(in crate::api) fn live_ticket_signal_status(
    deadline: OperationDeadline,
    cancellation: Option<&mut tokio::sync::watch::Receiver<bool>>,
    readiness: &mut tokio::sync::watch::Receiver<bool>,
    shutdown: &mut Option<tokio::sync::watch::Receiver<bool>>,
) -> Option<LiveRevalidation> {
    if cancellation.is_some_and(|value| *value.borrow_and_update()) {
        return Some(LiveRevalidation::Cancelled);
    }
    if shutdown
        .as_mut()
        .is_some_and(|value| *value.borrow_and_update())
    {
        return Some(LiveRevalidation::Cancelled);
    }
    if !*readiness.borrow_and_update() || deadline.remaining().is_none() {
        return Some(LiveRevalidation::Unavailable);
    }
    None
}
