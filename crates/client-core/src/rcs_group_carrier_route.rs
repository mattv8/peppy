use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{
    Client, CommandId, ConversationId, Error, GroupCreateState, PENDING_COMMAND_ELIGIBILITY,
    RcsCapabilityState, RcsMappingObservation, Transport, decode, localize, parse, rcs_group,
    rcs_group_create, rcs_mapping, rcs_send, restore_guarded, send_retention_blocked,
};

pub const CARRIER_LATE_SEND_LIMIT_MS: i64 = 6 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupCarrierRouteProbe {
    pub command_id: CommandId,
    pub conversation_id: ConversationId,
    pub subscription_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingGroupCarrierRoute {
    pub probes: Vec<GroupCarrierRouteProbe>,
    pub unproven: u32,
}

/// The route-eligibility checks for one command, without the phone-rule fence. Route verification evaluates the fence
/// itself, last; the listing applies its own bulk fence through `SendRules`.
fn eligible(
    conn: &Connection,
    active: Option<u32>,
    device: crate::DeviceId,
    command_id: CommandId,
    now_ms: i64,
) -> Result<Option<(GroupCarrierRouteProbe, bool)>, Error> {
    let Some(active) = active else {
        return Ok(None);
    };
    if restore_guarded(conn)?
        || rcs_mapping::recorded_link_lifecycle(conn)? != Some(RcsCapabilityState::Linked)
    {
        return Ok(None);
    }
    let row: Option<(String, String)> = conn.query_row(
        &format!("SELECT l.subscription_id,l.payload FROM command_ledger l LEFT JOIN attempts a ON a.command_id=l.command_id WHERE {PENDING_COMMAND_ELIGIBILITY} AND l.command_id=?"),
        params![active, device.to_string(), command_id.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    let Some((subscription_id, payload)) = row else {
        return Ok(None);
    };
    eligible_row(conn, command_id, subscription_id, payload, now_ms)
}

fn eligible_row(
    conn: &Connection,
    command_id: CommandId,
    subscription_id: String,
    payload: String,
    now_ms: i64,
) -> Result<Option<(GroupCarrierRouteProbe, bool)>, Error> {
    let (message, ready) = localize(conn, decode(payload.as_bytes())?)?;
    let conversation_id = message.record.conversation_id;
    if message.transport != Transport::Mms
        || !ready
        || send_retention_blocked(conn, command_id)?
        || rcs_group_create::terminal_refusal(conn, command_id)?.is_some()
        || !rcs_group_create::gate_not_handled(conn, command_id, conversation_id)?
    {
        return Ok(None);
    }
    let revision = rcs_group::send_fields(conn, command_id)?.expected_member_revision;
    let admission = |route| {
        rcs_send::carrier_admission_with_route(
            conn,
            conversation_id,
            &message.recipients,
            message.transport,
            !message.record.attachments.is_empty(),
            &subscription_id,
            now_ms,
            revision,
            route,
            false,
        )
    };
    if !matches!(admission(None)?, rcs_send::CarrierAdmission::Blocked)
        || !matches!(
            admission(Some(true))?,
            rcs_send::CarrierAdmission::GroupMmsPreM4
        )
    {
        return Ok(None);
    }
    let state = rcs_group_create::state(conn, conversation_id)?;
    if matches!(
        state,
        GroupCreateState::Begun
            | GroupCreateState::Pending
            | GroupCreateState::Unknown
            | GroupCreateState::Refused(_)
    ) {
        return Ok(None);
    }
    Ok(Some((
        GroupCarrierRouteProbe {
            command_id,
            conversation_id,
            subscription_id,
        },
        state == GroupCreateState::NotRcs,
    )))
}

impl Client {
    pub fn pending_group_carrier_route_at(
        &self,
        subscription_id: &str,
        now_ms: i64,
    ) -> Result<PendingGroupCarrierRoute, Error> {
        if subscription_id.is_empty() {
            return Ok(PendingGroupCarrierRoute::default());
        }
        let store = self.lock()?;
        let Some(active) = store.active_epoch else {
            return Ok(PendingGroupCarrierRoute::default());
        };
        if restore_guarded(&store.conn)?
            || rcs_mapping::recorded_link_lifecycle(&store.conn)?
                != Some(RcsCapabilityState::Linked)
        {
            return Ok(PendingGroupCarrierRoute::default());
        }
        let mut query = store.conn.prepare(&format!("SELECT l.command_id,l.subscription_id,l.payload FROM command_ledger l LEFT JOIN attempts a ON a.command_id=l.command_id WHERE {PENDING_COMMAND_ELIGIBILITY} AND l.subscription_id=? ORDER BY l.local_order,l.command_id"))?;
        let rows = query.query_map(
            params![active, store.config.device_id.to_string(), subscription_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?;
        let mut result = PendingGroupCarrierRoute::default();
        let mut conversations = HashSet::new();
        let rules = crate::phone_rules::evaluate::SendRules::load(
            &store.conn,
            store.config.device_id,
            now_ms,
        )?;
        for row in rows {
            let (id, subscription_id, payload) = row?;
            let id = parse(&id)?;
            if rules.fenced(&store.conn, id)? {
                continue;
            }
            if let Some((probe, proven)) =
                eligible_row(&store.conn, id, subscription_id, payload, now_ms)?
            {
                if proven {
                    if conversations.insert(probe.conversation_id) {
                        result.probes.push(probe);
                    }
                } else {
                    result.unproven = result.unproven.saturating_add(1);
                }
            }
        }
        Ok(result)
    }

    pub fn verify_group_carrier_route(
        &self,
        command_id: CommandId,
        observation: &RcsMappingObservation,
        now_ms: i64,
    ) -> Result<bool, Error> {
        let mut store = self.lock()?;
        let active = store.active_epoch;
        let device = store.config.device_id;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((probe, true)) = eligible(&tx, active, device, command_id, now_ms)? else {
            return Ok(false);
        };
        if observation.selected_sim_id != probe.subscription_id {
            return Ok(false);
        }
        if !rcs_mapping::advance_group_route_context(&tx, observation, now_ms)? {
            tx.commit()?;
            return Ok(false);
        }
        // Re-evaluate the command with the newly recorded route, without diagnostic writes.
        let payload: String = tx.query_row(
            "SELECT payload FROM command_ledger WHERE command_id=?",
            [command_id.to_string()],
            |row| row.get(0),
        )?;
        let (message, _) = localize(&tx, decode(payload.as_bytes())?)?;
        let admission = rcs_send::carrier_admission_with_route(
            &tx,
            probe.conversation_id,
            &message.recipients,
            message.transport,
            !message.record.attachments.is_empty(),
            &probe.subscription_id,
            now_ms,
            rcs_group::send_fields(&tx, command_id)?.expected_member_revision,
            None,
            false,
        )?;
        if !matches!(admission, rcs_send::CarrierAdmission::GroupMmsPreM4) {
            tx.commit()?;
            return Ok(false);
        }
        // Only an otherwise admissible, current route reaches the rule. Returning the hold drops `tx` uncommitted,
        // so the route-context write above is rolled back with it.
        if crate::phone_rules::evaluate::send_fenced(&tx, &device, command_id, now_ms)? {
            return Err(Error::InvalidRequest(
                crate::phone_rules::PHONE_RULE_HELD_REASON,
            ));
        }
        tx.commit()?;
        Ok(true)
    }
}
