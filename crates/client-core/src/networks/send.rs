//! Outbound network sends (ADR §6, A5, B2, C9). A requester queues a request; the registered
//! connector takes one attempt and publishes the result. Apply rules for requests and results
//! live in `apply.rs`.

use super::apply::{self, Outcome};
use super::payload::{
    NetworkSendOutcome, NetworkSendRefusal, NetworkSendRequest, NetworkSendResult,
};
use super::store::{LOCAL_CURSOR, authorizing_registration, wire_string};
use crate::{
    Client, Ctx, EnvelopePurpose, Error, PrivatePayload, enqueue, ensure_recovery_complete,
    notifications, parse, to_i64,
};
use peppy_domain::{ConversationId, MessageId};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

/// A request may be attempted for this long after it was queued (ADR §6).
const NETWORK_SEND_TTL_MS: i64 = 600_000;
/// Clock skew tolerated between the requester and the connector (ADR §6).
const NETWORK_SEND_SKEW_MS: i64 = 120_000;

/// What `begin_network_send_attempt` decided for a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetworkSendBegin {
    /// The one attempt is recorded durably. Perform the send, then record its result.
    Begin(NetworkSendRequest),
    /// No attempt was taken. A terminal refusal is also published as `not_sent`.
    Refused(NetworkSendRefusal),
    /// An attempt already exists for this request, so it is never sent again.
    AlreadyAttempted,
}

/// The request columns the connector needs to decide an attempt.
struct StoredRequest {
    conversation_id: String,
    network: String,
    account_id: String,
    connector: String,
    body: String,
    reply_to_message_id: Option<String>,
    requested_at_ms: i64,
    key_epoch: u32,
    from_snapshot: bool,
    state: String,
}

impl Client {
    /// Queues a send from a non-connector device of this vault. Returns the request id.
    pub fn queue_network_send(
        &self,
        conversation_id: &str,
        body: &str,
        reply_to_message_id: Option<&str>,
    ) -> Result<String, Error> {
        let conversation_id: ConversationId = parse(conversation_id)?;
        let reply_to_message_id: Option<MessageId> = reply_to_message_id.map(parse).transpose()?;
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        let epoch = active_epoch(&ctx)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (network, account_id, remote_ref): (String, String, String) = tx
            .query_row(
                "SELECT network,account_id,remote_ref FROM network_conversations WHERE conversation_id=?",
                [conversation_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(Error::InvalidRequest("network conversation"))?;
        let (connector, state): (String, String) = tx
            .query_row(
                "SELECT producer_device_id,state FROM network_accounts WHERE network=? AND account_id=?",
                params![network, account_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(Error::InvalidRequest("network account"))?;
        if state != "connected" {
            return Err(Error::InvalidRequest("network account"));
        }
        if connector == ctx.device_id.to_string()
            || authorizing_registration(&tx, &connector, &network, LOCAL_CURSOR)?.is_none()
        {
            return Err(Error::InvalidRequest("network connector"));
        }
        let request = NetworkSendRequest {
            request_id: Uuid::now_v7(),
            conversation_id,
            conversation_ref: remote_ref,
            network,
            account_id,
            connector_device_id: parse(&connector)?,
            body: body.to_owned(),
            reply_to_message_id,
            requested_at_ms: notifications::now_ms(),
        };
        request.validate()?;
        let request_id = request.request_id;
        let payload = PrivatePayload::NetworkSendRequest(request);
        let (_, sequence) = enqueue(&tx, &ctx, EnvelopePurpose::Event, None, None, &payload)?;
        if apply::record(
            &tx,
            &payload,
            ctx.device_id,
            to_i64(sequence)?,
            LOCAL_CURSOR,
            epoch,
            false,
        )? != Outcome::Applied
        {
            return Err(Error::InvalidRequest("network send"));
        }
        tx.commit()?;
        Ok(request_id.to_string())
    }

    /// Requests this connector may attempt now. It first settles the attempts left unfinished by an
    /// earlier process to `unknown`, then refuses expired or retired requests. Call it at connector
    /// startup, before any attempt is begun: it would also settle an attempt still in flight.
    pub fn pending_network_send_jobs(&self) -> Result<Vec<String>, Error> {
        let mut guard = self.lock()?;
        let (conn, ctx) = guard.parts();
        let epoch = active_epoch(&ctx)?;
        let now = notifications::now_ms();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        settle_unfinished_attempts(&tx, &ctx)?;
        settle_snapshot_requests(&tx, &ctx)?;
        expire_stale_requests(&tx, &ctx, epoch, now)?;
        let jobs = tx
            .prepare(
                "SELECT r.request_id FROM network_send_requests r
                 WHERE r.connector_device_id=? AND r.state='sending' AND r.from_snapshot=0 AND r.key_epoch=?
                 AND r.requested_at_ms>? AND r.requested_at_ms<=?
                 AND NOT EXISTS(SELECT 1 FROM network_send_attempts a WHERE a.request_id=r.request_id)
                 ORDER BY r.requested_at_ms,r.rowid",
            )?
            .query_map(
                params![
                    ctx.device_id.to_string(),
                    epoch,
                    now - NETWORK_SEND_TTL_MS,
                    now + NETWORK_SEND_SKEW_MS
                ],
                |row| row.get(0),
            )?
            .collect::<Result<Vec<String>, _>>()?;
        tx.commit()?;
        Ok(jobs)
    }

    /// Requests this connector may take an attempt at now, oldest first, at most `limit`. First it
    /// settles, as `not_sent{expired}`, the open unattempted requests that are now outside their
    /// window or on a retired epoch, so a request that expired while the connector was offline
    /// does not stay `sending` until a restart. Attempted requests are never settled here. Lists
    /// open, unattempted, unexpired requests on the active epoch that were not learned from a
    /// snapshot. `begin_network_send_attempt` still makes the decision. Empty while a restored
    /// gateway holds the restore guard.
    pub fn sendable_network_send_requests(&self, limit: usize) -> Result<Vec<String>, Error> {
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        let epoch = active_epoch(&ctx)?;
        if crate::restore_guarded(conn)? {
            return Ok(Vec::new());
        }
        let now = notifications::now_ms();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        expire_stale_requests(&tx, &ctx, epoch, now)?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let sendable = tx.prepare(
            "SELECT r.request_id FROM network_send_requests r
             WHERE r.connector_device_id=? AND r.state='sending' AND r.from_snapshot=0 AND r.key_epoch=?
             AND r.requested_at_ms>? AND r.requested_at_ms<=?
             AND NOT EXISTS(SELECT 1 FROM network_send_attempts a WHERE a.request_id=r.request_id)
             ORDER BY r.requested_at_ms,r.rowid LIMIT ?",
        )?
        .query_map(
            params![
                ctx.device_id.to_string(),
                epoch,
                now - NETWORK_SEND_TTL_MS,
                now + NETWORK_SEND_SKEW_MS,
                limit
            ],
            |row| row.get(0),
        )?
        .collect::<Result<Vec<String>, _>>()?;
        tx.commit()?;
        Ok(sendable)
    }

    /// The conversation ref and remote id of a stored message, for a reply quote. `None` when the
    /// message is not stored in `conversation_id`.
    pub fn network_message_remote_ref(
        &self,
        conversation_id: ConversationId,
        message_id: MessageId,
    ) -> Result<Option<(String, String)>, Error> {
        let mut guard = self.lock()?;
        let (conn, _ctx) = guard.parts();
        conn.query_row(
            "SELECT c.remote_ref, m.remote_id FROM network_messages m
             JOIN network_conversations c ON c.conversation_id=m.conversation_id
             WHERE m.message_id=? AND m.conversation_id=?",
            params![message_id.to_string(), conversation_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(Error::from)
    }

    /// Takes the one attempt for a request, or refuses it. The attempt is durable before this
    /// returns. An attempt left open by a crash is settled `unknown` by `pending_network_send_jobs`
    /// and is never retried.
    pub fn begin_network_send_attempt(&self, request_id: &str) -> Result<NetworkSendBegin, Error> {
        let request_id: Uuid = parse(request_id)?;
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        let epoch = active_epoch(&ctx)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let decision = begin_in(&tx, &ctx, request_id, epoch, notifications::now_ms())?;
        tx.commit()?;
        Ok(decision)
    }

    /// Finishes the one attempt of a request this connector owns and publishes its result. A
    /// second result for the same attempt is ignored.
    pub fn record_network_send_result(
        &self,
        request_id: &str,
        outcome: NetworkSendOutcome,
        refusal: Option<NetworkSendRefusal>,
        remote_id: Option<&str>,
    ) -> Result<(), Error> {
        let request_id: Uuid = parse(request_id)?;
        if (outcome == NetworkSendOutcome::NotSent) != refusal.is_some() {
            return Err(Error::InvalidRequest("network send result"));
        }
        let remote_id = remote_id.map(str::to_owned);
        NetworkSendResult {
            request_id,
            outcome,
            refusal,
            remote_id: remote_id.clone(),
            settled_at_ms: notifications::now_ms(),
        }
        .validate()?;
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let request = request_id.to_string();
        let finished: Option<Option<i64>> = tx
            .query_row(
                "SELECT a.finished_at_ms FROM network_send_attempts a JOIN network_send_requests r ON r.request_id=a.request_id
                 WHERE a.request_id=? AND r.connector_device_id=?",
                params![request, ctx.device_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(finished) = finished else {
            return Err(Error::NotFound);
        };
        if finished.is_none() {
            tx.execute(
                "UPDATE network_send_attempts SET finished_at_ms=?,outcome=? WHERE request_id=?",
                params![notifications::now_ms(), outcome_code(outcome), request],
            )?;
            record_result(&tx, &ctx, request_id, outcome, refusal, remote_id)?;
        }
        Ok(tx.commit()?)
    }
}

fn active_epoch(ctx: &Ctx) -> Result<u32, Error> {
    ctx.active_epoch
        .filter(|epoch| ctx.keys.contains_key(epoch))
        .ok_or(Error::KeysUnavailable)
}

fn outcome_code(outcome: NetworkSendOutcome) -> &'static str {
    match outcome {
        NetworkSendOutcome::Sent => "sent",
        NetworkSendOutcome::Failed => "failed",
        NetworkSendOutcome::Unknown => "unknown",
        NetworkSendOutcome::NotSent => "not_sent",
    }
}

fn stored_request(conn: &Connection, request: &str) -> Result<Option<StoredRequest>, Error> {
    conn.query_row(
        "SELECT conversation_id,network,account_id,connector_device_id,body,reply_to_message_id,requested_at_ms,key_epoch,from_snapshot,state
         FROM network_send_requests WHERE request_id=?",
        [request],
        |row| {
            Ok(StoredRequest {
                conversation_id: row.get(0)?,
                network: row.get(1)?,
                account_id: row.get(2)?,
                connector: row.get(3)?,
                body: row.get(4)?,
                reply_to_message_id: row.get(5)?,
                requested_at_ms: row.get(6)?,
                key_epoch: row.get(7)?,
                from_snapshot: row.get(8)?,
                state: row.get(9)?,
            })
        },
    )
    .optional()
    .map_err(Error::from)
}

fn attempt_exists(conn: &Connection, request: &str) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM network_send_attempts WHERE request_id=?)",
        [request],
        |row| row.get(0),
    )?)
}

/// The checks behind `begin_network_send_attempt`, run inside its transaction. Terminal refusals
/// are published as `not_sent`; snapshot-learned requests and requests not yet ready are refused
/// without a result.
fn begin_in(
    conn: &Connection,
    ctx: &Ctx,
    request_id: Uuid,
    epoch: u32,
    now: i64,
) -> Result<NetworkSendBegin, Error> {
    let request = request_id.to_string();
    let stored = stored_request(conn, &request)?.ok_or(Error::NotFound)?;
    if stored.connector != ctx.device_id.to_string() {
        return Ok(NetworkSendBegin::Refused(NetworkSendRefusal::Rejected));
    }
    if attempt_exists(conn, &request)? {
        return Ok(NetworkSendBegin::AlreadyAttempted);
    }
    // A restored gateway takes no new permits (`mark_restored_gateway`). Known attempts above
    // still report their state.
    if crate::restore_guarded(conn)? {
        return Ok(NetworkSendBegin::Refused(NetworkSendRefusal::Expired));
    }
    if stored.from_snapshot || stored.state != "sending" {
        return Ok(NetworkSendBegin::Refused(NetworkSendRefusal::Expired));
    }
    if stored.key_epoch != epoch || is_outside_window(stored.requested_at_ms, now) {
        record_result(
            conn,
            ctx,
            request_id,
            NetworkSendOutcome::NotSent,
            Some(NetworkSendRefusal::Expired),
            None,
        )?;
        return Ok(NetworkSendBegin::Refused(NetworkSendRefusal::Expired));
    }
    if !own_capability_published(conn, ctx, epoch)? {
        return Ok(NetworkSendBegin::Refused(NetworkSendRefusal::Busy));
    }
    let refuse = |refusal: NetworkSendRefusal| -> Result<NetworkSendBegin, Error> {
        record_result(
            conn,
            ctx,
            request_id,
            NetworkSendOutcome::NotSent,
            Some(refusal),
            None,
        )?;
        Ok(NetworkSendBegin::Refused(refusal))
    };
    let Some(remote_ref) = conn
        .query_row(
            "SELECT remote_ref FROM network_conversations WHERE conversation_id=?",
            [&stored.conversation_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return refuse(NetworkSendRefusal::ConversationUnavailable);
    };
    let account: Option<(String, String)> = conn
        .query_row(
            "SELECT producer_device_id,state FROM network_accounts WHERE network=? AND account_id=?",
            params![stored.network, stored.account_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let own = ctx.device_id.to_string();
    let active =
        matches!(&account, Some((producer, state)) if *producer == own && state == "connected");
    if !active {
        return refuse(NetworkSendRefusal::AccountUnavailable);
    }
    if authorizing_registration(conn, &own, &stored.network, LOCAL_CURSOR)?.is_none() {
        return refuse(NetworkSendRefusal::Rejected);
    }
    conn.execute(
        "INSERT INTO network_send_attempts(request_id,begun_at_ms) VALUES(?,?)",
        params![request, now],
    )?;
    Ok(NetworkSendBegin::Begin(NetworkSendRequest {
        request_id,
        conversation_id: parse(&stored.conversation_id)?,
        conversation_ref: remote_ref,
        network: stored.network,
        account_id: stored.account_id,
        connector_device_id: ctx.device_id,
        body: stored.body,
        reply_to_message_id: stored
            .reply_to_message_id
            .as_deref()
            .map(parse)
            .transpose()?,
        requested_at_ms: stored.requested_at_ms,
    }))
}

/// True when a request's time is outside the window it may be attempted in (ADR §6, B2).
fn is_outside_window(requested_at_ms: i64, now: i64) -> bool {
    requested_at_ms <= now - NETWORK_SEND_TTL_MS || requested_at_ms > now + NETWORK_SEND_SKEW_MS
}

fn own_capability_published(conn: &Connection, ctx: &Ctx, epoch: u32) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM network_capabilities WHERE device_id=? AND version>=? AND key_epoch=?)",
        params![ctx.device_id.to_string(), super::capability::CURRENT_VERSION, epoch],
        |row| row.get(0),
    )?)
}

/// Requests whose attempt began but never finished (a restart or a crash mid-commit) are
/// `unknown`. The result is published, and the request is never retried.
fn settle_unfinished_attempts(conn: &Connection, ctx: &Ctx) -> Result<(), Error> {
    let unfinished: Vec<String> = conn
        .prepare(
            "SELECT a.request_id FROM network_send_attempts a JOIN network_send_requests r ON r.request_id=a.request_id
             WHERE a.finished_at_ms IS NULL AND r.connector_device_id=?",
        )?
        .query_map([ctx.device_id.to_string()], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for request in unfinished {
        conn.execute(
            "UPDATE network_send_attempts SET finished_at_ms=?,outcome='unknown' WHERE request_id=?",
            params![notifications::now_ms(), request],
        )?;
        record_result(
            conn,
            ctx,
            parse(&request)?,
            NetworkSendOutcome::Unknown,
            None,
            None,
        )?;
    }
    Ok(())
}

/// A snapshot-learned request for this connector that was never attempted here may have been sent
/// by an earlier incarnation, so it settles `unknown` (never `not_sent`) and is never attempted.
/// On a restored gateway every unattempted open request is settled the same way. The
/// `state='sending'` guard makes each request settle once.
fn settle_snapshot_requests(conn: &Connection, ctx: &Ctx) -> Result<(), Error> {
    let restored = crate::restore_guarded(conn)?;
    let snapshot: Vec<String> = conn
        .prepare(
            "SELECT r.request_id FROM network_send_requests r
             WHERE r.connector_device_id=? AND r.state='sending' AND (r.from_snapshot=1 OR ?2)
             AND NOT EXISTS(SELECT 1 FROM network_send_attempts a WHERE a.request_id=r.request_id)",
        )?
        .query_map(params![ctx.device_id.to_string(), restored], |row| {
            row.get(0)
        })?
        .collect::<Result<_, _>>()?;
    for request in snapshot {
        record_result(
            conn,
            ctx,
            parse(&request)?,
            NetworkSendOutcome::Unknown,
            None,
            None,
        )?;
    }
    Ok(())
}

/// Open requests that may no longer be attempted (expired, or from a retired epoch) are settled
/// `not_sent{expired}` and never attempted.
fn expire_stale_requests(conn: &Connection, ctx: &Ctx, epoch: u32, now: i64) -> Result<(), Error> {
    let stale: Vec<String> = conn
        .prepare(
            "SELECT r.request_id FROM network_send_requests r
             WHERE r.connector_device_id=? AND r.state='sending' AND r.from_snapshot=0
             AND (r.requested_at_ms<=? OR r.requested_at_ms>? OR r.key_epoch<>?)
             AND NOT EXISTS(SELECT 1 FROM network_send_attempts a WHERE a.request_id=r.request_id)",
        )?
        .query_map(
            params![
                ctx.device_id.to_string(),
                now - NETWORK_SEND_TTL_MS,
                now + NETWORK_SEND_SKEW_MS,
                epoch
            ],
            |row| row.get(0),
        )?
        .collect::<Result<_, _>>()?;
    for request in stale {
        record_result(
            conn,
            ctx,
            parse(&request)?,
            NetworkSendOutcome::NotSent,
            Some(NetworkSendRefusal::Expired),
            None,
        )?;
    }
    Ok(())
}

/// Moves a `sending` request to its terminal state and publishes the result. Applies the same
/// `state='sending'` guard as the journal, so only the first terminal outcome counts.
fn record_result(
    conn: &Connection,
    ctx: &Ctx,
    request_id: Uuid,
    outcome: NetworkSendOutcome,
    refusal: Option<NetworkSendRefusal>,
    remote_id: Option<String>,
) -> Result<(), Error> {
    let refusal_code = refusal.as_ref().map(wire_string).transpose()?;
    conn.execute(
        "UPDATE network_send_requests SET state=?,refusal=?,remote_id=?,updated_at_ms=? WHERE request_id=? AND state='sending'",
        params![
            outcome_code(outcome),
            refusal_code,
            remote_id,
            notifications::now_ms(),
            request_id.to_string()
        ],
    )?;
    let payload = PrivatePayload::NetworkSendResult(NetworkSendResult {
        request_id,
        outcome,
        refusal,
        remote_id,
        settled_at_ms: notifications::now_ms(),
    });
    enqueue(conn, ctx, EnvelopePurpose::Event, None, None, &payload)?;
    Ok(())
}
