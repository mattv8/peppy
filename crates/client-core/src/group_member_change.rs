use crate::{
    Client, Error, PrivatePayload, conversation_match, enqueue, group_metadata, notifications,
    rcs_group,
};
use peppy_domain::{ConversationId, DeviceId, GroupMemberChangeRequestId};
use peppy_protocol::EnvelopePurpose;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub const GROUP_MEMBER_CHANGE_TTL_MS: i64 = 120_000;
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
/// `group_member_change_requests_pending` is partial on the same `state`/`from_snapshot` literals.
const PENDING_DISCOVERY_SQL: &str = "SELECT request_id FROM group_member_change_requests r WHERE target_gateway_id=? AND state='sending' AND from_snapshot=0 AND NOT EXISTS(SELECT 1 FROM group_member_change_attempts a WHERE a.request_id=r.request_id) ORDER BY requested_at_ms,rowid";
pub(crate) const GROUP_MEMBER_CHANGE_SETTLING_REASON: &str = "group member change settling";
pub const GROUP_MEMBER_CHANGE_SETTLE_MS: i64 = 180_000;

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

wire_enum!(GroupMemberChangeAction { Add => "add", Remove => "remove" });
wire_enum!(GroupMemberChangeState {
    Sending => "sending", NotDone => "not_done", Unknown => "unknown",
    Done => "done", Dismissed => "dismissed"
});
wire_enum!(GroupMemberChangeRefusal {
    Expired => "expired", MembersChanged => "members_changed",
    AlreadyMember => "already_member", NotMember => "not_member",
    GroupUnavailable => "group_unavailable", LinkUnavailable => "link_unavailable",
    Rejected => "rejected", Busy => "busy"
});
wire_enum!(GroupMemberChangeOutcome { Done => "done", NotDone => "not_done", Unknown => "unknown" });

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupMemberChangeSubmit {
    pub request_id: Option<GroupMemberChangeRequestId>,
    pub refusal: Option<GroupMemberChangeRefusal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnGroupMemberChange {
    pub request_id: GroupMemberChangeRequestId,
    pub action: GroupMemberChangeAction,
    pub member: String,
    pub state: GroupMemberChangeState,
    pub refusal: Option<GroupMemberChangeRefusal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupMemberChangeJob {
    pub request_id: GroupMemberChangeRequestId,
    pub conversation_id: ConversationId,
    pub google_conversation_id: String,
    pub action: GroupMemberChangeAction,
    pub member: String,
    pub member_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupMemberChangeAttemptDecision {
    Proceed(GroupMemberChangeJob),
    Refused(GroupMemberChangeRefusal),
    NotPending,
}

impl Client {
    pub fn publish_group_member_change_capability(&self, supported: bool) -> Result<(), Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let epoch = ctx.active_epoch.ok_or(Error::KeysUnavailable)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous: Option<bool> = tx.query_row(
            "SELECT supported FROM group_member_change_capabilities WHERE device_id=? AND key_epoch=?",
            params![ctx.device_id.to_string(), epoch],
            |row| row.get(0),
        ).optional()?;
        if previous != Some(supported) {
            let (_, sequence) = enqueue(
                &tx,
                &ctx,
                EnvelopePurpose::Event,
                None,
                None,
                &PrivatePayload::GroupMemberChangeCapability { supported },
            )?;
            tx.execute(
                "INSERT INTO group_member_change_capabilities(device_id,supported,key_epoch,producer_sequence) \
                 VALUES(?,?,?,?) ON CONFLICT(device_id) DO UPDATE SET \
                 supported=excluded.supported,key_epoch=excluded.key_epoch, \
                 producer_sequence=excluded.producer_sequence",
                params![ctx.device_id.to_string(), supported, epoch, sequence as i64],
            )?;
        }
        Ok(tx.commit()?)
    }

    pub fn group_member_change_supported(
        &self,
        conversation_id: ConversationId,
    ) -> Result<bool, Error> {
        Ok(self.group_member_change_owner(conversation_id)?.is_some())
    }

    pub fn group_member_change_owner(
        &self,
        conversation_id: ConversationId,
    ) -> Result<Option<DeviceId>, Error> {
        let store = self.lock()?;
        supported_gateway(&store.conn, conversation_id, store.active_epoch)
    }

    pub fn request_group_member_change(
        &self,
        conversation_id: ConversationId,
        action: GroupMemberChangeAction,
        member: &str,
    ) -> Result<GroupMemberChangeSubmit, Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(gateway) = supported_gateway(&tx, conversation_id, ctx.active_epoch)? else {
            return Ok(refused(GroupMemberChangeRefusal::GroupUnavailable));
        };
        let epoch = ctx.active_epoch.ok_or(Error::KeysUnavailable)?;
        let region = conversation_match::identity_region(&tx)?;
        let member = conversation_match::canonical_address(member, Some(&region));
        let digits = member.strip_prefix('+').unwrap_or("");
        if !(7..=15).contains(&digits.len())
            || !digits.bytes().all(|b| b.is_ascii_digit())
            || digits.starts_with('0')
            || rcs_group::own_addresses(&tx)?.contains(&member)
            || crate::rcs_mapping::confirmed_own_identity(&tx)?.as_deref() == Some(member.as_str())
        {
            return Ok(refused(GroupMemberChangeRefusal::Rejected));
        }
        let roster = rcs_group::roster(&tx, conversation_id)?;
        match action {
            GroupMemberChangeAction::Add if roster.contains(&member) => {
                return Ok(refused(GroupMemberChangeRefusal::AlreadyMember));
            }
            GroupMemberChangeAction::Add if roster.len() >= crate::MAX_DRAFT_RECIPIENTS => {
                return Ok(refused(GroupMemberChangeRefusal::Rejected));
            }
            GroupMemberChangeAction::Remove if !roster.contains(&member) => {
                return Ok(refused(GroupMemberChangeRefusal::NotMember));
            }
            GroupMemberChangeAction::Remove if roster.len() <= 2 => {
                return Ok(refused(GroupMemberChangeRefusal::Rejected));
            }
            _ => {}
        }
        settle(&tx, conversation_id, ctx.device_id, notifications::now_ms())?;
        let busy: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM group_member_change_requests WHERE conversation_id=? AND requester_device_id=? AND state='sending')", params![conversation_id.to_string(), ctx.device_id.to_string()], |row| row.get(0))?;
        if busy {
            tx.commit()?;
            return Ok(refused(GroupMemberChangeRefusal::Busy));
        }
        let revision = group_metadata::member_revision(&tx, conversation_id)?.unwrap_or(0);
        let request_id = peppy_domain::GroupMemberChangeRequestId::new();
        let now = notifications::now_ms();
        tx.execute("INSERT INTO group_member_change_requests(request_id,conversation_id,target_gateway_id,action,member,expected_member_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES(?,?,?,?,?,?,?,?,?,'sending',?,0,1)",
            params![request_id.to_string(), conversation_id.to_string(), gateway.to_string(), action.as_wire(), member, revision, now, ctx.device_id.to_string(), epoch, now])?;
        enqueue(
            &tx,
            &ctx,
            EnvelopePurpose::Event,
            None,
            None,
            &PrivatePayload::GroupMemberChangeRequest {
                request_id,
                conversation_id,
                target_gateway_id: gateway,
                action: action.as_wire().to_owned(),
                member,
                expected_member_revision: revision,
                requested_at_ms: now,
                admission_key_epoch: Some(epoch),
            },
        )?;
        tx.commit()?;
        Ok(GroupMemberChangeSubmit {
            request_id: Some(request_id),
            refusal: None,
        })
    }

    pub fn dismiss_group_member_change(
        &self,
        request_id: GroupMemberChangeRequestId,
    ) -> Result<(), Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let conversation: Option<String> = tx.query_row("SELECT conversation_id FROM group_member_change_requests WHERE request_id=? AND requester_device_id=?", params![request_id.to_string(), ctx.device_id.to_string()], |row| row.get(0)).optional()?;
        if let Some(conversation) = conversation {
            settle(
                &tx,
                crate::parse(&conversation)?,
                ctx.device_id,
                notifications::now_ms(),
            )?;
        }
        let state: Option<String> = tx.query_row("SELECT state FROM group_member_change_requests WHERE request_id=? AND requester_device_id=?", params![request_id.to_string(), ctx.device_id.to_string()], |row| row.get(0)).optional()?;
        if state.as_deref() == Some("sending") {
            return Err(Error::InvalidRequest("request is sending"));
        }
        tx.execute("UPDATE group_member_change_requests SET state='dismissed',updated_at_ms=? WHERE request_id=? AND requester_device_id=? AND state IN ('not_done','unknown')", params![notifications::now_ms(), request_id.to_string(), ctx.device_id.to_string()])?;
        Ok(tx.commit()?)
    }

    pub fn own_group_member_changes(
        &self,
        conversation_id: ConversationId,
    ) -> Result<Vec<OwnGroupMemberChange>, Error> {
        let store = self.lock()?;
        Ok(effective_rows(
            &store.conn,
            conversation_id,
            store.config.device_id,
            notifications::now_ms(),
        )?
        .into_iter()
        .filter_map(|row| {
            matches!(
                row.change.state,
                GroupMemberChangeState::Sending
                    | GroupMemberChangeState::NotDone
                    | GroupMemberChangeState::Unknown
            )
            .then_some(row.change)
        })
        .collect())
    }
}

fn refused(reason: GroupMemberChangeRefusal) -> GroupMemberChangeSubmit {
    GroupMemberChangeSubmit {
        request_id: None,
        refusal: Some(reason),
    }
}

struct GatewayRequest {
    conversation: ConversationId,
    action: Option<GroupMemberChangeAction>,
    member: String,
    revision: u64,
    requested_at_ms: i64,
    key_epoch: u32,
    epoch_verified: bool,
    historical: bool,
}

/// The stored columns of one request, as `gateway_request` reads them.
struct StoredGatewayRequest {
    conversation: String,
    action: String,
    member: String,
    revision: u64,
    requested_at_ms: i64,
    key_epoch: u32,
    historical: bool,
    epoch_verified: bool,
}

fn gateway_request(
    conn: &Connection,
    request_id: GroupMemberChangeRequestId,
    device: DeviceId,
) -> Result<Option<GatewayRequest>, Error> {
    let row = conn
        .query_row(
            "SELECT conversation_id,action,member,expected_member_revision,requested_at_ms,key_epoch,from_snapshot,epoch_verified FROM group_member_change_requests r WHERE request_id=? AND target_gateway_id=? AND state='sending' AND NOT EXISTS(SELECT 1 FROM group_member_change_attempts a WHERE a.request_id=r.request_id)",
            params![request_id.to_string(), device.to_string()],
            |row| {
                Ok(StoredGatewayRequest {
                    conversation: row.get(0)?,
                    action: row.get(1)?,
                    member: row.get(2)?,
                    revision: row.get(3)?,
                    requested_at_ms: row.get(4)?,
                    key_epoch: row.get(5)?,
                    historical: row.get(6)?,
                    epoch_verified: row.get(7)?,
                })
            },
        )
        .optional()?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(GatewayRequest {
        conversation: crate::parse(&row.conversation)?,
        action: GroupMemberChangeAction::from_wire(&row.action),
        member: row.member,
        revision: row.revision,
        requested_at_ms: row.requested_at_ms,
        key_epoch: row.key_epoch,
        epoch_verified: row.epoch_verified,
        historical: row.historical,
    }))
}

fn make_job(
    request_id: GroupMemberChangeRequestId,
    request: &GatewayRequest,
    mapping: &rcs_group::GroupMapping,
) -> GroupMemberChangeJob {
    GroupMemberChangeJob {
        request_id,
        conversation_id: request.conversation,
        google_conversation_id: mapping.google_conversation_id.clone(),
        action: request.action.expect("job action was validated"),
        member: request.member.clone(),
        member_digest: mapping.member_set_digest.clone(),
    }
}

fn gateway_unrunnable_reason(
    conn: &Connection,
    ctx: &crate::Ctx<'_>,
    request: &GatewayRequest,
    mapping: Option<&rcs_group::GroupMapping>,
    now: i64,
) -> Result<Option<GroupMemberChangeRefusal>, Error> {
    if !request.epoch_verified
        || request.key_epoch != ctx.active_epoch.ok_or(Error::KeysUnavailable)?
        || request.requested_at_ms
            < now.saturating_sub(GROUP_MEMBER_CHANGE_TTL_MS + crate::REACTION_REQUEST_SKEW_MS)
        || request.requested_at_ms > now.saturating_add(crate::REACTION_REQUEST_SKEW_MS)
    {
        return Ok(Some(GroupMemberChangeRefusal::Expired));
    }
    if request.action.is_none() {
        return Ok(Some(GroupMemberChangeRefusal::Rejected));
    }
    if !mapping.is_some_and(|m| {
        m.state == rcs_group::GroupMappingState::Live && m.gateway_device_id == ctx.device_id
    }) || supported_gateway(conn, request.conversation, ctx.active_epoch)? != Some(ctx.device_id)
    {
        return Ok(Some(GroupMemberChangeRefusal::GroupUnavailable));
    }
    Ok(None)
}

fn publish_result(
    conn: &Connection,
    ctx: &crate::Ctx<'_>,
    request_id: GroupMemberChangeRequestId,
    conversation_id: ConversationId,
    outcome: GroupMemberChangeOutcome,
    reason: Option<GroupMemberChangeRefusal>,
    now: i64,
) -> Result<(), Error> {
    let reason = if outcome == GroupMemberChangeOutcome::NotDone {
        Some(reason.unwrap_or(GroupMemberChangeRefusal::Rejected))
    } else {
        None
    };
    conn.execute(
        "UPDATE group_member_change_requests SET state=?,refusal=?,updated_at_ms=? WHERE request_id=? AND target_gateway_id=? AND state='sending'",
        params![outcome.as_wire(), reason.map(GroupMemberChangeRefusal::as_wire), now, request_id.to_string(), ctx.device_id.to_string()],
    )?;
    enqueue(
        conn,
        ctx,
        EnvelopePurpose::Event,
        None,
        None,
        &PrivatePayload::GroupMemberChangeResult {
            request_id,
            conversation_id,
            target_gateway_id: ctx.device_id,
            state: outcome.as_wire().to_owned(),
            reason: reason.map(|reason| reason.as_wire().to_owned()),
        },
    )?;
    Ok(())
}

fn settle_gateway_attempts(
    conn: &Connection,
    ctx: &crate::Ctx<'_>,
    executor_session: uuid::Uuid,
    now: i64,
) -> Result<(), Error> {
    let rows = conn.prepare(
        "SELECT a.request_id,r.conversation_id FROM group_member_change_attempts a JOIN group_member_change_requests r ON r.request_id=a.request_id WHERE r.target_gateway_id=? AND a.finished_at_ms IS NULL AND a.executor_session<>?"
    )?.query_map(params![ctx.device_id.to_string(), executor_session.to_string()], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()?;
    for (request, conversation) in rows {
        let sequence = next_refresh_sequence(conn)?;
        conn.execute("UPDATE group_member_change_attempts SET finished_at_ms=?,commit_at_ms=?,commit_seq=?,outcome='unknown' WHERE request_id=? AND finished_at_ms IS NULL", params![now, now, sequence, request])?;
        publish_result(
            conn,
            ctx,
            crate::parse(&request)?,
            crate::parse(&conversation)?,
            GroupMemberChangeOutcome::Unknown,
            None,
            now,
        )?;
    }
    Ok(())
}

pub(crate) fn conversation_is_fenced(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM group_member_change_attempts a JOIN group_member_change_requests r ON r.request_id=a.request_id WHERE r.conversation_id=? AND (a.finished_at_ms IS NULL OR (a.commit_seq IS NOT NULL AND a.fence_released_at_ms IS NULL)))",
        [conversation_id.to_string()], |row| row.get(0),
    )?)
}

const REFRESH_SEQUENCE_KEY: &str = "group_member_change_refresh_sequence";

fn next_refresh_sequence(conn: &Connection) -> Result<i64, Error> {
    let current = crate::get_meta(conn, REFRESH_SEQUENCE_KEY)?
        .map(|value| value.parse::<i64>().map_err(|_| Error::Database))
        .transpose()?
        .unwrap_or(0);
    let next = current
        .checked_add(1)
        .filter(|value| current >= 0 && *value > 0)
        .ok_or(Error::Database)?;
    crate::set_meta(conn, REFRESH_SEQUENCE_KEY, &next.to_string())?;
    Ok(next)
}

impl Client {
    pub fn pending_group_member_change_jobs(&self) -> Result<Vec<GroupMemberChangeJob>, Error> {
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
                    jobs.push(GroupMemberChangeJob {
                        request_id: id,
                        conversation_id: request.conversation,
                        google_conversation_id: String::new(),
                        action: request.action.unwrap_or(GroupMemberChangeAction::Add),
                        member: request.member.clone(),
                        member_digest: String::new(),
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

    pub fn begin_group_member_change_attempt(
        &self,
        request_id: GroupMemberChangeRequestId,
    ) -> Result<GroupMemberChangeAttemptDecision, Error> {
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
            return Ok(GroupMemberChangeAttemptDecision::NotPending);
        };
        if request.historical {
            tx.commit()?;
            return Ok(GroupMemberChangeAttemptDecision::NotPending);
        }
        let mapping = rcs_group::group_mapping(&tx, request.conversation)?;
        let refusal = if let Some(reason) =
            gateway_unrunnable_reason(&tx, &ctx, &request, mapping.as_ref(), now)?
        {
            Some(reason)
        } else if mapping
            .as_ref()
            .is_some_and(|m| m.proved_member_revision != request.revision)
        {
            Some(GroupMemberChangeRefusal::MembersChanged)
        } else {
            let roster = rcs_group::roster(&tx, request.conversation)?;
            let digits = request.member.strip_prefix('+').unwrap_or("");
            let region = conversation_match::identity_region(&tx)?;
            if !(7..=15).contains(&digits.len())
                || digits.starts_with('0')
                || !digits.bytes().all(|digit| digit.is_ascii_digit())
                || conversation_match::canonical_address(&request.member, Some(&region))
                    != request.member
                || rcs_group::own_addresses(&tx)?.contains(&request.member)
                || crate::rcs_mapping::confirmed_own_identity(&tx)?.as_deref()
                    == Some(request.member.as_str())
            {
                Some(GroupMemberChangeRefusal::Rejected)
            } else {
                match request.action {
                    Some(GroupMemberChangeAction::Add) if roster.contains(&request.member) => {
                        Some(GroupMemberChangeRefusal::AlreadyMember)
                    }
                    Some(GroupMemberChangeAction::Remove) if !roster.contains(&request.member) => {
                        Some(GroupMemberChangeRefusal::NotMember)
                    }
                    Some(GroupMemberChangeAction::Add)
                        if roster.len() >= crate::MAX_DRAFT_RECIPIENTS =>
                    {
                        Some(GroupMemberChangeRefusal::Rejected)
                    }
                    Some(GroupMemberChangeAction::Remove) if roster.len() <= 2 => {
                        Some(GroupMemberChangeRefusal::Rejected)
                    }
                    _ if conversation_is_fenced(&tx, request.conversation)? => {
                        Some(GroupMemberChangeRefusal::Busy)
                    }
                    _ => None,
                }
            }
        };
        if let Some(reason) = refusal {
            publish_result(
                &tx,
                &ctx,
                request_id,
                request.conversation,
                GroupMemberChangeOutcome::NotDone,
                Some(reason),
                now,
            )?;
            tx.commit()?;
            return Ok(GroupMemberChangeAttemptDecision::Refused(reason));
        }
        let job = make_job(
            request_id,
            &request,
            mapping.as_ref().ok_or(Error::Database)?,
        );
        tx.execute(
            "INSERT INTO group_member_change_attempts(request_id,begun_at_ms,executor_session) VALUES(?,?,?)",
            params![request_id.to_string(), now, executor_session.to_string()],
        )?;
        tx.commit()?;
        Ok(GroupMemberChangeAttemptDecision::Proceed(job))
    }

    pub fn record_group_member_change_outcome(
        &self,
        request_id: GroupMemberChangeRequestId,
        outcome: GroupMemberChangeOutcome,
        reason: Option<GroupMemberChangeRefusal>,
    ) -> Result<(), Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let conversation: Option<String> = tx.query_row("SELECT r.conversation_id FROM group_member_change_attempts a JOIN group_member_change_requests r ON r.request_id=a.request_id WHERE a.request_id=? AND r.target_gateway_id=? AND a.finished_at_ms IS NULL", params![request_id.to_string(), ctx.device_id.to_string()], |row| row.get(0)).optional()?;
        if let Some(conversation) = conversation {
            let now = notifications::now_ms();
            let commit = (outcome != GroupMemberChangeOutcome::NotDone).then_some(now);
            let sequence = if commit.is_some() {
                Some(next_refresh_sequence(&tx)?)
            } else {
                None
            };
            tx.execute("UPDATE group_member_change_attempts SET finished_at_ms=?,commit_at_ms=?,commit_seq=?,outcome=? WHERE request_id=? AND finished_at_ms IS NULL", params![now, commit, sequence, outcome.as_wire(), request_id.to_string()])?;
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

    pub fn begin_group_member_change_refresh(&self) -> Result<u64, Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        settle_gateway_attempts(&tx, &ctx, executor_session(), notifications::now_ms())?;
        let releasable: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM group_member_change_attempts a JOIN group_member_change_requests r ON r.request_id=a.request_id WHERE r.target_gateway_id=? AND a.finished_at_ms IS NOT NULL AND a.commit_seq IS NOT NULL AND a.fence_released_at_ms IS NULL)",
            [ctx.device_id.to_string()], |row| row.get(0),
        )?;
        let marker = if releasable {
            next_refresh_sequence(&tx)?
        } else {
            0
        };
        tx.commit()?;
        u64::try_from(marker).map_err(|_| Error::Database)
    }

    pub fn release_group_member_change_fences(
        &self,
        refresh_marker: u64,
        snapshot_token: &str,
    ) -> Result<u32, Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let marker = i64::try_from(refresh_marker)
            .map_err(|_| Error::InvalidRequest("invalid refresh marker"))?;
        let released = tx.execute("UPDATE group_member_change_attempts SET fence_released_at_ms=? WHERE finished_at_ms IS NOT NULL AND commit_seq IS NOT NULL AND fence_released_at_ms IS NULL AND commit_seq<? AND EXISTS(SELECT 1 FROM group_member_change_requests r WHERE r.request_id=group_member_change_attempts.request_id AND r.target_gateway_id=? AND NOT EXISTS(SELECT 1 FROM rcs_group_mapping m WHERE m.conversation_id=r.conversation_id AND m.state='live' AND m.snapshot_token<>?))", params![notifications::now_ms(), marker, ctx.device_id.to_string(), snapshot_token])?;
        tx.commit()?;
        u32::try_from(released).map_err(|_| Error::Database)
    }
}

fn supported_gateway(
    conn: &Connection,
    conversation_id: ConversationId,
    epoch: Option<u32>,
) -> Result<Option<DeviceId>, Error> {
    let Some(epoch) = epoch else {
        return Ok(None);
    };
    let authority = group_metadata::link_owner(conn, conversation_id)?;
    let gateway = match authority {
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
    let supported: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM group_member_change_capabilities WHERE device_id=? AND key_epoch=? AND supported=1)", params![gateway.to_string(), epoch], |row| row.get(0))?;
    Ok(supported.then_some(gateway))
}

pub(crate) fn settle_visible_roster_changes(
    conn: &Connection,
    conversation_id: ConversationId,
) -> Result<(), Error> {
    let Some(device) = crate::get_meta(conn, "device_id")? else {
        return Ok(());
    };
    conn.execute(
        "UPDATE group_member_change_requests SET state='done',updated_at_ms=? WHERE conversation_id=? AND requester_device_id=? AND state='unknown' AND ((action='add' AND EXISTS(SELECT 1 FROM conversation_group_members m WHERE m.conversation_id=group_member_change_requests.conversation_id AND m.canonical_address=group_member_change_requests.member)) OR (action='remove' AND NOT EXISTS(SELECT 1 FROM conversation_group_members m WHERE m.conversation_id=group_member_change_requests.conversation_id AND m.canonical_address=group_member_change_requests.member)))",
        params![notifications::now_ms(), conversation_id.to_string(), device],
    )?;
    Ok(())
}

pub(crate) fn settle(
    conn: &Connection,
    conversation_id: ConversationId,
    device: DeviceId,
    now: i64,
) -> Result<(), Error> {
    for row in effective_rows(conn, conversation_id, device, now)? {
        if row.change.state != row.stored_state {
            conn.execute("UPDATE group_member_change_requests SET state=?,refusal=?,updated_at_ms=? WHERE request_id=? AND requester_device_id=? AND state=?", params![row.change.state.as_wire(), row.change.refusal.map(GroupMemberChangeRefusal::as_wire), now, row.change.request_id.to_string(), device.to_string(), row.stored_state.as_wire()])?;
        }
    }
    Ok(())
}

struct EffectiveRow {
    change: OwnGroupMemberChange,
    stored_state: GroupMemberChangeState,
    revision: u64,
    updated_at_ms: i64,
}

fn effective_state(
    state: GroupMemberChangeState,
    refusal: Option<GroupMemberChangeRefusal>,
    action: GroupMemberChangeAction,
    member_present: bool,
    requested_at_ms: i64,
    now: i64,
) -> (GroupMemberChangeState, Option<GroupMemberChangeRefusal>) {
    if state == GroupMemberChangeState::Sending
        && requested_at_ms
            < now.saturating_sub(GROUP_MEMBER_CHANGE_TTL_MS + crate::REACTION_REQUEST_SKEW_MS)
    {
        (
            GroupMemberChangeState::NotDone,
            Some(GroupMemberChangeRefusal::Expired),
        )
    } else if state == GroupMemberChangeState::Unknown
        && (action == GroupMemberChangeAction::Add) == member_present
    {
        (GroupMemberChangeState::Done, None)
    } else {
        (state, refusal)
    }
}

fn effective_rows(
    conn: &Connection,
    conversation_id: ConversationId,
    device: DeviceId,
    now: i64,
) -> Result<Vec<EffectiveRow>, Error> {
    let roster = rcs_group::roster(conn, conversation_id)?;
    // Terminal `done` rows matter only while they can settle the view; older ones are history.
    let settle_cutoff = now.saturating_sub(GROUP_MEMBER_CHANGE_SETTLE_MS);
    let mut query = conn.prepare("SELECT request_id,action,member,state,refusal,requested_at_ms,expected_member_revision,updated_at_ms FROM group_member_change_requests WHERE conversation_id=? AND requester_device_id=? AND state IN ('sending','not_done','unknown','done') AND (state<>'done' OR updated_at_ms>?) ORDER BY requested_at_ms,rowid")?;
    let rows = query
        .query_map(
            params![
                conversation_id.to_string(),
                device.to_string(),
                settle_cutoff
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, u64>(6)?,
                    row.get::<_, i64>(7)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(
            |(id, action, member, state, refusal, requested, revision, updated_at_ms)| {
                let action = GroupMemberChangeAction::from_wire(&action).ok_or(Error::Database)?;
                let stored_state =
                    GroupMemberChangeState::from_wire(&state).ok_or(Error::Database)?;
                let (state, refusal) = effective_state(
                    stored_state,
                    refusal
                        .as_deref()
                        .and_then(GroupMemberChangeRefusal::from_wire),
                    action,
                    roster.contains(&member),
                    requested,
                    now,
                );
                Ok(EffectiveRow {
                    change: OwnGroupMemberChange {
                        request_id: crate::parse(&id)?,
                        action,
                        member,
                        state,
                        refusal,
                    },
                    stored_state,
                    revision,
                    updated_at_ms,
                })
            },
        )
        .collect()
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
    let rows = effective_rows(conn, conversation_id, device, now)?;
    view.can_change_members = supported_gateway(conn, conversation_id, epoch)?.is_some();
    view.member_change_settling = rows.iter().any(|row| {
        row.change.state == GroupMemberChangeState::Sending
            || (matches!(
                row.change.state,
                GroupMemberChangeState::Done | GroupMemberChangeState::Unknown
            ) && row.revision == view.member_revision
                && row.updated_at_ms > now.saturating_sub(GROUP_MEMBER_CHANGE_SETTLE_MS))
    });
    view.member_changes = rows
        .into_iter()
        .filter_map(|row| {
            matches!(
                row.change.state,
                GroupMemberChangeState::Sending
                    | GroupMemberChangeState::NotDone
                    | GroupMemberChangeState::Unknown
            )
            .then_some(row.change)
        })
        .collect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::{DeviceId, PrivatePayload, reaction_tests::Fixture};

    #[test]
    fn group_member_change_capability_wire_round_trip() {
        let payload = PrivatePayload::GroupMemberChangeCapability { supported: true };
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["kind"], "group_member_change_capability");
        assert_eq!(
            serde_json::from_value::<PrivatePayload>(value).unwrap(),
            payload
        );
    }

    #[test]
    fn group_member_change_request_and_result_wire_round_trip() {
        let request_id = peppy_domain::GroupMemberChangeRequestId::new();
        let conversation_id = crate::ConversationId::new();
        let target_gateway_id = DeviceId::new();
        let payloads = [
            (
                "group_member_change_request",
                PrivatePayload::GroupMemberChangeRequest {
                    request_id,
                    conversation_id,
                    target_gateway_id,
                    action: "future".into(),
                    member: "+15551230001".into(),
                    expected_member_revision: 1,
                    requested_at_ms: 1,
                    admission_key_epoch: Some(1),
                },
            ),
            (
                "group_member_change_result",
                PrivatePayload::GroupMemberChangeResult {
                    request_id,
                    conversation_id,
                    target_gateway_id,
                    state: "future".into(),
                    reason: Some("future".into()),
                },
            ),
        ];
        for (kind, payload) in payloads {
            let value = serde_json::to_value(&payload).unwrap();
            assert_eq!(value["kind"], kind);
            assert_eq!(
                serde_json::from_value::<PrivatePayload>(value).unwrap(),
                payload
            );
        }
    }

    #[test]
    fn group_member_change_capability_is_monotonic_by_epoch_and_sequence() {
        let fixture = Fixture::new();
        let producer = DeviceId::new();
        for (cursor, sequence, supported) in [(1, 2, true), (2, 1, false)] {
            let payload = PrivatePayload::GroupMemberChangeCapability { supported };
            let envelope = fixture.event(producer, sequence, 1, payload);
            assert_eq!(fixture.apply(&envelope, cursor).applied, 1);
        }
        assert_eq!(
            fixture
                .query_text(&format!("SELECT supported FROM group_member_change_capabilities WHERE device_id='{producer}'"))
                .as_deref(),
            Some("1")
        );
    }

    #[test]
    fn group_member_change_unknown_wire_values_are_not_quarantined() {
        let fixture = Fixture::new();
        let producer = DeviceId::new();
        let gateway = DeviceId::new();
        let request = uuid::Uuid::new_v4();
        let conversation = crate::ConversationId::new();
        let payloads = [
            serde_json::json!({
                "kind": "group_member_change_request", "request_id": request,
                "conversation_id": conversation, "target_gateway_id": gateway,
                "action": "future_action", "member": "+15551230001",
                "expected_member_revision": 1, "requested_at_ms": 1, "admission_key_epoch": 1
            }),
            serde_json::json!({
                "kind": "group_member_change_result", "request_id": request,
                "conversation_id": conversation, "target_gateway_id": gateway,
                "state": "future_state", "reason": "future_reason"
            }),
        ];
        for (index, payload) in payloads.into_iter().enumerate() {
            let cursor = index as u64 + 1;
            let sender = if index == 0 { producer } else { gateway };
            let envelope = fixture.event(sender, cursor, 1, payload);
            assert_eq!(fixture.apply(&envelope, cursor).quarantined, 0);
        }
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM group_member_change_requests")
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn group_member_change_compaction_groups_are_terminal() {
        let request_id = peppy_domain::GroupMemberChangeRequestId::new();
        let conversation_id = crate::ConversationId::new();
        let target_gateway_id = DeviceId::new();
        let request = PrivatePayload::GroupMemberChangeRequest {
            request_id,
            conversation_id,
            target_gateway_id,
            action: "add".into(),
            member: "+15551230001".into(),
            expected_member_revision: 1,
            requested_at_ms: 1,
            admission_key_epoch: Some(1),
        };
        let result = PrivatePayload::GroupMemberChangeResult {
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
            crate::compaction_group(&PrivatePayload::GroupMemberChangeCapability {
                supported: true
            })
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn group_member_change_result_only_updates_sending_and_requires_gateway() {
        let fixture = Fixture::new();
        let requester = fixture.device_id;
        let gateway = DeviceId::new();
        let request_id = peppy_domain::GroupMemberChangeRequestId::new();
        let conversation_id = crate::ConversationId::new();
        let request = PrivatePayload::GroupMemberChangeRequest {
            request_id,
            conversation_id,
            target_gateway_id: gateway,
            action: "add".into(),
            member: "+15551230001".into(),
            expected_member_revision: 1,
            requested_at_ms: 1,
            admission_key_epoch: Some(1),
        };
        assert_eq!(
            fixture
                .apply(&fixture.event(requester, 1, 1, request), 1)
                .applied,
            1
        );
        let result = |state: &str| PrivatePayload::GroupMemberChangeResult {
            request_id,
            conversation_id,
            target_gateway_id: gateway,
            state: state.into(),
            reason: None,
        };
        assert_eq!(
            fixture
                .apply(&fixture.event(requester, 2, 1, result("done")), 2)
                .quarantined,
            1
        );
        assert_eq!(
            fixture
                .apply(&fixture.event(gateway, 1, 1, result("done")), 3)
                .applied,
            1
        );
        assert_eq!(
            fixture
                .apply(&fixture.event(gateway, 2, 1, result("unknown")), 4)
                .applied,
            1
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{request_id}'"
                ))
                .as_deref(),
            Some("done")
        );
    }

    #[test]
    fn group_member_change_capability_publish_skips_unchanged_value() {
        let fixture = Fixture::new();
        fixture
            .client
            .publish_group_member_change_capability(true)
            .unwrap();
        let first = fixture
            .client
            .pending_outbox_without_capability()
            .unwrap()
            .len();
        assert_eq!(first, 1);
        fixture
            .client
            .publish_group_member_change_capability(true)
            .unwrap();
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            first
        );
        fixture
            .client
            .publish_group_member_change_capability(false)
            .unwrap();
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            first + 1
        );
    }

    #[test]
    fn group_member_change_published_capability_applies_on_another_client() {
        let fixture = Fixture::new();
        let receiver = crate::Client::open(
            crate::ClientConfig {
                database_path: fixture.database_path.with_file_name("receiver.db"),
                vault_id: fixture.vault_id,
                device_id: DeviceId::new(),
            },
            crate::DatabaseKey::new(&[42; 32]).unwrap(),
        )
        .unwrap();
        let root = peppy_crypto::derive_root_key("correct horse battery staple", &fixture.profile)
            .unwrap();
        let header =
            peppy_crypto::create_vault_check_header(&root, fixture.profile.clone()).unwrap();
        receiver
            .unlock(&fixture.profile, &header, "correct horse battery staple")
            .unwrap();
        fixture
            .client
            .publish_group_member_change_capability(true)
            .unwrap();
        let events = fixture.client.pending_outbox_without_capability().unwrap();
        assert_eq!(events.len(), 1);
        receiver.ingest(&events[0], crate::Cursor(1)).unwrap();
        assert_eq!(receiver.apply_pending(100).unwrap().applied, 1);
        let store = receiver.lock().unwrap();
        let supported: bool = store.conn.query_row(
            "SELECT supported FROM group_member_change_capabilities WHERE device_id=? AND key_epoch=1",
            [fixture.device_id.to_string()], |row| row.get(0),
        ).unwrap();
        assert!(supported);
    }

    #[test]
    fn group_member_change_capability_republishes_for_new_epoch() {
        let fixture = Fixture::new();
        fixture
            .client
            .publish_group_member_change_capability(true)
            .unwrap();
        let profile = peppy_crypto::KeyProfile::new(fixture.vault_id.0, 2).unwrap();
        let root = peppy_crypto::derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        fixture
            .client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        fixture.client.activate_epoch(2).unwrap();
        fixture
            .client
            .publish_group_member_change_capability(true)
            .unwrap();
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT key_epoch FROM group_member_change_capabilities WHERE device_id='{}'",
                    fixture.device_id
                ))
                .as_deref(),
            Some("2")
        );
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .iter()
                .filter(|event| event.key_epoch == 2)
                .count(),
            1
        );
    }

    #[test]
    fn group_member_change_wire_conversions_reject_unknown_values() {
        use super::{
            GroupMemberChangeAction as Action, GroupMemberChangeOutcome as Outcome,
            GroupMemberChangeRefusal as Refusal, GroupMemberChangeState as State,
        };
        assert_eq!(Action::from_wire(Action::Add.as_wire()), Some(Action::Add));
        assert_eq!(
            State::from_wire(State::NotDone.as_wire()),
            Some(State::NotDone)
        );
        assert_eq!(
            Refusal::from_wire(Refusal::MembersChanged.as_wire()),
            Some(Refusal::MembersChanged)
        );
        assert_eq!(
            Outcome::from_wire(Outcome::Unknown.as_wire()),
            Some(Outcome::Unknown)
        );
        assert_eq!(Action::from_wire("future"), None);
        assert_eq!(State::from_wire("future"), None);
        assert_eq!(Refusal::from_wire("future"), None);
        assert_eq!(Outcome::from_wire("future"), None);
    }

    #[test]
    fn group_member_change_schema_has_attempt_commit_fence() {
        let fixture = Fixture::new();
        assert_eq!(
            fixture
                .query_text("SELECT version FROM schema_meta")
                .as_deref(),
            Some("69")
        );
        let store = fixture.client.lock().unwrap();
        let mut statement = store
            .conn
            .prepare("PRAGMA table_info(group_member_change_attempts)")
            .unwrap();
        let columns = statement
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        for column in [
            "request_id",
            "begun_at_ms",
            "finished_at_ms",
            "outcome",
            "commit_at_ms",
        ] {
            assert!(columns.iter().any(|name| name == column), "{column}");
        }
    }

    #[test]
    fn group_member_change_decoder_recovers_previously_unknown_capability() {
        let fixture = Fixture::new();
        let producer = DeviceId::new();
        let envelope = fixture.event(
            producer,
            1,
            1,
            PrivatePayload::GroupMemberChangeCapability { supported: true },
        );
        fixture.client.ingest(&envelope, crate::Cursor(1)).unwrap();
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
            fixture.query_text(&format!(
                "SELECT supported FROM group_member_change_capabilities WHERE device_id='{producer}'"
            )).as_deref(),
            Some("1")
        );
    }

    #[test]
    fn group_member_change_decoder_recovers_request_as_historical_without_replaying_reaction() {
        let fixture = Fixture::new();
        let requester = DeviceId::new();
        let request_id = peppy_domain::GroupMemberChangeRequestId::new();
        let payload = PrivatePayload::GroupMemberChangeRequest {
            request_id,
            conversation_id: crate::ConversationId::new(),
            target_gateway_id: fixture.device_id,
            action: "add".into(),
            member: "+15551230001".into(),
            expected_member_revision: 1,
            requested_at_ms: 1,
            admission_key_epoch: Some(1),
        };
        let reaction = PrivatePayload::ReactionCapability { supported: true };
        fixture
            .client
            .ingest(&fixture.event(requester, 1, 1, payload), crate::Cursor(1))
            .unwrap();
        fixture
            .client
            .ingest(&fixture.event(requester, 2, 1, reaction), crate::Cursor(2))
            .unwrap();
        {
            let mut store = fixture.client.lock().unwrap();
            let (conn, ctx) = store.parts();
            conn.execute(
                "UPDATE journal SET status='applied',reason='unknown_kind' WHERE cursor=1",
                [],
            )
            .unwrap();
            conn.execute(
                "UPDATE journal SET status='applied',reason=NULL WHERE cursor=2",
                [],
            )
            .unwrap();
            crate::set_meta(conn, "decoder_revision:1", "17").unwrap();
            crate::recover_decoder_revision(conn, &ctx, 1, &mut |_| {}).unwrap();
        }
        assert_eq!(
            fixture
                .query_text("SELECT status FROM journal WHERE cursor=2")
                .as_deref(),
            Some("applied")
        );
        assert_eq!(fixture.client.apply_pending(100).unwrap().applied, 1);
        assert_eq!(fixture.query_text(&format!("SELECT from_snapshot FROM group_member_change_requests WHERE request_id='{request_id}'")).as_deref(), Some("1"));
    }

    #[test]
    fn group_member_change_unknown_result_reason_is_ignored() {
        let fixture = Fixture::new();
        let gateway = DeviceId::new();
        let request_id = peppy_domain::GroupMemberChangeRequestId::new();
        let conversation_id = crate::ConversationId::new();
        let request = PrivatePayload::GroupMemberChangeRequest {
            request_id,
            conversation_id,
            target_gateway_id: gateway,
            action: "add".into(),
            member: "+15551230001".into(),
            expected_member_revision: 1,
            requested_at_ms: 1,
            admission_key_epoch: Some(1),
        };
        fixture.apply(&fixture.event(fixture.device_id, 1, 1, request), 1);
        let result = PrivatePayload::GroupMemberChangeResult {
            request_id,
            conversation_id,
            target_gateway_id: gateway,
            state: "not_done".into(),
            reason: Some("future".into()),
        };
        assert_eq!(
            fixture
                .apply(&fixture.event(gateway, 1, 1, result), 2)
                .quarantined,
            0
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{request_id}'"
                ))
                .as_deref(),
            Some("not_done")
        );
        assert_eq!(fixture.query_text(&format!("SELECT refusal IS NULL FROM group_member_change_requests WHERE request_id='{request_id}'")).as_deref(), Some("1"));
    }

    #[test]
    fn group_member_change_schema_upgrade_from_68() {
        let fixture = Fixture::new();
        fixture.execute("DROP TABLE group_member_change_requests");
        fixture.execute("DROP TABLE group_member_change_capabilities");
        fixture.execute("DROP TABLE group_member_change_attempts");
        fixture.execute("UPDATE schema_meta SET version=68");
        let mut store = fixture.client.lock().unwrap();
        crate::initialize(&mut store).unwrap();
        let version: i64 = store
            .conn
            .query_row("SELECT version FROM schema_meta", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 69);
        let count: i64 = store.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('group_member_change_requests','group_member_change_capabilities','group_member_change_attempts')",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(count, 3);
        let pending_index: i64 = store.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='group_member_change_requests_pending'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(pending_index, 1);
    }
}

#[cfg(test)]
mod requester_tests {
    use super::*;
    use crate::{DeviceId, group_metadata, reaction_tests::Fixture};

    fn live_group(fixture: &Fixture, members: &[&str]) -> (ConversationId, DeviceId) {
        let conversation = ConversationId::new();
        let gateway = DeviceId::new();
        let writer = gateway.to_string();
        let metadata = group_metadata::ConversationGroupMetadata {
            conversation_id: conversation,
            name: None,
            name_logical_revision: 1,
            name_writer_device_id: writer.clone(),
            members: members.iter().map(|member| (*member).to_owned()).collect(),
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
        fixture.execute(&format!("INSERT INTO group_member_change_capabilities(device_id,supported,key_epoch,producer_sequence) VALUES('{writer}',1,1,1)"));
        (conversation, gateway)
    }

    #[test]
    fn group_member_change_roster_updates_persist_unknown_settlement() {
        for action in [
            GroupMemberChangeAction::Add,
            GroupMemberChangeAction::Remove,
        ] {
            let fixture = Fixture::new();
            let (group, gateway) =
                live_group(&fixture, &["+15551230001", "+15551230002", "+15551230003"]);
            let request = GroupMemberChangeRequestId::new();
            let other = GroupMemberChangeRequestId::new();
            let unmatched = GroupMemberChangeRequestId::new();
            let now = notifications::now_ms();
            for (id, device, member) in [
                (request, fixture.device_id, "+15551230003"),
                (other, DeviceId::new(), "+15551230003"),
                (unmatched, fixture.device_id, "+15551230004"),
            ] {
                fixture.execute(&format!("INSERT INTO group_member_change_requests(request_id,conversation_id,target_gateway_id,action,member,expected_member_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES('{id}','{group}','{gateway}','{}','{member}',1,{now},'{device}',1,'unknown',{now},0,1)", action.as_wire()));
            }
            let read_only = || {
                let before = fixture.client.lock().unwrap().conn.total_changes();
                fixture.client.group_view(group).unwrap();
                fixture.client.own_group_member_changes(group).unwrap();
                assert_eq!(fixture.client.lock().unwrap().conn.total_changes(), before);
            };
            read_only();
            for revision in 2..=3 {
                let present = (action == GroupMemberChangeAction::Add) == (revision == 2);
                let mut members = vec!["+15551230001".to_owned(), "+15551230002".to_owned()];
                if present {
                    members.push("+15551230003".to_owned());
                }
                if action == GroupMemberChangeAction::Remove {
                    members.push("+15551230004".to_owned());
                }
                let writer = gateway.to_string();
                let metadata = group_metadata::ConversationGroupMetadata {
                    conversation_id: group,
                    name: None,
                    name_logical_revision: 1,
                    name_writer_device_id: writer.clone(),
                    members,
                    members_logical_revision: revision,
                    members_writer_device_id: writer.clone(),
                    member_revision: revision,
                    observed_at_ms: now,
                    writer_device_id: writer,
                    link: None,
                };
                assert!(
                    group_metadata::apply(
                        &fixture.client.lock().unwrap().conn,
                        &metadata,
                        gateway,
                        revision
                    )
                    .unwrap()
                );
                assert_eq!(fixture.query_text(&format!("SELECT state FROM group_member_change_requests WHERE request_id='{request}'")).as_deref(), Some("done"));
                assert_eq!(fixture.query_text(&format!("SELECT state FROM group_member_change_requests WHERE request_id='{other}'")).as_deref(), Some("unknown"));
                assert_eq!(fixture.query_text(&format!("SELECT state FROM group_member_change_requests WHERE request_id='{unmatched}'")).as_deref(), Some("unknown"));
                assert!(
                    !fixture
                        .client
                        .own_group_member_changes(group)
                        .unwrap()
                        .iter()
                        .any(|row| row.request_id == request)
                );
                assert!(
                    !fixture
                        .client
                        .group_view(group)
                        .unwrap()
                        .unwrap()
                        .member_change_settling
                );
                read_only();
            }
        }
    }

    #[test]
    fn group_member_change_requester_accepts_once_and_busy_clears_after_result() {
        let fixture = Fixture::new();
        let (conversation, gateway) = live_group(&fixture, &["+15551230001", "+15551230002"]);
        assert!(
            fixture
                .client
                .group_member_change_supported(conversation)
                .unwrap()
        );
        let before = fixture
            .client
            .pending_outbox_without_capability()
            .unwrap()
            .len();
        let accepted = fixture
            .client
            .request_group_member_change(
                conversation,
                GroupMemberChangeAction::Add,
                "+1 (415) 555-0003",
            )
            .unwrap();
        let request = accepted.request_id.unwrap();
        assert_eq!(accepted.refusal, None);
        let events = fixture.client.pending_outbox_without_capability().unwrap();
        assert_eq!(events.len(), before + 1);
        let event = events.last().unwrap();
        assert_eq!(event.purpose, EnvelopePurpose::Event);
        {
            let mut store = fixture.client.lock().unwrap();
            let (_, ctx) = store.parts();
            assert!(
                matches!(crate::open_payload(&ctx, event), Ok(crate::Opened::Payload(
                PrivatePayload::GroupMemberChangeRequest { request_id, target_gateway_id, expected_member_revision: 1, .. }
            )) if request_id == request && target_gateway_id == gateway)
            );
        }
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT member FROM group_member_change_requests WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("+14155550003")
        );
        assert_eq!(
            fixture
                .client
                .request_group_member_change(
                    conversation,
                    GroupMemberChangeAction::Add,
                    "+15551230004"
                )
                .unwrap()
                .refusal,
            Some(GroupMemberChangeRefusal::Busy)
        );
        let payload = PrivatePayload::GroupMemberChangeResult {
            request_id: request,
            conversation_id: conversation,
            target_gateway_id: gateway,
            state: "not_done".into(),
            reason: Some("rejected".into()),
        };
        assert_eq!(
            fixture
                .apply(&fixture.event(gateway, 1, 1, payload), 1)
                .applied,
            1
        );
        assert!(
            fixture
                .client
                .request_group_member_change(
                    conversation,
                    GroupMemberChangeAction::Add,
                    "+15551230004"
                )
                .unwrap()
                .request_id
                .is_some()
        );
    }

    #[test]
    fn group_member_change_requester_add_respects_recipient_limit() {
        let fixture = Fixture::new();
        let members: Vec<String> = (1..=20).map(|n| format!("+1555123{n:04}")).collect();
        let nineteen: Vec<&str> = members[..19].iter().map(String::as_str).collect();
        let twenty: Vec<&str> = members.iter().map(String::as_str).collect();
        let (under, _) = live_group(&fixture, &nineteen);
        let (full, _) = live_group(&fixture, &twenty);
        assert!(
            fixture
                .client
                .request_group_member_change(under, GroupMemberChangeAction::Add, "+15551239999")
                .unwrap()
                .request_id
                .is_some()
        );
        assert_eq!(
            fixture
                .client
                .request_group_member_change(full, GroupMemberChangeAction::Add, "+15551239999")
                .unwrap()
                .refusal,
            Some(GroupMemberChangeRefusal::Rejected)
        );
    }

    #[test]
    fn group_member_change_requester_can_remove_with_two_remaining() {
        let fixture = Fixture::new();
        let (group, _) = live_group(&fixture, &["+15551230001", "+15551230002", "+15551230003"]);
        let result = fixture
            .client
            .request_group_member_change(group, GroupMemberChangeAction::Remove, "+15551230001")
            .unwrap();
        assert!(result.request_id.is_some());
        assert_eq!(fixture.query_text(&format!("SELECT COUNT(*) FROM conversation_group_members WHERE conversation_id='{group}'")).as_deref(), Some("3"));
    }

    #[test]
    fn group_member_change_requester_support_requires_live_owner_current_epoch_capability() {
        let fixture = Fixture::new();
        let (group, gateway) = live_group(&fixture, &["+15551230001", "+15551230002"]);
        assert!(fixture.client.group_member_change_supported(group).unwrap());
        fixture.execute(&format!(
            "UPDATE group_member_change_capabilities SET key_epoch=2 WHERE device_id='{gateway}'"
        ));
        assert!(!fixture.client.group_member_change_supported(group).unwrap());
        assert!(
            !fixture
                .client
                .group_view(group)
                .unwrap()
                .unwrap()
                .can_change_members
        );
        fixture.execute(&format!(
            "UPDATE group_member_change_capabilities SET key_epoch=1 WHERE device_id='{gateway}'"
        ));
        fixture.execute(&format!(
            "UPDATE conversation_group_meta SET link_state='paused' WHERE conversation_id='{group}'"
        ));
        assert!(!fixture.client.group_member_change_supported(group).unwrap());
    }

    #[test]
    fn group_member_change_requester_admission_refusals() {
        let fixture = Fixture::new();
        let (group, _) = live_group(&fixture, &["+15551230001", "+15551230002"]);
        fixture
            .client
            .set_mms_own_address("sim", "+15551239998")
            .unwrap();
        let before = fixture
            .client
            .pending_outbox_without_capability()
            .unwrap()
            .len();
        for (id, action, member, refusal) in [
            (
                ConversationId::new(),
                GroupMemberChangeAction::Add,
                "+15551230001",
                GroupMemberChangeRefusal::GroupUnavailable,
            ),
            (
                group,
                GroupMemberChangeAction::Add,
                "+15551239998",
                GroupMemberChangeRefusal::Rejected,
            ),
            (
                group,
                GroupMemberChangeAction::Add,
                "invalid",
                GroupMemberChangeRefusal::Rejected,
            ),
            (
                group,
                GroupMemberChangeAction::Add,
                "+15551230001",
                GroupMemberChangeRefusal::AlreadyMember,
            ),
            (
                group,
                GroupMemberChangeAction::Remove,
                "+15551239999",
                GroupMemberChangeRefusal::NotMember,
            ),
            (
                group,
                GroupMemberChangeAction::Remove,
                "+15551230001",
                GroupMemberChangeRefusal::Rejected,
            ),
        ] {
            let result = fixture
                .client
                .request_group_member_change(id, action, member)
                .unwrap();
            assert_eq!((result.request_id, result.refusal), (None, Some(refusal)));
        }
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            before
        );
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM group_member_change_requests")
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn group_member_change_requester_expiry_dismiss_and_roster_settlement() {
        let fixture = Fixture::new();
        let (group, _) = live_group(&fixture, &["+15551230001", "+15551230002"]);
        let request = fixture
            .client
            .request_group_member_change(group, GroupMemberChangeAction::Add, "+15551230003")
            .unwrap()
            .request_id
            .unwrap();
        assert!(matches!(
            fixture.client.dismiss_group_member_change(request),
            Err(Error::InvalidRequest(_))
        ));
        fixture.execute(&format!(
            "UPDATE group_member_change_requests SET requested_at_ms=0 WHERE request_id='{request}'"
        ));
        let changes = fixture.client.own_group_member_changes(group).unwrap();
        assert_eq!(
            (changes[0].state, changes[0].refusal),
            (
                GroupMemberChangeState::NotDone,
                Some(GroupMemberChangeRefusal::Expired)
            )
        );
        fixture.client.dismiss_group_member_change(request).unwrap();
        fixture
            .client
            .dismiss_group_member_change(GroupMemberChangeRequestId::new())
            .unwrap();
        let next = fixture
            .client
            .request_group_member_change(group, GroupMemberChangeAction::Add, "+15551230003")
            .unwrap()
            .request_id
            .unwrap();
        fixture.execute(&format!(
            "UPDATE group_member_change_requests SET state='unknown' WHERE request_id='{next}'"
        ));
        fixture.execute(&format!("INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES('{group}','+15551230003')"));
        assert!(
            fixture
                .client
                .own_group_member_changes(group)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{next}'"
                ))
                .as_deref(),
            Some("unknown")
        );
    }

    #[test]
    fn group_member_change_unknown_removal_settles_when_roster_no_longer_contains_member() {
        let fixture = Fixture::new();
        let (group, _) = live_group(&fixture, &["+15551230001", "+15551230002", "+15551230003"]);
        let request = fixture
            .client
            .request_group_member_change(group, GroupMemberChangeAction::Remove, "+15551230003")
            .unwrap()
            .request_id
            .unwrap();
        fixture.execute(&format!(
            "UPDATE group_member_change_requests SET state='unknown' WHERE request_id='{request}'"
        ));
        fixture.execute(&format!("DELETE FROM conversation_group_members WHERE conversation_id='{group}' AND canonical_address='+15551230003'"));
        assert!(
            fixture
                .client
                .own_group_member_changes(group)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("unknown")
        );
    }

    #[test]
    fn group_member_change_requester_read_projection_never_writes_and_expiry_allows_retry() {
        let fixture = Fixture::new();
        let (group, _) = live_group(&fixture, &["+15551230001", "+15551230002"]);
        let first = fixture
            .client
            .request_group_member_change(group, GroupMemberChangeAction::Add, "+15551230003")
            .unwrap()
            .request_id
            .unwrap();
        fixture.execute(&format!(
            "UPDATE group_member_change_requests SET requested_at_ms=0 WHERE request_id='{first}'"
        ));
        let before = fixture.client.lock().unwrap().conn.total_changes();
        for _ in 0..2 {
            let view = fixture.client.group_view(group).unwrap().unwrap();
            assert_eq!(
                view.member_changes[0].state,
                GroupMemberChangeState::NotDone
            );
            assert_eq!(
                view.member_changes[0].refusal,
                Some(GroupMemberChangeRefusal::Expired)
            );
        }
        assert_eq!(fixture.client.lock().unwrap().conn.total_changes(), before);
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{first}'"
                ))
                .as_deref(),
            Some("sending")
        );
        assert!(
            fixture
                .client
                .request_group_member_change(group, GroupMemberChangeAction::Add, "+15551230004")
                .unwrap()
                .request_id
                .is_some()
        );
    }

    #[test]
    fn group_member_change_requester_prefers_synced_owner_over_stale_mapping() {
        let fixture = Fixture::new();
        let (group, owner) = live_group(&fixture, &["+15551230001", "+15551230002"]);
        let stale = DeviceId::new();
        fixture.execute(&format!("INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES('{group}','stale','{stale}','live',1,'digest',0,'token',0,0)"));
        fixture.execute(&format!("INSERT INTO group_member_change_capabilities(device_id,supported,key_epoch,producer_sequence) VALUES('{stale}',1,1,1)"));
        assert_eq!(
            fixture.client.group_member_change_owner(group).unwrap(),
            Some(owner)
        );
        let request = fixture
            .client
            .request_group_member_change(group, GroupMemberChangeAction::Add, "+15551230003")
            .unwrap()
            .request_id
            .unwrap();
        assert_eq!(fixture.query_text(&format!("SELECT target_gateway_id FROM group_member_change_requests WHERE request_id='{request}'")).as_deref(), Some(owner.to_string().as_str()));
    }

    #[test]
    fn group_member_change_requester_accepts_one_late_result_unless_dismissed() {
        let fixture = Fixture::new();
        let (group, gateway) = live_group(&fixture, &["+15551230001", "+15551230002"]);
        let first = fixture
            .client
            .request_group_member_change(group, GroupMemberChangeAction::Add, "+15551230003")
            .unwrap()
            .request_id
            .unwrap();
        fixture.execute(&format!(
            "UPDATE group_member_change_requests SET requested_at_ms=0 WHERE request_id='{first}'"
        ));
        let second = fixture
            .client
            .request_group_member_change(group, GroupMemberChangeAction::Add, "+15551230004")
            .unwrap()
            .request_id
            .unwrap();
        fixture.execute(&format!(
            "UPDATE group_member_change_requests SET requested_at_ms=0 WHERE request_id='{second}'"
        ));
        fixture.client.dismiss_group_member_change(second).unwrap();
        let result = |id, state: &str| PrivatePayload::GroupMemberChangeResult {
            request_id: id,
            conversation_id: group,
            target_gateway_id: gateway,
            state: state.into(),
            reason: None,
        };
        assert_eq!(
            fixture
                .apply(&fixture.event(gateway, 1, 1, result(first, "done")), 1)
                .applied,
            1
        );
        assert_eq!(
            fixture
                .apply(&fixture.event(gateway, 2, 1, result(first, "unknown")), 2)
                .applied,
            1
        );
        assert_eq!(
            fixture
                .apply(&fixture.event(gateway, 3, 1, result(second, "done")), 3)
                .applied,
            1
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{first}'"
                ))
                .as_deref(),
            Some("done")
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{second}'"
                ))
                .as_deref(),
            Some("dismissed")
        );
    }

    #[test]
    fn group_member_change_gateway_expired_result_cannot_be_overwritten() {
        let fixture = Fixture::new();
        let (group, gateway) = live_group(&fixture, &["+15551230001", "+15551230002"]);
        let request = fixture
            .client
            .request_group_member_change(group, GroupMemberChangeAction::Add, "+15551230003")
            .unwrap()
            .request_id
            .unwrap();
        let first = PrivatePayload::GroupMemberChangeResult {
            request_id: request,
            conversation_id: group,
            target_gateway_id: gateway,
            state: "not_done".into(),
            reason: Some("expired".into()),
        };
        let second = PrivatePayload::GroupMemberChangeResult {
            request_id: request,
            conversation_id: group,
            target_gateway_id: gateway,
            state: "done".into(),
            reason: None,
        };
        assert_eq!(
            fixture
                .apply(&fixture.event(gateway, 1, 1, first), 1)
                .applied,
            1
        );
        assert_eq!(
            fixture
                .apply(&fixture.event(gateway, 2, 1, second), 2)
                .applied,
            1
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("not_done")
        );
    }

    #[test]
    fn group_member_change_requester_view_settling_follows_revision_and_time() {
        let fixture = Fixture::new();
        let (group, _) = live_group(&fixture, &["+15551230001", "+15551230002"]);
        let request = fixture
            .client
            .request_group_member_change(group, GroupMemberChangeAction::Add, "+15551230003")
            .unwrap()
            .request_id
            .unwrap();
        let view = fixture.client.group_view(group).unwrap().unwrap();
        assert!(view.can_change_members && view.member_change_settling);
        assert_eq!(view.member_changes.len(), 1);
        fixture.execute(&format!(
            "UPDATE group_member_change_requests SET state='done' WHERE request_id='{request}'"
        ));
        assert!(
            fixture
                .client
                .group_view(group)
                .unwrap()
                .unwrap()
                .member_change_settling
        );
        fixture.execute(&format!(
            "UPDATE conversation_group_meta SET member_revision=2 WHERE conversation_id='{group}'"
        ));
        assert!(
            !fixture
                .client
                .group_view(group)
                .unwrap()
                .unwrap()
                .member_change_settling
        );
        fixture.execute(&format!(
            "UPDATE conversation_group_meta SET member_revision=1 WHERE conversation_id='{group}'"
        ));
        fixture.execute(&format!(
            "UPDATE group_member_change_requests SET updated_at_ms=0 WHERE request_id='{request}'"
        ));
        assert!(
            !fixture
                .client
                .group_view(group)
                .unwrap()
                .unwrap()
                .member_change_settling
        );
    }

    #[test]
    fn group_member_change_requester_view_bounds_terminal_history_to_the_settle_window() {
        let fixture = Fixture::new();
        let (group, _) = live_group(&fixture, &["+15551230001", "+15551230002"]);
        let request = fixture
            .client
            .request_group_member_change(group, GroupMemberChangeAction::Add, "+15551230003")
            .unwrap()
            .request_id
            .unwrap();
        fixture.execute(&format!(
            "UPDATE group_member_change_requests SET state='done',updated_at_ms=0 WHERE request_id='{request}'"
        ));
        let old = fixture.client.group_view(group).unwrap().unwrap();
        assert!(old.member_changes.is_empty());
        assert!(!old.member_change_settling);
        fixture.execute(&format!(
            "UPDATE group_member_change_requests SET state='not_done',updated_at_ms=0 WHERE request_id='{request}'"
        ));
        let old_not_done = fixture.client.group_view(group).unwrap().unwrap();
        assert_eq!(old_not_done.member_changes.len(), 1);
        fixture.execute(&format!(
            "UPDATE group_member_change_requests SET state='done',updated_at_ms={} WHERE request_id='{request}'",
            notifications::now_ms()
        ));
        let recent = fixture.client.group_view(group).unwrap().unwrap();
        assert!(recent.member_changes.is_empty());
        assert!(recent.member_change_settling);
    }
}

#[cfg(test)]
mod gateway_tests {
    use super::*;
    use crate::reaction_tests::Fixture;

    fn setup() -> (Fixture, ConversationId, GroupMemberChangeRequestId) {
        let fixture = Fixture::new();
        let conversation = ConversationId::new();
        let request = GroupMemberChangeRequestId::new();
        let device = fixture.device_id;
        let now = notifications::now_ms();
        fixture.execute(&format!("INSERT INTO group_member_change_capabilities(device_id,supported,key_epoch,producer_sequence) VALUES('{device}',1,1,1)"));
        fixture.execute(&format!("INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES('{conversation}','google','{device}','live',1,'digest',0,'snapshot',0,0)"));
        for address in ["+15551230001", "+15551230002"] {
            fixture.execute(&format!("INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES('{conversation}','{address}')"));
        }
        fixture.execute(&format!("INSERT INTO group_member_change_requests(request_id,conversation_id,target_gateway_id,action,member,expected_member_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES('{request}','{conversation}','{device}','add','+15551230003',1,{now},'{}',1,'sending',{now},0,1)", DeviceId::new()));
        (fixture, conversation, request)
    }

    #[test]
    fn group_member_change_gateway_discovery_lists_unrunnable_until_begin() {
        for (change, reason) in [
            ("mapping", GroupMemberChangeRefusal::GroupUnavailable),
            ("paused", GroupMemberChangeRefusal::GroupUnavailable),
            ("unowned", GroupMemberChangeRefusal::GroupUnavailable),
            ("key_epoch=2", GroupMemberChangeRefusal::Expired),
            ("requested_at_ms=1", GroupMemberChangeRefusal::Expired),
            ("action='future'", GroupMemberChangeRefusal::Rejected),
        ] {
            let (fixture, conversation, request) = setup();
            if change == "mapping" {
                fixture.execute(&format!(
                    "DELETE FROM rcs_group_mapping WHERE conversation_id='{conversation}'"
                ));
            } else if change == "paused" {
                fixture.execute(&format!("UPDATE rcs_group_mapping SET state='paused' WHERE conversation_id='{conversation}'"));
            } else if change == "unowned" {
                fixture.execute(&format!("UPDATE rcs_group_mapping SET gateway_device_id='{}' WHERE conversation_id='{conversation}'", DeviceId::new()));
            } else {
                fixture.execute(&format!(
                    "UPDATE group_member_change_requests SET {change} WHERE request_id='{request}'"
                ));
            }
            let before = fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len();
            for _ in 0..2 {
                let jobs = fixture.client.pending_group_member_change_jobs().unwrap();
                assert_eq!(jobs.len(), 1, "{change}");
                assert_eq!(jobs[0].request_id, request);
                assert!(jobs[0].google_conversation_id.is_empty());
                assert!(jobs[0].member_digest.is_empty());
                if change == "action='future'" {
                    assert_eq!(jobs[0].action, GroupMemberChangeAction::Add);
                }
                assert_eq!(
                    fixture
                        .client
                        .pending_outbox_without_capability()
                        .unwrap()
                        .len(),
                    before
                );
            }
            assert_eq!(
                fixture
                    .client
                    .begin_group_member_change_attempt(request)
                    .unwrap(),
                GroupMemberChangeAttemptDecision::Refused(reason)
            );
            assert_eq!(fixture.query_text(&format!("SELECT state FROM group_member_change_requests WHERE request_id='{request}'")).as_deref(), Some("not_done"), "{change}");
            assert_eq!(fixture.query_text(&format!("SELECT refusal FROM group_member_change_requests WHERE request_id='{request}'")).as_deref(), Some(reason.as_wire()), "{change}");
            assert!(
                fixture
                    .client
                    .pending_group_member_change_jobs()
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                fixture
                    .client
                    .pending_outbox_without_capability()
                    .unwrap()
                    .len(),
                before + 1,
                "{change}"
            );
        }
    }

    #[test]
    fn group_member_change_refresh_is_read_only_without_releasable_fence() {
        let (fixture, _, request) = setup();
        let before = fixture.client.lock().unwrap().conn.total_changes();
        assert_eq!(
            fixture.client.begin_group_member_change_refresh().unwrap(),
            0
        );
        assert_eq!(
            fixture.client.begin_group_member_change_refresh().unwrap(),
            0
        );
        assert_eq!(fixture.client.lock().unwrap().conn.total_changes(), before);
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        let before = fixture.client.lock().unwrap().conn.total_changes();
        assert_eq!(
            fixture.client.begin_group_member_change_refresh().unwrap(),
            0
        );
        assert_eq!(fixture.client.lock().unwrap().conn.total_changes(), before);
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(0, "snapshot")
                .unwrap(),
            0
        );
    }

    #[test]
    fn group_member_change_refresh_settles_previous_session_before_marker() {
        let (fixture, _, request) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        let _restart = TestExecutorSession::new();
        let marker = fixture.client.begin_group_member_change_refresh().unwrap();
        let sequence: u64 = fixture
            .query_text(&format!(
                "SELECT commit_seq FROM group_member_change_attempts WHERE request_id='{request}'"
            ))
            .unwrap()
            .parse()
            .unwrap();
        assert!(marker > sequence && sequence > 0);
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(0, "snapshot")
                .unwrap(),
            0
        );
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(marker, "snapshot")
                .unwrap(),
            1
        );
    }

    #[test]
    fn group_member_change_gateway_discovery_keeps_fenced_request() {
        let (fixture, conversation, request) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        let other = GroupMemberChangeRequestId::new();
        let now = notifications::now_ms();
        fixture.execute(&format!("INSERT INTO group_member_change_requests(request_id,conversation_id,target_gateway_id,action,member,expected_member_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES('{other}','{conversation}','{}','add','+15551230004',2,{now},'{}',1,'sending',{now},0,1)", fixture.device_id, DeviceId::new()));
        let jobs = fixture.client.pending_group_member_change_jobs().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].request_id, other);
    }

    #[test]
    fn group_member_change_gateway_historical_request_is_never_answered() {
        let (fixture, _, request) = setup();
        fixture.execute(&format!(
            "UPDATE group_member_change_requests SET from_snapshot=1 WHERE request_id='{request}'"
        ));
        let before = fixture
            .client
            .pending_outbox_without_capability()
            .unwrap()
            .len();
        assert!(
            fixture
                .client
                .pending_group_member_change_jobs()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::NotPending
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("sending")
        );
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            before
        );
    }

    #[test]
    fn group_member_change_gateway_admission_follows_synced_owner() {
        let (winner, conversation, winning_request) = setup();
        let (loser, loser_conversation, losing_request) = setup();
        let owner = winner.device_id;
        loser.execute(&format!("UPDATE rcs_group_mapping SET conversation_id='{conversation}' WHERE conversation_id='{loser_conversation}'"));
        loser.execute(&format!("UPDATE conversation_group_members SET conversation_id='{conversation}' WHERE conversation_id='{loser_conversation}'"));
        loser.execute(&format!("UPDATE group_member_change_requests SET conversation_id='{conversation}' WHERE request_id='{losing_request}'"));
        loser.execute(&format!("INSERT INTO group_member_change_capabilities(device_id,supported,key_epoch,producer_sequence) VALUES('{owner}',1,1,1)"));
        let writer = owner.to_string();
        let metadata = group_metadata::ConversationGroupMetadata {
            conversation_id: conversation,
            name: None,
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
                writer_device_id: writer,
                state: group_metadata::GroupLinkSync::Live,
                create: group_metadata::GroupCreateSync::None,
            }),
        };
        for fixture in [&winner, &loser] {
            assert!(
                group_metadata::apply(&fixture.client.lock().unwrap().conn, &metadata, owner, 1)
                    .unwrap()
            );
        }
        assert!(matches!(
            winner
                .client
                .begin_group_member_change_attempt(winning_request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Proceed(_)
        ));
        let before = loser
            .client
            .pending_outbox_without_capability()
            .unwrap()
            .len();
        assert_eq!(
            loser
                .client
                .begin_group_member_change_attempt(losing_request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Refused(GroupMemberChangeRefusal::GroupUnavailable)
        );
        assert_eq!(loser.query_text(&format!("SELECT state FROM group_member_change_requests WHERE request_id='{losing_request}'")).as_deref(), Some("not_done"));
        assert_eq!(
            loser
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            before + 1
        );
    }

    #[test]
    fn group_member_change_gateway_one_attempt_and_release() {
        let (fixture, conversation, request) = setup();
        assert_eq!(
            fixture
                .client
                .pending_group_member_change_jobs()
                .unwrap()
                .len(),
            1
        );
        assert!(matches!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Proceed(_)
        ));
        assert!(
            conversation_is_fenced(&fixture.client.lock().unwrap().conn, conversation).unwrap()
        );
        fixture
            .client
            .record_group_member_change_outcome(request, GroupMemberChangeOutcome::Done, None)
            .unwrap();
        assert!(matches!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::NotPending
        ));
        let started = fixture.client.begin_group_member_change_refresh().unwrap();
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(started, "wrong")
                .unwrap(),
            0
        );
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(started, "snapshot")
                .unwrap(),
            1
        );
        assert!(
            !conversation_is_fenced(&fixture.client.lock().unwrap().conn, conversation).unwrap()
        );
    }

    #[test]
    fn group_member_change_gateway_current_session_attempt_remains_live() {
        let (fixture, conversation, request) = setup();
        assert!(matches!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Proceed(_)
        ));
        let before = fixture
            .client
            .pending_outbox_without_capability()
            .unwrap()
            .len();
        assert_eq!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::NotPending
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("sending")
        );
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            before
        );
        assert!(
            conversation_is_fenced(&fixture.client.lock().unwrap().conn, conversation).unwrap()
        );
        assert!(
            fixture
                .client
                .pending_group_member_change_jobs()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            before
        );
        let other = GroupMemberChangeRequestId::new();
        let now = notifications::now_ms();
        fixture.execute(&format!("INSERT INTO group_member_change_requests(request_id,conversation_id,target_gateway_id,action,member,expected_member_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES('{other}','{conversation}','{}','add','+15551230004',1,{now},'{}',1,'sending',{now},0,1)", fixture.device_id, DeviceId::new()));
        assert_eq!(
            fixture
                .client
                .begin_group_member_change_attempt(other)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Refused(GroupMemberChangeRefusal::Busy)
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("sending")
        );
        fixture
            .client
            .record_group_member_change_outcome(request, GroupMemberChangeOutcome::Done, None)
            .unwrap();
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("done")
        );
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            before + 2
        );
    }

    #[test]
    fn group_member_change_gateway_pending_recovers_interrupted_attempt() {
        let (fixture, conversation, request) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        let _restart = TestExecutorSession::new();
        let before = fixture
            .client
            .pending_outbox_without_capability()
            .unwrap()
            .len();
        assert!(
            fixture
                .client
                .pending_group_member_change_jobs()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            before + 1
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("unknown")
        );
        assert!(
            conversation_is_fenced(&fixture.client.lock().unwrap().conn, conversation).unwrap()
        );
        assert_eq!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::NotPending
        );
        assert!(
            fixture
                .client
                .pending_group_member_change_jobs()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            before + 1
        );
    }

    #[test]
    fn group_member_change_gateway_executor_session_is_shared_by_client_handles() {
        let (fixture, _, _) = setup();
        let other = Client::open(
            crate::ClientConfig {
                database_path: fixture.database_path.clone(),
                vault_id: fixture.vault_id,
                device_id: fixture.device_id,
            },
            crate::DatabaseKey::new(&[41; 32]).unwrap(),
        )
        .unwrap();
        let session = executor_session();
        assert_eq!(other.lock().unwrap().config.device_id, fixture.device_id);
        assert_eq!(executor_session(), session);
    }

    #[test]
    fn group_member_change_gateway_executor_session_survives_store_reopen() {
        let (mut fixture, _, request) = setup();
        assert!(matches!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Proceed(_)
        ));
        let before = fixture
            .client
            .pending_outbox_without_capability()
            .unwrap()
            .len();
        let config = crate::ClientConfig {
            database_path: fixture.database_path.clone(),
            vault_id: fixture.vault_id,
            device_id: fixture.device_id,
        };
        let previous = executor_session();
        let replacement = Fixture::new();
        let old = std::mem::replace(&mut fixture.client, replacement.client.clone());
        drop(old);
        let reopened = Client::open(config, crate::DatabaseKey::new(&[41; 32]).unwrap()).unwrap();
        let root = peppy_crypto::derive_root_key("correct horse battery staple", &fixture.profile)
            .unwrap();
        let header =
            peppy_crypto::create_vault_check_header(&root, fixture.profile.clone()).unwrap();
        reopened
            .unlock(&fixture.profile, &header, "correct horse battery staple")
            .unwrap();
        assert_eq!(executor_session(), previous);
        assert!(
            reopened
                .pending_group_member_change_jobs()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reopened.begin_group_member_change_attempt(request).unwrap(),
            GroupMemberChangeAttemptDecision::NotPending
        );
        assert_eq!(
            reopened.pending_outbox_without_capability().unwrap().len(),
            before
        );
        reopened
            .record_group_member_change_outcome(request, GroupMemberChangeOutcome::Done, None)
            .unwrap();
        let state: String = reopened
            .lock()
            .unwrap()
            .conn
            .query_row(
                "SELECT state FROM group_member_change_requests WHERE request_id=?",
                [request.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "done");
    }

    #[test]
    fn group_member_change_gateway_not_done_clears_fence() {
        let (fixture, conversation, request) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        fixture
            .client
            .record_group_member_change_outcome(
                request,
                GroupMemberChangeOutcome::NotDone,
                Some(GroupMemberChangeRefusal::Rejected),
            )
            .unwrap();
        assert!(
            !conversation_is_fenced(&fixture.client.lock().unwrap().conn, conversation).unwrap()
        );
    }

    #[test]
    fn group_member_change_gateway_refuses_stale_revision_and_replies() {
        let (fixture, _, request) = setup();
        fixture.execute(&format!("UPDATE group_member_change_requests SET expected_member_revision=2 WHERE request_id='{request}'"));
        assert_eq!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Refused(GroupMemberChangeRefusal::MembersChanged)
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT refusal FROM group_member_change_requests WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("members_changed")
        );
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn group_member_change_gateway_release_requires_refresh_after_commit() {
        let (fixture, conversation, request) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        fixture
            .client
            .record_group_member_change_outcome(request, GroupMemberChangeOutcome::Unknown, None)
            .unwrap();
        let commit: u64 = fixture
            .query_text(&format!(
                "SELECT commit_seq FROM group_member_change_attempts WHERE request_id='{request}'"
            ))
            .unwrap()
            .parse()
            .unwrap();
        let marker = fixture.client.begin_group_member_change_refresh().unwrap();
        assert!(marker > commit);
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(commit - 1, "snapshot")
                .unwrap(),
            0
        );
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(commit, "other")
                .unwrap(),
            0
        );
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(marker, "snapshot")
                .unwrap(),
            1
        );
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(marker, "snapshot")
                .unwrap(),
            0
        );
        assert!(
            !conversation_is_fenced(&fixture.client.lock().unwrap().conn, conversation).unwrap()
        );
    }

    #[test]
    fn group_member_change_gateway_refresh_marker_orders_commit() {
        let (fixture, conversation, request) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        let before = fixture.client.begin_group_member_change_refresh().unwrap();
        fixture
            .client
            .record_group_member_change_outcome(request, GroupMemberChangeOutcome::Done, None)
            .unwrap();
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(before, "snapshot")
                .unwrap(),
            0
        );
        assert!(
            conversation_is_fenced(&fixture.client.lock().unwrap().conn, conversation).unwrap()
        );
        let after = fixture.client.begin_group_member_change_refresh().unwrap();
        assert!(after > before);
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(after, "snapshot")
                .unwrap(),
            1
        );
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(after, "snapshot")
                .unwrap(),
            0
        );
    }

    #[test]
    fn group_member_change_gateway_refresh_releases_only_ingested_new_token() {
        let (fixture, conversation, request) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        let _restart = TestExecutorSession::new();
        let marker = fixture.client.begin_group_member_change_refresh().unwrap();
        let sequence: u64 = fixture
            .query_text(&format!(
                "SELECT commit_seq FROM group_member_change_attempts WHERE request_id='{request}'"
            ))
            .unwrap()
            .parse()
            .unwrap();
        assert!(marker > sequence && sequence > 0);
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(marker, "1:2:2")
                .unwrap(),
            0
        );
        let participant = |number: &str, is_self: bool| {
            serde_json::json!({
                "participant_id": format!("p-{number}"), "identifier_type": 1,
                "raw_number": number, "formatted_number": number, "participant_id_present": true,
                "number_present": true, "visible": true, "self": is_self,
                "canonical_address": number, "canonical_address_present": true, "display_name": ""
            })
        };
        let snapshot = serde_json::json!({
            "code": "conversation_candidate_snapshot", "snapshot_token": "1:2:2",
            "generation": 1, "stream_epoch": 2, "revision": 2,
            "run_incarnation": "run", "pairing_evidence_id": "pairing", "complete": true,
            "conversations": [{
                "google_conversation_id": "google", "conversation_type": 2, "conversation_status": 1,
                "classification": "eligible", "group": true, "visible_non_self_count": 2,
                "last_message_ms": 0, "participants": [
                    participant("+14155550000", true), participant("+15551230001", false), participant("+15551230002", false)
                ], "name": "", "is_group_chat": true, "read_only": false,
                "invisible_participant_count": 0, "member_digest": "digest"
            }]
        });
        fixture
            .client
            .ingest_group_candidates(&snapshot.to_string(), notifications::now_ms())
            .unwrap();
        let own = GroupMemberChangeRequestId::new();
        let now = notifications::now_ms();
        fixture.execute(&format!("INSERT INTO group_member_change_requests(request_id,conversation_id,target_gateway_id,action,member,expected_member_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES('{own}','{conversation}','{}','add','+15551230001',1,{now},'{}',1,'unknown',{now},0,1)", fixture.device_id, fixture.device_id));
        fixture
            .client
            .ingest_group_candidates(&snapshot.to_string(), now)
            .unwrap();
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{own}'"
                ))
                .as_deref(),
            Some("done")
        );
        assert_eq!(fixture.query_text(&format!("SELECT snapshot_token FROM rcs_group_mapping WHERE conversation_id='{conversation}'")).as_deref(), Some("1:2:2"));
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(marker, "1:2:2")
                .unwrap(),
            1
        );
    }

    #[test]
    fn group_member_change_refresh_counter_survives_store_reopen() {
        let (mut fixture, _, request) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        fixture
            .client
            .record_group_member_change_outcome(request, GroupMemberChangeOutcome::Done, None)
            .unwrap();
        let config = crate::ClientConfig {
            database_path: fixture.database_path.clone(),
            vault_id: fixture.vault_id,
            device_id: fixture.device_id,
        };
        let a = fixture.client.begin_group_member_change_refresh().unwrap();
        let b = fixture.client.begin_group_member_change_refresh().unwrap();
        assert!(b > a && a > 0);
        let replacement = Fixture::new();
        drop(std::mem::replace(
            &mut fixture.client,
            replacement.client.clone(),
        ));
        let reopened = Client::open(config, crate::DatabaseKey::new(&[41; 32]).unwrap()).unwrap();
        let root = peppy_crypto::derive_root_key("correct horse battery staple", &fixture.profile)
            .unwrap();
        let header =
            peppy_crypto::create_vault_check_header(&root, fixture.profile.clone()).unwrap();
        reopened
            .unlock(&fixture.profile, &header, "correct horse battery staple")
            .unwrap();
        assert!(reopened.begin_group_member_change_refresh().unwrap() > b);
    }

    #[test]
    fn group_member_change_interrupted_attempt_gets_a_new_commit_sequence() {
        let (fixture, _, request) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        let marker = fixture.client.begin_group_member_change_refresh().unwrap();
        let _restart = TestExecutorSession::new();
        assert!(
            fixture
                .client
                .pending_group_member_change_jobs()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(marker, "snapshot")
                .unwrap(),
            0
        );
        let later = fixture.client.begin_group_member_change_refresh().unwrap();
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(later, "snapshot")
                .unwrap(),
            1
        );
    }

    #[test]
    fn group_member_change_refresh_counter_fails_closed_on_overflow() {
        let (fixture, _, request) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        fixture
            .client
            .record_group_member_change_outcome(request, GroupMemberChangeOutcome::Done, None)
            .unwrap();
        fixture.execute("UPDATE metadata SET v='9223372036854775807' WHERE k='group_member_change_refresh_sequence'");
        assert!(matches!(
            fixture.client.begin_group_member_change_refresh(),
            Err(Error::Database)
        ));
    }

    #[test]
    fn group_member_change_gateway_non_live_mapping_releases_fence() {
        let (fixture, conversation, request) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        fixture
            .client
            .record_group_member_change_outcome(request, GroupMemberChangeOutcome::Done, None)
            .unwrap();
        fixture.execute(&format!(
            "UPDATE rcs_group_mapping SET state='paused' WHERE conversation_id='{conversation}'"
        ));
        let marker = fixture.client.begin_group_member_change_refresh().unwrap();
        assert_eq!(
            fixture
                .client
                .release_group_member_change_fences(marker, "unrelated")
                .unwrap(),
            1
        );
    }

    #[test]
    fn group_member_change_gateway_refusal_checks_are_terminal() {
        for (change, expected) in [
            ("key_epoch=2", GroupMemberChangeRefusal::Expired),
            ("requested_at_ms=0", GroupMemberChangeRefusal::Expired),
            (
                "requested_at_ms=9223372036854775807",
                GroupMemberChangeRefusal::Expired,
            ),
            (
                "member='+15551230001'",
                GroupMemberChangeRefusal::AlreadyMember,
            ),
            (
                "action='remove',member='+15551230003'",
                GroupMemberChangeRefusal::NotMember,
            ),
            (
                "action='remove',member='+15551230001'",
                GroupMemberChangeRefusal::Rejected,
            ),
        ] {
            let (fixture, _, request) = setup();
            fixture.execute(&format!(
                "UPDATE group_member_change_requests SET {change} WHERE request_id='{request}'"
            ));
            assert_eq!(
                fixture
                    .client
                    .begin_group_member_change_attempt(request)
                    .unwrap(),
                GroupMemberChangeAttemptDecision::Refused(expected),
                "{change}"
            );
            assert_eq!(fixture.query_text(&format!("SELECT state FROM group_member_change_requests WHERE request_id='{request}'")).as_deref(), Some("not_done"));
            assert_eq!(fixture.query_text(&format!("SELECT refusal FROM group_member_change_requests WHERE request_id='{request}'")).as_deref(), Some(expected.as_wire()));
            assert_eq!(
                fixture
                    .client
                    .pending_outbox_without_capability()
                    .unwrap()
                    .len(),
                1
            );
        }
    }

    #[test]
    fn group_member_change_gateway_rejects_own_address() {
        let (fixture, _, request) = setup();
        fixture
            .client
            .set_mms_own_address("sim", "+14155550003")
            .unwrap();
        fixture.execute(&format!("UPDATE group_member_change_requests SET member='+14155550003' WHERE request_id='{request}'"));
        assert_eq!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Refused(GroupMemberChangeRefusal::Rejected)
        );
    }

    #[test]
    fn group_member_change_gateway_rejects_unowned_mapping() {
        let (fixture, conversation, request) = setup();
        fixture.execute(&format!("UPDATE rcs_group_mapping SET gateway_device_id='{}' WHERE conversation_id='{conversation}'", DeviceId::new()));
        assert_eq!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Refused(GroupMemberChangeRefusal::GroupUnavailable)
        );
    }

    #[test]
    fn group_member_change_gateway_busy_for_any_requester_until_release() {
        let (fixture, conversation, first) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(first)
            .unwrap();
        fixture
            .client
            .record_group_member_change_outcome(first, GroupMemberChangeOutcome::Done, None)
            .unwrap();
        for requester in [fixture.device_id, DeviceId::new()] {
            let request = GroupMemberChangeRequestId::new();
            let now = notifications::now_ms();
            fixture.execute(&format!("INSERT INTO group_member_change_requests(request_id,conversation_id,target_gateway_id,action,member,expected_member_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES('{request}','{conversation}','{}','add','+15551230004',1,{now},'{requester}',1,'sending',{now},0,1)", fixture.device_id));
            assert_eq!(
                fixture
                    .client
                    .begin_group_member_change_attempt(request)
                    .unwrap(),
                GroupMemberChangeAttemptDecision::Refused(GroupMemberChangeRefusal::Busy)
            );
        }
    }

    #[test]
    fn group_member_change_gateway_pending_filters_unsafe_requests() {
        let (fixture, _, request) = setup();
        let jobs = fixture.client.pending_group_member_change_jobs().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].member_digest, "digest");
        assert_eq!(jobs[0].google_conversation_id, "google");
        for change in [
            "from_snapshot=1",
            "target_gateway_id='00000000-0000-0000-0000-000000000000'",
        ] {
            fixture.execute(&format!(
                "UPDATE group_member_change_requests SET {change} WHERE request_id='{request}'"
            ));
            assert!(
                fixture
                    .client
                    .pending_group_member_change_jobs()
                    .unwrap()
                    .is_empty(),
                "{change}"
            );
            fixture.execute(&format!("UPDATE group_member_change_requests SET from_snapshot=0,key_epoch=1,action='add',state='sending',refusal=NULL,target_gateway_id='{}' WHERE request_id='{request}'", fixture.device_id));
        }
        let session = executor_session();
        fixture.execute(&format!(
            "INSERT INTO group_member_change_attempts(request_id,begun_at_ms,executor_session) VALUES('{request}',1,'{session}')"
        ));
        assert!(
            fixture
                .client
                .pending_group_member_change_jobs()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn group_member_change_gateway_refuses_full_group() {
        let (fixture, conversation, request) = setup();
        for n in 3..=20 {
            fixture.execute(&format!("INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES('{conversation}','+1555222{n:04}')"));
        }
        assert_eq!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Refused(GroupMemberChangeRefusal::Rejected)
        );
    }

    #[test]
    fn group_member_change_gateway_unknown_and_repeat_outcomes_do_not_retry() {
        let (fixture, conversation, request) = setup();
        fixture
            .client
            .begin_group_member_change_attempt(request)
            .unwrap();
        fixture
            .client
            .record_group_member_change_outcome(request, GroupMemberChangeOutcome::Unknown, None)
            .unwrap();
        let count = fixture
            .client
            .pending_outbox_without_capability()
            .unwrap()
            .len();
        fixture
            .client
            .record_group_member_change_outcome(request, GroupMemberChangeOutcome::Done, None)
            .unwrap();
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            count
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT state FROM group_member_change_requests WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("unknown")
        );
        assert!(
            conversation_is_fenced(&fixture.client.lock().unwrap().conn, conversation).unwrap()
        );
    }

    #[test]
    fn group_member_change_gateway_two_client_round_trip() {
        for (outcome, reason, expected) in [
            (GroupMemberChangeOutcome::Done, None, "done"),
            (
                GroupMemberChangeOutcome::NotDone,
                Some(GroupMemberChangeRefusal::Rejected),
                "not_done",
            ),
            (GroupMemberChangeOutcome::Unknown, None, "unknown"),
        ] {
            let (fixture, conversation, dummy) = setup();
            fixture.execute(&format!(
                "DELETE FROM group_member_change_requests WHERE request_id='{dummy}'"
            ));
            let requester = open_requester(&fixture, conversation);
            let request = requester
                .request_group_member_change(
                    conversation,
                    GroupMemberChangeAction::Add,
                    "+15551230003",
                )
                .unwrap()
                .request_id
                .unwrap();
            let wire = requester
                .pending_outbox_without_capability()
                .unwrap()
                .pop()
                .unwrap();
            fixture.client.ingest(&wire, crate::Cursor(1)).unwrap();
            assert_eq!(fixture.client.apply_pending(100).unwrap().applied, 1);
            assert_eq!(
                fixture.client.pending_group_member_change_jobs().unwrap()[0].request_id,
                request
            );
            assert!(matches!(
                fixture
                    .client
                    .begin_group_member_change_attempt(request)
                    .unwrap(),
                GroupMemberChangeAttemptDecision::Proceed(_)
            ));
            fixture
                .client
                .record_group_member_change_outcome(request, outcome, reason)
                .unwrap();
            let result = fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .pop()
                .unwrap();
            requester.ingest(&result, crate::Cursor(1)).unwrap();
            assert_eq!(requester.apply_pending(100).unwrap().applied, 1);
            let store = requester.lock().unwrap();
            let state: String = store
                .conn
                .query_row(
                    "SELECT state FROM group_member_change_requests WHERE request_id=?",
                    [request.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(state, expected);
        }
    }

    /// A requester whose device is a member of `conversation`'s live group, with the gateway's
    /// capability for epoch 1 already synced.
    fn open_requester(fixture: &Fixture, conversation: ConversationId) -> Client {
        let requester = Client::open(
            crate::ClientConfig {
                database_path: fixture.database_path.with_file_name("requester.db"),
                vault_id: fixture.vault_id,
                device_id: DeviceId::new(),
            },
            crate::DatabaseKey::new(&[42; 32]).unwrap(),
        )
        .unwrap();
        let root = peppy_crypto::derive_root_key("correct horse battery staple", &fixture.profile)
            .unwrap();
        let header =
            peppy_crypto::create_vault_check_header(&root, fixture.profile.clone()).unwrap();
        requester
            .unlock(&fixture.profile, &header, "correct horse battery staple")
            .unwrap();
        let gateway = fixture.device_id;
        let metadata = crate::group_metadata::ConversationGroupMetadata {
            conversation_id: conversation,
            name: None,
            name_logical_revision: 1,
            name_writer_device_id: gateway.to_string(),
            members: vec!["+15551230001".into(), "+15551230002".into()],
            members_logical_revision: 1,
            members_writer_device_id: gateway.to_string(),
            member_revision: 1,
            observed_at_ms: 1,
            writer_device_id: gateway.to_string(),
            link: Some(crate::group_metadata::GroupLinkAuthority {
                logical_revision: 1,
                writer_device_id: gateway.to_string(),
                state: crate::group_metadata::GroupLinkSync::Live,
                create: crate::group_metadata::GroupCreateSync::None,
            }),
        };
        {
            let store = requester.lock().unwrap();
            assert!(crate::group_metadata::apply(&store.conn, &metadata, gateway, 1).unwrap());
            store.conn.execute("INSERT INTO group_member_change_capabilities(device_id,supported,key_epoch,producer_sequence) VALUES(?,1,1,1)", [gateway.to_string()]).unwrap();
        }
        requester
    }

    /// Epoch 2 of the vault, one header shared by every client, as a real vault would hold it.
    fn epoch_two(
        vault_id: crate::VaultId,
    ) -> (peppy_crypto::KeyProfile, peppy_crypto::VaultCheckHeader) {
        let profile = peppy_crypto::KeyProfile::new(vault_id.0, 2).unwrap();
        let root = peppy_crypto::derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        (profile, header)
    }

    fn activate_epoch_two(
        client: &Client,
        epoch: &(peppy_crypto::KeyProfile, peppy_crypto::VaultCheckHeader),
    ) {
        client
            .unlock(&epoch.0, &epoch.1, "correct horse battery staple")
            .unwrap();
        client.activate_epoch(2).unwrap();
    }

    /// The requester admits a request under epoch 1. With `backlogged`, the row is left unsealed
    /// past admission (a full outbox), so the epoch-2 activation seals it under the new epoch.
    /// Both sides then run at epoch 2; the returned envelope is the request's wire form.
    fn request_across_rotation(
        backlogged: bool,
    ) -> (Fixture, GroupMemberChangeRequestId, crate::Envelope) {
        let (fixture, conversation, dummy) = setup();
        fixture.execute(&format!(
            "DELETE FROM group_member_change_requests WHERE request_id='{dummy}'"
        ));
        let epoch = epoch_two(fixture.vault_id);
        let requester = open_requester(&fixture, conversation);
        if backlogged {
            // Two full seal passes of backlog run under epoch 1 before the rotation (admission and
            // the unlock that precedes activation), so the request is still plaintext when epoch 2
            // activates and its seal pass takes it under the new epoch.
            let mut store = requester.lock().unwrap();
            let (conn, ctx) = store.parts();
            for _ in 0..2 * crate::MAX_SEAL_BATCH {
                crate::enqueue_without_sealing(
                    conn,
                    &ctx,
                    EnvelopePurpose::Event,
                    None,
                    None,
                    &PrivatePayload::GroupMemberChangeCapability { supported: true },
                )
                .unwrap();
            }
        }
        let request = requester
            .request_group_member_change(conversation, GroupMemberChangeAction::Add, "+15551230003")
            .unwrap()
            .request_id
            .unwrap();
        let (envelope_id, state): (String, String) = requester
            .lock()
            .unwrap()
            .conn
            .query_row(
                "SELECT envelope_id,state FROM outbox ORDER BY seq DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, if backlogged { "unsealed" } else { "queued" });
        activate_epoch_two(&requester, &epoch);
        let wire = requester
            .pending_outbox_without_capability()
            .unwrap()
            .into_iter()
            .find(|envelope| envelope.envelope_id.to_string() == envelope_id)
            .unwrap();
        assert_eq!(wire.key_epoch, if backlogged { 2 } else { 1 });
        activate_epoch_two(&fixture.client, &epoch);
        fixture.execute(&format!(
            "UPDATE group_member_change_capabilities SET key_epoch=2 WHERE device_id='{}'",
            fixture.device_id
        ));
        (fixture, request, wire)
    }

    #[test]
    fn group_member_change_request_admitted_before_rotation_is_refused_when_sealed_late() {
        let (fixture, request, wire) = request_across_rotation(true);
        fixture.client.ingest(&wire, crate::Cursor(1)).unwrap();
        assert_eq!(fixture.client.apply_pending(100).unwrap().applied, 1);
        let results_before = fixture
            .client
            .pending_outbox_without_capability()
            .unwrap()
            .len();
        assert_eq!(
            fixture.client.pending_group_member_change_jobs().unwrap()[0].request_id,
            request
        );
        assert_eq!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Refused(GroupMemberChangeRefusal::Expired)
        );
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            results_before + 1
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT COUNT(*) FROM group_member_change_attempts WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn group_member_change_request_without_admission_epoch_is_ingested_unverified() {
        let (fixture, conversation, dummy) = setup();
        fixture.execute(&format!(
            "DELETE FROM group_member_change_requests WHERE request_id='{dummy}'"
        ));
        let request = GroupMemberChangeRequestId::new();
        let payload = serde_json::json!({
            "kind": "group_member_change_request", "request_id": request,
            "conversation_id": conversation, "target_gateway_id": fixture.device_id,
            "action": "add", "member": "+15551230003",
            "expected_member_revision": 1, "requested_at_ms": notifications::now_ms()
        });
        let report = fixture.apply(&fixture.event(DeviceId::new(), 1, 1, payload), 1);
        assert_eq!((report.applied, report.quarantined), (1, 0));
        assert_eq!(
            fixture.client.pending_group_member_change_jobs().unwrap()[0].request_id,
            request
        );
        let before = fixture
            .client
            .pending_outbox_without_capability()
            .unwrap()
            .len();
        assert_eq!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Refused(GroupMemberChangeRefusal::Expired)
        );
        assert_eq!(
            fixture
                .client
                .pending_outbox_without_capability()
                .unwrap()
                .len(),
            before + 1
        );
        assert_eq!(
            fixture
                .query_text(&format!(
                    "SELECT epoch_verified FROM group_member_change_requests WHERE request_id='{request}'"
                ))
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn group_member_change_discovery_uses_the_pending_index() {
        let (fixture, _, _) = setup();
        let store = fixture.client.lock().unwrap();
        let mut statement = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {PENDING_DISCOVERY_SQL}"))
            .unwrap();
        let details: Vec<String> = statement
            .query_map([fixture.device_id.to_string()], |row| row.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            details
                .iter()
                .any(|detail| detail.contains("INDEX group_member_change_requests_pending (")),
            "{details:?}"
        );
    }

    #[test]
    fn group_member_change_request_sealed_before_rotation_is_refused_as_before() {
        let (fixture, request, wire) = request_across_rotation(false);
        fixture.client.ingest(&wire, crate::Cursor(1)).unwrap();
        assert_eq!(fixture.client.apply_pending(100).unwrap().applied, 1);
        assert_eq!(
            fixture.client.pending_group_member_change_jobs().unwrap()[0].request_id,
            request
        );
        assert_eq!(
            fixture
                .client
                .begin_group_member_change_attempt(request)
                .unwrap(),
            GroupMemberChangeAttemptDecision::Refused(GroupMemberChangeRefusal::Expired)
        );
    }
}
