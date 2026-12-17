//! WebSocket sync session: hello, heartbeat, keepalive, and replay.

use super::*;

#[derive(Default)]
pub(in crate::api) struct DraftHintCoalescer {
    pub(in crate::api) cooldown_until: Option<tokio::time::Instant>,
    pub(in crate::api) pending: bool,
}

impl DraftHintCoalescer {
    pub(in crate::api) fn notice(&mut self, now: tokio::time::Instant) -> bool {
        if self
            .cooldown_until
            .is_none_or(|cooldown_until| now >= cooldown_until)
        {
            self.cooldown_until = None;
            self.pending = false;
            true
        } else {
            self.pending = true;
            false
        }
    }

    pub(in crate::api) fn sent(
        &mut self,
        completed_at: tokio::time::Instant,
    ) -> tokio::time::Instant {
        let cooldown_until = completed_at + DRAFT_HINT_COOLDOWN;
        self.cooldown_until = Some(cooldown_until);
        cooldown_until
    }

    pub(in crate::api) fn timeout_expired(&mut self, now: tokio::time::Instant) -> bool {
        let Some(cooldown_until) = self.cooldown_until else {
            return false;
        };
        if now < cooldown_until {
            return false;
        }
        self.cooldown_until = None;
        std::mem::take(&mut self.pending)
    }

    pub(in crate::api) fn cooling_down(&self) -> bool {
        self.cooldown_until.is_some()
    }
}

pub(in crate::api) async fn websocket(
    State(s): State<ApiState>,
    headers: HeaderMap,
    lease: Option<Extension<crate::serving::ConnectionLease>>,
    shutdown: Option<Extension<tokio::sync::watch::Receiver<bool>>>,
    upgrade: WebSocketUpgrade,
) -> ApiResult<axum::response::Response> {
    let principal = authenticated(&s, &headers, Operation::Sync).await?;
    // Subscribe before replay so a commit between replay and live is never missed.
    let receiver = s.committed.subscribe();
    let presence_receiver = s.presence_changed.subscribe();
    let drafts_receiver = s.drafts_changed.subscribe();
    let lease = lease.map(|Extension(lease)| lease);
    let shutdown = shutdown.map(|Extension(shutdown)| shutdown);
    Ok(upgrade
        .max_message_size(1_100_000)
        .max_frame_size(1_100_000)
        .on_upgrade(move |socket| {
            ws_session(
                socket,
                s,
                principal,
                WsNoticeChannels {
                    events: receiver,
                    presence: presence_receiver,
                    drafts: drafts_receiver,
                },
                lease,
                shutdown,
            )
        })
        .into_response())
}

/// WebSocket close codes. Clients reconnect and resume on 4429, take a
/// snapshot on 4409, stop on 4401, and upgrade on 4426.
mod close {
    pub const INVALID_HELLO: u16 = 4400;
    pub const REVOKED: u16 = 4401;
    pub const HELLO_TIMEOUT: u16 = 4408;
    pub const RESYNC_REQUIRED: u16 = 4409;
    pub const UNSUPPORTED_VERSION: u16 = 4426;
    pub const BACKPRESSURE: u16 = 4429;
    pub const SERVER_ERROR: u16 = 1011;
}
pub(in crate::api) const WS_PROTOCOL_VERSION: u64 = 1;
pub(in crate::api) const WS_REPLAY_PAGE: i64 = 100;
/// Presence lease for adaptive sockets while no other device is responsive.
pub(in crate::api) const WS_IDLE_LEASE_SECONDS: i64 = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::api) enum HeartbeatAction {
    SendChallenge,
    Disconnect,
}

pub(in crate::api) fn heartbeat_action(has_outstanding_challenge: bool) -> HeartbeatAction {
    if has_outstanding_challenge {
        HeartbeatAction::Disconnect
    } else {
        HeartbeatAction::SendChallenge
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::api) enum KeepaliveMode {
    Fast,
    Idle,
}

impl KeepaliveMode {
    pub(in crate::api) fn interval(self, options: &TransportOptions) -> Duration {
        match self {
            Self::Fast => options.heartbeat_interval,
            Self::Idle => options.idle_heartbeat_interval,
        }
    }

    pub(in crate::api) fn lease_seconds(self) -> i64 {
        match self {
            Self::Fast => crate::presence::LEASE_SECONDS,
            Self::Idle => WS_IDLE_LEASE_SECONDS,
        }
    }
}

pub(in crate::api) fn keepalive_mode(adaptive: bool, peers: bool) -> KeepaliveMode {
    if adaptive && !peers {
        KeepaliveMode::Idle
    } else {
        KeepaliveMode::Fast
    }
}

/// Delay before the next heartbeat challenge. The idle interval is used only while this
/// socket's current lease was written at the idle length; otherwise the lease (60 s, or 120 s
/// after an idle renewal) could expire before the idle tick and hide a live socket.
pub(in crate::api) fn heartbeat_delay(
    mode: KeepaliveMode,
    idle_lease_held: bool,
    options: &TransportOptions,
) -> Duration {
    match mode {
        KeepaliveMode::Idle if idle_lease_held => mode.interval(options),
        _ => KeepaliveMode::Fast.interval(options),
    }
}

/// A failed peer lookup selects fast mode (`peers` true) and is logged.
pub(in crate::api) fn peers_or_fast(lookup: Result<bool, sqlx::Error>) -> bool {
    lookup.unwrap_or_else(|error| {
        crate::presence::warn_unavailable("peer_lookup", &error);
        true
    })
}

pub(in crate::api) async fn current_keepalive_peers(
    state: &ApiState,
    principal: &Principal,
) -> bool {
    peers_or_fast(
        crate::presence::peer_connected(&state.db, principal.vault, principal.device).await,
    )
}

pub(in crate::api) async fn refresh_keepalive_peers(
    socket: &mut WebSocket,
    state: &ApiState,
    principal: &Principal,
    options: &TransportOptions,
    peers: &mut bool,
    recheck: &mut std::pin::Pin<Box<tokio::time::Sleep>>,
) -> Result<(), WsStop> {
    let updated_peers = current_keepalive_peers(state, principal).await;
    if updated_peers == *peers {
        return Ok(());
    }
    let was_peers = *peers;
    *peers = updated_peers;
    let mode = keepalive_mode(true, updated_peers);
    send_keepalive_frame(socket, options, mode.interval(options), updated_peers).await?;
    if !was_peers && updated_peers {
        // Outstanding-challenge rule at a pull-in: the next tick is at most FAST away and
        // applies the ordinary rule. A challenge sent in idle mode that is still unanswered
        // then disconnects the socket, the same allowance a fast-mode socket gets. The frame
        // above reports the interval of the new mode; the real next frame is no later.
        let deadline = tokio::time::Instant::now() + KeepaliveMode::Fast.interval(options);
        if deadline < recheck.deadline() {
            recheck.as_mut().reset(deadline);
        }
    }
    Ok(())
}

pub(in crate::api) const WS_TERMINAL_WRITE_TIMEOUT: Duration = Duration::from_secs(1);

pub(in crate::api) async fn bounded_ws_terminal(write: impl std::future::Future<Output = ()>) {
    let _ = tokio::time::timeout(WS_TERMINAL_WRITE_TIMEOUT, write).await;
}

pub(in crate::api) async fn ws_close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    bounded_ws_terminal(async {
        let _ = socket
            .send(Message::Close(Some(CloseFrame {
                code,
                reason: Utf8Bytes::from_static(reason),
            })))
            .await;
    })
    .await;
}

/// Why a socket stopped; mapped to one close code.
pub(in crate::api) enum WsStop {
    PolicyDenied,
    Revoked,
    Resync(sync::Resync),
    Backpressure,
    Database,
    Disconnected,
}

impl WsStop {
    pub(in crate::api) async fn close(self, socket: &mut WebSocket) {
        bounded_ws_terminal(async {
            match self {
                Self::PolicyDenied => ws_close(socket, 1008, "access_denied").await,
                Self::Revoked => ws_close(socket, close::REVOKED, "revoked").await,
                Self::Resync(resync) => {
                    let _ = socket.send(Message::Text(resync.ws_frame().into())).await;
                    ws_close(socket, close::RESYNC_REQUIRED, "resync_required").await;
                }
                Self::Backpressure => ws_close(socket, close::BACKPRESSURE, "backpressure").await,
                Self::Database => {
                    ws_close(socket, close::SERVER_ERROR, "database_unavailable").await
                }
                Self::Disconnected => {}
            }
        })
        .await;
    }
}

pub(in crate::api) enum HelloError {
    /// The client went away; there is nobody to send a close frame to.
    Disconnected,
    Rejected(u16, &'static str),
}

/// Reads the client hello within the configured timeout. Pings and pongs are
/// ignored; any other frame is a protocol error.
pub(in crate::api) async fn read_hello(
    socket: &mut WebSocket,
    timeout: Duration,
) -> Result<(i64, bool), HelloError> {
    use HelloError::Rejected;
    let deadline = tokio::time::Instant::now() + timeout;
    let text = loop {
        match tokio::time::timeout_at(deadline, socket.recv()).await {
            Err(_) => return Err(Rejected(close::HELLO_TIMEOUT, "hello_timeout")),
            Ok(Some(Ok(Message::Text(text)))) => break text,
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
            Ok(Some(Ok(Message::Binary(_)))) => {
                return Err(Rejected(close::INVALID_HELLO, "invalid_hello"));
            }
            Ok(Some(Ok(Message::Close(_)) | Err(_)) | None) => {
                return Err(HelloError::Disconnected);
            }
        }
    };
    let hello: Value =
        serde_json::from_str(&text).map_err(|_| Rejected(close::INVALID_HELLO, "invalid_hello"))?;
    match hello.get("protocol_version").and_then(Value::as_u64) {
        Some(WS_PROTOCOL_VERSION) => {}
        Some(_) => {
            return Err(Rejected(
                close::UNSUPPORTED_VERSION,
                "unsupported_protocol_version",
            ));
        }
        None => return Err(Rejected(close::INVALID_HELLO, "invalid_hello")),
    }
    let cursor = hello
        .get("resume_cursor")
        .and_then(Value::as_str)
        .and_then(|cursor| sync::parse_cursor(cursor).ok())
        .ok_or(Rejected(close::INVALID_HELLO, "invalid_hello"))?;
    Ok((
        cursor,
        hello.get("keepalive").and_then(Value::as_str) == Some("adaptive"),
    ))
}

/// Broadcast receivers that carry commit, presence, and draft notices to one socket.
pub(in crate::api) struct WsNoticeChannels {
    events: tokio::sync::broadcast::Receiver<(Uuid, i64)>,
    presence: tokio::sync::broadcast::Receiver<Uuid>,
    drafts: tokio::sync::broadcast::Receiver<Uuid>,
}

pub(in crate::api) async fn ws_session(
    socket: WebSocket,
    state: ApiState,
    principal: Principal,
    channels: WsNoticeChannels,
    lease: Option<crate::serving::ConnectionLease>,
    shutdown: Option<tokio::sync::watch::Receiver<bool>>,
) {
    let _connection = peppy_apm::connection();
    ws_session_inner(socket, state, principal, channels, shutdown).await;
    drop(lease);
}

pub(in crate::api) async fn ws_session_inner(
    mut socket: WebSocket,
    state: ApiState,
    principal: Principal,
    channels: WsNoticeChannels,
    mut shutdown: Option<tokio::sync::watch::Receiver<bool>>,
) {
    let WsNoticeChannels {
        events: mut notices,
        presence: mut presence_notices,
        drafts: mut drafts_notices,
    } = channels;
    let options = Arc::clone(&state.options);
    let (mut cursor, adaptive_keepalive) =
        match read_hello(&mut socket, options.hello_timeout).await {
            Ok(hello) => hello,
            Err(HelloError::Disconnected) => return,
            Err(HelloError::Rejected(code, reason)) => {
                return ws_close(&mut socket, code, reason).await;
            }
        };
    if authorize(&state, &principal, Operation::Sync)
        .await
        .is_err()
    {
        return WsStop::PolicyDenied.close(&mut socket).await;
    }
    let (high_water, replay_floor) = match sync::position(&state.db, principal.vault, cursor).await
    {
        Ok(Ok(marks)) => marks,
        Ok(Err(resync)) => return WsStop::Resync(resync).close(&mut socket).await,
        Err(error) => {
            tracing::warn!(error_kind = %error, "websocket handshake position failed");
            return WsStop::Database.close(&mut socket).await;
        }
    };
    sync::record_device_cursor(
        &state.db,
        principal.vault,
        principal.device,
        cursor,
        false,
        true,
    )
    .await;
    let mut peers = adaptive_keepalive && current_keepalive_peers(&state, &principal).await;
    // Negotiation acknowledgment: the server's version, the accepted resume
    // point and current watermarks, then replay frames follow.
    let mut ready = json!({
        "type": "ready",
        "protocol_version": WS_PROTOCOL_VERSION,
        "resume_cursor": cursor.to_string(),
        "high_water_cursor": high_water.to_string(),
        "replay_floor_cursor": replay_floor.to_string(),
        "frame_types": ["ready", "event", "resync_required", "presence_changed", "drafts_changed"],
    });
    if adaptive_keepalive {
        ready["keepalive"] = json!({
            "interval_ms": keepalive_mode(adaptive_keepalive, peers).interval(&options).as_millis() as u64,
            "peers": peers,
        });
        if let Some(frame_types) = ready["frame_types"].as_array_mut() {
            frame_types.push(json!("keepalive"));
        }
    }
    if let Err(stop) = send_frame(&mut socket, ready.to_string(), options.send_timeout).await {
        return stop.close(&mut socket).await;
    }
    if let Err(stop) = send_replay(&mut socket, &state, &principal, &mut cursor).await {
        return stop.close(&mut socket).await;
    }
    let connection_id = Uuid::new_v4();
    let presence_active = match scope::begin(&state.db, principal.vault).await {
        Ok(mut tx) => {
            match crate::presence::open(&mut tx, principal.vault, principal.device, connection_id)
                .await
            {
                Ok(()) => tx.commit().await.is_ok(),
                Err(error) => {
                    tracing::debug!(%error, "presence socket lease unavailable");
                    false
                }
            }
        }
        Err(error) => {
            tracing::debug!(%error, "presence socket scope unavailable");
            false
        }
    };
    // A pending row is intentionally not advertised; the first challenge Pong
    // performs the connected transition.
    let mut recheck = Box::pin(tokio::time::sleep(Duration::ZERO));
    let mut challenge: Option<Vec<u8>> = None;
    // `open` wrote a 60 s lease, so no idle-length lease exists until a renewal at the idle length.
    let mut idle_lease_held = false;
    // Broadcast is only a latency hint; committed rows are the durable source.
    let mut durable_replay = tokio::time::interval(options.durable_replay_interval);
    durable_replay.tick().await;
    let mut draft_hint_coalescer = DraftHintCoalescer::default();
    let mut draft_hint_cooldown = Box::pin(tokio::time::sleep(Duration::from_secs(3_600)));
    loop {
        let stop = tokio::select! {
            _ = wait_for_shutdown(&mut shutdown) => WsStop::Disconnected,
            _ = &mut recheck => {
                if adaptive_keepalive {
                    peers = current_keepalive_peers(&state, &principal).await;
                }
                match still_active(&state, &principal).await {
                    Ok(true) => {
                        if authorize(&state, &principal, Operation::Sync).await.is_err() {
                            WsStop::PolicyDenied
                        } else {
                            match heartbeat_action(challenge.is_some()) {
                                HeartbeatAction::Disconnect => WsStop::Disconnected,
                                HeartbeatAction::SendChallenge => {
                                    let token = Uuid::new_v4().as_bytes().to_vec();
                                    match tokio::time::timeout(options.send_timeout, socket.send(Message::Ping(token.clone().into()))).await {
                                        Ok(Ok(())) => {
                                            challenge = Some(token);
                                            // The keepalive frame reports the delay armed here,
                                            // so a reported interval is never shorter than the real gap.
                                            let delay = heartbeat_delay(
                                                keepalive_mode(adaptive_keepalive, peers),
                                                idle_lease_held,
                                                &options,
                                            );
                                            if adaptive_keepalive
                                                && let Err(stop) = send_keepalive_frame(&mut socket, &options, delay, peers).await
                                            {
                                                stop
                                            } else {
                                                recheck.as_mut().reset(tokio::time::Instant::now() + delay);
                                                continue;
                                            }
                                        }
                                        Ok(Err(_)) | Err(_) => WsStop::Disconnected,
                                    }
                                }
                            }
                        }
                    }
                    Ok(false) => {
                        if presence_active { close_presence(&state, &principal, connection_id).await; }
                        return ws_close(&mut socket, close::REVOKED, "revoked").await
                    }
                    Err(error) => {
                        tracing::warn!(error_kind = %error, "websocket revocation recheck failed");
                        WsStop::Database
                    }
                }
            },
            _ = durable_replay.tick() => match send_replay(&mut socket, &state, &principal, &mut cursor).await {
                Ok(()) => continue,
                Err(stop) => stop,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                    if presence_active { close_presence(&state, &principal, connection_id).await; }
                    return
                },
                Some(Ok(Message::Text(_))) | Some(Ok(Message::Binary(_))) => {
                    if presence_active { close_presence(&state, &principal, connection_id).await; }
                    return ws_close(&mut socket, close::INVALID_HELLO, "unexpected_client_frame").await;
                }
                Some(Ok(Message::Ping(_))) => continue,
                // Only a Pong after the authenticated session's control pings
                // proves the peer is responsive; client traffic alone is not a lease.
                Some(Ok(Message::Pong(payload))) => {
                    if challenge.as_ref().is_some_and(|token| token.as_slice() == payload.as_ref()) {
                        challenge = None;
                        let lease_mode = keepalive_mode(adaptive_keepalive, peers);
                        // Only a committed renewal at the idle length earns the idle interval.
                        idle_lease_held = false;
                        if presence_active
                            && let Ok(mut tx) = scope::begin(&state.db, principal.vault).await
                            && let Ok(changed) = crate::presence::renew(
                                &mut tx,
                                principal.vault,
                                principal.device,
                                connection_id,
                                lease_mode.lease_seconds(),
                            )
                            .await
                            && tx.commit().await.is_ok()
                        {
                            idle_lease_held = lease_mode == KeepaliveMode::Idle;
                            if changed {
                                let _ = state.presence_changed.send(principal.vault);
                            }
                        }
                    }
                    continue
                },
            },
            notice = notices.recv() => match notice {
                // Hints at or below the delivered cursor are already satisfied.
                Ok((vault, hinted)) if vault == principal.vault && hinted > cursor => {
                    match send_replay(&mut socket, &state, &principal, &mut cursor).await {
                        Ok(()) => continue,
                        Err(stop) => stop,
                    }
                }
                Ok(_) => continue,
                // Missed hints are recovered from committed rows, not by
                // disconnecting every lagging socket at once.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    match send_replay(&mut socket, &state, &principal, &mut cursor).await {
                        Ok(()) => continue,
                        Err(stop) => stop,
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    if presence_active { close_presence(&state, &principal, connection_id).await; }
                    return
                },
            },
            presence = presence_notices.recv() => match presence {
                Ok(vault) if vault == principal.vault => {
                    let refreshed = if adaptive_keepalive {
                        refresh_keepalive_peers(
                            &mut socket, &state, &principal, &options, &mut peers, &mut recheck,
                        ).await
                    } else {
                        Ok(())
                    };
                    match refreshed {
                        Err(stop) => stop,
                        Ok(()) => {
                            if send_frame(&mut socket, json!({"type":"presence_changed"}).to_string(), options.send_timeout).await.is_err() {
                                WsStop::Disconnected
                            } else {
                                continue
                            }
                        }
                    }
                }
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) if adaptive_keepalive => {
                    if let Err(stop) = refresh_keepalive_peers(
                        &mut socket, &state, &principal, &options, &mut peers, &mut recheck,
                    ).await {
                        stop
                    } else {
                        continue
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    if presence_active { close_presence(&state, &principal, connection_id).await; }
                    return
                },
            },
            draft_notice = drafts_notices.recv() => {
                match draft_notice {
                    Ok(vault) if vault == principal.vault => {}
                    Ok(_) => continue,
                    // The channel carries hints only; after lag, one local hint
                    // is enough to prompt the receiver to pull its durable state.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        if presence_active { close_presence(&state, &principal, connection_id).await; }
                        return
                    }
                }
                if !draft_hint_coalescer.notice(tokio::time::Instant::now()) {
                    continue;
                }
                if send_frame(&mut socket, json!({"type":"drafts_changed"}).to_string(), options.send_timeout).await.is_err() {
                    WsStop::Disconnected
                } else {
                    let cooldown_until = draft_hint_coalescer.sent(tokio::time::Instant::now());
                    draft_hint_cooldown.as_mut().reset(cooldown_until);
                    continue
                }
            },
            _ = &mut draft_hint_cooldown, if draft_hint_coalescer.cooling_down() => {
                if !draft_hint_coalescer.timeout_expired(tokio::time::Instant::now()) {
                    continue;
                }
                if send_frame(&mut socket, json!({"type":"drafts_changed"}).to_string(), options.send_timeout).await.is_err() {
                    WsStop::Disconnected
                } else {
                    let cooldown_until = draft_hint_coalescer.sent(tokio::time::Instant::now());
                    draft_hint_cooldown.as_mut().reset(cooldown_until);
                    continue
                }
            },
        };
        if presence_active {
            close_presence(&state, &principal, connection_id).await;
        }
        return stop.close(&mut socket).await;
    }
}

pub(in crate::api) async fn wait_for_shutdown(
    shutdown: &mut Option<tokio::sync::watch::Receiver<bool>>,
) {
    let Some(shutdown) = shutdown else {
        std::future::pending().await
    };
    if *shutdown.borrow() {
        return;
    }
    let _ = shutdown.changed().await;
}

pub(in crate::api) async fn close_presence(
    state: &ApiState,
    principal: &Principal,
    connection_id: Uuid,
) {
    if crate::presence::close(&state.db, principal.vault, connection_id)
        .await
        .unwrap_or(false)
    {
        let _ = state.presence_changed.send(principal.vault);
    }
}
pub(in crate::api) async fn still_active(
    state: &ApiState,
    p: &Principal,
) -> Result<bool, sqlx::Error> {
    let mut tx = scope::begin(&state.db, p.vault).await?;
    let active = sqlx::query_scalar::<_, i32>("SELECT 1 FROM devices d JOIN device_credentials c ON c.vault_id=d.vault_id AND c.device_id=d.device_id WHERE d.vault_id=$1 AND d.device_id=$2 AND c.token_digest=$3 AND d.revoked_at IS NULL AND c.revoked_at IS NULL")
        .bind(p.vault)
        .bind(p.device)
        .bind(&p.token_digest)
        .fetch_optional(&mut *tx)
        .await?
        .is_some();
    tx.commit().await?;
    Ok(active)
}
pub(in crate::api) async fn send_frame(
    socket: &mut WebSocket,
    frame: String,
    timeout: Duration,
) -> Result<(), WsStop> {
    match peppy_apm::child(
        peppy_apm::Operation::WsMessage,
        tokio::time::timeout(timeout, socket.send(Message::Text(frame.into()))),
        |result| {
            if matches!(result, Ok(Ok(()))) {
                peppy_apm::Outcome::Ok
            } else {
                peppy_apm::Outcome::Error
            }
        },
    )
    .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(WsStop::Disconnected),
        Err(_) => Err(WsStop::Backpressure),
    }
}

/// Sends a keepalive frame. Invariant: a reported interval is never shorter than the time to
/// the next frame. Clients treat `2 * interval_ms + 10 s` of silence as a dead socket, so a
/// frame reports the delay actually armed for the next Ping, or the mode's interval where the
/// next frame is only pulled in no later than that interval.
pub(in crate::api) async fn send_keepalive_frame(
    socket: &mut WebSocket,
    options: &TransportOptions,
    interval: Duration,
    peers: bool,
) -> Result<(), WsStop> {
    send_frame(
        socket,
        json!({
            "type": "keepalive",
            "interval_ms": interval.as_millis() as u64,
            "peers": peers,
        })
        .to_string(),
        options.send_timeout,
    )
    .await
}
/// Sends every retained committed row after `cursor`, page by page, from the
/// durable log. Any retention or rollback mismatch becomes a typed resync.
pub(in crate::api) async fn send_replay(
    socket: &mut WebSocket,
    state: &ApiState,
    principal: &Principal,
    cursor: &mut i64,
) -> Result<(), WsStop> {
    loop {
        match still_active(state, principal).await {
            Ok(true) => {}
            Ok(false) => return Err(WsStop::Revoked),
            Err(error) => {
                tracing::warn!(error_kind = %error, "websocket replay revalidation failed");
                return Err(WsStop::Database);
            }
        }
        if authorize(state, principal, Operation::Sync).await.is_err() {
            return Err(WsStop::PolicyDenied);
        }
        let rows =
            match sync::replay_page(&state.db, principal.vault, *cursor, WS_REPLAY_PAGE).await {
                Ok(sync::ReplayPage::Rows { rows, .. }) => rows,
                Ok(sync::ReplayPage::Resync(resync)) => return Err(WsStop::Resync(resync)),
                Err(error) => {
                    tracing::warn!(error_kind = %error, "websocket replay failed");
                    return Err(WsStop::Database);
                }
            };
        if rows.is_empty() {
            return Ok(());
        }
        for record in rows {
            let next = record.cursor;
            let frame = serde_json::to_string(&sync::EventFrame::new(record))
                .map_err(|_| WsStop::Database)?;
            send_frame(socket, frame, state.options.send_timeout).await?;
            *cursor = next;
        }
    }
}
