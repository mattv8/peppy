use crate::{
    ConversationId, Direction, Error, MessagePayload, Transport, rcs_group_create::GroupLinkState,
};
use phonenumber::{Mode, country, parse};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::str::FromStr;

pub(crate) fn canonical_address(address: &str, region: Option<&str>) -> String {
    let trimmed = address.trim();
    let parsed = if trimmed.starts_with('+') {
        parse(None, trimmed).ok()
    } else {
        region
            .and_then(|region| country::Id::from_str(region).ok())
            .and_then(|country| parse(Some(country), trimmed).ok())
    };
    parsed
        .filter(|number| number.is_valid())
        .map(|number| number.format().mode(Mode::E164).to_string())
        .unwrap_or_else(|| trimmed.to_owned())
}

pub(crate) fn identity_region(conn: &Connection) -> Result<String, Error> {
    let mut statement = conn.prepare("SELECT body FROM contact_books WHERE forgotten=0")?;
    let regions = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter_map(|body| crate::contact_resolution::region(&body))
        .collect::<BTreeSet<_>>();
    Ok(if regions.len() == 1 {
        regions.into_iter().next().unwrap_or_else(|| "US".into())
    } else {
        "US".into()
    })
}

pub(crate) fn recipient_set(addresses: &[String], region: Option<&str>) -> BTreeSet<String> {
    addresses
        .iter()
        .map(|address| canonical_address(address, region))
        .collect()
}

pub(crate) type OwnAddressCache = BTreeMap<(String, String), Option<String>>;

pub(crate) fn message_recipient_set(
    conn: &Connection,
    payload: &MessagePayload,
    region: Option<&str>,
    own_addresses: &mut OwnAddressCache,
) -> Result<Option<BTreeSet<String>>, Error> {
    if payload.transport == Transport::Mms {
        let identity = payload
            .mms_context
            .as_ref()
            .map(|context| (&payload.source_device_id, context.subscription_id.as_str()));
        return mms_participant_set(
            conn,
            payload.direction,
            payload.sender_address.as_deref(),
            &payload.recipients,
            identity,
            region,
            own_addresses,
        );
    }
    let mut participants = payload.recipients.clone();
    if payload.direction == Direction::Incoming {
        participants.extend(payload.sender_address.clone());
    }
    Ok(Some(recipient_set(&participants, region)))
}

pub(crate) fn mms_participant_set(
    conn: &Connection,
    direction: Direction,
    sender: Option<&str>,
    recipients: &[String],
    identity: Option<(&crate::DeviceId, &str)>,
    region: Option<&str>,
    own_addresses: &mut OwnAddressCache,
) -> Result<Option<BTreeSet<String>>, Error> {
    let mut participants = recipients.to_vec();
    if direction == Direction::Incoming {
        if let Some(sender) = sender {
            participants.push(sender.to_owned());
        }
        if recipient_set(&participants, region).len() > 1 {
            let Some((device_id, subscription_id)) = identity else {
                return Ok(None);
            };
            let Some(own) = cached_own_address(conn, device_id, subscription_id, own_addresses)?
            else {
                return Ok(None);
            };
            if !participants
                .iter()
                .any(|address| confirmed_own_address(&own, address, region))
            {
                return Ok(None);
            }
            participants.retain(|address| !confirmed_own_address(&own, address, region));
        }
    }
    let participants = recipient_set(&participants, region);
    Ok((!participants.is_empty()).then_some(participants))
}

pub(crate) fn confirmed_own_address(own: &str, participant: &str, region: Option<&str>) -> bool {
    canonical_address(own, region) == canonical_address(participant, region)
        || crate::mms_identity::same_own_address(own, participant)
}

pub(crate) fn cached_own_address(
    conn: &Connection,
    device_id: &crate::DeviceId,
    subscription_id: &str,
    own_addresses: &mut OwnAddressCache,
) -> Result<Option<String>, Error> {
    let key = (device_id.to_string(), subscription_id.to_owned());
    if let Some(own) = own_addresses.get(&key) {
        return Ok(own.clone());
    }
    let own = conn
        .query_row(
            "SELECT address FROM mms_own_addresses WHERE source_device_id=? AND subscription_id=?",
            params![key.0, key.1],
            |row| row.get(0),
        )
        .optional()?;
    own_addresses.insert(key, own.clone());
    Ok(own)
}

/// A conversation with a roster of two or more. Its newest message does not say who is in it.
pub(crate) struct RosteredConversation {
    roster: BTreeSet<String>,
    link: Option<GroupLinkState>,
}

impl RosteredConversation {
    /// The Google Messages link manages this group, in any state including withdrawn.
    pub(crate) fn is_linked(&self) -> bool {
        self.link.is_some()
    }

    /// A linked group that can still be written to is addressed by exactly its roster.
    pub(crate) fn is_addressed_by(&self, recipients: &BTreeSet<String>) -> bool {
        self.link
            .is_some_and(|state| state != GroupLinkState::Withdrawn)
            && self.roster == *recipients
    }
}

/// Every roster-bearing conversation, loaded once for one match.
pub(crate) struct RosteredConversations(HashMap<String, RosteredConversation>);

impl RosteredConversations {
    pub(crate) fn load(conn: &Connection, region: &str) -> Result<Self, Error> {
        let sql = if table_exists(conn, "conversation_merges")? {
            "SELECT conversation_id FROM conversation_group_members WHERE NOT EXISTS(SELECT 1 FROM conversation_merges cm WHERE cm.source_id = conversation_group_members.conversation_id) GROUP BY conversation_id HAVING COUNT(*) >= 2"
        } else {
            "SELECT conversation_id FROM conversation_group_members GROUP BY conversation_id HAVING COUNT(*) >= 2"
        };
        let mut statement = conn.prepare(sql)?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut conversations = HashMap::with_capacity(ids.len());
        for id in ids {
            let conversation_id: ConversationId = crate::parse(&id)?;
            let members = crate::rcs_group::roster(conn, conversation_id)?
                .into_iter()
                .collect::<Vec<_>>();
            let link =
                crate::rcs_group::linked_group(conn, conversation_id)?.map(|group| group.state);
            conversations.insert(
                id,
                RosteredConversation {
                    roster: recipient_set(&members, Some(region)),
                    link,
                },
            );
        }
        Ok(Self(conversations))
    }

    pub(crate) fn get(&self, conversation_id: &str) -> Option<&RosteredConversation> {
        self.0.get(conversation_id)
    }
}

#[cfg(test)]
pub(crate) fn conversation_for_recipients(
    conn: &Connection,
    recipients: &[String],
) -> Result<Option<ConversationId>, Error> {
    let region = identity_region(conn)?;
    let rostered = RosteredConversations::load(conn, &region)?;
    conversation_for_recipients_among(conn, recipients, &region, &rostered)
}

pub(crate) fn table_exists(conn: &Connection, table: &str) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        [table],
        |row| row.get(0),
    )?)
}

fn verified_one_to_one_match(
    conn: &Connection,
    conversation_id: &str,
    expected: &BTreeSet<String>,
    region: &str,
    rostered: Option<&RosteredConversations>,
    own_addresses: &mut OwnAddressCache,
    has_merges: bool,
) -> Result<Option<(ConversationId, i64, i64)>, Error> {
    let id = crate::parse(conversation_id)?;
    let survivor = if has_merges {
        crate::conversation_merge::survivor(conn, id)?
    } else {
        id
    };
    let message: Option<(String, i64, i64)> = conn.query_row(
        "SELECT payload,sort_at_ms,local_order FROM messages WHERE effective_conversation_id=? ORDER BY sort_at_ms DESC,local_order DESC LIMIT 1",
        [survivor.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    let Some((payload, sort_at_ms, local_order)) = message else {
        return Ok(None);
    };
    let payload: MessagePayload = crate::decode(payload.as_bytes())?;
    if match rostered {
        Some(rostered) => rostered
            .get(&survivor.to_string())
            .is_some_and(|group| group.is_linked() || payload.transport == Transport::Rcs),
        None => crate::rcs_group::is_group_conversation(conn, survivor)?,
    } {
        return Ok(None);
    }
    Ok(
        (message_recipient_set(conn, &payload, Some(region), own_addresses)?.as_ref()
            == Some(expected))
        .then_some((survivor, sort_at_ms, local_order)),
    )
}

/// The newest conversation `recipients` address. A linked group that can be written to matches
/// its roster and nothing else; any other roster-bearing conversation is never matched through a
/// link-stored newest message, which names one sender at most.
/// Without a message match, the smallest matching linked conversation ID wins.
#[cfg(test)]
pub(crate) fn conversation_for_recipients_among(
    conn: &Connection,
    recipients: &[String],
    region: &str,
    rostered: &RosteredConversations,
) -> Result<Option<ConversationId>, Error> {
    conversation_for_recipients_with_gateway(conn, recipients, region, rostered, None)
}

fn applicable_gateway(
    conn: &Connection,
    preferred: Option<crate::DeviceId>,
) -> Result<Option<(String, i64)>, Error> {
    if !table_exists(conn, "rcs_link_status_projection")? || !table_exists(conn, "metadata")? {
        return Ok(None);
    }
    if let Some(target) = preferred {
        let observed: Option<i64> = conn.query_row(
            "SELECT observed_at_ms FROM rcs_link_status_projection WHERE gateway_device_id=? AND state='linked'",
            [target.to_string()], |row| row.get(0),
        ).optional()?;
        if let Some(observed) = observed
            && let Some(since) = crate::rcs_capability::linked_since(conn, target)?
            && observed >= since
        {
            return Ok(Some((target.to_string(), since)));
        }
        return Ok(None);
    }
    let mut active = linked_gateways(
        conn,
        "state='linked' AND availability=1 AND health=1 AND phone_responsive=1",
    )?;
    if active.is_empty() {
        active = linked_gateways(conn, "state='linked'")?;
    }
    let Some(max_observed) = active.iter().map(|(_, observed, _)| *observed).max() else {
        return Ok(None);
    };
    active.retain(|(_, observed, _)| {
        observed.saturating_add(crate::rcs_capability::RCS_CAPABILITY_STALE_MS) >= max_observed
    });
    Ok(if active.len() == 1 {
        active.pop().map(|(gateway, _, since)| (gateway, since))
    } else {
        None
    })
}

fn linked_gateways(conn: &Connection, condition: &str) -> Result<Vec<(String, i64, i64)>, Error> {
    let mut statement = conn.prepare(&format!(
        "SELECT gateway_device_id, observed_at_ms FROM rcs_link_status_projection WHERE {condition}"
    ))?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut active = Vec::new();
    for row in rows {
        let (gateway, observed) = row?;
        let device = crate::parse(&gateway)?;
        if let Some(since) = crate::rcs_capability::linked_since(conn, device)?
            && observed >= since
        {
            active.push((gateway, observed, since));
        }
    }
    Ok(active)
}

pub(crate) fn resolve_send_conversation_for_route(
    conn: &Connection,
    local_device_id: crate::DeviceId,
    current_conversation: ConversationId,
    recipients: &[String],
    route: &crate::GatewayRoute,
) -> Result<ConversationId, Error> {
    let has_merges = table_exists(conn, "conversation_merges")?;
    let base = if has_merges {
        crate::conversation_merge::survivor(conn, current_conversation)?
    } else {
        current_conversation
    };
    if crate::rcs_group::is_group_conversation(conn, current_conversation)?
        || (base != current_conversation && crate::rcs_group::is_group_conversation(conn, base)?)
    {
        return Ok(base);
    }
    let region = if table_exists(conn, "contact_books")? {
        identity_region(conn)?
    } else {
        "US".into()
    };
    if recipients.len() != 1 {
        return Ok(base);
    }
    let expected = recipient_set(recipients, Some(&region));
    if expected.len() != 1 {
        return Ok(base);
    }
    let single = expected.iter().next().expect("one recipient");
    if (table_exists(conn, "mms_own_addresses")?
        && crate::rcs_group::own_addresses(conn)?.contains(single))
        || (table_exists(conn, "metadata")?
            && crate::rcs_mapping::confirmed_own_identity(conn)?.as_deref()
                == Some(single.as_str()))
    {
        return Ok(base);
    }
    let gateway = crate::route_gateway_device_id(route);
    let projected = applicable_gateway(conn, Some(gateway))?;
    let local_linked = local_device_id == gateway
        && table_exists(conn, "rcs_conversation_mappings")?
        && table_exists(conn, "metadata")?
        && crate::rcs_mapping::recorded_link_lifecycle(conn)?
            == Some(crate::RcsCapabilityState::Linked);
    if projected.is_none() && !local_linked {
        return Ok(base);
    }
    let has_effective: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('messages') WHERE name='effective_conversation_id')", [], |row| row.get(0))?;
    if !has_effective {
        return Ok(base);
    }
    let mut own_addresses = OwnAddressCache::new();
    let mut valid = |id: &str| -> Result<Option<(ConversationId, i64, i64)>, Error> {
        verified_one_to_one_match(
            conn,
            id,
            &expected,
            &region,
            None,
            &mut own_addresses,
            has_merges,
        )
    };
    let mut choose = |ids: Vec<String>| -> Result<Option<ConversationId>, Error> {
        let mut best = None;
        for id in ids {
            if let Some(candidate) = valid(&id)? {
                if candidate.0 == base {
                    return Ok(Some(base));
                }
                if best
                    .as_ref()
                    .is_none_or(|old: &(ConversationId, i64, i64)| {
                        (candidate.1, candidate.2) > (old.1, old.2)
                    })
                {
                    best = Some(candidate);
                }
            }
        }
        Ok(best.map(|candidate| candidate.0))
    };
    if let Some((ref gw, since)) = projected
        && table_exists(conn, "conversation_counterparts")?
        && table_exists(conn, "rcs_link_eligibility_projection")?
    {
        let mut stmt = conn.prepare("SELECT DISTINCT c.conversation_id FROM conversation_counterparts c JOIN rcs_link_eligibility_projection e ON e.conversation_id=c.conversation_id WHERE c.canonical_address=?1 AND c.counterparts=1 AND c.has_group=0 AND e.gateway_device_id=?2 AND e.eligibility='eligible' AND e.observed_at_ms>=?3")?;
        let ids = stmt
            .query_map(params![single, gw, since], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        if let Some(best) = choose(ids)? {
            return Ok(best);
        }
    }
    if local_linked && let Some(mapped) = crate::rcs_mapping::indexed_conversation(conn, single)? {
        let survivor = if has_merges {
            crate::conversation_merge::survivor(conn, mapped)?
        } else {
            mapped
        };
        if !crate::rcs_group::is_group_conversation(conn, survivor)? {
            let mut mapping = crate::rcs_mapping::get(conn, mapped)?;
            if mapping.is_none() && survivor != mapped {
                mapping = crate::rcs_mapping::get(conn, survivor)?;
            }
            if let Some(m) = mapping
                && m.class == crate::rcs_mapping::RcsMappingClass::OneToOne
                && canonical_address(&m.proof.canonical_participant, Some(&region)) == *single
            {
                let has_messages: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM messages WHERE effective_conversation_id=?)",
                    [survivor.to_string()],
                    |row| row.get(0),
                )?;
                if !has_messages || choose(vec![survivor.to_string()])?.is_some() {
                    return Ok(survivor);
                }
            }
        }
    }
    if table_exists(conn, "conversation_counterparts")?
        && table_exists(conn, "rcs_conversation_metadata")?
    {
        let mut stmt = conn.prepare("SELECT DISTINCT c.conversation_id FROM conversation_counterparts c JOIN rcs_conversation_metadata m ON m.conversation_id=c.conversation_id WHERE c.canonical_address=?1 AND c.counterparts=1 AND c.has_group=0 AND m.writer_device_id=?2 AND m.transport='rcs'")?;
        let ids = stmt
            .query_map(params![single, gateway.to_string()], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        if let Some(best) = choose(ids)? {
            return Ok(best);
        }
    }
    let owner = if !table_exists(conn, "addresses")? {
        None
    } else if table_exists(conn, "contact_books")? {
        address_conversation(conn, single)?
    } else {
        conn.query_row(
            "SELECT conversation_id FROM addresses WHERE address=?",
            [single],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|id| crate::parse(&id))
        .transpose()?
    };
    if let Some(id) = owner
        && let Some(best) = choose(vec![id.to_string()])?
    {
        return Ok(best);
    }
    Ok(base)
}

pub(crate) fn conversation_for_recipients_with_gateway(
    conn: &Connection,
    recipients: &[String],
    region: &str,
    rostered: &RosteredConversations,
    preferred_gateway: Option<crate::DeviceId>,
) -> Result<Option<ConversationId>, Error> {
    let expected = recipient_set(recipients, Some(region));
    if expected.is_empty() {
        return Ok(None);
    }
    let mut own_addresses = OwnAddressCache::new();
    if expected.len() == 1
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('messages') WHERE name='effective_conversation_id')",
            [],
            |row| row.get::<_, bool>(0),
        )?
    {
        let single = expected.iter().next().expect("one recipient");
        let has_merges = table_exists(conn, "conversation_merges")?;
        if table_exists(conn, "conversation_counterparts")?
            && table_exists(conn, "rcs_link_eligibility_projection")?
            && let Some((gateway, linked_since)) = applicable_gateway(conn, preferred_gateway)?
        {
            let mut candidates = conn.prepare(
                "SELECT DISTINCT c.conversation_id FROM conversation_counterparts c JOIN rcs_link_eligibility_projection e ON e.conversation_id=c.conversation_id WHERE c.canonical_address=?1 AND c.counterparts=1 AND c.has_group=0 AND e.gateway_device_id=?2 AND e.eligibility='eligible' AND e.observed_at_ms>=?3",
            )?;
            let ids = candidates.query_map(params![single, gateway, linked_since], |row| row.get::<_, String>(0))?;
            let mut best: Option<(ConversationId, i64, i64)> = None;
            for id in ids {
                if let Some(candidate) = verified_one_to_one_match(
                    conn, &id?, &expected, region, Some(rostered), &mut own_addresses, has_merges,
                )? && best.as_ref().is_none_or(|current| (candidate.1, candidate.2) > (current.1, current.2)) {
                    best = Some(candidate);
                }
            }
            if let Some((id, _, _)) = best {
                return Ok(Some(id));
            }
        }
        let owner = if !table_exists(conn, "addresses")? {
            None
        } else if table_exists(conn, "contact_books")? {
            address_conversation(conn, single)?
        } else {
            conn.query_row("SELECT conversation_id FROM addresses WHERE address=?", [single], |row| row.get::<_, String>(0))
                .optional()?
                .map(|id| crate::parse(&id))
                .transpose()?
        };
        if let Some(id) = owner
            && let Some((survivor, _, _)) = verified_one_to_one_match(
                conn, &id.to_string(), &expected, region, Some(rostered), &mut own_addresses, has_merges,
            )?
        {
            return Ok(Some(survivor));
        }
    }
    let suppressed_filter = if table_exists(conn, "suppressed_duplicate_messages")? {
        " AND NOT EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id=n.id)"
    } else {
        ""
    };
    let mut statement = conn.prepare(&format!(
        "SELECT m.effective_conversation_id,m.payload FROM (SELECT DISTINCT effective_conversation_id FROM messages) c JOIN messages m ON m.local_order=(SELECT n.local_order FROM messages n WHERE n.effective_conversation_id=c.effective_conversation_id{suppressed_filter} ORDER BY n.sort_at_ms DESC,n.local_order DESC LIMIT 1) ORDER BY m.sort_at_ms DESC,m.local_order DESC",
    ))?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (conversation_id, payload) = row?;
        let payload: MessagePayload = crate::decode(payload.as_bytes())?;
        if let Some(group) = rostered.get(&conversation_id) {
            if group.is_addressed_by(&expected) {
                return crate::parse(&conversation_id).map(Some);
            }
            if group.is_linked() || payload.transport == Transport::Rcs {
                continue;
            }
        }
        let Some(participants) =
            message_recipient_set(conn, &payload, Some(region), &mut own_addresses)?
        else {
            continue;
        };
        if participants == expected {
            return crate::parse(&conversation_id).map(Some);
        }
    }
    rostered
        .0
        .iter()
        .filter(|(_, group)| group.is_addressed_by(&expected))
        .map(|(id, _)| id)
        .min()
        .map(|id| crate::parse(id))
        .transpose()
}

pub(crate) fn address_conversation(
    conn: &Connection,
    address: &str,
) -> Result<Option<ConversationId>, Error> {
    let region = identity_region(conn)?;
    for candidate in [
        address.to_owned(),
        canonical_address(address, Some(&region)),
    ] {
        let conversation: Option<String> = conn
            .query_row(
                "SELECT conversation_id FROM addresses WHERE address=?",
                params![candidate],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(conversation) = conversation {
            return crate::parse(&conversation).map(Some);
        }
    }
    Ok(None)
}

/// Resolve an eligible carrier counterpart before reserving a message sequence.
/// `None` leaves non-phone and RCS-linked conversations on their existing routing path.
pub(crate) fn resolve_carrier_counterpart(
    conn: &Connection,
    address: &str,
    fallback: Option<ConversationId>,
) -> Result<Option<ConversationId>, Error> {
    let region = identity_region(conn)?;
    let canonical = canonical_address(address, Some(&region));
    if !canonical.starts_with('+') || !parse(None, &canonical).is_ok_and(|number| number.is_valid())
    {
        return Ok(None);
    }
    let owner = match address_conversation(conn, &canonical)? {
        Some(id) if crate::rcs_group::is_polluted_group_holder(conn, id)? => None,
        owner => owner,
    };
    for conversation in [owner, fallback].into_iter().flatten() {
        if !carrier_conversation_eligible(conn, conversation)? {
            return Ok(None);
        }
    }
    let conversation = owner.or(fallback).unwrap_or_else(ConversationId::new);
    crate::index_address(conn, address, conversation)?;
    Ok(Some(conversation))
}

pub(crate) fn carrier_conversation_eligible(
    conn: &Connection,
    conversation: ConversationId,
) -> Result<bool, Error> {
    let mirrored: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_mirror_ids WHERE conversation_id=?)",
        [conversation.to_string()],
        |row| row.get(0),
    )?;
    Ok(!mirrored
        && !crate::rcs_mapping::has_live_mapping(conn, conversation)?
        && !crate::rcs_group::is_group_conversation(conn, conversation)?
        && !crate::rcs_group::is_legacy_carrier_group_conversation(conn, conversation)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_recipient_prefers_eligible_then_address_owner_and_rejects_rostered_rcs() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE messages(effective_conversation_id TEXT, payload TEXT, sort_at_ms INTEGER, local_order INTEGER);
             CREATE TABLE contact_books(body TEXT, forgotten INTEGER);
             CREATE TABLE addresses(address TEXT, conversation_id TEXT);
             CREATE TABLE conversation_counterparts(conversation_id TEXT, canonical_address TEXT, counterparts INTEGER, has_group INTEGER);
             CREATE TABLE rcs_link_eligibility_projection(conversation_id TEXT, eligibility TEXT, gateway_device_id TEXT, observed_at_ms INTEGER);
             CREATE TABLE rcs_link_status_projection(gateway_device_id TEXT, observed_at_ms INTEGER, state TEXT, availability INTEGER, health INTEGER, phone_responsive INTEGER);
             CREATE TABLE metadata(k TEXT, v TEXT);",
        ).unwrap();
        let gateway = crate::DeviceId::new();
        conn.execute(
            "INSERT INTO metadata VALUES (?, '1000')",
            [format!("rcs_linked_since_v1/{gateway}")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_link_status_projection VALUES (?, 1000, 'linked', 1, 1, 1)",
            [gateway.to_string()],
        )
        .unwrap();
        let older = ConversationId::new();
        let newer = ConversationId::new();
        let peer = "+12025550123";
        for (id, order, transport) in [(older, 1, Transport::Sms), (newer, 2, Transport::Sms)] {
            let payload = MessagePayload {
                record: crate::MessageRecord {
                    message_id: crate::MessageId::new(),
                    conversation_id: id,
                    source_sequence: crate::SourceSequence(1),
                    attachments: Vec::new(),
                },
                source_device_id: crate::DeviceId::new(),
                provider_message_id: None,
                sender_address: None,
                recipients: vec![peer.into()],
                subject: None,
                body: String::new(),
                reply_to: None,
                transport,
                direction: Direction::Outgoing,
                rcs_capture: false,
                imported: false,
                sent_at_ms: None,
                ordered_at_ms: None,
                mms_context: None,
            };
            conn.execute(
                "INSERT INTO messages VALUES (?, ?, ?, ?)",
                params![
                    id.to_string(),
                    serde_json::to_string(&payload).unwrap(),
                    order,
                    order
                ],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO addresses VALUES (?, ?)",
            params![peer, newer.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_counterparts VALUES (?, ?, 1, 0)",
            params![older.to_string(), peer],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_link_eligibility_projection VALUES (?, 'eligible', ?, 1000)",
            params![older.to_string(), gateway.to_string()],
        )
        .unwrap();
        let recipients = vec![peer.to_owned()];
        let empty = RosteredConversations(HashMap::new());
        conn.execute(
            "UPDATE rcs_link_eligibility_projection SET observed_at_ms=999",
            [],
        )
        .unwrap();
        assert_eq!(
            conversation_for_recipients_among(&conn, &recipients, "US", &empty).unwrap(),
            Some(newer)
        );
        conn.execute(
            "UPDATE rcs_link_eligibility_projection SET observed_at_ms=1000",
            [],
        )
        .unwrap();
        let former = crate::DeviceId::new();
        conn.execute(
            "INSERT INTO metadata VALUES (?, '1')",
            [format!("rcs_linked_since_v1/{former}")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_link_status_projection VALUES (?, 1, 'unlinked', 1, 1, 1)",
            [former.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_counterparts VALUES (?, ?, 1, 0)",
            params![newer.to_string(), peer],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_link_eligibility_projection VALUES (?, 'eligible', ?, 1000)",
            params![newer.to_string(), former.to_string()],
        )
        .unwrap();
        assert_eq!(
            conversation_for_recipients_among(&conn, &recipients, "US", &empty).unwrap(),
            Some(older)
        );
        conn.execute("UPDATE rcs_link_status_projection SET state='linked', observed_at_ms=2000000 WHERE gateway_device_id=?", [gateway.to_string()]).unwrap();
        conn.execute(
            "UPDATE rcs_link_status_projection SET state='linked' WHERE gateway_device_id=?",
            [former.to_string()],
        )
        .unwrap();
        assert_eq!(
            conversation_for_recipients_among(&conn, &recipients, "US", &empty).unwrap(),
            Some(older)
        );
        conn.execute(
            "DELETE FROM rcs_link_eligibility_projection WHERE gateway_device_id=?",
            [former.to_string()],
        )
        .unwrap();
        let survivor = ConversationId::new();
        conn.execute_batch("CREATE TABLE conversation_merges(source_id TEXT, target_id TEXT)")
            .unwrap();
        conn.execute(
            "INSERT INTO conversation_merges VALUES (?, ?)",
            params![older.to_string(), survivor.to_string()],
        )
        .unwrap();
        conn.execute(
            "UPDATE messages SET effective_conversation_id=? WHERE effective_conversation_id=?",
            params![survivor.to_string(), older.to_string()],
        )
        .unwrap();
        assert_eq!(
            conversation_for_recipients_among(&conn, &recipients, "US", &empty).unwrap(),
            Some(survivor)
        );
        conn.execute("DELETE FROM conversation_merges", []).unwrap();
        conn.execute(
            "UPDATE messages SET effective_conversation_id=? WHERE effective_conversation_id=?",
            params![older.to_string(), survivor.to_string()],
        )
        .unwrap();
        conn.execute("DELETE FROM rcs_link_eligibility_projection", [])
            .unwrap();
        conn.execute(
            "UPDATE addresses SET conversation_id=?",
            [older.to_string()],
        )
        .unwrap();
        assert_eq!(
            conversation_for_recipients_among(&conn, &recipients, "US", &empty).unwrap(),
            Some(older)
        );
        conn.execute("DELETE FROM addresses", []).unwrap();
        conn.execute("UPDATE messages SET payload=json_set(payload, '$.transport', 'rcs') WHERE effective_conversation_id=?", [older.to_string()]).unwrap();
        conn.execute(
            "DELETE FROM messages WHERE effective_conversation_id=?",
            [newer.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rcs_link_eligibility_projection VALUES (?, 'eligible', ?, 1000)",
            params![older.to_string(), gateway.to_string()],
        )
        .unwrap();
        let rostered = RosteredConversations(
            [(
                older.to_string(),
                RosteredConversation {
                    roster: [peer.to_owned(), "+12025550124".to_owned()]
                        .into_iter()
                        .collect(),
                    link: None,
                },
            )]
            .into_iter()
            .collect(),
        );
        assert_eq!(
            conversation_for_recipients_among(&conn, &recipients, "US", &rostered).unwrap(),
            None
        );
    }

    #[test]
    fn accepted_risk_same_roster_metadata_only_groups_use_smallest_id() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (effective_conversation_id TEXT, payload TEXT, sort_at_ms INTEGER, local_order INTEGER)",
        )
        .unwrap();
        let first = ConversationId::new();
        let second = ConversationId::new();
        let recipients = vec!["+14155552671".to_owned(), "+14155552672".to_owned()];
        let roster = recipient_set(&recipients, Some("US"));
        let rostered = RosteredConversations(
            [first, second]
                .into_iter()
                .map(|id| {
                    (
                        id.to_string(),
                        RosteredConversation {
                            roster: roster.clone(),
                            link: Some(GroupLinkState::Live),
                        },
                    )
                })
                .collect(),
        );
        let expected = if first.to_string() < second.to_string() {
            first
        } else {
            second
        };
        assert_eq!(
            conversation_for_recipients_among(&conn, &recipients, "US", &rostered).unwrap(),
            Some(expected)
        );
    }
}
