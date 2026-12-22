use crate::{CarrierOnlyProof, ConversationId, conversation_match::canonical_address};
use phonenumber::parse;
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

/// Regions with supported short-code rules. NANP short codes are five or six digits beginning 2–9.
const SHORT_CODE_REGIONS: &[&str] = &["US", "CA"];
const SMS_CONVERSATION_TYPE: i32 = 1;
const RCS_CONVERSATION_TYPE: i32 = 2;
const ACTIVE_CONVERSATION_STATUS: i32 = 1;
const PHONE_IDENTIFIER_TYPE: i32 = 1;
const PROVABLY_NON_PHONE_IDENTIFIER_TYPES: &[i32] = &[2, 3, 5, 6, 7, 11, 12, 13, 14];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedCarrierRouteContext {
    pub(crate) subscription_id: String,
    pub(crate) link_generation: u64,
    pub(crate) session_generation: u64,
    pub(crate) context_revision: u64,
    pub(crate) go_runtime_id: String,
    pub(crate) go_run_generation: u64,
    pub(crate) go_stream_epoch: u64,
    pub(crate) identity_region: String,
    pub(crate) canonicalizer_revision: u32,
    // This stays absent until the route layer can supply current accepted native evidence.
    pub(crate) confirmed_own_identity: Option<String>,
}

impl ValidatedCarrierRouteContext {
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        subscription_id: String,
        link_generation: u64,
        session_generation: u64,
        context_revision: u64,
        go_runtime_id: String,
        go_run_generation: u64,
        go_stream_epoch: u64,
        identity_region: String,
        canonicalizer_revision: u32,
        confirmed_own_identity: Option<String>,
    ) -> Self {
        Self {
            subscription_id,
            link_generation,
            session_generation,
            context_revision,
            go_runtime_id,
            go_run_generation,
            go_stream_epoch,
            identity_region,
            canonicalizer_revision,
            confirmed_own_identity,
        }
    }
}

/// Local-only RCS target result. It is intentionally not serializable because it may carry a
/// Google conversation identifier or carrier-proof material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RcsTargetClassification {
    Found {
        google_conversation_id: String,
        snapshot_token: String,
    },
    Ambiguous {
        snapshot_token: String,
    },
    NotFoundComplete {
        carrier_only_proof: CarrierOnlyProof,
    },
    Unknown {
        snapshot_token: Option<String>,
    },
    Unsupported {
        snapshot_token: String,
    },
}

pub type RcsTargetDecision = RcsTargetClassification;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsTargetDiagnosticReason {
    pub kind: &'static str,
    pub code: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsTargetVerdict {
    pub decision: RcsTargetDecision,
    pub reasons: Vec<RcsTargetDiagnosticReason>,
}

pub(crate) fn classify_rcs_target_verdict(
    conn: &Connection,
    conversation_id: ConversationId,
    recipient: &str,
    route: ValidatedCarrierRouteContext,
    snapshot_json: &str,
    now_ms: i64,
) -> RcsTargetVerdict {
    classify_rcs_target_inner(
        conn,
        conversation_id,
        recipient,
        route,
        snapshot_json,
        now_ms,
    )
}

fn unknown_record_reason(
    record: &ConversationCandidateRecord,
    region: Option<&str>,
    confirmed_own_identity: Option<&str>,
) -> &'static str {
    if !participant_facts_consistent(record) {
        "facts_inconsistent"
    } else if matches!(record.classification, CandidateClassification::Unknown) {
        "go_unknown"
    } else if !known_conversation_type(record.conversation_type) {
        "type_unknown"
    } else if !known_conversation_status(record.conversation_status) {
        "status_unknown"
    } else if !self_participants_confirmed(record, region, confirmed_own_identity) {
        "self_unconfirmed"
    } else {
        let count = record
            .participants
            .iter()
            .filter(|participant| participant.visible && !participant.self_)
            .count();
        if count != record.visible_non_self_count || record.group != (count > 1) {
            "peer_count_mismatch"
        } else if matches!(record.classification, CandidateClassification::Unsupported)
            || (record.conversation_type != RCS_CONVERSATION_TYPE
                || record.conversation_status != ACTIVE_CONVERSATION_STATUS
                || record.group
                || count != 1)
        {
            "facts_inconsistent"
        } else if record
            .participants
            .iter()
            .filter(|participant| participant.visible && !participant.self_)
            .any(|participant| !telephone_peer(participant, region))
        {
            "eligible_not_phone"
        } else {
            "facts_inconsistent"
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConversationCandidateSnapshot {
    pub(crate) code: String,
    pub(crate) snapshot_token: String,
    pub(crate) generation: u64,
    pub(crate) stream_epoch: u64,
    pub(crate) revision: u64,
    pub(crate) run_incarnation: String,
    #[serde(rename = "pairing_evidence_id")]
    _pairing_evidence_id: String,
    pub(crate) complete: bool,
    pub(crate) conversations: Vec<ConversationCandidateRecord>,
    #[serde(default)]
    pub(crate) unidentified_conversations: Vec<ConversationCandidateRecord>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConversationCandidateRecord {
    pub(crate) google_conversation_id: String,
    pub(crate) conversation_type: i32,
    pub(crate) conversation_status: i32,
    pub(crate) classification: CandidateClassification,
    pub(crate) group: bool,
    pub(crate) visible_non_self_count: usize,
    pub(crate) last_message_ms: i64,
    pub(crate) participants: Vec<ConversationCandidateParticipant>,
    pub(crate) name: String,
    pub(crate) is_group_chat: bool,
    pub(crate) read_only: bool,
    pub(crate) invisible_participant_count: usize,
    /// Go's opaque recheck token (A1); stored verbatim, never recomputed by core.
    pub(crate) member_digest: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CandidateClassification {
    Eligible,
    Unsupported,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConversationCandidateParticipant {
    pub(crate) participant_id: String,
    pub(crate) identifier_type: i32,
    pub(crate) raw_number: String,
    formatted_number: String,
    participant_id_present: bool,
    number_present: bool,
    pub(crate) visible: bool,
    #[serde(rename = "self")]
    pub(crate) self_: bool,
    pub(crate) canonical_address: String,
    pub(crate) canonical_address_present: bool,
    #[serde(rename = "display_name")]
    _display_name: String,
}

/// Classifies one locally supplied Go snapshot without persisting participant facts or parsing
/// failures. `route_context` is core-validated input, not a JSON caller parameter.
#[cfg(test)]
fn classify_rcs_target(
    conn: &Connection,
    peppy_conversation_id: ConversationId,
    participant_address: &str,
    route_context: ValidatedCarrierRouteContext,
    snapshot_json: &str,
    now_ms: i64,
) -> RcsTargetClassification {
    classify_rcs_target_inner(
        conn,
        peppy_conversation_id,
        participant_address,
        route_context,
        snapshot_json,
        now_ms,
    )
    .decision
}

fn target_verdict(
    decision: RcsTargetClassification,
    code: Option<&'static str>,
) -> RcsTargetVerdict {
    RcsTargetVerdict {
        decision,
        reasons: code
            .into_iter()
            .map(|code| RcsTargetDiagnosticReason {
                kind: "target",
                code,
            })
            .collect(),
    }
}

fn classify_rcs_target_inner(
    conn: &Connection,
    peppy_conversation_id: ConversationId,
    participant_address: &str,
    route_context: ValidatedCarrierRouteContext,
    snapshot_json: &str,
    now_ms: i64,
) -> RcsTargetVerdict {
    let Ok(snapshot) = serde_json::from_str::<ConversationCandidateSnapshot>(snapshot_json) else {
        return target_verdict(
            RcsTargetClassification::Unknown {
                snapshot_token: None,
            },
            Some("snapshot_malformed"),
        );
    };
    let token = snapshot.snapshot_token.clone();
    if !valid_snapshot(&snapshot, &route_context) {
        return target_verdict(unknown(token), Some("snapshot_binding"));
    }

    let region = match resolved_region(conn) {
        Ok(region) => region,
        Err(()) => return target_verdict(unknown(token), Some("region_unavailable")),
    };
    if !participant_address.trim().starts_with('+') && region.is_none() {
        return target_verdict(unknown(token), Some("region_unavailable"));
    }
    let canonical_target = canonical_address(participant_address, region.as_deref());
    if is_short_code(participant_address, region.as_deref()) {
        return target_verdict(
            RcsTargetClassification::Unsupported {
                snapshot_token: token,
            },
            Some("unsupported_short_code"),
        );
    }
    if !is_valid_phone(&canonical_target) {
        return target_verdict(unknown(token), Some("recipient_invalid"));
    }
    if !address_belongs_to_conversation(
        conn,
        participant_address,
        peppy_conversation_id,
        region.as_deref(),
    ) {
        return target_verdict(unknown(token), Some("recipient_not_indexed"));
    }

    // A confirmed own-identity target is unsupported, not evidence of carrier-only absence.
    // Self records for a different requested peer remain unrelated nonmatches below.
    if route_context
        .confirmed_own_identity
        .as_deref()
        .is_some_and(|own| canonical_address(own, region.as_deref()) == canonical_target)
    {
        return target_verdict(
            RcsTargetClassification::Unsupported {
                snapshot_token: token,
            },
            Some("unsupported_own_number"),
        );
    }

    let mut records = BTreeMap::new();
    for record in snapshot.conversations {
        if record.google_conversation_id.is_empty() {
            return target_verdict(unknown(token), Some("record_invalid"));
        }
        if let Some(previous) =
            records.insert(record.google_conversation_id.clone(), record.clone())
            && previous != record
        {
            return target_verdict(unknown(token), Some("record_invalid"));
        }
    }

    let (summary, causes) = classify_records_with_reasons(
        records.values(),
        &snapshot.unidentified_conversations,
        &canonical_target,
        region.as_deref(),
        route_context.confirmed_own_identity.as_deref(),
    );
    match summary {
        RecordSummary::Absent => target_verdict(
            RcsTargetClassification::NotFoundComplete {
                carrier_only_proof: CarrierOnlyProof {
                    conversation_id: peppy_conversation_id,
                    recipients: vec![canonical_target.clone()],
                    subscription_id: route_context.subscription_id,
                    observed_at_ms: now_ms,
                    link_generation: route_context.link_generation,
                    session_generation: route_context.session_generation,
                    context_revision: route_context.context_revision,
                    canonical_recipient: canonical_target,
                    identity_region: region.unwrap_or_default(),
                    canonicalizer_revision: route_context.canonicalizer_revision,
                },
            },
            None,
        ),
        RecordSummary::Found(google_conversation_id) => target_verdict(
            RcsTargetClassification::Found {
                google_conversation_id,
                snapshot_token: token,
            },
            None,
        ),
        RecordSummary::Ambiguous => target_verdict(
            RcsTargetClassification::Ambiguous {
                snapshot_token: token,
            },
            Some("ambiguous"),
        ),
        RecordSummary::Unknown => {
            let mut verdict = target_verdict(unknown(token), Some(causes.0));
            verdict
                .reasons
                .extend(causes.1.into_iter().map(|code| RcsTargetDiagnosticReason {
                    kind: "target_record",
                    code,
                }));
            verdict
        }
    }
}

pub(crate) fn commit_complete_absence(
    conn: &Connection,
    proof: &CarrierOnlyProof,
    now_ms: i64,
) -> Result<(), crate::Error> {
    if !crate::rcs_mapping::context_is_current(
        conn,
        proof.link_generation,
        proof.session_generation,
        proof.context_revision,
        true,
    )? {
        return Err(crate::Error::InvalidRequest(
            "carrier-only proof is not current",
        ));
    }
    // Invalidation targets the survivor so a stale mapping on the surviving conversation is cleared
    // when classify was driven against a merged-away source id.
    let conversation_id = crate::conversation_merge::survivor_or_self(conn, proof.conversation_id)?;
    // An empty proof region is the region-independent (plus-prefixed) form: any region matches.
    conn.execute(
        "UPDATE rcs_conversation_mappings SET invalidated_at_ms=?, invalidation_code='complete_absence' WHERE peppy_conversation_id=? AND invalidated_at_ms IS NULL AND EXISTS(SELECT 1 FROM rcs_mapping_proofs p WHERE p.peppy_conversation_id=rcs_conversation_mappings.peppy_conversation_id AND p.mapping_revision=rcs_conversation_mappings.mapping_revision AND p.canonical_participant=? AND (?='' OR p.identity_region=?))",
        rusqlite::params![
            now_ms,
            conversation_id.to_string(),
            proof.canonical_recipient,
            proof.identity_region,
            proof.identity_region
        ],
    )?;
    crate::rcs_send::record_carrier_only_proof(conn, proof, now_ms)
}

enum RecordClass {
    Match,
    NonMatch,
    Unsupported,
    Unknown,
}

enum RecordSummary {
    Found(String),
    Ambiguous,
    Absent,
    Unknown,
}

#[cfg(test)]
fn classify_records<'a>(
    records: impl IntoIterator<Item = &'a ConversationCandidateRecord>,
    target: &str,
    region: Option<&str>,
    confirmed_own_identity: Option<&str>,
) -> RecordSummary {
    classify_records_with_reasons(records, &[], target, region, confirmed_own_identity).0
}

fn classify_records_with_reasons<'a>(
    records: impl IntoIterator<Item = &'a ConversationCandidateRecord>,
    unidentified: &[ConversationCandidateRecord],
    target: &str,
    region: Option<&str>,
    confirmed_own_identity: Option<&str>,
) -> (RecordSummary, (&'static str, BTreeSet<&'static str>)) {
    let mut matches = BTreeSet::new();
    let mut has_unknown = false;
    let mut has_target_capable_unknown = false;
    let mut has_identified_unknown = false;
    let mut has_unidentified_match = false;
    let mut unknown_causes = BTreeSet::new();
    let mut target_capable_causes = BTreeSet::new();
    for record in records {
        match classify_record(record, target, region, confirmed_own_identity) {
            RecordClass::Match => {
                matches.insert(record.google_conversation_id.clone());
            }
            RecordClass::Unknown => {
                has_unknown = true;
                has_identified_unknown = true;
                let target_capable = !unknown_record_is_provably_unrelated(
                    record,
                    target,
                    region,
                    confirmed_own_identity,
                );
                has_target_capable_unknown |= target_capable;
                let cause = unknown_record_reason(record, region, confirmed_own_identity);
                unknown_causes.insert(cause);
                if target_capable {
                    target_capable_causes.insert(cause);
                }
            }
            RecordClass::NonMatch | RecordClass::Unsupported => {}
        }
    }
    for record in unidentified {
        match classify_unidentified_record(record, target, region, confirmed_own_identity) {
            UnidentifiedClass::Harmless => {}
            UnidentifiedClass::BlocksTargetAndAbsence => {
                has_unknown = true;
                has_target_capable_unknown = true;
                has_unidentified_match = true;
                if matches!(
                    classify_record(record, target, region, confirmed_own_identity),
                    RecordClass::Unknown
                ) {
                    let cause = unknown_record_reason(record, region, confirmed_own_identity);
                    unknown_causes.insert(cause);
                    target_capable_causes.insert(cause);
                }
            }
            UnidentifiedClass::BlocksAbsence => {
                has_unknown = true;
                unknown_causes.insert(unknown_record_reason(
                    record,
                    region,
                    confirmed_own_identity,
                ));
            }
        }
    }
    match matches.len() {
        0 if has_unknown => (
            RecordSummary::Unknown,
            (
                if has_unidentified_match {
                    "unidentified_match"
                } else if has_identified_unknown {
                    "record_unknown"
                } else {
                    "unidentified_record"
                },
                unknown_causes,
            ),
        ),
        0 => (RecordSummary::Absent, ("record_unknown", BTreeSet::new())),
        1 if has_target_capable_unknown => (
            RecordSummary::Unknown,
            (
                if has_unidentified_match {
                    "unidentified_match"
                } else {
                    "record_target_capable_unknown"
                },
                target_capable_causes,
            ),
        ),
        1 => (
            RecordSummary::Found(matches.into_iter().next().unwrap_or_default()),
            ("record_unknown", BTreeSet::new()),
        ),
        _ => (
            RecordSummary::Ambiguous,
            ("record_unknown", BTreeSet::new()),
        ),
    }
}

enum UnidentifiedClass {
    Harmless,
    BlocksTargetAndAbsence,
    BlocksAbsence,
}

fn classify_unidentified_record(
    record: &ConversationCandidateRecord,
    target: &str,
    region: Option<&str>,
    confirmed_own_identity: Option<&str>,
) -> UnidentifiedClass {
    if is_non_active_rcs_scope(record) {
        return UnidentifiedClass::Harmless;
    }
    let peers = record
        .participants
        .iter()
        .filter(|p| p.visible && !p.self_)
        .collect::<Vec<_>>();
    if record.conversation_type == RCS_CONVERSATION_TYPE
        && record.conversation_status == ACTIVE_CONVERSATION_STATUS
        && unidentified_participant_facts_consistent(record)
        && self_participants_confirmed(record, region, confirmed_own_identity)
        && peers.len() == record.visible_non_self_count
        && record.group == (peers.len() > 1)
        && (peers.len() > 1
            || (peers.len() == 1
                && !record.is_group_chat
                && (non_phone_peer(peers[0], region)
                    || (telephone_peer(peers[0], region)
                        && !peer_blocks_target(peers[0], target, region)))))
    {
        return UnidentifiedClass::Harmless;
    }
    if peers.iter().any(|p| peer_blocks_target(p, target, region)) {
        UnidentifiedClass::BlocksTargetAndAbsence
    } else {
        UnidentifiedClass::BlocksAbsence
    }
}

fn peer_blocks_target(
    peer: &ConversationCandidateParticipant,
    target: &str,
    region: Option<&str>,
) -> bool {
    [
        &peer.raw_number,
        &peer.canonical_address,
        &peer.formatted_number,
    ]
    .iter()
    .any(|field| {
        if field.trim().is_empty() {
            return false;
        }
        let canonical = canonical_address(field, region);
        canonical == target
            || canonical_address(field, None) == target
            || (is_phone_shaped(field) && !(is_valid_phone(&canonical) && canonical != target))
    })
}

fn unknown_record_is_provably_unrelated(
    record: &ConversationCandidateRecord,
    target: &str,
    region: Option<&str>,
    confirmed_own_identity: Option<&str>,
) -> bool {
    if !participant_facts_consistent(record)
        || !self_participants_confirmed(record, region, confirmed_own_identity)
    {
        return false;
    }
    let peers = record
        .participants
        .iter()
        .filter(|participant| participant.visible && !participant.self_)
        .collect::<Vec<_>>();
    // A national number can be valid in two regions. The peer is another party only when both the
    // region's reading of the raw number and the address Go resolved for it differ from the target.
    peers.len() == 1
        && record.visible_non_self_count == 1
        && !record.group
        && telephone_peer(peers[0], region)
        && canonical_address(&peers[0].raw_number, region) != target
        && canonical_address(&peers[0].canonical_address, region) != target
}

/// Go's `indexRevision` is bound inside its own token and never compared with core's independent
/// `context_revision`; core's route binding is checked by the proof and admission paths.
fn valid_snapshot(
    snapshot: &ConversationCandidateSnapshot,
    route: &ValidatedCarrierRouteContext,
) -> bool {
    snapshot.code == "conversation_candidate_snapshot"
        && snapshot.complete
        && snapshot.snapshot_token
            == format!(
                "{}:{}:{}",
                snapshot.generation, snapshot.stream_epoch, snapshot.revision
            )
        && snapshot.run_incarnation == route.go_runtime_id
        && snapshot.generation == route.go_run_generation
        && snapshot.stream_epoch == route.go_stream_epoch
        && !route.subscription_id.is_empty()
}

pub(crate) fn resolved_region(conn: &Connection) -> Result<Option<String>, ()> {
    let mut statement = conn
        .prepare("SELECT body FROM contact_books WHERE forgotten=0")
        .map_err(|_| ())?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|_| ())?;
    // An unreadable row or body makes the inventory unknown. A readable book without a region,
    // which hosts without a region hint store, only contributes nothing.
    let mut regions = BTreeSet::new();
    for body in rows {
        let body = body.map_err(|_| ())?;
        serde_json::from_str::<serde_json::Value>(&body).map_err(|_| ())?;
        regions.extend(crate::contact_resolution::region(&body));
    }
    Ok((regions.len() == 1).then(|| regions.into_iter().next().unwrap_or_default()))
}

fn address_belongs_to_conversation(
    conn: &Connection,
    address: &str,
    conversation_id: ConversationId,
    region: Option<&str>,
) -> bool {
    let Ok(expected) = crate::conversation_merge::survivor_or_self(conn, conversation_id) else {
        return false;
    };
    let canonical = canonical_address(address, region);
    if [address.trim(), canonical.as_str()]
        .into_iter()
        .any(|candidate| {
            conn.query_row(
                "SELECT conversation_id FROM addresses WHERE address=?",
                [candidate],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .is_some_and(|stored| {
                stored == conversation_id.to_string() || stored == expected.to_string()
            })
        })
    {
        return true;
    }
    conversation_exclusively_matches_participant(conn, conversation_id, address, region)
}

pub(crate) fn conversation_exclusively_matches_participant(
    conn: &Connection,
    conversation_id: ConversationId,
    address: &str,
    region: Option<&str>,
) -> bool {
    let canonical = canonical_address(address, region);
    if crate::rcs_group::is_group_conversation(conn, conversation_id).unwrap_or(true)
        || conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM conversation_counterpart_messages WHERE conversation_id=? AND unresolved=1)",
                [conversation_id.to_string()],
                |row| row.get::<_, bool>(0),
            )
            .unwrap_or(true)
        || !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversation_message_counts WHERE conversation_id=? AND total>0 AND total=processed)",
            [conversation_id.to_string()],
            |row| row.get::<_, bool>(0),
        ).unwrap_or(false)
    {
        return false;
    }
    let stored = conn.query_row(
        "SELECT canonical_address FROM conversation_counterparts WHERE conversation_id=? AND counterparts=1 AND has_group=0 AND message_count>0",
        [conversation_id.to_string()],
        |row| row.get::<_, Option<String>>(0),
    )
    .optional()
    .ok()
    .flatten()
    .flatten()
    ;
    let Some(stored) = stored else { return false };
    if canonical_address(&stored, region) != canonical {
        return false;
    }
    let provenance = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [format!("conversation_counterpart_region:{conversation_id}")],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten();
    if provenance.as_deref() == Some("*") || (region.is_some() && provenance.as_deref() == region) {
        return true;
    }
    let verify = || -> Result<bool, crate::Error> {
        let mut statement = conn.prepare("SELECT payload FROM messages WHERE conversation_id=?")?;
        let rows =
            statement.query_map([conversation_id.to_string()], |row| row.get::<_, String>(0))?;
        let expected = std::collections::BTreeSet::from([canonical]);
        let mut own_addresses = crate::conversation_match::OwnAddressCache::new();
        let mut found = false;
        for row in rows {
            let payload: crate::MessagePayload = crate::decode(row?.as_bytes())?;
            let participants = if payload.transport == crate::Transport::Mms {
                crate::conversation_match::message_recipient_set(
                    conn,
                    &payload,
                    region,
                    &mut own_addresses,
                )?
            } else if payload.direction == crate::Direction::Incoming {
                Some(crate::conversation_match::recipient_set(
                    &payload.sender_address.into_iter().collect::<Vec<_>>(),
                    region,
                ))
            } else {
                Some(crate::conversation_match::recipient_set(
                    &payload.recipients,
                    region,
                ))
            };
            if participants.as_ref() != Some(&expected) {
                return Ok(false);
            }
            found = true;
        }
        Ok(found)
    };
    verify().unwrap_or(false)
}

fn classify_record(
    record: &ConversationCandidateRecord,
    target: &str,
    region: Option<&str>,
    confirmed_own_identity: Option<&str>,
) -> RecordClass {
    if !participant_facts_consistent(record)
        || matches!(record.classification, CandidateClassification::Unknown)
        || !known_conversation_type(record.conversation_type)
        || !known_conversation_status(record.conversation_status)
        || !self_participants_confirmed(record, region, confirmed_own_identity)
    {
        return RecordClass::Unknown;
    }
    let peers = record
        .participants
        .iter()
        .filter(|participant| participant.visible && !participant.self_)
        .collect::<Vec<_>>();
    if peers.len() != record.visible_non_self_count || record.group != (peers.len() > 1) {
        return RecordClass::Unknown;
    }
    if record.is_group_chat && !record.group && !peers.is_empty() {
        return RecordClass::Unsupported;
    }
    if peers.len() == 1
        && !record.group
        && record.conversation_type == RCS_CONVERSATION_TYPE
        && record.conversation_status == ACTIVE_CONVERSATION_STATUS
        && non_phone_peer(peers[0], region)
    {
        return RecordClass::Unsupported;
    }
    if matches!(record.classification, CandidateClassification::Eligible) {
        if record.conversation_type != RCS_CONVERSATION_TYPE
            || record.conversation_status != ACTIVE_CONVERSATION_STATUS
            || record.group
            || peers.len() != 1
            || !telephone_peer(peers[0], region)
        {
            return RecordClass::Unknown;
        }
        let raw = canonical_address(&peers[0].raw_number, region);
        let google = canonical_address(&peers[0].canonical_address, region);
        if is_valid_phone(&google) && raw != google && (raw == target || google == target) {
            return RecordClass::Unknown;
        }
        return if raw == target {
            RecordClass::Match
        } else {
            RecordClass::NonMatch
        };
    }
    if record.group
        || peers.is_empty()
        || record.conversation_type != RCS_CONVERSATION_TYPE
        || record.conversation_status != ACTIVE_CONVERSATION_STATUS
    {
        return RecordClass::Unsupported;
    }
    RecordClass::Unknown
}

fn participant_wire_consistent(record: &ConversationCandidateRecord) -> bool {
    record.participants.iter().all(|participant| {
        participant.participant_id_present == !participant.participant_id.is_empty()
            && participant.number_present == !participant.raw_number.is_empty()
            && participant.canonical_address_present == !participant.canonical_address.is_empty()
            && (participant.visible || !participant.canonical_address_present)
    })
}

fn participant_facts_consistent(record: &ConversationCandidateRecord) -> bool {
    participant_wire_consistent(record)
        && record
            .participants
            .iter()
            .filter(|participant| participant.visible)
            .all(|participant| {
                participant.participant_id_present
                    && participant.number_present
                    && known_identifier_type(participant.identifier_type)
            })
}

fn unidentified_participant_facts_consistent(record: &ConversationCandidateRecord) -> bool {
    participant_wire_consistent(record)
        && record.participants.iter().all(|p| {
            p.participant_id_present
                && p.number_present
                && (PHONE_IDENTIFIER_TYPE..=23).contains(&p.identifier_type)
        })
}

fn is_non_active_rcs_scope(record: &ConversationCandidateRecord) -> bool {
    (record.conversation_type == SMS_CONVERSATION_TYPE
        && known_conversation_status(record.conversation_status))
        || (record.conversation_type == RCS_CONVERSATION_TYPE
            && (2..=8).contains(&record.conversation_status))
}

fn known_conversation_type(conversation_type: i32) -> bool {
    matches!(
        conversation_type,
        SMS_CONVERSATION_TYPE | RCS_CONVERSATION_TYPE
    )
}

/// Every status Google Messages defines, from ACTIVE (1) through TRASH_FOLDER (8). Go already
/// classifies the non-active ones, KEEP_ARCHIVED (4) included, as unsupported.
fn known_conversation_status(conversation_status: i32) -> bool {
    (ACTIVE_CONVERSATION_STATUS..=8).contains(&conversation_status)
}

fn known_identifier_type(identifier_type: i32) -> bool {
    (0..=23).contains(&identifier_type)
}

fn self_participants_confirmed(
    record: &ConversationCandidateRecord,
    region: Option<&str>,
    confirmed_own_identity: Option<&str>,
) -> bool {
    record
        .participants
        .iter()
        .filter(|participant| participant.visible && participant.self_)
        .all(|participant| {
            participant.identifier_type == PHONE_IDENTIFIER_TYPE
                && confirmed_own_identity.is_some_and(|own_identity| {
                    canonical_address(own_identity, region)
                        == canonical_address(&participant.raw_number, region)
                })
        })
}

fn telephone_peer(participant: &ConversationCandidateParticipant, region: Option<&str>) -> bool {
    participant.number_present
        && participant.identifier_type == PHONE_IDENTIFIER_TYPE
        && is_valid_phone(&canonical_address(&participant.raw_number, region))
}

fn non_phone_peer(participant: &ConversationCandidateParticipant, region: Option<&str>) -> bool {
    if !participant.number_present
        || !PROVABLY_NON_PHONE_IDENTIFIER_TYPES.contains(&participant.identifier_type)
    {
        return false;
    }
    let fields = [
        &participant.raw_number,
        &participant.canonical_address,
        &participant.formatted_number,
    ];
    fields.iter().all(|value| !has_phone_reading(value, region))
}

fn has_phone_reading(value: &str, region: Option<&str>) -> bool {
    let value = value.trim();
    if value.is_empty() || value.contains('@') {
        return false;
    }
    if is_phone_shaped(value) {
        return true;
    }
    let has_tel = value
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("tel:"))
        && value
            .get(4..)
            .and_then(|rest| rest.chars().next())
            .is_some_and(|ch| {
                matches!(ch, '+' | '(' | '-' | '.') || is_phonenumber_decimal_digit(ch)
            });
    let after_tel = if has_tel { &value[4..] } else { value };
    let (before_semi, params) = after_tel
        .split_once(';')
        .map_or((after_tel, None), |(s, p)| (s, Some(p)));
    if !before_semi.trim_start().starts_with('+')
        && let Some(params) = params
    {
        for param in params.split(';') {
            if let Some((key, val)) = param.split_once('=')
                && key.trim().eq_ignore_ascii_case("phone-context")
                && (val.trim().is_empty() || val.chars().any(char::is_alphabetic))
            {
                return false;
            }
        }
    }
    let natural = before_semi.trim_end_matches(|ch: char| !ch.is_alphanumeric() && ch != '#');
    let mut second = None;
    let mut chars = natural.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if ch == '/' || ch == '\\' {
            while chars.peek().is_some_and(|(_, next)| *next == ' ') {
                chars.next();
            }
            if chars.peek().is_some_and(|(_, next)| *next == 'x') {
                second = Some(index);
                break;
            }
        }
    }
    let subscriber = strip_phone_extension_base(&natural[..second.unwrap_or(natural.len())]);
    subscriber_has_numeric_base(subscriber)
        && (is_phone_shaped(subscriber)
            || is_valid_parsed_phone(subscriber, region)
            || is_valid_parsed_phone(value, region))
}

fn is_valid_parsed_phone(value: &str, region: Option<&str>) -> bool {
    is_valid_phone(&canonical_address(value, region))
        || parse(None, value).is_ok_and(|number| number.is_valid())
}

fn is_phonenumber_decimal_digit(ch: char) -> bool {
    matches!(ch, '0'..='9' | '\u{0660}'..='\u{0669}' | '\u{06f0}'..='\u{06f9}'
        | '\u{07c0}'..='\u{07c9}' | '\u{0966}'..='\u{096f}' | '\u{09e6}'..='\u{09ef}'
        | '\u{0a66}'..='\u{0a6f}' | '\u{0ae6}'..='\u{0aef}' | '\u{0b66}'..='\u{0b6f}'
        | '\u{0be6}'..='\u{0bef}' | '\u{0c66}'..='\u{0c6f}' | '\u{0ce6}'..='\u{0cef}'
        | '\u{0d66}'..='\u{0d6f}' | '\u{0e50}'..='\u{0e59}' | '\u{0ed0}'..='\u{0ed9}'
        | '\u{ff10}'..='\u{ff19}')
}

fn subscriber_has_numeric_base(subscriber: &str) -> bool {
    let subscriber = subscriber.trim();
    !subscriber.is_empty()
        && subscriber.chars().any(is_phonenumber_decimal_digit)
        && !subscriber.chars().any(char::is_alphabetic)
}

fn strip_phone_extension_base(value: &str) -> &str {
    let had_hash = value.ends_with('#');
    let tail = value.strip_suffix('#').unwrap_or(value);
    let before_digits = tail.trim_end_matches(is_phonenumber_decimal_digit);
    let digit_count = tail[before_digits.len()..].chars().count();
    if had_hash && (1..=5).contains(&digit_count) && before_digits.ends_with(['-', ' ']) {
        return before_digits.trim_end_matches(['-', ' ']);
    }
    if (1..=20).contains(&digit_count)
        && before_digits
            .get(before_digits.len().saturating_sub(5)..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(";ext="))
    {
        return &before_digits[..before_digits.len() - 5];
    }
    let before = before_digits.trim_end_matches([' ', '\u{a0}', '\t', ',', '-']);
    let before = before
        .strip_suffix([':', '.', '\u{ff0e}'])
        .unwrap_or(before);
    for marker in [
        "extension",
        "extn",
        "xtension",
        "xtensión",
        "xtensio\u{301}n",
        "extensión",
        "extensio\u{301}n",
        "anexo",
        "ext",
        "xtn",
        "int",
        "xt",
        "x",
        "ｅｘｔｎ",
        "ｅｘｔ",
        "ｉｎｔ",
        "ｘ",
        ",",
        ";",
        "#",
        "＃",
        "~",
        "～",
    ] {
        let Some(start) = before.len().checked_sub(marker.len()) else {
            continue;
        };
        let Some(candidate) = before.get(start..) else {
            continue;
        };
        if candidate.to_lowercase() != marker {
            continue;
        }
        let base = &before[..start];
        let preceding = base.chars().next_back();
        let delimited = matches!(preceding, Some(' ' | '\u{a0}' | '\t' | ',' | ';'));
        let allowed = delimited
            || preceding.is_some_and(|ch| {
                is_phonenumber_decimal_digit(ch)
                    || (matches!(marker, "x" | "ｘ" | "," | ";" | "#" | "＃" | "~" | "～")
                        && ch == ')')
            });
        let minimum = if delimited
            && matches!(
                marker,
                "extension"
                    | "extn"
                    | "ext"
                    | "xtension"
                    | "xtensión"
                    | "xtensio\u{301}n"
                    | "extensión"
                    | "extensio\u{301}n"
                    | "ｅｘｔｎ"
                    | "ｅｘｔ"
            ) {
            0
        } else {
            1
        };
        if allowed && (minimum..=7).contains(&digit_count) {
            return base.trim_end_matches([' ', '\u{a0}', '\t', ',']);
        }
    }
    value
}

fn is_phone_shaped(value: &str) -> bool {
    let value = value.trim();
    value.bytes().any(|byte| byte.is_ascii_digit())
        && value.bytes().all(|byte| {
            byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'(' | b')' | b'.' | b' ')
        })
}

fn is_valid_phone(address: &str) -> bool {
    address.starts_with('+') && parse(None, address).is_ok_and(|number| number.is_valid())
}

/// The single short-code recognizer, shared by classification and carrier admission. A short code
/// needs an explicitly supported singleton region and is never also a valid regular number.
pub(crate) fn is_short_code(address: &str, region: Option<&str>) -> bool {
    let trimmed = address.trim();
    let Some(region) = region else {
        return false;
    };
    SHORT_CODE_REGIONS.contains(&region)
        && (5..=6).contains(&trimmed.len())
        && trimmed.bytes().all(|byte| byte.is_ascii_digit())
        && matches!(trimmed.as_bytes().first(), Some(b'2'..=b'9'))
        && !is_valid_phone(&canonical_address(trimmed, Some(region)))
}

fn unknown(snapshot_token: String) -> RcsTargetClassification {
    RcsTargetClassification::Unknown {
        snapshot_token: Some(snapshot_token),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchored_sibling_accepts_national_number_and_rejects_unresolved_or_group() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL);
             CREATE TABLE addresses(address TEXT, conversation_id TEXT);
             CREATE TABLE rcs_group_mapping(conversation_id TEXT, google_conversation_id TEXT, gateway_device_id TEXT, state TEXT, proved_member_revision INTEGER, member_set_digest TEXT, proof_observed_at_ms INTEGER, snapshot_token TEXT);
             CREATE TABLE conversation_group_members(conversation_id TEXT, canonical_address TEXT);
             CREATE TABLE conversation_counterpart_messages(conversation_id TEXT, unresolved INTEGER);
             CREATE TABLE conversation_message_counts(conversation_id TEXT, total INTEGER, processed INTEGER);
             CREATE TABLE messages(conversation_id TEXT, payload TEXT);
             CREATE TABLE conversation_counterparts(conversation_id TEXT, canonical_address TEXT, counterparts INTEGER, has_group INTEGER, message_count INTEGER);",
        ).unwrap();
        let sibling = ConversationId::new();
        let owner = ConversationId::new();
        conn.execute(
            "INSERT INTO addresses VALUES (?, ?)",
            rusqlite::params![TARGET, owner.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_message_counts VALUES (?, 1, 1)",
            [sibling.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_counterparts VALUES (?, ?, 1, 0, 1)",
            rusqlite::params![sibling.to_string(), TARGET],
        )
        .unwrap();
        let prov_key = format!("conversation_counterpart_region:{sibling}");
        conn.execute("INSERT INTO metadata VALUES (?, 'US')", [&prov_key])
            .unwrap();
        assert!(address_belongs_to_conversation(
            &conn,
            "(202) 555-0123",
            sibling,
            Some("US")
        ));
        conn.execute("UPDATE conversation_message_counts SET total=2", [])
            .unwrap();
        assert!(!address_belongs_to_conversation(
            &conn,
            TARGET,
            sibling,
            Some("US")
        ));
        conn.execute("UPDATE conversation_message_counts SET total=1", [])
            .unwrap();
        conn.execute("UPDATE metadata SET v='*' WHERE k=?", [&prov_key])
            .unwrap();
        assert!(address_belongs_to_conversation(
            &conn, TARGET, sibling, None
        ));
        conn.execute("UPDATE metadata SET v='US' WHERE k=?", [&prov_key])
            .unwrap();
        let mut payload = crate::MessagePayload {
            record: crate::MessageRecord {
                message_id: crate::MessageId::new(),
                conversation_id: sibling,
                source_sequence: crate::SourceSequence(1),
                attachments: Vec::new(),
            },
            source_device_id: crate::DeviceId::new(),
            provider_message_id: None,
            sender_address: None,
            recipients: vec!["2025550123".into()],
            subject: None,
            body: String::new(),
            reply_to: None,
            transport: crate::Transport::Sms,
            direction: crate::Direction::Outgoing,
            rcs_capture: false,
            imported: false,
            sent_at_ms: None,
            ordered_at_ms: None,
            mms_context: None,
        };
        conn.execute(
            "INSERT INTO messages VALUES (?, ?)",
            rusqlite::params![
                sibling.to_string(),
                serde_json::to_string(&payload).unwrap()
            ],
        )
        .unwrap();
        assert!(!address_belongs_to_conversation(
            &conn, TARGET, sibling, None
        ));
        payload.recipients = vec![TARGET.into()];
        conn.execute(
            "UPDATE messages SET payload=?",
            [serde_json::to_string(&payload).unwrap()],
        )
        .unwrap();
        assert!(address_belongs_to_conversation(
            &conn, TARGET, sibling, None
        ));
        payload.recipients = vec!["00 1 202 555 0123".into()];
        conn.execute(
            "UPDATE messages SET payload=?",
            [serde_json::to_string(&payload).unwrap()],
        )
        .unwrap();
        conn.execute("UPDATE metadata SET v='GB' WHERE k=?", [&prov_key])
            .unwrap();
        assert!(address_belongs_to_conversation(
            &conn,
            TARGET,
            sibling,
            Some("GB")
        ));
        assert!(!address_belongs_to_conversation(
            &conn,
            TARGET,
            sibling,
            Some("US")
        ));
        conn.execute(
            "INSERT INTO conversation_counterpart_messages VALUES (?, 1)",
            [sibling.to_string()],
        )
        .unwrap();
        assert!(!address_belongs_to_conversation(
            &conn,
            TARGET,
            sibling,
            Some("US")
        ));
        conn.execute("DELETE FROM conversation_counterpart_messages", [])
            .unwrap();
        conn.execute("UPDATE conversation_counterparts SET counterparts=2", [])
            .unwrap();
        assert!(!address_belongs_to_conversation(
            &conn,
            TARGET,
            sibling,
            Some("US")
        ));
        conn.execute("UPDATE conversation_counterparts SET counterparts=1", [])
            .unwrap();
        conn.execute(
            "INSERT INTO conversation_group_members VALUES (?, 'a'), (?, 'b')",
            rusqlite::params![sibling.to_string(), sibling.to_string()],
        )
        .unwrap();
        assert!(!address_belongs_to_conversation(
            &conn,
            TARGET,
            sibling,
            Some("US")
        ));
    }

    const TARGET: &str = "+12025550123";

    #[test]
    fn extension_phone_readings_remain_uncertain() {
        for value in [
            "(202) 555-0123 extn. 4567",
            "+12025550123 ext. 42",
            "+12025550123x9",
            "2025550123;ext=45",
            "tel:+1-202-555-0123;ext=45",
            "23456 x1",
            "(202) 555-0123 ext. ４５",
            "+1 202-555-0123 ext. ٠١",
            "+12025550123x４",
            "tel:2034567890;ext=42;phone-context=+64",
            "+64-3-331-6005;ext=42;phone-context=+64",
            "tel:+1-202-555-0123;phone-context=+1;ext=45",
            "(530) 583-6985 x302/x2303",
            "+1-202-555-0123;42",
            "202-555-0123;42",
            "+1-202-555-0123;phone-context=",
            "tel:+1-202-555-0123;phone-context=",
            "tel:(202)555-0123;ext=42",
            "+1 (202) 555-0123;42",
            "+1 (202) 555-0123 (4);42",
            "+1 (202) 555-0123;phone-context=",
            "(202) 555-0123 ext. 42;phone-context=+1",
        ] {
            assert!(has_phone_reading(value, Some("US")), "{value}");
            let mut peer = participant(value, false);
            peer.identifier_type = 5;
            peer.canonical_address.clear();
            peer.canonical_address_present = false;
            let candidate = record(
                "extension",
                CandidateClassification::Unsupported,
                vec![peer],
            );
            assert!(
                matches!(
                    classify_record(&candidate, TARGET, Some("US"), None),
                    RecordClass::Unknown
                ),
                "{value}"
            );
        }
        for value in [
            "CAPITALONE",
            "CHASEBANKS",
            "BANKALERT",
            "BOTX99",
            "ext123",
            "x9",
            "1800FLOWERS",
            "1800flowers@rbm.goog",
            "alerts@example.com",
            "tel:1234;phone-context=example.com",
            "tel:1234;phone-context=",
            "1234;phone-context=example.com",
            "CAPITALONE;42",
            "tel:1800FLOWERS",
        ] {
            assert!(!has_phone_reading(value, Some("US")), "{value}");
            let mut peer = participant(value, false);
            peer.identifier_type = 5;
            peer.canonical_address.clear();
            peer.canonical_address_present = false;
            let candidate = record("brand", CandidateClassification::Unsupported, vec![peer]);
            assert!(
                matches!(
                    classify_record(&candidate, TARGET, Some("US"), None),
                    RecordClass::Unsupported
                ),
                "{value}"
            );
        }
        let brand = "A".repeat(32_768);
        let mut peer = participant(&brand, false);
        peer.identifier_type = 5;
        peer.canonical_address.clear();
        peer.canonical_address_present = false;
        let candidate = record("brand", CandidateClassification::Unsupported, vec![peer]);
        assert!(matches!(
            classify_record(&candidate, TARGET, Some("US"), None),
            RecordClass::Unsupported
        ));
    }

    #[test]
    fn provider_group_with_one_visible_peer_is_not_a_direct_match() {
        let exact = record(
            "exact",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        for number in [TARGET, "+12025550124"] {
            let mut hidden = participant("", true);
            hidden.visible = false;
            hidden.participant_id.clear();
            hidden.participant_id_present = false;
            let mut group = record(
                "group",
                CandidateClassification::Eligible,
                vec![participant(number, false), hidden],
            );
            group.is_group_chat = true;
            assert!(matches!(
                classify_record(&group, TARGET, Some("US"), None),
                RecordClass::Unsupported
            ));
            assert!(matches!(
                classify_records([&exact, &group], TARGET, Some("US"), None),
                RecordSummary::Found(_)
            ));
        }
        let mut unidentified = record(
            "",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        unidentified.is_group_chat = true;
        assert!(matches!(
            classify_unidentified_record(&unidentified, TARGET, Some("US"), None),
            UnidentifiedClass::BlocksTargetAndAbsence
        ));
        unidentified.participants[0] = participant("+12025550124", false);
        assert!(matches!(
            classify_unidentified_record(&unidentified, TARGET, Some("US"), None),
            UnidentifiedClass::BlocksAbsence
        ));
    }

    #[test]
    fn eligible_conflicting_phone_readings_are_uncertain_for_either_target() {
        let mut peer = participant("2079460018", false);
        peer.canonical_address = "+442079460018".into();
        peer.canonical_address_present = true;
        let candidate = record("conflict", CandidateClassification::Eligible, vec![peer]);
        for target in ["+12079460018", "+442079460018"] {
            assert!(matches!(
                classify_record(&candidate, target, Some("US"), None),
                RecordClass::Unknown
            ));
            let exact = record(
                "exact",
                CandidateClassification::Eligible,
                vec![participant(target, false)],
            );
            assert!(!matches!(
                classify_records([&candidate, &exact], target, Some("US"), None),
                RecordSummary::Found(_)
            ));
        }
        assert!(matches!(
            classify_record(&candidate, TARGET, Some("US"), None),
            RecordClass::NonMatch
        ));
    }

    #[test]
    fn regionless_six_digit_international_peer_is_unknown() {
        let mut peer = participant("312345", false);
        peer.identifier_type = 5;
        peer.canonical_address.clear();
        peer.canonical_address_present = false;
        let candidate = record("andorra", CandidateClassification::Unsupported, vec![peer]);
        for region in [None, Some("AD"), Some("US")] {
            assert!(
                matches!(
                    classify_record(&candidate, "+376312345", region, None),
                    RecordClass::Unknown
                ),
                "{region:?}"
            );
        }
    }

    #[test]
    fn phone_shaped_short_codes_are_unknown_but_non_phone_identifiers_are_unsupported() {
        for identifier_type in [1, 5, 6] {
            let mut peer = participant("23456", false);
            peer.identifier_type = identifier_type;
            peer.formatted_number = "23456".into();
            let candidate = record(
                "short",
                CandidateClassification::Unsupported,
                vec![peer.clone()],
            );
            assert!(matches!(
                classify_record(&candidate, TARGET, Some("US"), None),
                RecordClass::Unknown
            ));
            peer.formatted_number = "911".into();
            let candidate = record(
                "ambiguous",
                CandidateClassification::Unsupported,
                vec![peer],
            );
            assert!(matches!(
                classify_record(&candidate, TARGET, Some("US"), None),
                RecordClass::Unknown
            ));
        }
        for (identifier_type, value) in [
            (3, "brand@rbm.goog"),
            (12, "gemini@rbm.goog"),
            (2, "alerts@example.com"),
            (13, "BANKALERT"),
            (14, "BANKALERT"),
        ] {
            let mut peer = participant(value, false);
            peer.identifier_type = identifier_type;
            let candidate = record("nonphone", CandidateClassification::Unsupported, vec![peer]);
            assert!(matches!(
                classify_record(&candidate, TARGET, None, None),
                RecordClass::Unsupported
            ));
        }
    }

    #[test]
    fn malformed_snapshot_has_content_free_refusal_reason() {
        let conn = Connection::open_in_memory().unwrap();
        let route = ValidatedCarrierRouteContext::new(
            "sim".into(),
            1,
            2,
            3,
            "runtime".into(),
            1,
            2,
            "US".into(),
            1,
            None,
        );
        let verdict = classify_rcs_target_verdict(
            &conn,
            ConversationId::new(),
            TARGET,
            route,
            "{not-json}",
            1000,
        );
        assert!(matches!(
            verdict.decision,
            RcsTargetClassification::Unknown { .. }
        ));
        assert_eq!(
            verdict.reasons,
            vec![RcsTargetDiagnosticReason {
                kind: "target",
                code: "snapshot_malformed",
            }]
        );
    }

    #[test]
    fn provably_non_phone_peers_do_not_block_complete_absence() {
        for (identifier_type, address) in [
            (2, "person@example.com"),
            (3, "brand@rbm.goog"),
            (12, "penpal@rbm.goog"),
            (13, "BRAND"),
        ] {
            for classification in [
                CandidateClassification::Eligible,
                CandidateClassification::Unsupported,
            ] {
                let mut peer = participant(address, false);
                peer.identifier_type = identifier_type;
                let candidate = record("nonphone", classification, vec![peer]);
                assert!(
                    matches!(
                        classify_record(&candidate, TARGET, Some("US"), None),
                        RecordClass::Unsupported
                    ),
                    "type {identifier_type}"
                );
            }
        }
    }

    #[test]
    fn ambiguous_peers_remain_unknown() {
        for identifier_type in [8, 9, 10, 15, 16, 17, 18, 19, 20, 21, 22, 23, 1] {
            let mut peer = participant("not-a-number", false);
            peer.identifier_type = identifier_type;
            for classification in [
                CandidateClassification::Eligible,
                CandidateClassification::Unsupported,
            ] {
                let candidate = record("unknown", classification, vec![peer.clone()]);
                assert!(
                    matches!(
                        classify_record(&candidate, TARGET, Some("US"), None),
                        RecordClass::Unknown
                    ),
                    "type {identifier_type}"
                );
            }
        }
        for identifier_type in [2, 3] {
            for phone_in_raw in [true, false] {
                let mut peer = participant("brand@example.com", false);
                peer.identifier_type = identifier_type;
                if phone_in_raw {
                    peer.raw_number = TARGET.into();
                } else {
                    peer.canonical_address = TARGET.into();
                }
                for classification in [
                    CandidateClassification::Eligible,
                    CandidateClassification::Unsupported,
                ] {
                    let candidate = record("unknown", classification, vec![peer.clone()]);
                    assert!(matches!(
                        classify_record(&candidate, TARGET, Some("US"), None),
                        RecordClass::Unknown
                    ));
                }
            }
        }
    }

    #[test]
    fn non_phone_identifiers_preserve_regionless_phone_shaped_fields() {
        for value in ["2025550123", "(202) 555-0123", "+12025550123"] {
            let mut peer = participant(value, false);
            peer.identifier_type = 5;
            let candidate = record("national", CandidateClassification::Unsupported, vec![peer]);
            assert!(
                matches!(
                    classify_record(&candidate, TARGET, None, None),
                    RecordClass::Unknown
                ),
                "{value}"
            );
        }
        for value in ["brand@rbm.goog", "alerts@example.com", "BANKALERT"] {
            let mut peer = participant(value, false);
            peer.identifier_type = 6;
            peer.formatted_number = value.into();
            let candidate = record("short", CandidateClassification::Unsupported, vec![peer]);
            assert!(
                matches!(
                    classify_record(&candidate, TARGET, None, None),
                    RecordClass::Unsupported
                ),
                "{value}"
            );
        }
        for value in ["23456", "+12345", "911"] {
            let mut peer = participant(value, false);
            peer.identifier_type = 6;
            peer.formatted_number = value.into();
            let candidate = record(
                "ambiguous",
                CandidateClassification::Unsupported,
                vec![peer],
            );
            assert!(
                matches!(
                    classify_record(&candidate, TARGET, None, None),
                    RecordClass::Unknown
                ),
                "{value}"
            );
        }
    }

    #[test]
    fn record_unknown_reasons_explain_each_guard() {
        let base = record(
            "peer",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        let mut cases = Vec::new();
        let mut value = base.clone();
        value.participants[0].number_present = false;
        cases.push((value, "facts_inconsistent"));
        let mut value = base.clone();
        value.classification = CandidateClassification::Unknown;
        cases.push((value, "go_unknown"));
        let mut value = base.clone();
        value.conversation_type = 99;
        cases.push((value, "type_unknown"));
        let mut value = base.clone();
        value.conversation_status = 99;
        cases.push((value, "status_unknown"));
        let mut value = base.clone();
        value.participants.push(participant("+12025550999", true));
        cases.push((value, "self_unconfirmed"));
        let mut value = base.clone();
        value.visible_non_self_count = 2;
        cases.push((value, "peer_count_mismatch"));
        let mut value = base.clone();
        value.participants[0].identifier_type = 8;
        cases.push((value, "eligible_not_phone"));
        let mut value = base;
        value.classification = CandidateClassification::Unsupported;
        cases.push((value, "facts_inconsistent"));
        for (value, expected) in cases {
            assert!(matches!(
                classify_record(&value, TARGET, Some("US"), None),
                RecordClass::Unknown
            ));
            assert_eq!(unknown_record_reason(&value, Some("US"), None), expected);
        }
    }

    fn participant(number: &str, self_: bool) -> ConversationCandidateParticipant {
        ConversationCandidateParticipant {
            participant_id: "participant".into(),
            identifier_type: 1,
            raw_number: number.into(),
            formatted_number: String::new(),
            participant_id_present: true,
            number_present: !number.is_empty(),
            visible: true,
            self_,
            canonical_address: number.into(),
            canonical_address_present: !number.is_empty(),
            _display_name: String::new(),
        }
    }

    fn record(
        id: &str,
        classification: CandidateClassification,
        participants: Vec<ConversationCandidateParticipant>,
    ) -> ConversationCandidateRecord {
        let visible_non_self_count = participants
            .iter()
            .filter(|participant| participant.visible && !participant.self_)
            .count();
        ConversationCandidateRecord {
            google_conversation_id: id.into(),
            conversation_type: 2,
            conversation_status: 1,
            classification,
            group: visible_non_self_count > 1,
            visible_non_self_count,
            last_message_ms: 0,
            participants,
            name: String::new(),
            is_group_chat: false,
            read_only: false,
            invisible_participant_count: 0,
            member_digest: String::new(),
        }
    }

    #[test]
    fn non_phone_letter_and_email_peers_do_not_block_decisions() {
        let exact = record(
            "exact",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        for value in [
            "CAPITALONE",
            "CHASEBANKS",
            "1800flowers@rbm.goog",
            "1234567890@rbm.goog",
        ] {
            assert!(!has_phone_reading(value, Some("US")));
            let mut peer = participant(value, false);
            peer.identifier_type = 2;
            let other = record("other", CandidateClassification::Unsupported, vec![peer]);
            assert!(matches!(
                classify_record(&other, TARGET, Some("US"), None),
                RecordClass::Unsupported
            ));
            assert!(matches!(
                classify_records([&exact, &other], TARGET, Some("US"), None),
                RecordSummary::Found(_)
            ));
            assert!(matches!(
                classify_records([&other], TARGET, Some("US"), None),
                RecordSummary::Absent
            ));
        }
        for value in [
            "2025550123",
            "(202) 555-0123",
            "+12025550123",
            "23456",
            "+12345",
            "911",
        ] {
            assert!(has_phone_reading(value, Some("US")));
            let mut peer = participant(value, false);
            peer.identifier_type = 2;
            let other = record("other", CandidateClassification::Unsupported, vec![peer]);
            assert!(matches!(
                classify_record(&other, TARGET, Some("US"), None),
                RecordClass::Unknown
            ));
        }
    }

    #[test]
    fn invisible_participants_do_not_poison_visible_facts() {
        for self_ in [false, true] {
            let mut invisible = participant("", self_);
            invisible.visible = false;
            invisible.participant_id.clear();
            invisible.participant_id_present = false;
            invisible.identifier_type = 0;
            let eligible = record(
                "exact",
                CandidateClassification::Eligible,
                vec![participant(TARGET, false), invisible.clone()],
            );
            assert!(matches!(
                classify_record(&eligible, TARGET, Some("US"), None),
                RecordClass::Match
            ));
            let unsupported = record(
                "group",
                CandidateClassification::Unsupported,
                vec![
                    participant(TARGET, false),
                    participant("+12025550124", false),
                    invisible.clone(),
                ],
            );
            assert!(matches!(
                classify_record(&unsupported, TARGET, Some("US"), None),
                RecordClass::Unsupported
            ));
            invisible.canonical_address = TARGET.into();
            invisible.canonical_address_present = true;
            let invalid = record(
                "invalid",
                CandidateClassification::Eligible,
                vec![participant(TARGET, false), invisible],
            );
            assert!(matches!(
                classify_record(&invalid, TARGET, Some("US"), None),
                RecordClass::Unknown
            ));
        }
        for self_ in [false, true] {
            let invalid = record(
                "invalid",
                CandidateClassification::Eligible,
                vec![participant(TARGET, false), participant("", self_)],
            );
            assert!(matches!(
                classify_record(&invalid, TARGET, Some("US"), None),
                RecordClass::Unknown
            ));
        }
    }

    #[test]
    fn non_active_unsupported_records_accept_default_identifier_type() {
        for (kind, start) in [(SMS_CONVERSATION_TYPE, 1), (RCS_CONVERSATION_TYPE, 2)] {
            for status in start..=8 {
                let mut peer = participant(TARGET, false);
                peer.identifier_type = 0;
                let mut other = record("other", CandidateClassification::Unsupported, vec![peer]);
                other.conversation_type = kind;
                other.conversation_status = status;
                assert!(matches!(
                    classify_record(&other, TARGET, Some("US"), None),
                    RecordClass::Unsupported
                ));
            }
        }
    }

    #[test]
    fn missing_visible_facts_fail_closed() {
        for kind in [SMS_CONVERSATION_TYPE, RCS_CONVERSATION_TYPE] {
            for missing_id in [false, true] {
                let mut peer = participant(TARGET, false);
                if missing_id {
                    peer.participant_id.clear();
                    peer.participant_id_present = false;
                } else {
                    peer.raw_number.clear();
                    peer.number_present = false;
                }
                let mut invalid =
                    record("invalid", CandidateClassification::Unsupported, vec![peer]);
                invalid.conversation_type = kind;
                assert!(matches!(
                    classify_record(&invalid, TARGET, Some("US"), None),
                    RecordClass::Unknown
                ));
                assert_eq!(
                    unknown_record_reason(&invalid, Some("US"), None),
                    "facts_inconsistent"
                );
            }
        }
    }

    #[test]
    fn unidentified_records_fence_only_relevant_decisions() {
        let target = record(
            "",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        let identified = record(
            "known",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        let mut sms = target.clone();
        sms.conversation_type = SMS_CONVERSATION_TYPE;
        let mut archived = target.clone();
        archived.conversation_status = 2;
        let group = record(
            "",
            CandidateClassification::Unsupported,
            vec![
                participant(TARGET, false),
                participant("+12025550124", false),
            ],
        );
        let different = record(
            "",
            CandidateClassification::Eligible,
            vec![participant("+12025550124", false)],
        );
        let mut bot = record(
            "",
            CandidateClassification::Unsupported,
            vec![participant("bot@example.com", false)],
        );
        bot.participants[0].identifier_type = 5;
        let mut empty = record("", CandidateClassification::Unknown, vec![]);
        empty.conversation_type = 0;
        empty.conversation_status = 0;
        let no_peers = record("", CandidateClassification::Unknown, vec![]);
        let unknown = record(
            "",
            CandidateClassification::Unknown,
            vec![participant("ʼUNKNOWN_SENDER!ʼ", false)],
        );
        let short = record(
            "",
            CandidateClassification::Unknown,
            vec![participant("12345", false)],
        );
        for value in [sms, archived, group, different, bot] {
            assert!(matches!(
                classify_records_with_reasons([].iter(), &[value], TARGET, Some("US"), None).0,
                RecordSummary::Absent
            ));
        }
        for value in [empty, no_peers, unknown] {
            let (summary, reasons) = classify_records_with_reasons(
                [].iter(),
                std::slice::from_ref(&value),
                TARGET,
                Some("US"),
                None,
            );
            assert!(matches!(summary, RecordSummary::Unknown));
            assert_eq!(reasons.0, "unidentified_record");
            assert!(matches!(
                classify_records_with_reasons([&identified], &[value], TARGET, Some("US"), None).0,
                RecordSummary::Found(_)
            ));
        }
        for value in [target, short] {
            for records in [vec![], vec![&identified]] {
                let (summary, reasons) = classify_records_with_reasons(
                    records,
                    std::slice::from_ref(&value),
                    TARGET,
                    Some("US"),
                    None,
                );
                assert!(matches!(summary, RecordSummary::Unknown));
                assert_eq!(reasons.0, "unidentified_match");
            }
        }
        let second = record(
            "second",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        let blank = record(
            "",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        assert!(matches!(
            classify_records_with_reasons(
                [&identified, &second],
                &[blank],
                TARGET,
                Some("US"),
                None
            )
            .0,
            RecordSummary::Ambiguous
        ));
    }

    #[test]
    fn unidentified_reason_precedence_and_partial_peer_facts() {
        let exact = record(
            "exact",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        let mut identified_unknown = record(
            "unknown",
            CandidateClassification::Unknown,
            vec![participant(TARGET, false)],
        );
        identified_unknown.conversation_type = 0;
        let blank = record("", CandidateClassification::Unknown, vec![]);
        let (summary, reasons) = classify_records_with_reasons(
            [&identified_unknown],
            std::slice::from_ref(&blank),
            TARGET,
            Some("US"),
            None,
        );
        assert!(matches!(summary, RecordSummary::Unknown));
        assert_eq!(reasons.0, "record_unknown");
        assert!(reasons.1.contains("go_unknown"));
        let (summary, reasons) = classify_records_with_reasons(
            [&exact, &identified_unknown],
            std::slice::from_ref(&blank),
            TARGET,
            Some("US"),
            None,
        );
        assert!(matches!(summary, RecordSummary::Unknown));
        assert_eq!(reasons.0, "record_target_capable_unknown");
        let mut formatted = record(
            "",
            CandidateClassification::Unknown,
            vec![participant("unknown", false)],
        );
        formatted.participants[0].formatted_number = "(202) 555-0123".into();
        let (summary, reasons) = classify_records_with_reasons(
            [&exact, &identified_unknown],
            &[formatted],
            TARGET,
            Some("US"),
            None,
        );
        assert!(matches!(summary, RecordSummary::Unknown));
        assert_eq!(reasons.0, "unidentified_match");
        assert!(reasons.1.contains("go_unknown"));
        let only_self = record(
            "",
            CandidateClassification::Unknown,
            vec![participant("+12025550999", true)],
        );
        assert!(matches!(
            classify_unidentified_record(&only_self, TARGET, Some("US"), Some("+12025550999")),
            UnidentifiedClass::BlocksAbsence
        ));
    }

    #[test]
    fn unidentified_formatted_number_can_override_an_unrelated_raw_number() {
        let mut peer = participant("2025550124", false);
        peer.canonical_address.clear();
        peer.canonical_address_present = false;
        peer.formatted_number = "(202) 555-0123".into();
        let candidate = record("", CandidateClassification::Eligible, vec![peer]);
        let exact = record(
            "exact",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        for identified in [vec![], vec![&exact]] {
            let (summary, reasons) = classify_records_with_reasons(
                identified,
                std::slice::from_ref(&candidate),
                TARGET,
                Some("US"),
                None,
            );
            assert!(matches!(summary, RecordSummary::Unknown));
            assert_eq!(reasons.0, "unidentified_match");
        }
    }

    #[test]
    fn parses_every_current_go_snapshot_field() {
        let snapshot = serde_json::from_str::<ConversationCandidateSnapshot>(
            r#"{
                "code":"conversation_candidate_snapshot",
                "snapshot_token":"1:2:7",
                "generation":1,
                "stream_epoch":2,
                "revision":7,
                "run_incarnation":"runtime-id",
                "pairing_evidence_id":"pairing-id",
                "complete":true,
                "conversations":[{
                    "google_conversation_id":"google-conversation",
                    "conversation_type":2,
                    "conversation_status":1,
                    "classification":"eligible",
                    "group":false,
                    "visible_non_self_count":1,
                    "last_message_ms":1700000000000,
                    "participants":[{
                        "participant_id":"google-participant",
                        "identifier_type":1,
                        "raw_number":"+12025550123",
                        "formatted_number":"(202) 555-0123",
                        "participant_id_present":true,
                        "number_present":true,
                        "visible":true,
                        "self":false,
                        "canonical_address":"+12025550123",
                        "canonical_address_present":true,
                        "display_name":"Taylor"
                    }],
                    "name":"",
                    "is_group_chat":false,
                    "read_only":false,
                    "invisible_participant_count":0,
                    "member_digest":""
                }]
            }"#,
        )
        .expect("current Go snapshot should satisfy Rust's strict DTO");

        assert_eq!(snapshot.conversations.len(), 1);
    }

    #[test]
    fn unknown_records_do_not_hide_exact_matches() {
        let exact = record(
            "exact",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        let mut unknown = record(
            "unknown",
            CandidateClassification::Eligible,
            vec![participant("+12025550124", false)],
        );
        unknown.conversation_type = 99;

        assert!(matches!(
            classify_records([&exact, &unknown], TARGET, None, None),
            RecordSummary::Found(_)
        ));
    }

    #[test]
    fn unrelated_unknown_without_a_known_match_is_not_complete_absence() {
        let unrelated_unknown = record(
            "unknown",
            CandidateClassification::Unknown,
            vec![participant("+12025550124", false)],
        );

        assert!(matches!(
            classify_records([&unrelated_unknown], TARGET, Some("US"), None),
            RecordSummary::Unknown
        ));
    }

    #[test]
    fn unknown_record_that_go_resolved_to_the_target_blocks_an_exact_match() {
        const BRITISH_TARGET: &str = "+442079460018";
        let exact = record(
            "exact",
            CandidateClassification::Eligible,
            vec![participant(BRITISH_TARGET, false)],
        );
        // The raw digits also read as a valid US number, so the region alone calls this another peer.
        let mut national = participant("2079460018", false);
        national.canonical_address = BRITISH_TARGET.into();
        let mut unknown = record("unknown", CandidateClassification::Unknown, vec![national]);
        unknown.conversation_type = 99;

        assert!(matches!(
            classify_records([&exact, &unknown], BRITISH_TARGET, Some("US"), None),
            RecordSummary::Unknown
        ));
    }

    #[test]
    fn keep_archived_records_classify_like_archived_ones() {
        for status in [2, 4] {
            let mut archived = record(
                "archived",
                CandidateClassification::Unsupported,
                vec![participant("+12025550124", false)],
            );
            archived.conversation_status = status;

            assert!(
                matches!(
                    classify_record(&archived, TARGET, None, None),
                    RecordClass::Unsupported
                ),
                "status {status}"
            );
            assert!(
                matches!(
                    classify_records([&archived], TARGET, None, None),
                    RecordSummary::Absent
                ),
                "status {status}"
            );
        }
    }

    #[test]
    fn numberless_or_forged_self_records_are_unknown() {
        let numberless_peer = record(
            "numberless-peer",
            CandidateClassification::Eligible,
            vec![participant("", false)],
        );
        let numberless_self = record(
            "numberless-self",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false), participant("", true)],
        );
        let forged_self = record(
            "forged-self",
            CandidateClassification::Eligible,
            vec![
                participant("+12025550124", false),
                participant(TARGET, true),
            ],
        );

        assert!(matches!(
            classify_record(&numberless_peer, TARGET, None, None),
            RecordClass::Unknown
        ));
        assert!(matches!(
            classify_record(&numberless_self, TARGET, None, Some("+12025550999")),
            RecordClass::Unknown
        ));
        assert!(matches!(
            classify_record(&forged_self, TARGET, None, Some("+12025550999")),
            RecordClass::Unknown
        ));
    }

    #[test]
    fn strict_enum_and_format_equivalence_rules_apply() {
        let mut unknown_enum = record(
            "unknown-enum",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        unknown_enum.conversation_status = 99;
        let mut unknown_identifier = record(
            "unknown-identifier",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        unknown_identifier.participants[0].identifier_type = 99;
        let formatted = record(
            "formatted",
            CandidateClassification::Eligible,
            vec![participant("(202) 555-0123", false)],
        );
        let unrelated_sms = ConversationCandidateRecord {
            conversation_type: 1,
            classification: CandidateClassification::Unsupported,
            ..record(
                "sms",
                CandidateClassification::Unsupported,
                vec![participant("+12025550124", false)],
            )
        };

        assert!(matches!(
            classify_record(&unknown_enum, TARGET, Some("US"), None),
            RecordClass::Unknown
        ));
        assert!(matches!(
            classify_record(&unknown_identifier, TARGET, Some("US"), None),
            RecordClass::Unknown
        ));
        assert!(matches!(
            classify_record(&formatted, TARGET, Some("US"), None),
            RecordClass::Match
        ));
        assert!(matches!(
            classify_record(&unrelated_sms, TARGET, Some("US"), None),
            RecordClass::Unsupported
        ));
    }

    #[test]
    fn multiple_matches_remain_ambiguous() {
        let first = record(
            "first",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        let second = record(
            "second",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );

        assert!(matches!(
            classify_records([&first, &second], TARGET, None, None),
            RecordSummary::Ambiguous
        ));
    }

    #[test]
    fn target_capable_unknown_record_blocks_an_otherwise_exact_match() {
        let exact = record(
            "exact",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        let unknown_target = record(
            "unknown",
            CandidateClassification::Unknown,
            vec![participant(TARGET, false)],
        );
        let unrelated_unknown = record(
            "unrelated",
            CandidateClassification::Unknown,
            vec![participant("+12025550124", false)],
        );

        assert!(matches!(
            classify_records([&exact, &unknown_target], TARGET, Some("US"), None),
            RecordSummary::Unknown
        ));
        assert!(matches!(
            classify_records([&exact, &unrelated_unknown], TARGET, Some("US"), None),
            RecordSummary::Found(ref id) if id == "exact"
        ));
    }

    #[test]
    fn uncertain_records_never_preserve_exact_target_authority() {
        let exact = record(
            "exact",
            CandidateClassification::Eligible,
            vec![participant(TARGET, false)],
        );
        let equivalent_national = record(
            "national",
            CandidateClassification::Unknown,
            vec![participant("(202) 555-0123", false)],
        );
        let mut missing_number = record(
            "missing",
            CandidateClassification::Unknown,
            vec![participant("", false)],
        );
        missing_number.participants[0].number_present = true;
        let mut malformed_number = record(
            "malformed",
            CandidateClassification::Unknown,
            vec![participant("not-a-number", false)],
        );
        malformed_number.participants[0].number_present = true;
        let mut unknown_identifier = record(
            "identifier",
            CandidateClassification::Unknown,
            vec![participant(TARGET, false)],
        );
        unknown_identifier.participants[0].identifier_type = 99;
        let mut forged_self = record(
            "self",
            CandidateClassification::Unknown,
            vec![participant("+12025550124", true)],
        );
        forged_self.visible_non_self_count = 1;
        let mut inconsistent_group = record(
            "group",
            CandidateClassification::Unknown,
            vec![participant("+12025550124", false)],
        );
        inconsistent_group.group = true;
        let uncertain_multi_peer = record(
            "multi",
            CandidateClassification::Unknown,
            vec![
                participant("+12025550124", false),
                participant("+12025550125", false),
            ],
        );

        for uncertain in [
            equivalent_national,
            missing_number,
            malformed_number,
            unknown_identifier,
            forged_self,
            inconsistent_group,
            uncertain_multi_peer,
        ] {
            assert!(matches!(
                classify_records([&exact, &uncertain], TARGET, Some("US"), None),
                RecordSummary::Unknown
            ));
        }
    }

    #[test]
    fn snapshot_binding_requires_exact_current_values() {
        let route = ValidatedCarrierRouteContext::new(
            "sim".into(),
            1,
            2,
            3,
            "runtime".into(),
            1,
            2,
            "US".into(),
            1,
            None,
        );
        let snapshot = ConversationCandidateSnapshot {
            code: "conversation_candidate_snapshot".into(),
            snapshot_token: "1:2:3".into(),
            generation: 1,
            stream_epoch: 2,
            revision: 3,
            run_incarnation: "runtime".into(),
            _pairing_evidence_id: "pairing".into(),
            complete: true,
            conversations: Vec::new(),
            unidentified_conversations: Vec::new(),
        };

        assert!(valid_snapshot(&snapshot, &route));
        let other_index_revision = ConversationCandidateSnapshot {
            revision: 4,
            snapshot_token: "1:2:4".into(),
            ..snapshot.clone()
        };
        assert!(valid_snapshot(&other_index_revision, &route));
        let other_incarnation = ConversationCandidateSnapshot {
            run_incarnation: "other-runtime".into(),
            ..snapshot.clone()
        };
        assert!(!valid_snapshot(&other_incarnation, &route));
        let other_link = ConversationCandidateSnapshot {
            generation: 9,
            snapshot_token: "9:2:3".into(),
            ..snapshot.clone()
        };
        assert!(!valid_snapshot(&other_link, &route));
        let malformed = ConversationCandidateSnapshot {
            snapshot_token: "not-a-token".into(),
            ..snapshot
        };
        assert!(!valid_snapshot(&malformed, &route));
    }

    #[test]
    fn classifier_parses_a_trusted_fixture_and_sanitizes_malformed_json() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE contact_books(body TEXT NOT NULL, forgotten INTEGER NOT NULL);
             CREATE TABLE addresses(address TEXT NOT NULL, conversation_id TEXT NOT NULL);",
        )
        .unwrap();
        let conversation_id = ConversationId::new();
        conn.execute(
            "INSERT INTO addresses(address, conversation_id) VALUES(?, ?)",
            rusqlite::params![TARGET, conversation_id.to_string()],
        )
        .unwrap();
        let route = ValidatedCarrierRouteContext::new(
            "sim".into(),
            1,
            2,
            3,
            "runtime".into(),
            1,
            2,
            "US".into(),
            1,
            None,
        );
        let snapshot = r#"{
            "code":"conversation_candidate_snapshot",
            "snapshot_token":"1:2:3",
            "generation":1,
            "stream_epoch":2,
            "revision":3,
            "run_incarnation":"runtime",
            "pairing_evidence_id":"pairing",
            "complete":true,
            "conversations":[{
                "google_conversation_id":"google-id",
                "conversation_type":2,
                "conversation_status":1,
                "classification":"eligible",
                "group":false,
                "visible_non_self_count":1,
                "last_message_ms":0,
                "participants":[{
                    "participant_id":"peer",
                    "identifier_type":1,
                    "raw_number":"+12025550123",
                    "formatted_number":"(202) 555-0123",
                    "participant_id_present":true,
                    "number_present":true,
                    "visible":true,
                    "self":false,
                    "canonical_address":"+12025550123",
                    "canonical_address_present":true,
                    "display_name":""
                }],
                "name":"",
                "is_group_chat":false,
                "read_only":false,
                "invisible_participant_count":0,
                "member_digest":""
            }]
        }"#;

        assert!(matches!(
            classify_rcs_target(
                &conn,
                conversation_id,
                TARGET,
                route.clone(),
                snapshot,
                1_000
            ),
            RcsTargetClassification::Found { .. }
        ));
        let found = classify_rcs_target_verdict(
            &conn,
            conversation_id,
            TARGET,
            route.clone(),
            snapshot,
            1_000,
        );
        assert!(found.reasons.is_empty());
        conn.execute_batch(
            "CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL);
             CREATE TABLE rcs_group_mapping(conversation_id TEXT, google_conversation_id TEXT, gateway_device_id TEXT, state TEXT, proved_member_revision INTEGER, member_set_digest TEXT, proof_observed_at_ms INTEGER, snapshot_token TEXT);
             CREATE TABLE conversation_group_members(conversation_id TEXT, canonical_address TEXT);
             CREATE TABLE conversation_counterpart_messages(message_id TEXT PRIMARY KEY, conversation_id TEXT, unresolved INTEGER, generation INTEGER);
             CREATE TABLE conversation_message_counts(conversation_id TEXT, total INTEGER, processed INTEGER);
             CREATE TABLE messages(conversation_id TEXT, payload TEXT);
             CREATE TABLE conversation_counterparts(conversation_id TEXT PRIMARY KEY, canonical_address TEXT, counterparts INTEGER, carrier_only INTEGER, has_group INTEGER, message_count INTEGER);",
        ).unwrap();
        let sibling = ConversationId::new();
        conn.execute(
            "INSERT INTO conversation_counterparts VALUES (?, ?, 1, 1, 0, 1)",
            rusqlite::params![sibling.to_string(), TARGET],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_message_counts VALUES (?, 1, 1)",
            [sibling.to_string()],
        )
        .unwrap();
        let mut payload = crate::MessagePayload {
            record: crate::MessageRecord {
                message_id: crate::MessageId::new(),
                conversation_id: sibling,
                source_sequence: crate::SourceSequence(1),
                attachments: Vec::new(),
            },
            source_device_id: crate::DeviceId::new(),
            provider_message_id: None,
            sender_address: None,
            recipients: vec![TARGET.into()],
            subject: None,
            body: String::new(),
            reply_to: None,
            transport: crate::Transport::Sms,
            direction: crate::Direction::Outgoing,
            rcs_capture: false,
            imported: false,
            sent_at_ms: None,
            ordered_at_ms: None,
            mms_context: None,
        };
        conn.execute(
            "INSERT INTO messages VALUES (?, ?)",
            rusqlite::params![
                sibling.to_string(),
                serde_json::to_string(&payload).unwrap()
            ],
        )
        .unwrap();
        assert!(matches!(
            classify_rcs_target(&conn, sibling, TARGET, route.clone(), snapshot, 1_000),
            RcsTargetClassification::Found { .. }
        ));
        conn.execute(
            "INSERT INTO contact_books VALUES ('{\"region\":\"US\"}', 0)",
            [],
        )
        .unwrap();
        assert!(matches!(
            classify_rcs_target(
                &conn,
                sibling,
                "(202) 555-0123",
                route.clone(),
                snapshot,
                1_000
            ),
            RcsTargetClassification::Found { .. }
        ));
        let gb_sibling = ConversationId::new();
        payload.record.conversation_id = gb_sibling;
        payload.recipients = vec!["00 1 202 555 0123".into()];
        conn.execute("UPDATE contact_books SET body='{\"region\":\"GB\"}'", [])
            .unwrap();
        crate::conversation_merge::summarize(&conn, &payload).unwrap();
        assert_eq!(
            crate::get_meta(
                &conn,
                &format!("conversation_counterpart_region:{gb_sibling}")
            )
            .unwrap()
            .as_deref(),
            Some("GB")
        );
        conn.execute(
            "INSERT INTO conversation_message_counts VALUES (?, 1, 1)",
            [gb_sibling.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages VALUES (?, ?)",
            rusqlite::params![
                gb_sibling.to_string(),
                serde_json::to_string(&payload).unwrap()
            ],
        )
        .unwrap();
        let mut gb_snapshot: serde_json::Value = serde_json::from_str(snapshot).unwrap();
        gb_snapshot["conversations"][0]["participants"][0]["formatted_number"] =
            serde_json::json!(TARGET);
        assert!(matches!(
            classify_rcs_target(
                &conn,
                gb_sibling,
                TARGET,
                route.clone(),
                &gb_snapshot.to_string(),
                1_000
            ),
            RcsTargetClassification::Found { .. }
        ));
        conn.execute("UPDATE contact_books SET body='{\"region\":\"US\"}'", [])
            .unwrap();
        assert!(!address_belongs_to_conversation(
            &conn,
            TARGET,
            gb_sibling,
            Some("US")
        ));
        let mut empty_snapshot: serde_json::Value = serde_json::from_str(snapshot).unwrap();
        empty_snapshot["conversations"] = serde_json::json!([]);
        assert!(matches!(
            classify_rcs_target(
                &conn,
                sibling,
                TARGET,
                route.clone(),
                &empty_snapshot.to_string(),
                1_000
            ),
            RcsTargetClassification::NotFoundComplete { .. }
        ));
        conn.execute(
            "INSERT INTO conversation_counterpart_messages(conversation_id, unresolved) VALUES (?, 1)",
            [sibling.to_string()],
        )
        .unwrap();
        assert_eq!(
            classify_rcs_target_verdict(&conn, sibling, TARGET, route.clone(), snapshot, 1_000)
                .reasons[0]
                .code,
            "recipient_not_indexed"
        );
        let mut value: serde_json::Value = serde_json::from_str(snapshot).unwrap();
        value["conversations"][0]["classification"] = serde_json::json!("unsupported");
        let unsupported = classify_rcs_target_verdict(
            &conn,
            conversation_id,
            TARGET,
            route.clone(),
            &value.to_string(),
            1_000,
        );
        assert_eq!(unsupported.reasons[1].kind, "target_record");
        assert_eq!(unsupported.reasons[1].code, "facts_inconsistent");
        value["conversations"][0]["classification"] = serde_json::json!("unknown");
        let verdict = classify_rcs_target_verdict(
            &conn,
            conversation_id,
            TARGET,
            route.clone(),
            &value.to_string(),
            1_000,
        );
        assert_eq!(
            verdict.reasons,
            vec![
                RcsTargetDiagnosticReason {
                    kind: "target",
                    code: "record_unknown"
                },
                RcsTargetDiagnosticReason {
                    kind: "target_record",
                    code: "go_unknown"
                },
            ]
        );
        let mut duplicate = value["conversations"][0].clone();
        duplicate["google_conversation_id"] = serde_json::json!("other");
        value["conversations"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        let verdict = classify_rcs_target_verdict(
            &conn,
            conversation_id,
            TARGET,
            route.clone(),
            &value.to_string(),
            1_000,
        );
        assert_eq!(verdict.reasons.len(), 2);
        let mut found_record = value["conversations"][0].clone();
        found_record["google_conversation_id"] = serde_json::json!("found");
        found_record["classification"] = serde_json::json!("eligible");
        value["conversations"]
            .as_array_mut()
            .unwrap()
            .push(found_record);
        let verdict = classify_rcs_target_verdict(
            &conn,
            conversation_id,
            TARGET,
            route.clone(),
            &value.to_string(),
            1_000,
        );
        assert_eq!(verdict.reasons[0].code, "record_target_capable_unknown");
        assert_eq!(verdict.reasons[1].code, "go_unknown");
        let mut unrelated = value["conversations"][0].clone();
        unrelated["google_conversation_id"] = serde_json::json!("unrelated");
        unrelated["classification"] = serde_json::json!("eligible");
        unrelated["conversation_type"] = serde_json::json!(99);
        unrelated["participants"][0]["raw_number"] = serde_json::json!("+12025550124");
        unrelated["participants"][0]["canonical_address"] = serde_json::json!("+12025550124");
        value["conversations"]
            .as_array_mut()
            .unwrap()
            .push(unrelated);
        let verdict = classify_rcs_target_verdict(
            &conn,
            conversation_id,
            TARGET,
            route.clone(),
            &value.to_string(),
            1_000,
        );
        assert_eq!(
            verdict
                .reasons
                .iter()
                .map(|reason| reason.code)
                .collect::<Vec<_>>(),
            vec!["record_target_capable_unknown", "go_unknown"]
        );
        value["conversations"].as_array_mut().unwrap().clear();
        let absent = classify_rcs_target_verdict(
            &conn,
            conversation_id,
            TARGET,
            route.clone(),
            &value.to_string(),
            1_000,
        );
        assert!(matches!(
            absent.decision,
            RcsTargetClassification::NotFoundComplete { .. }
        ));
        assert!(absent.reasons.is_empty());
        assert!(matches!(
            classify_rcs_target(
                &conn,
                conversation_id,
                TARGET,
                ValidatedCarrierRouteContext::new(
                    "sim".into(),
                    1,
                    2,
                    3,
                    "runtime".into(),
                    1,
                    2,
                    "US".into(),
                    1,
                    None,
                ),
                "{not-json}",
                1_000,
            ),
            RcsTargetClassification::Unknown {
                snapshot_token: None
            }
        ));
    }

    #[test]
    fn unreadable_book_inventory_is_not_a_unique_region() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE contact_books(body TEXT NOT NULL, forgotten INTEGER NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO contact_books(body,forgotten) VALUES(?,0)",
            [r#"{"region":"US"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO contact_books(body,forgotten) VALUES(?,0)",
            ["not-json"],
        )
        .unwrap();

        assert!(resolved_region(&conn).is_err());
    }

    #[test]
    fn a_readable_book_without_a_region_leaves_the_other_books_region_unique() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE contact_books(body TEXT NOT NULL, forgotten INTEGER NOT NULL);",
        )
        .unwrap();
        for body in [r#"{"region":"US"}"#, r#"{"id":"book-without-region"}"#] {
            conn.execute(
                "INSERT INTO contact_books(body,forgotten) VALUES(?,0)",
                [body],
            )
            .unwrap();
        }

        assert_eq!(resolved_region(&conn), Ok(Some("US".into())));
    }

    #[test]
    fn confirmed_own_identity_makes_a_self_record_unsupported() {
        let self_record = record(
            "self",
            CandidateClassification::Unsupported,
            vec![participant("+12025550999", true)],
        );

        assert!(matches!(
            classify_record(&self_record, TARGET, None, Some("+12025550999")),
            RecordClass::Unsupported
        ));
    }
}
