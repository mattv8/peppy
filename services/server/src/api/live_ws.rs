//! Live websocket session loop, publish, and revalidation.

use super::*;

pub(in crate::api) async fn live_websocket(
    State(state): State<ApiState>,
    PeerAddress(peer): PeerAddress,
    headers: HeaderMap,
    lease: Option<Extension<crate::serving::ConnectionLease>>,
    shutdown: Option<Extension<tokio::sync::watch::Receiver<bool>>>,
    upgrade: WebSocketUpgrade,
) -> ApiResult<Response> {
    let http_deadline = ticket_http_deadline(&state);
    let mode = match crate::live_ticket_upgrade::classify_live_upgrade(
        &headers,
        state.live_trusted_origin.as_ref(),
    ) {
        Err(crate::live_ticket_upgrade::UpgradeRejection::ProtocolInvalid)
            if !headers.contains_key("authorization")
                && !headers.contains_key("sec-websocket-protocol") =>
        {
            authenticated(&state, &headers, Operation::Sync).await?;
            unreachable!("missing credentials cannot authenticate")
        }
        Ok(mode) => mode,
        Err(rejection) => {
            return Err({
                let status = match rejection {
                    crate::live_ticket_upgrade::UpgradeRejection::ProtocolInvalid
                    | crate::live_ticket_upgrade::UpgradeRejection::AuthModeMixed => {
                        StatusCode::BAD_REQUEST
                    }
                    crate::live_ticket_upgrade::UpgradeRejection::OriginForbidden => {
                        StatusCode::FORBIDDEN
                    }
                    crate::live_ticket_upgrade::UpgradeRejection::Unsupported => {
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                };
                ApiError(status, rejection.code())
            });
        }
    };
    let membership_capable = membership_capability(&headers, &mode)?;
    let (principal, ticket, protocol) = match mode {
        crate::live_ticket_upgrade::UpgradeMode::Bearer => (
            authenticated(&state, &headers, Operation::Sync).await?,
            None,
            None,
        ),
        crate::live_ticket_upgrade::UpgradeMode::Ticket {
            session_id,
            secret,
            protocol_token,
        } => {
            let consumed = consume_live_ticket_owned(
                &state.live_ticket_work,
                &state.db,
                http_deadline,
                session_id,
                secret,
            )
            .await?;
            if let Some(replaced) = consumed.replaced {
                publish_committed_ticket_control(
                    &state,
                    &consumed.principal,
                    replaced,
                    crate::live::LiveControlKind::Replace,
                    http_deadline,
                )
                .await;
            }
            await_ticket_http(http_deadline, async {
                let active = still_active(&state, &consumed.principal)
                    .await
                    .map_err(|error| database_unavailable(&error, "live_ticket_recheck"))?;
                if !active {
                    return Err(ApiError(StatusCode::UNAUTHORIZED, "live_ticket_invalid"));
                }
                authorize(&state, &consumed.principal, Operation::Sync).await
            })
            .await?;
            (
                consumed.principal,
                Some(crate::live::LiveTicketIdentity::new(
                    consumed.session_id,
                    consumed.session_incarnation,
                    consumed.connection_id,
                )),
                Some(protocol_token),
            )
        }
    };
    #[cfg(test)]
    let backend = state
        .live_backend_override
        .clone()
        .unwrap_or_else(|| state.live_backend.clone());
    #[cfg(not(test))]
    let backend: Arc<dyn crate::live::LiveBackend> = state.live_backend.clone();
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
    if !state
        .live_upgrade_limiter
        .lock()
        .expect("live upgrade limiter lock poisoned")
        .allow(DeviceId(principal.device), peer)
    {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "live_upgrade_rate_limited",
        ));
    }
    let readiness = state.live_readiness.clone();
    let lease = lease.map(|Extension(lease)| lease);
    let shutdown = shutdown.map(|Extension(shutdown)| shutdown);
    let upgrade = upgrade.max_message_size(8_192).max_frame_size(8_192);
    let upgrade = match protocol {
        Some(protocol) => upgrade.protocols([protocol]),
        None => upgrade,
    };
    if ticket.is_some() {
        http_deadline
            .remaining()
            .ok_or_else(ticket_http_unavailable)?;
    }
    Ok(upgrade
        .on_upgrade(move |socket| {
            live_session(
                socket,
                state,
                principal,
                peer,
                backend,
                readiness,
                LiveSessionLifetime {
                    lease,
                    shutdown,
                    ticket,
                    membership_capable,
                },
            )
        })
        .into_response())
}

pub(in crate::api) const MEMBERSHIP_CAPABILITY_HEADER: &str = "x-peppy-live-capabilities";
pub(in crate::api) const MEMBERSHIP_CAPABILITY: &str = "membership-version-v1";

pub(in crate::api) fn membership_capability(
    headers: &HeaderMap,
    mode: &crate::live_ticket_upgrade::UpgradeMode,
) -> ApiResult<bool> {
    let values: Vec<_> = headers
        .get_all(MEMBERSHIP_CAPABILITY_HEADER)
        .iter()
        .collect();
    if values.is_empty() {
        return Ok(false);
    }
    if !matches!(mode, crate::live_ticket_upgrade::UpgradeMode::Bearer)
        || values.len() != 1
        || values[0].to_str().ok() != Some(MEMBERSHIP_CAPABILITY)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "live_membership_capability_invalid",
        ));
    }
    Ok(true)
}

#[derive(Clone, Copy)]
pub(in crate::api) enum MembershipSnapshotFailure {
    PolicyDenied,
    InactiveCredential,
    Database(&'static str),
    InvalidSnapshot,
    Deadline,
    Cancelled,
    Unavailable,
}

impl MembershipSnapshotFailure {
    pub(in crate::api) fn kind(self) -> &'static str {
        match self {
            Self::PolicyDenied => "policy_denied",
            Self::InactiveCredential => "inactive_credential",
            Self::Database(kind) => kind,
            Self::InvalidSnapshot => "invalid_snapshot",
            Self::Deadline => "deadline",
            Self::Cancelled => "cancelled",
            Self::Unavailable => "unavailable",
        }
    }
}

pub(in crate::api) fn membership_database_failure(
    error: &sqlx::Error,
) -> MembershipSnapshotFailure {
    MembershipSnapshotFailure::Database(database_error_kind(error))
}

pub(in crate::api) fn record_membership_snapshot_failure(failure: MembershipSnapshotFailure) {
    tracing::warn!(
        operation = "live_membership_snapshot",
        kind = failure.kind(),
        "live membership snapshot failed"
    );
}

pub(in crate::api) async fn membership_snapshot(
    state: &ApiState,
    principal: &Principal,
    connection_id: &str,
) -> Result<MembershipBootstrapV1, MembershipSnapshotFailure> {
    authorize(state, principal, Operation::Sync)
        .await
        .map_err(|_| MembershipSnapshotFailure::PolicyDenied)?;
    let mut transaction = scope::begin_read_only_repeatable(&state.db, principal.vault)
        .await
        .map_err(|error| membership_database_failure(&error))?;
    let active: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM devices d JOIN device_credentials c ON c.vault_id=d.vault_id AND c.device_id=d.device_id WHERE d.vault_id=$1 AND d.device_id=$2 AND c.token_digest=$3 AND d.revoked_at IS NULL AND c.revoked_at IS NULL",
    )
    .bind(principal.vault)
    .bind(principal.device)
    .bind(&principal.token_digest)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| membership_database_failure(&error))?;
    active.ok_or(MembershipSnapshotFailure::InactiveCredential)?;
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM membership_versions WHERE vault_id=$1")
            .bind(principal.vault)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| membership_database_failure(&error))?
            .ok_or(MembershipSnapshotFailure::InvalidSnapshot)?;
    #[cfg(test)]
    if let Some(gate) = &state.live_ticket_test_hooks.membership_after_version {
        gate.enter_after(1).await;
    }
    let rows = sqlx::query("SELECT device_id, revoked_at IS NOT NULL AS revoked, key_epoch::bigint AS key_epoch, role::text AS role FROM devices WHERE vault_id=$1 ORDER BY device_id")
        .bind(principal.vault)
        .fetch_all(&mut *transaction)
        .await
        .map_err(|error| membership_database_failure(&error))?;
    let mut roster = Vec::with_capacity(rows.len());
    for row in rows {
        let role = match row
            .try_get::<String, _>("role")
            .map_err(|_| MembershipSnapshotFailure::InvalidSnapshot)?
            .as_str()
        {
            "owner" => MembershipRoleV1::Owner,
            "gateway" => MembershipRoleV1::Gateway,
            "device" => MembershipRoleV1::Device,
            _ => return Err(MembershipSnapshotFailure::InvalidSnapshot),
        };
        let key_epoch = u32::try_from(
            row.try_get::<i64, _>("key_epoch")
                .map_err(|_| MembershipSnapshotFailure::InvalidSnapshot)?,
        )
        .map_err(|_| MembershipSnapshotFailure::InvalidSnapshot)?;
        if key_epoch == 0 {
            return Err(MembershipSnapshotFailure::InvalidSnapshot);
        }
        roster.push(MembershipDeviceV1 {
            device_id: DeviceId(
                row.try_get("device_id")
                    .map_err(|_| MembershipSnapshotFailure::InvalidSnapshot)?,
            ),
            revoked: row
                .try_get("revoked")
                .map_err(|_| MembershipSnapshotFailure::InvalidSnapshot)?,
            key_epoch,
            role,
        });
    }
    if roster.len() > peppy_protocol::MAX_MEMBERSHIP_ROSTER_ENTRIES {
        return Err(MembershipSnapshotFailure::InvalidSnapshot);
    }
    transaction
        .commit()
        .await
        .map_err(|error| membership_database_failure(&error))?;
    Ok(MembershipBootstrapV1 {
        r#type: "membership_bootstrap".into(),
        version: MEMBERSHIP_PROTOCOL_VERSION,
        connection_id: connection_id.into(),
        membership_version: MembershipVersionV1::parse(&version.to_string())
            .map_err(|_| MembershipSnapshotFailure::InvalidSnapshot)?,
        roster,
    })
}

pub(in crate::api) async fn membership_snapshot_wait(
    state: &ApiState,
    principal: &Principal,
    connection_id: &str,
    deadline: OperationDeadline,
    cancellation: &mut tokio::sync::watch::Receiver<bool>,
    readiness: &mut tokio::sync::watch::Receiver<bool>,
    shutdown: &mut Option<tokio::sync::watch::Receiver<bool>>,
) -> Option<MembershipBootstrapV1> {
    let result = if *cancellation.borrow_and_update()
        || shutdown
            .as_mut()
            .is_some_and(|receiver| *receiver.borrow_and_update())
    {
        Err(MembershipSnapshotFailure::Cancelled)
    } else if !*readiness.borrow_and_update() {
        Err(MembershipSnapshotFailure::Unavailable)
    } else if let Some(remaining) = deadline.remaining() {
        tokio::select! {
            biased;
            _ = cancellation.changed() => Err(MembershipSnapshotFailure::Cancelled),
            _ = wait_for_shutdown(shutdown) => Err(MembershipSnapshotFailure::Cancelled),
            _ = readiness.changed() => Err(MembershipSnapshotFailure::Unavailable),
            result = tokio::time::timeout(remaining, membership_snapshot(state, principal, connection_id)) => {
                result.unwrap_or(Err(MembershipSnapshotFailure::Deadline))
            },
        }
    } else {
        Err(MembershipSnapshotFailure::Deadline)
    };
    match result {
        Ok(snapshot) => Some(snapshot),
        Err(failure) => {
            record_membership_snapshot_failure(failure);
            None
        }
    }
}

pub(in crate::api) fn membership_control_shaped(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| value.get("type")?.as_str().map(str::to_owned))
        .is_some_and(|kind| kind.starts_with("membership_"))
}

pub(in crate::api) async fn live_session(
    mut socket: WebSocket,
    state: ApiState,
    principal: Principal,
    peer: Option<IpAddr>,
    backend: Arc<dyn crate::live::LiveBackend>,
    mut readiness: tokio::sync::watch::Receiver<bool>,
    lifetime: LiveSessionLifetime,
) {
    let _connection = peppy_apm::connection();
    let LiveSessionLifetime {
        lease,
        mut shutdown,
        ticket,
        membership_capable,
    } = lifetime;
    let operation_deadline = ticket.map(|_| live_ticket_operation_deadline(&state));
    let registration = match ticket {
        Some(ticket) => {
            let deadline = operation_deadline.expect("ticket session has an operation deadline");
            let snapshot = state
                .live_hub
                .ticket_snapshot(VaultId(principal.vault), DeviceId(principal.device));
            match live_ticket_revalidate(
                &state,
                &principal,
                ticket,
                false,
                TicketRevalidationSignals {
                    deadline,
                    cancellation: None,
                    readiness: &mut readiness,
                    shutdown: &mut shutdown,
                },
            )
            .await
            {
                LiveRevalidation::Authorized => {}
                LiveRevalidation::Unauthorized => {
                    live_close(&mut socket, 1008, "live_unauthorized").await;
                    drop(lease);
                    return;
                }
                LiveRevalidation::Unavailable => {
                    live_close(&mut socket, 1011, "live_unavailable").await;
                    drop(lease);
                    return;
                }
                LiveRevalidation::Cancelled => {
                    drop(lease);
                    return;
                }
            }
            if let Some(status) = live_ticket_after_validation_hook(
                &state,
                deadline,
                None,
                &mut readiness,
                &mut shutdown,
            )
            .await
            {
                match status {
                    LiveRevalidation::Unavailable => {
                        live_close(&mut socket, 1011, "live_unavailable").await
                    }
                    LiveRevalidation::Unauthorized => {
                        live_close(&mut socket, 1008, "live_unauthorized").await
                    }
                    LiveRevalidation::Cancelled => {}
                    LiveRevalidation::Authorized => unreachable!(),
                }
                drop(lease);
                return;
            }
            match state.live_hub.register_ticket_if_current(
                VaultId(principal.vault),
                DeviceId(principal.device),
                snapshot,
                ticket,
            ) {
                Ok(registration) => registration,
                Err(crate::live::LiveTicketInstallRefusal::ChangedEpoch) => {
                    let snapshot = state
                        .live_hub
                        .ticket_snapshot(VaultId(principal.vault), DeviceId(principal.device));
                    match live_ticket_revalidate(
                        &state,
                        &principal,
                        ticket,
                        false,
                        TicketRevalidationSignals {
                            deadline,
                            cancellation: None,
                            readiness: &mut readiness,
                            shutdown: &mut shutdown,
                        },
                    )
                    .await
                    {
                        LiveRevalidation::Authorized => {}
                        LiveRevalidation::Unauthorized => {
                            live_close(&mut socket, 1008, "live_unauthorized").await;
                            drop(lease);
                            return;
                        }
                        LiveRevalidation::Unavailable => {
                            live_close(&mut socket, 1011, "live_unavailable").await;
                            drop(lease);
                            return;
                        }
                        LiveRevalidation::Cancelled => {
                            drop(lease);
                            return;
                        }
                    }
                    if let Some(status) = live_ticket_after_validation_hook(
                        &state,
                        deadline,
                        None,
                        &mut readiness,
                        &mut shutdown,
                    )
                    .await
                    {
                        if matches!(status, LiveRevalidation::Unavailable) {
                            live_close(&mut socket, 1011, "live_unavailable").await;
                        }
                        drop(lease);
                        return;
                    }
                    match state.live_hub.register_ticket_if_current(
                        VaultId(principal.vault),
                        DeviceId(principal.device),
                        snapshot,
                        ticket,
                    ) {
                        Ok(registration) => registration,
                        Err(_) => {
                            live_close(&mut socket, 1008, "live_unauthorized").await;
                            drop(lease);
                            return;
                        }
                    }
                }
                Err(crate::live::LiveTicketInstallRefusal::CurrentOrNewerConnection) => {
                    live_close(&mut socket, 1008, "live_unauthorized").await;
                    drop(lease);
                    return;
                }
            }
        }
        None => state
            .live_hub
            .register(VaultId(principal.vault), DeviceId(principal.device)),
    };
    let generation = registration.generation;
    live_session_inner(
        socket,
        LiveSession {
            state: state.clone(),
            principal: principal.clone(),
            peer,
            backend,
            generation,
            ticket,
            operation_deadline,
            outgoing: registration.receiver,
            cancellation: registration.cancellation,
            readiness,
            shutdown,
            membership_capable,
        },
    )
    .await;
    match ticket {
        Some(ticket) => state.live_hub.cancel_ticket_exact(
            VaultId(principal.vault),
            DeviceId(principal.device),
            ticket,
        ),
        None => state.live_hub.unregister(
            VaultId(principal.vault),
            DeviceId(principal.device),
            generation,
        ),
    }
    drop(lease);
}

pub(in crate::api) async fn live_session_inner(mut socket: WebSocket, session: LiveSession) {
    let LiveSession {
        state,
        principal,
        peer,
        backend,
        generation,
        ticket,
        operation_deadline,
        mut outgoing,
        mut cancellation,
        mut readiness,
        mut shutdown,
        membership_capable,
    } = session;
    let hello = match serde_json::to_string(&LiveHelloV2::new()) {
        Ok(hello) => hello,
        Err(_) => return live_close(&mut socket, 1011, "live_unavailable").await,
    };
    if !matches!(
        live_send(
            &mut socket,
            Message::Text(hello.into()),
            operation_deadline,
            &mut cancellation,
            &mut readiness,
            &mut shutdown,
        )
        .await,
        LiveWait::Complete
    ) {
        return;
    }
    let membership_connection_id =
        membership_capable.then(|| URL_SAFE_NO_PAD.encode(Uuid::new_v4().as_bytes()));
    if let Some(connection_id) = membership_connection_id.as_deref() {
        let membership_deadline = live_ticket_operation_deadline(&state);
        let Some(bootstrap) = membership_snapshot_wait(
            &state,
            &principal,
            connection_id,
            membership_deadline,
            &mut cancellation,
            &mut readiness,
            &mut shutdown,
        )
        .await
        else {
            return live_close(&mut socket, 1011, "live_unavailable").await;
        };
        let Ok(bootstrap) = serde_json::to_string(&MembershipControlV1::Bootstrap(bootstrap))
        else {
            return live_close(&mut socket, 1011, "live_unavailable").await;
        };
        if !matches!(
            live_send(
                &mut socket,
                Message::Text(bootstrap.into()),
                Some(membership_deadline),
                &mut cancellation,
                &mut readiness,
                &mut shutdown
            )
            .await,
            LiveWait::Complete
        ) {
            return;
        }
    }
    let recheck_interval = live_recheck_interval(&state);
    let mut recheck = tokio::time::interval_at(
        tokio::time::Instant::now() + recheck_interval,
        recheck_interval,
    );
    let mut challenge: Option<Vec<u8>> = None;
    loop {
        tokio::select! {
            _ = wait_for_shutdown(&mut shutdown) => return,
            changed = cancellation.changed() => {
                let _ = changed;
                return;
            }
            changed = readiness.changed() => {
                let _ = changed;
                if !*readiness.borrow_and_update() {
                    return live_close(&mut socket, 1011, "live_unavailable").await;
                }
            }
            _ = recheck.tick() => {
                let deadline = ticket.map(|_| live_ticket_recheck_operation_deadline(&state));
                let revalidation = match ticket {
                    Some(ticket) => live_ticket_revalidate(
                        &state,
                        &principal,
                        ticket,
                        true,
                        TicketRevalidationSignals {
                            deadline: deadline.expect("ticket check has an operation deadline"),
                            cancellation: Some(&mut cancellation),
                            readiness: &mut readiness,
                            shutdown: &mut shutdown,
                        },
                    ).await,
                    None => live_revalidate(&state, &principal, &mut cancellation, &mut readiness).await,
                };
                match revalidation {
                LiveRevalidation::Authorized => {
                    if challenge.is_some() {
                        return;
                    }
                    let token = Uuid::new_v4().as_bytes().to_vec();
                    if !matches!(live_send(&mut socket, Message::Ping(token.clone().into()), deadline, &mut cancellation, &mut readiness, &mut shutdown).await, LiveWait::Complete) {
                        return;
                    }
                    challenge = Some(token);
                }
                LiveRevalidation::Unauthorized => return live_close(&mut socket, 1008, "live_unauthorized").await,
                LiveRevalidation::Unavailable => return live_close(&mut socket, 1011, "live_unavailable").await,
                    LiveRevalidation::Cancelled => return,
                }
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | None => return,
                Some(Err(_)) => return live_close(&mut socket, 1008, "invalid_live_frame").await,
                Some(Ok(Message::Ping(payload))) => {
                    if !matches!(live_send(&mut socket, Message::Pong(payload), None, &mut cancellation, &mut readiness, &mut shutdown).await, LiveWait::Complete) { return; }
                }
                Some(Ok(Message::Pong(payload))) => {
                    if challenge.as_ref().is_some_and(|token| token.as_slice() == payload.as_ref()) {
                        challenge = None;
                    }
                }
                Some(Ok(Message::Binary(_))) => return live_close(&mut socket, 1008, "invalid_live_frame").await,
                Some(Ok(Message::Text(text))) => {
                    if let Some(connection_id) = membership_connection_id.as_deref()
                        && membership_control_shaped(&text)
                    {
                        match MembershipControlV1::parse(text.as_bytes()) {
                            Ok(MembershipControlV1::Challenge(challenge)) if challenge.connection_id == connection_id => {
                                let allowed = state.live_rate_limiter.lock().expect("live rate limiter lock poisoned")
                                    .allow(DeviceId(principal.device), peer);
                                if !allowed {
                                    return live_close(&mut socket, 1008, "live_rate_limited").await;
                                }
                                let membership_deadline = live_ticket_operation_deadline(&state);
                                let Some(response) = membership_snapshot_wait(
                                    &state,
                                    &principal,
                                    connection_id,
                                    membership_deadline,
                                    &mut cancellation,
                                    &mut readiness,
                                    &mut shutdown,
                                ).await else {
                                    return live_close(&mut socket, 1011, "live_unavailable").await;
                                };
                                let response = MembershipControlV1::Response(peppy_protocol::MembershipResponseV1 {
                                    r#type: "membership_response".into(),
                                    version: MEMBERSHIP_PROTOCOL_VERSION,
                                    connection_id: connection_id.into(),
                                    challenge_id: challenge.challenge_id,
                                    membership_version: response.membership_version,
                                    roster: response.roster,
                                });
                                let Ok(response) = serde_json::to_string(&response) else {
                                    return live_close(&mut socket, 1011, "live_unavailable").await;
                                };
                                if !matches!(live_send(&mut socket, Message::Text(response.into()), Some(membership_deadline), &mut cancellation, &mut readiness, &mut shutdown).await, LiveWait::Complete) { return; }
                                continue;
                            }
                            Ok(_) | Err(_) => return live_close(&mut socket, 1008, "invalid_live_frame").await,
                        }
                    }
                    let Ok(frame) = serde_json::from_str::<LiveFrameV2>(&text) else {
                        return live_close(&mut socket, 1008, "invalid_live_frame").await;
                    };
                    let allowed = state.live_rate_limiter.lock().expect("live rate limiter lock poisoned")
                        .allow(DeviceId(principal.device), peer);
                    if !allowed {
                        return live_close(&mut socket, 1008, "live_rate_limited").await;
                    }
                    let now_ms = live_now_ms();
                    match crate::live::LiveHub::validate_frame(DeviceId(principal.device), &frame, now_ms) {
                        Ok(()) => {}
                        Err(crate::live::LiveReject::Expired | crate::live::LiveReject::FutureTimestamp) => continue,
                        Err(crate::live::LiveReject::InvalidFrame | crate::live::LiveReject::SenderMismatch) => {
                            return live_close(&mut socket, 1008, "invalid_live_frame").await;
                        }
                    }
                    let deadline = ticket.map(|_| live_ticket_operation_deadline(&state));
                    if let Some(ticket) = ticket {
                        let deadline = deadline.expect("ticket frame has an operation deadline");
                        match live_ticket_revalidate(
                            &state,
                            &principal,
                            ticket,
                            false,
                            TicketRevalidationSignals {
                                deadline,
                                cancellation: Some(&mut cancellation),
                                readiness: &mut readiness,
                                shutdown: &mut shutdown,
                            },
                        ).await {
                            LiveRevalidation::Authorized => {}
                            LiveRevalidation::Unauthorized => return live_close(&mut socket, 1008, "live_unauthorized").await,
                            LiveRevalidation::Unavailable => return live_close(&mut socket, 1011, "live_unavailable").await,
                            LiveRevalidation::Cancelled => return,
                        }
                        #[cfg(test)]
                        if let Some(status) = live_ticket_after_validation_hook(
                            &state,
                            deadline,
                            Some(&mut cancellation),
                            &mut readiness,
                            &mut shutdown,
                        )
                        .await
                        {
                            match status {
                                LiveRevalidation::Unavailable => return live_close(&mut socket, 1011, "live_unavailable").await,
                                LiveRevalidation::Cancelled => return,
                                LiveRevalidation::Authorized | LiveRevalidation::Unauthorized => unreachable!(),
                            }
                        }
                        if let Some(status) = live_ticket_signal_status(
                            deadline,
                            Some(&mut cancellation),
                            &mut readiness,
                            &mut shutdown,
                        ) {
                            match status {
                                LiveRevalidation::Unavailable => return live_close(&mut socket, 1011, "live_unavailable").await,
                                LiveRevalidation::Cancelled => return,
                                LiveRevalidation::Authorized | LiveRevalidation::Unauthorized => unreachable!(),
                            }
                        }
                    }
                    match live_publish(
                        backend.as_ref(),
                        VaultId(principal.vault),
                        frame.clone(),
                        deadline,
                        LiveStopSignals {
                            cancellation: &mut cancellation,
                            readiness: &mut readiness,
                            shutdown: &mut shutdown,
                        },
                        #[cfg(test)]
                        state.live_publish_timeout,
                    )
                    .await
                    {
                        LiveWait::Complete => {}
                        LiveWait::Cancelled => return,
                        LiveWait::Unavailable => {
                            return live_close(&mut socket, 1011, "live_unavailable").await;
                        }
                    }
                    if *cancellation.borrow_and_update() {
                        return;
                    }
                    // The backend was available when this frame was accepted;
                    // local fan-out is only a latency optimization. The hub
                    // fences it to this still-current socket generation.
                    let _ = state.live_hub.forward_current(
                        VaultId(principal.vault),
                        DeviceId(principal.device),
                        generation,
                        frame,
                        live_now_ms(),
                    );
                }
            },
            frame = outgoing.recv() => match frame {
                Some(frame) if live_frame_is_current(&frame, live_now_ms()) => {
                    let deadline = ticket.map(|_| live_ticket_operation_deadline(&state));
                    if let Some(ticket) = ticket {
                        let deadline = deadline.expect("ticket delivery has an operation deadline");
                        match live_ticket_revalidate(
                            &state,
                            &principal,
                            ticket,
                            false,
                            TicketRevalidationSignals {
                                deadline,
                                cancellation: Some(&mut cancellation),
                                readiness: &mut readiness,
                                shutdown: &mut shutdown,
                            },
                        ).await {
                            LiveRevalidation::Authorized => {}
                            LiveRevalidation::Unauthorized => return live_close(&mut socket, 1008, "live_unauthorized").await,
                            LiveRevalidation::Unavailable => return live_close(&mut socket, 1011, "live_unavailable").await,
                            LiveRevalidation::Cancelled => return,
                        }
                        if let Some(status) = live_ticket_signal_status(
                            deadline,
                            Some(&mut cancellation),
                            &mut readiness,
                            &mut shutdown,
                        ) {
                            match status {
                                LiveRevalidation::Unavailable => return live_close(&mut socket, 1011, "live_unavailable").await,
                                LiveRevalidation::Cancelled => return,
                                LiveRevalidation::Authorized | LiveRevalidation::Unauthorized => unreachable!(),
                            }
                        }
                    }
                    let Some(frame_deadline) =
                        live_frame_delivery_deadline(&frame, live_now_ms_for(&state))
                    else {
                        continue;
                    };
                    let Some(frame_remaining) = frame_deadline.remaining() else {
                        continue;
                    };
                    let deadline = match deadline {
                        Some(deadline) => match deadline.remaining() {
                            Some(remaining) => {
                                Some(OperationDeadline::after(bounded_live_delivery_timeout(
                                    remaining,
                                    frame_remaining,
                                )))
                            }
                            None => return,
                        },
                        None => Some(OperationDeadline::after(bounded_live_delivery_timeout(
                            Duration::from_secs(5),
                            frame_remaining,
                        ))),
                    };
                    let Ok(frame) = serde_json::to_string(&frame) else { continue; };
                    if !matches!(live_send(&mut socket, Message::Text(frame.into()), deadline, &mut cancellation, &mut readiness, &mut shutdown).await, LiveWait::Complete) { return; }
                }
                Some(_) => continue,
                None => return,
            },
        }
    }
}

pub(in crate::api) struct LiveSession {
    pub(in crate::api) state: ApiState,
    pub(in crate::api) principal: Principal,
    pub(in crate::api) peer: Option<IpAddr>,
    pub(in crate::api) backend: Arc<dyn crate::live::LiveBackend>,
    pub(in crate::api) generation: u64,
    pub(in crate::api) ticket: Option<crate::live::LiveTicketIdentity>,
    pub(in crate::api) operation_deadline: Option<OperationDeadline>,
    pub(in crate::api) outgoing: tokio::sync::mpsc::Receiver<LiveFrameV2>,
    pub(in crate::api) cancellation: tokio::sync::watch::Receiver<bool>,
    pub(in crate::api) readiness: tokio::sync::watch::Receiver<bool>,
    pub(in crate::api) shutdown: Option<tokio::sync::watch::Receiver<bool>>,
    pub(in crate::api) membership_capable: bool,
}

pub(in crate::api) struct LiveSessionLifetime {
    pub(in crate::api) lease: Option<crate::serving::ConnectionLease>,
    pub(in crate::api) shutdown: Option<tokio::sync::watch::Receiver<bool>>,
    pub(in crate::api) ticket: Option<crate::live::LiveTicketIdentity>,
    pub(in crate::api) membership_capable: bool,
}

pub(in crate::api) fn live_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub(in crate::api) fn live_frame_is_current(frame: &LiveFrameV2, now_ms: u64) -> bool {
    crate::live::LiveHub::validate_current(frame, now_ms).is_ok()
}

pub(in crate::api) fn live_frame_delivery_deadline(
    frame: &LiveFrameV2,
    now_ms: u64,
) -> Option<OperationDeadline> {
    let expires_at_ms = frame.expires_at_ms.parse::<u64>().ok()?;
    let remaining_ms = expires_at_ms.checked_sub(now_ms)?;
    (remaining_ms > 0).then(|| OperationDeadline::after(Duration::from_millis(remaining_ms)))
}

pub(in crate::api) fn bounded_live_delivery_timeout(
    existing: Duration,
    frame_remaining: Duration,
) -> Duration {
    existing.min(frame_remaining)
}

pub(in crate::api) fn live_now_ms_for(state: &ApiState) -> u64 {
    #[cfg(test)]
    if let Some(clock_ms) = &state.live_ticket_test_hooks.clock_ms {
        return clock_ms.load(std::sync::atomic::Ordering::SeqCst);
    }
    #[cfg(not(test))]
    let _ = state;
    live_now_ms()
}

pub(in crate::api) async fn live_close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let _ = tokio::time::timeout(Duration::from_secs(5), ws_close(socket, code, reason)).await;
}

pub(in crate::api) fn live_effect_remaining(
    deadline: Option<OperationDeadline>,
    fallback: Duration,
) -> Option<Duration> {
    match deadline {
        Some(deadline) => deadline.remaining(),
        None => Some(fallback),
    }
}

pub(in crate::api) async fn live_send(
    socket: &mut WebSocket,
    message: Message,
    deadline: Option<OperationDeadline>,
    cancellation: &mut tokio::sync::watch::Receiver<bool>,
    readiness: &mut tokio::sync::watch::Receiver<bool>,
    shutdown: &mut Option<tokio::sync::watch::Receiver<bool>>,
) -> LiveWait {
    if *cancellation.borrow_and_update() {
        return LiveWait::Cancelled;
    }
    if shutdown
        .as_mut()
        .is_some_and(|value| *value.borrow_and_update())
    {
        return LiveWait::Cancelled;
    }
    if !*readiness.borrow_and_update() {
        return LiveWait::Unavailable;
    }
    let Some(remaining) = live_effect_remaining(deadline, Duration::from_secs(5)) else {
        return LiveWait::Unavailable;
    };
    tokio::select! {
        biased;
        _ = cancellation.changed() => LiveWait::Cancelled,
        _ = wait_for_shutdown(shutdown) => LiveWait::Cancelled,
        _ = readiness.changed() => LiveWait::Unavailable,
        result = peppy_apm::child(
            peppy_apm::Operation::WsMessage,
            tokio::time::timeout(remaining, socket.send(message)),
            |result| if matches!(result, Ok(Ok(()))) { peppy_apm::Outcome::Ok } else { peppy_apm::Outcome::Error },
        ) => {
            if matches!(result, Ok(Ok(()))) { LiveWait::Complete } else { LiveWait::Unavailable }
        },
    }
}

pub(in crate::api) const LIVE_PUBLISH_TIMEOUT: Duration = Duration::from_secs(5);

/// Stop signals that can end a live publish before its deadline.
pub(in crate::api) struct LiveStopSignals<'a> {
    cancellation: &'a mut tokio::sync::watch::Receiver<bool>,
    readiness: &'a mut tokio::sync::watch::Receiver<bool>,
    shutdown: &'a mut Option<tokio::sync::watch::Receiver<bool>>,
}

pub(in crate::api) async fn live_publish(
    backend: &dyn crate::live::LiveBackend,
    vault_id: VaultId,
    frame: LiveFrameV2,
    deadline: Option<OperationDeadline>,
    signals: LiveStopSignals<'_>,
    #[cfg(test)] publish_timeout: Duration,
) -> LiveWait {
    let LiveStopSignals {
        cancellation,
        readiness,
        shutdown,
    } = signals;
    if *cancellation.borrow_and_update() {
        return LiveWait::Cancelled;
    }
    if shutdown
        .as_mut()
        .is_some_and(|value| *value.borrow_and_update())
    {
        return LiveWait::Cancelled;
    }
    if !*readiness.borrow_and_update() {
        return LiveWait::Unavailable;
    }
    let Some(remaining) = live_effect_remaining(
        deadline,
        #[cfg(test)]
        publish_timeout,
        #[cfg(not(test))]
        LIVE_PUBLISH_TIMEOUT,
    ) else {
        return LiveWait::Unavailable;
    };
    tokio::select! {
        biased;
        _ = cancellation.changed() => LiveWait::Cancelled,
        _ = wait_for_shutdown(shutdown) => LiveWait::Cancelled,
        _ = readiness.changed() => LiveWait::Unavailable,
        result = tokio::time::timeout(remaining, backend.publish(vault_id, frame)) => {
            if matches!(result, Ok(Ok(()))) { LiveWait::Complete } else { LiveWait::Unavailable }
        },
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::api) enum LiveWait {
    Complete,
    Cancelled,
    Unavailable,
}

pub(in crate::api) enum LiveRevalidation {
    Authorized,
    Unauthorized,
    Unavailable,
    Cancelled,
}

#[cfg(test)]
pub(in crate::api) const LIVE_RECHECK_INTERVAL: Duration = Duration::from_millis(50);
#[cfg(not(test))]
pub(in crate::api) const LIVE_RECHECK_INTERVAL: Duration = Duration::from_secs(20);

pub(in crate::api) fn live_recheck_interval(_state: &ApiState) -> Duration {
    #[cfg(test)]
    if let Some(interval) = _state.live_ticket_test_hooks.recheck_interval {
        return interval;
    }
    LIVE_RECHECK_INTERVAL
}

/// Stop signals consulted while revalidating a live ticket. `cancellation` is absent
/// for callers that cannot be cancelled.
pub(in crate::api) struct TicketRevalidationSignals<'a> {
    pub(in crate::api) deadline: OperationDeadline,
    pub(in crate::api) cancellation: Option<&'a mut tokio::sync::watch::Receiver<bool>>,
    pub(in crate::api) readiness: &'a mut tokio::sync::watch::Receiver<bool>,
    pub(in crate::api) shutdown: &'a mut Option<tokio::sync::watch::Receiver<bool>>,
}

pub(in crate::api) async fn live_ticket_revalidate(
    state: &ApiState,
    principal: &Principal,
    ticket: crate::live::LiveTicketIdentity,
    renew: bool,
    signals: TicketRevalidationSignals<'_>,
) -> LiveRevalidation {
    let TicketRevalidationSignals {
        deadline,
        mut cancellation,
        readiness,
        shutdown,
    } = signals;
    if let Some(status) =
        live_ticket_signal_status(deadline, cancellation.as_deref_mut(), readiness, shutdown)
    {
        return status;
    }

    // The role and exact credential presented at ticket consumption are checked
    // together under the device/credential lock. Another active credential for
    // the same device cannot keep a revoked socket authorized.
    let authorization = state.policy.authorize(
        AccessPrincipal {
            vault_id: principal.vault,
            device_id: principal.device,
            role: principal.role.clone(),
        },
        Operation::Sync,
    );
    let Some(remaining) = deadline.remaining() else {
        return LiveRevalidation::Unavailable;
    };
    let authorized = if let Some(cancellation) = cancellation.as_deref_mut() {
        tokio::select! {
            biased;
            changed = cancellation.changed() => {
                let _ = changed;
                return LiveRevalidation::Cancelled;
            }
            _ = wait_for_shutdown(shutdown) => return LiveRevalidation::Cancelled,
            changed = readiness.changed() => {
                let _ = changed;
                return LiveRevalidation::Unavailable;
            }
            result = tokio::time::timeout(remaining, authorization) => match result {
                Ok(value) => value,
                Err(_) => return LiveRevalidation::Unavailable,
            },
        }
    } else {
        tokio::select! {
            biased;
            _ = wait_for_shutdown(shutdown) => return LiveRevalidation::Cancelled,
            changed = readiness.changed() => {
                let _ = changed;
                return LiveRevalidation::Unavailable;
            }
            result = tokio::time::timeout(remaining, authorization) => match result {
                Ok(value) => value,
                Err(_) => return LiveRevalidation::Unavailable,
            },
        }
    };
    if let Some(status) =
        live_ticket_signal_status(deadline, cancellation.as_deref_mut(), readiness, shutdown)
    {
        return status;
    }
    if !authorized {
        return LiveRevalidation::Unauthorized;
    }

    let (work_cancel, work_cancellation) = tokio::sync::watch::channel(false);
    #[cfg(test)]
    state
        .live_ticket_test_hooks
        .work_probe
        .record_receiver(work_cancellation.clone());
    let mut cancellation_guard = TicketWorkCancellationGuard(Some(work_cancel));
    let expected_role = principal.role.clone();
    let expected_token_digest = principal.token_digest.clone();
    let vault = principal.vault;
    let device = principal.device;
    let session_hash = ticket.session_hash().to_vec();
    let lease_duration_millis = i64::try_from(live_ticket_lease_duration(state).as_millis())
        .expect("live ticket lease duration fits in PostgreSQL interval milliseconds");
    #[cfg(test)]
    let test_hooks = state.live_ticket_test_hooks.clone();
    let workflow: TicketWorkflow<bool> = Box::new(move |scope| {
        Box::pin(async move {
            #[cfg(test)]
            let _workflow_drop_probe = LiveTicketWorkflowDropProbe(test_hooks.work_probe.clone());
            scope.stage().await?.execute("BEGIN").await?;
            sqlx::query("SELECT set_config('peppy.vault_id',$1,true)")
                .bind(vault.to_string())
                .execute(scope.stage().await?)
                .await?;
            scope
                .claim_device(TenantDevice {
                    vault_id: vault,
                    device_id: device,
                })
                .await?;
            #[cfg(test)]
            if let Some(gate) = test_hooks.after_device_claim.as_ref() {
                gate.enter().await;
            }
            #[cfg(test)]
            test_hooks
                .credential_query_started
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let current_role: Option<String> = sqlx::query_scalar("SELECT d.role FROM devices d JOIN device_credentials c ON c.vault_id=d.vault_id AND c.device_id=d.device_id WHERE d.vault_id=$1 AND d.device_id=$2 AND c.token_digest=$3 AND d.revoked_at IS NULL AND c.revoked_at IS NULL FOR UPDATE OF d,c")
                .bind(vault)
                .bind(device)
                .bind(&expected_token_digest)
                .fetch_optional(scope.stage().await?)
                .await?;
            #[cfg(test)]
            test_hooks
                .session_query_started
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let current: Option<(String, i64, Option<i64>)> = sqlx::query_as("SELECT state,session_incarnation,active_connection_id FROM live_ticket_sessions WHERE vault_id=$1 AND device_id=$2 AND session_id_hash=$3 FOR UPDATE")
                .bind(vault)
                .bind(device)
                .bind(&session_hash)
                .fetch_optional(scope.stage().await?)
                .await?;
            let sample_started = std::time::Instant::now();
            let sampled_at: String = sqlx::query_scalar("SELECT clock_timestamp()::text")
                .fetch_one(scope.stage().await?)
                .await?;
            let sample_finished = std::time::Instant::now();
            debug_assert!(sample_finished >= sample_started);
            #[cfg(test)]
            {
                test_hooks
                    .sampled_at
                    .lock()
                    .expect("sample record lock poisoned")
                    .push(sampled_at.clone());
                if let Some(gate) = test_hooks.after_sample.as_ref() {
                    gate.enter().await;
                }
            }
            let exact_open = matches!(
                current,
                Some((ref state, incarnation, Some(connection)))
                    if state == "open"
                        && incarnation == ticket.session_incarnation()
                        && connection == ticket.connection_id()
            );
            if current_role.as_deref() != Some(expected_role.as_str()) || !exact_open {
                scope.stage().await?.execute("ROLLBACK").await?;
                scope.settled();
                return Ok(false);
            }
            let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM live_ticket_sessions WHERE vault_id=$1 AND device_id=$2 AND session_id_hash=$3 AND session_incarnation=$4 AND active_connection_id=$5 AND state='open' AND lease_until>$6::timestamptz)")
                .bind(vault)
                .bind(device)
                .bind(&session_hash)
                .bind(ticket.session_incarnation())
                .bind(ticket.connection_id())
                .bind(&sampled_at)
                .fetch_one(scope.stage().await?)
                .await?;
            if !valid {
                scope.stage().await?.execute("ROLLBACK").await?;
                scope.settled();
                return Ok(false);
            }
            if renew {
                #[cfg(test)]
                test_hooks
                    .renewal_update_started
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let updated = sqlx::query("UPDATE live_ticket_sessions SET lease_until=$6::timestamptz+($7*interval '1 millisecond') WHERE vault_id=$1 AND device_id=$2 AND session_id_hash=$3 AND session_incarnation=$4 AND active_connection_id=$5 AND state='open' AND lease_until>$6::timestamptz")
                    .bind(vault)
                    .bind(device)
                    .bind(&session_hash)
                    .bind(ticket.session_incarnation())
                    .bind(ticket.connection_id())
                    .bind(&sampled_at)
                    .bind(lease_duration_millis)
                    .execute(scope.stage().await?)
                    .await?;
                if updated.rows_affected() != 1 {
                    scope.stage().await?.execute("ROLLBACK").await?;
                    scope.settled();
                    return Ok(false);
                }
            }
            #[cfg(test)]
            {
                if let Some(gate) = test_hooks.before_commit.as_ref() {
                    gate.enter().await;
                }
                test_hooks
                    .commit_started
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            scope.stage().await?.execute("COMMIT").await?;
            #[cfg(test)]
            if let Some(gate) = test_hooks.after_commit.as_ref() {
                gate.enter().await;
            }
            scope.settled();
            Ok(true)
        })
    });
    let Ok(work) =
        state
            .live_ticket_work
            .spawn(state.db.clone(), deadline, work_cancellation, workflow)
    else {
        return LiveRevalidation::Unavailable;
    };
    let outcome = if let Some(cancellation) = cancellation.as_deref_mut() {
        tokio::select! {
            biased;
            changed = cancellation.changed() => {
                let _ = changed;
                return LiveRevalidation::Cancelled;
            }
            _ = wait_for_shutdown(shutdown) => return LiveRevalidation::Cancelled,
            changed = readiness.changed() => {
                let _ = changed;
                return LiveRevalidation::Unavailable;
            }
            result = work.outcome() => result,
        }
    } else {
        tokio::select! {
            biased;
            _ = wait_for_shutdown(shutdown) => return LiveRevalidation::Cancelled,
            changed = readiness.changed() => {
                let _ = changed;
                return LiveRevalidation::Unavailable;
            }
            result = work.outcome() => result,
        }
    };
    cancellation_guard.disarm();
    if let Some(status) = live_ticket_signal_status(deadline, cancellation, readiness, shutdown) {
        return status;
    }
    match outcome {
        Ok(true) => LiveRevalidation::Authorized,
        Ok(false) => LiveRevalidation::Unauthorized,
        Err(TicketDbWorkError::Cancelled) => LiveRevalidation::Cancelled,
        Err(error) => {
            let _ = ticket_work_unavailable(&error, "live_ticket_revalidate");
            LiveRevalidation::Unavailable
        }
    }
}

pub(in crate::api) async fn live_revalidate(
    state: &ApiState,
    principal: &Principal,
    cancellation: &mut tokio::sync::watch::Receiver<bool>,
    readiness: &mut tokio::sync::watch::Receiver<bool>,
) -> LiveRevalidation {
    if *cancellation.borrow_and_update() {
        return LiveRevalidation::Cancelled;
    }
    if !*readiness.borrow_and_update() {
        return LiveRevalidation::Unavailable;
    }
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        match still_active(state, principal).await {
            Ok(false) => Ok(false),
            Ok(true) => authorize(state, principal, Operation::Sync)
                .await
                .map(|_| true),
            Err(_) => Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "live_unavailable",
            )),
        }
    })
    .await;
    if *cancellation.borrow_and_update() {
        return LiveRevalidation::Cancelled;
    }
    if !*readiness.borrow_and_update() {
        return LiveRevalidation::Unavailable;
    }
    match result {
        Ok(Ok(true)) => LiveRevalidation::Authorized,
        Ok(Ok(false)) | Ok(Err(ApiError(StatusCode::FORBIDDEN, _))) => {
            LiveRevalidation::Unauthorized
        }
        Ok(Err(_)) | Err(_) => LiveRevalidation::Unavailable,
    }
}
