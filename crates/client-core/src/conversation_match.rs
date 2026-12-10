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
        let mut statement = conn.prepare(
            "SELECT conversation_id FROM conversation_group_members GROUP BY conversation_id HAVING COUNT(*) >= 2",
        )?;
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

/// The newest conversation `recipients` address. A linked group that can be written to matches
/// its roster and nothing else; any other roster-bearing conversation is never matched through a
/// link-stored newest message, which names one sender at most.
/// Without a message match, the smallest matching linked conversation ID wins.
pub(crate) fn conversation_for_recipients_among(
    conn: &Connection,
    recipients: &[String],
    region: &str,
    rostered: &RosteredConversations,
) -> Result<Option<ConversationId>, Error> {
    let expected = recipient_set(recipients, Some(region));
    if expected.is_empty() {
        return Ok(None);
    }
    let mut own_addresses = OwnAddressCache::new();
    let mut statement = conn.prepare(
        "SELECT m.effective_conversation_id,m.payload FROM (SELECT DISTINCT effective_conversation_id FROM messages) c JOIN messages m ON m.local_order=(SELECT n.local_order FROM messages n WHERE n.effective_conversation_id=c.effective_conversation_id ORDER BY n.sort_at_ms DESC,n.local_order DESC LIMIT 1) ORDER BY m.sort_at_ms DESC,m.local_order DESC",
    )?;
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
    let owner = address_conversation(conn, &canonical)?;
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
        && !crate::rcs_group::is_group_conversation(conn, conversation)?)
}

#[cfg(test)]
mod tests {
    use super::*;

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
