//! Shared group rename ("rename for everyone"). A requester asks the group's link owner to rename
//! the RCS group. Unlike member changes there is no send fence and no refresh marker: a rename
//! never blocks sends, and its outcome is read back from the group's name revision.

use crate::{
    Client, Error, PrivatePayload, conversation_nicknames, enqueue, group_member_change,
    group_metadata, notifications, rcs_group,
};
use peppy_domain::{ConversationId, DeviceId, GroupNameChangeRequestId};
use peppy_protocol::EnvelopePurpose;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub const GROUP_NAME_CHANGE_TTL_MS: i64 = 120_000;
pub const GROUP_NAME_CHANGE_SETTLE_MS: i64 = 180_000;
static EXECUTOR_SESSION: std::sync::OnceLock<uuid::Uuid> = std::sync::OnceLock::new();

#[cfg(test)]
thread_local! {
    static TEST_EXECUTOR_SESSION: std::cell::Cell<Option<uuid::Uuid>> = const { std::cell::Cell::new(None) };
}

fn executor_session() -> uuid::Uuid {
    #[cfg(test)]
    if let Some(session) = TEST_EXECUTOR_SESSION.with(|value| value.get()) {
        return session;
    }
    *EXECUTOR_SESSION.get_or_init(uuid::Uuid::new_v4)
}

#[cfg(test)]
struct TestExecutorSession(Option<uuid::Uuid>);

#[cfg(test)]
impl TestExecutorSession {
    fn new() -> Self {
        Self(TEST_EXECUTOR_SESSION.with(|value| value.replace(Some(uuid::Uuid::new_v4()))))
    }
}

#[cfg(test)]
impl Drop for TestExecutorSession {
    fn drop(&mut self) {
        TEST_EXECUTOR_SESSION.with(|value| value.set(self.0));
    }
}

/// Discovery's predicate: this gateway's current, unfinished, attempt-less requester requests.
const PENDING_DISCOVERY_SQL: &str = "SELECT request_id FROM group_name_change_requests r WHERE target_gateway_id=? AND state='sending' AND from_snapshot=0 AND NOT EXISTS(SELECT 1 FROM group_name_change_attempts a WHERE a.request_id=r.request_id) ORDER BY requested_at_ms,rowid";

macro_rules! wire_enum {
    ($name:ident { $($variant:ident => $wire:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($variant),+ }
        impl $name {
            pub fn as_wire(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }
            pub fn from_wire(value: &str) -> Option<Self> {
                match value { $($wire => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

wire_enum!(GroupNameChangeState {
    Sending => "sending", NotDone => "not_done", Unknown => "unknown",
    Done => "done", Dismissed => "dismissed"
});
wire_enum!(GroupNameChangeRefusal {
    Expired => "expired", GroupUnavailable => "group_unavailable",
    LinkUnavailable => "link_unavailable", Rejected => "rejected", Busy => "busy"
});
wire_enum!(GroupNameChangeOutcome { Done => "done", NotDone => "not_done", Unknown => "unknown" });

use GroupNameChangeRefusal as Refusal;
use GroupNameChangeState as State;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupNameChangeSubmit {
    pub request_id: Option<GroupNameChangeRequestId>,
    pub refusal: Option<GroupNameChangeRefusal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnGroupNameChange {
    pub request_id: GroupNameChangeRequestId,
    pub name: String,
    pub state: GroupNameChangeState,
    pub refusal: Option<GroupNameChangeRefusal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupNameChangeJob {
    pub request_id: GroupNameChangeRequestId,
    pub conversation_id: ConversationId,
    pub google_conversation_id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupNameChangeAttemptDecision {
    Proceed(GroupNameChangeJob),
    Refused(GroupNameChangeRefusal),
    NotPending,
}

impl Client {
    pub fn publish_group_name_change_capability(&self, supported: bool) -> Result<(), Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let epoch = ctx.active_epoch.ok_or(Error::KeysUnavailable)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous: Option<bool> = tx
            .query_row(
                "SELECT supported FROM group_name_change_capabilities WHERE device_id=? AND key_epoch=?",
                params![ctx.device_id.to_string(), epoch],
                |row| row.get(0),
            )
            .optional()?;
        if previous != Some(supported) {
            let (_, sequence) = enqueue(
                &tx,
                &ctx,
                EnvelopePurpose::Event,
                None,
                None,
                &PrivatePayload::GroupNameChangeCapability { supported },
            )?;
            tx.execute(
                "INSERT INTO group_name_change_capabilities(device_id,supported,key_epoch,producer_sequence) \
                 VALUES(?,?,?,?) ON CONFLICT(device_id) DO UPDATE SET \
                 supported=excluded.supported,key_epoch=excluded.key_epoch, \
                 producer_sequence=excluded.producer_sequence",
                params![ctx.device_id.to_string(), supported, epoch, sequence as i64],
            )?;
        }
        Ok(tx.commit()?)
    }

    pub fn group_name_change_supported(
        &self,
        conversation_id: ConversationId,
    ) -> Result<bool, Error> {
        Ok(self.group_name_change_owner(conversation_id)?.is_some())
    }

    pub fn group_name_change_owner(
        &self,
        conversation_id: ConversationId,
    ) -> Result<Option<DeviceId>, Error> {
        let store = self.lock()?;
        supported_gateway(&store.conn, conversation_id, store.active_epoch)
    }

    pub fn request_group_name_change(
        &self,
        conversation_id: ConversationId,
        name: &str,
    ) -> Result<GroupNameChangeSubmit, Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(gateway) = supported_gateway(&tx, conversation_id, ctx.active_epoch)? else {
            return Ok(refused(GroupNameChangeRefusal::GroupUnavailable));
        };
        let epoch = ctx.active_epoch.ok_or(Error::KeysUnavailable)?;
        let Ok(Some(clean)) = conversation_nicknames::normalize_name_input(name) else {
            return Ok(refused(GroupNameChangeRefusal::Rejected));
        };
        if group_member_change::conversation_is_fenced(&tx, conversation_id)? {
            return Ok(refused(GroupNameChangeRefusal::Busy));
        }
        let now = notifications::now_ms();
        settle(&tx, conversation_id, ctx.device_id, now)?;
        let busy = settled_rows(&tx, conversation_id, ctx.device_id, now)?
            .iter()
            .any(|(_, settled)| settled.shown == State::Sending);
        if busy {
            tx.commit()?;
            return Ok(refused(GroupNameChangeRefusal::Busy));
        }
        let revision = group_metadata::name_revision(&tx, conversation_id)?.unwrap_or(0);
        let request_id = GroupNameChangeRequestId::new();
        tx.execute(
            "INSERT INTO group_name_change_requests(request_id,conversation_id,target_gateway_id,name,expected_name_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES(?,?,?,?,?,?,?,?,'sending',?,0,1)",
            params![request_id.to_string(), conversation_id.to_string(), gateway.to_string(), clean, revision, now, ctx.device_id.to_string(), epoch, now],
        )?;
        enqueue(
            &tx,
            &ctx,
            EnvelopePurpose::Event,
            None,
            None,
            &PrivatePayload::GroupNameChangeRequest {
                request_id,
                conversation_id,
                target_gateway_id: gateway,
                name: clean,
                expected_name_revision: revision,
                requested_at_ms: now,
                admission_key_epoch: Some(epoch),
            },
        )?;
        tx.commit()?;
        Ok(GroupNameChangeSubmit {
            request_id: Some(request_id),
            refusal: None,
        })
    }

    pub fn dismiss_group_name_change(
        &self,
        request_id: GroupNameChangeRequestId,
    ) -> Result<(), Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let conversation: Option<String> = tx
            .query_row(
                "SELECT conversation_id FROM group_name_change_requests WHERE request_id=? AND requester_device_id=?",
                params![request_id.to_string(), ctx.device_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(conversation) = conversation {
            settle(
                &tx,
                crate::parse(&conversation)?,
                ctx.device_id,
                notifications::now_ms(),
            )?;
        }
        let state: Option<String> = tx
            .query_row(
                "SELECT state FROM group_name_change_requests WHERE request_id=? AND requester_device_id=?",
                params![request_id.to_string(), ctx.device_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if state.as_deref() == Some("sending") {
            return Err(Error::InvalidRequest("request is sending"));
        }
        tx.execute(
            "UPDATE group_name_change_requests SET state='dismissed',updated_at_ms=? WHERE request_id=? AND requester_device_id=? AND state IN ('not_done','unknown')",
            params![notifications::now_ms(), request_id.to_string(), ctx.device_id.to_string()],
        )?;
        Ok(tx.commit()?)
    }

    pub fn own_group_name_change(
        &self,
        conversation_id: ConversationId,
    ) -> Result<Option<OwnGroupNameChange>, Error> {
        let store = self.lock()?;
        let rows = settled_rows(
            &store.conn,
            conversation_id,
            store.config.device_id,
            notifications::now_ms(),
        )?;
        Ok(newest_projection(rows))
    }

    pub fn pending_group_name_change_jobs(&self) -> Result<Vec<GroupNameChangeJob>, Error> {
        let mut store = self.lock()?;
        let executor_session = executor_session();
        let (conn, ctx) = store.parts();
        ctx.active_epoch.ok_or(Error::KeysUnavailable)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = notifications::now_ms();
        settle_gateway_attempts(&tx, &ctx, executor_session, now)?;
        let ids = tx
            .prepare(PENDING_DISCOVERY_SQL)?
            .query_map(params![ctx.device_id.to_string()], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut jobs = Vec::new();
        for id in ids {
            let id = crate::parse(&id)?;
            if let Some(request) = gateway_request(&tx, id, ctx.device_id)? {
                let mapping = rcs_group::group_mapping(&tx, request.conversation)?;
                if gateway_unrunnable_reason(&tx, &ctx, &request, mapping.as_ref(), now)?.is_some()
                {
                    // Discovery's fields are advisory only; begin owns all refusals.
                    jobs.push(GroupNameChangeJob {
                        request_id: id,
                        conversation_id: request.conversation,
                        google_conversation_id: String::new(),
                        name: request.name.clone(),
                    });
                } else {
                    jobs.push(make_job(
                        id,
                        &request,
                        mapping.as_ref().ok_or(Error::Database)?,
                    ));
                }
            }
        }
        tx.commit()?;
        Ok(jobs)
    }

    pub fn begin_group_name_change_attempt(
        &self,
        request_id: GroupNameChangeRequestId,
    ) -> Result<GroupNameChangeAttemptDecision, Error> {
        let mut store = self.lock()?;
        crate::ensure_recovery_complete(&store)?;
        let executor_session = executor_session();
        let (conn, ctx) = store.parts();
        ctx.active_epoch.ok_or(Error::KeysUnavailable)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = notifications::now_ms();
        settle_gateway_attempts(&tx, &ctx, executor_session, now)?;
        let Some(request) = gateway_request(&tx, request_id, ctx.device_id)? else {
            tx.commit()?;
            return Ok(GroupNameChangeAttemptDecision::NotPending);
        };
        if request.historical {
            tx.commit()?;
            return Ok(GroupNameChangeAttemptDecision::NotPending);
        }
        let mapping = rcs_group::group_mapping(&tx, request.conversation)?;
        let refusal = if let Some(reason) =
            gateway_unrunnable_reason(&tx, &ctx, &request, mapping.as_ref(), now)?
        {
            Some(reason)
        } else if !conversation_nicknames::valid_stored_name(&request.name) {
            Some(Refusal::Rejected)
        } else if group_member_change::conversation_is_fenced(&tx, request.conversation)? {
            Some(Refusal::Busy)
        } else {
            None
        };
        if let Some(reason) = refusal {
            publish_result(
                &tx,
                &ctx,
                request_id,
                request.conversation,
                GroupNameChangeOutcome::NotDone,
                Some(reason),
                now,
            )?;
            tx.commit()?;
            return Ok(GroupNameChangeAttemptDecision::Refused(reason));
        }
        let job = make_job(
            request_id,
            &request,
            mapping.as_ref().ok_or(Error::Database)?,
        );
        tx.execute(
            "INSERT INTO group_name_change_attempts(request_id,begun_at_ms,executor_session) VALUES(?,?,?)",
            params![request_id.to_string(), now, executor_session.to_string()],
        )?;
        tx.commit()?;
        Ok(GroupNameChangeAttemptDecision::Proceed(job))
    }

    pub fn record_group_name_change_outcome(
        &self,
        request_id: GroupNameChangeRequestId,
        outcome: GroupNameChangeOutcome,
        reason: Option<GroupNameChangeRefusal>,
    ) -> Result<(), Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let conversation: Option<String> = tx
            .query_row(
                "SELECT r.conversation_id FROM group_name_change_attempts a JOIN group_name_change_requests r ON r.request_id=a.request_id WHERE a.request_id=? AND r.target_gateway_id=? AND a.finished_at_ms IS NULL",
                params![request_id.to_string(), ctx.device_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(conversation) = conversation {
            let now = notifications::now_ms();
            tx.execute(
                "UPDATE group_name_change_attempts SET finished_at_ms=?,outcome=? WHERE request_id=? AND finished_at_ms IS NULL",
                params![now, outcome.as_wire(), request_id.to_string()],
            )?;
            publish_result(
                &tx,
                &ctx,
                request_id,
                crate::parse(&conversation)?,
                outcome,
                reason,
                now,
            )?;
        }
        Ok(tx.commit()?)
    }

    pub fn settle_interrupted_group_name_change_attempts(&self) -> Result<(), Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        settle_gateway_attempts(&tx, &ctx, executor_session(), notifications::now_ms())?;
        Ok(tx.commit()?)
    }
}

fn refused(reason: GroupNameChangeRefusal) -> GroupNameChangeSubmit {
    GroupNameChangeSubmit {
        request_id: None,
        refusal: Some(reason),
    }
}

struct GatewayRequest {
    conversation: ConversationId,
    name: String,
    requested_at_ms: i64,
    key_epoch: u32,
    epoch_verified: bool,
    historical: bool,
}

fn gateway_request(
    conn: &Connection,
    request_id: GroupNameChangeRequestId,
    device: DeviceId,
) -> Result<Option<GatewayRequest>, Error> {
    let row = conn
        .query_row(
            "SELECT conversation_id,name,requested_at_ms,key_epoch,from_snapshot,epoch_verified FROM group_name_change_requests r WHERE request_id=? AND target_gateway_id=? AND state='sending' AND NOT EXISTS(SELECT 1 FROM group_name_change_attempts a WHERE a.request_id=r.request_id)",
            params![request_id.to_string(), device.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, u32>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, bool>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((conversation, name, requested_at_ms, key_epoch, historical, epoch_verified)) = row
    else {
        return Ok(None);
    };
    Ok(Some(GatewayRequest {
        conversation: crate::parse(&conversation)?,
        name,
        requested_at_ms,
        key_epoch,
        epoch_verified,
        historical,
    }))
}

fn make_job(
    request_id: GroupNameChangeRequestId,
    request: &GatewayRequest,
    mapping: &rcs_group::GroupMapping,
) -> GroupNameChangeJob {
    GroupNameChangeJob {
        request_id,
        conversation_id: request.conversation,
        google_conversation_id: mapping.google_conversation_id.clone(),
        name: request.name.clone(),
    }
}

fn gateway_unrunnable_reason(
    conn: &Connection,
    ctx: &crate::Ctx<'_>,
    request: &GatewayRequest,
    mapping: Option<&rcs_group::GroupMapping>,
    now: i64,
) -> Result<Option<Refusal>, Error> {
    if !request.epoch_verified
        || request.key_epoch != ctx.active_epoch.ok_or(Error::KeysUnavailable)?
        || request.requested_at_ms
            < now.saturating_sub(GROUP_NAME_CHANGE_TTL_MS + crate::REACTION_REQUEST_SKEW_MS)
        || request.requested_at_ms > now.saturating_add(crate::REACTION_REQUEST_SKEW_MS)
    {
        return Ok(Some(Refusal::Expired));
    }
    if !mapping.is_some_and(|m| {
        m.state == rcs_group::GroupMappingState::Live && m.gateway_device_id == ctx.device_id
    }) || supported_gateway(conn, request.conversation, ctx.active_epoch)? != Some(ctx.device_id)
    {
        return Ok(Some(Refusal::GroupUnavailable));
    }
    Ok(None)
}

/// Records a terminal outcome for a sending request and publishes it to the requester.
fn publish_result(
    conn: &Connection,
    ctx: &crate::Ctx<'_>,
    request_id: GroupNameChangeRequestId,
    conversation_id: ConversationId,
    outcome: GroupNameChangeOutcome,
    reason: Option<Refusal>,
    now: i64,
) -> Result<(), Error> {
    let reason = if outcome == GroupNameChangeOutcome::NotDone {
        Some(reason.unwrap_or(Refusal::Rejected))
    } else {
        None
    };
    conn.execute(
        "UPDATE group_name_change_requests SET state=?,refusal=?,updated_at_ms=?,result_received=1 WHERE request_id=? AND target_gateway_id=? AND state='sending'",
        params![outcome.as_wire(), reason.map(Refusal::as_wire), now, request_id.to_string(), ctx.device_id.to_string()],
    )?;
    enqueue(
        conn,
        ctx,
        EnvelopePurpose::Event,
        None,
        None,
        &PrivatePayload::GroupNameChangeResult {
            request_id,
            conversation_id,
            target_gateway_id: ctx.device_id,
            state: outcome.as_wire().to_owned(),
            reason: reason.map(|reason| reason.as_wire().to_owned()),
        },
    )?;
    Ok(())
}

/// Attempts begun by an earlier executor session never finished: report them as unknown.
fn settle_gateway_attempts(
    conn: &Connection,
    ctx: &crate::Ctx<'_>,
    executor_session: uuid::Uuid,
    now: i64,
) -> Result<(), Error> {
    let rows = conn.prepare(
        "SELECT a.request_id,r.conversation_id FROM group_name_change_attempts a JOIN group_name_change_requests r ON r.request_id=a.request_id WHERE r.target_gateway_id=? AND a.finished_at_ms IS NULL AND a.executor_session<>?",
    )?
    .query_map(params![ctx.device_id.to_string(), executor_session.to_string()], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?
    .collect::<Result<Vec<_>, _>>()?;
    for (request, conversation) in rows {
        conn.execute(
            "UPDATE group_name_change_attempts SET finished_at_ms=?,outcome='unknown' WHERE request_id=? AND finished_at_ms IS NULL",
            params![now, request],
        )?;
        publish_result(
            conn,
            ctx,
            crate::parse(&request)?,
            crate::parse(&conversation)?,
            GroupNameChangeOutcome::Unknown,
            None,
            now,
        )?;
    }
    Ok(())
}

fn supported_gateway(
    conn: &Connection,
    conversation_id: ConversationId,
    epoch: Option<u32>,
) -> Result<Option<DeviceId>, Error> {
    let Some(epoch) = epoch else {
        return Ok(None);
    };
    let gateway = match group_metadata::link_owner(conn, conversation_id)? {
        Some(owner) => owner,
        None => {
            let local = crate::get_meta(conn, "device_id")?;
            rcs_group::group_mapping(conn, conversation_id)?
                .filter(|mapping| {
                    mapping.state == rcs_group::GroupMappingState::Live
                        && local.as_deref() == Some(mapping.gateway_device_id.to_string().as_str())
                })
                .map(|mapping| mapping.gateway_device_id)
        }
    };
    let Some(gateway) = gateway else {
        return Ok(None);
    };
    let supported: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM group_name_change_capabilities WHERE device_id=? AND key_epoch=? AND supported=1)",
        params![gateway.to_string(), epoch],
        |row| row.get(0),
    )?;
    Ok(supported.then_some(gateway))
}

/// The group's current name and its name revision, as group metadata stores them.
struct CurrentName {
    name: Option<String>,
    revision: u64,
}

fn current_name(conn: &Connection, conversation_id: ConversationId) -> Result<CurrentName, Error> {
    let name: Option<String> = conn
        .query_row(
            "SELECT name FROM conversation_group_meta WHERE conversation_id=?",
            [conversation_id.to_string()],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    Ok(CurrentName {
        name,
        revision: group_metadata::name_revision(conn, conversation_id)?.unwrap_or(0),
    })
}

/// A stored request as the rename rules read it.
struct StoredRow {
    request_id: GroupNameChangeRequestId,
    name: String,
    expected_revision: u64,
    requested_at_ms: i64,
    updated_at_ms: i64,
    stored: State,
    refusal: Option<Refusal>,
}

/// The stored transition a row takes, and the state the requester sees for it.
struct Settled {
    persisted: State,
    persisted_refusal: Option<Refusal>,
    shown: State,
    shown_refusal: Option<Refusal>,
}

fn settled(state: State, refusal: Option<Refusal>) -> Settled {
    Settled {
        persisted: state,
        persisted_refusal: refusal,
        shown: state,
        shown_refusal: refusal,
    }
}

fn settle_row(row: &StoredRow, current: &CurrentName, now: i64) -> Settled {
    let same_name = current.name.as_deref() == Some(row.name.as_str());
    let visibly_settled = current.revision > row.expected_revision && same_name;
    let expired = row.requested_at_ms
        < now.saturating_sub(GROUP_NAME_CHANGE_TTL_MS + crate::REACTION_REQUEST_SKEW_MS);
    match row.stored {
        State::Sending if visibly_settled => settled(State::Done, None),
        State::Sending if expired => settled(State::NotDone, Some(Refusal::Expired)),
        State::Sending => settled(State::Sending, None),
        State::Done if current.revision > row.expected_revision || same_name => {
            settled(State::Done, None)
        }
        // Gateway reported done; the snapshot that confirms it has not arrived yet.
        State::Done if row.updated_at_ms > now.saturating_sub(GROUP_NAME_CHANGE_SETTLE_MS) => {
            Settled {
                persisted: State::Done,
                persisted_refusal: None,
                shown: State::Sending,
                shown_refusal: None,
            }
        }
        State::Done => settled(State::Unknown, None),
        State::Unknown if visibly_settled => settled(State::Done, None),
        State::Unknown => settled(State::Unknown, None),
        State::NotDone => settled(State::NotDone, row.refusal),
        State::Dismissed => settled(State::Dismissed, row.refusal),
    }
}

fn settled_rows(
    conn: &Connection,
    conversation_id: ConversationId,
    device: DeviceId,
    now: i64,
) -> Result<Vec<(StoredRow, Settled)>, Error> {
    let current = current_name(conn, conversation_id)?;
    let mut query = conn.prepare(
        "SELECT request_id,name,expected_name_revision,requested_at_ms,updated_at_ms,state,refusal FROM group_name_change_requests WHERE conversation_id=? AND requester_device_id=? AND from_snapshot=0 AND state IN ('sending','not_done','unknown','done') ORDER BY requested_at_ms,rowid",
    )?;
    let raw = query
        .query_map(
            params![conversation_id.to_string(), device.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    raw.into_iter()
        .map(
            |(id, name, expected_revision, requested_at_ms, updated_at_ms, state, refusal)| {
                let row = StoredRow {
                    request_id: crate::parse(&id)?,
                    name,
                    expected_revision,
                    requested_at_ms,
                    updated_at_ms,
                    stored: State::from_wire(&state).ok_or(Error::Database)?,
                    refusal: refusal.as_deref().and_then(Refusal::from_wire),
                };
                let settled = settle_row(&row, &current, now);
                Ok((row, settled))
            },
        )
        .collect()
}

/// The newest row the requester still sees as active. Settled-visible and dismissed rows are hidden.
fn newest_projection(rows: Vec<(StoredRow, Settled)>) -> Option<OwnGroupNameChange> {
    rows.into_iter()
        .filter_map(|(row, settled)| {
            matches!(
                settled.shown,
                State::Sending | State::NotDone | State::Unknown
            )
            .then_some(OwnGroupNameChange {
                request_id: row.request_id,
                name: row.name,
                state: settled.shown,
                refusal: settled.shown_refusal,
            })
        })
        .next_back()
}

/// Writes the stored transitions that settling implies, for requests of this requester.
pub(crate) fn settle(
    conn: &Connection,
    conversation_id: ConversationId,
    device: DeviceId,
    now: i64,
) -> Result<(), Error> {
    for (row, settled) in settled_rows(conn, conversation_id, device, now)? {
        if settled.persisted != row.stored {
            conn.execute(
                "UPDATE group_name_change_requests SET state=?,refusal=?,updated_at_ms=? WHERE request_id=? AND requester_device_id=? AND state=?",
                params![
                    settled.persisted.as_wire(),
                    settled.persisted_refusal.map(Refusal::as_wire),
                    now,
                    row.request_id.to_string(),
                    device.to_string(),
                    row.stored.as_wire()
                ],
            )?;
        }
    }
    Ok(())
}

/// Called when a name snapshot lands: a rename whose revision and name now show is done.
pub(crate) fn settle_visible_name_changes(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<(), Error> {
    let current = current_name(conn, conversation_id)?;
    let Some(name) = current.name else {
        return Ok(());
    };
    conn.execute(
        "UPDATE group_name_change_requests SET state='done',refusal=NULL,updated_at_ms=? WHERE conversation_id=? AND state IN ('sending','unknown') AND name=? AND expected_name_revision<?",
        params![
            notifications::now_ms(),
            conversation_id.to_string(),
            name,
            i64::try_from(current.revision).map_err(|_| Error::Database)?
        ],
    )?;
    Ok(())
}

pub(crate) fn project(
    conn: &Connection,
    conversation_id: ConversationId,
    view: &mut crate::GroupView,
) -> Result<(), Error> {
    let Some(device) = crate::get_meta(conn, "device_id")? else {
        return Ok(());
    };
    let device = crate::parse(&device)?;
    let epoch = crate::get_meta(conn, "active_epoch")?.and_then(|value| value.parse().ok());
    let now = notifications::now_ms();
    view.can_change_name = supported_gateway(conn, conversation_id, epoch)?.is_some();
    view.name_change_fenced = group_member_change::conversation_is_fenced(conn, conversation_id)?;
    view.name_change = newest_projection(settled_rows(conn, conversation_id, device, now)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ClientConfig, CompactionMetadata, Cursor, DatabaseKey, DeviceId, Envelope, EnvelopeId,
        PROTOCOL_VERSION, PrivatePayload, SnapshotPurpose, SnapshotRecord, SourceSequence,
        compaction_plan, encrypt, group_metadata, reaction_tests::Fixture, seal_frame,
        serialize_authenticated_payload,
    };
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    use peppy_domain::GroupMemberChangeRequestId;

    const PASSPHRASE: &str = "correct horse battery staple";

    fn live_group(fixture: &Fixture) -> (ConversationId, DeviceId) {
        let conversation = ConversationId::new();
        let gateway = DeviceId::new();
        let writer = gateway.to_string();
        let metadata = group_metadata::ConversationGroupMetadata {
            conversation_id: conversation,
            name: Some("Family".into()),
            name_logical_revision: 1,
            name_writer_device_id: writer.clone(),
            members: vec!["+15551230001".into(), "+15551230002".into()],
            members_logical_revision: 1,
            members_writer_device_id: writer.clone(),
            member_revision: 1,
            observed_at_ms: 1,
            writer_device_id: writer.clone(),
            link: Some(group_metadata::GroupLinkAuthority {
                logical_revision: 1,
                writer_device_id: writer.clone(),
                state: group_metadata::GroupLinkSync::Live,
                create: group_metadata::GroupCreateSync::None,
            }),
        };
        assert!(
            group_metadata::apply(&fixture.client.lock().unwrap().conn, &metadata, gateway, 1)
                .unwrap()
        );
        fixture.execute(&format!("INSERT INTO group_name_change_capabilities(device_id,supported,key_epoch,producer_sequence) VALUES('{writer}',1,1,1)"));
        (conversation, gateway)
    }

    /// A live gateway owned by this device, with one sending request from another requester.
    fn gateway_setup() -> (Fixture, ConversationId, GroupNameChangeRequestId) {
        let fixture = Fixture::new();
        let conversation = ConversationId::new();
        let request = GroupNameChangeRequestId::new();
        let device = fixture.device_id;
        let now = notifications::now_ms();
        fixture.execute(&format!("INSERT INTO group_name_change_capabilities(device_id,supported,key_epoch,producer_sequence) VALUES('{device}',1,1,1)"));
        fixture.execute(&format!("INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES('{conversation}','google','{device}','live',1,'digest',0,'snapshot',0,0)"));
        fixture.execute(&format!("INSERT INTO group_name_change_requests(request_id,conversation_id,target_gateway_id,name,expected_name_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES('{request}','{conversation}','{device}','Renamed',1,{now},'{}',1,'sending',{now},0,1)", DeviceId::new()));
        (fixture, conversation, request)
    }

    fn query_state(fixture: &Fixture, request: GroupNameChangeRequestId) -> Option<String> {
        fixture.query_text(&format!(
            "SELECT state FROM group_name_change_requests WHERE request_id='{request}'"
        ))
    }

    #[test]
    fn group_name_change_capability_is_monotonic_by_epoch_and_sequence() {
        let fixture = Fixture::new();
        let producer = DeviceId::new();
        for (cursor, sequence, supported) in [(1, 2, true), (2, 1, false)] {
            let payload = PrivatePayload::GroupNameChangeCapability { supported };
            let envelope = fixture.event(producer, sequence, 1, payload);
            assert_eq!(fixture.apply(&envelope, cursor).applied, 1);
        }
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT supported FROM group_name_change_capabilities WHERE device_id='{producer}'"
                ))
                .as_deref(),
            Some("1")
        );
    }

    #[test]
    fn group_name_change_wire_conversions_reject_unknown_values() {
        assert_eq!(GroupNameChangeOutcome::from_wire("future"), None);
        assert_eq!(GroupNameChangeRefusal::from_wire("members_changed"), None);
        assert_eq!(GroupNameChangeState::from_wire("future"), None);
        assert_eq!(
            GroupNameChangeRefusal::from_wire("busy"),
            Some(GroupNameChangeRefusal::Busy)
        );
    }

    #[test]
    fn group_name_change_compaction_groups_are_terminal() {
        let request_id = GroupNameChangeRequestId::new();
        let conversation_id = ConversationId::new();
        let target_gateway_id = DeviceId::new();
        let request = PrivatePayload::GroupNameChangeRequest {
            request_id,
            conversation_id,
            target_gateway_id,
            name: "Renamed".into(),
            expected_name_revision: 1,
            requested_at_ms: 1,
            admission_key_epoch: Some(1),
        };
        let result = PrivatePayload::GroupNameChangeResult {
            request_id,
            conversation_id,
            target_gateway_id,
            state: "done".into(),
            reason: None,
        };
        let a = crate::compaction_group(&request).unwrap().unwrap();
        let b = crate::compaction_group(&result).unwrap().unwrap();
        assert!(a.2 && b.2);
        assert_eq!(a.1, b.1);
        assert_ne!(a.0, b.0);
        assert!(
            crate::compaction_group(&PrivatePayload::GroupNameChangeCapability { supported: true })
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn group_name_change_submit_validates_names_and_refuses_busy_states() {
        let fixture = Fixture::new();
        let (conversation, gateway) = live_group(&fixture);
        let oversize = "x".repeat(101);
        for name in [
            "",
            "   ",
            "\u{202e}\u{200b}",
            "\u{7}\u{0}",
            oversize.as_str(),
        ] {
            assert_eq!(
                fixture
                    .client
                    .request_group_name_change(conversation, name)
                    .unwrap()
                    .refusal,
                Some(GroupNameChangeRefusal::Rejected),
                "{name:?}"
            );
        }
        let member_request = GroupMemberChangeRequestId::new();
        fixture.execute(&format!("INSERT INTO group_member_change_requests(request_id,conversation_id,target_gateway_id,action,member,expected_member_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES('{member_request}','{conversation}','{gateway}','add','+15551230003',1,1,'{}',1,'sending',1,0,1)", fixture.device_id));
        fixture.execute(&format!("INSERT INTO group_member_change_attempts(request_id,begun_at_ms,finished_at_ms,executor_session) VALUES('{member_request}',1,NULL,'{}')", uuid::Uuid::new_v4()));
        assert_eq!(
            fixture
                .client
                .request_group_name_change(conversation, "Renamed")
                .unwrap()
                .refusal,
            Some(GroupNameChangeRefusal::Busy)
        );
        fixture.execute("DELETE FROM group_member_change_attempts");
        let first = fixture
            .client
            .request_group_name_change(conversation, " Renamed\u{200b}  again ")
            .unwrap();
        assert!(first.request_id.is_some());
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT name FROM group_name_change_requests WHERE request_id='{}'",
                    first.request_id.unwrap()
                ))
                .as_deref(),
            Some("Renamed again")
        );
        assert_eq!(
            fixture
                .client
                .request_group_name_change(conversation, "Second")
                .unwrap()
                .refusal,
            Some(GroupNameChangeRefusal::Busy)
        );
        // A name change never fences sends.
        let store = fixture.client.lock().unwrap();
        assert!(!group_member_change::conversation_is_fenced(&store.conn, conversation).unwrap());
    }

    #[test]
    fn group_name_change_gateway_refuses_expired_retired_snapshot_and_unrunnable_requests() {
        for (change, expected) in [
            (
                "mapping",
                GroupNameChangeAttemptDecision::Refused(Refusal::GroupUnavailable),
            ),
            (
                "epoch_verified=0",
                GroupNameChangeAttemptDecision::Refused(Refusal::Expired),
            ),
            (
                "key_epoch=2",
                GroupNameChangeAttemptDecision::Refused(Refusal::Expired),
            ),
            (
                "requested_at_ms=1",
                GroupNameChangeAttemptDecision::Refused(Refusal::Expired),
            ),
            (
                "name='  Renamed'",
                GroupNameChangeAttemptDecision::Refused(Refusal::Rejected),
            ),
            (
                "from_snapshot=1",
                GroupNameChangeAttemptDecision::NotPending,
            ),
        ] {
            let (fixture, conversation, request) = gateway_setup();
            if change == "mapping" {
                fixture.execute(&format!(
                    "DELETE FROM rcs_group_mapping WHERE conversation_id='{conversation}'"
                ));
            } else {
                fixture.execute(&format!(
                    "UPDATE group_name_change_requests SET {change} WHERE request_id='{request}'"
                ));
            }
            assert_eq!(
                fixture
                    .client
                    .begin_group_name_change_attempt(request)
                    .unwrap(),
                expected,
                "{change}"
            );
            if let GroupNameChangeAttemptDecision::Refused(reason) = expected {
                assert_eq!(query_state(&fixture, request).as_deref(), Some("not_done"));
                assert_eq!(
                    fixture
                        .query_text(&format!(
                            "SELECT refusal FROM group_name_change_requests WHERE request_id='{request}'"
                        ))
                        .as_deref(),
                    Some(reason.as_wire())
                );
            }
        }
    }

    #[test]
    fn group_name_change_one_attempt_publishes_outcome_once() {
        let (fixture, _, request) = gateway_setup();
        let job = match fixture
            .client
            .begin_group_name_change_attempt(request)
            .unwrap()
        {
            GroupNameChangeAttemptDecision::Proceed(job) => job,
            other => panic!("expected proceed, got {other:?}"),
        };
        assert_eq!(job.name, "Renamed");
        assert_eq!(job.google_conversation_id, "google");
        assert_eq!(
            fixture
                .client
                .begin_group_name_change_attempt(request)
                .unwrap(),
            GroupNameChangeAttemptDecision::NotPending
        );
        assert!(
            fixture
                .client
                .pending_group_name_change_jobs()
                .unwrap()
                .is_empty()
        );
        fixture
            .client
            .record_group_name_change_outcome(request, GroupNameChangeOutcome::Done, None)
            .unwrap();
        assert_eq!(query_state(&fixture, request).as_deref(), Some("done"));
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT outcome FROM group_name_change_attempts WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("done")
        );
    }

    #[test]
    fn group_name_change_restart_settles_unfinished_attempt_as_unknown() {
        let (fixture, _, request) = gateway_setup();
        assert!(matches!(
            fixture
                .client
                .begin_group_name_change_attempt(request)
                .unwrap(),
            GroupNameChangeAttemptDecision::Proceed(_)
        ));
        let _restart = TestExecutorSession::new();
        fixture
            .client
            .settle_interrupted_group_name_change_attempts()
            .unwrap();
        assert_eq!(query_state(&fixture, request).as_deref(), Some("unknown"));
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT outcome FROM group_name_change_attempts WHERE request_id='{request}' AND finished_at_ms IS NOT NULL"
                ))
                .as_deref(),
            Some("unknown")
        );
        assert_eq!(
            fixture
                .client
                .begin_group_name_change_attempt(request)
                .unwrap(),
            GroupNameChangeAttemptDecision::NotPending
        );
    }

    #[test]
    fn group_name_change_done_projects_until_name_revision_then_settles_unknown() {
        let fixture = Fixture::new();
        let (conversation, gateway) = live_group(&fixture);
        let request = fixture
            .client
            .request_group_name_change(conversation, "Renamed")
            .unwrap()
            .request_id
            .unwrap();
        let result = |state: &str| PrivatePayload::GroupNameChangeResult {
            request_id: request,
            conversation_id: conversation,
            target_gateway_id: gateway,
            state: state.into(),
            reason: None,
        };
        assert_eq!(
            fixture
                .apply(&fixture.event(gateway, 1, 1, result("done")), 1)
                .applied,
            1
        );
        let own = fixture
            .client
            .own_group_name_change(conversation)
            .unwrap()
            .unwrap();
        assert_eq!(own.state, GroupNameChangeState::Sending);
        assert_eq!(own.name, "Renamed");

        let snapshot = |name: &str, revision: u64| group_metadata::ConversationGroupMetadata {
            conversation_id: conversation,
            name: Some(name.into()),
            name_logical_revision: revision,
            name_writer_device_id: gateway.to_string(),
            members: vec!["+15551230001".into(), "+15551230002".into()],
            members_logical_revision: 1,
            members_writer_device_id: gateway.to_string(),
            member_revision: 1,
            observed_at_ms: 2,
            writer_device_id: gateway.to_string(),
            link: None,
        };
        // The snapshot confirms the new name, so the row clears.
        group_metadata::apply(
            &fixture.client.lock().unwrap().conn,
            &snapshot("Renamed", 2),
            gateway,
            2,
        )
        .unwrap();
        assert!(
            fixture
                .client
                .own_group_name_change(conversation)
                .unwrap()
                .is_none()
        );
        assert_eq!(query_state(&fixture, request).as_deref(), Some("done"));

        // A second rename whose snapshot never arrives settles to unknown after the window.
        let stale = fixture
            .client
            .request_group_name_change(conversation, "Later")
            .unwrap()
            .request_id
            .unwrap();
        assert_eq!(
            fixture
                .apply(
                    &fixture.event(
                        gateway,
                        2,
                        1,
                        PrivatePayload::GroupNameChangeResult {
                            request_id: stale,
                            conversation_id: conversation,
                            target_gateway_id: gateway,
                            state: "done".into(),
                            reason: None,
                        }
                    ),
                    2
                )
                .applied,
            1
        );
        fixture.execute(&format!(
            "UPDATE group_name_change_requests SET updated_at_ms=1 WHERE request_id='{stale}'"
        ));
        let own = fixture
            .client
            .own_group_name_change(conversation)
            .unwrap()
            .unwrap();
        assert_eq!(own.request_id, stale);
        assert_eq!(own.state, GroupNameChangeState::Unknown);
        assert_eq!(own.refusal, None);
        // A later snapshot showing the stale request's own name clears it.
        group_metadata::apply(
            &fixture.client.lock().unwrap().conn,
            &snapshot("Later", 3),
            gateway,
            3,
        )
        .unwrap();
        assert!(
            fixture
                .client
                .own_group_name_change(conversation)
                .unwrap()
                .is_none()
        );
        assert_eq!(query_state(&fixture, stale).as_deref(), Some("done"));
    }

    #[test]
    fn group_name_change_dismiss_only_after_settling() {
        let fixture = Fixture::new();
        let (conversation, _) = live_group(&fixture);
        let request = fixture
            .client
            .request_group_name_change(conversation, "Renamed")
            .unwrap()
            .request_id
            .unwrap();
        assert!(fixture.client.dismiss_group_name_change(request).is_err());
        fixture.execute(&format!(
            "UPDATE group_name_change_requests SET requested_at_ms=1 WHERE request_id='{request}'"
        ));
        let own = fixture
            .client
            .own_group_name_change(conversation)
            .unwrap()
            .unwrap();
        assert_eq!(own.state, GroupNameChangeState::NotDone);
        assert_eq!(own.refusal, Some(GroupNameChangeRefusal::Expired));
        fixture.client.dismiss_group_name_change(request).unwrap();
        assert!(
            fixture
                .client
                .own_group_name_change(conversation)
                .unwrap()
                .is_none()
        );
        assert_eq!(query_state(&fixture, request).as_deref(), Some("dismissed"));
        assert!(
            fixture
                .client
                .request_group_name_change(conversation, "Renamed")
                .unwrap()
                .request_id
                .is_some()
        );
    }

    #[test]
    fn group_name_change_decoder_recovers_request_as_historical_without_running_it() {
        let fixture = Fixture::new();
        let requester = DeviceId::new();
        let request_id = GroupNameChangeRequestId::new();
        let payload = PrivatePayload::GroupNameChangeRequest {
            request_id,
            conversation_id: ConversationId::new(),
            target_gateway_id: fixture.device_id,
            name: "Renamed".into(),
            expected_name_revision: 1,
            requested_at_ms: 1,
            admission_key_epoch: Some(1),
        };
        fixture
            .client
            .ingest(&fixture.event(requester, 1, 1, payload), Cursor(1))
            .unwrap();
        {
            let mut store = fixture.client.lock().unwrap();
            let (conn, ctx) = store.parts();
            conn.execute(
                "UPDATE journal SET status='applied',reason='unknown_kind' WHERE cursor=1",
                [],
            )
            .unwrap();
            crate::set_meta(conn, "decoder_revision:1", "17").unwrap();
            crate::recover_decoder_revision(conn, &ctx, 1, &mut |_| {}).unwrap();
        }
        assert_eq!(fixture.client.apply_pending(100).unwrap().applied, 1);
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT from_snapshot FROM group_name_change_requests WHERE request_id='{request_id}'"
                ))
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            fixture
                .client
                .begin_group_name_change_attempt(request_id)
                .unwrap(),
            GroupNameChangeAttemptDecision::NotPending
        );
    }

    #[test]
    fn group_name_change_busy_ignores_foreign_and_historical_requests() {
        let now = notifications::now_ms();
        let fixture = Fixture::new();
        let (conversation, gateway) = live_group(&fixture);
        let foreign = GroupNameChangeRequestId::new();
        fixture.execute(&format!(
            "INSERT INTO group_name_change_requests(request_id,conversation_id,target_gateway_id,name,expected_name_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES('{foreign}','{conversation}','{gateway}','Foreign',1,{now},'{}',1,'sending',{now},0,1)",
            DeviceId::new()
        ));
        let submit = fixture
            .client
            .request_group_name_change(conversation, "Mine")
            .unwrap();
        assert_eq!(
            submit.refusal, None,
            "a foreign sending request is not busy"
        );

        let fixture = Fixture::new();
        let (conversation, gateway) = live_group(&fixture);
        let device = fixture.device_id;
        let historical = GroupNameChangeRequestId::new();
        fixture.execute(&format!(
            "INSERT INTO group_name_change_requests(request_id,conversation_id,target_gateway_id,name,expected_name_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES('{historical}','{conversation}','{gateway}','Old',1,{now},'{device}',1,'sending',{now},1,1)"
        ));
        assert_eq!(
            fixture.client.own_group_name_change(conversation).unwrap(),
            None
        );
        let submit = fixture
            .client
            .request_group_name_change(conversation, "Mine")
            .unwrap();
        assert_eq!(
            submit.refusal, None,
            "a historical sending request is not busy"
        );
        let own = fixture
            .client
            .own_group_name_change(conversation)
            .unwrap()
            .unwrap();
        assert_eq!(Some(own.request_id), submit.request_id);
        assert_eq!(own.name, "Mine");
    }

    #[test]
    fn group_name_change_malformed_results_quarantine_without_consuming_the_slot() {
        let fixture = Fixture::new();
        let (conversation, gateway) = live_group(&fixture);
        let request = fixture
            .client
            .request_group_name_change(conversation, "Renamed")
            .unwrap()
            .request_id
            .unwrap();
        let result = |state: &str, reason: Option<&str>| PrivatePayload::GroupNameChangeResult {
            request_id: request,
            conversation_id: conversation,
            target_gateway_id: gateway,
            state: state.into(),
            reason: reason.map(str::to_owned),
        };
        let mut step = 0;
        let mut deliver = |producer: DeviceId, payload: PrivatePayload| {
            step += 1;
            fixture.apply(&fixture.event(producer, step, 1, payload), step)
        };
        for (producer, payload) in [
            (gateway, result("future", None)),
            (gateway, result("not_done", None)),
            (gateway, result("not_done", Some("members_changed"))),
            (gateway, result("done", Some("busy"))),
            (DeviceId::new(), result("done", None)),
        ] {
            let report = deliver(producer, payload);
            assert_eq!((report.applied, report.quarantined), (0, 1));
        }
        assert_eq!(query_state(&fixture, request).as_deref(), Some("sending"));
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT result_received FROM group_name_change_requests WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("0")
        );
        let report = deliver(gateway, result("done", None));
        assert_eq!(report.applied, 1);
        assert_eq!(query_state(&fixture, request).as_deref(), Some("done"));
    }

    #[test]
    fn group_name_change_startup_settles_before_discovery_or_begin() {
        let (fixture, _, request) = gateway_setup();
        assert!(matches!(
            fixture
                .client
                .begin_group_name_change_attempt(request)
                .unwrap(),
            GroupNameChangeAttemptDecision::Proceed(_)
        ));
        let outbox_rows = || {
            fixture
                .query_text("SELECT COUNT(*) FROM outbox")
                .unwrap()
                .parse::<i64>()
                .unwrap()
        };
        let before = outbox_rows();
        let _restart = TestExecutorSession::new();
        fixture
            .client
            .settle_interrupted_group_name_change_attempts()
            .unwrap();
        assert_eq!(query_state(&fixture, request).as_deref(), Some("unknown"));
        assert_eq!(outbox_rows(), before + 1, "the unknown result is enqueued");
        assert_eq!(
            fixture
                .client
                .pending_group_name_change_jobs()
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            fixture
                .client
                .begin_group_name_change_attempt(request)
                .unwrap(),
            GroupNameChangeAttemptDecision::NotPending
        );
    }

    #[test]
    fn group_name_change_fence_introduced_after_submit_refuses_the_attempt() {
        let (fixture, conversation, request) = gateway_setup();
        let member_request = GroupMemberChangeRequestId::new();
        let device = fixture.device_id;
        fixture.execute(&format!(
            "INSERT INTO group_member_change_requests(request_id,conversation_id,target_gateway_id,action,member,expected_member_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES('{member_request}','{conversation}','{device}','add','+15551230003',1,1,'{}',1,'sending',1,0,1)",
            DeviceId::new()
        ));
        fixture.execute(&format!(
            "INSERT INTO group_member_change_attempts(request_id,begun_at_ms,finished_at_ms,executor_session) VALUES('{member_request}',1,NULL,'{}')",
            uuid::Uuid::new_v4()
        ));
        assert_eq!(
            fixture
                .client
                .begin_group_name_change_attempt(request)
                .unwrap(),
            GroupNameChangeAttemptDecision::Refused(Refusal::Busy)
        );
        assert_eq!(query_state(&fixture, request).as_deref(), Some("not_done"));
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT COUNT(*) FROM group_name_change_attempts WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("0")
        );
    }

    /// Seals a request the way a snapshot carries it: its compaction copy matches the payload.
    fn sealed_for_snapshot(
        source: &Fixture,
        producer: DeviceId,
        sequence: u64,
        payload: &PrivatePayload,
    ) -> Envelope {
        source
            .client
            .set_server_compaction_state(true, true)
            .unwrap();
        let compaction = {
            let mut store = source.client.lock().unwrap();
            let (conn, ctx) = store.parts();
            compaction_plan(conn, &ctx, EnvelopePurpose::Event, payload)
                .unwrap()
                .map(|plan| CompactionMetadata {
                    key: plan.key,
                    terminal: plan.terminal,
                    supersedes: Vec::new(),
                    checkpoint: false,
                })
        };
        let plain = serialize_authenticated_payload(payload, compaction.as_ref()).unwrap();
        let mut envelope = Envelope {
            owner_only: false,
            protocol_version: PROTOCOL_VERSION,
            envelope_id: EnvelopeId::new(),
            command_id: None,
            vault_id: source.vault_id,
            producer_device_id: producer,
            producer_sequence: SourceSequence(sequence),
            key_epoch: 1,
            crypto_suite: source.profile.crypto_suite,
            profile_fingerprint: source.profile.fingerprint().unwrap(),
            purpose: EnvelopePurpose::Event,
            route: None,
            compaction,
            origin_tag: None,
            ciphertext: Vec::new(),
        };
        envelope.ciphertext = seal_frame(
            &encrypt(&source.event_key, &envelope.aad_bytes().unwrap(), &plain).unwrap(),
        );
        envelope
    }

    #[test]
    fn group_name_change_restored_snapshot_request_never_runs() {
        let source = Fixture::new();
        let target_device = DeviceId::new();
        let request = GroupNameChangeRequestId::new();
        let payload = PrivatePayload::GroupNameChangeRequest {
            request_id: request,
            conversation_id: ConversationId::new(),
            target_gateway_id: target_device,
            name: "Renamed".into(),
            expected_name_revision: 1,
            requested_at_ms: notifications::now_ms(),
            admission_key_epoch: Some(1),
        };
        let envelope = sealed_for_snapshot(&source, DeviceId::new(), 1, &payload);

        let directory = tempfile::TempDir::new().unwrap();
        let root = derive_root_key(PASSPHRASE, &source.profile).unwrap();
        let header = create_vault_check_header(&root, source.profile.clone()).unwrap();
        let target = Client::open(
            ClientConfig {
                database_path: directory.path().join("restored-rename.db"),
                vault_id: source.vault_id,
                device_id: target_device,
            },
            DatabaseKey::new(&[45; 32]).unwrap(),
        )
        .unwrap();
        target.unlock(&source.profile, &header, PASSPHRASE).unwrap();
        target.set_server_compaction_state(true, true).unwrap();
        let session = target
            .begin_snapshot_with_compaction(Cursor(1), 1, SnapshotPurpose::Resync, Some(45))
            .unwrap();
        target
            .append_snapshot_page(
                session.generation,
                &[SnapshotRecord {
                    cursor: Cursor(1),
                    envelope,
                }],
            )
            .unwrap();
        target.finish_snapshot(session.generation).unwrap();
        for _ in 0..6 {
            let report = target.apply_pending(100).unwrap();
            if report.applied + report.quarantined == 0 {
                break;
            }
        }

        let from_snapshot: Option<i64> = target
            .lock()
            .unwrap()
            .conn
            .query_row(
                "SELECT from_snapshot FROM group_name_change_requests WHERE request_id=?",
                [request.to_string()],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(from_snapshot, Some(1), "the restored request is historical");
        assert!(target.pending_group_name_change_jobs().unwrap().is_empty());
        assert_eq!(
            target.begin_group_name_change_attempt(request).unwrap(),
            GroupNameChangeAttemptDecision::NotPending
        );
    }

    /// Makes `conversation` a live RCS group served by `gateway`, with the capability a request needs.
    fn live_gateway_group(client: &Client, conversation: ConversationId, gateway: DeviceId) {
        let writer = gateway.to_string();
        let metadata = group_metadata::ConversationGroupMetadata {
            conversation_id: conversation,
            name: Some("Family".into()),
            name_logical_revision: 1,
            name_writer_device_id: writer.clone(),
            members: vec!["+15551230001".into(), "+15551230002".into()],
            members_logical_revision: 1,
            members_writer_device_id: writer.clone(),
            member_revision: 1,
            observed_at_ms: 1,
            writer_device_id: writer.clone(),
            link: Some(group_metadata::GroupLinkAuthority {
                logical_revision: 1,
                writer_device_id: writer.clone(),
                state: group_metadata::GroupLinkSync::Live,
                create: group_metadata::GroupCreateSync::None,
            }),
        };
        let store = client.lock().unwrap();
        assert!(group_metadata::apply(&store.conn, &metadata, gateway, 1).unwrap());
        store.conn.execute(&format!("INSERT INTO group_name_change_capabilities(device_id,supported,key_epoch,producer_sequence) VALUES('{writer}',1,1,1)"), []).unwrap();
        store.conn.execute(&format!("INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES('{conversation}','google','{writer}','live',1,'digest',0,'snapshot',0,0)"), []).unwrap();
    }

    #[test]
    fn group_name_change_restore_snapshot_request_stays_historical_when_gateway_is_eligible() {
        let source = Fixture::new();
        let target_device = DeviceId::new();
        let request = GroupNameChangeRequestId::new();
        let conversation = ConversationId::new();
        let payload = PrivatePayload::GroupNameChangeRequest {
            request_id: request,
            conversation_id: conversation,
            target_gateway_id: target_device,
            name: "Renamed".into(),
            expected_name_revision: 1,
            requested_at_ms: notifications::now_ms(),
            admission_key_epoch: Some(1),
        };
        let envelope = sealed_for_snapshot(&source, DeviceId::new(), 1, &payload);

        let directory = tempfile::TempDir::new().unwrap();
        let root = derive_root_key(PASSPHRASE, &source.profile).unwrap();
        let header = create_vault_check_header(&root, source.profile.clone()).unwrap();
        let target = Client::open(
            ClientConfig {
                database_path: directory.path().join("restored-eligible-rename.db"),
                vault_id: source.vault_id,
                device_id: target_device,
            },
            DatabaseKey::new(&[46; 32]).unwrap(),
        )
        .unwrap();
        target.unlock(&source.profile, &header, PASSPHRASE).unwrap();
        target.set_server_compaction_state(true, true).unwrap();
        live_gateway_group(&target, conversation, target_device);
        let session = target
            .begin_snapshot_with_compaction(Cursor(1), 1, SnapshotPurpose::Restore, Some(45))
            .unwrap();
        target
            .append_snapshot_page(
                session.generation,
                &[SnapshotRecord {
                    cursor: Cursor(1),
                    envelope,
                }],
            )
            .unwrap();
        target.finish_snapshot(session.generation).unwrap();
        for _ in 0..6 {
            let report = target.apply_pending(100).unwrap();
            if report.applied + report.quarantined == 0 {
                break;
            }
        }

        {
            let mut store = target.lock().unwrap();
            let now = notifications::now_ms();
            let (conn, ctx) = store.parts();
            let stored = gateway_request(conn, request, target_device)
                .unwrap()
                .expect("the restored request is stored for this gateway");
            assert!(stored.historical);
            let mapping = rcs_group::group_mapping(conn, conversation).unwrap();
            assert_eq!(
                gateway_unrunnable_reason(conn, &ctx, &stored, mapping.as_ref(), now).unwrap(),
                None,
                "the gateway is otherwise eligible, so only the restore marker blocks the run"
            );
        }
        assert!(target.pending_group_name_change_jobs().unwrap().is_empty());
        assert_eq!(
            target.begin_group_name_change_attempt(request).unwrap(),
            GroupNameChangeAttemptDecision::NotPending
        );
    }
}
